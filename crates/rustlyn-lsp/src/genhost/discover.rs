//! Discovery of C# assemblies that configure Roslyn source generators, for both
//! Unity (`Library/Bee/artifacts/<newest-dag>/*.rsp`) and .NET SDK (`.csproj` +
//! `obj/project.assets.json`) workspaces.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::cli::fnv1a64;
use crate::uri::normalize_windows_path;

const STAMP_SCHEMA_VERSION: &str = "genhost-stamp-v1";

/// Compiler inputs for a single C# assembly that has one or more analyzer DLLs.
#[derive(Clone, Debug)]
pub struct AssemblySpec {
    pub name: String,
    pub spec_file: PathBuf,
    pub lang_version: Option<String>,
    pub nullable: Option<String>,
    pub defines: Vec<String>,
    pub sources: Vec<PathBuf>,
    pub references: Vec<PathBuf>,
    pub analyzers: Vec<PathBuf>,
    pub additional_files: Vec<PathBuf>,
    pub analyzer_config_files: Vec<PathBuf>,
    /// Scheduling priority: 0 = `Assembly-CSharp*`, 1 = workspace `Assets/` or
    /// SDK project, 2 = Unity package assemblies.
    pub priority: u8,
}

/// Discovers all assemblies with configured analyzers in `workspace_root`,
/// ordered by priority (`Assembly-CSharp*` first, then project assemblies, then packages).
#[must_use]
pub fn discover_assemblies(workspace_root: &Path) -> Vec<AssemblySpec> {
    let mut specs = discover_unity_rsps(workspace_root);
    if specs.is_empty() {
        specs = discover_sdk_projects(workspace_root);
    }
    specs.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.name.cmp(&b.name))
    });
    specs
}

/// Computes a deterministic hex stamp covering an assembly's analyzer DLLs,
/// sources, defines, language version, additional files, config files, and references.
#[must_use]
pub fn compute_assembly_stamp(spec: &AssemblySpec) -> String {
    let mut buf = String::with_capacity(4096);
    buf.push_str(STAMP_SCHEMA_VERSION);
    buf.push('\n');
    buf.push_str(&spec.name);
    buf.push('\n');
    if let Some(lv) = &spec.lang_version {
        buf.push_str(lv);
    }
    buf.push('\n');
    if let Some(nu) = &spec.nullable {
        buf.push_str(nu);
    }
    buf.push('\n');

    let mut defines = spec.defines.clone();
    defines.sort();
    defines.dedup();
    for d in defines {
        buf.push_str(&d);
        buf.push(';');
    }
    buf.push('\n');

    append_stamped_paths(&mut buf, "A", &spec.analyzers);
    append_stamped_paths(&mut buf, "S", &spec.sources);
    append_stamped_paths(&mut buf, "X", &spec.additional_files);
    append_stamped_paths(&mut buf, "C", &spec.analyzer_config_files);
    append_stamped_paths(&mut buf, "R", &spec.references);

    // 128-bit fingerprint via two salted FNV-1a passes.
    let h1 = fnv1a64(buf.as_bytes());
    buf.push_str("#salt2");
    let h2 = fnv1a64(buf.as_bytes());
    format!("{h1:016x}{h2:016x}")
}

fn append_stamped_paths(out: &mut String, tag: &str, paths: &[PathBuf]) {
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort();
    out.push_str(tag);
    out.push(':');
    for path in sorted {
        out.push_str(&path.to_string_lossy());
        out.push('=');
        if let Ok(meta) = std::fs::metadata(path) {
            let len = meta.len();
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.push_str(&format!("{len}:{mtime_ns}"));
        } else {
            out.push_str("missing");
        }
        out.push('|');
    }
    out.push('\n');
}

// MARK: - Unity `Library/Bee/artifacts/<newest-dag>/*.rsp`

fn discover_unity_rsps(workspace_root: &Path) -> Vec<AssemblySpec> {
    let artifacts = workspace_root.join("Library").join("Bee").join("artifacts");
    if !artifacts.is_dir() {
        return Vec::new();
    }

    let Some(dag_dir) = newest_dag_dir(&artifacts) else {
        return Vec::new();
    };

    let Ok(entries) = std::fs::read_dir(&dag_dir) else {
        return Vec::new();
    };

    let mut specs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rsp"))
        {
            continue;
        }
        if let Some(spec) = parse_unity_rsp(workspace_root, &path) {
            specs.push(spec);
        }
    }
    specs
}

