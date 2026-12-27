//! CS0612, CS0618 and CS0619: a body naming something declared
//! `[Obsolete]`; and what `[Experimental("ID")]` asks to be told under its
//! own id.
//!
//! A declaration in the source says so with its attribute, an assembly's
//! type or member with the one the loader read (see `Loaded::obsolete`).
//! Code that is itself obsolete may use obsolete things freely, as Roslyn
//! has it, and experimental code experimental ones.

use rustlyn_diagnostics::{Diagnostic, ErrorCode};
use rustlyn_syntax::{SyntaxKind, SyntaxNode, SyntaxTree, TokenValue};
use rustlyn_text::TextSpan;

use crate::binder::{Binder, Diagnostics};
use crate::bound::{BoundBody, BoundExpression, BoundSymbol, ConstantValue};
use crate::checks::member_display_by;
use crate::compilation::Compilation;
use crate::fxhash::FxHashMap;
use crate::source_table::{FileEntries, Reading, SourceTable};
use crate::symbol::{MethodKind, Modifiers, SymbolId, SymbolKind};
use crate::types::Type;

/// What a declaration says of its use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// `[Obsolete]`: its message, if it gave one, and whether it makes a use
    /// an error.
    Obsolete {
        message: Option<String>,
        error: bool,
    },
    /// `[Experimental]`: the id a use is reported under, where to read more,
    /// and a message.
    Experimental {
        id: Option<String>,
        url: Option<String>,
        message: Option<String>,
    },
}

impl Notice {
    /// An `[Experimental]` as its attribute gives it: an empty string says
    /// nothing.
    pub(crate) fn experimental(id: String, url: Option<String>, message: Option<String>) -> Self {
        let given = |text: &String| !text.trim().is_empty();
        Self::Experimental {
            id: Some(id).filter(given),
            url: url.filter(given),
            message: message.filter(|text| !text.is_empty()),
        }
    }

    const fn is_experimental(&self) -> bool {
        matches!(self, Self::Experimental { .. })
    }
}

/// The notices the source gives. Those of a file are on its whole assembly:
/// `[assembly: Experimental("ID")]`.
pub(crate) type Notices = SourceTable<Notice>;

/// Adds a diagnostic for every name in `body` that means an obsolete member
/// or type of the source.
pub(crate) fn check(
    binder: &Binder<'_>,
    tree: usize,
    declaration: &SyntaxNode,
    member: Option<SymbolId>,
    body: &mut BoundBody,
) {
    let compilation = binder.compilation();
    if !binder.knows_notices() || !compilation.has_obsolete() {
        return;
    }
    let context = Context::of(compilation, tree, member);
    if context.obsolete && context.experimental {
        return;
    }
    let mut uses: Vec<(TextSpan, SymbolId)> = body
        .references
        .iter()
        .filter_map(|(span, symbol)| match symbol {
            BoundSymbol::Declared(symbol) => Some((*span, *symbol)),
            BoundSymbol::Local(_) => None,
        })
        .filter(|(_, symbol)| {
            matches!(
                compilation.symbols().get(*symbol).kind,
                SymbolKind::NamedType
                    | SymbolKind::Method
                    | SymbolKind::Field
                    | SymbolKind::Property
                    | SymbolKind::Event
            )
        })
        .collect();
    // `new Popup("title")` uses the constructor it calls as well as the type
    // it names, and is reported from its `new` (Roslyn's location).
    body.each_expression(&mut |expression| {
        if let crate::bound::BoundExpressionKind::ObjectCreation {
            constructor: Some(constructor),
            ..
        } = expression.kind
        {
            uses.push((expression.span, constructor));
        }
    });
    // The properties a pattern reads: `x is { P: 1 }`.
    uses.extend(
        body.symbols
            .iter()
            .filter(|(span, symbol)| {
                has_notice(compilation, **symbol)
                    && declaration.find_token(span.start()).is_some_and(|token| {
                        token
                            .parent()
                            .ancestors()
                            .any(|node| node.kind() == SyntaxKind::Subpattern)
                    })
            })
            .map(|(span, symbol)| (*span, *symbol)),
    );
    uses.extend(implicit_uses(compilation, declaration, body));
    // Next to nothing a body names has anything to say.
    uses.retain(|(_, symbol)| has_notice(compilation, *symbol));
    for (span, symbol) in &mut uses {
        // A `Deconstruct` nobody wrote is said to be at what it takes apart.
        if compilation.symbols().get(*symbol).name == "Deconstruct"
            && let Some(value) = deconstructed(declaration, *span)
        {
            *span = value;
        }
    }
    uses.sort_by_key(|(span, _)| (span.start(), span.end()));
    uses.dedup();
    for (span, symbol) in uses {
        // The declaration's own name is not a use of it.
        if compilation
            .symbols()
            .get(symbol)
            .locations
            .iter()
            .any(|location| location.tree == tree && location.span == span)
        {
            continue;
        }
        let Some(obsolete) = notice(compilation, symbol) else {
            continue;
        };
        if context.allows(&obsolete)
            || in_marked_function(binder, tree, declaration, span, &obsolete)
        {
            continue;
        }
        // `nameof` names a method or an event without using it; a type, a
        // field or a property it names is used all the same, and Roslyn
        // warns about it.
        let unread = matches!(
            compilation.symbols().get(symbol).kind,
            SymbolKind::Method | SymbolKind::Event
        );
        if (unread && in_nameof(declaration, span))
            || is_color_color(binder, tree, declaration, member, body, span, symbol)
        {
            continue;
        }
        // A type as the use constructs it, without its namespace, as Roslyn
        // words it: `'UiInstance<GuiRewardCellComponent>' is obsolete`.
        let name = if compilation.symbols().get(symbol).kind == SymbolKind::NamedType {
            let ty = body
                .type_at(span)
                .filter(|ty| ty.symbol() == Some(symbol))
                .cloned()
                .or_else(|| written_type(binder, tree, declaration, span, symbol))
                .unwrap_or_else(|| Type::named(symbol));
            shown_type(compilation, &ty, &obsolete)
        } else {
            shown_member(compilation, symbol, &obsolete)
        };
        let span = whole_access(declaration, span);
        body.diagnostics
            .push((tree, diagnostic(&obsolete, span, &name)));
    }
}

