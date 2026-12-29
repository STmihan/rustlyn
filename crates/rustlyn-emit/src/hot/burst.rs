//! The fields Unity's Burst reads.
//!
//! Burst compiles jobs and `[BurstCompile]` methods to native code, with
//! everything they call. Of static fields it takes only the `readonly` ones,
//! whose values it works out as it compiles, and one that is not keeps the
//! jobs of the whole assembly from being compiled. An editor's build takes
//! `readonly` off static fields, so that a patch can give one another value:
//! not off these, whose value is in the native code already.

use std::collections::HashSet;

use rustlyn_semantics::{
    Binder, BodyBinder, BoundExpressionKind, BoundSymbol, Compilation, Modifiers, SymbolId,
    SymbolKind,
};

/// The interfaces of jobs all begin with it.
const JOB: &str = "IJob";
const ATTRIBUTE: &str = "BurstCompile";

/// The `static readonly` fields that jobs and `[BurstCompile]` methods read,
/// themselves and through what they call in this assembly's source.
pub(crate) fn fields_read(compilation: &Compilation) -> HashSet<SymbolId> {
    let symbols = compilation.symbols();
    let binder = Binder::new(compilation);
    let mut fields = HashSet::new();
    let mut seen: HashSet<SymbolId> = HashSet::new();
    let mut waiting = entry_points(compilation);
    while let Some(member) = waiting.pop() {
        if compilation.is_from_metadata(member) || !seen.insert(member) {
            continue;
        }
        let symbol = symbols.get(member);
        match symbol.kind {
            SymbolKind::Property => {
                if let Some(detail) = symbol.as_property() {
                    waiting.extend(detail.getter.iter().chain(&detail.setter));
                }
            }
            SymbolKind::Method => {}
            SymbolKind::Field
                if symbol.modifiers.contains(Modifiers::STATIC)
                    && symbol.modifiers.contains(Modifiers::READONLY) =>
            {
                // Its initializer is worked out by Burst too.
                fields.insert(member);
            }
            _ => continue,
        }
        for &(tree, span) in compilation.declaration_nodes(member) {
            let Some(node) = compilation
                .trees()
                .get(tree)
                .and_then(|tree| tree.root().find_node(span))
            else {
                continue;
            };
            let body = BodyBinder::bind_member(&binder, tree, &node);
            waiting.extend(body.references.values().filter_map(|named| match named {
                BoundSymbol::Declared(symbol) => Some(*symbol),
                BoundSymbol::Local(_) => None,
            }));
            // What no name in the source says: an operator, a constructor.
            body.each_expression(&mut |expression| match &expression.kind {
                BoundExpressionKind::Call { method, .. } => waiting.push(*method),
                BoundExpressionKind::ObjectCreation {
                    constructor: Some(constructor),
                    ..
                } => waiting.push(*constructor),
                _ => {}
            });
        }
    }
    fields
}

/// The methods of the types that are jobs, and the methods marked
/// `[BurstCompile]`.
fn entry_points(compilation: &Compilation) -> Vec<SymbolId> {
    let symbols = compilation.symbols();
    let trees = compilation.trees();
    // Most files say neither word, and are not looked into.
    let about: HashSet<usize> = (0..trees.len())
        .filter(|&index| {
            trees.source(index).is_some_and(|source| {
                source.text().contains(JOB) || source.text().contains(ATTRIBUTE)
            })
        })
        .collect();
    let says = |member: SymbolId, word: &str| {
        compilation
            .declaration_nodes(member)
            .iter()
            .filter(|(tree, _)| about.contains(tree))
            .filter_map(|&(tree, span)| trees.get(tree)?.root().find_node(span))
            .any(|node| {
                // What stands before the body: attributes, bases.
                let text = node.text();
                text.split('{').next().unwrap_or(&text).contains(word)
            })
    };
    let mut found = Vec::new();
    for ty in compilation.all_types() {
        if !ty
            .locations
            .iter()
            .any(|location| about.contains(&location.tree))
        {
            continue;
        }
        let job = says(ty.id, JOB);
        found.extend(ty.members.iter().copied().filter(|&member| {
            symbols.get(member).kind == SymbolKind::Method && (job || says(member, ATTRIBUTE))
        }));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustlyn_syntax::parse;
    use rustlyn_text::SourceText;

    #[test]
    fn a_job_reads_fields_through_what_it_calls() {
        let files = [
            "interface IJob { void Execute(); } class BurstCompileAttribute : System.Attribute { }",
            "struct Job : IJob {
                static readonly int Own = Tables.Start; static int Changing; static readonly int Unread = 2;
                public void Execute() { var a = Own + Changing + Tables.Next(1) + Tables.Size; var b = new Box(3) + new Box(4); }
             }",
            "static class Tables {
                public static readonly int Start = 1; static readonly int Step = 2; static readonly int Width = 3;
                static readonly int Never = 4; public const int Fixed = 5;
                public static int Next(int n) => n + Step + Fixed; public static int Size => Width; public static int Other() => Never;
                [BurstCompile] static int Marked() => Seen; static readonly int Seen = 6;
             }",
            "struct Box {
                static readonly int Made = 1; static readonly int Added = 2; int n;
                public Box(int n) { this.n = n + Made; } public static Box operator +(Box a, Box b) => new Box(Added);
             }",
        ];
        let compilation = Compilation::create(
            files
                .iter()
                .enumerate()
                .map(|(index, text)| parse(SourceText::new(format!("{index}.cs"), *text)))
                .collect(),
        );
        let symbols = compilation.symbols();
        let mut names: Vec<String> = fields_read(&compilation)
            .into_iter()
            .map(|field| symbols.qualified_name(field))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Box.Added",
                "Box.Made",
                "Job.Own",
                "Tables.Seen",
                "Tables.Start",
                "Tables.Step",
                "Tables.Width"
            ]
        );
    }
}