/// Finds the newest `*.dag` folder under `Library/Bee/artifacts` by
/// `Assembly-CSharp.rsp` mtime (falling back to newest `*.rsp` mtime).
fn newest_dag_dir(artifacts: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(artifacts).ok()?;
    let mut best_primary: Option<(SystemTime, PathBuf)> = None;
    let mut best_fallback: Option<(SystemTime, PathBuf)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".dag") {
            continue;
        }
        let acs = path.join("Assembly-CSharp.rsp");
        if let Ok(meta) = std::fs::metadata(&acs)
            && let Ok(mtime) = meta.modified()
            && best_primary.as_ref().is_none_or(|(t, _)| mtime > *t)
        {
            best_primary = Some((mtime, path.clone()));
            continue;
        }
        if let Ok(dir_meta) = entry.metadata()
            && let Ok(mtime) = dir_meta.modified()
            && best_fallback.as_ref().is_none_or(|(t, _)| mtime > *t)
        {
            best_fallback = Some((mtime, path));
        }
    }

    best_primary.or(best_fallback).map(|(_, p)| p)
}

/// Parses a single C# compiler `.rsp` file. Returns `None` if it is not a C#
/// DLL compilation or has no `-analyzer:` entries.
#[must_use]
pub fn parse_unity_rsp(workspace_root: &Path, rsp_path: &Path) -> Option<AssemblySpec> {
    let content = std::fs::read_to_string(rsp_path).ok()?;
    let mut out_dll: Option<String> = None;
    let mut lang_version: Option<String> = None;
    let mut nullable: Option<String> = None;
    let mut defines = Vec::new();
    let mut sources = Vec::new();
    let mut references = Vec::new();
    let mut analyzers = Vec::new();
    let mut additional_files = Vec::new();
    let mut analyzer_config_files = Vec::new();

    let gen_out_prefix = workspace_root.join("Temp").join("GeneratedCode");
    let obj_gen_prefix = workspace_root.join("obj").join("rustlyn-generated");

    for raw_line in content.lines() {
        let line = raw_line.trim().trim_start_matches('\u{FEFF}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(val) = strip_rsp_flag(line, &["out:"]) {
            out_dll = Some(unquote(val).to_owned());
        } else if let Some(val) = strip_rsp_flag(line, &["analyzer:", "a:"]) {
            let p = resolve_against(workspace_root, unquote(val));
            if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                analyzers.push(p);
            }
        } else if let Some(val) = strip_rsp_flag(line, &["reference:", "r:"]) {
            let unquoted = strip_reference_alias(val);
            let p = resolve_against(workspace_root, unquoted);
            references.push(p);
        } else if let Some(val) = strip_rsp_flag(line, &["define:", "d:"]) {
            for part in unquote(val).split([';', ',']) {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    defines.push(trimmed.to_owned());
                }
            }
        } else if let Some(val) = strip_rsp_flag(line, &["langversion:"]) {
            lang_version = Some(unquote(val).to_owned());
        } else if let Some(val) = strip_rsp_flag(line, &["nullable:"]) {
            nullable = Some(unquote(val).to_owned());
        } else if let Some(val) = strip_rsp_flag(line, &["additionalfile:"]) {
            additional_files.push(resolve_against(workspace_root, unquote(val)));
        } else if let Some(val) = strip_rsp_flag(line, &["analyzerconfig:"]) {
            analyzer_config_files.push(resolve_against(workspace_root, unquote(val)));
        } else if !line.starts_with('-') && !line.starts_with('/') {
            let unquoted = unquote(line);
            if Path::new(unquoted)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cs"))
            {
                let p = resolve_against(workspace_root, unquoted);
                if !p.starts_with(&gen_out_prefix) && !p.starts_with(&obj_gen_prefix) {
                    sources.push(p);
                }
            }
        }
    }

    let out_dll = out_dll?;
    if !Path::new(&out_dll)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
    {
        return None;
    }
    if analyzers.is_empty() || sources.is_empty() {
        return None;
    }

    let name = Path::new(&out_dll)
        .file_stem()
        .or_else(|| rsp_path.file_stem())?
        .to_string_lossy()
        .into_owned();

    let assets_prefix = workspace_root.join("Assets");
    let priority = if name.eq_ignore_ascii_case("Assembly-CSharp")
        || name.to_ascii_lowercase().starts_with("assembly-csharp-")
    {
        0
    } else if sources.iter().any(|s| s.starts_with(&assets_prefix)) {
        1
    } else {
        2
    };

    Some(AssemblySpec {
        name,
        spec_file: normalize_windows_path(rsp_path),
        lang_version,
        nullable,
        defines,
        sources,
        references,
        analyzers,
        additional_files,
        analyzer_config_files,
        priority,
    })
}