/// The same for what a file declares outside its bodies: the types its
/// signatures, field types, base lists and constraints name, and what its
/// attributes and parameters' default values use. `[IncludeStash(typeof(
/// UiInstanceLink))]` and `List<UiInstance<T>> items` warn as a body would.
pub(crate) fn check_declarations(binder: &Binder<'_>, tree: usize, found: &mut Diagnostics) {
    let compilation = binder.compilation();
    let Some(syntax) = compilation.trees().get(tree) else {
        return;
    };
    let root = syntax.root();
    // Nothing obsolete anywhere: nothing to look for.
    if !compilation.has_obsolete() {
        return;
    }
    let in_a_body = |node: &SyntaxNode| {
        node.ancestors().any(|ancestor| {
            matches!(
                ancestor.kind(),
                SyntaxKind::Block | SyntaxKind::ArrowExpressionClause
            )
        })
    };
    let mut signature_memo = FxHashMap::default();
    for node in root.descendants() {
        if matches!(
            node.kind(),
            SyntaxKind::Attribute | SyntaxKind::EqualsValueClause
        ) && in_a_body(&node)
        {
            continue;
        }
        match node.kind() {
            SyntaxKind::IdentifierName
            | SyntaxKind::GenericName
            | SyntaxKind::QualifiedName
            | SyntaxKind::AliasQualifiedName
                if in_a_signature(&node, &mut signature_memo) =>
            {
                type_named(binder, tree, &node, found);
            }
            SyntaxKind::Attribute => {
                let Some(declaration) = node.parent().and_then(|list| list.parent()).cloned()
                else {
                    continue;
                };
                let member = declared_at(binder, tree, &declaration);
                let context = Context::of(compilation, tree, member);
                attribute_used(binder, tree, &declaration, &node, &context, found);
                let mut body = crate::body::BodyBinder::bind_attribute_for_editor(
                    binder,
                    tree,
                    &declaration,
                    &node,
                );
                body.diagnostics.clear();
                check(binder, tree, &node, member, &mut body);
                found.extend(body.diagnostics);
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::ConstructorDeclaration => {
                base_constructor(binder, tree, &node, found);
            }
            SyntaxKind::EqualsValueClause
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == SyntaxKind::Parameter) =>
            {
                let Some(value) = node.children().find(|child| child.kind().is_expression()) else {
                    continue;
                };
                let Some(declaration) = node.ancestors().find(|ancestor| {
                    !matches!(
                        ancestor.kind(),
                        SyntaxKind::Parameter
                            | SyntaxKind::ParameterList
                            | SyntaxKind::BracketedParameterList
                    )
                }) else {
                    continue;
                };
                if declaration.kind().is_expression() {
                    // A lambda's parameter: its body binds it.
                    continue;
                }
                let member = declared_at(binder, tree, &declaration);
                let mut body = crate::body::BodyBinder::bind_default_for_editor(
                    binder,
                    tree,
                    &declaration,
                    &value,
                );
                body.diagnostics.clear();
                check(binder, tree, &node, member, &mut body);
                found.extend(body.diagnostics);
            }
            _ => {}
        }
    }
}

/// The base constructor without parameters a class with no constructor, or a
/// constructor with no `: base(...)`, runs without a word.
fn base_constructor(binder: &Binder<'_>, tree: usize, node: &SyntaxNode, found: &mut Diagnostics) {
    let compilation = binder.compilation();
    let symbols = compilation.symbols();
    let Some(declared) = declared_at(binder, tree, node) else {
        return;
    };
    let class = if node.kind() == SyntaxKind::ConstructorDeclaration {
        let is_static = symbols.get(declared).modifiers.contains(Modifiers::STATIC);
        if is_static
            || node
                .child_of_kind(SyntaxKind::BaseConstructorInitializer)
                .or_else(|| node.child_of_kind(SyntaxKind::ThisConstructorInitializer))
                .is_some()
        {
            return;
        }
        symbols.get(declared).container
    } else {
        // Its first part speaks for a class in parts.
        let first = symbols.get(declared).locations.first();
        let here = first.is_some_and(|at| {
            at.tree == tree
                && node.span().start() <= at.span.start()
                && at.span.end() <= node.span().end()
        });
        let writes_one = symbols
            .lookup(declared, ".ctor")
            .iter()
            .any(|constructor| !compilation.declaration_nodes(*constructor).is_empty());
        (here && !writes_one).then_some(declared)
    };
    let Some(base) = class
        .filter(|class| {
            matches!(
                symbols.get(*class).type_kind(),
                Some(crate::TypeKind::Class | crate::TypeKind::Record)
            )
        })
        .and_then(|class| binder.base_class_of(class))
        .and_then(|base| base.symbol())
    else {
        return;
    };
    let Some((constructor, notice)) = symbols
        .lookup(base, ".ctor")
        .iter()
        .find(|constructor| {
            symbols
                .get(**constructor)
                .as_method()
                .is_some_and(|detail| detail.parameters.is_empty())
        })
        .and_then(|constructor| Some((*constructor, notice(compilation, *constructor)?)))
    else {
        return;
    };
    if Context::of(compilation, tree, Some(declared)).allows(&notice) {
        return;
    }
    let shown = shown_member(compilation, constructor, &notice);
    found.push((tree, diagnostic(&notice, node.span(), &shown)));
}

