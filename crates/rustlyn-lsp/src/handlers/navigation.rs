//! Navigation handlers: definition, typeDefinition, implementation, references,
//! documentHighlight, documentSymbol, and workspace/symbol.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use lsp_server::Notification;
use lsp_types::request::{GotoImplementationParams, GotoTypeDefinitionParams};
use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, DocumentSymbol,
    DocumentSymbolParams, DocumentSymbolResponse, GotoDefinitionParams, GotoDefinitionResponse,
    Location, ProgressToken, ReferenceParams, SymbolInformation, SymbolKind, WorkspaceSymbolParams,
    WorkspaceSymbolResponse,
};
use rustlyn_ide::Refusal;
use rustlyn_ide::outline::{Declaration, DeclarationKind};
use rustlyn_ide::search::SearchKind;
use rustlyn_ide::semantic::{HighlightKind, ReferenceKind};
use serde_json::{Value, json};

use crate::position::{LineIndex, single_line_range};
use crate::scheduler::Outbound;
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_decompiled_uri;

const WORKSPACE_SYMBOL_LIMIT: usize = 200;
/// Maximum time to buffer partial `textDocument/references` locations before
/// flushing a `$/progress` notification.
const PARTIAL_FLUSH_INTERVAL: Duration = Duration::from_millis(40);
/// Maximum number of locations buffered before flushing a `$/progress` batch.
const PARTIAL_BATCH_SIZE: usize = 32;

/// Coalesces incremental LSP 3.17 `partialResultToken` chunks into `$/progress`
/// notifications and leaves only unsent tail items for the final RPC response.
pub(crate) struct PartialResultBatcher {
    token: ProgressToken,
    outbox: Sender<Outbound>,
    pending: Vec<Location>,
    last_flush: Instant,
    sent_any: bool,
}

impl PartialResultBatcher {
    fn new(token: ProgressToken, outbox: Sender<Outbound>) -> Self {
        Self {
            token,
            outbox,
            pending: Vec::with_capacity(PARTIAL_BATCH_SIZE),
            last_flush: Instant::now(),
            sent_any: false,
        }
    }

    /// Buffers a batch of locations and emits `$/progress` chunks immediately for
    /// the first results and thereafter whenever the batch size or interval
    /// threshold is reached.
    fn push_batch(&mut self, locations: impl IntoIterator<Item = Location>) {
        for loc in locations {
            self.pending.push(loc);
            if self.pending.len() >= PARTIAL_BATCH_SIZE {
                self.flush();
            }
        }
        if !self.pending.is_empty()
            && (!self.sent_any || self.last_flush.elapsed() >= PARTIAL_FLUSH_INTERVAL)
        {
            self.flush();
        }
    }

    /// Emits all currently buffered locations immediately as a `$/progress` chunk.
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let chunk = std::mem::take(&mut self.pending);
        let notif = Notification::new(
            "$/progress".to_owned(),
            json!({
                "token": self.token,
                "value": chunk,
            }),
        );
        let _ = self.outbox.send(Outbound::Notification(notif));
        self.last_flush = Instant::now();
        self.sent_any = true;
    }

    /// Returns any remaining unsent locations for the final response payload.
    fn finish(self) -> Vec<Location> {
        self.pending
    }
}

enum RefSink {
    Streaming(PartialResultBatcher),
    Buffered(Vec<Location>),
}

/// Maps `rustlyn_ide::outline::DeclarationKind` to LSP `SymbolKind`.
#[must_use]
pub const fn declaration_to_symbol_kind(kind: DeclarationKind) -> SymbolKind {
    match kind {
        DeclarationKind::Namespace => SymbolKind::NAMESPACE,
        DeclarationKind::Class | DeclarationKind::Record | DeclarationKind::Extension => {
            SymbolKind::CLASS
        }
        DeclarationKind::Struct => SymbolKind::STRUCT,
        DeclarationKind::Interface => SymbolKind::INTERFACE,
        DeclarationKind::Enum => SymbolKind::ENUM,
        DeclarationKind::Delegate => SymbolKind::FUNCTION,
        DeclarationKind::Method => SymbolKind::METHOD,
        DeclarationKind::Constructor | DeclarationKind::Destructor => SymbolKind::CONSTRUCTOR,
        DeclarationKind::Property | DeclarationKind::Indexer => SymbolKind::PROPERTY,
        DeclarationKind::Field => SymbolKind::FIELD,
        DeclarationKind::Event => SymbolKind::EVENT,
        DeclarationKind::EnumMember => SymbolKind::ENUM_MEMBER,
        DeclarationKind::Operator => SymbolKind::OPERATOR,
    }
}

