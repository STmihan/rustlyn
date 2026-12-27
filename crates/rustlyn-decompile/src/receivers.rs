//! The copy a compiler makes of a receiver of a type parameter's type.
//!
//! `x.P += f()` finds its receiver once, before `f` runs. Where `x` is of a
//! class that is the object `x` holds then, whatever `f` stores in `x`, and
//! where it is a struct it is `x` itself, to be changed in place. For a `T`
//! that may be either, only the running program knows which:
//!
//! ```text
//! ref T r = ref x;
//! if (default(T) == null) { T copy = r; r = ref copy; }
//! ```
//!
//! No source says it so, `copy` being gone before `r` is. Where nothing sets
//! `x` in the meantime the copy tells nothing, and `r` is `ref x`. Elsewhere
//! it is `T copy = x; ref T r = ref (default(T) == null ? ref copy : ref x);`,
//! a struct copied for nothing being no harm.

use std::collections::{HashMap, HashSet};

use rustlyn_metadata::signature::TypeSig;

use crate::ir::{Cmp, Expr, Stmt, UnOp};
use crate::simplify::{Typer, assignment, first_evaluated, replace_in_stmt_head};

/// A variable or a parameter.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Variable {
    Arg(u16),
    Local(u16),
    Slot(u32),
}

const fn variable_of(expr: &Expr) -> Option<Variable> {
    match expr {
        Expr::Arg(at) => Some(Variable::Arg(*at)),
        Expr::Local(at) => Some(Variable::Local(*at)),
        Expr::Slot(id) => Some(Variable::Slot(*id)),
        _ => None,
    }
}

/// What a body does with its variables.
#[derive(Debug, Default)]
struct Survey {
    /// How many times each is named.
    named: HashMap<Variable, usize>,
    /// How many times each is set by name.
    set: HashMap<Variable, usize>,
    /// Those something else may set: a call given a `ref` to one, a store
    /// through a reference to it.
    exposed: HashSet<Variable>,
}

impl Survey {
    fn of(typer: &Typer<'_, '_>, stmts: &[Stmt]) -> Self {
        let mut survey = Self::default();
        // Addresses taken, and those of them that only make a reference
        // variable or reach a member.
        let mut taken: HashMap<Variable, usize> = HashMap::new();
        let mut harmless: HashMap<Variable, usize> = HashMap::new();
        // The reference variables, with what each is bound to.
        let mut bound: Vec<(Variable, Variable)> = Vec::new();
        let address = |expr: &Expr| match expr {
            Expr::Unary(UnOp::AddressOf, place) => variable_of(place),
            _ => None,
        };
        for stmt in stmts {
            stmt.walk_exprs(&mut |expr| {
                if let Some(variable) = variable_of(expr) {
                    *survey.named.entry(variable).or_default() += 1;
                }
                if let Some(variable) = address(expr) {
                    *taken.entry(variable).or_default() += 1;
                }
                match expr {
                    Expr::Assign(target, value) => {
                        let Some(variable) = variable_of(target) else {
                            return;
                        };
                        if !is_reference(typer, target) {
                            *survey.set.entry(variable).or_default() += 1;
                            // The value there, read through its address.
                            if let Some(place) = address(value) {
                                *harmless.entry(place).or_default() += 1;
                            }
                        } else if !is_reference(typer, value) {
                            survey.exposed.insert(variable);
                        } else if let Some(place) = address(value) {
                            *harmless.entry(place).or_default() += 1;
                            bound.push((variable, place));
                        } else if let Some(other) = variable_of(value) {
                            bound.push((variable, other));
                        }
                    }
                    Expr::Compound(_, target, _) | Expr::Increment { target, .. } => {
                        if let Some(variable) = variable_of(target) {
                            survey.exposed.insert(variable);
                        }
                    }
                    Expr::MaybeNull(receiver)
                    | Expr::Call {
                        receiver: Some(receiver),
                        ..
                    }
                    | Expr::Property {
                        receiver: Some(receiver),
                        ..
                    }
                    | Expr::Indexer { receiver, .. } => {
                        if let Some(place) = address(receiver) {
                            *harmless.entry(place).or_default() += 1;
                        }
                    }
                    _ => {}
                }
            });
        }
        // A parameter of a lambda, or what a `foreach` binds, has its value
        // from there.
        crate::ir::renumber_binders(&mut stmts.to_vec(), &mut |local| {
            *survey.set.entry(Variable::Local(local)).or_default() += 1;
            local
        });
        survey.exposed.extend(
            taken
                .into_iter()
                .filter(|(variable, count)| harmless.get(variable).copied().unwrap_or(0) < *count)
                .map(|(variable, _)| variable),
        );
        loop {
            let before = survey.exposed.len();
            for (reference, place) in &bound {
                if survey.exposed.contains(reference) {
                    survey.exposed.insert(*place);
                }
            }
            if survey.exposed.len() == before {
                return survey;
            }
        }
    }

