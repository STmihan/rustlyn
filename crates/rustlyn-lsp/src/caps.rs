//! LSP 3.17 / 3.18 capability negotiation and semantic tokens legend.

use lsp_types::{
    CallHierarchyServerCapability, CodeActionKind, CodeActionOptions, CodeActionProviderCapability,
    CompletionOptions, DiagnosticOptions, DiagnosticServerCapabilities,
    DocumentOnTypeFormattingOptions, ExecuteCommandOptions, HoverProviderCapability,
    ImplementationProviderCapability, InlayHintServerCapabilities, OneOf, PositionEncodingKind,
    RenameOptions, SaveOptions, SelectionRangeProviderCapability, SemanticTokenModifier,
    SemanticTokenType, SemanticTokensFullOptions, SemanticTokensLegend, SemanticTokensOptions,
    SemanticTokensServerCapabilities, ServerCapabilities, SignatureHelpOptions,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, TypeDefinitionProviderCapability, WorkDoneProgressOptions,
};
use rustlyn_ide::semantic::{SemanticClass, SemanticModifiers};
use serde_json::{Value, json};

use crate::uri::{DECOMPILED_SCHEME, GENERATED_SCHEME};

/// Custom workspace command: returns workspace root URIs fully covered by the server.
pub const CMD_COVERED_ROOTS: &str = "openidea.workspace.coveredRoots";
/// Custom workspace command: filters candidate URIs to those covered by the server.
pub const CMD_COVERED_FILES: &str = "openidea.workspace.coveredFiles";

/// Client capabilities extracted from `InitializeParams`.
#[derive(Clone, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct ClientCaps {
    pub work_done_progress: bool,
    pub server_status_notification: bool,
    pub pull_diagnostics: bool,
    pub text_document_content: bool,
    pub did_change_watched_files_dynamic: bool,
    pub diagnostic_refresh: bool,
    pub semantic_tokens_refresh: bool,
    pub semantic_tokens_range: bool,
    pub inlay_hint_refresh: bool,
    pub code_lens_refresh: bool,
    pub definition_link_support: bool,
    pub hierarchical_document_symbol: bool,
    pub completion_snippet_support: bool,
    pub workspace_edit_document_changes: bool,
    pub workspace_edit_rename_resource: bool,
    pub workspace_edit_create_resource: bool,
    pub client_token_types: Vec<String>,
    pub client_token_modifiers: Vec<String>,
}

