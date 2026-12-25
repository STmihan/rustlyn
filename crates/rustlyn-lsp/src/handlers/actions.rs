//! Code actions (`textDocument/codeAction`, `codeAction/resolve`) and
//! `workspace/executeCommand` (including workspace scope commands).

use std::collections::HashSet;

use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, CodeActionResponse,
    Diagnostic, ExecuteCommandParams, NumberOrString,
};
use rustlyn_ide::semantic::{ActionKind, FixAllScope};
use rustlyn_ide::session::Action;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::caps::{CMD_COVERED_FILES, CMD_COVERED_ROOTS};
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_virtual_uri;

#[derive(Serialize, Deserialize)]
struct FixAllResolveData {
    uri: String,
    code: String,
    scope: String,
    version: i32,
}

/// `textDocument/codeAction`
pub fn code_action(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: CodeActionParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_virtual_uri(&uri) {
        return Ok(serde_json::to_value(Vec::<CodeActionOrCommand>::new()).unwrap_or(Value::Null));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let start = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.start);
    let end = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.end);
    let only = params.context.only.as_deref();
    let wants_organize = only.is_some_and(|kinds| {
        kinds.iter().any(|k| {
            k.as_str() == CodeActionKind::SOURCE_ORGANIZE_IMPORTS.as_str()
                || k.as_str() == CodeActionKind::SOURCE.as_str()
        })
    });
    let wants_fix_all = only.is_none()
        || only.is_some_and(|kinds| {
            kinds.iter().any(|k| {
                k.as_str() == CodeActionKind::SOURCE_FIX_ALL.as_str()
                    || k.as_str() == CodeActionKind::SOURCE.as_str()
                    || k.as_str() == CodeActionKind::QUICKFIX.as_str()
            })
        });

    let session = state.session.clone();
    let path = doc.path.clone();
    let text_override = doc.text_override();
    let text_for_using = doc.text.clone();
    let res = state.run_deep(move || {
        let mut actions = session.code_actions(&path, start, end, text_override.as_deref())?;
        // When `source.organizeImports` is explicitly requested (e.g. optimize-on-save
        // or command palette from anywhere in the file), also probe the first `using`
        // directive so Sort/Remove Usings is always available.
        if wants_organize
            && !actions.iter().any(|a| a.kind == ActionKind::Organize)
            && let Some(using_utf16) = first_using_utf16_offset(&text_for_using)
            && let Ok(more) =
                session.code_actions(&path, using_utf16, using_utf16, text_override.as_deref())
        {
            for action in more {
                if action.kind == ActionKind::Organize {
                    actions.push(action);
                }
            }
        }
        Ok(actions)
    })?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let raw_actions = match res {
        Ok(actions) => actions,
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => return Err(err),
            None => Vec::new(),
        },
    };

    let mut out: CodeActionResponse = Vec::new();
    let mut fixable_codes: HashSet<String> = HashSet::new();

    for action in raw_actions {
        let lsp_kind = map_action_kind(action.kind);
        if !matches_only(only, &lsp_kind) {
            continue;
        }
        if let Some(code) = &action.fixes {
            fixable_codes.insert(code.clone());
        }
        out.push(CodeActionOrCommand::CodeAction(to_lsp_code_action(
            state,
            &doc.path,
            &doc.text,
            action,
            lsp_kind,
            &params.context.diagnostics,
        )));
    }

    // Offer lazy `Fix all` actions for diagnostics present in the range (resolved
    // via `codeAction/resolve` so we never pay for whole-file Fix All up front).
    if wants_fix_all && matches_only(only, &CodeActionKind::SOURCE_FIX_ALL) {
        for diag in &params.context.diagnostics {
            if let Some(NumberOrString::String(code)) = &diag.code {
                fixable_codes.insert(code.clone());
            }
        }
        let mut codes: Vec<String> = fixable_codes.into_iter().collect();
        codes.sort();
        for code in codes {
            let data = serde_json::to_value(FixAllResolveData {
                uri: uri.clone(),
                code: code.clone(),
                scope: "document".to_owned(),
                version: doc.version,
            })
            .ok();
            out.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Fix all '{code}' in document"),
                kind: Some(CodeActionKind::SOURCE_FIX_ALL),
                data,
                ..CodeAction::default()
            }));
        }
    }

    serde_json::to_value(out).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// `codeAction/resolve`
