//! What can be seen of a compilation, written so that two of them can be
//! compared: no numbers of symbols or trees, only names, files and places.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rustlyn_ide::semantic::Semantic;
use rustlyn_semantics::{SymbolId, SymbolKind};
use rustlyn_syntax::SyntaxKind;

use crate::world::{Rng, World, parallel};

/// One way two compilations differ.
#[derive(Clone, Debug)]
pub struct Difference {
    /// `diagnostics`, `symbols`, `answers`, `files`, `panic`.
    pub what: &'static str,
    /// The same for the same defect, more or less: what is counted by.
    pub sign: String,
    /// Only in the compilation made of another.
    pub made: Vec<String>,
    /// Only in the one compiled from nothing.
    pub whole: Vec<String>,
    /// The files it was seen in.
    pub paths: Vec<PathBuf>,
}

/// Every diagnostic of each file.
pub fn diagnostics(
    world: &World,
    semantic: &Semantic,
    paths: &[PathBuf],
) -> Vec<(PathBuf, Vec<String>)> {
    parallel(paths, |path| {
        let mut found: Vec<String> = semantic
            .diagnostics(path, None)
            .map_or_else(|| vec!["not compiled".to_owned()], |found| {
                found
                    .iter()
                    .map(|entry| {
                        format!(
                            "{} {:?} {} {:?} {}",
                            entry.id(),
                            entry.severity(),
                            world.shown(path),
                            entry.span(),
                            entry.message()
                        )
                    })
                    .collect()
            });
        found.sort();
        (path.clone(), found)
    })
}

struct Namer<'a> {
    semantic: &'a Semantic,
    trees: HashMap<usize, String>,
}

impl<'a> Namer<'a> {
    fn new(world: &'a World, semantic: &'a Semantic) -> Self {
        let trees = (0..semantic.compilation().trees().len())
            .filter_map(|tree| Some((tree, world.shown(semantic.path_of(tree)?))))
            .collect();
        Self {
            semantic,
            trees,
        }
    }

    fn symbol(&self, id: SymbolId) -> String {
        let symbols = self.semantic.compilation().symbols();
        let symbol = symbols.get(id);
        let place = symbol.locations.first().map_or(String::new(), |at| {
            let file = self.trees.get(&at.tree).map_or("?", String::as_str);
            format!("@{file}:{}", at.span.start())
        });
        format!("<{:?} {}{place}>", symbol.kind, symbols.qualified_name(id))
    }

    /// The debug text of something, with each `#12` a symbol's name and each
    /// `tree: 3` a file's.
    fn named(&self, text: &str) -> String {
        const TREE: &str = "tree: ";
        let count = self.semantic.compilation().symbols().len();
        let mut out = String::with_capacity(text.len() * 2);
        let mut rest = text;
        loop {
            let hash = rest.find('#');
            let tree = rest.find(TREE);
            let (at, skip) = match (hash, tree) {
                (Some(hash), Some(tree)) if tree < hash => (tree, TREE.len()),
                (Some(hash), _) => (hash, 1),
                (None, Some(tree)) => (tree, TREE.len()),
                (None, None) => break,
            };
            out.push_str(&rest[..at + skip]);
            rest = &rest[at + skip..];
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let number: Option<usize> = rest[..end].parse().ok();
            match number {
                Some(number) if skip == 1 && number < count => {
                    let id = self.id(number);
                    out.push_str(&self.symbol(id));
                }
                Some(number) if skip > 1 => {
                    out.push_str(self.trees.get(&number).map_or("no file", String::as_str));
                }
                _ => out.push_str(&rest[..end]),
            }
            rest = &rest[end..];
        }
        out + rest
    }

    fn id(&self, number: usize) -> SymbolId {
        // Numbers are given out in order, so the one at this place has it.
        self.ids()[number]
    }

    fn ids(&self) -> &[SymbolId] {
        thread_local! {
            static IDS: std::cell::RefCell<&'static [SymbolId]> = const { std::cell::RefCell::new(&[]) };
        }
        let symbols = self.semantic.compilation().symbols();
        IDS.with(|kept| {
            let mut kept = kept.borrow_mut();
            // An identity is only its number: one list, as long as the
            // longest table met, serves them all.
            if kept.len() < symbols.len() {
                let ids: Vec<SymbolId> = symbols.iter().map(|symbol| symbol.id).collect();
                *kept = Box::leak(ids.into_boxed_slice());
            }
            *kept
        })
    }
}