impl ClientCaps {
    /// Parses client capabilities leniently from raw `initialize` JSON params so
    /// partial or LSP 3.18 / experimental fields never fail the handshake.
    #[must_use]
    pub fn from_raw_initialize(raw_params: &Value) -> Self {
        let caps = raw_params.get("capabilities").unwrap_or(&Value::Null);
        let bool_at = |ptr: &str| caps.pointer(ptr).and_then(Value::as_bool).unwrap_or(false);

        let work_done_progress = bool_at("/window/workDoneProgress");
        let server_status_notification = bool_at("/experimental/serverStatusNotification");
        let pull_diagnostics = caps
            .pointer("/textDocument/diagnostic")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
        let text_document_content = caps
            .pointer("/workspace/textDocumentContent")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
        let did_change_watched_files_dynamic =
            bool_at("/workspace/didChangeWatchedFiles/dynamicRegistration");
        let diagnostic_refresh = bool_at("/workspace/diagnostic/refreshSupport")
            || bool_at("/workspace/diagnostics/refreshSupport");
        let semantic_tokens_refresh = bool_at("/workspace/semanticTokens/refreshSupport");
        let semantic_tokens_range = caps
            .pointer("/textDocument/semanticTokens/requests/range")
            .is_some_and(|v| matches!(v, Value::Bool(true) | Value::Object(_)));
        let inlay_hint_refresh = bool_at("/workspace/inlayHint/refreshSupport");
        let code_lens_refresh = bool_at("/workspace/codeLens/refreshSupport");
        let definition_link_support = bool_at("/textDocument/definition/linkSupport");
        let hierarchical_document_symbol =
            bool_at("/textDocument/documentSymbol/hierarchicalDocumentSymbolSupport");
        let completion_snippet_support =
            bool_at("/textDocument/completion/completionItem/snippetSupport");
        let workspace_edit_document_changes = bool_at("/workspace/workspaceEdit/documentChanges");

        let resource_ops: Vec<&str> = caps
            .pointer("/workspace/workspaceEdit/resourceOperations")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let workspace_edit_rename_resource = resource_ops.contains(&"rename");
        let workspace_edit_create_resource = resource_ops.contains(&"create");

        let string_array = |ptr: &str| -> Vec<String> {
            caps.pointer(ptr)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let client_token_types = string_array("/textDocument/semanticTokens/tokenTypes");
        let client_token_modifiers = string_array("/textDocument/semanticTokens/tokenModifiers");

        Self {
            work_done_progress,
            server_status_notification,
            pull_diagnostics,
            text_document_content,
            did_change_watched_files_dynamic,
            diagnostic_refresh,
            semantic_tokens_refresh,
            semantic_tokens_range,
            inlay_hint_refresh,
            code_lens_refresh,
            definition_link_support,
            hierarchical_document_symbol,
            completion_snippet_support,
            workspace_edit_document_changes,
            workspace_edit_rename_resource,
            workspace_edit_create_resource,
            client_token_types,
            client_token_modifiers,
        }
    }
}

/// Standard LSP 3.17 semantic token types advertised by `rustlyn-lsp`.
const STANDARD_TOKEN_TYPES: &[&str] = &[
    "namespace",
    "type",
    "class",
    "enum",
    "interface",
    "struct",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "event",
    "method",
    "keyword",
];

/// Standard LSP 3.17 semantic token modifiers advertised by `rustlyn-lsp`.
const STANDARD_TOKEN_MODIFIERS: &[&str] = &[
    "declaration",
    "readonly",
    "static",
    "deprecated",
    "abstract",
    "async",
    "modification",
    "defaultLibrary",
];

/// Negotiated semantic token legend mapping `rustlyn-ide` classes & modifiers to indices.
#[derive(Clone, Debug)]
pub struct SemanticLegend {
    pub token_types: Vec<SemanticTokenType>,
    pub token_modifiers: Vec<SemanticTokenModifier>,
    type_indices: [Option<u32>; 20],
    modifier_bits: [Option<u32>; 8],
}

impl SemanticLegend {
    /// Builds a legend filtered to types/modifiers the client understands
    /// (falling back to the full standard legend if the client sent none).
    #[must_use]
    pub fn negotiate(client_types: &[String], client_modifiers: &[String]) -> Self {
        let token_types: Vec<SemanticTokenType> = STANDARD_TOKEN_TYPES
            .iter()
            .filter(|t| client_types.is_empty() || client_types.iter().any(|c| c == *t))
            .map(|t| SemanticTokenType::new(t))
            .collect();

        let token_modifiers: Vec<SemanticTokenModifier> = STANDARD_TOKEN_MODIFIERS
            .iter()
            .filter(|m| client_modifiers.is_empty() || client_modifiers.iter().any(|c| c == *m))
            .map(|m| SemanticTokenModifier::new(m))
            .collect();

        let find_type = |candidates: &[&str]| -> Option<u32> {
            candidates.iter().find_map(|name| {
                token_types
                    .iter()
                    .position(|t| t.as_str() == *name)
                    .map(|idx| idx as u32)
            })
        };

        let find_mod = |name: &str| -> Option<u32> {
            token_modifiers
                .iter()
                .position(|m| m.as_str() == name)
                .map(|idx| 1u32 << (idx as u32))
        };

        let mut type_indices = [None; 20];
        type_indices[SemanticClass::ClassName as usize] = find_type(&["class", "type"]);
        type_indices[SemanticClass::RecordClassName as usize] = find_type(&["class", "type"]);
        type_indices[SemanticClass::StructName as usize] = find_type(&["struct", "type"]);
        type_indices[SemanticClass::RecordStructName as usize] = find_type(&["struct", "type"]);
        type_indices[SemanticClass::InterfaceName as usize] = find_type(&["interface", "type"]);
        type_indices[SemanticClass::EnumName as usize] = find_type(&["enum", "type"]);
        type_indices[SemanticClass::DelegateName as usize] = find_type(&["type", "class"]);
        type_indices[SemanticClass::TypeParameterName as usize] =
            find_type(&["typeParameter", "type"]);
        type_indices[SemanticClass::NamespaceName as usize] = find_type(&["namespace"]);
        type_indices[SemanticClass::MethodName as usize] = find_type(&["method"]);
        type_indices[SemanticClass::ExtensionMethodName as usize] = find_type(&["method"]);
        type_indices[SemanticClass::PropertyName as usize] = find_type(&["property"]);
        type_indices[SemanticClass::EventName as usize] = find_type(&["event", "property"]);
        type_indices[SemanticClass::FieldName as usize] = find_type(&["property", "variable"]);
        type_indices[SemanticClass::ConstantName as usize] = find_type(&["variable", "property"]);
        type_indices[SemanticClass::EnumMemberName as usize] =
            find_type(&["enumMember", "variable"]);
        type_indices[SemanticClass::LocalName as usize] = find_type(&["variable"]);
        type_indices[SemanticClass::ParameterName as usize] = find_type(&["parameter", "variable"]);
        type_indices[SemanticClass::LabelName as usize] = find_type(&["variable"]);
        type_indices[SemanticClass::Keyword as usize] = find_type(&["keyword"]);

        let modifier_bits = [
            find_mod("static"),
            find_mod("modification"),
            find_mod("deprecated"),
            find_mod("abstract"),
            find_mod("readonly"),
            find_mod("async"),
            find_mod("declaration"),
            find_mod("defaultLibrary"),
        ];

        Self {
            token_types,
            token_modifiers,
            type_indices,
            modifier_bits,
        }
    }

