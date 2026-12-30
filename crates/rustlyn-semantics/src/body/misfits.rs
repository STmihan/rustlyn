//! Values that cannot be what they are used as, and have nothing else to say
//! so: a collection expression for a type that is no collection (CS9174),
//! something walked that cannot be (CS1579), and a tuple with a `null` in it
//! where no tuple goes (CS8135).
//!
//! All of it is said only where it is certain. A type with a base that did
//! not resolve, or one of the synthesised core library, may be what is asked
//! for and is left alone.

use rustlyn_diagnostics::ErrorCode;
use rustlyn_syntax::{SyntaxKind, SyntaxNode};
use rustlyn_text::TextSpan;

use super::{BodyBinder, typeless};
use crate::bound::{BoundExpression, BoundExpressionKind};
use crate::corlib::SpecialType;
use crate::symbol::{Modifiers, SymbolId, SymbolKind, TypeKind};
use crate::types::Type;

const ENUMERABLE: &str = "System.Collections.IEnumerable";

/// The interfaces a collection expression makes something for; no other
/// interface is one, whatever it derives from.
const MADE_FOR: [&str; 5] = [
    "System.Collections.Generic.IEnumerable`1",
    "System.Collections.Generic.IReadOnlyCollection`1",
    "System.Collections.Generic.IReadOnlyList`1",
    "System.Collections.Generic.ICollection`1",
    "System.Collections.Generic.IList`1",
];

/// How something is walked, which is what an error about it says.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Walk {
    ForEach,
    AwaitForEach,
    Spread,
}

