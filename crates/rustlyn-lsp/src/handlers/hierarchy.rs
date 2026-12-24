//! Call hierarchy and type hierarchy handlers.

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem,
    CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    Position, Range, TypeHierarchyItem, TypeHierarchyPrepareParams, TypeHierarchySubtypesParams,
    TypeHierarchySupertypesParams,
};
use rustlyn_ide::session::{Item, LineRange};
use serde_json::Value;

use crate::handlers::navigation::declaration_to_symbol_kind;
use crate::position::single_line_range;
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::{is_decompiled_uri, parse_uri_or_fallback};

/// `textDocument/prepareCallHierarchy`
pub fn prepare_call_hierarchy(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: CallHierarchyPrepareParams =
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
    let res = state.run_deep(move || session.call_hierarchy(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(item) => {
            let Some(lsp_item) = to_call_hierarchy_item(state, item) else {
                return Ok(Value::Null);
            };
            serde_json::to_value(vec![lsp_item])
                .map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `callHierarchy/incomingCalls`
pub fn incoming_calls(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: CallHierarchyIncomingCallsParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;
    let Some(key) = params
        .item
        .data
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(Value::Null);
    };

    let session = state.session.clone();
    let res = state.run_deep(move || session.incoming_calls(&key))?;
    state.check_cancelled(cancel)?;

    match res {
        Ok(calls) => {
            let items: Vec<CallHierarchyIncomingCall> = calls
                .into_iter()
                .filter_map(|call| {
                    let from = to_call_hierarchy_item(state, call.item)?;
                    let from_ranges = call.ranges.into_iter().map(to_lsp_range).collect();
                    Some(CallHierarchyIncomingCall { from, from_ranges })
                })
                .collect();
            serde_json::to_value(items).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `callHierarchy/outgoingCalls`
pub fn outgoing_calls(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: CallHierarchyOutgoingCallsParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;
    let Some(key) = params
        .item
        .data
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(Value::Null);
    };

    let session = state.session.clone();
    let res = state.run_deep(move || session.outgoing_calls(&key))?;
    state.check_cancelled(cancel)?;

    match res {
        Ok(calls) => {
            let items: Vec<CallHierarchyOutgoingCall> = calls
                .into_iter()
                .filter_map(|call| {
                    let to = to_call_hierarchy_item(state, call.item)?;
                    let from_ranges = call.ranges.into_iter().map(to_lsp_range).collect();
                    Some(CallHierarchyOutgoingCall { to, from_ranges })
                })
                .collect();
            serde_json::to_value(items).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/prepareTypeHierarchy`
pub fn prepare_type_hierarchy(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: TypeHierarchyPrepareParams =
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
    let res = state.run_deep(move || session.type_hierarchy(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(item) => {
            let Some(lsp_item) = to_type_hierarchy_item(state, item) else {
                return Ok(Value::Null);
            };
            serde_json::to_value(vec![lsp_item])
                .map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `typeHierarchy/supertypes`
pub fn supertypes(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: TypeHierarchySupertypesParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;
    let Some(key) = params
        .item
        .data
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(Value::Null);
    };

    let session = state.session.clone();
    let res = state.run_deep(move || session.supertypes(&key))?;
    state.check_cancelled(cancel)?;

    match res {
        Ok(items) => {
            let out: Vec<TypeHierarchyItem> = items
                .into_iter()
                .filter_map(|item| to_type_hierarchy_item(state, item))
                .collect();
            serde_json::to_value(out).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `typeHierarchy/subtypes`
pub fn subtypes(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: TypeHierarchySubtypesParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;
    let Some(key) = params
        .item
        .data
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(Value::Null);
    };

    let session = state.session.clone();
    let res = state.run_deep(move || session.subtypes(&key))?;
    state.check_cancelled(cancel)?;

    match res {
        Ok(items) => {
            let out: Vec<TypeHierarchyItem> = items
                .into_iter()
                .filter_map(|item| to_type_hierarchy_item(state, item))
                .collect();
            serde_json::to_value(out).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

fn to_call_hierarchy_item(state: &ServerState, item: Item) -> Option<CallHierarchyItem> {
    let (uri, range, selection_range) = item_location(state, &item)?;
    let detail = item_detail(&item);
    Some(CallHierarchyItem {
        name: item.name,
        kind: declaration_to_symbol_kind(item.kind),
        tags: None,
        detail,
        uri,
        range,
        selection_range,
        data: Some(Value::String(item.key)),
    })
}

fn to_type_hierarchy_item(state: &ServerState, item: Item) -> Option<TypeHierarchyItem> {
    let (uri, range, selection_range) = item_location(state, &item)?;
    let detail = item_detail(&item);
    Some(TypeHierarchyItem {
        name: item.name,
        kind: declaration_to_symbol_kind(item.kind),
        tags: None,
        detail,
        uri,
        range,
        selection_range,
        data: Some(Value::String(item.key)),
    })
}

fn item_location(state: &ServerState, item: &Item) -> Option<(lsp_types::Uri, Range, Range)> {
    let loc = item.location.as_ref()?;
    let uri = state.uri_for_session_path(&loc.path);
    let selection_range = single_line_range(loc.line, loc.character, loc.length);
    let range = item
        .range
        .map(to_lsp_range)
        .map(|full| clamp_enclosing(full, selection_range))
        .unwrap_or(selection_range);
    let _ = parse_uri_or_fallback;
    Some((uri, range, selection_range))
}

fn item_detail(item: &Item) -> Option<String> {
    if !item.container.is_empty() {
        Some(item.container.clone())
    } else if !item.detail.is_empty() {
        Some(item.detail.clone())
    } else {
        None
    }
}

fn to_lsp_range(r: LineRange) -> Range {
    Range::new(
        Position::new(r.start_line, r.start_character),
        Position::new(r.end_line, r.end_character),
    )
}

fn clamp_enclosing(full: Range, inner: Range) -> Range {
    let start = if full.start <= inner.start {
        full.start
    } else {
        inner.start
    };
    let end = if full.end >= inner.end {
        full.end
    } else {
        inner.end
    };
    Range::new(start, end)
}
