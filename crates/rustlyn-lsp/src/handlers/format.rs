//! Formatting (`formatting`, `rangeFormatting`, `onTypeFormatting`) and
//! `textDocument/selectionRange` (parse-only; works before compilation).

use lsp_types::{
    DocumentFormattingParams, DocumentOnTypeFormattingParams, DocumentRangeFormattingParams,
    SelectionRange, SelectionRangeParams, TextEdit,
};
use serde_json::Value;

use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::{is_decompiled_uri, is_virtual_uri};

/// `textDocument/formatting`
pub fn formatting(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentFormattingParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_virtual_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let res = state.session.format_document(&doc.path, Some(&doc.text));
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(changes) => {
            let edits: Vec<TextEdit> = changes
                .changes
                .into_iter()
                .map(|c| TextEdit {
                    range: doc.line_index.utf16_span_to_range(c.start, c.length),
                    new_text: state.normalize_edit_text(&uri, c.text),
                })
                .collect();
            serde_json::to_value(edits).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(_) => Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null)),
    }
}

/// `textDocument/rangeFormatting`
pub fn range_formatting(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentRangeFormattingParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_virtual_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let start = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.start);
    let end = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.end);

    let res = state
        .session
        .format_range(&doc.path, start, end, Some(&doc.text));
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(changes) => {
            let edits: Vec<TextEdit> = changes
                .changes
                .into_iter()
                .map(|c| TextEdit {
                    range: doc.line_index.utf16_span_to_range(c.start, c.length),
                    new_text: state.normalize_edit_text(&uri, c.text),
                })
                .collect();
            serde_json::to_value(edits).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(_) => Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null)),
    }
}

/// `textDocument/onTypeFormatting`
pub fn on_type_formatting(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentOnTypeFormattingParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let pos = params.text_document_position.position;
    if is_virtual_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null));
    }
    let Some(typed) = params.ch.chars().next() else {
        return Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null));
    };

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let res = state
        .session
        .format_on_type(&doc.path, offset, typed, Some(&doc.text));
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(changes) => {
            let edits: Vec<TextEdit> = changes
                .changes
                .into_iter()
                .map(|c| TextEdit {
                    range: doc.line_index.utf16_span_to_range(c.start, c.length),
                    new_text: state.normalize_edit_text(&uri, c.text),
                })
                .collect();
            serde_json::to_value(edits).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(_) => Ok(serde_json::to_value(Vec::<TextEdit>::new()).unwrap_or(Value::Null)),
    }
}

/// `textDocument/selectionRange` (parse-only; works before compilation).
pub fn selection_range(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: SelectionRangeParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_decompiled_uri(&uri) {
        return Ok(Value::Null);
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let mut results = Vec::with_capacity(params.positions.len());
    for pos in params.positions {
        state.check_fresh(cancel, &uri, expected_version)?;
        let offset = doc.line_index.position_to_utf16(&doc.text, pos);
        let spans = state
            .session
            .selection_ranges(&doc.path, offset, offset, Some(&doc.text))
            .unwrap_or_default();

        // `selection_ranges` returns smallest first; build nested chain from outermost inward.
        let mut parent: Option<Box<SelectionRange>> = None;
        for (start, end) in spans.into_iter().rev() {
            let range = doc
                .line_index
                .utf16_span_to_range(start, end.saturating_sub(start));
            parent = Some(Box::new(SelectionRange { range, parent }));
        }
        let chain = parent.map(|boxed| *boxed).unwrap_or(SelectionRange {
            range: lsp_types::Range::new(pos, pos),
            parent: None,
        });
        results.push(chain);
    }

    serde_json::to_value(results).map_err(|e| RpcFailure::InternalError(e.to_string()))
}
