//! Resolving symbols inside decompiled assembly surfaces (`AssemblySurface`)
//! back to the compilation's metadata [`SymbolId`]s so Find Usages, Go to
//! Implementations, and Hover work seamlessly from decompiled `.dll` tabs.

use std::path::{Path, PathBuf};

use rustlyn_semantics::{MethodKind, RefKind, SemanticModel, SymbolId, SymbolKind, Type};

use super::Semantic;
use super::references::short_name;
use crate::decompile::{AssemblySurface, Rendered};

const TABLE_FIELD: u32 = 0x04;
const TABLE_METHOD_DEF: u32 = 0x06;
const TABLE_EVENT: u32 = 0x14;
const TABLE_PROPERTY: u32 = 0x17;

impl Semantic {
    /// Looks up the path of a referenced assembly by file stem, file name, or
    /// virtual decompiled `.cs` name (e.g. `"Newtonsoft.Json"`,
    /// `"Newtonsoft.Json.dll"`, or `"Newtonsoft.Json.cs"`).
    #[must_use]
    pub fn assembly_path(&self, stem_or_name: &str) -> Option<PathBuf> {
        let trimmed = stem_or_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let stem = lower
            .strip_suffix(".dll")
            .or_else(|| lower.strip_suffix(".exe"))
            .or_else(|| lower.strip_suffix(".cs"))
            .unwrap_or(&lower);
        if let Some(path) = self.assemblies.get(stem) {
            return Some(path.clone());
        }
        self.project
            .references
            .iter()
            .find(|path| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(stem))
                    || path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case(trimmed))
            })
            .cloned()
    }

    /// Resolves the metadata symbol at `byte_offset` in a decompiled
    /// [`AssemblySurface`], returning `(spelled_word, symbol)`.
    #[must_use]
    pub fn resolve_assembly_symbol(
        &self,
        surface: &AssemblySurface,
        dll_path: &Path,
        byte_offset: u32,
    ) -> Option<(String, SymbolId)> {
        if let Some(index) = declaration_at(&surface.declarations, byte_offset) {
            let decl = &surface.declarations[index];
            let word = slice_word(&surface.text, decl.name_start, decl.name_length)
                .unwrap_or(decl.name.as_str())
                .to_string();
            let symbol = if decl.is_type {
                self.lookup_metadata_type(&decl.name, &surface.name, dll_path)?
            } else {
                let owner_decl = surface.declarations[..index]
                    .iter()
                    .rev()
                    .find(|candidate| candidate.is_type)?;
                let owner = self.lookup_metadata_type(&owner_decl.name, &surface.name, dll_path)?;
                self.lookup_assembly_member(owner, &owner_decl.name, decl, &surface.text)?
            };
            return Some((word, symbol));
        }

        // Fallback for type names written in base lists, return types, or
        // parameter signatures inside the decompiled C# text.
        self.resolve_type_name_in_surface(surface, dll_path, byte_offset)
    }

    /// Finds the metadata `NamedType` for `metadata_name` (`Ns.Outer/Inner`,
    /// ``List`1``), preferring the assembly matching `surface_name` or
    /// `dll_path`'s stem when multiple references define the same full name.
    fn lookup_metadata_type(
        &self,
        metadata_name: &str,
        surface_name: &str,
        dll_path: &Path,
    ) -> Option<SymbolId> {
        let preferred_stem = dll_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(surface_name);

        let normalized = metadata_name.replace('/', "+");
        let (namespace_path, type_chain) = match normalized.rsplit_once('.') {
            Some((namespace, types)) => (namespace, types),
            None => ("", normalized.as_str()),
        };

        let symbols = self.compilation.symbols();
        let mut container = self.compilation.global_namespace();
        if !namespace_path.is_empty() {
            for part in namespace_path.split('.') {
                container = symbols.lookup_namespace(container, part)?;
            }
        }

        let segments: Vec<&str> = type_chain.split('+').collect();
        let mut candidates = vec![container];
        for segment in segments {
            let (name, arity) = split_arity(segment);
            let mut next = Vec::new();
            for &parent in &candidates {
                for &id in symbols.lookup(parent, name) {
                    let info = symbols.get(id);
                    if info.kind == SymbolKind::NamedType
                        && info.as_named_type().is_some_and(|d| d.arity == arity)
                        && self.compilation.is_from_metadata(id)
                    {
                        next.push(id);
                    }
                }
            }
            if next.is_empty() {
                return None;
            }
            candidates = next;
        }

        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
        // Prefer the assembly currently open in the decompiled tab.
        candidates
            .iter()
            .copied()
            .find(|&id| {
                self.compilation.assembly_of(id).is_some_and(|reference| {
                    reference.name.eq_ignore_ascii_case(surface_name)
                        || reference.name.eq_ignore_ascii_case(preferred_stem)
                })
            })
            .or_else(|| candidates.first().copied())
    }

    fn lookup_assembly_member(
        &self,
        owner: SymbolId,
        owner_metadata_name: &str,
        decl: &Rendered,
        text: &str,
    ) -> Option<SymbolId> {
        let symbols = self.compilation.symbols();
        let table = decl.token >> 24;
        let line = line_at(text, decl.name_start);

        match table {
            TABLE_FIELD => symbols
                .lookup(owner, &decl.name)
                .iter()
                .copied()
                .find(|&id| symbols.get(id).kind == SymbolKind::Field),
            TABLE_EVENT => symbols
                .lookup(owner, &decl.name)
                .iter()
                .copied()
                .find(|&id| symbols.get(id).kind == SymbolKind::Event),
            TABLE_PROPERTY => {
                let candidates: Vec<SymbolId> = symbols
                    .lookup(owner, &decl.name)
                    .iter()
                    .copied()
                    .filter(|&id| symbols.get(id).kind == SymbolKind::Property)
                    .collect();
                if candidates.len() <= 1 {
                    return candidates.first().copied();
                }
                let after = text
                    .get((decl.name_start + decl.name_length) as usize..)
                    .unwrap_or("");
                let parsed = parse_bracket_params(after);
                self.pick_best_overload(&candidates, 0, &parsed)
            }
            TABLE_METHOD_DEF => {
                let owner_simple = simple_type_name(owner_metadata_name);
                let before_on_line = before_offset_on_line(text, decl.name_start);
                let after = text
                    .get((decl.name_start + decl.name_length) as usize..)
                    .unwrap_or("");

                // Surface fallback (`Printer`) records property/event accessors
                // as `get_Prop`/`set_Prop`/`add_Evt`/`remove_Evt` methods.
                if let Some(prop_name) = decl
                    .name
                    .strip_prefix("get_")
                    .or_else(|| decl.name.strip_prefix("set_"))
                    && let Some(prop) = symbols
                        .lookup(owner, prop_name)
                        .iter()
                        .copied()
                        .find(|&id| symbols.get(id).kind == SymbolKind::Property)
                {
                    return Some(prop);
                }
                if let Some(event_name) = decl
                    .name
                    .strip_prefix("add_")
                    .or_else(|| decl.name.strip_prefix("remove_"))
                    && let Some(evt) = symbols
                        .lookup(owner, event_name)
                        .iter()
                        .copied()
                        .find(|&id| symbols.get(id).kind == SymbolKind::Event)
                {
                    return Some(evt);
                }

                let is_destructor = before_on_line.trim_end().ends_with('~');
                let is_ctor = !is_destructor
                    && (decl.name == ".ctor" || decl.name == ".cctor" || decl.name == owner_simple);

                let candidates: Vec<SymbolId> = if is_destructor {
                    symbols
                        .lookup(owner, "Finalize")
                        .iter()
                        .copied()
                        .filter(|&id| symbols.get(id).kind == SymbolKind::Method)
                        .collect()
                } else if is_ctor {
                    let wants_static = decl.name == ".cctor"
                        || (decl.name == owner_simple
                            && before_on_line
                                .split_whitespace()
                                .any(|word| word == "static"));
                    let target_kind = if wants_static {
                        MethodKind::StaticConstructor
                    } else {
                        MethodKind::Constructor
                    };
                    let ctor_name = if wants_static { ".cctor" } else { ".ctor" };
                    symbols
                        .lookup(owner, ctor_name)
                        .iter()
                        .copied()
                        .filter(|&id| {
                            symbols
                                .get(id)
                                .as_method()
                                .is_some_and(|m| m.method_kind == target_kind)
                        })
                        .collect()
                } else {
                    let mut exact: Vec<SymbolId> = symbols
                        .lookup(owner, &decl.name)
                        .iter()
                        .copied()
                        .filter(|&id| symbols.get(id).kind == SymbolKind::Method)
                        .collect();
                    if exact.is_empty() {
                        let short = short_name(&decl.name);
                        exact = symbols
                            .get(owner)
                            .members
                            .iter()
                            .copied()
                            .filter(|&id| {
                                let info = symbols.get(id);
                                info.kind == SymbolKind::Method && short_name(&info.name) == short
                            })
                            .collect();
                    }
                    exact
                };

                if candidates.len() <= 1 {
                    return candidates.first().copied();
                }

                let (arity, parsed_params) = parse_method_signature(after, line);
                self.pick_best_overload(&candidates, arity, &parsed_params)
            }
            _ => {
                // Unknown token table: match any member by name.
                symbols.lookup(owner, &decl.name).first().copied()
            }
        }
    }

    /// Selects the overload matching `(arity, parsed_params)` best.
    fn pick_best_overload(
        &self,
        candidates: &[SymbolId],
        arity: usize,
        parsed_params: &[ParsedParam],
    ) -> Option<SymbolId> {
        let symbols = self.compilation.symbols();
        let model = SemanticModel::new(&self.compilation, 0);

        let exact_shape: Vec<SymbolId> = candidates
            .iter()
            .copied()
            .filter(|&id| {
                let info = symbols.get(id);
                let (cand_arity, cand_params) = if let Some(method) = info.as_method() {
                    (method.arity, method.parameters.as_slice())
                } else if let Some(prop) = info.as_property() {
                    (0, prop.parameters.as_slice())
                } else {
                    return false;
                };
                cand_arity == arity && cand_params.len() == parsed_params.len()
            })
            .collect();

        if exact_shape.len() == 1 {
            return Some(exact_shape[0]);
        }
        let pool = if exact_shape.is_empty() {
            candidates
        } else {
            &exact_shape
        };

        pool.iter().copied().max_by_key(|&id| {
            let info = symbols.get(id);
            let params: &[SymbolId] = if let Some(method) = info.as_method() {
                &method.parameters
            } else if let Some(prop) = info.as_property() {
                &prop.parameters
            } else {
                &[]
            };
            let mut score: i32 = 0;
            if params.len() == parsed_params.len() {
                score += 100;
            }
            for (&param_id, parsed) in params.iter().zip(parsed_params) {
                let param_info = symbols.get(param_id);
                if let Some(detail) = param_info.as_parameter()
                    && detail.ref_kind == parsed.ref_kind
                {
                    score += 4;
                }
                let ty = model.type_of_symbol(param_id);
                score += type_match_score(&ty, symbols, &parsed.ty);
                if !parsed.name.is_empty() && param_info.name == parsed.name {
                    score += 2;
                }
            }
            score
        })
    }

    /// Fallback lookup when the cursor is on a type identifier in a decompiled
    /// file that is not itself a declaration (e.g. a base interface, return
    /// type, or parameter type).
    fn resolve_type_name_in_surface(
        &self,
        surface: &AssemblySurface,
        dll_path: &Path,
        byte_offset: u32,
    ) -> Option<(String, SymbolId)> {
        let (start, end) = identifier_at(&surface.text, byte_offset as usize)?;
        let ident = &surface.text[start..end];
        if is_csharp_keyword(ident) {
            return None;
        }
        let after = surface.text.get(end..).unwrap_or("");
        let arity = leading_generic_arity(after);
        let symbols = self.compilation.symbols();

        let enclosing_type = surface
            .declarations
            .iter()
            .rev()
            .find(|decl| decl.is_type && decl.name_start < byte_offset);

        // 1. Nested type inside the enclosing type.
        if let Some(owner_decl) = enclosing_type
            && let Some(owner) =
                self.lookup_metadata_type(&owner_decl.name, &surface.name, dll_path)
            && let Some(found) = lookup_unique_type(symbols, owner, ident, arity)
        {
            return Some((ident.to_string(), found));
        }

        // 2. Qualified prefix directly before `ident` (e.g. `System.IO.Stream`).
        if let Some(qualified) = qualified_prefix_before(&surface.text, start) {
            let full = if arity > 0 {
                format!("{qualified}.{ident}`{arity}")
            } else {
                format!("{qualified}.{ident}")
            };
            if let Some(found) = self.lookup_metadata_type(&full, &surface.name, dll_path) {
                return Some((ident.to_string(), found));
            }
        }

        // 3. Same namespace (and enclosing namespaces) as the enclosing type.
        if let Some(owner_decl) = enclosing_type {
            let normalized = owner_decl.name.replace('/', "+");
            if let Some((mut ns, _)) = normalized.rsplit_once('.') {
                loop {
                    if let Some(ns_id) = self.lookup_namespace_path(ns)
                        && let Some(found) = lookup_unique_type(symbols, ns_id, ident, arity)
                    {
                        return Some((ident.to_string(), found));
                    }
                    match ns.rsplit_once('.') {
                        Some((parent, _)) => ns = parent,
                        None => break,
                    }
                }
            }
        }

        // 4. `using Namespace;` directives at the top of the decompiled file.
        let mut matches = Vec::new();
        for ns in header_usings(&surface.text) {
            if let Some(ns_id) = self.lookup_namespace_path(ns) {
                for &id in symbols.lookup(ns_id, ident) {
                    let info = symbols.get(id);
                    if info.kind == SymbolKind::NamedType
                        && info.as_named_type().is_some_and(|d| d.arity == arity)
                        && !matches.contains(&id)
                    {
                        matches.push(id);
                    }
                }
            }
        }
        if matches.len() == 1 {
            return Some((ident.to_string(), matches[0]));
        }
        // Prefer a match from the same assembly when multiple namespaces match.
        let same_assembly: Vec<SymbolId> = matches
            .iter()
            .copied()
            .filter(|&id| {
                self.compilation
                    .assembly_of(id)
                    .is_some_and(|r| r.name.eq_ignore_ascii_case(&surface.name))
            })
            .collect();
        if same_assembly.len() == 1 {
            return Some((ident.to_string(), same_assembly[0]));
        }
        None
    }

    fn lookup_namespace_path(&self, path: &str) -> Option<SymbolId> {
        let symbols = self.compilation.symbols();
        let mut current = self.compilation.global_namespace();
        for part in path.split('.') {
            current = symbols.lookup_namespace(current, part)?;
        }
        Some(current)
    }
}

