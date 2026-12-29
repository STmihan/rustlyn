//! A compilation made from another whose files declare other things now:
//! members added or gone, files added or gone.
//!
//! [`Compilation::with_trees_replaced`] serves the edits that declare nothing
//! new. For the rest the whole program used to be declared again, which on a
//! large project is parsing tens of thousands of files because one of them
//! got a field. But a declaration belongs to its file, and to nothing else
//! except the other parts of a partial type. So the edited files, and every
//! file with another part of a type of theirs, are taken out of the symbol
//! table and declared into it again; the rest of the table, and all that was
//! read out of referenced assemblies, stays as it is.
//!
//! A symbol taken out leaves an empty record behind, since the others are
//! known by their numbers. The new ones are numbered after everything there
//! is, past the symbols from metadata.
//!
//! The numbers of what was declared again no longer say what comes first, and
//! a file added since is numbered after the rest whatever its place among
//! them. So a compilation keeps the order of its files beside their numbers
//! ([`Compilation::tree_rank`]), and whatever takes the first of several
//! things — the one of two types of a name that is the duplicate, the
//! extension method an ambiguous call shows — goes by
//! [`Compilation::order_of`]. It answers as one declared whole does.
//!
//! What a file alone does not decide is refused, and the caller declares the
//! whole program: records, whose members depend on their bases, a class with
//! a primary constructor, extension blocks, top-level statements, and a new
//! shape of `new { ... }`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, RwLock};

use rustlyn_syntax::{ParseOptions, SyntaxKind, SyntaxNode, SyntaxTree, parse_with};
use rustlyn_text::{SourceText, TextSpan};

use crate::compilation::{Compilation, CompilationDiagnostic, SymbolCache, has_global_using};
use crate::declarations::DeclaringNodes;
use crate::declare::{Declared, Declarer, EditedTrees, TreeSource};
use crate::symbol::{Detail, Local, Location, Modifiers, Symbol, SymbolId, SymbolKind, Symbols};

/// What happened to one file.
#[derive(Clone, Debug)]
pub enum FileEdit {
    /// The file at this place has this text now.
    Replaced(usize, SyntaxTree),
    /// A new file, and the one it goes in front of: the last without one.
    /// Several in front of one file are in the order they are given.
    Added {
        tree: SyntaxTree,
        before: Option<usize>,
    },
    /// The file at this place is gone. An empty one stays there, so that the
    /// others keep their places.
    Removed(usize),
}

/// The most files declared again: past this many, declaring all of them at
/// once is no slower.
const MOST_FILES: usize = 400;

/// How much of the table may be empty records before it is made anew, as a
/// part of what the source declares.
const MOST_EMPTY: usize = 4;

/// So many are never too many: a small program is all edited soon.
const FEW: usize = 1 << 12;

