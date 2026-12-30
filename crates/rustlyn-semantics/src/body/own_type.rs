//! Expressions that take their type from where they are given: what is said
//! where that is nowhere (CS0173, CS8506), and where a value does not fit
//! what a lambda or a method returns (CS1662 and its kin).

use rustlyn_diagnostics::ErrorCode;
use rustlyn_syntax::{SyntaxKind, SyntaxNode};
use rustlyn_text::TextSpan;

use super::misfits::is_wrong;
use super::patterns::arm_values;
use super::{BodyBinder, holds_a_waiting, typeless};
use crate::bound::{BoundExpression, BoundExpressionKind, BoundSwitchArm, LocalId};
use crate::symbol::SymbolId;
use crate::types::Type;

/// Whether a value waits for a target because its branches agree on no type.
pub(super) const fn waits_for_a_type(value: &BoundExpression) -> bool {
    matches!(
        value.kind,
        BoundExpressionKind::UnboundConditional(_) | BoundExpressionKind::UnboundSwitch(_)
    )
}

/// Whether a value has no type but the one it is given: what waits for one,
/// and a collection expression.
pub(super) const fn needs_a_target(value: &BoundExpression) -> bool {
    waits_for_a_type(value) || matches!(value.kind, BoundExpressionKind::UnboundCollection(_))
}

/// A conditional or a `switch` that waits for a type, with what is in it
/// bound.
#[derive(Clone, Debug)]
pub(super) struct Held {
    pub(super) value: HeldValue,
    /// How many lambdas, locals and local functions there were once it was
    /// bound: it is gone with any of them.
    floor: (usize, usize, usize),
}

#[derive(Clone, Debug)]
pub(super) enum HeldValue {
    /// The condition and the two branches.
    Conditional(Box<[BoundExpression; 3]>),
    Switch {
        governing: BoundExpression,
        arms: Vec<BoundSwitchArm>,
        /// The scope of each arm that has no type itself, which is read
        /// again with the type it is given.
        scopes: Vec<(usize, std::collections::HashMap<String, LocalId>)>,
    },
}

impl HeldValue {
    /// What the whole may turn out to be, in the order written.
    pub(super) fn branches(&self) -> impl Iterator<Item = &BoundExpression> {
        let (pair, arms): (&[BoundExpression], &[BoundSwitchArm]) = match self {
            Self::Conditional(parts) => (&parts[1..], &[]),
            Self::Switch { arms, .. } => (&[], arms),
        };
        pair.iter().chain(arms.iter().map(|arm| &arm.value))
    }
}

impl Held {
    /// Whether it outlives a return to `floor`.
    pub(super) const fn lives_at(&self, floor: (usize, usize, usize)) -> bool {
        self.floor.0 <= floor.0 && self.floor.1 <= floor.1 && self.floor.2 <= floor.2
    }
}