pub fn resolve(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let mut action: CodeAction =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;

    if action.edit.is_some() {
        return serde_json::to_value(action).map_err(|e| RpcFailure::InternalError(e.to_string()));
    }

    let Some(raw_data) = action.data.clone() else {
        return serde_json::to_value(action).map_err(|e| RpcFailure::InternalError(e.to_string()));
    };
    let Ok(data) = serde_json::from_value::<FixAllResolveData>(raw_data) else {
        return serde_json::to_value(action).map_err(|e| RpcFailure::InternalError(e.to_string()));
    };

    let (doc, expected_version) = state.resolve_doc(&data.uri)?;
    if expected_version.is_some_and(|v| v != data.version) {
        return Err(RpcFailure::ContentModified);
    }
    state.check_fresh(cancel, &data.uri, expected_version)?;

    let scope = match data.scope.as_str() {
        "project" => FixAllScope::Project,
        _ => FixAllScope::Document,
    };
    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let code = data.code;
    let res = state.run_deep(move || session.fix_all(&path, &code, scope, text.as_deref()))?;
    state.check_fresh(cancel, &data.uri, expected_version)?;

    if let Ok(changes) = res {
        action.edit = Some(state.changes_to_workspace_edit(&doc.path, &doc.text, &changes));
    }

    serde_json::to_value(action).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// `workspace/executeCommand`
pub fn execute_command(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: ExecuteCommandParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    state.check_cancelled(cancel)?;

    match params.command.as_str() {
        CMD_COVERED_ROOTS => Ok(json!([state.paths.root_uri()])),
        CMD_COVERED_FILES => {
            let uris: Vec<String> = params
                .arguments
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let covered: Vec<String> = uris
                .into_iter()
                .filter(|uri| {
                    state
                        .paths
                        .uri_to_session_path(uri)
                        .is_some_and(|path| state.paths.contains(&path))
                })
                .collect();
            Ok(json!(covered))
        }
        other => Err(RpcFailure::InvalidParams(format!(
            "unsupported command: {other}"
        ))),
    }
}

fn to_lsp_code_action(
    state: &ServerState,
    asked_path: &std::path::Path,
    asked_text: &str,
    action: Action,
    kind: CodeActionKind,
    context_diagnostics: &[Diagnostic],
) -> CodeAction {
    let diagnostics = action.fixes.as_deref().and_then(|code| {
        let matched: Vec<Diagnostic> = context_diagnostics
            .iter()
            .filter(|d| matches!(&d.code, Some(NumberOrString::String(c)) if c == code))
            .cloned()
            .collect();
        (!matched.is_empty()).then_some(matched)
    });

    let edit = state.changes_to_workspace_edit(asked_path, asked_text, &action.changes);
    CodeAction {
        // Keep `using Foo.Bar;` titles verbatim so client auto-import helpers can match them.
        title: action.title,
        kind: Some(kind),
        diagnostics,
        edit: Some(edit),
        is_preferred: None,
        command: None,
        disabled: None,
        data: None,
    }
}

fn map_action_kind(kind: ActionKind) -> CodeActionKind {
    match kind {
        ActionKind::QuickFix => CodeActionKind::QUICKFIX,
        ActionKind::Refactor => CodeActionKind::REFACTOR,
        ActionKind::Extract => CodeActionKind::REFACTOR_EXTRACT,
        ActionKind::Inline => CodeActionKind::REFACTOR_INLINE,
        ActionKind::Rewrite => CodeActionKind::REFACTOR_REWRITE,
        ActionKind::Organize => CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
        ActionKind::Generate => CodeActionKind::SOURCE,
    }
}

fn matches_only(only: Option<&[CodeActionKind]>, kind: &CodeActionKind) -> bool {
    let Some(only) = only else {
        return true;
    };
    if only.is_empty() {
        return true;
    }
    let k = kind.as_str();
    only.iter().any(|wanted| {
        let w = wanted.as_str();
        w.is_empty() || k == w || k.starts_with(&format!("{w}."))
    })
}

fn first_using_utf16_offset(text: &str) -> Option<u32> {
    let mut byte_offset = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("using ") {
            let leading = line.len() - trimmed.len();
            let byte = byte_offset + leading;
            return Some(text[..byte].encode_utf16().count() as u32);
        }
        byte_offset += line.len();
    }
    None
}
