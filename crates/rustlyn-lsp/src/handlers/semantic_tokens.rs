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
            // Split multi-line tokens excluding `\r\n` / `\n` so clients with
            // `multilineTokenSupport: false` accept every line segment.
            let mut line = start_pos.line;
            while line <= end_pos.line {
                let start_col = if line == start_pos.line {
                    start_pos.character
                } else {
                    0
                };
                let end_col = if line == end_pos.line {
                    end_pos.character
                } else {
                    line_index
                        .line_content_utf16_len(line as usize)
                        .unwrap_or(start_col)
                };
                let len = end_col.saturating_sub(start_col);
                if len > 0 {
                    abs.push(AbsoluteToken {
                        line,
                        start: start_col,
                        length: len,
                        token_type,
                        modifiers,
                    });
                }
                if line == end_pos.line || line_index.line_utf16_start(line as usize + 1).is_none()
                {
                    break;
                }
                line += 1;
            }
        }
    }

    abs.sort_by_key(|t| (t.line, t.start));

    let mut data = Vec::with_capacity(abs.len());
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    let mut prev_end = 0u32;

    for tok in abs {
        // Avoid overlapping tokens on the same line.
        if tok.line == prev_line && tok.start < prev_end {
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
        prev_end = tok.start.saturating_add(tok.length);
    }

    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustlyn_ide::semantic::{SemanticClass, SemanticModifiers};

    #[test]
    fn multiline_tokens_exclude_crlf_and_skip_overlapping_tokens() {
        let text = "abc\r\ndefg\r\nhi";
        let index = LineIndex::new(text);
        let legend = SemanticLegend::negotiate(&[], &[]);
        let runs = vec![
            // Spans across all three lines: `abc\r\ndefg\r\nhi`.
            SemanticRun {
                start: 0,
                length: text.encode_utf16().count() as u32,
                class: SemanticClass::ClassName,
                modifiers: SemanticModifiers::empty(),
            },
            // Overlaps line 0 inside `abc` (must be skipped by `prev_end`).
            SemanticRun {
                start: 1,
                length: 2,
                class: SemanticClass::MethodName,
                modifiers: SemanticModifiers::empty(),
            },
        ];

        let encoded = encode_tokens(&runs, &index, &legend);
        assert_eq!(encoded.len(), 3, "{encoded:?}");
        assert_eq!(
            (
                encoded[0].delta_line,
                encoded[0].delta_start,
                encoded[0].length
            ),
            (0, 0, 3)
        );
        assert_eq!(
            (
                encoded[1].delta_line,
                encoded[1].delta_start,
                encoded[1].length
            ),
            (1, 0, 4)
        );
        assert_eq!(
            (
                encoded[2].delta_line,
                encoded[2].delta_start,
                encoded[2].length
            ),
            (1, 0, 2)
        );
    }
}
