//! Completion (`textDocument/completion`) and lazy documentation resolution
//! (`completionItem/resolve`).

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionParams, CompletionResponse,
    Documentation as LspDocumentation, InsertTextFormat, MarkupContent, MarkupKind, TextEdit,
};
use rustlyn_ide::semantic::{Completion, CompletionKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::handlers::hover::format_documentation_markdown;
use crate::position::LineIndex;
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_virtual_uri;

#[derive(Serialize, Deserialize)]
struct CompletionResolveData {
    uri: String,
    offset: u32,
    label: String,
    version: i32,
}

/// `textDocument/completion`
pub fn completion(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: CompletionParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let pos = params.text_document_position.position;
    if is_virtual_uri(&uri) {
        return Ok(Value::Null);
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    // Respect syntax-level completion trigger rules when triggered by a character
    // (e.g. avoid popping completion inside strings/comments on `.` or ` `).
    if let Some(ctx) = &params.context
        && ctx.trigger_kind == lsp_types::CompletionTriggerKind::TRIGGER_CHARACTER
        && let Some(trigger_str) = ctx.trigger_character.as_deref()
        && let Some(ch) = trigger_str.chars().next()
        && !state.session.completion_trigger(&doc.text, offset, ch)
    {
        return Ok(
            serde_json::to_value(CompletionResponse::List(CompletionList {
                is_incomplete: false,
                items: Vec::new(),
            }))
            .unwrap_or(Value::Null),
        );
    }

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.completions(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(list) => {
            let snippet_support = state.client_caps.completion_snippet_support;
            let items: Vec<CompletionItem> = list
                .items
                .into_iter()
                .enumerate()
                .map(|(idx, item)| {
                    to_lsp_completion_item(
                        state,
                        item,
                        idx,
                        &uri,
                        doc.version,
                        offset,
                        &doc.line_index,
                        snippet_support,
                    )
                })
                .collect();
            let resp = CompletionResponse::List(CompletionList {
                is_incomplete: false,
                items,
            });
            serde_json::to_value(resp).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `completionItem/resolve`
pub fn resolve(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let mut item: CompletionItem =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;

    let Some(raw_data) = item.data.clone() else {
        return serde_json::to_value(item).map_err(|e| RpcFailure::InternalError(e.to_string()));
    };
    let Ok(data) = serde_json::from_value::<CompletionResolveData>(raw_data) else {
        return serde_json::to_value(item).map_err(|e| RpcFailure::InternalError(e.to_string()));
    };

    let Ok((doc, expected_version)) = state.resolve_doc(&data.uri) else {
        return serde_json::to_value(item).map_err(|e| RpcFailure::InternalError(e.to_string()));
    };
    if expected_version.is_some_and(|v| v != data.version) {
        return serde_json::to_value(item).map_err(|e| RpcFailure::InternalError(e.to_string()));
    }
    state.check_fresh(cancel, &data.uri, expected_version)?;

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let label = data.label;
    let offset = data.offset;
    let res = state
        .run_deep(move || session.completion_description(&path, offset, text.as_deref(), &label))?;
    state.check_fresh(cancel, &data.uri, expected_version)?;

    if let Ok(doc_info) = res {
        let md = format_documentation_markdown(&doc_info);
        if !md.is_empty() {
            item.documentation = Some(LspDocumentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: md,
            }));
        }
    }

    serde_json::to_value(item).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

#[allow(clippy::too_many_arguments)]
fn to_lsp_completion_item(
    state: &ServerState,
    item: Completion,
    idx: usize,
    uri: &str,
    version: i32,
    offset: u32,
    line_index: &LineIndex,
    snippet_support: bool,
) -> CompletionItem {
    let kind = map_completion_kind(item.kind);
    let sort_text = Some(format!("{:02}_{:05}_{}", item.rank, idx, item.label));

    let (insert_text, insert_text_format) = build_insert_text(&item, snippet_support);
    let insert_text = insert_text.map(|t| state.normalize_edit_text(uri, t));

    let additional_text_edits = (!item.additional_edits.is_empty()).then(|| {
        item.additional_edits
            .iter()
            .map(|edit| TextEdit {
                range: line_index.utf16_span_to_range(edit.span.start(), edit.span.length()),
                new_text: state.normalize_edit_text(uri, edit.text.clone()),
            })
            .collect()
    });

    let commit_characters = (!item.commit_characters.is_empty()).then(|| {
        item.commit_characters
            .chars()
            .map(|c| c.to_string())
            .collect()
    });

    let data = item.symbol.map(|_| {
        serde_json::to_value(CompletionResolveData {
            uri: uri.to_owned(),
            offset,
            label: item.label.clone(),
            version,
        })
        .unwrap_or(Value::Null)
    });

    CompletionItem {
        label: item.label,
        kind: Some(kind),
        detail: (!item.detail.is_empty()).then_some(item.detail),
        preselect: item.preselect.then_some(true),
        sort_text,
        filter_text: item.filter_text,
        insert_text,
        insert_text_format,
        additional_text_edits,
        commit_characters,
        data,
        ..CompletionItem::default()
    }
}

fn build_insert_text(
    item: &Completion,
    snippet_support: bool,
) -> (Option<String>, Option<InsertTextFormat>) {
    let raw = item.insert_text.as_deref();
    if snippet_support && let Some(caret_utf16) = item.caret {
        let base = raw.unwrap_or(&item.label);
        let snippet = insert_snippet_cursor(base, caret_utf16);
        return (Some(snippet), Some(InsertTextFormat::SNIPPET));
    }
    (
        raw.map(str::to_owned),
        raw.map(|_| InsertTextFormat::PLAIN_TEXT),
    )
}

/// Inserts a `$0` LSP snippet tabstop at `caret_utf16` inside `text`, escaping
/// literal snippet metacharacters (`\`, `$`, `}`).
fn insert_snippet_cursor(text: &str, caret_utf16: u32) -> String {
    let mut byte_pos = text.len();
    let mut units = 0u32;
    for (idx, ch) in text.char_indices() {
        if units >= caret_utf16 {
            byte_pos = idx;
            break;
        }
        units += ch.len_utf16() as u32;
    }
    let mut out = String::with_capacity(text.len() + 8);
    escape_snippet_into(&text[..byte_pos], &mut out);
    out.push_str("$0");
    escape_snippet_into(&text[byte_pos..], &mut out);
    out
}

fn escape_snippet_into(s: &str, out: &mut String) {
    for ch in s.chars() {
        if matches!(ch, '\\' | '$' | '}') {
            out.push('\\');
        }
        out.push(ch);
    }
}

const fn map_completion_kind(kind: CompletionKind) -> CompletionItemKind {
    match kind {
        CompletionKind::Method => CompletionItemKind::METHOD,
        CompletionKind::Field => CompletionItemKind::FIELD,
        CompletionKind::Property => CompletionItemKind::PROPERTY,
        CompletionKind::Event => CompletionItemKind::EVENT,
        CompletionKind::Local | CompletionKind::Parameter => CompletionItemKind::VARIABLE,
        CompletionKind::Class => CompletionItemKind::CLASS,
        CompletionKind::Struct => CompletionItemKind::STRUCT,
        CompletionKind::Interface => CompletionItemKind::INTERFACE,
        CompletionKind::Enum => CompletionItemKind::ENUM,
        CompletionKind::EnumMember => CompletionItemKind::ENUM_MEMBER,
        CompletionKind::Delegate => CompletionItemKind::FUNCTION,
        CompletionKind::Namespace => CompletionItemKind::MODULE,
        CompletionKind::Keyword => CompletionItemKind::KEYWORD,
        CompletionKind::TypeParameter => CompletionItemKind::TYPE_PARAMETER,
        CompletionKind::Constant => CompletionItemKind::CONSTANT,
        CompletionKind::Snippet => CompletionItemKind::SNIPPET,
    }
}
