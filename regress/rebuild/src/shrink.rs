//! A failure made again from what was done, made smaller, and written down so
//! that it can be made again later.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use rustlyn_ide::semantic::Semantic;
use rustlyn_syntax::{SyntaxKind, parse_with};
use rustlyn_text::SourceText;

use crate::compare::{Difference, Look, compare, diagnostics, difference};
use crate::edits::{Changes, apply};
use crate::world::{Texts, World, Writes, edited_files};

/// One compile of a chain.
#[derive(Clone, Debug, Default)]
pub struct Step {
    pub changes: Changes,
    /// Whether what was made was written and read back.
    pub reread: bool,
    /// Whether all that derives from anything was asked for after it.
    pub derived: bool,
}

#[derive(Clone)]
pub struct Case {
    pub base: Texts,
    pub steps: Vec<Step>,
    pub look: Look,
    /// Against the project compiled in its own order, not in the order the
    /// edits left.
    pub own_order: bool,
    /// Whether defects written down already are told as well.
    pub strict: bool,
}

/// Runs `f`; what it panicked with where it did.
pub fn caught<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|panic| {
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_else(|| "a panic".into());
        let place = crate::LAST_PANIC.lock().map(|at| at.clone()).unwrap_or_default();
        format!("{place} {said}")
    })
}

pub fn panicked(message: &str) -> Difference {
    let place = message.split(' ').next().unwrap_or("").to_owned();
    Difference {
        what: "panic",
        sign: format!("panic {place}"),
        made: vec![message.to_owned()],
        whole: Vec::new(),
        paths: Vec::new(),
    }
}

pub fn reread(made: &Semantic) -> Option<Semantic> {
    let mut bytes = Vec::new();
    made.write_to(&mut bytes).ok()?;
    Semantic::read_from(&mut std::io::Cursor::new(&bytes), bytes.len())
}

/// The generated files of two compilations, by name and text.
pub fn generated(world: &World, semantic: &Semantic) -> Vec<String> {
    semantic
        .generated_files()
        .iter()
        .map(|path| format!("{} {:?}", world.shown(path), semantic.text(path)))
        .collect()
}

/// Whether `made` has the texts it was made of.
pub fn holds(world: &World, made: &Semantic, texts: &Texts) -> Option<Difference> {
    let count = texts.len() + made.generated_files().len();
    let mut wrong: Vec<String> = texts
        .iter()
        .filter(|(path, text)| made.text(path) != Some(text))
        .map(|(path, _)| format!("text {}", world.shown(path)))
        .collect();
    if made.files() != count {
        wrong.push(format!("count {} for {count}", made.files()));
    }
    (!wrong.is_empty()).then(|| Difference {
        what: "files",
        sign: "files".into(),
        made: wrong,
        whole: Vec::new(),
        paths: Vec::new(),
    })
}

impl Case {
    pub fn run(&self, world: &World) -> Vec<Difference> {
        match caught(|| self.run_here(world)) {
            Ok(found) if self.strict => found,
            Ok(found) => {
                let reread = self.steps.iter().any(|step| step.reread);
                crate::compare::without_known(found, reread).0
            }
            Err(message) => {
                // Not of an edit where the files alone have it too.
                let mut texts = self.base.clone();
                for step in &self.steps {
                    apply(&mut texts, &step.changes);
                }
                let alone = caught(|| {
                    let whole = world.build(&texts, None);
                    let _ = compare(world, &whole, &whole, &self.look);
                });
                if alone.is_err() {
                    return Vec::new();
                }
                vec![panicked(&message)]
            }
        }
    }

    fn run_here(&self, world: &World) -> Vec<Difference> {
        let mut texts = self.base.clone();
        let mut made = world.build(&texts, None);
        for step in &self.steps {
            let known: Vec<PathBuf> = self
                .look
                .paths
                .iter()
                .chain(step.changes.keys())
                .filter(|path| texts.contains_key(*path))
                .cloned()
                .collect();
            let _ = diagnostics(world, &made, &known);
            if step.derived {
                let _ = made.compilation().source_derivation_map();
            }
            apply(&mut texts, &step.changes);
            made = world.build(&texts, Some(&made));
            if step.reread {
                match reread(&made) {
                    Some(read) => made = read,
                    None => return vec![panicked("snapshot does not read back")],
                }
            }
        }
        let mut found = Vec::new();
        found.extend(holds(world, &made, &texts));
        let mut look = self.look.clone();
        let there = |path: &PathBuf| made.tree_index(path).is_some();
        look.paths.retain(there);
        look.asked.retain(there);
        if world.writes != Writes::Nothing || self.own_order {
            let whole = world.build(&texts, None);
            found.extend(difference(
                "generated",
                &generated(world, &made),
                &generated(world, &whole),
                &[],
            ));
            if self.own_order {
                look.asked.clear();
                found.extend(
                    compare(world, &made, &whole, &look)
                        .into_iter()
                        .filter(|one| one.what == "diagnostics"),
                );
                return found;
            }
        }
        let whole = world.build_like(&made, &texts);
        found.extend(compare(world, &made, &whole, &look));
        found
    }