/// `[LocalEvent("x")]` uses the attribute class and the constructor it
/// calls: either may be obsolete. Reported at the attribute's name.
fn attribute_used(
    binder: &Binder<'_>,
    tree: usize,
    declaration: &SyntaxNode,
    attribute: &SyntaxNode,
    context: &Context,
    found: &mut Diagnostics,
) {
    let compilation = binder.compilation();
    let Some(name) = attribute
        .children()
        .find(|child| child.kind().is_type_node())
    else {
        return;
    };
    let Some(bound) = crate::body::BodyBinder::bind_attribute(binder, tree, declaration, attribute)
    else {
        return;
    };
    let span = match name.kind() {
        SyntaxKind::QualifiedName | SyntaxKind::AliasQualifiedName => name
            .children()
            .nth(1)
            .map_or(name.span(), |right| right.span()),
        _ => name.span(),
    };
    // `[Drawer(Expanded = true)]` sets a property that may be obsolete,
    // reported at its name.
    for (member, _) in &bound.named {
        let Some(obsolete) = notice(compilation, *member).filter(|notice| !context.allows(notice))
        else {
            continue;
        };
        let wanted = &compilation.symbols().get(*member).name;
        let Some(at) = attribute
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::NameEquals)
            .filter_map(|equals| equals.descendant_tokens().next())
            .find(|token| token.value_text() == wanted.as_str())
        else {
            continue;
        };
        let shown = shown_member(compilation, *member, &obsolete);
        found.push((tree, diagnostic(&obsolete, at.span(), &shown)));
    }
    if let Some(ty) = bound.ty.symbol()
        && let Some(obsolete) = notice(compilation, ty)
    {
        if context.allows(&obsolete) {
            return;
        }
        let shown = shown_type(compilation, &bound.ty, &obsolete);
        found.push((tree, diagnostic(&obsolete, span, &shown)));
    } else if let Some(constructor) = bound.constructor
        && let Some(obsolete) = notice(compilation, constructor)
        && !context.allows(&obsolete)
    {
        let shown = shown_member(compilation, constructor, &obsolete);
        found.push((tree, diagnostic(&obsolete, span, &shown)));
    }
}

/// A type named outside any body, by the whole of its name: not a part of a
/// qualified one, a `using`, a namespace's name or an attribute, which are
/// looked at otherwise or not at all.
///
/// `seen` holds what the nodes passed on the way up came to, by where they
/// are in the tree: a name deep in a long chain climbs the whole chain, and
/// the next name climbs only as far as the first node already answered for.
fn in_a_signature(node: &SyntaxNode, seen: &mut FxHashMap<(usize, u32), bool>) -> bool {
    if node.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            SyntaxKind::QualifiedName
                | SyntaxKind::AliasQualifiedName
                | SyntaxKind::NamespaceDeclaration
                | SyntaxKind::FileScopedNamespaceDeclaration
                | SyntaxKind::Attribute
        )
    }) {
        return false;
    }
    // Nearest first: a local function's signature is reached before the
    // body around it, its own body before the function.
    let mut passed = Vec::new();
    let mut answer = true;
    for ancestor in node.ancestors() {
        let at = (
            std::sync::Arc::as_ptr(ancestor.green()) as usize,
            ancestor.full_span().start(),
        );
        if let Some(&known) = seen.get(&at) {
            answer = known;
            break;
        }
        if ancestor.kind() == SyntaxKind::LocalFunctionStatement {
            answer = true;
            break;
        }
        if matches!(
            ancestor.kind(),
            SyntaxKind::Block
                | SyntaxKind::ArrowExpressionClause
                | SyntaxKind::EqualsValueClause
                | SyntaxKind::AttributeList
                | SyntaxKind::UsingDirective
                | SyntaxKind::ExternAliasDirective
                | SyntaxKind::ArgumentList
                | SyntaxKind::BracketedArgumentList
        ) {
            answer = false;
            break;
        }
        passed.push(at);
    }
    for at in passed {
        seen.insert(at, answer);
    }
    answer
}