    fn named(&self, expr: &Expr) -> usize {
        variable_of(expr)
            .and_then(|variable| self.named.get(&variable).copied())
            .unwrap_or(0)
    }

    /// Whether a place keeps the value it has, as far as the statements
    /// before tell what a reference variable is bound to.
    fn is_steady(&self, typer: &Typer<'_, '_>, before: &[Stmt], place: &Expr) -> bool {
        let Some(variable) = variable_of(place) else {
            return false;
        };
        if !is_reference(typer, place) {
            let set = self.set.get(&variable).copied().unwrap_or(0);
            let once = usize::from(!matches!(variable, Variable::Arg(_)));
            return set <= once && !self.exposed.contains(&variable);
        }
        for (at, stmt) in before.iter().enumerate().rev() {
            if let Some((target, value)) = assignment(stmt)
                && target == place
            {
                return referent(typer, value)
                    .is_some_and(|place| self.is_steady(typer, &before[..at], place));
            }
            let mut bound_inside = false;
            stmt.walk_exprs(&mut |expr| {
                bound_inside |= matches!(expr, Expr::Assign(target, _) if target.as_ref() == place);
            });
            if bound_inside {
                return false;
            }
        }
        false
    }
}

/// Whether an expression is a reference: a `ref` variable, or `ref x`.
fn is_reference(typer: &Typer<'_, '_>, expr: &Expr) -> bool {
    matches!(typer.type_of(expr), Some(TypeSig::ByRef(_)))
}

/// What a reference is of: `x` in `ref x`, and a `ref` variable itself.
fn referent<'e>(typer: &Typer<'_, '_>, value: &'e Expr) -> Option<&'e Expr> {
    match value {
        Expr::Unary(UnOp::AddressOf, place) => Some(place),
        other if variable_of(other).is_some() && is_reference(typer, other) => Some(other),
        _ => None,
    }
}

/// Writes the copies of a body as C# can.
pub fn settle_copies(typer: &Typer<'_, '_>, stmts: &mut Vec<Stmt>) {
    if has_copies(typer, stmts) {
        let survey = Survey::of(typer, stmts);
        settle_block(typer, stmts, &survey);
    }
}

fn has_copies(typer: &Typer<'_, '_>, stmts: &[Stmt]) -> bool {
    (0..stmts.len()).any(|at| {
        copy_at(typer, stmts, at).is_some()
            || stmts[at]
                .blocks()
                .iter()
                .any(|block| has_copies(typer, block))
    })
}

fn settle_block(typer: &Typer<'_, '_>, stmts: &mut Vec<Stmt>, survey: &Survey) {
    let mut index = 0;
    while index < stmts.len() {
        if let Some(copy) = copy_at(typer, stmts, index) {
            index = settle(typer, stmts, copy, survey);
            continue;
        }
        for block in stmts[index].blocks_mut() {
            settle_block(typer, block, survey);
        }
        index += 1;
    }
}

/// A receiver copied where it is of a class.
struct Copy {
    /// Where the `if` is.
    at: usize,
    /// `default(T)`.
    tested: Expr,
    /// The variable `default(T)` is in for the test, and where it is set.
    kept: Option<(usize, Expr)>,
    /// Where the reference is made one to the place, when before the `if`
    /// rather than in its `else`.
    bound: Option<usize>,
    copy: Expr,
    reference: Expr,
    place: Expr,
}