    /// How many compiles of the chain took the whole project.
    pub fn whole_compiles(&self, world: &World) -> usize {
        let mut texts = self.base.clone();
        let mut made = world.build(&texts, None);
        let mut count = 0;
        for step in &self.steps {
            apply(&mut texts, &step.changes);
            made = world.build(&texts, Some(&made));
            count += usize::from(edited_files(&made).is_none());
        }
        count
    }

    fn paths(&self) -> Vec<PathBuf> {
        let mut paths: BTreeSet<&PathBuf> = self.base.keys().collect();
        for step in &self.steps {
            paths.extend(step.changes.keys());
        }
        paths.into_iter().cloned().collect()
    }

    fn without(&self, gone: &HashSet<&PathBuf>) -> Self {
        let mut less = self.clone();
        less.base.retain(|path, _| !gone.contains(path));
        for step in &mut less.steps {
            step.changes.retain(|path, _| !gone.contains(path));
        }
        less.look.paths.retain(|path| !gone.contains(path));
        less.look.asked.retain(|path| !gone.contains(path));
        less
    }

    /// The first `count` steps made part of what is there at the start.
    fn begun_after(&self, count: usize) -> Self {
        let mut less = self.clone();
        for step in less.steps.drain(..count) {
            apply(&mut less.base, &step.changes);
        }
        less
    }

    /// Step `at` made one with the next.
    fn joined(&self, at: usize) -> Self {
        let mut less = self.clone();
        let step = less.steps.remove(at);
        let next = &mut less.steps[at];
        for (path, text) in step.changes {
            next.changes.entry(path).or_insert(text);
        }
        less
    }
}

/// The smallest case found by `until` that still differs the way `of` does.
pub fn shrink(world: &World, case: &Case, of: &Difference, until: Instant) -> Option<(Case, Vec<Difference>)> {
    let words: HashSet<&str> = of.sign.split(' ').skip(1).collect();
    let mut last = Vec::new();
    let mut fails = |case: &Case| -> bool {
        let found = case.run(world);
        let same = found.iter().any(|one| {
            one.what == of.what
                && (words.is_empty() || one.sign.split(' ').skip(1).any(|word| words.contains(word)))
        });
        if same {
            last = found;
        }
        same
    };
    let late = || Instant::now() > until;

    let mut best = case.clone();
    if !of.paths.is_empty() && matches!(of.what, "diagnostics" | "answers") {
        best.look.paths = of.paths.clone();
        best.look.everything = false;
        if of.what == "diagnostics" {
            best.look.asked.clear();
        } else {
            best.look.asked = of.paths.clone();
        }
    }
    if matches!(of.what, "diagnostics" | "symbols" | "derivation" | "answers") {
        best.look.only = Some(of.what);
    }
    if matches!(of.what, "symbols" | "derivation") && best.look.everything {
        // Of files nothing is asked but what is declared.
        best.look.paths.clear();
        best.look.asked.clear();
    }
    if !fails(&best) {
        best = case.clone();
        if !fails(&best) {
            return None;
        }
    }

    // As few steps as show it: first those at the start go, by halves.
    let mut count = best.steps.len() / 2;
    while count > 0 && !late() {
        if best.steps.len() > count {
            let less = best.begun_after(count);
            if fails(&less) {
                best = less;
                continue;
            }
        }
        count /= 2;
    }
    let mut at = 0;
    while at + 1 < best.steps.len() && !late() {
        let less = best.joined(at);
        if fails(&less) {
            best = less;
        } else {
            at += 1;
        }
    }
    for at in 0..best.steps.len() {
        for clear in [|step: &mut Step| step.reread = false, |step: &mut Step| step.derived = false] {
            let mut less = best.clone();
            clear(&mut less.steps[at]);
            let same = (less.steps[at].reread, less.steps[at].derived)
                == (best.steps[at].reread, best.steps[at].derived);
            if same || late() {
                continue;
            }
            if fails(&less) {
                best = less;
            }
        }
    }

    // Then as few files.
    let mut size = best.paths().len().div_ceil(2);
    while !late() {
        let paths = best.paths();
        let mut any = false;
        for group in paths.chunks(size) {
            let less = best.without(&group.iter().collect());
            if (less.paths().is_empty() && less.steps.is_empty()) || late() {
                continue;
            }
            if fails(&less) {
                best = less;
                any = true;
            }
        }
        if size == 1 && !any {
            break;
        }
        if !any || size > best.paths().len() {
            size = size.div_ceil(2).max(1);
            if size == 1 && best.paths().len() == 1 {
                break;
            }
        }
    }
    // An edit that is not needed.
    for path in best.paths() {
        for at in 0..best.steps.len() {
            if !best.steps[at].changes.contains_key(&path) || late() {
                continue;
            }
            let mut less = best.clone();
            less.steps[at].changes.remove(&path);
            if fails(&less) {
                best = less;
            }
        }
    }
    if of.what == "answers" {
        let mut all = best.clone();
        all.look.questions = usize::MAX;
        if fails(&all) {
            best = all;
        }
    }

    // Then as little in each.
    loop {
        let mut any = false;
        for path in best.paths() {
            let mut tried: HashSet<String> = HashSet::new();
            while let Some(piece) = next_piece(world, &best, &path, &mut tried) {
                if late() {
                    break;
                }
                let less = cut(&best, &path, &piece);
                if fails(&less) {
                    best = less;
                    any = true;
                }
            }
        }
        if !any || late() {
            break;
        }
    }
    let found = {
        // The one kept, for what it says.
        fails(&best);
        last
    };
    Some((best, found))
}