/// Every symbol the source declares in `trees` (all of them where `None`):
/// what it is, what is in it, how its members are found by name, and which
/// nodes declare it. A namespace's members are in no order: that is said to
/// differ.
pub fn symbols(world: &World, semantic: &Semantic, only: Option<&[PathBuf]>) -> Vec<String> {
    let compilation = semantic.compilation();
    let table = compilation.symbols();
    let namer = Namer::new(world, semantic);
    let trees: Option<HashSet<usize>> = only.map(|paths| {
        paths
            .iter()
            .filter_map(|path| semantic.tree_index(path))
            .collect()
    });
    // A namespace may have come with an assembly, and be declared here too.
    let written = |id: SymbolId| {
        if table.get(id).kind == SymbolKind::Namespace {
            !table.get(id).locations.is_empty()
        } else {
            !compilation.is_from_metadata(id)
        }
    };
    let mut out = Vec::new();
    for symbol in table.iter() {
        if symbol.kind == SymbolKind::Local {
            continue;
        }
        let is_namespace = symbol.kind == SymbolKind::Namespace;
        if is_namespace {
            if symbol.locations.is_empty() && symbol.container.is_some() {
                continue;
            }
        } else if compilation.is_from_metadata(symbol.id) {
            continue;
        }
        if let Some(trees) = &trees
            && !is_namespace
            && !symbol.locations.iter().any(|at| trees.contains(&at.tree))
        {
            continue;
        }
        let own: Vec<SymbolId> = symbol
            .members
            .iter()
            .copied()
            .filter(|&id| !is_namespace || written(id))
            .collect();
        if is_namespace {
            if trees.is_some() {
                continue;
            }
            let mut members: Vec<String> = own
                .iter()
                .map(|&id| namer.symbol(id))
                .collect();
            members.sort();
            out.push(format!(
                "namespace {} at {} with {members:?}",
                table.qualified_name(symbol.id),
                namer.named(&format!("{:?}", symbol.locations)),
            ));
        } else {
            out.push(namer.named(&format!("{symbol:?}")));
            // The types of its name there are in its namespace, in the order
            // a lookup meets them.
            if let Some(container) = symbol.container
                && table.get(container).kind == SymbolKind::Namespace
            {
                let found: Vec<String> = table
                    .lookup(container, &symbol.name)
                    .iter()
                    .filter(|&&id| written(id))
                    .map(|&id| namer.symbol(id))
                    .collect();
                out.push(format!("{} by name with {found:?}", namer.symbol(symbol.id)));
            }
        }
        let names: BTreeSet<&str> = own.iter().map(|&id| table.get(id).name.as_str()).collect();
        for name in names {
            let found: Vec<String> = table
                .lookup(symbol.id, name)
                .iter()
                .filter(|&&id| !is_namespace || written(id))
                .map(|&id| namer.symbol(id))
                .collect();
            out.push(format!("{} by name {found:?}", namer.symbol(symbol.id)));
        }
        let nodes = compilation.declaration_nodes(symbol.id);
        if !nodes.is_empty() {
            let shown: Vec<String> = nodes
                .iter()
                .map(|(tree, span)| {
                    let back = compilation.declared_symbol(*tree, *span) == Some(symbol.id);
                    let file = namer.trees.get(tree).map_or("no file", String::as_str);
                    format!("{file} {span:?} {back}")
                })
                .collect();
            out.push(format!("{} nodes {shown:?}", namer.symbol(symbol.id)));
        }
    }
    let mut extensions: Vec<&str> = compilation.extension_method_names().collect();
    extensions.sort_unstable();
    for name in extensions {
        for (what, ids) in [
            ("extension", compilation.extension_methods(name)),
            ("extension member", compilation.extension_members(name)),
        ] {
            let mut found: Vec<String> = ids
                .iter()
                .filter(|&&id| !compilation.is_from_metadata(id))
                .map(|&id| namer.symbol(id))
                .collect();
            found.sort();
            if !found.is_empty() && trees.is_none() {
                out.push(format!("{what} {name}: {found:?}"));
            }
        }
    }
    if trees.is_none() {
        let mut global: Vec<&str> = compilation
            .global_using_trees()
            .iter()
            .map(|tree| namer.trees.get(tree).map_or("no file", String::as_str))
            .collect();
        global.sort_unstable();
        out.push(format!("global usings in {global:?}"));
    }
    out.sort();
    out
}