    /// Converts a `SemanticClass` to its legend index.
    #[must_use]
    pub fn token_type(&self, class: SemanticClass) -> Option<u32> {
        self.type_indices.get(class as usize).copied().flatten()
    }

    /// Converts `SemanticModifiers` into the legend bitmask.
    #[must_use]
    pub fn token_modifiers_bitset(&self, class: SemanticClass, mods: SemanticModifiers) -> u32 {
        let mut bits = 0u32;
        let flags = [
            (SemanticModifiers::STATIC, 0),
            (SemanticModifiers::REASSIGNED, 1),
            (SemanticModifiers::DEPRECATED, 2),
            (SemanticModifiers::ABSTRACT, 3),
            (SemanticModifiers::READONLY, 4),
            (SemanticModifiers::ASYNC, 5),
            (SemanticModifiers::DECLARATION, 6),
            (SemanticModifiers::DEFAULT_LIBRARY, 7),
        ];
        for (flag, idx) in flags {
            if mods.contains(flag)
                && let Some(bit) = self.modifier_bits[idx]
            {
                bits |= bit;
            }
        }
        // Constants are also marked `readonly` if not already set.
        if class == SemanticClass::ConstantName
            && let Some(bit) = self.modifier_bits[4]
        {
            bits |= bit;
        }
        bits
    }