fn strip_rsp_flag<'a>(line: &'a str, names: &[&str]) -> Option<&'a str> {
    let rest = line.strip_prefix('-').or_else(|| line.strip_prefix('/'))?;
    for name in names {
        if rest.len() >= name.len() && rest[..name.len()].eq_ignore_ascii_case(name) {
            return Some(&rest[name.len()..]);
        }
    }
    None
}

fn strip_reference_alias(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        return unquote(trimmed);
    }
    if let Some((alias, rest)) = trimmed.split_once('=')
        && !alias.contains(['/', '\\', ':'])
    {
        return unquote(rest);
    }
    unquote(trimmed)
}

fn unquote(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed)
}

fn resolve_against(base: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        normalize_windows_path(&p)
    } else {
        normalize_windows_path(&base.join(p))
    }
}

// MARK: - .NET SDK `.csproj` + `obj/project.assets.json`

fn discover_sdk_projects(workspace_root: &Path) -> Vec<AssemblySpec> {
    let mut csprojs = Vec::new();
    collect_csproj_files(workspace_root, &mut csprojs, 0);

    let mut specs = Vec::new();
    for csproj in csprojs {
        if let Some(spec) = parse_sdk_csproj(workspace_root, &csproj) {
            specs.push(spec);
        }
    }
    specs
}

fn collect_csproj_files(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if kind.is_dir() {
            if name_str.starts_with('.')
                || matches!(
                    name_str.as_ref(),
                    "bin" | "obj" | "node_modules" | "Library" | "Temp" | "target"
                )
            {
                continue;
            }
            collect_csproj_files(&entry.path(), out, depth + 1);
        } else if kind.is_file()
            && Path::new(name_str.as_ref())
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csproj"))
        {
            out.push(entry.path());
        }
    }
}

fn parse_sdk_csproj(workspace_root: &Path, csproj_path: &Path) -> Option<AssemblySpec> {
    let proj_dir = csproj_path.parent()?;
    let xml = std::fs::read_to_string(csproj_path).ok()?;

    let name = extract_xml_tag(&xml, "AssemblyName")
        .filter(|s| !s.contains("$("))
        .unwrap_or_else(|| {
            csproj_path.file_stem().map_or_else(
                || "Project".to_owned(),
                |s| s.to_string_lossy().into_owned(),
            )
        });
    let lang_version = extract_xml_tag(&xml, "LangVersion").filter(|s| !s.contains("$("));
    let nullable = extract_xml_tag(&xml, "Nullable").filter(|s| !s.contains("$("));
    let target_framework = extract_xml_tag(&xml, "TargetFramework").or_else(|| {
        extract_xml_tag(&xml, "TargetFrameworks")
            .and_then(|s| s.split(';').next().map(str::to_owned))
    });

    let mut defines = Vec::new();
    if let Some(raw_defs) = extract_xml_tag(&xml, "DefineConstants") {
        for part in raw_defs.split([';', ',']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() && !trimmed.contains("$(") {
                defines.push(trimmed.to_owned());
            }
        }
    }

    let mut analyzers = Vec::new();
    let mut additional_files = Vec::new();
    let mut references = Vec::new();
    let mut analyzer_config_files = Vec::new();

    for inc in extract_xml_item_includes(&xml, "Analyzer") {
        let p = resolve_against(proj_dir, &inc);
        if p.exists() {
            analyzers.push(p);
        }
    }
    for inc in extract_xml_item_includes(&xml, "AdditionalFiles") {
        let p = resolve_against(proj_dir, &inc);
        if p.exists() {
            additional_files.push(p);
        }
    }
    for hint in extract_xml_tags(&xml, "HintPath") {
        if !hint.contains("$(") {
            let p = resolve_against(proj_dir, &hint);
            if p.exists() {
                references.push(p);
            }
        }
    }

    // Parse `obj/project.assets.json` for NuGet analyzers (`analyzers/dotnet/cs/*.dll`)
    // and compile-time package references.
    let assets_path = proj_dir.join("obj").join("project.assets.json");
    if let Ok(raw_assets) = std::fs::read_to_string(&assets_path)
        && let Ok(assets) = serde_json::from_str::<Value>(&raw_assets)
    {
        collect_from_project_assets(&assets, &mut analyzers, &mut references);
    }

    if analyzers.is_empty() {
        return None;
    }

    // Add .NET reference pack assemblies so BCL types resolve cleanly in Roslyn.
    references.extend(find_dotnet_ref_pack(target_framework.as_deref()));

    // Collect `.editorconfig` and `.globalconfig` in project or workspace root.
    for candidate in [
        proj_dir.join(".editorconfig"),
        workspace_root.join(".editorconfig"),
    ] {
        if candidate.is_file() {
            analyzer_config_files.push(normalize_windows_path(&candidate));
        }
    }
    if let Ok(obj_entries) = std::fs::read_dir(proj_dir.join("obj")) {
        collect_globalconfigs(&proj_dir.join("obj"), &mut analyzer_config_files, 0);
        let _ = obj_entries;
    }

    let mut sources = Vec::new();
    collect_sdk_cs_files(proj_dir, &mut sources);
    if sources.is_empty() {
        return None;
    }

    dedup_paths(&mut analyzers);
    dedup_paths(&mut references);
    dedup_paths(&mut additional_files);
    dedup_paths(&mut analyzer_config_files);

    Some(AssemblySpec {
        name,
        spec_file: normalize_windows_path(csproj_path),
        lang_version,
        nullable,
        defines,
        sources,
        references,
        analyzers,
        additional_files,
        analyzer_config_files,
        priority: 1,
    })
}

