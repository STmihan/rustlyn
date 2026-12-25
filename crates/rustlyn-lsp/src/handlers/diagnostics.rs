//! Pull (`textDocument/diagnostic`) and push (`textDocument/publishDiagnostics`)
//! diagnostics handlers.

use lsp_types::{
    Diagnostic, DiagnosticSeverity, DiagnosticTag, DocumentDiagnosticParams,
    DocumentDiagnosticReport, DocumentDiagnosticReportResult, FullDocumentDiagnosticReport,
    NumberOrString, PublishDiagnosticsParams, RelatedFullDocumentDiagnosticReport,
    RelatedUnchangedDocumentDiagnosticReport, UnchangedDocumentDiagnosticReport,
};
use rustlyn_ide::session::FileDiagnostic;
use serde_json::Value;

use crate::position::LineIndex;
use crate::state::{CancelToken, RpcFailure, ServerState};
use crate::uri::{is_virtual_uri, parse_uri_or_fallback};

/// `textDocument/diagnostic` (LSP 3.17 pull diagnostics).
pub fn pull_diagnostics(
    state: &ServerState,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcFailure> {
    let params: DocumentDiagnosticParams =
        serde_json::from_value(params).map_err(|e| RpcFailure::InvalidParams(e.to_string()))?;
    let uri = params.text_document.uri.to_string();

    // Never emit diagnostics for virtual documents (`rustlyn-decompiled://`, `rustlyn-generated://`).
    if is_virtual_uri(&uri) {
        let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
            RelatedFullDocumentDiagnosticReport {
                related_documents: None,
                full_document_diagnostic_report: FullDocumentDiagnosticReport {
                    result_id: Some("virtual".to_owned()),
                    items: Vec::new(),
                },
            },
        ));
        return serde_json::to_value(report).map_err(|e| RpcFailure::InternalError(e.to_string()));
    }

    let (doc, expected_version) = state.resolve_doc(&uri)?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let compile_gen = state.compile_gen();
    let result_id = format!("{compile_gen}:{}", doc.version);
    if params.previous_result_id.as_deref() == Some(result_id.as_str()) {
        let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Unchanged(
            RelatedUnchangedDocumentDiagnosticReport {
                related_documents: None,
                unchanged_document_diagnostic_report: UnchangedDocumentDiagnosticReport {
                    result_id,
                },
            },
        ));
        return serde_json::to_value(report).map_err(|e| RpcFailure::InternalError(e.to_string()));
    }

    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let res = state.run_deep(move || session.diagnostics(&path, text.as_deref()))?;
    state.check_fresh(cancel, &uri, expected_version)?;

    let items = match res {
        Ok(diags) => diags
            .items
            .into_iter()
            .map(|d| to_lsp_diagnostic(&doc.line_index, d))
            .collect(),
        Err(refusal) => match ServerState::refusal_to_retryable(&refusal) {
            Some(err) => return Err(err),
            None => Vec::new(),
        },
    };

    let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
        RelatedFullDocumentDiagnosticReport {
            related_documents: None,
            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                result_id: Some(result_id),
                items,
            },
        },
    ));
    serde_json::to_value(report).map_err(|e| RpcFailure::InternalError(e.to_string()))
}

/// Computes push diagnostics for an open document (fallback for clients that do
/// not advertise `textDocument.diagnostic`).
#[must_use]
pub fn compute_push_diagnostics(
    state: &ServerState,
    uri: &str,
) -> Option<PublishDiagnosticsParams> {
    if is_virtual_uri(uri) {
        return None;
    }
    let (doc, expected_version) = state.resolve_doc(uri).ok()?;
    let expected_version = expected_version?;
    let session = state.session.clone();
    let path = doc.path.clone();
    let text = doc.text_override();
    let found = state
        .run_deep(move || session.diagnostics(&path, text.as_deref()))
        .ok()?
        .ok()?;
    // Drop if document changed while computing.
    if state.docs.version(uri) != Some(expected_version) {
        return None;
    }
    let diagnostics = found
        .items
        .into_iter()
        .map(|d| to_lsp_diagnostic(&doc.line_index, d))
        .collect();
    Some(PublishDiagnosticsParams {
        uri: parse_uri_or_fallback(uri),
        diagnostics,
        version: Some(doc.version),
    })
}

fn to_lsp_diagnostic(line_index: &LineIndex, item: FileDiagnostic) -> Diagnostic {
    let severity = match item.severity {
        3 => DiagnosticSeverity::ERROR,
        2 => DiagnosticSeverity::WARNING,
        1 => DiagnosticSeverity::INFORMATION,
        _ => DiagnosticSeverity::HINT,
    };
    let mut tags = Vec::new();
    if item.unnecessary {
        tags.push(DiagnosticTag::UNNECESSARY);
    }
    if item.deprecated {
        tags.push(DiagnosticTag::DEPRECATED);
    }

    Diagnostic {
        range: line_index.utf16_span_to_range(item.start, item.length),
        severity: Some(severity),
        code: Some(NumberOrString::String(item.code)),
        code_description: None,
        source: Some("rustlyn".to_owned()),
        message: item.message,
        related_information: None,
        tags: (!tags.is_empty()).then_some(tags),
        data: None,
    }
}
