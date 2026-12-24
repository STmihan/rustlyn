//! LSP 3.18 `workspace/textDocumentContent` handler for virtual documents
//! (`rustlyn-decompiled://` and `rustlyn-generated://`).

use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::{VirtualTarget, is_decompiled_uri};

#[derive(Deserialize)]
struct TextDocumentContentParams {
    uri: String,
}

/// `workspace/textDocumentContent`
pub fn text_document_content(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: TextDocumentContentParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;

    let target = state
        .virtual_docs
        .resolve(&params.uri)
        .or_else(|| {
            state
                .resolve_generated_path(&params.uri)
                .map(VirtualTarget::GeneratedFile)
        })
        .or_else(|| {
            state
                .resolve_decompiled_path(&params.uri)
                .map(VirtualTarget::DecompiledAssembly)
        });
    let Some(target) = target else {
        if is_decompiled_uri(&params.uri) && state.session.semantic().is_none() {
            return Err(RpcFailure::ServerCancelled(
                "workspace compilation not ready yet".to_owned(),
            ));
        }
        return Err(RpcFailure::InvalidParams(format!(
            "unknown virtual document URI: {}",
            params.uri
        )));
    };

    let text = match target {
        VirtualTarget::DecompiledAssembly(dll_path) => {
            let session = state.session.clone();
            let res = state.run_deep(move || session.assembly(&dll_path))?;
            match res {
                Ok(surface) => surface.text.clone(),
                Err(refusal) => {
                    return Err(RpcFailure::RequestFailed(format!(
                        "failed to decompile assembly: {refusal}"
                    )));
                }
            }
        }
        VirtualTarget::GeneratedFile(path) => state
            .session
            .semantic()
            .and_then(|s| s.text(&path).map(str::to_owned))
            .or_else(|| std::fs::read_to_string(&path).ok())
            .ok_or_else(|| {
                RpcFailure::RequestFailed(format!(
                    "generated source is no longer available: {}",
                    path.display()
                ))
            })?,
    };

    state.check_cancelled(cancel)?;
    Ok(json!({ "text": text }))
}