impl BodyBinder<'_> {
    /// Whether it is certain that no collection expression makes a `target`.
    pub(super) fn takes_no_collection(&self, target: &Type) -> bool {
        match target {
            Type::Dynamic | Type::Pointer(_) | Type::FunctionPointer(_) | Type::Tuple(_) => true,
            Type::Array { rank, .. } => *rank > 1,
            Type::TypeParameter(_) => self.is_never_enumerable(target),
            Type::Named { symbol, .. } => {
                if let Some(inner) = self.binder.nullable_underlying(target) {
                    return self.takes_no_collection(&inner);
                }
                if self.is_span_type(target)
                    || self.has_collection_builder(target)
                    || self.binder.is_union_type(target)
                {
                    return false;
                }
                let compilation = self.binder.compilation();
                let detail = compilation.symbols().get(*symbol);
                if detail.type_kind() == Some(TypeKind::Interface) {
                    return !MADE_FOR
                        .iter()
                        .any(|name| compilation.type_by_metadata_name(name) == Some(*symbol));
                }
                self.is_never_enumerable(target)
            }
            _ => false,
        }
    }

    /// Reports a collection expression given to a type that is none.
    pub(super) fn report_no_collection(&mut self, at: TextSpan, target: &Type) {
        let shown = self.display(target);
        self.report(
            ErrorCode::ErrCollectionExpressionTargetTypeNotConstructible,
            at,
            &[&shown],
        );
    }

    /// Whether it is certain that a type is no `IEnumerable`.
    fn is_never_enumerable(&self, ty: &Type) -> bool {
        let compilation = self.binder.compilation();
        let Some(enumerable) = compilation.type_by_metadata_name(ENUMERABLE) else {
            return false;
        };
        let enumerable = Type::named(enumerable);
        match ty {
            // What it is held to says all there is to know.
            Type::TypeParameter(_) => {
                !self.binder.converts_implicitly(ty, &enumerable)
                    && self.binder.direct_bases(ty).iter().all(|base| {
                        matches!(base, Type::Named { .. } | Type::TypeParameter(_))
                            && self.is_never_enumerable(base)
                    })
            }
            Type::Tuple(elements) => {
                let elements: Vec<Type> =
                    elements.iter().map(|element| element.ty.clone()).collect();
                self.binder
                    .value_tuple_of(&elements)
                    .is_some_and(|named| self.is_never_enumerable(&named))
            }
            Type::Named { .. } => self.implements_nothing_like(ty, &enumerable),
            _ => false,
        }
    }

    /// Whether what a value is was worked out from something wrong: from a
    /// call that was given an argument that did not bind, and has a choice of
    /// methods, or a local such a value was given to.
    pub(super) fn rests_on_a_guess(&self, value: &BoundExpression) -> bool {
        let span = value.span;
        if self.wrong_within(span)
            || self
                .guessed_by
                .iter()
                .any(|at| span.start() <= at.start() && at.end() <= span.end())
        {
            return true;
        }
        !self.guessed_locals.is_empty()
            && self.syntax_at(span).is_some_and(|node| {
                node.descendants()
                    .chain(std::iter::once(node.clone()))
                    .filter(|inner| inner.kind() == SyntaxKind::IdentifierName)
                    .filter_map(|inner| inner.first_token())
                    .any(|token| self.guessed_locals.contains(token.value_text()))
            })
    }

    /// Reports `value` where it is walked and it is certain that it cannot
    /// be, and says whether it was.
    pub(super) fn report_not_walked(&mut self, value: &BoundExpression, how: Walk) -> bool {
        let at = value.span;
        if matches!(value.ty, Type::Null) {
            self.report(ErrorCode::ErrNullNotValid, at, &[]);
            return true;
        }
        // A type or a namespace where a value is wanted is another error.
        if matches!(
            value.kind,
            BoundExpressionKind::TypeExpression(_) | BoundExpressionKind::NamespaceExpression(_)
        ) {
            return false;
        }
        if matches!(&value.kind, BoundExpressionKind::Default(ty) if ty.is_error()) {
            self.report(ErrorCode::ErrDefaultLiteralNoTargetType, at, &[]);
            return true;
        }
        if matches!(value.kind, BoundExpressionKind::UnboundCollection(_)) {
            self.with_a_type(value.clone());
            return true;
        }
        if matches!(
            value.kind,
            BoundExpressionKind::MethodGroup { .. } | BoundExpressionKind::UnboundLambda(_)
        ) || Self::untyped_tuple(value).is_some()
        {
            let Some(shown) = self.described_tuple(value) else {
                return false;
            };
            self.report(ErrorCode::ErrAnonMethGrpInForEach, at, &[&shown]);
            return true;
        }
        let asynchronous = how == Walk::AwaitForEach;
        // A `T?` is walked as the `T` it holds.
        let inner = self
            .binder
            .nullable_underlying(&value.ty)
            .unwrap_or_else(|| value.ty.clone());
        // An inline array is walked as the span over its elements.
        if how != Walk::AwaitForEach && self.binder.inline_array_of(&inner).is_some() {
            return false;
        }
        let certain = match &inner {
            Type::Void => true,
            Type::Dynamic | Type::Array { .. } => asynchronous,
            _ if asynchronous => self.has_no_async_enumerator(&inner),
            _ => self.has_no_enumerator(&inner),
        };
        if !certain || self.rests_on_a_guess(value) {
            return false;
        }
        // Whether the other `foreach` would have walked it.
        let floor = self.speculation_floor();
        let other = match (&inner, how) {
            (Type::Void | Type::Dynamic, _) => false,
            (Type::Array { .. }, _) => true,
            (_, Walk::ForEach | Walk::Spread) => self.async_enumeration_of(value.clone()).is_some(),
            (_, Walk::AwaitForEach) => self.enumeration_of(&inner, (at, at)).is_some(),
        };
        self.unwind_speculation(floor);
        let (code, member) = match (how, other) {
            (Walk::Spread, false) => (ErrorCode::ErrSpreadMissingMember, "GetEnumerator"),
            (Walk::ForEach, false) => (ErrorCode::ErrForEachMissingMember, "GetEnumerator"),
            (Walk::ForEach | Walk::Spread, true) => (
                ErrorCode::ErrForEachMissingMemberWrongAsync,
                "GetEnumerator",
            ),
            (Walk::AwaitForEach, false) => (
                ErrorCode::ErrAwaitForEachMissingMember,
                "GetAsyncEnumerator",
            ),
            (Walk::AwaitForEach, true) => (
                ErrorCode::ErrAwaitForEachMissingMemberWrongAsync,
                "GetAsyncEnumerator",
            ),
        };
        let shown = self.display(&value.ty);
        self.report(code, at, &[&shown, member]);
        true
    }

    /// Whether it is certain that a `foreach` finds nothing to walk a type
    /// by: it is no `IEnumerable`, has no `GetEnumerator` of the pattern, and
    /// no extension of that name is for it.
    fn has_no_enumerator(&self, ty: &Type) -> bool {
        self.is_never_enumerable(ty)
            && self.own_enumerator(ty).is_none()
            && !self.is_extended_with("GetEnumerator", ty)
    }

    /// The same of an `await foreach`. A type with a `GetAsyncEnumerator`
    /// that is not the pattern's is not judged.
    fn has_no_async_enumerator(&self, ty: &Type) -> bool {
        let compilation = self.binder.compilation();
        // Its bases are known where it is certainly no `IEnumerable`, and
        // where it is read from an assembly.
        let bases_known = self.is_never_enumerable(ty)
            || matches!(ty, Type::Array { .. } | Type::Dynamic)
            || ty
                .symbol()
                .is_some_and(|symbol| compilation.is_from_metadata(symbol));
        let implements = compilation
            .type_by_metadata_name("System.Collections.Generic.IAsyncEnumerable`1")
            .is_none_or(|definition| self.binder.constructed_from(ty, definition).is_some());
        bases_known
            && !implements
            && ty.symbol().is_none_or(|symbol| {
                self.binder
                    .lookup_member(symbol, "GetAsyncEnumerator")
                    .is_empty()
            })
            && !self.is_extended_with("GetAsyncEnumerator", ty)
    }

    /// Whether an extension method of this name in scope is for a type.
    fn is_extended_with(&self, name: &str, ty: &Type) -> bool {
        self.extensions_here(name)
            .into_iter()
            .any(|method| self.extends(method, ty))
    }

    /// The elements of a tuple literal without a type of its own, where all
    /// that is missing is what it is given to: `null`, `default`, a lambda.
    /// `None` of any other value, and of one with an element that is wrong in
    /// itself.
    pub(super) fn untyped_tuple(value: &BoundExpression) -> Option<&[BoundExpression]> {
        fn sound(value: &BoundExpression) -> bool {
            match &value.kind {
                BoundExpressionKind::TupleCreation(values) => values.iter().all(sound),
                BoundExpressionKind::Default(_) => true,
                _ => typeless(value) || !value.ty.is_error(),
            }
        }
        fn lacking(value: &BoundExpression) -> bool {
            match &value.kind {
                BoundExpressionKind::TupleCreation(values) => values.iter().any(lacking),
                BoundExpressionKind::Default(ty) => ty.is_error(),
                _ => typeless(value) || matches!(value.ty, Type::Null),
            }
        }
        match &value.kind {
            BoundExpressionKind::TupleCreation(values) if sound(value) && lacking(value) => {
                Some(values)
            }
            _ => None,
        }
    }

    /// Reports a tuple literal without a type of its own that is given to
    /// something no tuple of as many elements converts to, and says whether
    /// it was one.
    pub(super) fn report_untyped_tuple(
        &mut self,
        at: TextSpan,
        value: &BoundExpression,
        to: &Type,
        cast: bool,
    ) -> bool {
        let Some(count) = Self::untyped_tuple(value).map(<[_]>::len) else {
            return false;
        };
        let inner = self
            .binder
            .nullable_underlying(to)
            .unwrap_or_else(|| to.clone());
        // Into a tuple of as many it goes element by element, and each is
        // wrong by itself. A nullable one takes it whole or not at all.
        if self
            .flat_tuple_element_types(&inner)
            .is_some_and(|wanted| wanted.len() == count)
        {
            if inner == *to
                || self
                    .tuple_literal_elements(value)
                    .is_none_or(|elements| self.tuple_literal_reaches(&elements, &inner))
            {
                return false;
            }
        } else if matches!(inner, Type::Error | Type::Void)
            || self.binder.is_union_type(&inner)
            || self.tuple_literal_operator(value, &inner, cast).is_some()
        {
            return false;
        }
        self.report_tuple_misfit(at, count, to);
        true
    }

    /// Reports a tuple literal of `count` elements that is no `to`.
    pub(super) fn report_tuple_misfit(&mut self, at: TextSpan, count: usize, to: &Type) {
        let shown = self.display(to);
        self.report(
            ErrorCode::ErrConversionNotTupleCompatible,
            at,
            &[&count.to_string(), &shown],
        );
    }

    /// What a tuple literal without a type of its own is called in a message:
    /// `(int, <null>)`.
    pub(super) fn described_tuple(&self, value: &BoundExpression) -> Option<String> {
        let BoundExpressionKind::TupleCreation(values) = &value.kind else {
            return self.described(value);
        };
        let names = match &value.ty {
            Type::Tuple(elements) => elements
                .iter()
                .map(|element| element.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        let mut shown = Vec::new();
        for (at, value) in values.iter().enumerate() {
            let element = self.described_tuple(value)?;
            shown.push(match names.get(at).cloned().flatten() {
                Some(name) => format!("{element} {name}"),
                None => element,
            });
        }
        Some(format!("({})", shown.join(", ")))
    }

    /// Of methods none of which can be called for want of a type argument
    /// that a collection expression does not say, the first: `T([1])` for a
    /// `T<X>(X)`, and `T([])` for a `T<X>(List<X>)`. Certain only where
    /// nothing else given to the call mentions that type parameter.
    pub(super) fn wants_a_type_argument(
        &self,
        candidates: &[SymbolId],
        arguments: &[BoundExpression],
        receiver: &Type,
    ) -> Option<SymbolId> {
        let symbols = self.binder.compilation().symbols();
        let mut wanting = None;
        for candidate in candidates {
            let method = symbols.get(*candidate).as_method()?;
            let details = || {
                method
                    .parameters
                    .iter()
                    .filter_map(|parameter| symbols.get(*parameter).as_parameter())
            };
            if method.is_extension || details().any(|detail| detail.is_params) {
                return None;
            }
            // One that takes another number of arguments is no answer either.
            let required = details().filter(|detail| !detail.has_default).count();
            if arguments.len() < required || arguments.len() > method.parameters.len() {
                continue;
            }
            let parameters: Vec<Type> = method
                .parameters
                .iter()
                .map(|parameter| self.member_type(*parameter, receiver))
                .collect();
            let unsaid = |wanted: &SymbolId| {
                let mut mentioned = arguments
                    .iter()
                    .zip(&parameters)
                    .filter(|(_, parameter)| mentions(parameter, *wanted))
                    .peekable();
                mentioned.peek().is_some()
                    && mentioned.all(|(argument, parameter)| {
                        let BoundExpressionKind::UnboundCollection(at) = argument.kind else {
                            return false;
                        };
                        matches!(parameter, Type::TypeParameter(_))
                            || self.syntax_at(at).is_some_and(|node| is_empty(&node))
                    })
            };
            if !method.type_parameters.iter().any(unsaid) {
                return None;
            }
            wanting = wanting.or(Some(*candidate));
        }
        wanting
    }

    /// Reports what keeps a collection expression from making a class that is
    /// enumerable, and says whether anything does: it is abstract (CS0144),
    /// each of its constructors wants something (CS9214), or those that do
    /// not cannot be called here (CS0122).
    pub(super) fn report_not_made_empty(&mut self, at: TextSpan, target: &Type) -> bool {
        let Some(symbol) = target.symbol() else {
            return false;
        };
        let symbols = self.binder.compilation().symbols();
        let detail = symbols.get(symbol);
        if !matches!(detail.type_kind(), Some(TypeKind::Class | TypeKind::Record)) {
            return false;
        }
        if detail.modifiers.contains(Modifiers::ABSTRACT) {
            let shown = self.display(target);
            self.report(ErrorCode::ErrNoNewAbstract, at, &[&shown]);
            return true;
        }
        let constructors: Vec<SymbolId> = symbols
            .lookup(symbol, ".ctor")
            .iter()
            .copied()
            .filter(|constructor| symbols.get(*constructor).kind == SymbolKind::Method)
            .collect();
        if self.binder.special_of(target) == Some(SpecialType::String) {
            self.report(ErrorCode::ErrBadCtorArgCount, at, &["string", "0"]);
            return true;
        }
        let wants_something = |constructor: &SymbolId| {
            symbols.get(*constructor).as_method().is_some_and(|method| {
                method.parameters.iter().any(|parameter| {
                    symbols
                        .get(*parameter)
                        .as_parameter()
                        .is_some_and(|parameter| !parameter.has_default && !parameter.is_params)
                })
            })
        };
        let mut fitting = constructors
            .iter()
            .filter(|constructor| !wants_something(constructor));
        if let Some(first) = fitting.next() {
            if self.accessible(*first) || fitting.any(|constructor| self.accessible(*constructor)) {
                return false;
            }
            let shown = crate::checks::member_display(
                self.binder.compilation(),
                *first,
                &Default::default(),
                None,
            );
            self.report(ErrorCode::ErrBadAccess, at, &[&shown]);
            return true;
        }
        if constructors.is_empty() {
            return false;
        }
        self.report(
            ErrorCode::ErrCollectionExpressionMissingConstructor,
            at,
            &[],
        );
        true
    }
}

/// Whether a value did not bind, and does not only wait for a type.
pub(super) fn is_wrong(value: &BoundExpression) -> bool {
    value.ty.is_error()
        && !typeless(value)
        && !matches!(value.kind, BoundExpressionKind::Default(_))
}

/// Whether a collection expression has nothing in it.
fn is_empty(node: &SyntaxNode) -> bool {
    node.kind() == SyntaxKind::CollectionExpression && node.children().next().is_none()
}

/// Whether a type is said in terms of a type parameter.
fn mentions(ty: &Type, parameter: SymbolId) -> bool {
    match ty {
        Type::TypeParameter(symbol) => *symbol == parameter,
        Type::Named { type_arguments, .. } => {
            type_arguments.iter().any(|ty| mentions(ty, parameter))
        }
        Type::Array { element, .. } | Type::ByRef(element) | Type::Pointer(element) => {
            mentions(element, parameter)
        }
        Type::Tuple(elements) => elements
            .iter()
            .any(|element| mentions(&element.ty, parameter)),
        Type::FunctionPointer(_) => true,
        _ => false,
    }
}