fn lookup_unique_type(
    symbols: &rustlyn_semantics::Symbols,
    container: SymbolId,
    name: &str,
    arity: usize,
) -> Option<SymbolId> {
    let matches: Vec<SymbolId> = symbols
        .lookup(container, name)
        .iter()
        .copied()
        .filter(|&id| {
            let info = symbols.get(id);
            info.kind == SymbolKind::NamedType
                && info.as_named_type().is_some_and(|d| d.arity == arity)
        })
        .collect();
    (matches.len() == 1).then(|| matches[0])
}

fn declaration_at(declarations: &[Rendered], byte_offset: u32) -> Option<usize> {
    // Declarations are ordered by `name_start`. Prefer a strict interior hit
    // `[start, end)`, falling back to cursor at `end`.
    let mut end_hit = None;
    for (index, decl) in declarations.iter().enumerate() {
        let start = decl.name_start;
        let end = start.saturating_add(decl.name_length);
        if byte_offset >= start && byte_offset < end {
            return Some(index);
        }
        if byte_offset == end {
            end_hit = Some(index);
        }
    }
    end_hit
}

fn slice_word(text: &str, start: u32, length: u32) -> Option<&str> {
    let start = start as usize;
    let end = start.checked_add(length as usize)?;
    text.get(start..end)
}