fn collect_from_project_assets(
    assets: &Value,
    analyzers: &mut Vec<PathBuf>,
    references: &mut Vec<PathBuf>,
) {
    let folders: Vec<PathBuf> = assets
        .get("packageFolders")
        .and_then(Value::as_object)
        .map(|obj| obj.keys().map(PathBuf::from).collect())
        .unwrap_or_default();
    if folders.is_empty() {
        return;
    }

    let mut lib_paths: HashMap<String, String> = HashMap::new();
    if let Some(libs) = assets.get("libraries").and_then(Value::as_object) {
        for (lib_key, lib_val) in libs {
            let Some(rel_dir) = lib_val.get("path").and_then(Value::as_str) else {
                continue;
            };
            lib_paths.insert(lib_key.clone(), rel_dir.to_owned());
            let Some(files) = lib_val.get("files").and_then(Value::as_array) else {
                continue;
            };
            for file in files.iter().filter_map(Value::as_str) {
                let lower = file.to_ascii_lowercase();
                let is_cs_analyzer = lower.ends_with(".dll")
                    && (lower.starts_with("analyzers/dotnet/cs/")
                        || (lower.starts_with("analyzers/dotnet/") && !lower.contains("/vb/")));
                if !is_cs_analyzer {
                    continue;
                }
                for folder in &folders {
                    let candidate = folder.join(rel_dir).join(file);
                    if candidate.is_file() {
                        analyzers.push(normalize_windows_path(&candidate));
                        break;
                    }
                }
            }
        }
    }

    if let Some(targets) = assets.get("targets").and_then(Value::as_object)
        && let Some((_, target_pkgs)) = targets.iter().next()
        && let Some(pkgs) = target_pkgs.as_object()
    {
        for (pkg_key, pkg_val) in pkgs {
            let Some(rel_dir) = lib_paths.get(pkg_key) else {
                continue;
            };
            let Some(compile) = pkg_val.get("compile").and_then(Value::as_object) else {
                continue;
            };
            for rel_dll in compile.keys() {
                if !rel_dll.to_ascii_lowercase().ends_with(".dll") {
                    continue;
                }
                for folder in &folders {
                    let candidate = folder.join(rel_dir).join(rel_dll);
                    if candidate.is_file() {
                        references.push(normalize_windows_path(&candidate));
                        break;
                    }
                }
            }
        }
    }
}

fn find_dotnet_ref_pack(tfm: Option<&str>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = std::env::var_os("DOTNET_ROOT").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(root));
    }
    #[cfg(windows)]
    {
        roots.push(PathBuf::from(r"C:\Program Files\dotnet"));
    }
    #[cfg(not(windows))]
    {
        roots.push(PathBuf::from("/usr/share/dotnet"));
        roots.push(PathBuf::from("/usr/local/share/dotnet"));
    }

    let wanted_major = tfm.and_then(|t| {
        let rest = t.strip_prefix("net")?;
        rest.split('.').next()?.parse::<u32>().ok()
    });

    for root in roots {
        let pack_root = root.join("packs").join("Microsoft.NETCore.App.Ref");
        let Ok(versions) = std::fs::read_dir(&pack_root) else {
            continue;
        };
        let mut candidates: Vec<(u32, String, PathBuf)> = Vec::new();
        for entry in versions.flatten() {
            let ver = entry.file_name().to_string_lossy().into_owned();
            let major = ver
                .split('.')
                .next()
                .and_then(|m| m.parse::<u32>().ok())
                .unwrap_or(0);
            let ref_dir = entry.path().join("ref");
            if let Ok(tfms) = std::fs::read_dir(&ref_dir) {
                for tfm_entry in tfms.flatten() {
                    if tfm_entry.path().is_dir() {
                        candidates.push((major, ver.clone(), tfm_entry.path()));
                    }
                }
            }
        }
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let chosen = wanted_major
            .and_then(|m| candidates.iter().find(|(maj, _, _)| *maj == m))
            .or_else(|| candidates.first());
        if let Some((_, _, ref_folder)) = chosen
            && let Ok(dlls) = std::fs::read_dir(ref_folder)
        {
            return dlls
                .flatten()
                .map(|e| normalize_windows_path(&e.path()))
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")))
                .collect();
        }
    }
    Vec::new()
}