    /// Converts to the LSP `SemanticTokensLegend` wire type.
    #[must_use]
    pub fn to_lsp(&self) -> SemanticTokensLegend {
        SemanticTokensLegend {
            token_types: self.token_types.clone(),
            token_modifiers: self.token_modifiers.clone(),
        }
    }
}

/// Builds the JSON `InitializeResult` payload, including LSP 3.18
/// `workspace.textDocumentContent` when negotiated.
#[must_use]
pub fn initialize_result_json(client: &ClientCaps, legend: &SemanticLegend) -> Value {
    let diagnostic_provider = client.pull_diagnostics.then(|| {
        DiagnosticServerCapabilities::Options(DiagnosticOptions {
            identifier: Some("rustlyn".to_owned()),
            inter_file_dependencies: true,
            workspace_diagnostics: false,
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })
    });

    let caps = ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF16),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                will_save: Some(false),
                will_save_wait_until: Some(false),
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                    include_text: Some(false),
                })),
            },
        )),
        selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            resolve_provider: Some(true),
            trigger_characters: Some(vec![
                ".".to_owned(),
                "<".to_owned(),
                "(".to_owned(),
                " ".to_owned(),
                "#".to_owned(),
            ]),
            ..CompletionOptions::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".to_owned(), ",".to_owned(), "<".to_owned()]),
            retrigger_characters: Some(vec![",".to_owned()]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        definition_provider: Some(OneOf::Left(true)),
        type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
        implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![
                CodeActionKind::QUICKFIX,
                CodeActionKind::REFACTOR,
                CodeActionKind::REFACTOR_EXTRACT,
                CodeActionKind::REFACTOR_INLINE,
                CodeActionKind::REFACTOR_REWRITE,
                CodeActionKind::SOURCE,
                CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                CodeActionKind::SOURCE_FIX_ALL,
            ]),
            resolve_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        // Intentionally do NOT advertise `code_lens_provider` for reference counts
        // (clients that display inline reference counts query `textDocument/references`).
        code_lens_provider: None,
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        document_on_type_formatting_provider: Some(DocumentOnTypeFormattingOptions {
            first_trigger_character: ";".to_owned(),
            more_trigger_character: Some(vec!["}".to_owned(), "\n".to_owned(), "#".to_owned()]),
        }),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        execute_command_provider: Some(ExecuteCommandOptions {
            commands: vec![CMD_COVERED_ROOTS.to_owned(), CMD_COVERED_FILES.to_owned()],
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: legend.to_lsp(),
                range: Some(true),
                // Prefer range-only semantic tokens for clients that support
                // `requests.range` so `rustlyn-ide` only binds visible bodies.
                full: (!client.semantic_tokens_range)
                    .then_some(SemanticTokensFullOptions::Bool(true)),
                work_done_progress_options: WorkDoneProgressOptions::default(),
            },
        )),
        inlay_hint_provider: Some(OneOf::Right(InlayHintServerCapabilities::Options(
            lsp_types::InlayHintOptions {
                resolve_provider: Some(false),
                work_done_progress_options: WorkDoneProgressOptions::default(),
            },
        ))),
        diagnostic_provider,
        call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
        ..ServerCapabilities::default()
    };

    let mut caps_json = serde_json::to_value(caps).expect("ServerCapabilities serializes");
    caps_json["typeHierarchyProvider"] = json!(true);
    if client.text_document_content {
        if !caps_json.get("workspace").is_some_and(Value::is_object) {
            caps_json["workspace"] = json!({});
        }
        caps_json["workspace"]["textDocumentContent"] = json!({
            "schemes": [DECOMPILED_SCHEME, GENERATED_SCHEME]
        });
    }

    json!({
        "capabilities": caps_json,
        "serverInfo": {
            "name": "rustlyn-lsp",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

/// File watch glob patterns registered dynamically when client supports it.
pub const WATCH_PATTERNS: &[&str] = &[
    "**/*.cs",
    "**/*.csproj",
    "**/*.sln",
    "**/*.slnx",
    "**/*.asmdef",
    "**/*.asmref",
    "**/.editorconfig",
    "Library/Bee/**/*.rsp",
    "Temp/GeneratedCode/**/*.cs",
];