fn split_arity(segment: &str) -> (&str, usize) {
    match segment.rsplit_once('`') {
        Some((name, arity)) => (name, arity.parse().unwrap_or(0)),
        None => (segment, 0),
    }
}

fn simple_type_name(metadata_name: &str) -> &str {
    let tail = metadata_name
        .rsplit(['.', '/', '+'])
        .next()
        .unwrap_or(metadata_name);
    split_arity(tail).0
}

fn line_at(text: &str, offset: u32) -> &str {
    let offset = (offset as usize).min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |at| offset + at);
    &text[start..end]
}

fn before_offset_on_line(text: &str, offset: u32) -> &str {
    let offset = (offset as usize).min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    &text[start..offset]
}

#[derive(Debug)]
struct ParsedParam {
    ref_kind: RefKind,
    ty: String,
    name: String,
}

fn parse_method_signature(after_name: &str, _line: &str) -> (usize, Vec<ParsedParam>) {
    let mut rest = after_name.trim_start();
    let mut arity = 0;
    if let Some(after_open) = rest.strip_prefix('<')
        && let Some(close) = find_matching(after_open, '<', '>')
    {
        let inner = &after_open[..close];
        arity = split_top_level(inner)
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .count();
        rest = after_open[close + 1..].trim_start();
    }
    let Some(after_paren) = rest.strip_prefix('(') else {
        return (arity, Vec::new());
    };
    let Some(close) = find_matching(after_paren, '(', ')') else {
        return (arity, Vec::new());
    };
    let params = parse_param_list(&after_paren[..close]);
    (arity, params)
}

