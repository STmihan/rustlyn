//! `[OverloadResolutionPriority(n)]` (C# 13): among the applicable members a
//! type declares, only those of the highest priority stay candidates.

use std::cell::Cell;

use rustlyn_syntax::{SyntaxKind, SyntaxNode, SyntaxTree, TokenValue};

use crate::binder::Binder;
use crate::bound::ConstantValue;
use crate::compilation::Compilation;
use crate::source_table::{FileEntries, Reading, SourceTable};
use crate::symbol::SymbolId;

thread_local! {
    /// Whether this thread is finding the priorities out. One written as a
    /// constant is bound, and a call in what is bound, wrong as it is there,
    /// would ask for the priorities again.
    static FINDING: Cell<bool> = const { Cell::new(false) };
}

/// The priority a member's `[OverloadResolutionPriority]` gives it: 0
/// without one.
pub(crate) fn priority(compilation: &Compilation, member: SymbolId) -> i32 {
    if let Some(priority) = compilation.loaded.priorities.get(&member) {
        return *priority;
    }
    if FINDING.get() {
        return 0;
    }
    declared_priorities(compilation)
        .symbols
        .get(&member)
        .map_or(0, |(priority, _)| *priority)
}

/// How the priorities of a file are read.
pub(crate) const PRIORITIES: Reading<i32> = Reading {
    words: &["OverloadResolutionPriority"],
    read: declared_in_tree,
};

/// Every `[OverloadResolutionPriority]` declared in the source, computed once.
pub(crate) fn declared_priorities(compilation: &Compilation) -> &SourceTable<i32> {
    compilation
        .priorities
        .get_or_init(|| SourceTable::build(compilation, PRIORITIES))
}

fn declared_in_tree(
    compilation: &Compilation,
    tree: usize,
    syntax: &SyntaxTree,
) -> FileEntries<i32> {
    let outer = FINDING.replace(true);
    let root = syntax.root();
    let binder = Binder::before_notices(compilation, tree, root.clone());
    let mut found = FileEntries::default();
    for list in root
        .descendants()
        .filter(|node| node.kind() == SyntaxKind::AttributeList)
    {
        let Some(declaration) = list.parent() else {
            continue;
        };
        let Some((attribute, value)) = priority_attribute(declaration) else {
            continue;
        };
        // Next to every one is a number as it stands.
        let priority = integer(&value).or_else(|| {
            found.from_constants = true;
            let bound = binder.bind_attribute(tree, declaration, &attribute)?;
            match binder.folded(bound.arguments.first()?)? {
                ConstantValue::Int32(priority) => Some(priority),
                _ => None,
            }
        });
        if let Some(priority) = priority
            && let Some(symbol) = compilation.declared_symbol(tree, declaration.span())
        {
            found.symbols.push((symbol, priority));
        }
    }
    FINDING.set(outer);
    found
}

/// The `[OverloadResolutionPriority]` on a declaration, and its argument.
fn priority_attribute(node: &SyntaxNode) -> Option<(SyntaxNode, SyntaxNode)> {
    let attribute = node
        .children()
        .filter(|child| child.kind() == SyntaxKind::AttributeList)
        // `[return: ...]` is not about the member.
        .filter(|list| {
            list.child_of_kind(SyntaxKind::AttributeTargetSpecifier)
                .is_none()
        })
        .flat_map(|list| list.children())
        .filter(|child| child.kind() == SyntaxKind::Attribute)
        .find(|attribute| {
            attribute
                .children()
                .find(|child| child.kind().is_type_node())
                .is_some_and(|name| {
                    let name = name.text();
                    let last = name.trim().rsplit(['.', ':']).next().unwrap_or_default();
                    matches!(
                        last,
                        "OverloadResolutionPriority" | "OverloadResolutionPriorityAttribute"
                    )
                })
        })?;
    let value = attribute
        .child_of_kind(SyntaxKind::AttributeArgumentList)?
        .children()
        .find(|child| child.kind() == SyntaxKind::AttributeArgument)?
        .children()
        .last()?;
    Some((attribute, value))
}

/// An `int` written as a literal, negated or parenthesized.
fn integer(node: &SyntaxNode) -> Option<i32> {
    match node.kind() {
        SyntaxKind::NumericLiteralExpression => match node.first_token()?.value() {
            TokenValue::Int32(value) => Some(*value),
            TokenValue::UInt32(value) => i32::try_from(*value).ok(),
            TokenValue::Int64(value) => i32::try_from(*value).ok(),
            _ => None,
        },
        SyntaxKind::UnaryMinusExpression => integer(&node.children().last()?).map(|v| -v),
        SyntaxKind::ParenthesizedExpression => integer(&node.children().next()?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rustlyn_syntax::parse;
    use rustlyn_text::SourceText;

    use super::*;

    #[test]
    fn only_a_file_that_names_the_attribute_is_parsed_to_find_priorities() {
        let compilation = Compilation::parse_with_references(
            vec![
                SourceText::new(
                    "Ranked.cs",
                    "public class Ranked { [OverloadResolutionPriority(2)] public void M() { } }",
                ),
                SourceText::new("Plain.cs", "public class Plain { public void N() { } }"),
            ],
            &rustlyn_syntax::ParseOptions::default(),
            &[],
        );
        let (ranked, plain) = (compilation.corlib_trees, compilation.corlib_trees + 1);

        let class = compilation.type_by_metadata_name("Ranked").expect("Ranked");
        let method = compilation.symbols().lookup(class, "M")[0];
        assert_eq!(priority(&compilation, method), 2);
        assert!(compilation.trees().is_parsed(ranked));
        assert!(
            !compilation.trees().is_parsed(plain),
            "a file without the attribute stays unparsed"
        );
    }

    #[test]
    fn priorities_survive_a_snapshot_without_parsing_any_file() {
        let compilation = Compilation::create(vec![
            parse(SourceText::new(
                "Ranked.cs",
                "public class Ranked { [OverloadResolutionPriority(2)] public void M() { } }",
            )),
            parse(SourceText::new(
                "Plain.cs",
                "public class Plain { public void N() { } }",
            )),
        ]);
        let read =
            Compilation::read_snapshot(&compilation.write_snapshot()).expect("it reads back");
        let (ranked, plain) = (read.corlib_trees, read.corlib_trees + 1);
        assert!(!read.trees().is_parsed(ranked) && !read.trees().is_parsed(plain));

        let class = read.type_by_metadata_name("Ranked").expect("Ranked");
        let method = read.symbols().lookup(class, "M")[0];
        assert_eq!(priority(&read, method), 2);
        assert!(
            !read.trees().is_parsed(ranked) && !read.trees().is_parsed(plain),
            "reloaded snapshot answers priorities without parsing any file"
        );
    }
}