/// CS0612, CS0618 or CS0619 for a type named in a signature, where it is
/// obsolete and what names it is not.
fn type_named(binder: &Binder<'_>, tree: usize, node: &SyntaxNode, found: &mut Diagnostics) {
    let compilation = binder.compilation();
    // `A.B` names `A` as well.
    if node.kind() == SyntaxKind::QualifiedName
        && let Some(left) = node.children().next()
    {
        type_named(binder, tree, &left, found);
    }
    let context = binder.context_at(tree, node);
    let Some(symbol) = binder.resolve_namespace_or_type(node, &context) else {
        return;
    };
    if compilation.symbols().get(symbol).kind != SymbolKind::NamedType {
        return;
    }
    let Some(obsolete) = notice(compilation, symbol) else {
        return;
    };
    let declaration = node
        .ancestors()
        .find(|ancestor| declared_at(binder, tree, ancestor).is_some());
    let member = declaration.and_then(|declaration| declared_at(binder, tree, &declaration));
    if Context::of(compilation, tree, member).allows(&obsolete) {
        return;
    }
    // The whole name, as Roslyn has it: `A.B` from `A`.
    let span = node.span();
    let mut sink = crate::binder::Diagnostics::new();
    let ty = match binder.resolve_type(node, &context, &mut sink) {
        resolved if resolved.symbol() == Some(symbol) => resolved,
        _ => Type::named(symbol),
    };
    let name = shown_type(compilation, &ty, &obsolete);
    found.push((tree, diagnostic(&obsolete, span, &name)));
}

/// The symbol a declaration node declares, if it declares one: a field's
/// declarator rather than its declaration.
fn declared_at(binder: &Binder<'_>, tree: usize, node: &SyntaxNode) -> Option<SymbolId> {
    let node = match node.kind() {
        SyntaxKind::FieldDeclaration | SyntaxKind::EventFieldDeclaration => node
            .descendants()
            .find(|child| child.kind() == SyntaxKind::VariableDeclarator)?,
        _ => node.clone(),
    };
    binder.declared_symbol_at(tree, &node)
}

/// A type as the message of a notice has it: Roslyn writes the namespace of
/// an experimental one, and of an obsolete one does not.
fn shown_type(compilation: &Compilation, ty: &Type, notice: &Notice) -> String {
    let symbols = compilation.symbols();
    if notice.is_experimental() {
        ty.display_qualified(symbols)
    } else {
        ty.display(symbols)
    }
}

/// The same for a member.
fn shown_member(compilation: &Compilation, member: SymbolId, notice: &Notice) -> String {
    member_display_by(compilation, member, &Default::default(), None, &|ty| {
        shown_type(compilation, ty, notice)
    })
}

fn diagnostic(notice: &Notice, span: TextSpan, name: &str) -> Diagnostic {
    let (message, error) = match notice {
        Notice::Obsolete { message, error } => (message, *error),
        Notice::Experimental { id, url, message } => {
            let mut found = match message {
                Some(message) => Diagnostic::new(
                    ErrorCode::WrnExperimentalWithMessage,
                    span,
                    &[name, message],
                ),
                None => Diagnostic::new(ErrorCode::WrnExperimental, span, &[name]),
            };
            if let Some(id) = id {
                found = found.with_id(id);
            }
            // The id is the one thing the link may ask for.
            if let Some(url) = url {
                let link = url.replace("{0}", &found.id());
                if !link.contains(['{', '}']) {
                    found = found.with_link(&link);
                }
            }
            return found;
        }
    };
    match (message, error) {
        (Some(message), true) => {
            Diagnostic::new(ErrorCode::ErrDeprecatedSymbolStr, span, &[name, message])
        }
        (None, true) => Diagnostic::new(ErrorCode::ErrDeprecatedSymbolStr, span, &[name, ""]),
        (Some(message), false) => {
            Diagnostic::new(ErrorCode::WrnDeprecatedSymbolStr, span, &[name, message])
        }
        (None, false) => Diagnostic::new(ErrorCode::WrnDeprecatedSymbol, span, &[name]),
    }
}

/// What the code being bound is inside: the member, or a type around it, may
/// be obsolete or experimental itself.
#[derive(Debug, Default)]
struct Context {
    obsolete: bool,
    experimental: bool,
}

impl Context {
    fn of(compilation: &Compilation, tree: usize, member: Option<SymbolId>) -> Self {
        let mut found = Self {
            obsolete: false,
            experimental: assembly_notice(compilation, tree).is_some(),
        };
        let mut current = member;
        while let Some(symbol) = current {
            match notice(compilation, symbol) {
                Some(Notice::Obsolete { .. }) => found.obsolete = true,
                Some(Notice::Experimental { .. }) => found.experimental = true,
                None => {}
            }
            current = compilation.symbols().get(symbol).container;
        }
        found
    }

    /// Whether code here uses what the notice is on without a word.
    const fn allows(&self, notice: &Notice) -> bool {
        if notice.is_experimental() {
            self.experimental
        } else {
            self.obsolete
        }
    }
}

/// The value a deconstruction at `span` takes apart, where `span` is not the
/// name of a method called.
fn deconstructed(declaration: &SyntaxNode, span: TextSpan) -> Option<TextSpan> {
    let token = declaration.find_token(span.start())?;
    if token.value_text() == "Deconstruct" {
        return None;
    }
    token
        .parent()
        .ancestors()
        .find(|node| node.kind() == SyntaxKind::SimpleAssignmentExpression)
        .and_then(|assignment| assignment.children().last())
        .map(|value| value.span())
}