fn parse_bracket_params(after_name: &str) -> Vec<ParsedParam> {
    let Some(open) = after_name.find('[') else {
        return Vec::new();
    };
    let rest = &after_name[open + 1..];
    let Some(close) = find_matching(rest, '[', ']') else {
        return Vec::new();
    };
    parse_param_list(&rest[..close])
}

fn parse_param_list(list: &str) -> Vec<ParsedParam> {
    split_top_level(list)
        .into_iter()
        .filter_map(parse_single_param)
        .collect()
}

fn parse_single_param(raw: &str) -> Option<ParsedParam> {
    // Strip leading attributes like `[NotNull] ` and trailing default `= null`.
    let mut s = raw.trim();
    while s.starts_with('[') {
        let close = find_matching(&s[1..], '[', ']')?;
        s = s[close + 2..].trim_start();
    }
    // Strip default value `= ...` outside brackets/angles.
    if let Some(eq) = find_top_level_char(s, '=') {
        s = s[..eq].trim_end();
    }
    if s.is_empty() {
        return None;
    }

    let mut ref_kind = RefKind::None;
    loop {
        if let Some(rest) = strip_keyword(s, "this") {
            s = rest;
        } else if let Some(rest) = strip_keyword(s, "params") {
            s = rest;
        } else if let Some(rest) = strip_keyword(s, "scoped") {
            s = rest;
        } else if let Some(rest) = strip_keyword(s, "ref") {
            if let Some(ro) = strip_keyword(rest, "readonly") {
                ref_kind = RefKind::In;
                s = ro;
            } else {
                ref_kind = RefKind::Ref;
                s = rest;
            }
        } else if let Some(rest) = strip_keyword(s, "out") {
            ref_kind = RefKind::Out;
            s = rest;
        } else if let Some(rest) = strip_keyword(s, "in") {
            ref_kind = RefKind::In;
            s = rest;
        } else {
            break;
        }
    }

    // Split into `<type> <param_name>` at the last top-level whitespace.
    let mut depth = 0usize;
    let mut split_at = None;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && depth == 0 => split_at = Some(idx),
            _ => {}
        }
    }
    let (ty, name) = match split_at {
        Some(at) => (
            s[..at].trim().to_string(),
            s[at..].trim().trim_start_matches('@').to_string(),
        ),
        None => (s.trim().to_string(), String::new()),
    };
    Some(ParsedParam { ref_kind, ty, name })
}