/// Who derives from whom, by name.
pub fn derivation(world: &World, semantic: &Semantic) -> Vec<String> {
    let namer = Namer::new(world, semantic);
    let mut out: Vec<String> = semantic
        .compilation()
        .source_derivation_map()
        .iter()
        .map(|(&base, derived)| {
            let mut derived: Vec<String> = derived.iter().map(|&id| namer.symbol(id)).collect();
            derived.sort();
            format!("{} is the base of {derived:?}", namer.symbol(base))
        })
        .collect();
    out.sort();
    out
}

/// What an editor is told about `count` names of `path`, picked by `seed`.
pub fn answers(
    world: &World,
    semantic: &Semantic,
    path: &Path,
    seed: u64,
    count: usize,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(tree) = semantic
        .tree_index(path)
        .and_then(|index| semantic.compilation().trees().get(index))
    else {
        return out;
    };
    let names: Vec<(u32, u32)> = tree
        .root()
        .descendant_tokens()
        .filter(|token| token.kind() == SyntaxKind::IdentifierToken && !token.is_missing())
        .map(|token| (token.span().start(), token.span().end()))
        .collect();
    let mut rng = Rng::new(seed);
    let file = world.shown(path);
    // Each of them once, where that is no more than is asked for.
    let all = count >= names.len();
    for round in 0..count.min(names.len()) {
        let (start, end) = if all {
            names[round]
        } else {
            names[rng.below(names.len())]
        };
        let definition = semantic.definition(path, start, None).map(|(word, found)| {
            let mut found: Vec<String> = found.iter().map(|at| format!("{at:?}")).collect();
            found.sort();
            (word, found)
        });
        out.push(format!("definition {file}:{start} {definition:?}"));
        let hover = semantic.quick_info(path, start, None);
        out.push(format!("hover {file}:{start} {hover:?}"));
        if all || round % 3 == 0 {
            let uses = semantic.references(path, start, None);
            out.push(format!("references {file}:{start} {uses:?}"));
        }
        if all || round % 3 == 1 {
            let at = if rng.chance(50) { end } else { start };
            if let Some(list) = semantic.completions(path, at, None) {
                let mut items: Vec<String> = list
                    .items
                    .into_iter()
                    .map(|mut item| {
                        item.symbol = None;
                        format!("completion {file}:{at} {item:?}")
                    })
                    .collect();
                items.sort();
                out.append(&mut items);
            }
        }
    }
    out
}