fn states<'a>(case: &'a Case, path: &Path) -> Vec<&'a Arc<str>> {
    case.base
        .get(path)
        .into_iter()
        .chain(
            case.steps
                .iter()
                .filter_map(|step| step.changes.get(path)?.as_ref()),
        )
        .collect()
}

/// A part of the file not tried yet, the longest first.
fn next_piece(
    world: &World,
    case: &Case,
    path: &Path,
    tried: &mut HashSet<String>,
) -> Option<String> {
    let owner = world.project.owners_of(&[path])[0];
    let options = world.project.parse_options(owner);
    let mut pieces: Vec<String> = Vec::new();
    for text in states(case, path) {
        let tree = parse_with(SourceText::new("piece", &**text), &options);
        for node in tree.root().descendants() {
            let kind = node.kind();
            let name = format!("{kind:?}");
            let whole = name.ends_with("Declaration")
                || name.ends_with("Statement")
                || name.ends_with("Directive")
                || name.ends_with("List")
                || name.ends_with("Clause")
                || matches!(
                    kind,
                    SyntaxKind::Block
                        | SyntaxKind::Parameter
                        | SyntaxKind::Argument
                        | SyntaxKind::Attribute
                        | SyntaxKind::SimpleBaseType
                        | SyntaxKind::SwitchSection
                        | SyntaxKind::IncompleteMember
                );
            if whole {
                pieces.push(node.full_text());
            }
        }
        pieces.extend(text.lines().map(|line| format!("{line}\n")));
        if text.contains("\r\n") {
            pieces.push("\r".into());
        }
    }
    pieces.retain(|piece| !piece.trim_matches(' ').is_empty() && !tried.contains(piece));
    let piece = pieces.into_iter().max_by_key(String::len)?;
    tried.insert(piece.clone());
    Some(piece)
}

/// The case with the first `piece` of every state of a file gone.
fn cut(case: &Case, path: &Path, piece: &str) -> Case {
    let without = |text: &Arc<str>| -> Arc<str> {
        if piece == "\r" {
            return Arc::from(text.replace('\r', ""));
        }
        if piece.starts_with(|c: char| c == '{' || c.is_whitespace())
            && piece.trim().starts_with('{')
            && piece.trim() != "{}"
        {
            return Arc::from(text.replacen(piece, "{}", 1));
        }
        Arc::from(text.replacen(piece, "", 1))
    };
    let mut less = case.clone();
    if let Some(text) = less.base.get_mut(path) {
        *text = without(text);
    }
    for step in &mut less.steps {
        if let Some(Some(text)) = step.changes.get_mut(path) {
            *text = without(text);
        }
    }
    less
}