fn strip_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    if rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn find_matching(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, ch) in text.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn find_top_level_char(text: &str, needle: char) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            c if c == needle && depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

fn split_top_level(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

fn type_match_score(ty: &Type, symbols: &rustlyn_semantics::Symbols, parsed: &str) -> i32 {
    let shown = normalize_type_text(&ty.display(symbols));
    let expected = normalize_type_text(parsed);
    if shown == expected {
        return 10;
    }
    // Strip namespace qualifications from both sides for a secondary match.
    if strip_namespaces(&shown) == strip_namespaces(&expected) {
        return 8;
    }
    // Compare outermost simple type name (e.g. `Func` vs `System.Func<T>`).
    fn head(s: &str) -> &str {
        s.split(['<', '[', '?', '*'])
            .next()
            .unwrap_or(s)
            .rsplit('.')
            .next()
            .unwrap_or(s)
    }
    if head(&shown) == head(&expected) {
        return 3;
    }
    0
}

fn normalize_type_text(text: &str) -> String {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let trimmed = compact.trim_end_matches('?');
    match trimmed {
        "System.Object" | "Object" => "object".to_string(),
        "System.String" | "String" => "string".to_string(),
        "System.Boolean" | "Boolean" => "bool".to_string(),
        "System.Byte" | "Byte" => "byte".to_string(),
        "System.SByte" | "SByte" => "sbyte".to_string(),
        "System.Int16" | "Int16" => "short".to_string(),
        "System.UInt16" | "UInt16" => "ushort".to_string(),
        "System.Int32" | "Int32" => "int".to_string(),
        "System.UInt32" | "UInt32" => "uint".to_string(),
        "System.Int64" | "Int64" => "long".to_string(),
        "System.UInt64" | "UInt64" => "ulong".to_string(),
        "System.Single" | "Single" => "float".to_string(),
        "System.Double" | "Double" => "double".to_string(),
        "System.Decimal" | "Decimal" => "decimal".to_string(),
        "System.Char" | "Char" => "char".to_string(),
        "System.Void" | "Void" => "void".to_string(),
        "System.IntPtr" | "IntPtr" => "nint".to_string(),
        "System.UIntPtr" | "UIntPtr" => "nuint".to_string(),
        other => other.to_string(),
    }
}

fn strip_namespaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if !token.is_empty() {
            let short = token.rsplit('.').next().unwrap_or(token);
            out.push_str(&normalize_type_text(short));
            token.clear();
        }
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '.' {
            token.push(ch);
        } else {
            flush(&mut token, &mut out);
            if ch != '?' {
                out.push(ch);
            }
        }
    }
    flush(&mut token, &mut out);
    out
}