impl Compilation {
    /// This compilation with some of its files edited, added or gone, and
    /// the places of the added ones, in their order — or `None` where only
    /// declaring the whole program tells what the edit makes of it.
    ///
    /// The numbers of the symbols and of the added files differ from those
    /// of the compilation declared whole. Nothing else does.
    #[must_use]
    pub fn with_files_edited(&self, edits: Vec<FileEdit>) -> Option<(Self, Vec<usize>)> {
        if edits.is_empty() || edits.len() > MOST_FILES {
            return None;
        }
        let timing = crate::timing::phase("splice");
        let mut fresh: BTreeMap<usize, SyntaxTree> = BTreeMap::new();
        let mut added = Vec::new();
        let mut places = Vec::new();
        for edit in edits {
            let (index, tree) = match edit {
                FileEdit::Replaced(index, tree) => (index, tree),
                FileEdit::Added { tree, before } => {
                    let index = self.trees.len() + added.len();
                    added.push(index);
                    places.push((index, before));
                    (index, tree)
                }
                FileEdit::Removed(index) => {
                    let name = self.trees.source(index)?.name().to_string();
                    let empty = SourceText::new(name, "");
                    let defined = self.trees.defined(index).iter().cloned();
                    let version = self.trees.language_version(index)?;
                    let options =
                        ParseOptions::with_symbols(defined).with_language_version(version);
                    (index, parse_with(empty, &options))
                }
            };
            if index < self.corlib_trees || fresh.insert(index, tree).is_some() {
                return None;
            }
        }
        let tree_ranks = self.ranks_with(&places)?;
        let rank = |tree: usize| tree_ranks.get(tree).map_or(tree, |&rank| rank as usize);
        let closing = crate::timing::phase("splice: other parts");
        self.add_other_parts(&mut fresh)?;
        drop(closing);

        let old: Vec<(usize, SyntaxTree)> = {
            let places: Vec<usize> = fresh
                .keys()
                .copied()
                .filter(|index| *index < self.trees.len())
                .collect();
            let trees = crate::parallel::map(&places, |&index| self.trees.get_ephemeral(index));
            places
                .into_iter()
                .zip(trees)
                .map(|(index, tree)| Some((index, tree?)))
                .collect::<Option<_>>()?
        };
        if old.iter().any(|(_, tree)| needs_the_whole(&tree.root()))
            || fresh.values().any(|tree| needs_the_whole(&tree.root()))
        {
            return None;
        }
        if self.a_base_may_change(&old, &fresh) {
            return None;
        }

        let mut order: Vec<usize> = fresh.keys().copied().collect();
        order.sort_by_key(|&tree| rank(tree));
        let trees = EditedTrees::new(&fresh, order, &self.trees);
        let moved = self.anonymous_types_moved(&fresh, &trees, &rank)?;

        let cloning = crate::timing::phase("splice: clone the table");
        let mut symbols = self.symbols.clone();
        drop(cloning);
        let declaring = crate::timing::phase("splice: declare");
        // The first place of a namespace is where it stands in its own, and
        // may be another after this for each that a file of these declares.
        let mut placed = BTreeSet::new();
        let emptied = self.take_out(&mut symbols, &fresh, &moved, &mut placed)?;
        let before = symbols.len();
        let metadata = self.metadata_floor..self.metadata_end;
        let mut declarer = Declarer::over(
            symbols,
            self.global,
            TreeSource::Edited(&trees),
            metadata.clone(),
        );
        declarer.declare_all();
        let Declared {
            mut symbols,
            diagnostics: declared_diagnostics,
            syntax_diagnostics,
            declarations: new_declarations,
            ..
        } = Declared::from(declarer);
        drop(trees);
        prune_namespaces(&mut symbols, emptied, &metadata);
        placed.extend(
            symbols
                .iter()
                .filter(|symbol| symbol.kind == SymbolKind::Namespace)
                .filter(|symbol| {
                    let mut files = symbol.locations.iter();
                    files.any(|at| fresh.contains_key(&at.tree))
                })
                .map(|symbol| symbol.id),
        );
        let unordered: Vec<SymbolId> = symbols
            .iter()
            .filter(|symbol| symbol.kind == SymbolKind::Namespace)
            .filter(|symbol| {
                let places = &symbol.locations;
                !places.is_sorted_by_key(|at| (rank(at.tree), at.span.start()))
            })
            .map(|symbol| symbol.id)
            .collect();
        for id in unordered {
            symbols
                .get_mut(id)
                .locations
                .sort_by_key(|at| (rank(at.tree), at.span.start()));
        }
        order_by_place(&mut symbols, before, &placed, &metadata, &rank);
        number_anonymous_types(&mut symbols, self.global, &self.anonymous_types, &rank);
        if symbols.len() - self.metadata_end > FEW.max(self.metadata_floor / MOST_EMPTY) {
            return None;
        }

        drop(declaring);
        let placing = crate::timing::phase("splice: declarations");
        let edited = |tree: usize| fresh.contains_key(&tree);
        let mut of_edited: BTreeMap<usize, Vec<(TextSpan, SymbolId)>> =
            fresh.keys().map(|&tree| (tree, Vec::new())).collect();
        for ((tree, span), symbol) in new_declarations {
            of_edited.entry(tree).or_default().push((span, symbol));
        }
        let declarations = self
            .declarations
            .with_files(self.trees.len() + added.len(), of_edited.into_iter());

        drop(placing);
        // Syntax first, file by file, then what declaring found.
        let syntax = self.syntax_diagnostic_count.min(self.diagnostics.len());
        let (old_syntax, old_declared) = self.diagnostics.split_at(syntax);
        let kept = |entries: &[CompilationDiagnostic]| -> Vec<CompilationDiagnostic> {
            entries
                .iter()
                .filter(|entry| !edited(entry.tree))
                .cloned()
                .collect()
        };
        let tagged = |(tree, diagnostic)| CompilationDiagnostic { tree, diagnostic };
        let mut diagnostics = kept(old_syntax);
        diagnostics.extend(syntax_diagnostics.into_iter().map(tagged));
        diagnostics.sort_by_key(|entry| rank(entry.tree));
        let syntax_diagnostic_count = diagnostics.len();
        diagnostics.extend(kept(old_declared));
        diagnostics.extend(declared_diagnostics.into_iter().map(tagged));
        diagnostics[syntax_diagnostic_count..]
            .sort_by_key(|entry| (rank(entry.tree), entry.diagnostic.span().start()));

        let mut global_using_trees: Vec<usize> = self
            .global_using_trees
            .iter()
            .copied()
            .filter(|tree| !edited(*tree))
            .collect();
        global_using_trees.extend(
            fresh
                .iter()
                .filter(|(_, tree)| has_global_using(tree))
                .map(|(index, _)| *index),
        );
        global_using_trees.sort_unstable_by_key(|&tree| rank(tree));

        let mut compilation = Self {
            trees: self.trees.with_edited(&fresh),
            global_using_trees,
            symbols,
            global: self.global,
            diagnostics,
            syntax_diagnostic_count,
            special_types: self.special_types,
            well_known: self.well_known,
            declarations,
            declaration_nodes: DeclaringNodes::default(),
            anonymous_types: self.anonymous_types.clone(),
            corlib_trees: self.corlib_trees,
            loaded: self.loaded.clone(),
            metadata_floor: self.metadata_floor,
            metadata_end: self.metadata_end,
            tree_ranks,
            adopted: Vec::new(),
            base_types: SymbolCache::new(self.metadata_floor),
            overridden_parameters: SymbolCache::new(self.metadata_floor),
            resolving: Mutex::new(HashSet::new()),
            extensions: HashMap::new(),
            extension_members: HashMap::new(),
            conversions: RwLock::new(HashMap::new()),
            constants: RwLock::new(HashMap::new()),
            circular_constants: RwLock::new(BTreeSet::new()),
            imports: RwLock::new(HashMap::new()),
            global_imports: RwLock::new(HashMap::new()),
            obsolete: std::sync::OnceLock::new(),
            metadata_names: RwLock::new(HashMap::new()),
            inheritance: RwLock::new(HashMap::new()),
            all_bases: RwLock::new(HashMap::new()),
            extended_types: RwLock::new(HashMap::new()),
            implicit_conversions: RwLock::new(HashMap::new()),
            symbol_types: SymbolCache::new(self.metadata_floor),
            anonymous_delegates: Mutex::new(crate::delegates::AnonymousDelegates::default()),
            options: self.options.clone(),
            priorities: std::sync::OnceLock::new(),
            source_derivation: std::sync::OnceLock::new(),
            metadata_derivation: std::sync::OnceLock::new(),
            assembly_references: self.assembly_references.clone(),
            namespaces_seen: RwLock::new(HashMap::new()),
            source_friends: self.source_friends.clone(),
            metadata_references: self.metadata_references.clone(),
            assembly_nullable: self.assembly_nullable.clone(),
            tree_assemblies_also: self.tree_assemblies_also.clone(),
            tree_assemblies: self.tree_assemblies.clone(),
        };
        let indexing = crate::timing::phase("splice: indexes");
        compilation.derive_indexes();
        drop(indexing);

        // What the attributes of the other files say stays said. The
        // priorities first: binding an attribute may ask for them.
        let replaced: Vec<(usize, SyntaxTree)> = fresh.into_iter().collect();
        if let Some(previous) = self.priorities.get() {
            let updated =
                previous.carried_over(&compilation, &replaced, crate::priority::PRIORITIES);
            let _ = compilation.priorities.set(updated);
        }
        if let Some(previous) = self.obsolete.get() {
            let updated = previous.carried_over(&compilation, &replaced, crate::obsolete::NOTICES);
            let _ = compilation.obsolete.set(updated);
        }
        drop(timing);
        Some((compilation, added))
    }

