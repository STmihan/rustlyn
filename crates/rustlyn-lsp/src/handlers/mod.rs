//! Request dispatch table mapping LSP methods to handler modules.

pub mod actions;
pub mod completion;
pub mod diagnostics;
pub mod format;
pub mod hierarchy;
pub mod hover;
pub mod inlay_hints;
pub mod navigation;
pub mod rename;
pub mod semantic_tokens;
pub mod virtual_content;

use crossbeam_channel::Sender;
use lsp_server::Request;
use serde_json::Value;

use crate::scheduler::Outbound;
use crate::state::{CancelToken, RpcFailure, ServerState};

/// Dispatches an incoming LSP request to its handler on a Lane 1 worker thread.
pub(crate) fn dispatch(
    state: &ServerState,
    request: &Request,
    cancel: &CancelToken,
    outbox: &Sender<Outbound>,
) -> Result<Value, RpcFailure> {
    let params = request.params.clone();
    match request.method.as_str() {
        // Phase 1 (MVP)
        "textDocument/definition" => navigation::definition(state, params, cancel),
        "textDocument/typeDefinition" => navigation::type_definition(state, params, cancel),
        "textDocument/implementation" => navigation::implementation(state, params, cancel),
        "textDocument/references" => navigation::references(state, params, cancel, outbox),
        "textDocument/documentHighlight" => navigation::document_highlight(state, params, cancel),
        "textDocument/hover" => hover::hover(state, params, cancel),
        "textDocument/documentSymbol" => navigation::document_symbol(state, params, cancel),
        "workspace/symbol" => navigation::workspace_symbol(state, params, cancel),
        "textDocument/diagnostic" => diagnostics::pull_diagnostics(state, params, cancel),
        "workspace/textDocumentContent" => {
            virtual_content::text_document_content(state, params, cancel)
        }
        "workspace/executeCommand" => actions::execute_command(state, params, cancel),

        // Phase 2
        "textDocument/completion" => completion::completion(state, params, cancel),
        "completionItem/resolve" => completion::resolve(state, params, cancel),
        "textDocument/signatureHelp" => hover::signature_help(state, params, cancel),
        "textDocument/semanticTokens/full" => semantic_tokens::full(state, params, cancel),
        "textDocument/semanticTokens/range" => semantic_tokens::range(state, params, cancel),
        "textDocument/inlayHint" => inlay_hints::inlay_hint(state, params, cancel),
        "textDocument/prepareRename" => rename::prepare_rename(state, params, cancel),
        "textDocument/rename" => rename::rename(state, params, cancel),
        "textDocument/codeAction" => actions::code_action(state, params, cancel),
        "codeAction/resolve" => actions::resolve(state, params, cancel),

        // Phase 3
        "textDocument/prepareCallHierarchy" => {
            hierarchy::prepare_call_hierarchy(state, params, cancel)
        }
        "callHierarchy/incomingCalls" => hierarchy::incoming_calls(state, params, cancel),
        "callHierarchy/outgoingCalls" => hierarchy::outgoing_calls(state, params, cancel),
        "textDocument/prepareTypeHierarchy" => {
            hierarchy::prepare_type_hierarchy(state, params, cancel)
        }
        "typeHierarchy/supertypes" => hierarchy::supertypes(state, params, cancel),
        "typeHierarchy/subtypes" => hierarchy::subtypes(state, params, cancel),
        "textDocument/formatting" => format::formatting(state, params, cancel),
        "textDocument/rangeFormatting" => format::range_formatting(state, params, cancel),
        "textDocument/onTypeFormatting" => format::on_type_formatting(state, params, cancel),
        "textDocument/selectionRange" => format::selection_range(state, params, cancel),

        other => Err(RpcFailure::MethodNotFound(format!(
            "method not found: {other}"
        ))),
    }
}
