//! Rename handlers (`textDocument/prepareRename` and `textDocument/rename`).

use lsp_types::{PrepareRenameResponse, RenameParams, TextDocumentPositionParams};
use rustlyn_ide::semantic::RenameOptions;
use serde_json::Value;

use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_virtual_uri;

/// `textDocument/prepareRename`
pub fn prepare_rename(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: TextDocumentPositionParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    let pos = params.position;
    if is_virtual_uri(&uri) {
        return Err(RpcFailure::RequestFailed(
            "cannot rename symbol in read-only generated or decompiled code".to_owned(),
        ));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.prepare_rename(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(info) => {
            if let Some(reason) = info.refused {
                return Err(RpcFailure::RequestFailed(reason));
            }
            let range = doc.line_index.utf16_span_to_range(info.start, info.length);
            let resp = PrepareRenameResponse::RangeWithPlaceholder {
                range,
                placeholder: info.text,
            };
            serde_json::to_value(resp).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/rename`
pub fn rename(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: RenameParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let pos = params.text_document_position.position;
    let new_name = params.new_name;
    if is_virtual_uri(&uri) {
        return Err(RpcFailure::RequestFailed(
            "cannot rename symbol in read-only generated or decompiled code".to_owned(),
        ));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let offset = doc.line_index.position_to_utf16(&doc.text, pos);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || {
        session.rename(
            &path,
            offset,
            &new_name,
            text.as_deref(),
            RenameOptions::default(),
        )
    })?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(result) => {
            if let Some(reason) = result.refused {
                return Err(RpcFailure::RequestFailed(reason));
            }
            let edit = state.changes_to_workspace_edit(&doc.path, &doc.text, &result.changes);
            serde_json::to_value(edit).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}