    /// Where every tree stands once those of `places` are there too, each in
    /// front of the tree it is given with; empty where the numbers say it.
    /// `None` where that tree is not there.
    fn ranks_with(&self, places: &[(usize, Option<usize>)]) -> Option<Vec<u32>> {
        if self.tree_ranks.is_empty() && places.iter().all(|(_, before)| before.is_none()) {
            return Some(Vec::new());
        }
        let mut in_front: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut last = Vec::new();
        for &(tree, before) in places {
            match before {
                Some(before) if before < self.trees.len() => {
                    in_front.entry(before).or_default().push(tree);
                }
                Some(_) => return None,
                None => last.push(tree),
            }
        }
        let mut order = Vec::with_capacity(self.trees.len() + places.len());
        for tree in self.trees_in_order() {
            order.extend(in_front.remove(&tree).unwrap_or_default());
            order.push(tree);
        }
        order.extend(last);
        if order.is_sorted() {
            return Some(Vec::new());
        }
        let mut ranks = vec![0; order.len()];
        for (rank, tree) in order.into_iter().enumerate() {
            ranks[tree] = u32::try_from(rank).ok()?;
        }
        Some(ranks)
    }

    /// Whether the base of a record in a file that is not edited may be
    /// another type now: what a record is given by the language depends on
    /// it. That takes a type added, gone or renamed, or another `global
    /// using`, and is told by the name being written where the record is or
    /// where an alias every file sees is.
    fn a_base_may_change(
        &self,
        old: &[(usize, SyntaxTree)],
        fresh: &BTreeMap<usize, SyntaxTree>,
    ) -> bool {
        let names = |trees: &mut dyn Iterator<Item = &SyntaxTree>| {
            let mut names = HashSet::new();
            for tree in trees {
                names_of_types(&tree.root(), "", &mut names);
            }
            names
        };
        let before = names(&mut old.iter().map(|(_, tree)| tree));
        let after = names(&mut fresh.values());
        let changed: HashSet<&str> = before
            .symmetric_difference(&after)
            .map(|(_, name, _)| name.as_str())
            .collect();
        let usings = self
            .global_using_trees
            .iter()
            .any(|tree| fresh.contains_key(tree))
            || fresh.values().any(has_global_using);
        if changed.is_empty() && !usings {
            return false;
        }
        let records: BTreeSet<usize> = self
            .symbols
            .iter()
            .filter(|symbol| {
                matches!(
                    symbol.type_kind(),
                    Some(crate::TypeKind::Record | crate::TypeKind::RecordStruct)
                ) && self.is_declared(symbol.id)
            })
            .filter(|symbol| {
                symbol
                    .as_named_type()
                    .is_some_and(|detail| !detail.base_types.is_empty())
            })
            .flat_map(|symbol| symbol.locations.iter().map(|at| at.tree))
            .collect();
        if records.is_empty() {
            return false;
        }
        usings
            || records.iter().chain(&self.global_using_trees).any(|&tree| {
                self.trees
                    .source(tree)
                    .is_some_and(|source| changed.iter().any(|name| source.text().contains(name)))
            })
    }

    /// Whether a symbol was declared by a file of the program.
    fn is_declared(&self, id: SymbolId) -> bool {
        !(self.metadata_floor..self.metadata_end).contains(&id.index())
    }

    /// Adds to `fresh` every file that has another part of a type with a
    /// part in one of its files, as they were and as they are, until there
    /// is none left: a type is taken out and declared again whole.
    fn add_other_parts(&self, fresh: &mut BTreeMap<usize, SyntaxTree>) -> Option<()> {
        let in_parts: Vec<&[Location]> = self
            .symbols
            .iter()
            .filter(|symbol| symbol.kind == SymbolKind::NamedType && symbol.locations.len() > 1)
            .filter(|symbol| self.is_declared(symbol.id))
            .map(|symbol| symbol.locations.as_slice())
            .collect();
        let mut looked_at: HashSet<usize> = HashSet::new();
        loop {
            let mut wanted: BTreeSet<usize> = BTreeSet::new();
            for locations in &in_parts {
                if locations.iter().any(|at| fresh.contains_key(&at.tree)) {
                    wanted.extend(locations.iter().map(|at| at.tree));
                }
            }
            for (&index, tree) in fresh.iter() {
                if looked_at.insert(index) {
                    self.other_parts_of(&tree.root(), Some(self.global), &mut wanted);
                }
            }
            wanted.retain(|index| !fresh.contains_key(index));
            if wanted.is_empty() {
                return Some(());
            }
            if fresh.len() + wanted.len() > MOST_FILES
                || wanted.iter().any(|index| *index < self.corlib_trees)
            {
                return None;
            }
            for index in wanted {
                fresh.insert(index, self.trees.get_ephemeral(index)?);
            }
        }
    }