impl BodyBinder<'_> {
    /// Leaves the conditional or `switch` at `span` to wait for a type, with
    /// what is in it as it was bound.
    pub(super) fn wait_with(&mut self, span: TextSpan, types: Vec<Type>, value: HeldValue) {
        self.branch_types.insert(span, types);
        let floor = self.speculation_floor();
        self.held_branches.insert(
            span,
            Held {
                value,
                floor: (floor.0, floor.1, floor.3),
            },
        );
    }

    /// The conditional or `switch` at `span` as the `target` it is given to,
    /// from its branches as they were bound; `None` where they are not kept.
    pub(super) fn held_as(&mut self, span: TextSpan, target: &Type) -> Option<BoundExpression> {
        let held = self.held_branches.get(&span)?.value.clone();
        let node = self.syntax_at(span)?;
        Some(match held {
            HeldValue::Conditional(parts) => {
                let [condition, consequence, alternative] = *parts;
                let mut branches = node.children().skip(1);
                let (first, second) = (branches.next()?, branches.next()?);
                self.conditional_as(
                    span,
                    condition,
                    [(&first, consequence), (&second, alternative)],
                    target,
                )
            }
            HeldValue::Switch {
                governing,
                mut arms,
                scopes,
            } => {
                self.type_waiting_arms(&mut arms, scopes, target);
                self.switch_as(span, governing, arms, &arm_values(&node), target)
            }
        })
    }

    /// Whether what `node` stands in reads it with the type it has on its
    /// own, giving it none: a receiver, an operand of `-`, `var x = `.
    pub(super) fn read_by_its_own_type(&self, node: &SyntaxNode) -> bool {
        let mut inner = node;
        let Some(mut parent) = inner.parent() else {
            return false;
        };
        // An element of a tuple is read as the tuple is.
        while matches!(
            parent.kind(),
            SyntaxKind::ParenthesizedExpression | SyntaxKind::TupleExpression
        ) || (parent.kind() == SyntaxKind::Argument
            && parent
                .parent()
                .is_some_and(|holder| holder.kind() == SyntaxKind::TupleExpression))
        {
            let Some(outer) = parent.parent() else {
                return false;
            };
            inner = parent;
            parent = outer;
        }
        let first = parent
            .children()
            .next()
            .is_some_and(|child| child == *inner);
        match parent.kind() {
            SyntaxKind::SimpleMemberAccessExpression
            | SyntaxKind::ConditionalAccessExpression
            | SyntaxKind::ElementAccessExpression
            | SyntaxKind::IsExpression
            | SyntaxKind::IsPatternExpression
            | SyntaxKind::AsExpression
            | SyntaxKind::CoalesceExpression
            | SyntaxKind::SwitchExpression => first,
            SyntaxKind::UnaryMinusExpression
            | SyntaxKind::UnaryPlusExpression
            | SyntaxKind::BitwiseNotExpression
            | SyntaxKind::LogicalNotExpression
            | SyntaxKind::AwaitExpression
            | SyntaxKind::ForEachStatement
            | SyntaxKind::ForEachVariableStatement
            | SyntaxKind::SwitchStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::AnonymousObjectMemberDeclarator => true,
            // `var x = ...`, unless a type is called `var`.
            SyntaxKind::EqualsValueClause => {
                parent
                    .parent()
                    .filter(|declarator| declarator.kind() == SyntaxKind::VariableDeclarator)
                    .and_then(|declarator| declarator.parent())
                    .and_then(|declaration| declaration.children().next())
                    .is_some_and(|written| {
                        written.kind() == SyntaxKind::IdentifierName
                            && written
                                .first_token()
                                .is_some_and(|token| token.value_text() == "var")
                    })
                    && self.binder.lookup("var", 0, &self.context).is_none()
            }
            _ => false,
        }
    }

    /// A value that is read by its own type: reported, and an error, where it
    /// has none. A conditional is told with what its branches are, unless
    /// one of them is wrong in itself, which is then what is said.
    pub(super) fn with_a_type(&mut self, value: BoundExpression) -> BoundExpression {
        match value.kind {
            BoundExpressionKind::UnboundSwitch(at)
            | BoundExpressionKind::UnboundConditional(at)
                if self.wrong_within(at) => {}
            BoundExpressionKind::UnboundSwitch(at) => {
                self.report(
                    ErrorCode::ErrSwitchExpressionNoBestType,
                    switch_keyword(self, at),
                    &[],
                );
            }
            BoundExpressionKind::UnboundConditional(at) => {
                let Some(node) = self.syntax_at(at) else {
                    return value;
                };
                let branches: Vec<SyntaxNode> = node.children().skip(1).collect();
                let [first, second] = branches.as_slice() else {
                    return value;
                };
                let floor = self.speculation_floor();
                let first = self.bind_expression(first);
                let second = self.bind_expression(second);
                let shown = self.described(&first).zip(self.described(&second));
                let has_a_type = |branch: &BoundExpression| {
                    !typeless(branch)
                        && !holds_a_waiting(branch)
                        && !matches!(branch.ty, Type::Null)
                };
                let code = if has_a_type(&first)
                    && has_a_type(&second)
                    && self.branch_reaches(&first, &second.ty)
                    && self.branch_reaches(&second, &first.ty)
                {
                    ErrorCode::ErrAmbigQM
                } else {
                    ErrorCode::ErrInvalidQM
                };
                let found = self.body.diagnostics.split_off(floor.2);
                self.unwind_speculation(floor);
                if found.iter().any(|(_, diagnostic)| diagnostic.is_error()) {
                    for entry in found {
                        if !self.body.diagnostics.contains(&entry) {
                            self.body.diagnostics.push(entry);
                        }
                    }
                } else if let Some((first, second)) = shown {
                    self.report(code, at, &[&first, &second]);
                }
            }
            BoundExpressionKind::UnboundCollection(at) => {
                self.report(ErrorCode::ErrCollectionExpressionNoTargetType, at, &[]);
            }
            _ => return value,
        }
        BoundExpression::error(value.span)
    }

    /// What an expression is called in a message: its type, or what it is
    /// where it has none. `None` where it is wrong already, or throws.
    pub(super) fn described(&self, value: &BoundExpression) -> Option<String> {
        Some(
            match &value.kind {
                BoundExpressionKind::UnboundLambda(span) => {
                    if self
                        .syntax_at(*span)
                        .is_some_and(|node| node.kind() == SyntaxKind::AnonymousMethodExpression)
                    {
                        "anonymous method"
                    } else {
                        "lambda expression"
                    }
                }
                BoundExpressionKind::MethodGroup { .. } => "method group",
                BoundExpressionKind::Default(Type::Error) => "default",
                BoundExpressionKind::UnboundCreation(_) => "new()",
                BoundExpressionKind::UnboundCollection(_) => "collection expression",
                BoundExpressionKind::UnboundConditional(_) => "target-typed conditional expression",
                BoundExpressionKind::UnboundSwitch(_) => "target-typed switch expression",
                _ if matches!(value.ty, Type::Null) => "<null>",
                _ if value.ty.is_error() => return None,
                _ => return Some(self.display(&value.ty)),
            }
            .to_string(),
        )
    }

    /// Whether a value with no type of its own can be one of this type: a
    /// lambda is only for a delegate, `[1]` only for a collection.
    pub(super) fn may_become(&mut self, value: &BoundExpression, ty: &Type) -> bool {
        match value.kind {
            BoundExpressionKind::UnboundLambda(_) | BoundExpressionKind::MethodGroup { .. } => {
                self.takes_a_function_here(ty)
            }
            BoundExpressionKind::UnboundCollection(_) => {
                self.collection_element(ty).is_some() || matches!(ty, Type::Array { .. })
            }
            // One that waits for a type itself is of the type all its own
            // branches reach, as far as their types say.
            BoundExpressionKind::UnboundConditional(_) | BoundExpressionKind::UnboundSwitch(_) => {
                self.branch_types_of(value)
                    .iter()
                    .all(|branch| !branch.is_error() && self.binder.converts_implicitly(branch, ty))
            }
            _ => true,
        }
    }

    /// The types a branch brings to the conditional it is in: its own, or,
    /// where it waits for one, those of its branches.
    pub(super) fn branch_types_of(&self, value: &BoundExpression) -> Vec<Type> {
        match value.kind {
            BoundExpressionKind::UnboundConditional(at)
            | BoundExpressionKind::UnboundSwitch(at) => self.branch_types.get(&at).cloned(),
            _ => None,
        }
        .unwrap_or_else(|| vec![value.ty.clone()])
    }

    /// Whether the call site already passed the array itself for a `params`
    /// parameter, and not one element of it.
    pub(super) fn passes_the_array(
        &self,
        arguments: &[BoundExpression],
        parameters: &[Type],
    ) -> bool {
        arguments.len() == parameters.len()
            && arguments
                .last()
                .zip(parameters.last())
                .is_some_and(|(argument, parameter)| {
                    // A lambda or a method has no type yet, and is never the
                    // collection.
                    !matches!(
                        argument.kind,
                        BoundExpressionKind::UnboundLambda(_)
                            | BoundExpressionKind::MethodGroup { .. }
                    )
                        && !self.is_one_element(argument, parameter)
                        // `flag ? null : 1` is the array only if all it may
                        // be is one.
                        && self
                            .branch_types_of(argument)
                            .iter()
                            .all(|ty| self.binder.converts_implicitly(ty, parameter))
                })
    }

    /// A conditional or a `switch` that waits for a type, as the `target` it
    /// is given to; `None` where nothing waits, or something is wrong with
    /// it. What this makes is to be used and not made again: that binds the
    /// branches anew, and a call in them does the same to its own.
    pub(super) fn given_by_branches(
        &mut self,
        value: &BoundExpression,
        target: &Type,
    ) -> Option<BoundExpression> {
        if target.is_error() || !waits_for_a_type(value) {
            return None;
        }
        let floor = self.speculation_floor();
        let made = self.convert(value.clone(), target);
        if self.body.diagnostics[floor.2..]
            .iter()
            .any(|(_, diagnostic)| diagnostic.is_error())
        {
            self.unwind_speculation(floor);
            return None;
        }
        Some(made)
    }

    /// Whether a conditional or a `switch` without a type of its own reaches
    /// `target`, branch by branch. One that is wrong in itself does.
    pub(super) fn reaches_by_branches(&mut self, value: &BoundExpression, target: &Type) -> bool {
        if target.is_error() || !waits_for_a_type(value) {
            return true;
        }
        let floor = self.speculation_floor();
        self.probing += 1;
        self.convert(value.clone(), target);
        self.probing -= 1;
        let found = self.body.diagnostics.split_off(floor.2);
        self.unwind_speculation(floor);
        let mut errors = found
            .iter()
            .filter(|(_, diagnostic)| diagnostic.is_error())
            .peekable();
        errors.peek().is_none()
            || errors.any(|(_, diagnostic)| !is_a_conversion_error(diagnostic.code()))
    }

    /// Reports the argument without a type of its own that keeps a call from
    /// the one method that takes as many (CS1503), and says whether there was
    /// one.
    pub(super) fn report_waiting_argument(
        &mut self,
        candidates: &[SymbolId],
        arguments: &[BoundExpression],
        receiver: &Type,
        explicit: &[Type],
        at: TextSpan,
    ) -> bool {
        if !arguments.iter().any(|argument| {
            waits_for_a_type(argument)
                || matches!(
                    argument.kind,
                    BoundExpressionKind::MethodGroup { .. }
                        | BoundExpressionKind::UnboundCollection(_)
                )
        }) {
            return false;
        }
        let types: Vec<Type> = arguments.iter().map(|value| value.ty.clone()).collect();
        let shapes: Vec<Vec<Type>> = candidates
            .iter()
            .filter_map(|candidate| {
                self.candidate_shape(*candidate, &types, receiver, explicit, &[])
            })
            .map(|shape| shape.parameters)
            .filter(|parameters| parameters.len() == arguments.len())
            .collect();
        // With another argument that is wrong the method is a guess.
        let certain = !arguments.iter().any(is_wrong);
        if certain
            && explicit.is_empty()
            && let Some(method) = self.wants_a_type_argument(candidates, arguments, receiver)
        {
            let frame = self.substitution_for(method, receiver);
            let member =
                crate::checks::member_display(self.binder.compilation(), method, &frame, None);
            self.report(ErrorCode::ErrCantInferMethTypeArgs, at, &[&member]);
            return true;
        }
        for parameters in shapes {
            for (index, (argument, wanted)) in arguments.iter().zip(&parameters).enumerate() {
                // Of a collection it is the element that is wrong.
                if matches!(argument.kind, BoundExpressionKind::UnboundCollection(_))
                    && self.takes_a_collection(wanted)
                {
                    let before = self.body.diagnostics.len();
                    self.convert(argument.clone(), wanted);
                    if self.body.diagnostics[before..]
                        .iter()
                        .any(|(_, found)| found.is_error())
                    {
                        return true;
                    }
                }
                if certain
                    && matches!(argument.kind, BoundExpressionKind::UnboundCollection(_))
                    && self.takes_no_collection(wanted)
                {
                    self.report_no_collection(argument.span, wanted);
                    return true;
                }
                if (self.is_uncalled(argument, wanted)
                    || !self.reaches_by_branches(argument, wanted))
                    && let Some(shown) = self.described(argument)
                {
                    let position = (index + 1).to_string();
                    let wanted = self.display(wanted);
                    self.report(
                        ErrorCode::ErrBadArgType,
                        argument.span,
                        &[&position, &shown, &wanted],
                    );
                    return true;
                }
            }
        }
        false
    }

    /// The value of a `return` or an `=>`, checked and converted to what is
    /// returned here; inside a lambda what does not convert is an error of
    /// the lambda as well (CS1662, or CS4010 for an `async` one).
    pub(super) fn returned(
        &mut self,
        node: &SyntaxNode,
        value: BoundExpression,
        expected: &Type,
    ) -> BoundExpression {
        // A `return` with a value where nothing is returned is wrong
        // whatever the value is.
        if matches!(expected, Type::Void) && waits_for_a_type(&value) {
            return BoundExpression::error(value.span);
        }
        let before = self.body.diagnostics.len();
        // What is inside a lambda that is returned is its own affair; that it
        // cannot be the delegate is this one's too.
        let lambda = matches!(value.kind, BoundExpressionKind::UnboundLambda(_));
        self.check_return(node, &value);
        let value = self.convert(value, expected);
        let failed = self.body.diagnostics[before..].iter().any(|(_, found)| {
            if lambda {
                matches!(
                    found.code(),
                    ErrorCode::ErrCantConvAnonMethReturns
                        | ErrorCode::ErrCantConvAsyncAnonFuncReturns
                )
            } else {
                is_a_conversion_error(found.code())
            }
        });
        if failed && let Some(holder) = self.enclosing_lambda(node) {
            let what = if holder.kind() == SyntaxKind::AnonymousMethodExpression {
                "anonymous method"
            } else {
                "lambda expression"
            };
            match self
                .lambdas
                .last()
                .and_then(|frame| frame.task_type.clone())
            {
                Some(task) => {
                    let shown = self.display(&task);
                    self.report(
                        ErrorCode::ErrCantConvAsyncAnonFuncReturns,
                        node.span(),
                        &[what, &shown],
                    );
                }
                None => {
                    self.report(ErrorCode::ErrCantConvAnonMethReturns, node.span(), &[what]);
                }
            }
        }
        value
    }

    /// The lambda whose body `node` is in, where nothing nearer is a
    /// function of its own.
    fn enclosing_lambda(&self, node: &SyntaxNode) -> Option<SyntaxNode> {
        self.lambdas
            .last()
            .filter(|frame| frame.declares.is_none())?;
        node.ancestors()
            .skip_while(|up| up == node)
            .find(|up| {
                matches!(
                    up.kind(),
                    SyntaxKind::SimpleLambdaExpression
                        | SyntaxKind::ParenthesizedLambdaExpression
                        | SyntaxKind::AnonymousMethodExpression
                        | SyntaxKind::LocalFunctionStatement
                )
            })
            .filter(|up| up.kind() != SyntaxKind::LocalFunctionStatement)
    }

    /// A `return` in a lambda with a value where the delegate takes none
    /// (CS8030, or CS8031 for an `async` one that makes a task), or without
    /// one where it takes one (CS0126). A lambda only being probed is asked
    /// what it returns, and may return anything.
    pub(super) fn check_lambda_return(&mut self, node: &SyntaxNode, has_value: bool) {
        if self.probing > 0 || self.enclosing_lambda(node).is_none() {
            return;
        }
        let Some((expected, task)) = self
            .lambdas
            .last()
            .map(|frame| (frame.return_type.clone(), frame.task_type.clone()))
        else {
            return;
        };
        let keyword = node.first_token().map_or(node.span(), |token| token.span());
        match (&expected, has_value) {
            (Type::Error, _) => {}
            (Type::Void, true) => match task {
                Some(task) if !matches!(task, Type::Void) => {
                    let shown = self.display(&task);
                    self.report(
                        ErrorCode::ErrTaskRetNoObjectRequiredLambda,
                        keyword,
                        &[&shown],
                    );
                }
                _ => self.report(ErrorCode::ErrRetNoObjectRequiredLambda, keyword, &[]),
            },
            (Type::Void, false) | (_, true) => {}
            (_, false) => {
                let shown = self.display(&expected);
                self.report(ErrorCode::ErrRetObjectRequired, keyword, &[&shown]);
            }
        }
    }

    /// Whether two branches of a conditional give it a type between them,
    /// where one of them has none by itself.
    pub(super) fn settles_beside(&mut self, value: &BoundExpression, ty: &Type) -> bool {
        !ty.is_error()
            && !matches!(ty, Type::Null)
            && (!typeless(value) || self.may_become(value, ty))
    }
}

/// The `switch` of a `switch` expression, which its errors are about.
fn switch_keyword(body: &BodyBinder<'_>, at: TextSpan) -> TextSpan {
    body.syntax_at(at)
        .and_then(|node| {
            node.child_tokens()
                .find(|token| token.kind() == SyntaxKind::SwitchKeyword)
        })
        .map_or(at, |token| token.span())
}

/// Whether an error says that a value does not convert to what it is given
/// to.
const fn is_a_conversion_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::ErrNoImplicitConv
            | ErrorCode::ErrNoImplicitConvCast
            | ErrorCode::ErrConstOutOfRange
            | ErrorCode::ErrLiteralDoubleCast
            | ErrorCode::ErrValueCantBeNull
            | ErrorCode::ErrTypeVarCantBeNull
            | ErrorCode::ErrBadRetType
            | ErrorCode::ErrMethGrpToNonDel
            | ErrorCode::ErrCollectionExpressionTargetTypeNotConstructible
            | ErrorCode::ErrConversionNotTupleCompatible
    )
}