/// Writes a case to a folder, and what came of it.
pub fn save(world: &World, case: &Case, found: &[Difference], note: &str, folder: &Path) {
    let mut said = format!("{note}\n\n");
    let mut settings = format!("writes={:?}\n", world.writes);
    settings.push_str(&format!("own_order={}\n", case.own_order));
    settings.push_str(&format!("everything={}\n", case.look.everything));
    settings.push_str(&format!("seed={}\nquestions={}\n", case.look.seed, case.look.questions));
    settings.push_str(&format!("versions={}\n", world.project.language_versions.join(",")));
    settings.push_str(&format!(
        "nullable={}\n",
        world.project.assembly_nullable.first().copied().unwrap_or(false)
    ));
    settings.push_str(&format!("symbols={}\n", world.project.symbols.join(";")));
    if let Some((split, _)) = world
        .project
        .owned_folders
        .iter()
        .skip(3)
        .find(|(_, owner)| *owner == 1)
    {
        settings.push_str(&format!("split={}\n", world.shown(split)));
    }
    for path in &case.look.paths {
        settings.push_str(&format!("look={}\n", world.shown(path)));
    }
    for path in &case.look.asked {
        settings.push_str(&format!("ask={}\n", world.shown(path)));
    }
    let write = |step: usize, path: &Path, text: &str| {
        let file = folder.join(format!("step-{step}")).join(world.shown(path));
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(file, text);
    };
    let _ = std::fs::create_dir_all(folder);
    // A project that stayed large is not written out: the seed has it.
    let small = case.base.len() <= 60;
    if small {
        for (path, text) in &case.base {
            write(0, path, text);
        }
    }
    for (at, step) in case.steps.iter().enumerate() {
        settings.push_str(&format!(
            "step={} reread={} derived={}\n",
            at + 1,
            step.reread,
            step.derived
        ));
        for (path, text) in &step.changes {
            match text {
                Some(text) => write(at + 1, path, text),
                None => settings.push_str(&format!("gone={} {}\n", at + 1, world.shown(path))),
            }
        }
    }
    for one in found {
        said.push_str(&format!("## {} ({})\n", one.what, one.sign));
        for (title, lines) in [("only as edited", &one.made), ("only from nothing", &one.whole)] {
            said.push_str(&format!("{title}: {}\n", lines.len()));
            for line in lines.iter().take(12) {
                let line: String = line.chars().take(1500).collect();
                said.push_str(&format!("    {line}\n"));
            }
        }
    }
    let _ = std::fs::write(folder.join("case.cfg"), settings);
    let _ = std::fs::write(folder.join("said.txt"), said);
}

/// A case read back from its folder. The project has the references of
/// `references` and nothing else of the machine it was found on.
pub fn load(folder: &Path, references: Vec<(PathBuf, Arc<[u8]>)>) -> (World, Case) {
    let root = PathBuf::from("/p");
    let settings = std::fs::read_to_string(folder.join("case.cfg")).expect("case.cfg");
    let mut values: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for line in settings.lines() {
        if let Some((key, value)) = line.split_once('=') {
            values.entry(key).or_default().push(value);
        }
    }
    let first = |key: &str| values.get(key).map_or("", |all| all[0]);
    let paths = |key: &str| -> Vec<PathBuf> {
        values
            .get(key)
            .into_iter()
            .flatten()
            .map(|path| root.join(path))
            .collect()
    };
    let symbols = first("symbols").split(';').map(str::to_owned).collect();
    let version = first("versions").split(',').next().unwrap_or("").to_owned();
    let nullable = first("nullable") == "true";
    let mut world = World::new(root.clone(), symbols, version.clone(), nullable, references);
    world.writes = match first("writes") {
        "Declarations" => Writes::Declarations,
        "Bodies" => Writes::Bodies,
        _ => Writes::Nothing,
    };
    if !first("split").is_empty() {
        world.apart(root.join(first("split")));
    }
    let texts = |step: usize| -> Texts {
        let from = folder.join(format!("step-{step}"));
        let mut files = Vec::new();
        rustlyn_ide::project::files_under(&from, &mut files);
        files
            .into_iter()
            .filter_map(|file| {
                let path = root.join(file.strip_prefix(&from).ok()?);
                Some((path, Arc::from(std::fs::read_to_string(&file).ok()?)))
            })
            .collect()
    };
    let mut steps = Vec::new();
    for said in values.get("step").into_iter().flatten() {
        let at: usize = said.split(' ').next().unwrap_or("").parse().expect("a step");
        let mut changes: Changes = texts(at)
            .into_iter()
            .map(|(path, text)| (path, Some(text)))
            .collect();
        for gone in values.get("gone").into_iter().flatten() {
            if let Some((step, path)) = gone.split_once(' ')
                && step == at.to_string()
            {
                changes.insert(root.join(path), None);
            }
        }
        steps.push(Step {
            changes,
            reread: said.contains("reread=true"),
            derived: said.contains("derived=true"),
        });
    }
    let case = Case {
        base: texts(0),
        steps,
        look: Look {
            paths: paths("look"),
            everything: first("everything") == "true",
            asked: paths("ask"),
            seed: first("seed").parse().unwrap_or(0),
            questions: first("questions").parse().unwrap_or(0),
            only: None,
        },
        own_order: first("own_order") == "true",
        strict: true,
    };
    (world, case)
}