    /// The files that declare a type `scope` declares too, by the table as
    /// it is. `container` is what the scope is there, `None` where nothing.
    fn other_parts_of(
        &self,
        scope: &SyntaxNode,
        container: Option<SymbolId>,
        found: &mut BTreeSet<usize>,
    ) {
        let Some(container) = container else {
            return;
        };
        for child in scope.children() {
            match child.kind() {
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                    let mut inner = Some(container);
                    for part in crate::declare::namespace_parts(&child) {
                        inner = inner.and_then(|at| self.symbols.lookup_namespace(at, &part));
                    }
                    self.other_parts_of(&child, inner, found);
                }
                kind if is_type_declaration(kind) => {
                    let Some((name, arity)) = crate::declare::type_name(&child) else {
                        continue;
                    };
                    for &id in self.symbols.lookup(container, &name) {
                        let symbol = self.symbols.get(id);
                        if symbol
                            .as_named_type()
                            .is_some_and(|detail| detail.arity == arity)
                            && self.is_declared(id)
                            && !symbol.modifiers.contains(Modifiers::FILE)
                        {
                            found.extend(symbol.locations.iter().map(|at| at.tree));
                            self.other_parts_of(&child, Some(id), found);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Where each class of a `new { ... }` that an edited file is or was the
    /// first to write is written now; `None` where a shape is new, or where
    /// a file that is not edited may be the first to write it now.
    fn anonymous_types_moved(
        &self,
        fresh: &BTreeMap<usize, SyntaxTree>,
        trees: &EditedTrees<'_>,
        rank: &dyn Fn(usize) -> usize,
    ) -> Option<HashMap<SymbolId, Location>> {
        let mut written: HashMap<Vec<String>, Location> = HashMap::new();
        for (names, location) in trees.anonymous_shapes() {
            if !self.anonymous_types.contains_key(&names) {
                return None;
            }
            written.entry(names).or_insert(location);
        }
        let mut moved = HashMap::new();
        for (names, &id) in &self.anonymous_types {
            // The class itself is nowhere; what the language gives it is at
            // the expression that was met first.
            let first = place_of_anonymous(&self.symbols, id)?;
            let place = |at: &Location| (rank(at.tree), at.span.start());
            let now = written.get(names);
            if fresh.contains_key(&first.tree) {
                let now = now.filter(|now| rank(now.tree) <= rank(first.tree))?;
                moved.insert(id, *now);
            } else if let Some(now) = now
                && place(now) < place(&first)
            {
                moved.insert(id, *now);
            }
        }
        Some(moved)
    }

    /// Takes what the files of `fresh` declared out of `symbols`, and gives
    /// back the namespaces left without a declaration; into `placed` go all
    /// those these files declared. `None` where a symbol other than a
    /// namespace is half in these files.
    fn take_out(
        &self,
        symbols: &mut Symbols,
        fresh: &BTreeMap<usize, SyntaxTree>,
        moved: &HashMap<SymbolId, Location>,
        placed: &mut BTreeSet<SymbolId>,
    ) -> Option<Vec<SymbolId>> {
        let edited = |at: &Location| fresh.contains_key(&at.tree);
        // What is in an anonymous class moves with it.
        let mut moved = moved.clone();
        let mut gone = vec![false; symbols.len()];
        let mut emptied = Vec::new();
        // Whose members are gone, where the container itself stays.
        let mut left: HashMap<SymbolId, Vec<SymbolId>> = HashMap::new();
        let declared = (0..self.metadata_floor).chain(self.metadata_end..symbols.len());
        // A container is numbered before what is in it. A namespace may have
        // come out of metadata, and have been declared by a file since.
        for index in declared.chain(self.metadata_floor..self.metadata_end) {
            let symbol = &symbols.symbols[index];
            if symbol.kind == SymbolKind::Namespace {
                if symbol.locations.iter().any(edited) {
                    let symbol = &mut symbols.symbols[index];
                    symbol.locations.retain(|at| !edited(at));
                    placed.insert(symbol.id);
                    if symbol.locations.is_empty() {
                        emptied.push(symbol.id);
                    }
                }
                continue;
            }
            if !moved.is_empty() {
                let of_container = symbol.container.and_then(|at| moved.get(&at));
                if let Some(&location) = moved.get(&symbol.id).or(of_container) {
                    moved.insert(symbol.id, location);
                    if !symbol.locations.is_empty() {
                        symbols.symbols[index].locations = vec![location];
                    }
                    continue;
                }
            }
            let inside = symbol
                .container
                .is_some_and(|container| gone[container.index()]);
            let own = symbol.locations.iter().filter(|at| edited(at)).count();
            if own > 0 && own < symbol.locations.len() {
                return None;
            }
            if !inside && own == 0 {
                continue;
            }
            gone[index] = true;
            if !inside && let Some(container) = symbol.container {
                left.entry(container).or_default().push(symbol.id);
            }
        }
        for (container, members) in left {
            let names: HashSet<String> = members
                .iter()
                .map(|member| symbols.symbols[member.index()].name.clone())
                .collect();
            symbols.symbols[container.index()]
                .members
                .retain(|member| !gone[member.index()]);
            if let Some(index) = symbols.known_names_mut(container) {
                for name in names {
                    if let Some(ids) = index.get_mut(&name) {
                        ids.retain(|id| !gone[id.index()]);
                        if ids.is_empty() {
                            index.remove(&name);
                        }
                    }
                }
            }
        }
        for (index, gone) in gone.iter().enumerate() {
            if *gone {
                let id = symbols.symbols[index].id;
                symbols.index.remove(&id);
                symbols.symbols[index] = nothing(id);
            }
        }
        Some(emptied)
    }
}

/// The record a symbol taken out leaves: of nothing, in nothing.
fn nothing(id: SymbolId) -> Symbol {
    Symbol {
        id,
        kind: SymbolKind::Local,
        name: String::new(),
        container: None,
        members: Vec::new(),
        locations: Vec::new(),
        accessibility: crate::symbol::Accessibility::NotApplicable,
        modifiers: Modifiers::empty(),
        detail: Detail::Local(Local { ty: None }),
    }
}

/// Takes out the namespaces no file declares any more and nothing is in,
/// the innermost first.
fn prune_namespaces(
    symbols: &mut Symbols,
    mut emptied: Vec<SymbolId>,
    metadata: &std::ops::Range<usize>,
) {
    emptied.sort_unstable_by(|a, b| b.cmp(a));
    for id in emptied {
        let symbol = symbols.get(id);
        if symbol.locations.is_empty()
            && symbol.members.is_empty()
            && symbol.container.is_some()
            && !metadata.contains(&id.index())
        {
            symbols.detach(id);
            symbols.index.remove(&id);
            symbols.symbols[id.index()] = nothing(id);
        }
    }
}

/// Where a class the language declared for `new { ... }` was met first. The
/// class itself is nowhere; what the language gives it is at the expression.
fn place_of_anonymous(symbols: &Symbols, id: SymbolId) -> Option<Location> {
    symbols
        .get(id)
        .members
        .iter()
        .find_map(|member| symbols.get(*member).locations.first().copied())
}

/// Names the classes of `new { ... }` again, which are numbered in the order
/// they are met in: that is another once the first expression of one moved
/// to another file, or a file came in between.
fn number_anonymous_types(
    symbols: &mut Symbols,
    global: SymbolId,
    types: &HashMap<Vec<String>, SymbolId>,
    rank: &dyn Fn(usize) -> usize,
) {
    let ids: HashSet<SymbolId> = types.values().copied().collect();
    let mut order: Vec<(Option<(usize, u32)>, SymbolId)> = ids
        .iter()
        .map(|&id| {
            let first = place_of_anonymous(symbols, id);
            (first.map(|at| (rank(at.tree), at.span.start())), id)
        })
        .collect();
    order.sort_unstable();
    let mut in_order = order.iter().map(|(_, id)| *id);
    for member in &mut symbols.get_mut(global).members {
        if ids.contains(member) {
            *member = in_order.next().unwrap_or(*member);
        }
    }
    let renamed: Vec<(SymbolId, String)> = order
        .into_iter()
        .enumerate()
        .map(|(ordinal, (_, id))| (id, crate::declare::anonymous_type_name(ordinal)))
        .filter(|(id, name)| symbols.get(*id).name != *name)
        .collect();
    if renamed.is_empty() {
        return;
    }
    let gone: Vec<String> = renamed
        .iter()
        .map(|(id, _)| symbols.get(*id).name.clone())
        .collect();
    if let Some(index) = symbols.known_names_mut(global) {
        for name in gone {
            index.remove(&name);
        }
        for (id, name) in &renamed {
            index.insert(name.clone(), vec![*id]);
        }
    }
    for (id, name) in renamed {
        symbols.get_mut(id).name = name;
    }
}

/// Every type `scope` declares, as its namespace or type, its name, and its
/// arity.
fn names_of_types(scope: &SyntaxNode, within: &str, names: &mut HashSet<(String, String, usize)>) {
    for child in scope.children() {
        match child.kind() {
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                let parts = crate::declare::namespace_parts(&child);
                names_of_types(&child, &format!("{within}.{}", parts.join(".")), names);
            }
            kind if is_type_declaration(kind) => {
                if let Some((name, arity)) = crate::declare::type_name(&child) {
                    names_of_types(&child, &format!("{within}.{name}`{arity}"), names);
                    names.insert((within.to_string(), name, arity));
                }
            }
            _ => {}
        }
    }
}

/// Puts what was declared since `before`, and the namespaces `placed`, where
/// the namespace around has them: what the source declares in the order it is
/// written, and what assemblies declare after it. In the list of what the
/// namespace holds, and among the others of its name.
fn order_by_place(
    symbols: &mut Symbols,
    before: usize,
    placed: &BTreeSet<SymbolId>,
    metadata: &std::ops::Range<usize>,
    rank: &dyn Fn(usize) -> usize,
) {
    let place = |symbols: &Symbols, id: SymbolId| {
        let symbol = symbols.get(id);
        let first = symbol.locations.first();
        // A namespace out of an assembly is the source's too where a file
        // declares it.
        let loaded = metadata.contains(&id.index())
            && (symbol.kind != SymbolKind::Namespace || first.is_none());
        let start = |at: &Location| match is_of_statements(symbols, symbol) {
            true => u32::MAX,
            false => at.span.start(),
        };
        let first = first
            .filter(|_| !loaded)
            .map(|at| (rank(at.tree), start(at)));
        // The classes of `new { ... }` are nowhere, and after the rest.
        (loaded, first.is_none(), first)
    };
    let new: HashSet<(SymbolId, String)> = symbols
        .symbols
        .range(before..symbols.len())
        .chain(placed.iter().map(|id| symbols.get(*id)))
        .filter_map(|symbol| {
            let container = symbol.container?;
            (symbols.get(container).kind == SymbolKind::Namespace)
                .then(|| (container, symbol.name.clone()))
        })
        .collect();
    let containers: BTreeSet<SymbolId> = new.iter().map(|(container, _)| *container).collect();
    for container in containers {
        let mut members = std::mem::take(&mut symbols.get_mut(container).members);
        members.sort_by_cached_key(|id| place(symbols, *id));
        symbols.get_mut(container).members = members;
    }
    for (container, name) in new {
        let mut ids = symbols.lookup(container, &name).to_vec();
        if ids.len() < 2 {
            continue;
        }
        ids.sort_by_key(|id| place(symbols, *id));
        if let Some(index) = symbols.known_names_mut(container) {
            index.insert(name, ids);
        }
    }
}

/// Whether a type is the `Program` made for the statements of a file. It is
/// where the first of them is, and declared after the types of the file,
/// right before its `<Main>$`: a class written there has its members, or the
/// types after it, in between.
fn is_of_statements(symbols: &Symbols, symbol: &Symbol) -> bool {
    symbol.kind == SymbolKind::NamedType
        && symbol.name == "Program"
        && symbol
            .members
            .iter()
            .any(|&id| id.0 == symbol.id.0 + 1 && symbols.get(id).name == "<Main>$")
}

fn is_type_declaration(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::EnumDeclaration
            | SyntaxKind::DelegateDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::RecordStructDeclaration
            | SyntaxKind::UnionDeclaration
    )
}

/// Whether a file declares something that takes more than the file to know.
fn needs_the_whole(scope: &SyntaxNode) -> bool {
    scope.children().any(|child| match child.kind() {
        SyntaxKind::RecordDeclaration
        | SyntaxKind::RecordStructDeclaration
        | SyntaxKind::UnionDeclaration
        | SyntaxKind::ExtensionBlockDeclaration
        | SyntaxKind::GlobalStatement => true,
        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::InterfaceDeclaration => {
            child.child_of_kind(SyntaxKind::ParameterList).is_some() || needs_the_whole(&child)
        }
        SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
            needs_the_whole(&child)
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustlyn_syntax::parse;

    fn trees(files: &[(&str, &str)]) -> Vec<SyntaxTree> {
        files
            .iter()
            .map(|(name, text)| parse(SourceText::new(*name, *text)))
            .collect()
    }

    /// Every symbol the source declares, with the numbers of others in it
    /// given as their names; the same for each declaration. Files are given
    /// as their places. Only the lines are in no order: what a namespace
    /// holds and what shares a name is.
    fn described(compilation: &Compilation) -> Vec<String> {
        let symbols = compilation.symbols();
        let named = |text: &str| -> String {
            let mut out = String::new();
            let mut rest = text;
            while let Some(at) = rest.find('#') {
                out.push_str(&rest[..at]);
                rest = &rest[at + 1..];
                let end = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                match rest[..end].parse::<u32>() {
                    Ok(id) => {
                        let id = SymbolId(id);
                        out.push_str(&format!("<{}>", symbols.qualified_name(id)));
                    }
                    Err(_) => out.push('#'),
                }
                rest = &rest[end..];
            }
            out + rest
        };
        let place = |id: SymbolId| {
            let at = symbols.get(id).locations.first();
            at.map(|at| (compilation.tree_rank(at.tree), at.span))
        };
        let ranked = |mut symbol: Symbol| -> Symbol {
            symbol.for_each_location(&mut |at: &mut Location| {
                at.tree = compilation.tree_rank(at.tree);
            });
            symbol
        };
        let mut out: Vec<String> = compilation
            .declared_symbols()
            .filter(|symbol| symbol.kind != SymbolKind::Local)
            .map(|symbol| {
                let symbol = ranked(symbol.clone());
                let of_container = symbols.index.get(&symbol.id).map(|names| {
                    let sorted: BTreeMap<_, _> =
                        names.iter().filter(|(_, ids)| !ids.is_empty()).collect();
                    format!("{sorted:?}")
                });
                named(&format!("{symbol:?} {of_container:?}"))
            })
            .collect();
        for ((tree, span), id) in compilation.declarations.iter(&compilation.trees_in_order()) {
            let tree = compilation.tree_rank(tree);
            out.push(named(&format!("{tree} {span:?} is {id:?}")));
        }
        for symbol in compilation.declared_symbols() {
            let nodes: Vec<_> = compilation
                .declaration_nodes(symbol.id)
                .iter()
                .map(|(tree, span)| (compilation.tree_rank(*tree), *span))
                .collect();
            if !nodes.is_empty() {
                out.push(named(&format!("{:?} at {nodes:?}", symbol.id)));
            }
        }
        for (name, ids) in &compilation.extensions {
            let places: Vec<_> = ids.iter().map(|id| place(*id)).collect();
            out.push(named(&format!("extension {name}: {ids:?} {places:?}")));
        }
        // The classes of `new { ... }` stand nowhere.
        let types: Vec<SymbolId> = compilation
            .all_types()
            .filter(|ty| !ty.locations.is_empty() || compilation.is_from_metadata(ty.id))
            .map(|ty| ty.id)
            .collect();
        out.push(named(&format!("in all: {types:?}")));
        for symbol in compilation.declared_symbols() {
            if symbol.kind == SymbolKind::NamedType {
                let derived = compilation.derived_source_types(symbol.id, true);
                out.push(named(&format!("{:?} has under it {derived:?}", symbol.id)));
            }
        }
        out.push(named(&format!("{:?}", compilation.special_types)));
        out.sort();
        out
    }

    fn problems(compilation: &Compilation) -> Vec<String> {
        compilation
            .diagnostics()
            .iter()
            .chain(&compilation.semantic_diagnostics())
            .map(|entry| compilation.render(entry))
            .collect()
    }

    /// An assembly to refer to: its symbols come between those the source
    /// was first declared with and those declared since.
    const REFERENCE: &[u8] =
        include_bytes!("../../rustlyn-decompile/tests/fixtures/roslyn_sample.dll");

    /// `files` with the core library in source, and `references` beside it.
    fn compiled(files: Vec<SyntaxTree>, references: &[&[u8]]) -> Compilation {
        let mut all = vec![parse(SourceText::new(
            "<corlib>",
            crate::corlib::CORLIB_SOURCE,
        ))];
        all.extend(files);
        Compilation::build(all, 1, references, &[], &[])
    }

    /// Makes `after` of `before` by splicing, one step or none, and checks
    /// it against `after` declared whole, with an assembly referred to and
    /// without. A file is known by its name, and stands where `after` has
    /// it: one that is gone is an empty one there.
    fn spliced(before: &[(&str, &str)], after: &[(&str, &str)]) -> Option<()> {
        spliced_beside(before, after, &[], true)?;
        spliced_beside(before, after, &[REFERENCE], true)
    }

    /// `and_back` where the way back can be spliced too.
    fn spliced_beside(
        before: &[(&str, &str)],
        after: &[(&str, &str)],
        references: &[&[u8]],
        and_back: bool,
    ) -> Option<()> {
        let old = compiled(trees(before), references);
        assert_eq!(
            old.metadata_end > old.metadata_floor,
            !references.is_empty()
        );
        let offset = old.corlib_trees;
        let new = trees(after);
        let was = |name: &str| before.iter().position(|(earlier, _)| *earlier == name);
        let edits: Vec<FileEdit> = new
            .iter()
            .enumerate()
            .filter_map(|(index, tree)| match was(after[index].0) {
                Some(at) if before[at].1 == after[index].1 => None,
                Some(at) if after[index].1.is_empty() => Some(FileEdit::Removed(offset + at)),
                Some(at) => Some(FileEdit::Replaced(offset + at, tree.clone())),
                None => Some(FileEdit::Added {
                    tree: tree.clone(),
                    before: after[index..]
                        .iter()
                        .find_map(|(name, _)| was(name))
                        .map(|at| offset + at),
                }),
            })
            .collect();
        // Asked for before, to be carried over.
        let _ = crate::obsolete::declared_notices(&old);
        let _ = crate::priority::declared_priorities(&old);
        let (made, added) = old.with_files_edited(edits)?;
        let whole = compiled(new, references);
        let (one, other) = (described(&made), described(&whole));
        let without = |all: &[String], known: &[String]| -> Vec<String> {
            let known: HashSet<&String> = known.iter().collect();
            all.iter()
                .filter(|line| !known.contains(line))
                .cloned()
                .collect()
        };
        assert_eq!(without(&one, &other), without(&other, &one));
        assert_eq!(one.len(), other.len());
        assert_eq!(problems(&made), problems(&whole));
        assert_eq!(
            crate::obsolete::declared_notices(&made).symbols.len(),
            crate::obsolete::declared_notices(&whole).symbols.len()
        );
        // What was made reads back from disk as what it is.
        let read = Compilation::read_snapshot(&made.write_snapshot()).expect("a snapshot");
        assert_eq!(described(&read), one);
        assert_eq!(read.metadata_end, made.metadata_end);
        if !and_back {
            return Some(());
        }
        // And it can be edited on: back to how it was.
        let back: Vec<FileEdit> = trees(before)
            .into_iter()
            .enumerate()
            .map(|(index, tree)| FileEdit::Replaced(offset + index, tree))
            .chain(added.into_iter().map(FileEdit::Removed))
            .collect();
        let (back, _) = made.with_files_edited(back)?;
        if before.len() == after.len() {
            assert_eq!(described(&back), described(&old));
        }
        assert_eq!(problems(&back), problems(&old));
        Some(())
    }

    const UNIT: &str = "namespace Game.Units { public partial class Unit : IUnit { public int Health; \
        public void Hit(int by) { Health -= by; void Log() { } Log(); } } public interface IUnit { } }";
    const PART: &str = "namespace Game.Units { partial class Unit { int _armor; public Unit(int armor) { _armor = armor; } } }";
    const USER: &str = "using Game.Units; namespace Game { class Match { Unit _unit = new Unit(3); \
        void Tick() { _unit.Hit(2); _unit.Heal(1); } } static class Heals { public static void Heal(this Unit unit, int by) { } } }";

    #[test]
    fn a_member_added_changed_or_gone() {
        for unit in [
            "namespace Game.Units { public partial class Unit : IUnit { public int Health; public int Mana; \
             public void Hit(int by) { Health -= by; } } public interface IUnit { } }",
            "namespace Game.Units { public partial class Unit : IUnit { public long Health; public Unit() { } \
             public int Hit(int by, int twice) => by; [System.Obsolete(\"no\")] public void Hit(int by) { } } public interface IUnit { } }",
            "namespace Game.Units { public partial class Unit : IUnit, System.IDisposable { public void Dispose() { } } \
             public interface IUnit { void Hit(int by); } }",
            "namespace Game.Units { public partial class Unit { } }",
            "namespace Game.Units { public partial class Unit : IUnit { [Missing] private Game.Units.Gone.Kind _kind; \
             public int Health; public void Hit(int by) { } } public interface IUnit { } }",
        ] {
            spliced(
                &[("Unit.cs", UNIT), ("Part.cs", PART), ("User.cs", USER)],
                &[("Unit.cs", unit), ("Part.cs", PART), ("User.cs", USER)],
            )
            .expect("spliced");
        }
    }

    #[test]
    fn a_type_that_moves_to_another_name_or_namespace() {
        for unit in [
            "namespace Game.Units { public partial class Troop { public int Health; } public interface IUnit { } }",
            "namespace Game.Army { public partial class Unit { public int Health; public void Hit(int by) { } } }",
            "namespace Game { public partial class Unit<T> { } namespace Units { enum Kind { A, B = 3 } delegate int Make(Kind kind); } }",
            "public class Unit { public class Inner { public struct Deep { } } }",
        ] {
            spliced(
                &[("Unit.cs", UNIT), ("Part.cs", PART), ("User.cs", USER)],
                &[("Unit.cs", unit), ("Part.cs", PART), ("User.cs", USER)],
            )
            .expect("spliced");
        }
    }

    #[test]
    fn files_added_and_gone() {
        let new = "namespace Game.New { [System.Obsolete] class Fresh { } } namespace Game.Units { partial class Unit { public void Heal(int by) { } } }";
        spliced(
            &[("Unit.cs", UNIT), ("Part.cs", PART), ("User.cs", USER)],
            &[
                ("Unit.cs", UNIT),
                ("Part.cs", PART),
                ("User.cs", USER),
                ("New.cs", new),
            ],
        )
        .expect("a file added");
        spliced(
            &[
                ("Unit.cs", UNIT),
                ("Part.cs", PART),
                ("User.cs", USER),
                ("New.cs", new),
            ],
            &[
                ("Unit.cs", UNIT),
                ("Part.cs", ""),
                ("User.cs", USER),
                ("New.cs", ""),
            ],
        )
        .expect("files gone");
    }

    #[test]
    fn a_file_is_added_where_it_stands_among_the_others() {
        let user = "class User { static void F() { \"\".Zq(); } }";
        let one = "namespace N { class Zq { } class Twice { } class Under : Zq { } } \
                   static class One { public static void Zq(this string s) { } }";
        let other = "namespace N { class Zq<T> { } class Twice { } class Below : Zq { } } \
                     static class Other { public static void Zq(this string s) { } }";
        let first = [("A.cs", one), ("B.cs", user), ("C.cs", other)];
        // Of an attribute on two parts the second is one too many.
        let marked = "[System.Flags] partial class Marked { }";
        let files = [("A.cs", marked), ("B.cs", marked)];
        spliced(&files[1..], &files).expect("the first part");
        // The first, one in the middle, and two at once.
        spliced(&first[1..], &first).expect("the first");
        spliced(&[first[0], first[2]], &first).expect("the second");
        spliced(&first[2..], &first).expect("the first two");
        // One edited, another before it and one after it gone.
        spliced(
            &first[1..],
            &[first[0], ("B.cs", "class User { int _x; }"), ("C.cs", "")],
        )
        .expect("all of it");
    }

    #[test]
    fn a_namespace_stands_where_it_is_first_declared_now() {
        let of = |name: &str| format!("namespace N.{name} {{ class {name} {{ }} }}");
        let (one, two, more) = (of("One"), of("Two"), "namespace N.One { class More { } }");
        let files = [("A.cs", &one[..]), ("B.cs", &two[..]), ("C.cs", more)];
        spliced(&files, &[("A.cs", ""), files[1], files[2]]).expect("the first gone");
        spliced(&files[1..], &files).expect("one before it");
    }

    #[test]
    fn the_program_of_statements_stands_after_the_types_of_its_file() {
        let statements = "System.Console.WriteLine(); class Below { } namespace N { class In { } }";
        let written = "System.Console.WriteLine(); partial class Program { } class Below { }";
        for program in [statements, written] {
            let before = [("A.cs", "class A { }"), ("P.cs", program)];
            let edited = [("A.cs", "class A { int _x; }"), ("P.cs", program)];
            // Not back again: the file of statements is declared whole.
            for references in [&[][..], &[REFERENCE]] {
                spliced_beside(&before, &edited, references, false).expect("spliced");
                spliced_beside(&edited[1..], &edited, references, false).expect("one before it");
            }
        }
    }

    #[test]
    fn an_error_of_syntax_stays_after_an_edit_inside_a_body() {
        let old = compiled(trees(&[("B.cs", "class B { int F() => 1; int x }")]), &[]);
        let tree = |text: &str| parse(SourceText::new("A.cs", text));
        let add = FileEdit::Added {
            tree: tree("class A { int F() => 1; int y }"),
            before: Some(old.corlib_trees),
        };
        let (made, added) = old.with_files_edited(vec![add]).expect("spliced");
        let made = made
            .with_tree_replaced(added[0], tree("class A { int F() => 234; int y }"))
            .expect("replaced");
        let files: Vec<usize> = made.diagnostics().iter().map(|entry| entry.tree).collect();
        assert_eq!(files, [added[0], old.corlib_trees]);
    }

    #[test]
    fn what_is_declared_again_keeps_its_place_among_the_rest() {
        let part = |name: &str, more: &str| {
            format!(
                "namespace N {{ partial class Shape {{ }} class {name} : Shape {{ {more} }} class Zq{more_arity} {{ }} }} \
                 static class In{name} {{ public static void Zq(this string s) {{ }} }}",
                more_arity = if name == "A" { "" } else { "<T>" }
            )
        };
        let (a, b, c) = (part("A", ""), part("B", ""), part("C", ""));
        let user = "class User { static void F() { \"\".Zq(); N.Zq z; } }";
        let edited = part("A", "int _more;");
        spliced(
            &[("A.cs", &a), ("B.cs", &b), ("C.cs", &c), ("U.cs", user)],
            &[
                ("A.cs", &edited),
                ("B.cs", &b),
                ("C.cs", &c),
                ("U.cs", user),
            ],
        )
        .expect("spliced");
    }

    #[test]
    fn a_namespace_of_an_assembly_is_the_sources_once_a_file_declares_it() {
        let before = [("A.cs", "class A { }")];
        let old = compiled(trees(&before), &[REFERENCE]);
        let foreign = old
            .symbols()
            .lookup_namespace(old.global, "Demo")
            .expect("a namespace of the assembly");
        assert!(old.is_from_metadata(foreign));

        let text = "namespace Demo.Extra { class B { int F() { return 1; } } }";
        let tree = |text: &str| parse(SourceText::new("B.cs", text));
        let add = FileEdit::Added {
            tree: tree(text),
            before: None,
        };
        let (made, added) = old.with_files_edited(vec![add]).expect("spliced");
        let whole = |text| compiled(trees(&[before[0], ("B.cs", text)]), &[REFERENCE]);
        assert_eq!(described(&made), described(&whole(text)));
        assert!(!made.is_from_metadata(foreign));

        // Moved by an edit that declares nothing.
        let moved = "\n\nnamespace Demo.Extra { class B { int F() { return 23; } } }";
        let made = made
            .with_tree_replaced(added[0], tree(moved))
            .expect("replaced");
        assert_eq!(described(&made), described(&whole(moved)));

        let (made, _) = made
            .with_files_edited(vec![FileEdit::Removed(added[0])])
            .expect("spliced");
        assert!(made.is_from_metadata(foreign));
        assert_eq!(described(&made), described(&old));
    }

    #[test]
    fn a_type_declared_twice_is_reported_again() {
        let twice = "namespace Game { class Match { } }";
        spliced(
            &[
                ("Unit.cs", UNIT),
                ("User.cs", USER),
                ("Other.cs", "class Other { }"),
            ],
            &[("Unit.cs", UNIT), ("User.cs", USER), ("Other.cs", twice)],
        )
        .expect("spliced");
        spliced(
            &[("Unit.cs", UNIT), ("User.cs", USER), ("Other.cs", twice)],
            &[
                ("Unit.cs", UNIT),
                ("User.cs", USER),
                ("Other.cs", "class Other { }"),
            ],
        )
        .expect("spliced");
    }

    #[test]
    fn an_anonymous_class_stays_where_it_is_met_first() {
        let first = "class A { object F() => new { X = 1, Y = 2 }; }";
        let moved = "class A { int _z; object F() => new { X = 1, Y = 2 }; }";
        let second = "class B { object G() => new { X = 3, Y = 4 }; }";
        spliced(
            &[("A.cs", first), ("B.cs", second)],
            &[("A.cs", moved), ("B.cs", second)],
        )
        .expect("the same shapes");
        let other = "class A { int _z; object F() => new { X = 1, Z = 2 }; }";
        assert!(
            spliced(
                &[("A.cs", first), ("B.cs", second)],
                &[("A.cs", other), ("B.cs", second)]
            )
            .is_none(),
            "a shape nobody declared"
        );
    }

    #[test]
    fn anonymous_classes_are_numbered_as_they_are_met() {
        let empty = "class A { }";
        let two = "class B { object F() => new { X = 1, Y = 2 }; }";
        let three = "class C { System.Action F() => new { P = 1, Q = 2, R = 3 }; }";
        let same = "class A { object F() => new { P = 1, Q = 2, R = 3 }; }";
        let after = [("A.cs", same), ("B.cs", two), ("C.cs", three)];
        // Back, the first to write the shape would be a file after `A.cs`,
        // which is refused below.
        spliced_beside(
            &[("A.cs", empty), ("B.cs", two), ("C.cs", three)],
            &after,
            &[],
            false,
        )
        .expect("a shape met earlier");
        spliced_beside(&after[1..], &after, &[], false).expect("a file before the rest");
        // The first to write it is C now or B, which only B can say.
        assert!(
            spliced(
                &[("A.cs", same), ("B.cs", three), ("C.cs", empty)],
                &[("A.cs", empty), ("B.cs", three), ("C.cs", same)],
            )
            .is_none()
        );
    }

    #[test]
    fn a_record_whose_base_may_be_another_is_declared_whole() {
        let record = "namespace N.M { record R : B { public int Y; } }";
        let base = "namespace N { record B(int X); }";
        let files = [("A.cs", record), ("B.cs", base), ("C.cs", "class C { }")];
        let with = |text| [files[0], files[1], ("C.cs", text)];
        assert!(spliced(&files, &with("namespace N.M { class B { } }")).is_none());
        assert!(spliced(&files, &with("global using System;")).is_none());
        // One the record does not name.
        let old = compiled(trees(&files), &[]);
        let edited = parse(SourceText::new(
            "C.cs",
            "class C { int _x; } class Other { }",
        ));
        let edit = FileEdit::Replaced(old.corlib_trees + 2, edited);
        assert!(old.with_files_edited(vec![edit]).is_some());
    }

    #[test]
    fn what_takes_the_whole_program_is_refused() {
        for text in [
            "record R(int X);",
            "class C(int x) { int F() => x; }",
            "System.Console.WriteLine();",
        ] {
            assert!(
                spliced(&[("A.cs", "class A { }")], &[("A.cs", text)]).is_none(),
                "{text}"
            );
        }
    }

    #[test]
    fn global_usings_and_constants_of_other_files_follow() {
        spliced(
            &[
                ("U.cs", "global using Game.Units;"),
                ("Unit.cs", UNIT),
                (
                    "K.cs",
                    "static class K { public const string Why = \"a\"; }",
                ),
                (
                    "C.cs",
                    "class C { [System.Obsolete(K.Why)] public Unit U; void F() { var x = U; } }",
                ),
            ],
            &[
                ("U.cs", "global using System;"),
                ("Unit.cs", UNIT),
                (
                    "K.cs",
                    "static class K { public static int N; public const string Why = \"b\"; }",
                ),
                (
                    "C.cs",
                    "class C { [System.Obsolete(K.Why)] public Unit U; void F() { var x = U; } }",
                ),
            ],
        )
        .expect("spliced");
    }
}
