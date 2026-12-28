//! Operands that have no type of their own: `1 + (flag ? count : id)`, whose
//! branches convert to each other. The operator is picked by what every
//! branch of such an operand converts to (§12.4.5), and says what it is.

use rustlyn_text::TextSpan;

use super::operators::operator_method_name;
use super::own_type::waits_for_a_type;
use super::{BodyBinder, typeless};
use crate::bound::BoundExpression;
use crate::conversions::BinaryOperator;
use crate::corlib::SpecialType;
use crate::symbol::TypeKind;
use crate::types::Type;

/// The types of numbers the language's operators take, the better of two
/// that both take an operand first.
const NUMBERS: [SpecialType; 7] = [
    SpecialType::Int32,
    SpecialType::UInt32,
    SpecialType::Int64,
    SpecialType::UInt64,
    SpecialType::Single,
    SpecialType::Double,
    SpecialType::Decimal,
];

/// The whole numbers among them.
const WHOLE_NUMBERS: usize = 4;

impl BodyBinder<'_> {
    /// The operands of `operator`, of which at least one waits for a type,
    /// each that does as what the operator takes there; `None` where none
    /// takes them.
    pub(super) fn typed_operands(
        &mut self,
        operator: BinaryOperator,
        left: BoundExpression,
        right: BoundExpression,
        span: TextSpan,
    ) -> Option<(BoundExpression, BoundExpression)> {
        // The runtime picks an operator by what the operands are, and is
        // handed none that is nothing.
        if matches!(left.ty, Type::Dynamic) || matches!(right.ty, Type::Dynamic) {
            return None;
        }
        let (first, second) = self.operands_taken(operator, &left, &right, span)?;
        let left = if waits_for_a_type(&left) {
            self.convert(left, &first)
        } else {
            left
        };
        let right = if waits_for_a_type(&right) {
            self.convert(right, &second)
        } else {
            right
        };
        Some((left, right))
    }

    /// The index or the size of an array that waits for a type, as the first
    /// of those it may have that every branch of it converts to (§12.8.12.2).
    pub(super) fn as_array_index(&mut self, index: BoundExpression) -> BoundExpression {
        for number in &NUMBERS[..WHOLE_NUMBERS] {
            let number = self.special(*number);
            if self.reaches_by_branches(&index, &number) {
                return self.convert(index, &number);
            }
        }
        let int = self.special(SpecialType::Int32);
        self.convert(index, &int)
    }

    /// Reports a method named without a call as the index or the size of an
    /// array.
    pub(super) fn check_index(&mut self, index: &BoundExpression) {
        if matches!(
            index.kind,
            crate::bound::BoundExpressionKind::MethodGroup { .. }
        ) {
            let int = self.special(SpecialType::Int32);
            self.check_function(index, &int);
        }
    }

    fn operands_taken(
        &mut self,
        operator: BinaryOperator,
        left: &BoundExpression,
        right: &BoundExpression,
        span: TextSpan,
    ) -> Option<(Type, Type)> {
        // The operators a type declares come first, and only the operand
        // with a type has one to ask.
        for lifted in [false, true] {
            let declared = self.declared_signatures(operator, left, right, lifted, span);
            let mut taken = Vec::new();
            for signature in declared {
                if self.takes(&signature, left, right) && !taken.contains(&signature) {
                    taken.push(signature);
                }
            }
            if !taken.is_empty() {
                return self.better_of(taken);
            }
        }
        self.predefined_signatures(operator, left, right)
            .into_iter()
            .find(|signature| self.takes(signature, left, right))
    }

    fn takes(
        &mut self,
        signature: &(Type, Type),
        left: &BoundExpression,
        right: &BoundExpression,
    ) -> bool {
        self.operand_reaches(left, &signature.0) && self.operand_reaches(right, &signature.1)
    }

    fn operand_reaches(&mut self, operand: &BoundExpression, ty: &Type) -> bool {
        if waits_for_a_type(operand) {
            return self.reaches_by_branches(operand, ty);
        }
        !typeless(operand) && !operand.ty.is_error() && self.branch_reaches(operand, ty)
    }

    /// The one of `signatures` whose operand types each convert to those of
    /// all the others.
    fn better_of(&self, signatures: Vec<(Type, Type)>) -> Option<(Type, Type)> {
        let no_worse = |one: &Type, other: &Type| {
            one == other
                || (self.binder.converts_implicitly(one, other)
                    && !self.binder.converts_implicitly(other, one))
        };
        signatures
            .iter()
            .find(|one| {
                signatures
                    .iter()
                    .all(|other| no_worse(&one.0, &other.0) && no_worse(&one.1, &other.1))
            })
            .cloned()
    }

    /// What the operators declared by the types of the operands take, or
    /// what their lifted forms do.
    fn declared_signatures(
        &self,
        operator: BinaryOperator,
        left: &BoundExpression,
        right: &BoundExpression,
        lifted: bool,
        span: TextSpan,
    ) -> Vec<(Type, Type)> {
        let Some(name) = operator_method_name(operator) else {
            return Vec::new();
        };
        let symbols = self.binder.compilation().symbols();
        let mut signatures = Vec::new();
        for operand in [left, right] {
            let on = self
                .binder
                .nullable_underlying(&operand.ty)
                .unwrap_or_else(|| operand.ty.clone());
            let Some(symbol) = on
                .symbol()
                .filter(|_| !typeless(operand) && self.binder.special_of(&on).is_none())
            else {
                continue;
            };
            for candidate in self.operator_candidates(symbol, name, span) {
                let Some([first, second]) = symbols
                    .get(candidate)
                    .as_method()
                    .and_then(|detail| <[_; 2]>::try_from(&detail.parameters[..]).ok())
                else {
                    continue;
                };
                let taken = |parameter| {
                    let ty = self.member_type(parameter, &on);
                    if lifted && self.wraps_in_nullable(&ty) {
                        self.nullable_of(ty)
                    } else {
                        ty
                    }
                };
                signatures.push((taken(first), taken(second)));
            }
        }
        signatures
    }

    /// What the language's own operators take (§12.10, §12.12), the better
    /// one first; the lifted forms after all the others.
    fn predefined_signatures(
        &self,
        operator: BinaryOperator,
        left: &BoundExpression,
        right: &BoundExpression,
    ) -> Vec<(Type, Type)> {
        use BinaryOperator as Op;
        let symbols = self.binder.compilation().symbols();
        let bare = |operand: &BoundExpression| {
            (!typeless(operand) && !operand.ty.is_error()).then(|| {
                self.binder
                    .nullable_underlying(&operand.ty)
                    .unwrap_or_else(|| operand.ty.clone())
            })
        };
        let (left, right) = (bare(left), bare(right));
        let mut same: Vec<Type> = Vec::new();
        let mut pairs: Vec<(Type, Type)> = Vec::new();
        let int = self.special(SpecialType::Int32);
        let numbers = |count: usize| NUMBERS[..count].iter().map(|ty| self.special(*ty));
        let (whole, equality) = (
            matches!(operator, Op::BitwiseAnd | Op::BitwiseOr | Op::ExclusiveOr),
            matches!(operator, Op::Equality | Op::Inequality),
        );
        if matches!(
            operator,
            Op::LeftShift | Op::RightShift | Op::UnsignedRightShift
        ) {
            let native = left
                .iter()
                .filter(|ty| self.binder.native_int(ty).is_some())
                .cloned();
            pairs.extend(
                native
                    .chain(numbers(WHOLE_NUMBERS))
                    .map(|ty| (ty, int.clone())),
            );
        } else {
            for ty in [&left, &right].into_iter().flatten() {
                let kind = ty
                    .symbol()
                    .and_then(|symbol| symbols.get(symbol).type_kind());
                if self.binder.native_int(ty).is_some() {
                    same.push(ty.clone());
                } else if let Some(underlying) = self.binder.enum_underlying(ty) {
                    // `E + U`, `U + E`, `E - U` and `E - E`; every other
                    // operator is between two of them.
                    if operator != Op::Add {
                        same.push(ty.clone());
                    }
                    if matches!(operator, Op::Add | Op::Subtract) {
                        pairs.push((ty.clone(), underlying.clone()));
                    }
                    if operator == Op::Add {
                        pairs.push((underlying, ty.clone()));
                    }
                } else if kind == Some(TypeKind::Delegate)
                    && (equality || matches!(operator, Op::Add | Op::Subtract))
                {
                    same.push(ty.clone());
                }
            }
            same.extend(numbers(if whole { WHOLE_NUMBERS } else { NUMBERS.len() }));
            if whole || equality {
                same.push(self.special(SpecialType::Boolean));
            }
            let (string, object) = (
                self.special(SpecialType::String),
                self.special(SpecialType::Object),
            );
            if equality || operator == Op::Add {
                same.push(string.clone());
            }
            pairs = same
                .into_iter()
                .map(|ty| (ty.clone(), ty))
                .chain(pairs)
                .collect();
            if operator == Op::Add {
                pairs.push((string.clone(), object.clone()));
                pairs.push((object, string));
            }
        }
        let lifted: Vec<(Type, Type)> = pairs
            .iter()
            .filter(|(first, second)| {
                self.wraps_in_nullable(first) && self.wraps_in_nullable(second)
            })
            .map(|(first, second)| {
                (
                    self.nullable_of(first.clone()),
                    self.nullable_of(second.clone()),
                )
            })
            .collect();
        pairs.extend(lifted);
        pairs
    }
}
