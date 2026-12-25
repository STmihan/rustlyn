//! What attributes written in the source say, by the declaration each is on:
//! read once from the files that mention the attribute, kept in a snapshot,
//! and brought up to date file by file as files are edited.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rustlyn_syntax::SyntaxTree;

use crate::compilation::Compilation;
use crate::symbol::SymbolId;

/// How many files a compilation has before its files are read without being
/// kept: on a large project they would push everything else out of the
/// bounded cache of [`Trees`](crate::trees::Trees).
const EPHEMERAL_THRESHOLD: usize = 64;

/// What the attributes of a compilation's files say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceTable<T> {
    /// What is said of each symbol, and the file that says it. That need not
    /// be a file the symbol is known by: a partial method has two parts.
    pub(crate) symbols: HashMap<SymbolId, (T, usize)>,
    /// What a file says of its whole assembly.
    pub(crate) files: BTreeMap<usize, T>,
    /// The files where an argument is no literal. What it comes to may
    /// change with any other file, so these are read again after every edit.
    pub(crate) from_constants: BTreeSet<usize>,
}

impl<T> Default for SourceTable<T> {
    fn default() -> Self {
        Self {
            symbols: HashMap::new(),
            files: BTreeMap::new(),
            from_constants: BTreeSet::new(),
        }
    }
}

/// What one file adds to a [`SourceTable`].
#[derive(Debug)]
pub(crate) struct FileEntries<T> {
    pub(crate) symbols: Vec<(SymbolId, T)>,
    pub(crate) file: Option<T>,
    pub(crate) from_constants: bool,
}

impl<T> Default for FileEntries<T> {
    fn default() -> Self {
        Self {
            symbols: Vec::new(),
            file: None,
            from_constants: false,
        }
    }
}

/// How a kind of attribute is read.
#[derive(Clone, Copy)]
pub(crate) struct Reading<T> {
    /// A file without any of these words has nothing to read: the text is
    /// asked before the tree, which may not be parsed yet.
    pub(crate) words: &'static [&'static str],
    pub(crate) read: fn(&Compilation, usize, &SyntaxTree) -> FileEntries<T>,
}

impl<T: Clone + Send> SourceTable<T> {
    /// Reads every file of the source, side by side.
    pub(crate) fn build(compilation: &Compilation, reading: Reading<T>) -> Self {
        let total = compilation.trees().len();
        let matching: Vec<usize> = (compilation.corlib_trees..total)
            .filter(|&tree| {
                reading
                    .words
                    .iter()
                    .any(|word| crate::obsolete::says(compilation, tree, word))
            })
            .collect();
        let read = crate::parallel::map(&matching, |&tree| {
            let syntax = if total > EPHEMERAL_THRESHOLD {
                compilation.trees().get_ephemeral(tree)
            } else {
                compilation.trees().get(tree)
            };
            syntax.map(|syntax| (reading.read)(compilation, tree, &syntax))
        });
        let mut table = Self::default();
        for (tree, entries) in matching.into_iter().zip(read) {
            table.add(tree, entries.unwrap_or_default());
        }
        table
    }

    /// The table for `compilation`, which is the one this table is of with
    /// some files replaced: only those are read, and the few whose entries
    /// the edit may have changed.
    pub(crate) fn carried_over(
        &self,
        compilation: &Compilation,
        replaced: &[(usize, SyntaxTree)],
        reading: Reading<T>,
    ) -> Self {
        let edited = |tree: usize| replaced.iter().any(|(index, _)| *index == tree);
        let mut again: BTreeSet<usize> = self.from_constants.clone();
        for (symbol, (_, tree)) in &self.symbols {
            // A symbol with a part in an edited file may be another now.
            if compilation
                .symbols()
                .get(*symbol)
                .locations
                .iter()
                .any(|location| edited(location.tree))
            {
                again.insert(*tree);
            }
        }
        again.retain(|tree| !edited(*tree));

        let kept = |tree: usize| !edited(tree) && !again.contains(&tree);
        let mut table = Self {
            symbols: self
                .symbols
                .iter()
                .filter(|(_, (_, tree))| kept(*tree))
                .map(|(symbol, said)| (*symbol, said.clone()))
                .collect(),
            files: self
                .files
                .iter()
                .filter(|(tree, _)| kept(**tree))
                .map(|(tree, said)| (*tree, said.clone()))
                .collect(),
            from_constants: BTreeSet::new(),
        };
        for tree in again {
            if let Some(syntax) = compilation.trees().get_ephemeral(tree) {
                table.add(tree, (reading.read)(compilation, tree, &syntax));
            }
        }
        for (tree, syntax) in replaced {
            let text = syntax.source().text();
            if reading.words.iter().any(|word| text.contains(word)) {
                table.add(*tree, (reading.read)(compilation, *tree, syntax));
            }
        }
        table
    }

    fn add(&mut self, tree: usize, entries: FileEntries<T>) {
        for (symbol, said) in entries.symbols {
            self.symbols.insert(symbol, (said, tree));
        }
        if let Some(said) = entries.file {
            self.files.insert(tree, said);
        }
        if entries.from_constants {
            self.from_constants.insert(tree);
        }
    }
}