/// The copy whose `if` is at an index.
fn copy_at(typer: &Typer<'_, '_>, stmts: &[Stmt], at: usize) -> Option<Copy> {
    let Stmt::If {
        condition:
            Expr::Compare {
                op: Cmp::Eq,
                left,
                right,
                ..
            },
        then,
        otherwise,
    } = &stmts[at]
    else {
        return None;
    };
    let [copying, binding] = then.as_slice() else {
        return None;
    };
    let (copy, read) = assignment(copying)?;
    let (reference, bound) = assignment(binding)?;
    if **right != Expr::Null
        || !matches!(copy, Expr::Local(_) | Expr::Slot(_))
        || !matches!(reference, Expr::Local(_) | Expr::Slot(_))
        || !matches!(bound, Expr::Unary(UnOp::AddressOf, held) if **held == *copy)
    {
        return None;
    }
    // The statements that make ready for the test, whichever comes first.
    let set_before = |variable: &Expr| {
        (at.saturating_sub(2)..at)
            .rev()
            .filter_map(|index| Some((index, assignment(&stmts[index])?)))
            .find(|(_, (target, _))| *target == variable)
            .map(|(index, (_, value))| (index, value))
    };
    let is_default =
        |expr: &Expr| matches!(expr, Expr::Default(TypeSig::Var(_) | TypeSig::MVar(_)));
    let (tested, kept) = if is_default(left) {
        ((**left).clone(), None)
    } else {
        let (index, value) = set_before(left)?;
        if !is_default(value) {
            return None;
        }
        (value.clone(), Some((index, (**left).clone())))
    };
    let (bound, place) = match otherwise.as_slice() {
        [] => {
            let (index, value) = set_before(reference)?;
            // Nothing else is between the two and the `if`.
            if index + 1 + usize::from(kept.as_ref().is_some_and(|(kept, _)| *kept > index)) != at {
                return None;
            }
            (Some(index), referent(typer, value)?)
        }
        [other] => {
            let (target, value) = assignment(other)?;
            if target != reference {
                return None;
            }
            (None, referent(typer, value)?)
        }
        _ => return None,
    };
    // A state machine's field is read through its address.
    let read = match read {
        Expr::Unary(UnOp::Deref | UnOp::AddressOf, inner) => inner.as_ref(),
        other => other,
    };
    if read != place && (read != reference || !place.is_pure()) {
        return None;
    }
    Some(Copy {
        at,
        tested,
        kept,
        bound,
        copy: copy.clone(),
        reference: reference.clone(),
        place: place.clone(),
    })
}

/// Puts what a copy comes to in its place, and says where to go on.
fn settle(typer: &Typer<'_, '_>, stmts: &mut Vec<Stmt>, found: Copy, survey: &Survey) -> usize {
    let Copy {
        at,
        tested,
        kept,
        bound,
        copy,
        mut reference,
        place,
    } = found;
    let steady = survey.is_steady(typer, &stmts[..at], &place);
    let names_in = |part: usize, variable: &Expr| {
        let mut count = 0;
        stmts[part].walk_exprs(&mut |expr| count += usize::from(expr == variable));
        count
    };
    // `default(T)` stays where something else reads the variable it is in.
    let kept = kept
        .filter(|(index, kept)| survey.named(kept) == names_in(*index, kept) + names_in(at, kept))
        .map(|(index, _)| index);
    let mut own = names_in(at, &reference) + bound.map_or(0, |part| names_in(part, &reference));
    let mut end = at + 1;
    // `ref T r2 = ref r`, all there is of `r`.
    if survey.named(&reference) == own + 1
        && let Some((target, value)) = stmts.get(end).and_then(assignment)
        && matches!(target, Expr::Local(_) | Expr::Slot(_))
        && is_reference(typer, target)
        && referent(typer, value) == Some(&reference)
    {
        reference = target.clone();
        own = 1;
        end += 1;
    }
    let place_again = Expr::unary(UnOp::AddressOf, place.clone());
    // The receiver of the one call after: C# makes the copy for it again.
    let called_once = survey.named(&reference) == own + 1
        && stmts.get(end).is_some_and(|next| {
            let mut is_receiver = false;
            next.walk_exprs(&mut |expr| {
                if let Expr::Call {
                    receiver: Some(receiver),
                    ..
                } = expr
                {
                    is_receiver |= **receiver == reference;
                }
            });
            is_receiver && first_evaluated(next, &|expr| *expr == reference)
        });
    let made = if called_once {
        replace_in_stmt_head(&mut stmts[end], &|expr| *expr == reference, &place);
        Vec::new()
    } else if steady {
        vec![Stmt::Expr(Expr::assign(reference, place_again))]
    } else {
        let is_class = Expr::compare(Cmp::Eq, tested, Expr::Null);
        vec![
            Stmt::Expr(Expr::assign(copy.clone(), place)),
            Stmt::Expr(Expr::assign(
                reference,
                Expr::Conditional(
                    Box::new(is_class),
                    Box::new(Expr::unary(UnOp::AddressOf, copy)),
                    Box::new(place_again),
                ),
            )),
        ]
    };
    let mut next = at + made.len();
    stmts.splice(at..end, made);
    let mut parts: Vec<usize> = bound.into_iter().chain(kept).collect();
    parts.sort_unstable();
    for part in parts.into_iter().rev() {
        stmts.remove(part);
        next -= 1;
    }
    next
}