/// `textDocument/definition`
pub fn definition(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: GotoDefinitionParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let pos = params.text_document_position_params.position;
    if is_decompiled_uri(&uri) {
        return Ok(Value::Null);
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.definition_in(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(def) => serialize_locations(state, &def.targets),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/typeDefinition`
pub fn type_definition(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: GotoTypeDefinitionParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let pos = params.text_document_position_params.position;
    if is_decompiled_uri(&uri) {
        return Ok(Value::Null);
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.type_definition(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(def) => serialize_locations(state, &def.targets),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/implementation`
pub fn implementation(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: GotoImplementationParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let pos = params.text_document_position_params.position;
    if is_decompiled_uri(&uri) {
        state.check_cancelled(cancel)?;
        let Some((dll_path, offset)) = state.decompiled_offset(&uri, pos)? else {
            return Ok(Value::Null);
        };
        let res = state.run_deep(|| state.session.assembly_implementations(&dll_path, offset))?;
        state.check_cancelled(cancel)?;
        return match res {
            Ok(def) => serialize_locations(state, &def.targets),
            Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
                Some(err) => Err(err),
                None => Ok(Value::Null),
            },
        };
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.implementations_in(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(def) => serialize_locations(state, &def.targets),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/references` (with LSP 3.17 `partialResultToken` streaming support).
pub(crate) fn references(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
    outbox: &Sender<Outbound>,
) -> Result<Value, RpcFailure> {
    let params: ReferenceParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let pos = params.text_document_position.position;
    let include_decl = params.context.include_declaration;
    let partial_token = params.partial_result_params.partial_result_token;
    if is_decompiled_uri(&uri) {
        state.check_cancelled(cancel)?;
        let Some((dll_path, offset)) = state.decompiled_offset(&uri, pos)? else {
            return Ok(serde_json::to_value(Vec::<Location>::new()).unwrap_or(Value::Null));
        };
        let sink = Mutex::new(match partial_token {
            Some(token) => RefSink::Streaming(PartialResultBatcher::new(token, outbox.clone())),
            None => RefSink::Buffered(Vec::new()),
        });
        let cancel_fn = || cancel.load(Ordering::Acquire);
        let res = state.run_deep(|| {
            state
                .session
                .assembly_references_streaming(&dll_path, offset, &cancel_fn, &|batch| {
                    if cancel_fn() {
                        return;
                    }
                    let locations: Vec<Location> = batch
                        .iter()
                        .filter(|item| include_decl || item.kind != ReferenceKind::Definition)
                        .map(|item| Location {
                            uri: state.uri_for_session_path(&item.path),
                            range: single_line_range(item.line, item.character, item.length),
                        })
                        .collect();
                    if locations.is_empty() || cancel_fn() {
                        return;
                    }
                    let mut guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match &mut *guard {
                        RefSink::Streaming(batcher) => batcher.push_batch(locations),
                        RefSink::Buffered(all) => all.extend(locations),
                    }
                })
        })?;
        state.check_cancelled(cancel)?;

        return match res {
            Ok(_) => {
                let final_locations = match sink
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                {
                    RefSink::Streaming(mut batcher) => {
                        batcher.flush();
                        batcher.finish()
                    }
                    RefSink::Buffered(all) => all,
                };
                serde_json::to_value(final_locations)
                    .map_err(|e| RpcFailure::InternalError(e.to_string()))
            }
            Err(Refusal::Cancelled) => Err(RpcFailure::RequestCancelled),
            Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
                Some(err) => Err(err),
                None => Ok(serde_json::to_value(Vec::<Location>::new()).unwrap_or(Value::Null)),
            },
        };
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let sink = Mutex::new(match partial_token {
        Some(token) => RefSink::Streaming(PartialResultBatcher::new(token, outbox.clone())),
        None => RefSink::Buffered(Vec::new()),
    });
    let text = doc.text_override();
    let cancel_fn = || {
        cancel.load(Ordering::Acquire)
            || expected_version.is_some_and(|v| state.docs.version(&uri) != Some(v))
    };
    let res = state.run_deep(|| {
        state.session.references_detailed_streaming(
            &doc.path,
            offset,
            text.as_deref(),
            &cancel_fn,
            &|batch| {
                if cancel_fn() {
                    return;
                }
                let locations: Vec<Location> = batch
                    .iter()
                    .filter(|item| include_decl || item.kind != ReferenceKind::Definition)
                    .map(|item| Location {
                        uri: state.uri_for_session_path(&item.path),
                        range: single_line_range(item.line, item.character, item.length),
                    })
                    .collect();
                if locations.is_empty() || cancel_fn() {
                    return;
                }
                let mut guard = sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &mut *guard {
                    RefSink::Streaming(batcher) => batcher.push_batch(locations),
                    RefSink::Buffered(all) => all.extend(locations),
                }
            },
        )
    })?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(_) => {
            let final_locations = match sink
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                RefSink::Streaming(mut batcher) => {
                    batcher.flush();
                    batcher.finish()
                }
                RefSink::Buffered(all) => all,
            };
            serde_json::to_value(final_locations)
                .map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(Refusal::Cancelled) => {
            state.check_fresh(cancel, &uri, expected_version)?;
            Err(RpcFailure::RequestCancelled)
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(serde_json::to_value(Vec::<Location>::new()).unwrap_or(Value::Null)),
        },
    }
}

/// `textDocument/documentHighlight`
pub fn document_highlight(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentHighlightParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let pos = params.text_document_position_params.position;
    if is_decompiled_uri(&uri) {
        return Ok(Value::Null);
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res =
        state.run_deep(move || session.document_highlights(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(runs) => {
            let highlights: Vec<DocumentHighlight> = runs
                .into_iter()
                .map(|run| DocumentHighlight {
                    range: doc.line_index.utf16_span_to_range(run.start, run.length),
                    kind: Some(match run.kind {
                        HighlightKind::Text => DocumentHighlightKind::TEXT,
                        HighlightKind::Definition | HighlightKind::Reference => {
                            DocumentHighlightKind::READ
                        }
                        HighlightKind::WrittenReference => DocumentHighlightKind::WRITE,
                    }),
                })
                .collect();
            serde_json::to_value(highlights).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/documentSymbol` (parse-only; works before compilation).
pub fn document_symbol(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentSymbolParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri_typed = params.text_document.uri;
    let uri = uri_typed.to_string();
    if is_decompiled_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<DocumentSymbol>::new()).unwrap_or(Value::Null));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    // Ensure the document in Session matches our resolved text (including line endings).
    // Close temporary open entries afterwards so unopened/generated files never leak into
    // `Session`'s open-document overlay map.
    let was_open = state.session.document(&doc.path).is_some();
    if !was_open
        || state
            .session
            .document(&doc.path)
            .is_none_or(|d| d.text() != &*doc.text)
    {
        let _ = state.session.open_text(&doc.path, &doc.text);
    }

    let outline_res = state.session.outline(&doc.path);
    if !was_open {
        state.session.close(&doc.path);
    }
    let outline = match outline_res {
        Ok(outline) => outline,
        Err(_) => {
            return Ok(serde_json::to_value(Vec::<DocumentSymbol>::new()).unwrap_or(Value::Null));
        }
    };
    state.check_fresh(cancel, &uri, expected_version)?;

    let response = if state.client_caps.hierarchical_document_symbol {
        let nested = build_document_symbol_tree(&outline.declarations, &doc.text, &doc.line_index);
        DocumentSymbolResponse::Nested(nested)
    } else {
        #[allow(deprecated)]
        let flat: Vec<SymbolInformation> = outline
            .declarations
            .iter()
            .filter(|d| !d.name.is_empty())
            .map(|d| SymbolInformation {
                name: d.name.clone(),
                kind: declaration_to_symbol_kind(d.kind),
                tags: None,
                deprecated: None,
                location: Location {
                    uri: uri_typed.clone(),
                    range: doc.line_index.byte_span_to_range(
                        &doc.text,
                        d.name_span.start(),
                        d.name_span.end(),
                    ),
                },
                container_name: d.container.clone(),
            })
            .collect();
        DocumentSymbolResponse::Flat(flat)
    };

    serde_json::to_value(response).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// `workspace/symbol` (uses `ProjectIndex`; works before full compilation).
pub fn workspace_symbol(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: WorkspaceSymbolParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;

    let query = params.query.trim();
    if query.is_empty() {
        return Ok(serde_json::to_value(Vec::<SymbolInformation>::new()).unwrap_or(Value::Null));
    }

    let res = state
        .session
        .search(query, SearchKind::All, WORKSPACE_SYMBOL_LIMIT);
    state.check_cancelled(cancel)?;

    match res {
        Ok(results) => {
            #[allow(deprecated)]
            let symbols: Vec<SymbolInformation> = results
                .into_iter()
                .filter(|r| !r.is_file)
                .map(|r| SymbolInformation {
                    name: r.name,
                    kind: declaration_to_symbol_kind(r.location.kind),
                    tags: None,
                    deprecated: None,
                    location: state.location_to_lsp(&r.location),
                    container_name: (!r.container.is_empty()).then_some(r.container),
                })
                .collect();
            serde_json::to_value(WorkspaceSymbolResponse::Flat(symbols))
                .map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => {
                Ok(serde_json::to_value(Vec::<SymbolInformation>::new()).unwrap_or(Value::Null))
            }
        },
    }
}

fn serialize_locations(
    state: &ServerState,
    targets: &[rustlyn_ide::Location],
) -> Result<Value, RpcFailure> {
    if targets.is_empty() {
        return Ok(Value::Null);
    }
    let locs: Vec<Location> = targets
        .iter()
        .map(|loc| state.location_to_lsp(loc))
        .collect();
    let resp = if locs.len() == 1 {
        GotoDefinitionResponse::Scalar(locs.into_iter().next().expect("len == 1"))
    } else {
        GotoDefinitionResponse::Array(locs)
    };
    serde_json::to_value(resp).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// Builds a hierarchical `DocumentSymbol` forest from the flat depth-ordered outline.
fn build_document_symbol_tree(
    declarations: &[Declaration],
    text: &str,
    line_index: &LineIndex,
) -> Vec<DocumentSymbol> {
    let mut roots: Vec<DocumentSymbol> = Vec::new();
    let mut stack: Vec<(u32, DocumentSymbol)> = Vec::new();

    for decl in declarations {
        if decl.name.is_empty() {
            continue;
        }
        let full_start = decl.full_span.start().min(decl.name_span.start());
        let full_end = decl.full_span.end().max(decl.name_span.end());
        let range = line_index.byte_span_to_range(text, full_start, full_end);
        let selection_range =
            line_index.byte_span_to_range(text, decl.name_span.start(), decl.name_span.end());
        let detail = format_declaration_detail(decl);

        #[allow(deprecated)]
        let sym = DocumentSymbol {
            name: decl.name.clone(),
            detail,
            kind: declaration_to_symbol_kind(decl.kind),
            tags: None,
            deprecated: None,
            range,
            selection_range,
            children: Some(Vec::new()),
        };

        while let Some(&(top_depth, _)) = stack.last() {
            if top_depth >= decl.depth {
                let (_, finished) = stack.pop().expect("non-empty stack");
                push_symbol(&mut stack, &mut roots, finished);
            } else {
                break;
            }
        }
        stack.push((decl.depth, sym));
    }

    while let Some((_, finished)) = stack.pop() {
        push_symbol(&mut stack, &mut roots, finished);
    }

    roots
}

fn push_symbol(
    stack: &mut [(u32, DocumentSymbol)],
    roots: &mut Vec<DocumentSymbol>,
    sym: DocumentSymbol,
) {
    if let Some((_, parent)) = stack.last_mut() {
        parent.children.get_or_insert_with(Vec::new).push(sym);
    } else {
        roots.push(sym);
    }
}

fn format_declaration_detail(decl: &Declaration) -> Option<String> {
    match decl.kind {
        DeclarationKind::Method | DeclarationKind::Constructor | DeclarationKind::Operator => {
            let params: Vec<String> = decl
                .parameters
                .iter()
                .map(|p| {
                    if p.name.is_empty() {
                        p.type_text.clone()
                    } else {
                        format!("{} {}", p.type_text, p.name)
                    }
                })
                .collect();
            match &decl.type_text {
                Some(ret) if !ret.is_empty() => Some(format!("({}) -> {ret}", params.join(", "))),
                _ => Some(format!("({})", params.join(", "))),
            }
        }
        DeclarationKind::Field | DeclarationKind::Property | DeclarationKind::Event => {
            decl.type_text.clone().filter(|t| !t.is_empty())
        }
        _ => None,
    }
}