fn identifier_at(text: &str, offset: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = offset.min(bytes.len());
    if pos == bytes.len() || !is_ident(bytes[pos]) {
        if pos > 0 && is_ident(bytes[pos - 1]) {
            pos -= 1;
        } else {
            return None;
        }
    }
    let mut start = pos;
    while start > 0 && is_ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = pos + 1;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }
    (!bytes[start].is_ascii_digit()).then_some((start, end))
}

fn leading_generic_arity(after: &str) -> usize {
    let rest = after.trim_start();
    let Some(after_open) = rest.strip_prefix('<') else {
        return 0;
    };
    let Some(close) = find_matching(after_open, '<', '>') else {
        return 0;
    };
    let inner = &after_open[..close];
    if inner.contains(';') || inner.contains('{') || inner.contains('\n') {
        return 0;
    }
    split_top_level(inner)
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .count()
}

fn qualified_prefix_before(text: &str, ident_start: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if ident_start < 2 || bytes[ident_start - 1] != b'.' {
        return None;
    }
    let mut start = ident_start - 1;
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    let prefix = text[start..ident_start - 1].trim_matches('.');
    (!prefix.is_empty()).then_some(prefix)
}

fn header_usings(text: &str) -> Vec<&str> {
    let mut namespaces = Vec::new();
    for line in text.lines().take(200) {
        let trimmed = line.trim();
        if trimmed.starts_with("namespace ") {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("using ")
            && let Some(ns) = rest.strip_suffix(';')
            && !ns.contains('=')
            && !ns.starts_with("static ")
        {
            namespaces.push(ns.trim());
        }
    }
    namespaces
}

fn is_csharp_keyword(word: &str) -> bool {
    matches!(
        word,
        "abstract"
            | "as"
            | "base"
            | "bool"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "checked"
            | "class"
            | "const"
            | "continue"
            | "decimal"
            | "default"
            | "delegate"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "event"
            | "explicit"
            | "extern"
            | "false"
            | "finally"
            | "fixed"
            | "float"
            | "for"
            | "foreach"
            | "get"
            | "goto"
            | "if"
            | "implicit"
            | "in"
            | "init"
            | "int"
            | "interface"
            | "internal"
            | "is"
            | "lock"
            | "long"
            | "namespace"
            | "new"
            | "null"
            | "object"
            | "operator"
            | "out"
            | "override"
            | "params"
            | "partial"
            | "private"
            | "protected"
            | "public"
            | "readonly"
            | "record"
            | "ref"
            | "return"
            | "sbyte"
            | "sealed"
            | "set"
            | "short"
            | "sizeof"
            | "stackalloc"
            | "static"
            | "string"
            | "struct"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "uint"
            | "ulong"
            | "unchecked"
            | "unsafe"
            | "ushort"
            | "using"
            | "var"
            | "virtual"
            | "void"
            | "volatile"
            | "where"
            | "while"
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use rustlyn_semantics::Compilation;
    use rustlyn_syntax::{ParseOptions, parse_with};
    use rustlyn_text::SourceText;

    use crate::decompile::AssemblySurface;
    use crate::session::{Refusal, Session};
    use crate::utf16::Utf16Map;

    fn utf16_offset_of(text: &str, needle: &str, byte_in_needle: usize) -> u32 {
        let byte = text
            .find(needle)
            .unwrap_or_else(|| panic!("needle {needle:?} not found in:\n{text}"))
            + byte_in_needle;
        Utf16Map::new(text).to_utf16(byte as u32)
    }

    /// Emits a real `.dll` with types, nested types, constructors, properties,
    /// fields, enums, overloaded methods (ordinary + generic), and an
    /// interface, writes a `.csproj` referencing it, compiles a `Session`, and
    /// verifies `assembly_path`, `assembly_references_streaming`,
    /// `assembly_implementations`, `assembly_describe`, and
    /// `assembly_documentation`.
    #[test]
    fn decompiled_assembly_supports_find_usages_implementations_and_hover() {
        let framework: Vec<(PathBuf, Arc<[u8]>)> = crate::project::framework_references(None)
            .into_iter()
            .filter_map(|path| Some((path.clone(), Arc::from(std::fs::read(&path).ok()?))))
            .collect();
        if framework.is_empty() {
            return;
        }
        let images: Vec<&[u8]> = framework.iter().map(|(_, bytes)| &bytes[..]).collect();

        let lib_source = r#"
namespace Acme.Lib
{
    public enum Mode { Fast, Safe }

    public interface IWorker
    {
        void Run(int steps);
    }

    public class Settings
    {
        public int Count;
        public string Label { get; set; }
        public Settings() { }
        public Settings(int count) { Count = count; }
    }

    public static class Convert
    {
        public static string Parse(int value) => value.ToString();
        public static string Parse(string value) => value;
        public static T Parse<T>(string value) => default;
    }
}
"#;
        let lib_comp = Compilation::create_with_references(
            vec![parse_with(
                SourceText::new("Lib.cs", lib_source),
                &ParseOptions::default(),
            )],
            &images,
        );
        let dll_bytes = rustlyn_emit::emit_library(&lib_comp, "Acme.Lib")
            .expect("library emits")
            .assembly;

        let dir = std::env::temp_dir().join(format!(
            "rustlyn-asm-nav-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let dll_path = dir.join("Acme.Lib.dll");
        std::fs::write(&dll_path, &dll_bytes).expect("write dll");
        std::fs::write(
            dir.join("Acme.Lib.xml"),
            r#"<doc><members>
<member name="T:Acme.Lib.Settings"><summary>Holds worker settings.</summary></member>
<member name="P:Acme.Lib.Settings.Label"><summary>Display label.</summary></member>
</members></doc>"#,
        )
        .expect("write xml");

        std::fs::write(
            dir.join("App.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>
  <ItemGroup><Reference Include="Acme.Lib"><HintPath>Acme.Lib.dll</HintPath></Reference></ItemGroup>
</Project>"#,
        )
        .expect("write csproj");

        let app_cs = dir.join("App.cs");
        std::fs::write(
            &app_cs,
            r#"using Acme.Lib;
namespace App
{
    public class FastWorker : IWorker
    {
        public void Run(int steps) { }
    }

    public class Program
    {
        void Use()
        {
            var s0 = new Settings();
            var s1 = new Settings(5);
            s1.Count = 7;
            s1.Label = "hi";
            var a = Convert.Parse(1);
            var b = Convert.Parse("two");
            var c = Convert.Parse<int>("three");
            var m = Mode.Safe;
            IWorker w = new FastWorker();
            w.Run(3);
        }
    }
}
"#,
        )
        .expect("write App.cs");

        let session = Session::new(&dir, None, Vec::new());
        session.compile(std::slice::from_ref(&app_cs));

        // 1. `assembly_path` resolves by stem, `.dll`, and virtual `.cs`.
        assert_eq!(session.assembly_path("Acme.Lib"), Some(dll_path.clone()));
        assert_eq!(
            session.assembly_path("Acme.Lib.dll"),
            Some(dll_path.clone())
        );
        assert_eq!(session.assembly_path("Acme.Lib.cs"), Some(dll_path.clone()));

        let surface: Arc<AssemblySurface> = session.assembly(&dll_path).expect("decompiled");

        let collect_refs = |offset: u32| -> (String, Vec<crate::session::ReferenceItem>) {
            let items = Mutex::new(Vec::new());
            let word = session
                .assembly_references_streaming(&dll_path, offset, &|| false, &|batch| {
                    assert!(!batch.is_empty());
                    items.lock().unwrap().extend_from_slice(batch);
                })
                .expect("streaming refs");
            (word, items.into_inner().unwrap())
        };

        // 2. Type `Settings` -> used in `new Settings()` and `new Settings(5)`.
        let settings_decl = surface
            .declarations
            .iter()
            .find(|d| d.is_type && d.name == "Acme.Lib.Settings")
            .expect("Settings decl");
        let settings_off = Utf16Map::new(&surface.text).to_utf16(settings_decl.name_start);
        let (word, refs) = collect_refs(settings_off);
        assert_eq!(word, "Settings");
        assert_eq!(refs.len(), 2, "{refs:?}");

        // 3. Overloaded constructor `Settings(int count)` -> only `new Settings(5)`.
        let ctor_off = utf16_offset_of(&surface.text, "Settings(int", 0);
        let (_, ctor_refs) = collect_refs(ctor_off);
        assert_eq!(ctor_refs.len(), 1, "{ctor_refs:?}");
        assert!(
            ctor_refs[0].preview.contains("new Settings(5)"),
            "{ctor_refs:?}"
        );

        // 4. Property `Label` -> `s1.Label = "hi";`
        let label_decl = surface
            .declarations
            .iter()
            .find(|d| !d.is_type && d.name == "Label")
            .expect("Label decl");
        let label_off = Utf16Map::new(&surface.text).to_utf16(label_decl.name_start);
        let (_, label_refs) = collect_refs(label_off);
        assert_eq!(label_refs.len(), 1, "{label_refs:?}");
        assert!(label_refs[0].preview.contains("s1.Label"), "{label_refs:?}");

        // 5. Overloaded methods: `Parse(int)` vs `Parse(string)` vs `Parse<T>(string)`.
        let parse_int_off = utf16_offset_of(&surface.text, "Parse(int", 0);
        let (_, parse_int_refs) = collect_refs(parse_int_off);
        assert_eq!(parse_int_refs.len(), 1, "{parse_int_refs:?}");
        assert!(
            parse_int_refs[0].preview.contains("Parse(1)"),
            "{parse_int_refs:?}"
        );

        let parse_str_off = utf16_offset_of(&surface.text, "Parse(string", 0);
        let (_, parse_str_refs) = collect_refs(parse_str_off);
        assert_eq!(parse_str_refs.len(), 1, "{parse_str_refs:?}");
        assert!(
            parse_str_refs[0].preview.contains("\"two\""),
            "{parse_str_refs:?}"
        );

        let parse_gen_off = utf16_offset_of(&surface.text, "Parse<T>(string", 0);
        let (_, parse_gen_refs) = collect_refs(parse_gen_off);
        assert_eq!(parse_gen_refs.len(), 1, "{parse_gen_refs:?}");
        assert!(
            parse_gen_refs[0].preview.contains("Parse<int>"),
            "{parse_gen_refs:?}"
        );

        // 6. Interface `IWorker` -> `assembly_implementations` finds `App.FastWorker`,
        //    and `IWorker.Run` finds both `FastWorker.Run` definition and `w.Run(3)` call!
        let worker_decl = surface
            .declarations
            .iter()
            .find(|d| d.is_type && d.name == "Acme.Lib.IWorker")
            .expect("IWorker decl");
        let worker_off = Utf16Map::new(&surface.text).to_utf16(worker_decl.name_start);
        let impls = session
            .assembly_implementations(&dll_path, worker_off)
            .expect("implementations");
        assert_eq!(impls.targets.len(), 1, "{impls:?}");
        assert_eq!(impls.targets[0].path, Path::new("App.cs"));
        assert!(impls.targets[0].name.ends_with("FastWorker"), "{impls:?}");

        let run_decl = surface
            .declarations
            .iter()
            .find(|d| !d.is_type && d.name == "Run")
            .expect("Run decl");
        let run_off = Utf16Map::new(&surface.text).to_utf16(run_decl.name_start);
        let (_, run_refs) = collect_refs(run_off);
        assert_eq!(run_refs.len(), 2, "{run_refs:?}");

        // 7. Hover: `assembly_describe` & `assembly_documentation` (with XML doc).
        let desc = session
            .assembly_describe(&dll_path, label_off)
            .expect("describe");
        assert!(desc.contains("Label"), "{desc}");
        let doc = session
            .assembly_documentation(&dll_path, settings_off)
            .expect("documentation");
        assert!(doc.signature.contains("Settings"), "{doc:?}");
        assert_eq!(doc.summary, "Holds worker settings.");

        // 8. Cancellation returns `Refusal::Cancelled` and emits no batches.
        let cancelled =
            session.assembly_references_streaming(&dll_path, settings_off, &|| true, &|_| {
                panic!("cancelled search must not emit batches")
            });
        assert_eq!(cancelled, Err(Refusal::Cancelled));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