/// Whether `span` is inside a local function that is itself marked the way
/// what it uses is.
fn in_marked_function(
    binder: &Binder<'_>,
    tree: usize,
    declaration: &SyntaxNode,
    span: TextSpan,
    notice: &Notice,
) -> bool {
    declaration.find_token(span.start()).is_some_and(|token| {
        token.parent().ancestors().any(|node| {
            node.kind() == SyntaxKind::LocalFunctionStatement
                && if notice.is_experimental() {
                    experimental_on(binder, tree, &node).is_some()
                } else {
                    attribute_of(&node).is_some()
                }
        })
    })
}

/// What a body uses without naming it, by where Roslyn says so.
fn implicit_uses(
    compilation: &Compilation,
    declaration: &SyntaxNode,
    body: &BoundBody,
) -> Vec<(TextSpan, SymbolId)> {
    use crate::bound::{BoundExpressionKind as Kind, BoundStatementKind};
    let symbols = compilation.symbols();
    let mut uses = Vec::new();
    // What is only written: `x.P = 1` does not call the getter.
    let mut written = std::collections::HashSet::new();
    body.each_expression(&mut |expression| {
        if let Kind::Assignment { target, .. } = &expression.kind
            && let Kind::Property { .. } | Kind::IndexerAccess { .. } = target.kind
        {
            written.insert(target.span);
        }
    });
    body.each_expression(&mut |expression| {
        let span = expression.span;
        match &expression.kind {
            // `new L { 1 }` calls `Add` at each element. An obsolete one has
            // messages of its own, which are not given.
            Kind::Call { method, .. }
                if notice(compilation, *method).is_some_and(|notice| notice.is_experimental())
                    && declaration.find_node(span).is_some_and(|node| {
                        node.parent().is_some_and(|parent| {
                            parent.kind() == SyntaxKind::CollectionInitializerExpression
                        })
                    }) =>
            {
                uses.push((span, *method));
            }
            Kind::Call { method, .. }
                if matches!(
                    symbols
                        .get(*method)
                        .as_method()
                        .map(|detail| detail.method_kind),
                    Some(MethodKind::Operator | MethodKind::Conversion)
                ) =>
            {
                uses.push((span, *method));
            }
            Kind::Increment {
                method: Some(method),
                ..
            } => uses.push((span, *method)),
            Kind::Property { property, .. }
            | Kind::IndexerAccess {
                indexer: property, ..
            } => {
                if matches!(expression.kind, Kind::IndexerAccess { .. }) {
                    uses.push((span, *property));
                }
                if let Some(detail) = symbols.get(*property).as_property() {
                    let accessor = if written.contains(&span) {
                        detail.setter
                    } else {
                        detail.getter
                    };
                    uses.extend(accessor.map(|accessor| (span, accessor)));
                }
            }
            Kind::CompoundAssignment { target, .. } => {
                if let Kind::Property { property, .. }
                | Kind::IndexerAccess {
                    indexer: property, ..
                } = &target.kind
                    && let Some(detail) = symbols.get(*property).as_property()
                {
                    uses.extend(detail.setter.map(|setter| (target.span, setter)));
                }
            }
            _ => {}
        }
    });
    body.each_statement(&mut |statement| match &statement.kind {
        BoundStatementKind::ForEach {
            enumeration: Some(enumeration),
            ..
        } if has_notice(compilation, enumeration.get_enumerator) => {
            // At the `foreach`, past an `await` before it.
            let at = declaration
                .find_node(statement.span)
                .and_then(|node| {
                    node.child_tokens()
                        .find(|token| token.kind() == SyntaxKind::ForEachKeyword)
                })
                .map_or(statement.span, |token| token.span());
            uses.push((at, enumeration.get_enumerator));
        }
        BoundStatementKind::ConstructorInitializer {
            constructor: Some(constructor),
            ..
        } => uses.push((statement.span, *constructor)),
        _ => {}
    });
    uses
}

/// What a symbol's declaration says of its use, or its assembly's.
fn notice(compilation: &Compilation, symbol: SymbolId) -> Option<Notice> {
    if compilation.is_from_metadata(symbol) {
        return compilation.loaded.obsolete.get(&symbol).cloned();
    }
    if let Some((found, _)) = declared_notices(compilation).symbols.get(&symbol) {
        return Some(found.clone());
    }
    let location = compilation.symbols().get(symbol).locations.first()?;
    assembly_notice(compilation, location.tree).cloned()
}

/// Whether [`notice`] finds anything.
fn has_notice(compilation: &Compilation, symbol: SymbolId) -> bool {
    if compilation.is_from_metadata(symbol) {
        return compilation.loaded.obsolete.contains_key(&symbol);
    }
    let declared = declared_notices(compilation);
    declared.symbols.contains_key(&symbol)
        || !declared.files.is_empty() && notice(compilation, symbol).is_some()
}

/// What the assembly of file `tree` says of all that is in it.
fn assembly_notice(compilation: &Compilation, tree: usize) -> Option<&Notice> {
    let assembly = compilation.tree_assembly(tree);
    declared_notices(compilation)
        .files
        .iter()
        .find(|(file, _)| compilation.tree_assembly(**file) == assembly)
        .map(|(_, notice)| notice)
}

/// How the notices of a file are read. A file that never says either is
/// neither parsed nor walked.
pub(crate) const NOTICES: Reading<Notice> = Reading {
    words: &["Obsolete", "Experimental"],
    read: declared_in_tree,
};

/// Every notice declared in the source, computed once.
pub(crate) fn declared_notices(compilation: &Compilation) -> &Notices {
    compilation
        .obsolete
        .get_or_init(|| SourceTable::build(compilation, NOTICES))
}

