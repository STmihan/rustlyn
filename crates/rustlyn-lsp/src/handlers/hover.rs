//! Hover (`textDocument/hover`) and Signature Help (`textDocument/signatureHelp`).

use lsp_types::{
    Hover, HoverContents, HoverParams, MarkupContent, MarkupKind, ParameterInformation,
    ParameterLabel, SignatureHelp, SignatureHelpParams, SignatureInformation,
};
use rustlyn_ide::semantic::{Documentation, QuickInfo};
use serde_json::Value;

use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_decompiled_uri;

/// `textDocument/hover`
pub fn hover(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: HoverParams =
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
        let res =
            state.run_deep(
                || match state.session.assembly_documentation(&dll_path, offset) {
                    Ok(doc_info) => {
                        let md = format_documentation_markdown(&doc_info);
                        if !md.is_empty() {
                            Ok(Some(md))
                        } else {
                            match state.session.assembly_describe(&dll_path, offset) {
                                Ok(sig) if !sig.is_empty() => {
                                    Ok(Some(format!("```csharp\n{sig}\n```")))
                                }
                                _ => Ok(None),
                            }
                        }
                    }
                    Err(refusal) => {
                        if ServerState::refusal_to_retryable(&refusal).is_some() {
                            return Err(refusal);
                        }
                        match state.session.assembly_describe(&dll_path, offset) {
                            Ok(sig) if !sig.is_empty() => {
                                Ok(Some(format!("```csharp\n{sig}\n```")))
                            }
                            _ => Ok(None),
                        }
                    }
                },
            )?;
        state.check_cancelled(cancel)?;
        return match res {
            Ok(Some(markdown)) => {
                let hover = Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: markdown,
                    }),
                    range: None,
                };
                serde_json::to_value(hover).map_err(|e| RpcFailure::InternalError(e.to_string()))
            }
            Ok(None) => Ok(Value::Null),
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
    let res = state.run_deep(move || {
        let quick = session.quick_info(&path, offset, text.as_deref());
        match quick {
            Ok(qi) => Ok(Some((Some(qi), None))),
            Err(refusal) => {
                if ServerState::refusal_to_retryable(&refusal).is_some() {
                    return Err(refusal);
                }
                match session.documentation(&path, offset, text.as_deref()) {
                    Ok(doc_info) => Ok(Some((None, Some(doc_info)))),
                    Err(_) => Ok(None),
                }
            }
        }
    })?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(Some((Some(qi), _))) => {
            let markdown = format_quick_info_markdown(&qi.info);
            if markdown.is_empty() {
                return Ok(Value::Null);
            }
            let hover = Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: markdown,
                }),
                range: Some(doc.line_index.utf16_span_to_range(qi.start, qi.length)),
            };
            serde_json::to_value(hover).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Ok(Some((None, Some(doc_info)))) => {
            let markdown = format_documentation_markdown(&doc_info);
            if markdown.is_empty() {
                return Ok(Value::Null);
            }
            let hover = Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: markdown,
                }),
                range: None,
            };
            serde_json::to_value(hover).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Ok(_) => Ok(Value::Null),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// `textDocument/signatureHelp`
pub fn signature_help(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: SignatureHelpParams =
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
    let res = state.run_deep(move || session.signatures(&path, offset, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    match res {
        Ok(list) if !list.items.is_empty() => {
            let signatures: Vec<SignatureInformation> = list
                .items
                .into_iter()
                .map(|sig| {
                    let parameters = sig
                        .parameters
                        .into_iter()
                        .map(|(start, end)| ParameterInformation {
                            label: ParameterLabel::LabelOffsets([start, end]),
                            documentation: None,
                        })
                        .collect();
                    SignatureInformation {
                        label: sig.label,
                        documentation: None,
                        parameters: Some(parameters),
                        active_parameter: None,
                    }
                })
                .collect();
            let help = SignatureHelp {
                signatures,
                active_signature: Some(list.active as u32),
                active_parameter: Some(list.parameter as u32),
            };
            serde_json::to_value(help).map_err(|e| RpcFailure::InternalError(e.to_string()))
        }
        Ok(_) => Ok(Value::Null),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Value::Null),
        },
    }
}

/// Renders `QuickInfo` into clean Markdown with a fenced `csharp` signature block.
#[must_use]
pub fn format_quick_info_markdown(info: &QuickInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !info.description.is_empty() {
        parts.push(format!("```csharp\n{}\n```", info.description));
    }
    if !info.summary.is_empty() {
        parts.push(info.summary.clone());
    }
    if !info.type_parameters.is_empty() {
        parts.push(info.type_parameters.join("\n\n"));
    }
    if !info.parameters.is_empty() {
        let lines: Vec<String> = info
            .parameters
            .iter()
            .map(|(name, desc)| format!("- `{name}`: {desc}"))
            .collect();
        parts.push(lines.join("\n"));
    }
    if !info.returns.is_empty() {
        parts.push(format!("**Returns:** {}", info.returns));
    }
    if !info.value.is_empty() {
        parts.push(format!("**Value:** {}", info.value));
    }
    if !info.exceptions.is_empty() {
        parts.push(format!(
            "**Exceptions:** `{}`",
            info.exceptions.join("`, `")
        ));
    }
    if !info.captures.is_empty() {
        parts.push(format!("**Captures:** `{}`", info.captures.join("`, `")));
    }
    if !info.remarks.is_empty() {
        parts.push(info.remarks.clone());
    }
    parts.join("\n\n---\n\n")
}

/// Renders `Documentation` into Markdown for hover fallback and `completionItem/resolve`.
#[must_use]
pub fn format_documentation_markdown(doc: &Documentation) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !doc.signature.is_empty() {
        parts.push(format!("```csharp\n{}\n```", doc.signature));
    }
    if !doc.container.is_empty() {
        parts.push(format!("*{0}*", doc.container));
    }
    if !doc.summary.is_empty() {
        parts.push(doc.summary.clone());
    }
    if !doc.parameters.is_empty() {
        let lines: Vec<String> = doc
            .parameters
            .iter()
            .map(|(name, desc)| format!("- `{name}`: {desc}"))
            .collect();
        parts.push(lines.join("\n"));
    }
    if !doc.returns.is_empty() {
        parts.push(format!("**Returns:** {}", doc.returns));
    }
    parts.join("\n\n")
}
