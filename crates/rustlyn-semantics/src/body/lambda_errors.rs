//! What is wrong with a call no method takes, where a lambda among its
//! arguments may be the reason: the errors in the lambda's body, or type
//! inference that could not get anything out of it (CS0411).

use rustlyn_diagnostics::ErrorCode;
use rustlyn_text::TextSpan;

use super::{BodyBinder, lambdas::is_lambda};
use crate::binder::Diagnostics;
use crate::bound::{BoundExpression, BoundExpressionKind};
use crate::symbol::SymbolId;
use crate::types::Type;

impl BodyBinder<'_> {
    /// Reports what the lambdas of a call that resolved to nothing make of
    /// it, and says whether anything was.
    ///
    /// Such a lambda is bound with the parameters inference had worked out
    /// when it gave up, as Roslyn binds it for error recovery. An error in
    /// its body is why the call has no answer, and is the one reported; a
    /// body with none left the type arguments unknown.
    ///
    /// `extension` calls hold the receiver as their first argument. A call
    /// inside a lambda that is only being probed says nothing: the lambda is
    /// bound for good once its delegate is known.
    pub(super) fn report_through_lambdas(
        &mut self,
        candidates: &[SymbolId],
        arguments: &[BoundExpression],
        receiver: &Type,
        explicit: &[Type],
        extension: bool,
        at: TextSpan,
    ) -> bool {
        let lambdas: Vec<(usize, TextSpan)> = arguments
            .iter()
            .enumerate()
            .filter_map(|(index, argument)| match argument.kind {
                BoundExpressionKind::UnboundLambda(span) => Some((index, span)),
                _ => None,
            })
            .collect();
        if lambdas.is_empty()
            || self.probing > 0
            || arguments.iter().enumerate().any(|(index, argument)| {
                argument.ty.is_error() && !lambdas.iter().any(|(at, _)| *at == index)
            })
        {
            return false;
        }
        let candidates: Vec<SymbolId> = if extension {
            candidates
                .iter()
                .copied()
                .filter(|candidate| self.extends(*candidate, &arguments[0].ty))
                .collect()
        } else {
            candidates.to_vec()
        };
        if candidates.is_empty() {
            return false;
        }

        // Resolved once more, noting what each lambda is tried with.
        let floor = self.speculation_floor();
        let editor = std::mem::replace(&mut self.recover_lambdas, true);
        let mut tried = arguments.to_vec();
        self.resolve_with_lambdas(&candidates, &mut tried, receiver, explicit, extension);
        self.recover_lambdas = false;
        self.unwind_speculation(floor);

        let mut found: Diagnostics = Diagnostics::new();
        for (_, span) in &lambdas {
            let Some(node) = self.syntax_at(*span).filter(is_lambda) else {
                continue;
            };
            let guess = self.lambda_guesses.get(span).cloned();
            self.bind_lambda_for_recovery(&node);
            found.extend(self.body.diagnostics.drain(floor.2..));
            self.unwind_speculation(floor);
            // The editor binds it once more, to keep.
            if let Some(guess) = guess.filter(|_| editor) {
                self.lambda_guesses.insert(*span, guess);
            }
        }
        self.recover_lambdas = editor;
        if found.iter().any(|(_, diagnostic)| diagnostic.is_error()) {
            self.body.diagnostics.extend(found);
            return true;
        }

        // The first generic method that takes as many arguments, preferring
        // one whose delegates take as many parameters as the lambdas do.
        let symbols = self.binder.compilation().symbols();
        let fitting: Vec<SymbolId> = candidates
            .iter()
            .copied()
            .filter(|candidate| {
                let Some(detail) = symbols.get(*candidate).as_method() else {
                    return false;
                };
                let parameters = detail
                    .parameters
                    .iter()
                    .filter_map(|parameter| symbols.get(*parameter).as_parameter());
                let required = parameters
                    .clone()
                    .filter(|parameter| !parameter.has_default && !parameter.is_params)
                    .count();
                !detail.type_parameters.is_empty()
                    && explicit.is_empty()
                    && arguments.len() >= required
                    && (arguments.len() <= detail.parameters.len()
                        || parameters.clone().any(|parameter| parameter.is_params))
            })
            .collect();
        let takes_them = |candidate: &SymbolId| {
            lambdas.iter().all(|(index, span)| {
                self.delegate_in_place(*candidate, *index, arguments.len(), receiver, explicit)
                    .and_then(|delegate| self.delegate_signature(&delegate))
                    .is_some_and(|(taken, _)| {
                        self.lambda_arity(*span)
                            .is_none_or(|arity| arity == taken.len())
                    })
            })
        };
        let Some(candidate) = fitting
            .iter()
            .find(|candidate| takes_them(candidate))
            .or_else(|| fitting.first())
            .copied()
        else {
            return false;
        };
        let frame = self.substitution_for(candidate, receiver);
        let member =
            crate::checks::member_display(self.binder.compilation(), candidate, &frame, None);
        self.report(ErrorCode::ErrCantInferMethTypeArgs, at, &[&member]);
        true
    }

    /// The same for a call that was given a method with a type argument
    /// nothing says: `One(() => { })` for an `R One<R>(Func<R>)`. What the
    /// resolution bound since `floor` goes with it.
    pub(super) fn report_unsettled(
        &mut self,
        resolved: &super::Resolved,
        arguments: &[BoundExpression],
        receiver: &Type,
        extension: bool,
        floor: (usize, usize, usize, usize, usize),
        at: TextSpan,
    ) -> bool {
        if self.probing > 0 || !resolved.type_arguments.iter().any(Type::is_error) {
            return false;
        }
        // The lambdas as they were given, before a delegate was picked.
        let given: Vec<BoundExpression> = arguments
            .iter()
            .map(|argument| match argument.kind {
                BoundExpressionKind::Lambda(_) => BoundExpression::new(
                    BoundExpressionKind::UnboundLambda(argument.span),
                    Type::Error,
                    argument.span,
                ),
                _ => argument.clone(),
            })
            .collect();
        let before = self.body.diagnostics.len();
        if !self.report_through_lambdas(&[resolved.method], &given, receiver, &[], extension, at) {
            return false;
        }
        let found = self.body.diagnostics.split_off(before);
        self.unwind_speculation(floor);
        self.body.diagnostics.extend(found);
        true
    }

    /// Whether an extension method is one for this receiver, as far as the
    /// receiver alone says.
    pub(super) fn extends(&self, method: SymbolId, receiver: &Type) -> bool {
        let symbols = self.binder.compilation().symbols();
        let Some(detail) = symbols
            .get(method)
            .as_method()
            .filter(|detail| detail.is_extension)
        else {
            return false;
        };
        let Some(first) = detail.parameters.first() else {
            return false;
        };
        let wanted = self.binder.type_of(*first, &mut Diagnostics::new());
        let wanted = wanted.value();
        let mut inferred = std::collections::HashMap::new();
        self.infer_into(wanted, receiver, &detail.type_parameters, &mut inferred);
        let wanted = wanted.substitute(&inferred);
        self.binder.converts_implicitly(receiver, &wanted)
            && self.receiver_converts(receiver, &wanted)
    }
}