fn collect_sdk_cs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if kind.is_dir() {
            if name_str.starts_with('.') || matches!(name_str.as_ref(), "bin" | "obj") {
                continue;
            }
            collect_sdk_cs_files(&entry.path(), out);
        } else if kind.is_file()
            && Path::new(name_str.as_ref())
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cs"))
        {
            out.push(normalize_windows_path(&entry.path()));
        }
    }
}

fn collect_globalconfigs(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_globalconfigs(&entry.path(), out, depth + 1);
        } else if kind.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("globalconfig"))
        {
            out.push(normalize_windows_path(&entry.path()));
        }
    }
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    extract_xml_tags(xml, tag).into_iter().next()
}

fn extract_xml_tags(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut results = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let body_start = &after_open[gt + 1..];
        let Some(end) = body_start.find(&close) else {
            break;
        };
        let val = body_start[..end].trim();
        if !val.is_empty() {
            results.push(val.to_owned());
        }
        rest = &body_start[end + close.len()..];
    }
    results
}

fn extract_xml_item_includes(xml: &str, item_tag: &str) -> Vec<String> {
    let open = format!("<{item_tag} ");
    let mut results = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let attrs = &after[..gt];
        if let Some(inc_pos) = attrs.find("Include=\"") {
            let val_start = &attrs[inc_pos + "Include=\"".len()..];
            if let Some(end_quote) = val_start.find('"') {
                let raw = &val_start[..end_quote];
                for part in raw.split(';') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() && !trimmed.contains("$(") && !trimmed.contains('*') {
                        results.push(trimmed.to_owned());
                    }
                }
            }
        }
        rest = &after[gt + 1..];
    }
    results
}

fn dedup_paths(paths: &mut Vec<PathBuf>) {
    let mut seen = HashSet::new();
    paths.retain(|p| seen.insert(p.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unity_rsp_and_skips_assemblies_without_analyzers() {
        let dir =
            std::env::temp_dir().join(format!("rustlyn-genhost-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dag = dir.join("Library/Bee/artifacts/1300b0aE.dag");
        std::fs::create_dir_all(&dag).expect("create dag");

        let acs_rsp = dag.join("Assembly-CSharp.rsp");
        std::fs::write(
            &acs_rsp,
            concat!(
                "-out:\"Library/Bee/artifacts/1300b0aE.dag/Assembly-CSharp.dll\"\n",
                "-langversion:9.0\n",
                "-define:UNITY_EDITOR;DEBUG\n",
                "-r:\"Assets/Plugins/Foo.dll\"\n",
                "-r:Alias=\"Assets/Plugins/Bar.dll\"\n",
                "-analyzer:\"Assets/Plugins/SystemCallGenerator.dll\"\n",
                "/additionalfile:\"Library/Bee/artifacts/1300b0aE.dag/Assembly-CSharp.UnityAdditionalFile.txt\"\n",
                "-analyzerconfig:\"Assets/.globalconfig\"\n",
                "\"Assets/Scripts/Player.cs\"\n",
            ),
        )
        .expect("write rsp");

        let no_analyzer_rsp = dag.join("NoGen.rsp");
        std::fs::write(
            &no_analyzer_rsp,
            "-out:\"NoGen.dll\"\n\"Assets/Scripts/Plain.cs\"\n",
        )
        .expect("write no-gen rsp");

        let specs = discover_assemblies(&dir);
        assert_eq!(specs.len(), 1);
        let acs = &specs[0];
        assert_eq!(acs.name, "Assembly-CSharp");
        assert_eq!(acs.priority, 0);
        assert_eq!(acs.lang_version.as_deref(), Some("9.0"));
        assert_eq!(acs.defines, vec!["UNITY_EDITOR", "DEBUG"]);
        assert_eq!(acs.analyzers.len(), 1);
        assert_eq!(acs.references.len(), 2);
        assert_eq!(acs.additional_files.len(), 1);
        assert_eq!(acs.analyzer_config_files.len(), 1);
        assert_eq!(acs.sources.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