fn declared_in_tree(
    compilation: &Compilation,
    tree: usize,
    syntax: &SyntaxTree,
) -> FileEntries<Notice> {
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
        found.from_constants |= experimental_attribute(declaration)
            .is_some_and(|attribute| !is_given_literals(&attribute));
        let Some(notice) =
            attribute_of(declaration).or_else(|| experimental_on(&binder, tree, declaration))
        else {
            continue;
        };
        if declaration.kind() == SyntaxKind::CompilationUnit {
            if notice.is_experimental() {
                found.file = Some(notice);
            }
            continue;
        }
        // A field's attributes are on the declaration that holds its
        // declarators, and each declarator is a symbol.
        let declared: Vec<SyntaxNode> = match declaration.kind() {
            SyntaxKind::FieldDeclaration | SyntaxKind::EventFieldDeclaration => declaration
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::VariableDeclarator)
                .collect(),
            _ => vec![declaration.clone()],
        };
        for node in declared {
            if let Some(symbol) = compilation
                .declared_symbol(tree, node.span())
                .or_else(|| other_part(compilation, tree, &node))
            {
                found.symbols.push((symbol, notice.clone()));
            }
        }
    }
    found
}

/// Whether every argument of an attribute is a literal, whose value is
/// there to be read.
fn is_given_literals(attribute: &SyntaxNode) -> bool {
    attribute
        .child_of_kind(SyntaxKind::AttributeArgumentList)
        .into_iter()
        .flat_map(|list| list.children())
        .filter_map(|argument| argument.children().last())
        .all(|value| value.kind() == SyntaxKind::StringLiteralExpression)
}

/// The method or property a declaring part is of, whose implementing part is
/// the one the symbol is known by.
fn other_part(compilation: &Compilation, tree: usize, node: &SyntaxNode) -> Option<SymbolId> {
    let is_partial = node.child_tokens().any(|token| token.text() == "partial");
    if !is_partial {
        return None;
    }
    let container = compilation.declared_symbol(tree, node.parent()?.span())?;
    let name = node
        .child_tokens()
        .filter(|token| token.kind() == SyntaxKind::IdentifierToken)
        .last()?;
    let count = node
        .child_of_kind(SyntaxKind::ParameterList)
        .map_or(0, |list| list.children().count());
    let symbols = compilation.symbols();
    let mut candidates = symbols
        .lookup(container, name.value_text())
        .iter()
        .filter(|candidate| {
            symbols
                .get(**candidate)
                .as_method()
                .is_none_or(|detail| detail.parameters.len() == count)
        });
    let found = candidates.next()?;
    candidates.next().is_none().then_some(*found)
}

/// Whether the text of file `tree` has `word` in it, read without parsing it.
pub(crate) fn says(compilation: &Compilation, tree: usize, word: &str) -> bool {
    compilation
        .trees()
        .source(tree)
        .is_some_and(|source| source.text().contains(word))
}

/// The class `[Experimental]` names.
pub(crate) const EXPERIMENTAL_ATTRIBUTE: &str =
    "System.Diagnostics.CodeAnalysis.ExperimentalAttribute";

/// The attribute on a declaration that is `[Experimental]` by its name.
fn experimental_attribute(node: &SyntaxNode) -> Option<SyntaxNode> {
    let is_field = node.kind() == SyntaxKind::FieldDeclaration;
    node.children()
        .filter(|child| child.kind() == SyntaxKind::AttributeList)
        // `[return: X]` and an automatic property's `[field: X]` are on
        // something else.
        .filter(|list| {
            list.child_of_kind(SyntaxKind::AttributeTargetSpecifier)
                .and_then(|target| target.first_token())
                .is_none_or(|target| match target.value_text() {
                    "return" | "param" | "typevar" => false,
                    "field" => is_field,
                    _ => true,
                })
        })
        .flat_map(|list| list.children())
        .filter(|child| child.kind() == SyntaxKind::Attribute)
        .find(|attribute| {
            attribute
                .children()
                .find(|child| child.kind().is_type_node())
                .is_some_and(|name| {
                    matches!(
                        name.text().trim().rsplit(['.', ':']).next(),
                        Some("Experimental" | "ExperimentalAttribute")
                    )
                })
        })
}

/// What an `[Experimental]` on a declaration says. Its arguments are bound:
/// an id is often a constant kept with the others.
fn experimental_on(binder: &Binder<'_>, tree: usize, node: &SyntaxNode) -> Option<Notice> {
    let compilation = binder.compilation();
    let attribute = experimental_attribute(node)?;
    let bound = crate::body::BodyBinder::bind_attribute(binder, tree, node, &attribute)?;
    // One of the code's own with another constructor only has the name.
    if compilation.symbols().qualified_name(bound.ty.symbol()?) != EXPERIMENTAL_ATTRIBUTE
        || bound.arguments.len() > 1
    {
        return None;
    }
    let text = |value: &BoundExpression| match binder.folded(value) {
        Some(ConstantValue::String(text)) => Some(text),
        _ => None,
    };
    let named = |wanted: &str| {
        bound
            .named
            .iter()
            .find(|(member, _)| compilation.symbols().get(*member).name == wanted)
            .and_then(|(_, value)| text(value))
    };
    let id = bound.arguments.first().and_then(text).unwrap_or_default();
    Some(Notice::experimental(
        id,
        named("UrlFormat"),
        named("Message"),
    ))
}

