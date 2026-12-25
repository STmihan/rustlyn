//! Inlay hints (`textDocument/inlayHint`): parameter names and inferred types.

use lsp_types::{
    InlayHint, InlayHintKind as LspInlayHintKind, InlayHintLabel, InlayHintLabelPart,
    InlayHintParams, TextEdit,
};
use rustlyn_ide::semantic::{InlayHintKind, InlayHintOptions};
use serde_json::Value;

use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::{is_decompiled_uri, is_virtual_uri};

/// `textDocument/inlayHint`
pub fn inlay_hint(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: InlayHintParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_decompiled_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<InlayHint>::new()).unwrap_or(Value::Null));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let start = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.start);
    let end = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.end);

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || {
        session.inlay_hints(
            &path,
            start,
            end,
            text.as_deref(),
            &InlayHintOptions::default(),
        )
    })?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(runs) => {
            let hints: Vec<InlayHint> = runs
                .into_iter()
                .map(|hint| {
                    let position = doc.line_index.utf16_to_position(hint.position);
                    let kind = Some(match hint.kind {
                        InlayHintKind::Type => LspInlayHintKind::TYPE,
                        InlayHintKind::Parameter => LspInlayHintKind::PARAMETER,
                    });
                    let label = match hint.target {
                        Some(target) => InlayHintLabel::LabelParts(vec![InlayHintLabelPart {
                            value: hint.label,
                            tooltip: None,
                            location: Some(state.location_to_lsp(&target)),
                            command: None,
                        }]),
                        None => InlayHintLabel::String(hint.label),
                    };
                    let text_edits = if is_virtual_uri(&uri) {
                        None
                    } else {
                        hint.replacement.map(|edit| {
                            vec![TextEdit {
                                range: doc.line_index.utf16_span_to_range(edit.start, edit.length),
                                new_text: state.normalize_edit_text(&uri, edit.text),
                            }]
                        })
                    };
                    InlayHint {
                        position,
                        label,
                        kind,
                        text_edits,
                        tooltip: None,
                        padding_left: Some(hint.padding_left),
                        padding_right: Some(hint.padding_right),
                        data: None,
                    }
                })
                .collect();
            serde_json::to_value(hints).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(serde_json::to_value(Vec::<InlayHint>::new()).unwrap_or(Value::Null)),
        },
    }
}
