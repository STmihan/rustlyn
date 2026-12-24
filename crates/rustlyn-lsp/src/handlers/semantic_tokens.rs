//! Semantic tokens (`textDocument/semanticTokens/full` and
//! `textDocument/semanticTokens/range`).

use lsp_types::{
    SemanticToken, SemanticTokens, SemanticTokensParams, SemanticTokensRangeParams,
    SemanticTokensRangeResult, SemanticTokensResult,
};
use rustlyn_ide::session::SemanticRun;
use serde_json::Value;

use crate::caps::SemanticLegend;
use crate::position::LineIndex;
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::is_decompiled_uri;

/// `textDocument/semanticTokens/full`
pub fn full(state: &ServerState, params: Value, cancel: &CancelToken) -> Result<Value, RpcFailure> {
    let params: SemanticTokensParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_decompiled_uri(&uri) {
        let Some(tokens) = decompiled_tokens(state, &uri, None, cancel)? else {
            return Ok(Value::Null);
        };
        return serde_json::to_value(SemanticTokensResult::Tokens(tokens))
            .map_err(|e| RpcFailure::InternalError(e.to_string()));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let end = doc.line_index.utf16_len();

    let runs = compute_runs(state, &doc.path, doc.text_override(), 0, end)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let data = encode_tokens(&runs, &doc.line_index, &state.legend);
    let result = SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data,
    });
    serde_json::to_value(result).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// `textDocument/semanticTokens/range`
pub fn range(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: SemanticTokensRangeParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();
    if is_decompiled_uri(&uri) {
        let Some(tokens) = decompiled_tokens(state, &uri, Some(params.range), cancel)? else {
            return Ok(Value::Null);
        };
        return serde_json::to_value(SemanticTokensRangeResult::Tokens(tokens))
            .map_err(|e| RpcFailure::InternalError(e.to_string()));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;
    let start = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.start);
    let end = doc
        .line_index
        .position_to_utf16(&doc.text, params.range.end);

    let runs = compute_runs(state, &doc.path, doc.text_override(), start, end)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let data = encode_tokens(&runs, &doc.line_index, &state.legend);
    let result = SemanticTokensRangeResult::Tokens(SemanticTokens {
        result_id: None,
        data,
    });
    serde_json::to_value(result).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

fn decompiled_tokens(
    state: &ServerState,
    uri: &str,
    range: Option<lsp_types::Range>,
    cancel: &CancelToken,
) -> Result<Option<SemanticTokens>, RpcFailure> {
    state.check_cancelled(cancel)?;
    let Some(dll_path) = state.resolve_decompiled_path(uri) else {
        if state.session.semantic().is_none() {
            return Err(RpcFailure::ServerCancelled(
                "workspace compilation not ready yet".to_owned(),
            ));
        }
        return Ok(None);
    };

    let surface_res = state.run_deep(|| state.session.assembly(&dll_path))?;
    let surface = match surface_res {
        Ok(surface) => surface,
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => return Err(err),
            None => return Ok(None),
        },
    };
    state.check_cancelled(cancel)?;

    let line_index = LineIndex::new(&surface.text);
    let (start, end) = match range {
        Some(r) => (
            line_index.position_to_utf16(&surface.text, r.start),
            line_index.position_to_utf16(&surface.text, r.end),
        ),
        None => (0, line_index.utf16_len()),
    };

    let session = state.session.clone();
    let res = state.run_deep(move || session.assembly_semantic_tokens(&dll_path, start, end))?;
    state.check_cancelled(cancel)?;

    let runs = match res {
        Ok(runs) => runs,
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => return Err(err),
            None => Vec::new(),
        },
    };
    let data = encode_tokens(&runs, &line_index, &state.legend);
    Ok(Some(SemanticTokens {
        result_id: None,
        data,
    }))
}

fn compute_runs(
    state: &ServerState,
    path: &std::path::Path,
    text: Option<std::sync::Arc<str>>,
    start: u32,
    end: u32,
) -> Result<Vec<SemanticRun>, RpcFailure> {
    let session = state.session.clone();
    let path = path.to_path_buf();
    let res =
        state.run_deep(move || session.semantic_tokens(&path, start, end, text.as_deref()))?;
    match res {
        Ok(runs) => Ok(runs),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => Err(err),
            None => Ok(Vec::new()),
        },
    }
}

/// Converts UTF-16 `SemanticRun`s into sorted, single-line, delta-encoded LSP tokens.
fn encode_tokens(
    runs: &[SemanticRun],
    line_index: &LineIndex,
    legend: &SemanticLegend,
) -> Vec<SemanticToken> {
    struct AbsoluteToken {
        line: u32,
        start: u32,
        length: u32,
        token_type: u32,
        modifiers: u32,
    }

    let mut abs: Vec<AbsoluteToken> = Vec::with_capacity(runs.len());
    for run in runs {
        if run.length == 0 {
            continue;
        }
        let Some(token_type) = legend.token_type(run.class) else {
            continue;
        };
        let modifiers = legend.token_modifiers_bitset(run.class, run.modifiers);
        let start_pos = line_index.utf16_to_position(run.start);
        let end_pos = line_index.utf16_to_position(run.start.saturating_add(run.length));

        if start_pos.line == end_pos.line {
            let len = end_pos.character.saturating_sub(start_pos.character);
            if len > 0 {
                abs.push(AbsoluteToken {
                    line: start_pos.line,
                    start: start_pos.character,
                    length: len,
                    token_type,
                    modifiers,
                });
            }
        } else {
            // Split multi-line tokens so clients with `multilineTokenSupport: false` accept them.
            let mut offset = run.start;
            let end_offset = run.start.saturating_add(run.length);
            while offset < end_offset {
                let pos = line_index.utf16_to_position(offset);
                let next_line_pos = lsp_types::Position::new(pos.line + 1, 0);
                let chunk_end = if pos.line < end_pos.line {
                    // Advance up to the start of the next line (excluding newline).
                    let mut probe = offset + 1;
                    while probe < end_offset && line_index.utf16_to_position(probe).line == pos.line
                    {
                        probe += 1;
                    }
                    let _ = next_line_pos;
                    probe
                } else {
                    end_offset
                };
                let len = chunk_end.saturating_sub(offset);
                if len > 0 {
                    abs.push(AbsoluteToken {
                        line: pos.line,
                        start: pos.character,
                        length: len,
                        token_type,
                        modifiers,
                    });
                }
                offset = chunk_end;
            }
        }
    }

    abs.sort_by_key(|t| (t.line, t.start));

    let mut data = Vec::with_capacity(abs.len());
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for tok in abs {
        // Avoid overlapping tokens on the same line.
        if tok.line == prev_line && tok.start < prev_start {
            continue;
        }
        let delta_line = tok.line - prev_line;
        let delta_start = if delta_line == 0 {
            tok.start - prev_start
        } else {
            tok.start
        };
        data.push(SemanticToken {
            delta_line,
            delta_start,
            length: tok.length,
            token_type: tok.token_type,
            token_modifiers_bitset: tok.modifiers,
        });
        prev_line = tok.line;
        prev_start = tok.start;
    }

    data
}