fn attribute_of(node: &SyntaxNode) -> Option<Notice> {
    let attribute = node
        .children()
        .filter(|child| child.kind() == SyntaxKind::AttributeList)
        .flat_map(|list| list.children())
        .filter(|child| child.kind() == SyntaxKind::Attribute)
        .find(|attribute| {
            attribute
                .children()
                .find(|child| child.kind().is_type_node())
                .is_some_and(|name| {
                    matches!(
                        name.text().trim(),
                        "Obsolete"
                            | "ObsoleteAttribute"
                            | "System.Obsolete"
                            | "System.ObsoleteAttribute"
                            | "global::System.Obsolete"
                            | "global::System.ObsoleteAttribute"
                    )
                })
        })?;
    let arguments: Vec<SyntaxNode> = attribute
        .child_of_kind(SyntaxKind::AttributeArgumentList)
        .map(|list| {
            list.children()
                .filter(|child| {
                    child.kind() == SyntaxKind::AttributeArgument
                        && child.child_of_kind(SyntaxKind::NameEquals).is_none()
                })
                .filter_map(|argument| argument.children().last())
                .collect()
        })
        .unwrap_or_default();
    let message = arguments.first().and_then(|value| {
        (value.kind() == SyntaxKind::StringLiteralExpression)
            .then(|| value.first_token())
            .flatten()
            .and_then(|token| match token.value() {
                TokenValue::String(text) => Some(text.to_string()),
                _ => None,
            })
    });
    let error = arguments
        .get(1)
        .is_some_and(|value| value.kind() == SyntaxKind::TrueLiteralExpression);
    Some(Notice::Obsolete { message, error })
}

/// Whether the name at `span` is a type's and a variable's of that type at
/// once, and is read as the type: `Color.Red` beside a `Color Color` property
/// (§12.8.7.2). Roslyn finds out which it is and says nothing of either.
fn is_color_color(
    binder: &Binder<'_>,
    tree: usize,
    declaration: &SyntaxNode,
    member: Option<SymbolId>,
    body: &BoundBody,
    span: TextSpan,
    symbol: SymbolId,
) -> bool {
    let symbols = binder.compilation().symbols();
    let Some(name) = declaration
        .find_token(span.start())
        .map(|token| token.parent().clone())
        .filter(|name| name.kind() == SyntaxKind::IdentifierName && name.span() == span)
    else {
        return false;
    };
    // Only what something is read off can be either.
    let Some(read) = name
        .parent()
        .filter(|parent| {
            // The constant of `x is Color.Red` is written as a type is.
            parent.kind() == SyntaxKind::SimpleMemberAccessExpression
                || parent.kind() == SyntaxKind::QualifiedName
                    && parent.parent().is_some_and(|holder| {
                        holder.kind().is_pattern_node()
                            || matches!(
                                holder.kind(),
                                SyntaxKind::IsPatternExpression | SyntaxKind::IsExpression
                            )
                    })
                    && binder
                        .resolve_namespace_or_type(parent, &binder.context_at(tree, parent))
                        .is_none()
        })
        .filter(|parent| {
            parent
                .children()
                .next()
                .is_some_and(|first| first.span() == span)
        })
        .and_then(|parent| parent.children().last())
    else {
        return false;
    };
    let type_of = |variable: SymbolId| {
        let mut sink = Diagnostics::new();
        binder.type_of(variable, &mut sink).value().symbol()
    };
    match symbols.get(symbol).kind {
        SymbolKind::Field | SymbolKind::Property => {
            let context = binder.context_at(tree, &name);
            let read = read.span();
            let of_the_type = match body.references.get(&read) {
                Some(BoundSymbol::Declared(member)) => {
                    let member = symbols.get(*member);
                    member.kind == SymbolKind::NamedType
                        || member.modifiers.contains(Modifiers::STATIC)
                        || member.modifiers.contains(Modifiers::CONST)
                        || member.kind == SymbolKind::Method && in_nameof(declaration, span)
                }
                _ => false,
            };
            of_the_type
                && binder
                    .resolve_namespace_or_type(&name, &context)
                    .is_some_and(|ty| type_of(symbol) == Some(ty))
        }
        SymbolKind::NamedType => {
            let text = symbols.get(symbol).name.as_str();
            if body
                .locals
                .iter()
                .any(|local| local.name == text && local.ty.symbol() == Some(symbol))
            {
                return true;
            }
            let mut current = member;
            while let Some(around) = current {
                let found = match symbols.get(around).kind {
                    SymbolKind::NamedType => binder.lookup_member(around, text),
                    SymbolKind::Method => symbols
                        .get(around)
                        .as_method()
                        .into_iter()
                        .flat_map(|detail| detail.parameters.iter().copied())
                        .filter(|parameter| symbols.get(*parameter).name == text)
                        .collect(),
                    _ => Vec::new(),
                };
                if found.iter().any(|variable| {
                    matches!(
                        symbols.get(*variable).kind,
                        SymbolKind::Field | SymbolKind::Property | SymbolKind::Parameter
                    ) && type_of(*variable) == Some(symbol)
                }) {
                    return true;
                }
                current = symbols.get(around).container;
            }
            false
        }
        _ => false,
    }
}