/// The lines of `one` that `other` does not have, counted.
fn without(one: &[String], other: &[String]) -> Vec<String> {
    let mut known: HashMap<&str, usize> = HashMap::new();
    for line in other {
        *known.entry(line).or_default() += 1;
    }
    one.iter()
        .filter(|line| match known.get_mut(line.as_str()) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

pub fn difference(
    what: &'static str,
    made: &[String],
    whole: &[String],
    paths: &[PathBuf],
) -> Option<Difference> {
    if made == whole {
        return None;
    }
    let (only_made, only_whole) = (without(made, whole), without(whole, made));
    if only_made.is_empty() && only_whole.is_empty() {
        return None;
    }
    // By the first word of each line: the number of a diagnostic, the kind
    // of a symbol or of a question.
    let words = |lines: &[String], mark: &str| -> BTreeSet<String> {
        lines
            .iter()
            .map(|line| {
                let kind = if what == "symbols" {
                    match line.split_once("kind: ") {
                        Some((_, rest)) => rest.split(',').next().unwrap_or(""),
                        None if line.contains(" by name ") => "by-name",
                        None if line.contains(" nodes ") => "nodes",
                        None => line.split(' ').next().unwrap_or(""),
                    }
                } else {
                    line.split(' ').next().unwrap_or("")
                };
                format!("{mark}{kind}")
            })
            .collect()
    };
    let mut sign: Vec<String> = words(&only_made, "+").into_iter().collect();
    sign.extend(words(&only_whole, "-"));
    Some(Difference {
        what,
        sign: format!("{what} {}", sign.join(" ")),
        made: only_made,
        whole: only_whole,
        paths: paths.to_vec(),
    })
}

/// How far to look.
#[derive(Clone, Debug)]
pub struct Look {
    /// The files whose diagnostics and symbols are compared.
    pub paths: Vec<PathBuf>,
    /// All that is declared, and who derives from whom.
    pub everything: bool,
    /// The files questions are asked about.
    pub asked: Vec<PathBuf>,
    pub seed: u64,
    pub questions: usize,
    /// The one thing looked at, where that is all that is wanted.
    pub only: Option<&'static str>,
}

/// The same asked of two compilations, side by side.
fn both<R: Send>(made: &Semantic, whole: &Semantic, ask: impl Fn(&Semantic) -> R + Sync) -> (R, R) {
    let mut asked = parallel(&[made, whole], |semantic| ask(semantic));
    let whole = asked.pop().expect("two");
    (asked.pop().expect("two"), whole)
}

/// How `made` differs from `whole`, which has the same files.
pub fn compare(world: &World, made: &Semantic, whole: &Semantic, look: &Look) -> Vec<Difference> {
    let mut out = Vec::new();
    let started = std::time::Instant::now();
    let told = |what: &str| {
        if std::env::var_os("REBUILD_TIMES").is_some() {
            println!("      {what} done at {:?}", started.elapsed());
        }
    };
    let wanted = |what: &str| look.only.is_none_or(|only| only == what);
    let read: &[PathBuf] = if wanted("diagnostics") { &look.paths } else { &[] };
    let (one, other) = both(made, whole, |semantic| diagnostics(world, semantic, read));
    let differing: Vec<PathBuf> = one
        .iter()
        .zip(&other)
        .filter(|(one, other)| one.1 != other.1)
        .map(|(one, _)| one.0.clone())
        .collect();
    let flat = |found: Vec<(PathBuf, Vec<String>)>| -> Vec<String> {
        found.into_iter().flat_map(|(_, lines)| lines).collect()
    };
    out.extend(difference(
        "diagnostics",
        &flat(one),
        &flat(other),
        &differing,
    ));
    told("diagnostics");
    let only = (!look.everything).then_some(look.paths.as_slice());
    if wanted("symbols") {
        let (one, other) = both(made, whole, |semantic| symbols(world, semantic, only));
        out.extend(difference("symbols", &one, &other, &look.paths));
    }
    told("symbols");
    if look.everything && wanted("derivation") {
        let (one, other) = both(made, whole, |semantic| derivation(world, semantic));
        out.extend(difference("derivation", &one, &other, &look.paths));
    }
    for path in look.asked.iter().filter(|_| wanted("answers")) {
        let (one, other) = both(made, whole, |semantic| {
            answers(world, semantic, path, look.seed, look.questions)
        });
        out.extend(difference(
            "answers",
            &one,
            &other,
            std::slice::from_ref(path),
        ));
    }
    told("answers");
    out
}

/// Takes out of `found` what is a defect written down already, and gives back
/// which: an edit after it is still worth looking at. `reread` says whether a
/// snapshot was read since the last compile from nothing.
pub fn without_known(found: Vec<Difference>, reread: bool) -> (Vec<Difference>, Vec<&'static str>) {
    let mut known: BTreeSet<&'static str> = BTreeSet::new();
    let mut left = Vec::new();
    for one in found {
        let mut lost = |line: &String, only_whole: bool| -> bool {
            // A snapshot has no diagnostics of declaring.
            let duplicate = line.starts_with("CS0101 ") || line.starts_with("CS0102 ");
            if one.what == "diagnostics" && reread && duplicate && only_whole {
                known.insert("CS0101 and CS0102 lost by a snapshot");
                return false;
            }
            // A record of a file left alone keeps what its old base gave it.
            let of_record = ["<Clone>$", "PrintMembers", "EqualityContract"]
                .iter()
                .any(|name| line.contains(&format!("name: \"{name}\"")));
            if one.what == "symbols" && of_record {
                known.insert("a record keeps the members of its old base");
                return false;
            }
            true
        };
        let mut made: Vec<String> = one
            .made
            .iter()
            .filter(|line| lost(line, false))
            .cloned()
            .collect();
        let mut whole: Vec<String> = one
            .whole
            .iter()
            .filter(|line| lost(line, true))
            .cloned()
            .collect();
        // A namespace that came with an assembly is not found in the source.
        if one.what == "answers" {
            let place = |line: &str| line.split(" Some(").next().unwrap_or("").to_owned();
            let nowhere: HashSet<String> = made
                .iter()
                .filter(|line| line.starts_with("definition ") && line.ends_with(", []))"))
                .map(|line| place(line))
                .collect();
            let there: HashSet<String> = whole
                .iter()
                .filter(|line| line.contains("kind: Namespace") && nowhere.contains(&place(line)))
                .map(|line| place(line))
                .collect();
            if !there.is_empty() {
                known.insert("the definition of a namespace of an assembly");
                made.retain(|line| !there.contains(&place(line)));
                whole.retain(|line| !there.contains(&place(line)));
            }
            // Of two of one name, a list shows the one met first, and an edit
            // changes which that is.
            let bare = |line: &str| match (line.find(", detail: "), line.find(", rank: ")) {
                (Some(from), Some(to)) if from < to => format!("{}{}", &line[..from], &line[to..]),
                _ => line.to_owned(),
            };
            let listed = |lines: &[String]| -> Vec<String> {
                let mut listed: Vec<String> = lines
                    .iter()
                    .filter(|line| line.starts_with("completion "))
                    .map(|line| bare(line))
                    .collect();
                listed.sort();
                listed
            };
            if !listed(&made).is_empty() && listed(&made) == listed(&whole) {
                known.insert("a completion list describes another of the same name");
                made.retain(|line| !line.starts_with("completion "));
                whole.retain(|line| !line.starts_with("completion "));
            }
        }
        // The rest is told by what makes the two sides the same: only that is
        // taken for the defect, and a line is left where anything else is.
        let ways: [(&str, &'static str, fn(&str) -> Option<String>); 5] = [
            (
                "diagnostics",
                "an anonymous type keeps its number",
                unnumbered,
            ),
            (
                "symbols",
                "an anonymous type keeps its number",
                |line| (!line.contains("<>f__AnonymousType")).then(|| line.to_owned()),
            ),
            (
                "symbols",
                "a namespace is met before a type of its name, or after",
                in_order,
            ),
            (
                "symbols",
                "a namespace of an assembly keeps its place",
                without_places,
            ),
            (
                "derivation",
                "a base is found by what was asked before",
                by_last_name,
            ),
        ];
        for (what, name, same) in ways {
            if one.what != what || made.is_empty() && whole.is_empty() {
                continue;
            }
            let of = |lines: &[String]| -> Vec<String> {
                let mut of: Vec<String> = lines.iter().filter_map(|line| same(line)).collect();
                of.sort();
                of
            };
            let (first, second) = (of(&made), of(&whole));
            let (left_made, left_whole) = (without(&first, &second), without(&second, &first));
            if left_made.len() + left_whole.len() < made.len() + whole.len() {
                known.insert(name);
                made.retain(|line| same(line).is_some_and(|line| left_made.contains(&line)));
                whole.retain(|line| same(line).is_some_and(|line| left_whole.contains(&line)));
            }
        }
        if matches!(one.what, "panic" | "files") {
            left.push(one);
        } else {
            left.extend(difference(one.what, &made, &whole, &one.paths));
        }
    }
    (left, known.into_iter().collect())
}

/// A line with the numbers of anonymous types gone.
fn unnumbered(line: &str) -> Option<String> {
    const NAME: &str = "<>f__AnonymousType";
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(NAME) {
        out.push_str(&rest[..at + NAME.len()]);
        rest = rest[at + NAME.len()..].trim_start_matches(|c: char| c.is_ascii_digit());
    }
    Some(out + rest)
}

/// What a name finds in a namespace, with a namespace of that name put first:
/// where it is among the types is not kept. The types are, among themselves.
fn in_order(line: &str) -> Option<String> {
    let Some((name, list)) = line
        .split_once(" by name with ")
        .or_else(|| line.split_once(" by name "))
        .filter(|(_, list)| list.starts_with('['))
    else {
        return Some(line.to_owned());
    };
    let mut names: Vec<&str> = list.trim_matches(['[', ']']).split(", \"<").collect();
    for one in &mut names {
        *one = one.trim_start_matches("\"<").trim_end_matches('"');
    }
    names.sort_by_key(|one| !one.starts_with("Namespace"));
    Some(format!("{name} finds {names:?}"))
}

/// A line without the places of the namespaces in it.
fn without_places(line: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find("<Namespace ") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find('>').map_or(rest.len(), |end| end + 1);
        out.push_str(rest[..end].split('@').next().unwrap_or(""));
        rest = &rest[end..];
    }
    out.push_str(rest);
    if out.starts_with("namespace ") {
        while let Some(at) = out.find("span: [") {
            let end = out[at..].find(')').map_or(out.len(), |end| at + end + 1);
            out.replace_range(at..end, "");
        }
    }
    Some(out)
}

/// Who derives from whom, by the last part of the base's name.
fn by_last_name(line: &str) -> Option<String> {
    let (base, derived) = line.split_once(" is the base of ")?;
    let name = base.split('@').next().unwrap_or("");
    let last = name.rsplit(['.', ' ']).next().unwrap_or("");
    Some(format!("{last} is the base of {derived}"))
}
