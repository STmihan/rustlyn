//! Resolving symbols inside decompiled assembly surfaces (`AssemblySurface`)
//! back to the compilation's metadata [`SymbolId`]s so Find Usages, Go to
//! Implementations, and Hover work seamlessly from decompiled `.dll` tabs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rustlyn_semantics::{
    MethodKind, Modifiers, RefKind, SemanticModel, SymbolId, SymbolKind, Type, TypeKind,
};
use rustlyn_syntax::{SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTree};
use rustlyn_text::TextSpan;

use super::Semantic;
use super::classify::{SemanticClass, SemanticModifiers, SemanticToken, tokens_in};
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
                if let Some((prefix, prop_name)) = decl
                    .name
                    .strip_prefix("get_")
                    .map(|name| ("get_", name))
                    .or_else(|| decl.name.strip_prefix("set_").map(|name| ("set_", name)))
                {
                    let mut candidates: Vec<SymbolId> = symbols
                        .lookup(owner, prop_name)
                        .iter()
                        .copied()
                        .filter(|&id| symbols.get(id).kind == SymbolKind::Property)
                        .collect();
                    if candidates.is_empty() && prop_name == "Item" {
                        candidates = symbols
                            .lookup(owner, "this[]")
                            .iter()
                            .copied()
                            .filter(|&id| symbols.get(id).kind == SymbolKind::Property)
                            .collect();
                    }
                    if !candidates.is_empty() {
                        if candidates.len() == 1 {
                            return Some(candidates[0]);
                        }
                        let (_, mut parsed) = parse_method_signature(after, line);
                        if parsed.is_empty() {
                            parsed = parse_bracket_params(after);
                        } else if prefix == "set_" {
                            let _ = parsed.pop();
                        }
                        return self.pick_best_overload(&candidates, 0, &parsed);
                    }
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

        let is_attr = is_inside_attribute_list(&surface.text, start);
        let enclosing_type = surface
            .declarations
            .iter()
            .rev()
            .find(|decl| decl.is_type && decl.name_start < byte_offset);
        let attributed_type = is_attr
            .then(|| {
                surface
                    .declarations
                    .iter()
                    .find(|decl| decl.is_type && decl.name_start > byte_offset)
            })
            .flatten()
            .filter(|_| is_preceding_type_declaration(&surface.text, end));

        // 1. Nested type inside the enclosing type.
        let owner_decl = attributed_type.or(enclosing_type);
        let candidate_names: [&str; 2];
        let attr_name_owned;
        let names: &[&str] = if is_attr && !ident.ends_with("Attribute") {
            attr_name_owned = format!("{ident}Attribute");
            candidate_names = [attr_name_owned.as_str(), ident];
            &candidate_names
        } else {
            candidate_names = [ident, ""];
            &candidate_names[..1]
        };

        if let Some(owner_decl) = owner_decl
            && let Some(owner) =
                self.lookup_metadata_type(&owner_decl.name, &surface.name, dll_path)
        {
            for &name in names {
                if let Some(found) = lookup_unique_type(symbols, owner, name, arity) {
                    return Some((ident.to_string(), found));
                }
            }
        }

        // 2. Qualified prefix directly before `ident` (e.g. `System.IO.Stream`).
        if let Some(qualified) = qualified_prefix_before(&surface.text, start) {
            for &name in names {
                let full = if arity > 0 {
                    format!("{qualified}.{name}`{arity}")
                } else {
                    format!("{qualified}.{name}")
                };
                if let Some(found) = self.lookup_metadata_type(&full, &surface.name, dll_path) {
                    return Some((ident.to_string(), found));
                }
            }
        }

        // 3. Same namespace (and enclosing namespaces) as the enclosing or attributed type.
        for candidate_decl in [attributed_type, enclosing_type].into_iter().flatten() {
            let normalized = candidate_decl.name.replace('/', "+");
            if let Some((mut ns, _)) = normalized.rsplit_once('.') {
                loop {
                    if let Some(ns_id) = self.lookup_namespace_path(ns) {
                        for &name in names {
                            if let Some(found) = lookup_unique_type(symbols, ns_id, name, arity) {
                                return Some((ident.to_string(), found));
                            }
                        }
                    }
                    match ns.rsplit_once('.') {
                        Some((parent, _)) => ns = parent,
                        None => break,
                    }
                }
            }
        }

        // 4. `using Namespace;` directives at the top of the decompiled file.
        for &name in names {
            let mut matches = Vec::new();
            for ns in header_usings(&surface.text) {
                if let Some(ns_id) = self.lookup_namespace_path(ns) {
                    for &id in symbols.lookup(ns_id, name) {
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

fn is_inside_attribute_list(text: &str, start: usize) -> bool {
    let before = text.get(..start).unwrap_or("");
    let mut paren_depth = 0usize;
    let mut in_string = false;
    let mut prev = '\0';
    for ch in before.chars().rev() {
        if in_string {
            if ch == '"' && prev != '\\' {
                in_string = false;
            }
            prev = ch;
            continue;
        }
        match ch {
            '"' => in_string = true,
            ')' => paren_depth += 1,
            '(' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
            }
            '[' if paren_depth == 0 => return true,
            ']' | ';' | '{' | '}' if paren_depth == 0 => return false,
            _ => {}
        }
        prev = ch;
    }
    false
}

fn skip_bracket_list(mut s: &str) -> Option<&str> {
    let mut depth = 1usize;
    let mut in_string = false;
    let mut escape = false;
    for (idx, ch) in s.char_indices() {
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    s = &s[idx + 1..];
                    return Some(s);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_preceding_type_declaration(text: &str, end: usize) -> bool {
    let mut rest = skip_bracket_list(text.get(end..).unwrap_or("")).unwrap_or("");
    loop {
        rest = rest.trim_start();
        if let Some(after_open) = rest.strip_prefix('[')
            && let Some(after_close) = skip_bracket_list(after_open)
        {
            rest = after_close;
            continue;
        }
        let word_end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let word = &rest[..word_end];
        match word {
            "public" | "private" | "protected" | "internal" | "static" | "abstract" | "sealed"
            | "partial" | "readonly" | "ref" | "unsafe" | "new" | "file" => {
                rest = &rest[word_end..];
            }
            "class" | "struct" | "interface" | "enum" | "delegate" | "record" => return true,
            _ => return false,
        }
    }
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

// MARK: - semantic tokens for decompiled assemblies

impl Semantic {
    /// Classifies tokens intersecting `range` inside a parsed decompiled
    /// assembly (`tree` of `surface`). Only CST nodes overlapping `range` are
    /// traversed so scrolling a 1 MB+ decompiled DLL stays in the 1-3 ms range.
    #[must_use]
    pub fn assembly_semantic_tokens(
        &self,
        surface: &AssemblySurface,
        dll_path: &Path,
        tree: &SyntaxTree,
        range: TextSpan,
    ) -> Vec<SemanticToken> {
        rustlyn_semantics::parallel::deep(|| {
            let mut tokens = Vec::new();
            tokens_in(&tree.root(), range, &mut tokens);
            if tokens.is_empty() {
                return Vec::new();
            }
            let usings: Vec<SymbolId> = header_usings(&surface.text)
                .into_iter()
                .filter_map(|ns| self.lookup_namespace_path(ns))
                .collect();
            let system_ns = self.lookup_namespace_path("System");
            let mut classifier = AssemblyClassifier {
                semantic: self,
                surface,
                dll_path,
                model: SemanticModel::new(&self.compilation, 0),
                usings,
                system_ns,
                type_cache: HashMap::new(),
                owner_cache: HashMap::new(),
                scope_cache: HashMap::new(),
            };
            tokens
                .iter()
                .filter_map(|token| {
                    let (class, modifiers) = classifier.classify(token)?;
                    Some(SemanticToken {
                        span: token.span(),
                        class,
                        modifiers,
                    })
                })
                .collect()
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum ResolvedNode {
    Namespace(SymbolId),
    Type(SymbolId),
}

#[derive(Default)]
struct MemberScope {
    params: HashMap<String, Option<SymbolId>>,
    locals: HashMap<String, Option<SymbolId>>,
}

struct AssemblyClassifier<'a> {
    semantic: &'a Semantic,
    surface: &'a AssemblySurface,
    dll_path: &'a Path,
    model: SemanticModel<'a>,
    usings: Vec<SymbolId>,
    system_ns: Option<SymbolId>,
    type_cache: HashMap<(Option<SymbolId>, String, usize), Option<SymbolId>>,
    owner_cache: HashMap<TextSpan, Option<SymbolId>>,
    scope_cache: HashMap<TextSpan, MemberScope>,
}

impl AssemblyClassifier<'_> {
    fn classify(&mut self, token: &SyntaxToken) -> Option<(SemanticClass, SemanticModifiers)> {
        let kind = token.kind();
        if kind != SyntaxKind::IdentifierToken {
            return (kind.is_contextual_keyword() && kind != SyntaxKind::UnderscoreToken)
                .then_some((SemanticClass::Keyword, SemanticModifiers::empty()));
        }

        let parent = token.parent();
        let name = token.value_text();

        // 1. Direct declaration names (types, members, parameters, locals, type params).
        if let Some(classified) = self.classify_declaration(token, parent) {
            return Some(classified);
        }

        // 2. `using Ns.Sub;` and `namespace Ns.Sub` segments.
        if is_in_namespace_header(parent) {
            return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
        }

        // 3. Named arguments (`argName: value`) and `goto label;`.
        if parent.kind() == SyntaxKind::IdentifierName
            && let Some(grand) = parent.parent()
        {
            if grand.kind() == SyntaxKind::NameColon {
                return Some((SemanticClass::ParameterName, SemanticModifiers::empty()));
            }
            if grand.kind() == SyntaxKind::GotoStatement {
                return Some((SemanticClass::LabelName, SemanticModifiers::empty()));
            }
        }

        // 4. Attributes: `[Obsolete]`, `[System.Diagnostics.DebuggerStepThrough]`.
        if let Some(classified) = self.classify_in_attribute(parent, name) {
            return Some(classified);
        }

        // 5. Enclosing type parameters (`T`, `TKey`, `TValue`).
        if !is_member_access_rhs(parent) && in_scope_type_params(parent).contains(name) {
            return Some((SemanticClass::TypeParameterName, SemanticModifiers::empty()));
        }

        // 6. Member access RHS (`lhs.Member`, `lhs?.Member`, `lhs->Member`).
        if let Some((access, lhs)) = member_access_lhs(parent) {
            return self.classify_member_access(parent, &access, &lhs, name);
        }

        // 7. Dotted qualified names (`System.Collections.Generic.List<T>`, `Outer.Inner`).
        if matches!(
            parent.kind(),
            SyntaxKind::IdentifierName | SyntaxKind::GenericName
        ) && let Some(classified) = self.classify_qualified_or_type(parent, name)
        {
            return Some(classified);
        }

        // 8. Standalone identifiers inside method/property/ctor bodies.
        self.classify_expression_ident(parent, name)
    }

    fn classify_declaration(
        &mut self,
        token: &SyntaxToken,
        parent: &SyntaxNode,
    ) -> Option<(SemanticClass, SemanticModifiers)> {
        let is_own_name = |node: &SyntaxNode| {
            node.child_tokens()
                .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                .is_some_and(|first| first.span() == token.span())
        };
        let lib = SemanticModifiers::DECLARATION.with(SemanticModifiers::DEFAULT_LIBRARY, true);

        match parent.kind() {
            SyntaxKind::ClassDeclaration if is_own_name(parent) => Some((
                SemanticClass::ClassName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::RecordDeclaration if is_own_name(parent) => Some((
                SemanticClass::RecordClassName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::StructDeclaration if is_own_name(parent) => Some((
                SemanticClass::StructName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::RecordStructDeclaration if is_own_name(parent) => Some((
                SemanticClass::RecordStructName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::InterfaceDeclaration if is_own_name(parent) => Some((
                SemanticClass::InterfaceName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::EnumDeclaration if is_own_name(parent) => Some((
                SemanticClass::EnumName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::DelegateDeclaration if is_own_name(parent) => Some((
                SemanticClass::DelegateName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::TypeParameter if is_own_name(parent) => Some((
                SemanticClass::TypeParameterName,
                SemanticModifiers::DECLARATION,
            )),
            SyntaxKind::MethodDeclaration if is_own_name(parent) => {
                let is_ext = parent
                    .child_of_kind(SyntaxKind::ParameterList)
                    .and_then(|list| list.children().next())
                    .is_some_and(|first| {
                        first
                            .child_tokens()
                            .any(|t| t.kind() == SyntaxKind::ThisKeyword)
                    });
                let class = if is_ext {
                    SemanticClass::ExtensionMethodName
                } else {
                    SemanticClass::MethodName
                };
                Some((class, lib_modifiers_from_node(parent, lib)))
            }
            SyntaxKind::ConstructorDeclaration | SyntaxKind::DestructorDeclaration
                if is_own_name(parent) =>
            {
                let class = enclosing_type_node(parent).map_or(SemanticClass::ClassName, |ty| {
                    match ty.kind() {
                        SyntaxKind::StructDeclaration => SemanticClass::StructName,
                        SyntaxKind::RecordDeclaration => SemanticClass::RecordClassName,
                        SyntaxKind::RecordStructDeclaration => SemanticClass::RecordStructName,
                        _ => SemanticClass::ClassName,
                    }
                });
                Some((class, lib_modifiers_from_node(parent, lib)))
            }
            SyntaxKind::PropertyDeclaration if is_own_name(parent) => Some((
                SemanticClass::PropertyName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::EventDeclaration if is_own_name(parent) => Some((
                SemanticClass::EventName,
                lib_modifiers_from_node(parent, lib),
            )),
            SyntaxKind::EnumMemberDeclaration if is_own_name(parent) => Some((
                SemanticClass::EnumMemberName,
                lib.with(SemanticModifiers::STATIC, true)
                    .with(SemanticModifiers::READONLY, true),
            )),
            SyntaxKind::Parameter if is_own_name(parent) => {
                Some((SemanticClass::ParameterName, SemanticModifiers::DECLARATION))
            }
            SyntaxKind::LocalFunctionStatement if is_own_name(parent) => Some((
                SemanticClass::MethodName,
                lib_modifiers_from_node(parent, SemanticModifiers::DECLARATION),
            )),
            SyntaxKind::ForEachStatement
            | SyntaxKind::CatchDeclaration
            | SyntaxKind::SingleVariableDesignation
                if is_own_name(parent) =>
            {
                Some((SemanticClass::LocalName, SemanticModifiers::DECLARATION))
            }
            SyntaxKind::LabeledStatement if is_own_name(parent) => {
                Some((SemanticClass::LabelName, SemanticModifiers::DECLARATION))
            }
            SyntaxKind::VariableDeclarator if is_own_name(parent) => {
                let grand = parent.parent().and_then(|decl| decl.parent());
                match grand.map(SyntaxNode::kind) {
                    Some(SyntaxKind::FieldDeclaration) => {
                        let field = grand.unwrap();
                        let is_const = has_modifier_token(field, SyntaxKind::ConstKeyword);
                        let class = if is_const {
                            SemanticClass::ConstantName
                        } else {
                            SemanticClass::FieldName
                        };
                        let mods = lib_modifiers_from_node(field, lib)
                            .with(SemanticModifiers::STATIC, is_const)
                            .with(SemanticModifiers::READONLY, is_const);
                        Some((class, mods))
                    }
                    Some(SyntaxKind::EventFieldDeclaration) => {
                        let evt = grand.unwrap();
                        Some((SemanticClass::EventName, lib_modifiers_from_node(evt, lib)))
                    }
                    _ => {
                        let is_const = parent
                            .parent()
                            .and_then(|v| v.parent())
                            .is_some_and(|stmt| has_modifier_token(stmt, SyntaxKind::ConstKeyword));
                        let class = if is_const {
                            SemanticClass::ConstantName
                        } else {
                            SemanticClass::LocalName
                        };
                        Some((
                            class,
                            SemanticModifiers::DECLARATION
                                .with(SemanticModifiers::READONLY, is_const),
                        ))
                    }
                }
            }
            _ => None,
        }
    }

    fn classify_in_attribute(
        &mut self,
        parent: &SyntaxNode,
        name: &str,
    ) -> Option<(SemanticClass, SemanticModifiers)> {
        let attr = parent
            .ancestors()
            .find(|node| node.kind() == SyntaxKind::Attribute)?;
        // Only classify the attribute's name (first child of `Attribute`), not its arguments.
        let attr_name = attr.children().next()?;
        if !attr_name.span().contains_span(parent.span()) {
            return None;
        }
        // Prefix of a qualified attribute name (e.g. `System.Diagnostics` in
        // `[System.Diagnostics.DebuggerStepThrough]`).
        if let Some(grand) = parent.parent()
            && grand.kind() == SyntaxKind::QualifiedName
            && grand.children().next().as_ref() == Some(parent)
        {
            if let Some(resolved) = self.resolve_qualified_chain(parent) {
                return Some(self.classify_resolved_node(resolved));
            }
            return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
        }
        let arity = generic_arity_of_node(parent);
        let owner = self.enclosing_owner_symbol(parent);
        let attr_sym = self
            .resolve_type_symbol(owner, &format!("{name}Attribute"), arity)
            .or_else(|| self.resolve_type_symbol(owner, name, arity));
        if let Some(symbol) = attr_sym {
            return Some(self.classify_symbol(symbol, false));
        }
        Some((SemanticClass::ClassName, SemanticModifiers::DEFAULT_LIBRARY))
    }

    fn classify_member_access(
        &mut self,
        parent: &SyntaxNode,
        access: &SyntaxNode,
        lhs: &SyntaxNode,
        name: &str,
    ) -> Option<(SemanticClass, SemanticModifiers)> {
        let is_call = access.parent().is_some_and(|p| {
            p.kind() == SyntaxKind::InvocationExpression
                && p.children().next().as_ref() == Some(access)
        });

        if let Some(resolved) = self.resolve_expr_or_type(lhs) {
            match resolved {
                ResolvedNode::Namespace(ns) => {
                    let symbols = self.semantic.compilation.symbols();
                    let arity = generic_arity_of_node(parent);
                    if let Some(ty) = lookup_unique_type(symbols, ns, name, arity) {
                        return Some(self.classify_symbol(ty, false));
                    }
                    if arity == 0 && symbols.lookup_namespace(ns, name).is_some() {
                        return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
                    }
                }
                ResolvedNode::Type(ty) => {
                    if let Some(member) = self.lookup_member_in_hierarchy(ty, name, is_call) {
                        return Some(self.classify_symbol(member, is_call));
                    }
                }
            }
        }

        if is_call {
            return Some((SemanticClass::MethodName, SemanticModifiers::empty()));
        }
        None
    }

    fn classify_qualified_or_type(
        &mut self,
        parent: &SyntaxNode,
        name: &str,
    ) -> Option<(SemanticClass, SemanticModifiers)> {
        // Part of a `QualifiedName` (`A.B.C`).
        if let Some(grand) = parent.parent()
            && grand.kind() == SyntaxKind::QualifiedName
        {
            let target = if grand.children().last().as_ref() == Some(parent) {
                grand
            } else {
                parent
            };
            if let Some(resolved) = self.resolve_qualified_chain(target) {
                return Some(self.classify_resolved_node(resolved));
            }
            if grand.children().next().as_ref() == Some(parent) {
                return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
            }
        }

        // Alias-qualified (`global::Foo`): `global` is keyword/namespace.
        if let Some(grand) = parent.parent()
            && grand.kind() == SyntaxKind::AliasQualifiedName
        {
            if grand.children().next().as_ref() == Some(parent) {
                return Some((SemanticClass::Keyword, SemanticModifiers::empty()));
            }
            if let Some(resolved) = self.resolve_qualified_chain(grand) {
                return Some(self.classify_resolved_node(resolved));
            }
        }

        if is_in_type_position(parent) {
            let arity = generic_arity_of_node(parent);
            let owner = self.enclosing_owner_symbol(parent);
            if let Some(sym) = self.resolve_type_symbol(owner, name, arity) {
                return Some(self.classify_symbol(sym, false));
            }
            if arity == 0 && self.lookup_namespace_in_scope(owner, name).is_some() {
                return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
            }
        }
        None
    }

    fn classify_expression_ident(
        &mut self,
        parent: &SyntaxNode,
        name: &str,
    ) -> Option<(SemanticClass, SemanticModifiers)> {
        if !matches!(
            parent.kind(),
            SyntaxKind::IdentifierName | SyntaxKind::GenericName
        ) {
            return None;
        }
        let is_call = parent.parent().is_some_and(|p| {
            p.kind() == SyntaxKind::InvocationExpression
                && p.children().next().as_ref() == Some(parent)
        });
        let owner = self.enclosing_owner_symbol(parent);

        if is_call {
            if let Some(owner_ty) = owner
                && let Some(member) = self.lookup_member_in_hierarchy(owner_ty, name, true)
            {
                return Some(self.classify_symbol(member, true));
            }
            return Some((SemanticClass::MethodName, SemanticModifiers::empty()));
        }

        // Check enclosing member's parameters and locals.
        if let Some(member_node) = enclosing_member_node(parent) {
            let scope = self.member_scope(&member_node);
            if scope.params.contains_key(name) {
                return Some((SemanticClass::ParameterName, SemanticModifiers::empty()));
            }
            if scope.locals.contains_key(name) {
                return Some((SemanticClass::LocalName, SemanticModifiers::empty()));
            }
        }

        // Check enclosing type's members (fields, properties, events, methods, nested types).
        if let Some(owner_ty) = owner
            && let Some(member) = self.lookup_member_in_hierarchy(owner_ty, name, false)
        {
            return Some(self.classify_symbol(member, false));
        }

        // Check types and namespaces in scope (e.g. `JsonConvert.DeserializeObject`,
        // `StringComparison.Ordinal`, `System.Math.Max`).
        let arity = generic_arity_of_node(parent);
        if let Some(sym) = self.resolve_type_symbol(owner, name, arity) {
            return Some(self.classify_symbol(sym, false));
        }
        if arity == 0 && self.lookup_namespace_in_scope(owner, name).is_some() {
            return Some((SemanticClass::NamespaceName, SemanticModifiers::empty()));
        }
        None
    }

    fn resolve_expr_or_type(&mut self, node: &SyntaxNode) -> Option<ResolvedNode> {
        match node.kind() {
            SyntaxKind::ThisExpression => self.enclosing_owner_symbol(node).map(ResolvedNode::Type),
            SyntaxKind::BaseExpression => {
                let owner = self.enclosing_owner_symbol(node)?;
                let base = self
                    .model
                    .base_types_of(owner)
                    .into_iter()
                    .find_map(|ty| ty.symbol())?;
                Some(ResolvedNode::Type(base))
            }
            SyntaxKind::ParenthesizedExpression => {
                let inner = node.children().next()?;
                self.resolve_expr_or_type(&inner)
            }
            SyntaxKind::IdentifierName | SyntaxKind::GenericName => {
                let ident = first_ident_text(node)?;
                let arity = generic_arity_of_node(node);
                let owner = self.enclosing_owner_symbol(node);

                // Local variable or parameter of the enclosing member.
                if arity == 0
                    && let Some(member_node) = enclosing_member_node(node)
                {
                    let scope = self.member_scope(&member_node);
                    if let Some(ty) = scope
                        .params
                        .get(ident.as_str())
                        .or_else(|| scope.locals.get(ident.as_str()))
                    {
                        return (*ty).map(ResolvedNode::Type);
                    }
                }
                // Member of the enclosing type (field/property).
                if arity == 0
                    && let Some(owner_ty) = owner
                    && let Some(member) = self.lookup_member_in_hierarchy(owner_ty, &ident, false)
                {
                    let kind = self.semantic.compilation.symbols().get(member).kind;
                    if kind == SymbolKind::NamedType {
                        return Some(ResolvedNode::Type(member));
                    }
                    if matches!(kind, SymbolKind::Field | SymbolKind::Property) {
                        return self
                            .model
                            .type_of_symbol(member)
                            .symbol()
                            .map(ResolvedNode::Type);
                    }
                }
                // Type or namespace in scope.
                if let Some(sym) = self.resolve_type_symbol(owner, &ident, arity) {
                    return Some(ResolvedNode::Type(sym));
                }
                if arity == 0
                    && let Some(ns) = self.lookup_namespace_in_scope(owner, &ident)
                {
                    return Some(ResolvedNode::Namespace(ns));
                }
                None
            }
            SyntaxKind::SimpleMemberAccessExpression
            | SyntaxKind::PointerMemberAccessExpression
            | SyntaxKind::QualifiedName => {
                let left = node.children().next()?;
                let right = node.children().last()?;
                if left == right {
                    return None;
                }
                let rname = first_ident_text(&right)?;
                let rarity = generic_arity_of_node(&right);
                match self.resolve_expr_or_type(&left)? {
                    ResolvedNode::Namespace(ns) => {
                        let symbols = self.semantic.compilation.symbols();
                        if let Some(ty) = lookup_unique_type(symbols, ns, &rname, rarity) {
                            return Some(ResolvedNode::Type(ty));
                        }
                        if rarity == 0
                            && let Some(sub) = symbols.lookup_namespace(ns, &rname)
                        {
                            return Some(ResolvedNode::Namespace(sub));
                        }
                        None
                    }
                    ResolvedNode::Type(ty) => {
                        let member = self.lookup_member_in_hierarchy(ty, &rname, false)?;
                        let kind = self.semantic.compilation.symbols().get(member).kind;
                        if kind == SymbolKind::NamedType {
                            Some(ResolvedNode::Type(member))
                        } else if matches!(kind, SymbolKind::Field | SymbolKind::Property) {
                            self.model
                                .type_of_symbol(member)
                                .symbol()
                                .map(ResolvedNode::Type)
                        } else {
                            None
                        }
                    }
                }
            }
            SyntaxKind::ObjectCreationExpression => {
                let ty_node = node.children().find(|c| c.kind().is_type_node())?;
                self.resolve_type_syntax(&ty_node).map(ResolvedNode::Type)
            }
            SyntaxKind::PredefinedType => {
                let kw = node.first_token()?;
                let meta = predefined_metadata_name(kw.text())?;
                self.semantic
                    .compilation
                    .type_by_metadata_name(meta)
                    .map(ResolvedNode::Type)
            }
            _ => None,
        }
    }

    fn resolve_qualified_chain(&mut self, node: &SyntaxNode) -> Option<ResolvedNode> {
        match node.kind() {
            SyntaxKind::QualifiedName => {
                let left = node.children().next()?;
                let right = node.children().last()?;
                let rname = first_ident_text(&right)?;
                let rarity = generic_arity_of_node(&right);
                match self.resolve_qualified_chain(&left)? {
                    ResolvedNode::Namespace(ns) => {
                        let symbols = self.semantic.compilation.symbols();
                        if let Some(ty) = lookup_unique_type(symbols, ns, &rname, rarity) {
                            return Some(ResolvedNode::Type(ty));
                        }
                        if rarity == 0
                            && let Some(sub) = symbols.lookup_namespace(ns, &rname)
                        {
                            return Some(ResolvedNode::Namespace(sub));
                        }
                        None
                    }
                    ResolvedNode::Type(ty) => {
                        let symbols = self.semantic.compilation.symbols();
                        lookup_unique_type(symbols, ty, &rname, rarity).map(ResolvedNode::Type)
                    }
                }
            }
            SyntaxKind::AliasQualifiedName => {
                let right = node.children().last()?;
                let rname = first_ident_text(&right)?;
                let rarity = generic_arity_of_node(&right);
                let symbols = self.semantic.compilation.symbols();
                let global = self.semantic.compilation.global_namespace();
                if let Some(ty) = lookup_unique_type(symbols, global, &rname, rarity) {
                    return Some(ResolvedNode::Type(ty));
                }
                if rarity == 0
                    && let Some(ns) = symbols.lookup_namespace(global, &rname)
                {
                    return Some(ResolvedNode::Namespace(ns));
                }
                None
            }
            SyntaxKind::IdentifierName | SyntaxKind::GenericName => {
                let name = first_ident_text(node)?;
                let arity = generic_arity_of_node(node);
                let owner = self.enclosing_owner_symbol(node);
                if arity == 0
                    && let Some(ns) = self.lookup_namespace_in_scope(owner, &name)
                {
                    return Some(ResolvedNode::Namespace(ns));
                }
                self.resolve_type_symbol(owner, &name, arity)
                    .map(ResolvedNode::Type)
            }
            _ => None,
        }
    }

    fn resolve_type_syntax(&mut self, node: &SyntaxNode) -> Option<SymbolId> {
        match node.kind() {
            SyntaxKind::NullableType
            | SyntaxKind::ArrayType
            | SyntaxKind::PointerType
            | SyntaxKind::RefType => {
                let inner = node.children().next()?;
                self.resolve_type_syntax(&inner)
            }
            SyntaxKind::PredefinedType => {
                let kw = node.first_token()?;
                let meta = predefined_metadata_name(kw.text())?;
                self.semantic.compilation.type_by_metadata_name(meta)
            }
            SyntaxKind::QualifiedName | SyntaxKind::AliasQualifiedName => {
                match self.resolve_qualified_chain(node)? {
                    ResolvedNode::Type(ty) => Some(ty),
                    ResolvedNode::Namespace(_) => None,
                }
            }
            SyntaxKind::IdentifierName | SyntaxKind::GenericName => {
                let name = first_ident_text(node)?;
                let arity = generic_arity_of_node(node);
                let owner = self.enclosing_owner_symbol(node);
                self.resolve_type_symbol(owner, &name, arity)
            }
            _ => None,
        }
    }

    fn enclosing_owner_symbol(&mut self, node: &SyntaxNode) -> Option<SymbolId> {
        let ty_node = enclosing_type_node(node)?;
        let span = ty_node.span();
        if let Some(&cached) = self.owner_cache.get(&span) {
            return cached;
        }
        let offset = ty_node
            .child_tokens()
            .find(|t| t.kind() == SyntaxKind::IdentifierToken)
            .map_or(span.start(), |t| t.span().start());
        let resolved = declaration_at(&self.surface.declarations, offset).and_then(|idx| {
            let decl = &self.surface.declarations[idx];
            decl.is_type.then(|| {
                self.semantic
                    .lookup_metadata_type(&decl.name, &self.surface.name, self.dll_path)
            })?
        });
        self.owner_cache.insert(span, resolved);
        resolved
    }

    fn member_scope(&mut self, member: &SyntaxNode) -> &MemberScope {
        let span = member.span();
        if !self.scope_cache.contains_key(&span) {
            let mut scope = MemberScope::default();
            // Parameters from the member's own parameter list.
            if let Some(params) = member.child_of_kind(SyntaxKind::ParameterList) {
                for param in params
                    .children()
                    .filter(|c| c.kind() == SyntaxKind::Parameter)
                {
                    if let Some(name) = param
                        .child_tokens()
                        .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                    {
                        let ty = param
                            .children()
                            .find(|c| c.kind().is_type_node())
                            .and_then(|t| self.resolve_type_syntax(&t));
                        scope.params.insert(name.value_text().to_string(), ty);
                    }
                }
            }
            // Local declarations inside the member body.
            for desc in member.descendants() {
                match desc.kind() {
                    SyntaxKind::VariableDeclaration => {
                        let parent_kind = desc.parent().map(|p| p.kind());
                        if matches!(
                            parent_kind,
                            Some(SyntaxKind::FieldDeclaration | SyntaxKind::EventFieldDeclaration)
                        ) {
                            continue;
                        }
                        let ty = desc
                            .children()
                            .find(|c| c.kind().is_type_node())
                            .and_then(|t| self.resolve_type_syntax(&t));
                        for var in desc
                            .children()
                            .filter(|c| c.kind() == SyntaxKind::VariableDeclarator)
                        {
                            if let Some(name) = var
                                .child_tokens()
                                .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                            {
                                scope.locals.insert(name.value_text().to_string(), ty);
                            }
                        }
                    }
                    SyntaxKind::ForEachStatement => {
                        if let Some(name) = desc
                            .child_tokens()
                            .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                        {
                            let ty = desc
                                .children()
                                .find(|c| c.kind().is_type_node())
                                .and_then(|t| self.resolve_type_syntax(&t));
                            scope.locals.insert(name.value_text().to_string(), ty);
                        }
                    }
                    SyntaxKind::CatchDeclaration => {
                        if let Some(name) = desc
                            .child_tokens()
                            .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                        {
                            let ty = desc
                                .children()
                                .find(|c| c.kind().is_type_node())
                                .and_then(|t| self.resolve_type_syntax(&t));
                            scope.locals.insert(name.value_text().to_string(), ty);
                        }
                    }
                    SyntaxKind::SingleVariableDesignation => {
                        if let Some(name) = desc
                            .child_tokens()
                            .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                        {
                            scope.locals.insert(name.value_text().to_string(), None);
                        }
                    }
                    _ => {}
                }
            }
            self.scope_cache.insert(span, scope);
        }
        self.scope_cache.get(&span).expect("inserted above")
    }

    fn resolve_type_symbol(
        &mut self,
        owner: Option<SymbolId>,
        name: &str,
        arity: usize,
    ) -> Option<SymbolId> {
        let key = (owner, name.to_string(), arity);
        if let Some(&cached) = self.type_cache.get(&key) {
            return cached;
        }
        let found = self.resolve_type_symbol_uncached(owner, name, arity);
        self.type_cache.insert(key, found);
        found
    }

    fn resolve_type_symbol_uncached(
        &self,
        owner: Option<SymbolId>,
        name: &str,
        arity: usize,
    ) -> Option<SymbolId> {
        let symbols = self.semantic.compilation.symbols();

        // 1. Nested types of enclosing type (and outer enclosing types / base types).
        if let Some(mut container) = owner {
            loop {
                let info = symbols.get(container);
                if info.kind == SymbolKind::NamedType {
                    if let Some(found) = lookup_unique_type(symbols, container, name, arity) {
                        return Some(found);
                    }
                } else if info.kind == SymbolKind::Namespace {
                    if let Some(found) = lookup_unique_type(symbols, container, name, arity) {
                        return Some(found);
                    }
                    if info.name.is_empty() {
                        break;
                    }
                }
                match info.container {
                    Some(parent) => container = parent,
                    None => break,
                }
            }
        }

        // 2. File-header `using` namespaces.
        let mut matches = Vec::new();
        for &ns in &self.usings {
            for &id in symbols.lookup(ns, name) {
                let info = symbols.get(id);
                if info.kind == SymbolKind::NamedType
                    && info.as_named_type().is_some_and(|d| d.arity == arity)
                    && !matches.contains(&id)
                {
                    matches.push(id);
                }
            }
        }
        if matches.len() == 1 {
            return Some(matches[0]);
        }
        if matches.len() > 1 {
            if let Some(same_asm) = matches.iter().copied().find(|&id| {
                self.semantic
                    .compilation
                    .assembly_of(id)
                    .is_some_and(|r| r.name.eq_ignore_ascii_case(&self.surface.name))
            }) {
                return Some(same_asm);
            }
            return matches.first().copied();
        }

        // 3. `System` namespace fallback.
        if let Some(sys) = self.system_ns
            && let Some(found) = lookup_unique_type(symbols, sys, name, arity)
        {
            return Some(found);
        }
        None
    }

    fn lookup_namespace_in_scope(&self, owner: Option<SymbolId>, name: &str) -> Option<SymbolId> {
        let symbols = self.semantic.compilation.symbols();
        if let Some(mut container) = owner {
            loop {
                let info = symbols.get(container);
                if info.kind == SymbolKind::Namespace {
                    if let Some(found) = symbols.lookup_namespace(container, name) {
                        return Some(found);
                    }
                    if info.name.is_empty() {
                        break;
                    }
                }
                match info.container {
                    Some(parent) => container = parent,
                    None => break,
                }
            }
        }
        let global = self.semantic.compilation.global_namespace();
        symbols.lookup_namespace(global, name)
    }

    fn lookup_member_in_hierarchy(
        &self,
        ty: SymbolId,
        name: &str,
        prefer_method: bool,
    ) -> Option<SymbolId> {
        let symbols = self.semantic.compilation.symbols();
        let mut queue = vec![ty];
        let mut seen = HashSet::from([ty]);
        while let Some(current) = queue.pop() {
            let entries = symbols.lookup(current, name);
            if !entries.is_empty() {
                if prefer_method
                    && let Some(&m) = entries
                        .iter()
                        .find(|&&id| symbols.get(id).kind == SymbolKind::Method)
                {
                    return Some(m);
                }
                if let Some(&chosen) = entries.iter().find(|&&id| {
                    matches!(
                        symbols.get(id).kind,
                        SymbolKind::Field
                            | SymbolKind::Property
                            | SymbolKind::Event
                            | SymbolKind::Method
                            | SymbolKind::NamedType
                    )
                }) {
                    return Some(chosen);
                }
            }
            for base in self.model.base_types_of(current) {
                if let Some(base_sym) = base.symbol()
                    && seen.insert(base_sym)
                {
                    queue.push(base_sym);
                }
            }
        }
        None
    }

    fn classify_resolved_node(&self, resolved: ResolvedNode) -> (SemanticClass, SemanticModifiers) {
        match resolved {
            ResolvedNode::Namespace(_) => {
                (SemanticClass::NamespaceName, SemanticModifiers::empty())
            }
            ResolvedNode::Type(ty) => self.classify_symbol(ty, false),
        }
    }

    fn classify_symbol(
        &self,
        symbol: SymbolId,
        as_call: bool,
    ) -> (SemanticClass, SemanticModifiers) {
        let compilation = &self.semantic.compilation;
        let symbols = compilation.symbols();
        let found = symbols.get(symbol);
        let in_enum = found
            .container
            .is_some_and(|c| symbols.get(c).type_kind() == Some(TypeKind::Enum));
        let is_extension = found.as_method().is_some_and(|m| m.is_extension);
        let class = match found.kind {
            SymbolKind::Namespace => SemanticClass::NamespaceName,
            SymbolKind::NamedType => match found.type_kind() {
                Some(TypeKind::Record) => SemanticClass::RecordClassName,
                Some(TypeKind::Struct) => SemanticClass::StructName,
                Some(TypeKind::RecordStruct) => SemanticClass::RecordStructName,
                Some(TypeKind::Interface) => SemanticClass::InterfaceName,
                Some(TypeKind::Enum) => SemanticClass::EnumName,
                Some(TypeKind::Delegate) => SemanticClass::DelegateName,
                Some(TypeKind::Class) | None => SemanticClass::ClassName,
            },
            SymbolKind::Method if is_extension => SemanticClass::ExtensionMethodName,
            SymbolKind::Method => SemanticClass::MethodName,
            SymbolKind::Field if in_enum => SemanticClass::EnumMemberName,
            SymbolKind::Field if found.modifiers.contains(Modifiers::CONST) => {
                SemanticClass::ConstantName
            }
            SymbolKind::Field => SemanticClass::FieldName,
            SymbolKind::Property => SemanticClass::PropertyName,
            SymbolKind::Event => SemanticClass::EventName,
            SymbolKind::Parameter => SemanticClass::ParameterName,
            SymbolKind::TypeParameter => SemanticClass::TypeParameterName,
            SymbolKind::Local => SemanticClass::LocalName,
        };
        let flags = found.modifiers;
        let is_constant =
            found.kind == SymbolKind::Field && (flags.contains(Modifiers::CONST) || in_enum);
        let is_static = !matches!(found.kind, SymbolKind::Namespace)
            && (flags.contains(Modifiers::STATIC) || (is_constant && !in_enum))
            && (!is_extension || !as_call);
        let from_metadata = compilation.is_from_metadata(symbol);
        let deprecated = from_metadata && compilation.obsolete_of(symbol).is_some();
        let modifiers = SemanticModifiers::empty()
            .with(SemanticModifiers::STATIC, is_static)
            .with(
                SemanticModifiers::ABSTRACT,
                flags.contains(Modifiers::ABSTRACT),
            )
            .with(
                SemanticModifiers::READONLY,
                flags.contains(Modifiers::READONLY) || is_constant,
            )
            .with(SemanticModifiers::ASYNC, flags.contains(Modifiers::ASYNC))
            .with(SemanticModifiers::DEFAULT_LIBRARY, from_metadata)
            .with(SemanticModifiers::DEPRECATED, deprecated);
        (class, modifiers)
    }
}

fn lib_modifiers_from_node(node: &SyntaxNode, base: SemanticModifiers) -> SemanticModifiers {
    base.with(
        SemanticModifiers::STATIC,
        has_modifier_token(node, SyntaxKind::StaticKeyword),
    )
    .with(
        SemanticModifiers::ABSTRACT,
        has_modifier_token(node, SyntaxKind::AbstractKeyword),
    )
    .with(
        SemanticModifiers::READONLY,
        has_modifier_token(node, SyntaxKind::ReadOnlyKeyword),
    )
    .with(
        SemanticModifiers::ASYNC,
        has_modifier_token(node, SyntaxKind::AsyncKeyword),
    )
}

fn has_modifier_token(node: &SyntaxNode, kind: SyntaxKind) -> bool {
    node.child_tokens().any(|token| token.kind() == kind)
}

fn is_in_namespace_header(node: &SyntaxNode) -> bool {
    for ancestor in std::iter::once(node.clone()).chain(node.ancestors()) {
        match ancestor.kind() {
            SyntaxKind::UsingDirective => return true,
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                // Only the namespace name (first child), not the body declarations inside `{ ... }`.
                return ancestor
                    .children()
                    .next()
                    .is_some_and(|name| name.span().contains_span(node.span()));
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::EnumDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::RecordStructDeclaration
            | SyntaxKind::DelegateDeclaration => return false,
            _ => {}
        }
    }
    false
}

fn is_member_access_rhs(parent: &SyntaxNode) -> bool {
    member_access_lhs(parent).is_some()
}

fn member_access_lhs(parent: &SyntaxNode) -> Option<(SyntaxNode, SyntaxNode)> {
    let grand = parent.parent()?;
    match grand.kind() {
        SyntaxKind::SimpleMemberAccessExpression | SyntaxKind::PointerMemberAccessExpression
            if grand.children().last().as_ref() == Some(parent) =>
        {
            let lhs = grand.children().next()?;
            (lhs != *parent).then(|| (grand.clone(), lhs))
        }
        SyntaxKind::MemberBindingExpression => {
            let conditional = grand
                .ancestors()
                .find(|a| a.kind() == SyntaxKind::ConditionalAccessExpression)?;
            let lhs = conditional.children().next()?;
            Some((conditional, lhs))
        }
        _ => None,
    }
}

fn is_in_type_position(node: &SyntaxNode) -> bool {
    // Walk up through type wrappers (`GenericName`, `ArrayType`, `NullableType`,
    // `PointerType`, `RefType`, `QualifiedName`, `TupleType`).
    let mut current = node.clone();
    loop {
        let Some(parent) = current.parent() else {
            return false;
        };
        match parent.kind() {
            SyntaxKind::ArrayType
            | SyntaxKind::NullableType
            | SyntaxKind::PointerType
            | SyntaxKind::RefType
            | SyntaxKind::QualifiedName
            | SyntaxKind::AliasQualifiedName
            | SyntaxKind::TupleType
            | SyntaxKind::TupleElement => {
                current = parent.clone();
            }
            SyntaxKind::BaseList
            | SyntaxKind::SimpleBaseType
            | SyntaxKind::TypeArgumentList
            | SyntaxKind::TypeConstraint
            | SyntaxKind::TypeOfExpression
            | SyntaxKind::DefaultExpression
            | SyntaxKind::SizeOfExpression
            | SyntaxKind::DeclarationPattern
            | SyntaxKind::TypePattern
            | SyntaxKind::RecursivePattern => return true,
            SyntaxKind::CastExpression
            | SyntaxKind::ObjectCreationExpression
            | SyntaxKind::Parameter
            | SyntaxKind::VariableDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::MethodDeclaration
            | SyntaxKind::DelegateDeclaration
            | SyntaxKind::ConversionOperatorDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::CatchDeclaration
            | SyntaxKind::ForEachStatement => {
                return parent
                    .children()
                    .find(|c| c.kind().is_type_node())
                    .is_some_and(|ty| ty.span().contains_span(current.span()));
            }
            SyntaxKind::IsExpression | SyntaxKind::AsExpression => {
                return parent.children().last().as_ref() == Some(&current);
            }
            _ => return false,
        }
    }
}

fn enclosing_type_node(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.ancestors().find(|a| {
        matches!(
            a.kind(),
            SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::RecordStructDeclaration
                | SyntaxKind::DelegateDeclaration
        )
    })
}

fn enclosing_member_node(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.ancestors().find(|a| {
        matches!(
            a.kind(),
            SyntaxKind::MethodDeclaration
                | SyntaxKind::ConstructorDeclaration
                | SyntaxKind::DestructorDeclaration
                | SyntaxKind::PropertyDeclaration
                | SyntaxKind::IndexerDeclaration
                | SyntaxKind::OperatorDeclaration
                | SyntaxKind::ConversionOperatorDeclaration
                | SyntaxKind::LocalFunctionStatement
        )
    })
}

fn in_scope_type_params(node: &SyntaxNode) -> HashSet<String> {
    let mut set = HashSet::new();
    for ancestor in node.ancestors() {
        if let Some(list) = ancestor.child_of_kind(SyntaxKind::TypeParameterList) {
            for param in list
                .children()
                .filter(|c| c.kind() == SyntaxKind::TypeParameter)
            {
                if let Some(ident) = param
                    .child_tokens()
                    .find(|t| t.kind() == SyntaxKind::IdentifierToken)
                {
                    set.insert(ident.value_text().to_string());
                }
            }
        }
    }
    set
}

fn generic_arity_of_node(node: &SyntaxNode) -> usize {
    if node.kind() == SyntaxKind::GenericName
        && let Some(args) = node.child_of_kind(SyntaxKind::TypeArgumentList)
    {
        let count = args.children().count();
        if count > 0 {
            return count;
        }
    }
    0
}

fn first_ident_text(node: &SyntaxNode) -> Option<String> {
    node.child_tokens()
        .find(|t| t.kind() == SyntaxKind::IdentifierToken)
        .map(|t| t.value_text().to_string())
}

fn predefined_metadata_name(keyword: &str) -> Option<&'static str> {
    match keyword {
        "object" => Some("System.Object"),
        "string" => Some("System.String"),
        "bool" => Some("System.Boolean"),
        "byte" => Some("System.Byte"),
        "sbyte" => Some("System.SByte"),
        "short" => Some("System.Int16"),
        "ushort" => Some("System.UInt16"),
        "int" => Some("System.Int32"),
        "uint" => Some("System.UInt32"),
        "long" => Some("System.Int64"),
        "ulong" => Some("System.UInt64"),
        "float" => Some("System.Single"),
        "double" => Some("System.Double"),
        "decimal" => Some("System.Decimal"),
        "char" => Some("System.Char"),
        "void" => Some("System.Void"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use rustlyn_semantics::Compilation;
    use rustlyn_syntax::{ParseOptions, parse_with};
    use rustlyn_text::SourceText;

    use super::{TABLE_METHOD_DEF, is_inside_attribute_list, is_preceding_type_declaration};
    use crate::decompile::{AssemblySurface, Rendered};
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

    public struct Point { public int X; }

    public delegate void Notify(int code);

    public interface IWorker
    {
        void Run(int steps);
    }

    public class Settings
    {
        public int Count;
        public string Label { get; set; }
        public Mode Mode { get; set; }
        public Settings() { }
        public Settings(int count) { Count = count; }
        public int Compute(int input)
        {
            int doubled = input + Count;
            return Mode == Mode.Safe ? doubled : input;
        }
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

        // 9. Semantic tokens on decompiled assembly classify declarations,
        //    types, interfaces, structs, enums, delegates, type params,
        //    members, parameters, and locals — and respect viewport range.
        let full_len = surface.text.encode_utf16().count() as u32;
        let runs = session
            .assembly_semantic_tokens(&dll_path, 0, full_len)
            .expect("semantic tokens");
        let utf16 = Utf16Map::new(&surface.text);
        let class_at = |needle: &str, byte_in: usize| -> Option<crate::semantic::SemanticClass> {
            let start = utf16_offset_of(&surface.text, needle, byte_in);
            runs.iter()
                .find(|run| run.start == start)
                .map(|run| run.class)
        };
        use crate::semantic::SemanticClass;
        assert_eq!(
            class_at("namespace Acme.Lib", 10),
            Some(SemanticClass::NamespaceName)
        );
        assert_eq!(class_at("enum Mode", 5), Some(SemanticClass::EnumName));
        assert_eq!(class_at("struct Point", 7), Some(SemanticClass::StructName));
        assert_eq!(
            class_at("delegate void Notify", 14),
            Some(SemanticClass::DelegateName)
        );
        assert_eq!(
            class_at("interface IWorker", 10),
            Some(SemanticClass::InterfaceName)
        );
        assert_eq!(
            class_at("class Settings", 6),
            Some(SemanticClass::ClassName)
        );
        assert_eq!(
            class_at("Parse<T>(", 6),
            Some(SemanticClass::TypeParameterName)
        );
        assert_eq!(class_at("Label", 0), Some(SemanticClass::PropertyName));
        assert_eq!(
            class_at("Compute(int input)", 0),
            Some(SemanticClass::MethodName)
        );
        assert_eq!(
            class_at("Compute(int input)", 12),
            Some(SemanticClass::ParameterName)
        );
        // Enum type reference on property `public Mode Mode { get; set; }`.
        assert_eq!(
            class_at("public Mode Mode", 7),
            Some(SemanticClass::EnumName)
        );

        // Viewport sub-range returns only tokens overlapping that window.
        let win_start = utf16.to_utf16(settings_decl.name_start);
        let win_end = (win_start + 80).min(full_len);
        let windowed = session
            .assembly_semantic_tokens(&dll_path, win_start, win_end)
            .expect("windowed tokens");
        assert!(!windowed.is_empty());
        assert!(
            windowed
                .iter()
                .all(|run| run.start + run.length > win_start && run.start < win_end),
            "{windowed:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_overloaded_indexer_accessors_and_type_level_attributes() {
        let src = r#"namespace Demo {
    public class TagAttribute : System.Attribute { }

    public class Box {
        public int this[int index] { get => index; set { } }
        public string this[string key] { get => key; set { } }
    }
}
"#;
        let semantic = super::super::tests::compile(&[("Demo.cs", src)], false).expect("compiled");
        let symbols = semantic.compilation().symbols();
        let box_sym = semantic
            .compilation()
            .type_by_metadata_name("Demo.Box")
            .expect("Box");
        let text =
            "public string get_Item(string key);\npublic void set_Item(int index, int value);\n";
        let get_decl = Rendered {
            name: "get_Item".to_string(),
            name_start: 14,
            name_length: 8,
            line: 0,
            token: (TABLE_METHOD_DEF << 24) | 1,
            is_type: false,
        };
        let set_decl = Rendered {
            name: "set_Item".to_string(),
            name_start: 48,
            name_length: 8,
            line: 1,
            token: (TABLE_METHOD_DEF << 24) | 2,
            is_type: false,
        };
        let get_sym = semantic
            .lookup_assembly_member(box_sym, "Demo.Box", &get_decl, text)
            .expect("get_Item(string)");
        let set_sym = semantic
            .lookup_assembly_member(box_sym, "Demo.Box", &set_decl, text)
            .expect("set_Item(int, int)");
        assert_ne!(get_sym, set_sym);
        let get_param = symbols.get(get_sym).as_property().expect("prop").parameters[0];
        let set_param = symbols.get(set_sym).as_property().expect("prop").parameters[0];
        assert_eq!(symbols.get(get_param).name, "key");
        assert_eq!(symbols.get(set_param).name, "index");

        // Attribute directly above a type declaration resolves `Tag` -> `Demo.TagAttribute`.
        let surface_text = "[Tag]\npublic class Box { }\n";
        let attr_offset = surface_text.find("Tag").expect("Tag") as u32;
        assert!(is_inside_attribute_list(surface_text, attr_offset as usize));
        assert!(is_preceding_type_declaration(
            surface_text,
            attr_offset as usize + 3
        ));
        let surface = AssemblySurface {
            name: "Demo".to_string(),
            text: surface_text.to_string(),
            declarations: vec![Rendered {
                name: "Demo.Box".to_string(),
                name_start: surface_text.find("Box").expect("Box") as u32,
                name_length: 3,
                line: 1,
                token: 0x0200_0001,
                is_type: true,
            }],
        };
        let (_, attr_sym) = semantic
            .resolve_type_name_in_surface(&surface, Path::new("Demo.dll"), attr_offset)
            .expect("Tag resolves to TagAttribute");
        assert_eq!(symbols.get(attr_sym).name, "TagAttribute");
    }
}