/// The type a generic name at `span` spells, with its arguments: the
/// `UiInstance<H>` of `new List<UiInstance<H>>()`, which no expression's
/// type records.
fn written_type(
    binder: &Binder<'_>,
    tree: usize,
    declaration: &SyntaxNode,
    span: TextSpan,
    symbol: SymbolId,
) -> Option<Type> {
    let token = declaration.find_token(span.start())?;
    let name = token.parent().clone();
    let name = match name.parent() {
        Some(parent) if parent.kind() == SyntaxKind::GenericName => parent.clone(),
        _ => name,
    };
    if name.kind() != SyntaxKind::GenericName {
        return None;
    }
    let context = binder.context_at(tree, &name);
    let mut sink = crate::binder::Diagnostics::new();
    Some(binder.resolve_type(&name, &context, &mut sink)).filter(|ty| ty.symbol() == Some(symbol))
}

/// Where Roslyn reports a use: the whole member access the name ends, from
/// its receiver — `Flags.Navigation`, `entity.GetComponent<T>` — and the
/// name alone where it is written alone.
fn whole_access(declaration: &SyntaxNode, span: TextSpan) -> TextSpan {
    let Some(token) = declaration.find_token(span.start()) else {
        return span;
    };
    let mut name = token.parent().clone();
    if name.kind() != SyntaxKind::IdentifierName && name.kind() != SyntaxKind::GenericName {
        return span;
    }
    if let Some(parent) = name.parent()
        && parent.kind() == SyntaxKind::GenericName
    {
        name = parent.clone();
    }
    match name.parent() {
        Some(access)
            if matches!(
                access.kind(),
                SyntaxKind::SimpleMemberAccessExpression
                    | SyntaxKind::PointerMemberAccessExpression
                    | SyntaxKind::QualifiedName
            ) && access
                .children()
                .last()
                .is_some_and(|last| last.span() == name.span()) =>
        {
            TextSpan::new(access.span().start(), name.span().end())
        }
        _ => span,
    }
}

/// Whether `span` is inside a `nameof(...)`.
fn in_nameof(declaration: &SyntaxNode, span: TextSpan) -> bool {
    let Some(token) = declaration.find_token(span.start()) else {
        return false;
    };
    token.parent().ancestors().any(|node| {
        node.kind() == SyntaxKind::InvocationExpression
            && node
                .children()
                .next()
                .is_some_and(|callee| callee.text().trim() == "nameof")
    })
}

impl Compilation {
    /// Whether anything at all is obsolete or experimental: a declaration of
    /// the source, or a type or member of a reference.
    pub(crate) fn has_obsolete(&self) -> bool {
        let declared = declared_notices(self);
        !self.loaded.obsolete.is_empty()
            || !declared.symbols.is_empty()
            || !declared.files.is_empty()
    }

    /// What an `[Obsolete]` on `symbol` says, in the source or in an
    /// assembly: its message, if it gave one, and whether a use is an error.
    #[must_use]
    pub fn obsolete_of(&self, symbol: SymbolId) -> Option<(Option<String>, bool)> {
        match notice(self, symbol)? {
            Notice::Obsolete { message, error } => Some((message, error)),
            Notice::Experimental { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use rustlyn_syntax::parse;
    use rustlyn_text::SourceText;

    use super::*;

    #[test]
    fn only_a_file_that_says_obsolete_is_parsed_to_find_it() {
        let compilation = Compilation::parse_with_references(
            vec![
                SourceText::new(
                    "Old.cs",
                    "public class Old { [System.Obsolete(\"gone\")] public void M() { } }",
                ),
                SourceText::new("Plain.cs", "public class Plain { public void N() { } }"),
            ],
            &rustlyn_syntax::ParseOptions::default(),
            &[],
        );
        let (old, plain) = (compilation.corlib_trees, compilation.corlib_trees + 1);
        assert!(!compilation.trees().is_parsed(old) && !compilation.trees().is_parsed(plain));

        let class = compilation.type_by_metadata_name("Old").expect("Old");
        let method = compilation.symbols().lookup(class, "M")[0];
        assert_eq!(
            compilation.obsolete_of(method),
            Some((Some("gone".to_string()), false))
        );
        assert!(
            compilation.trees().is_parsed(old),
            "the file that says it is read"
        );
        assert!(
            !compilation.trees().is_parsed(plain),
            "a file that never says Obsolete stays unparsed"
        );
    }

    #[test]
    fn obsolete_survives_a_snapshot_without_parsing_any_file() {
        let compilation = Compilation::create(vec![
            parse(SourceText::new(
                "Old.cs",
                "public class Old { [System.Obsolete(\"gone\", true)] public void M() { } }",
            )),
            parse(SourceText::new(
                "Plain.cs",
                "public class Plain { public void N() { } }",
            )),
        ]);
        let read =
            Compilation::read_snapshot(&compilation.write_snapshot()).expect("it reads back");
        let (old, plain) = (read.corlib_trees, read.corlib_trees + 1);
        assert!(!read.trees().is_parsed(old) && !read.trees().is_parsed(plain));

        let class = read.type_by_metadata_name("Old").expect("Old");
        let method = read.symbols().lookup(class, "M")[0];
        assert_eq!(
            read.obsolete_of(method),
            Some((Some("gone".to_string()), true))
        );
        assert!(
            !read.trees().is_parsed(old) && !read.trees().is_parsed(plain),
            "reloaded snapshot answers obsolete without parsing any file"
        );
    }
}
