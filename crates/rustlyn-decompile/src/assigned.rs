//! Which variables C# would call unassigned where they are read.
//!
//! IL zeroes its locals, and the decompiler takes conditions apart, so a
//! variable may be read on a path that never stored into it. C# wants such a
//! variable given a value where it is declared; this finds them by the rules
//! of definite assignment.

use std::collections::{HashMap, HashSet};

use crate::ir::{BinOp, Body, Expr, Stmt, UnOp};

/// A variable of a body: a local or a stack slot.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Place {
    Local(u16),
    Slot(u32),
}

impl Place {
    const fn of(expr: &Expr) -> Option<Self> {
        match expr {
            Expr::Local(at) => Some(Self::Local(*at)),
            Expr::Slot(at) => Some(Self::Slot(*at)),
            _ => None,
        }
    }
}

/// The variables with a value at a point, or nothing where control never
/// gets: every variable counts as assigned there.
type State = Option<HashSet<Place>>;

/// What two paths into a point agree on.
fn join(a: State, b: State) -> State {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) => Some(a.intersection(&b).copied().collect()),
    }
}

/// How often a body with jumps back is gone through before its labels are
/// taken as they are: each round only takes assignments away.
const ROUNDS: usize = 16;

/// The variables read, on some path, before anything is stored in them.
///
/// One nothing is ever stored in is not among them. No C# compiles to it:
/// its value was lost on the way here, and a made-up zero would hide that
/// from whoever compiles the text.
#[must_use]
pub fn read_unassigned(stmts: &[Stmt]) -> HashSet<Place> {
    let mut flow = Flow {
        everywhere: mentions(stmts),
        ..Flow::default()
    };
    for _ in 0..ROUNDS {
        let before = flow.labels.clone();
        flow.found.clear();
        flow.block(stmts, Some(HashSet::new()));
        if flow.labels == before {
            break;
        }
    }
    flow.found.intersection(&flow.stored).copied().collect()
}

/// How many times each variable is named.
fn mentions(stmts: &[Stmt]) -> HashMap<Place, usize> {
    let mut counts = HashMap::new();
    for stmt in stmts {
        stmt.walk_exprs(&mut |e| {
            if let Some(place) = Place::of(e) {
                *counts.entry(place).or_default() += 1;
            }
        });
    }
    counts
}

#[derive(Default)]
struct Flow {
    found: HashSet<Place>,
    /// What anything at all is stored in.
    stored: HashSet<Place>,
    /// The state every jump to a label agrees on.
    labels: HashMap<u32, State>,
    /// Where `break` and `continue` go, innermost last.
    breaks: Vec<State>,
    continues: Vec<State>,
    everywhere: HashMap<Place, usize>,
}

impl Flow {
    fn read(&mut self, place: Place, state: &State) {
        if state.as_ref().is_some_and(|known| !known.contains(&place)) {
            self.found.insert(place);
        }
    }

    fn assign(&mut self, place: Place, state: &mut State) {
        self.stored.insert(place);
        if let Some(known) = state {
            known.insert(place);
        }
    }

    /// The variable whose field, or field of a field, an expression names. A
    /// struct filled in field by field needs no value before.
    fn filled(expr: &Expr) -> Option<Place> {
        match expr {
            Expr::Field {
                receiver: Some(receiver),
                ..
            } => Self::filled(receiver),
            Expr::Unary(UnOp::AddressOf, inner) => Self::filled(inner),
            other => Place::of(other),
        }
    }

    fn expr(&mut self, expr: &Expr, state: &mut State) {
        match expr {
            Expr::Local(_) | Expr::Slot(_) => {
                if let Some(place) = Place::of(expr) {
                    self.read(place, state);
                }
            }
            Expr::Assign(target, value) => {
                let filled = Self::filled(target);
                if filled.is_none() {
                    self.expr(target, state);
                }
                self.expr(value, state);
                if let Some(place) = filled {
                    self.assign(place, state);
                }
            }
            Expr::Call {
                method,
                receiver,
                args,
            } => {
                let mut skipped = false;
                if let Some(receiver) = receiver {
                    skipped = matches!(receiver.as_ref(), Expr::MaybeNull(_));
                    self.expr(receiver, state);
                }
                let mut inner = state.clone();
                let mut given = Vec::new();
                for (at, arg) in args.iter().enumerate() {
                    if method.out_params.get(at) == Some(&true)
                        && let Expr::Unary(UnOp::AddressOf, place) = arg
                        && let Some(place) = Place::of(place)
                    {
                        given.push(place);
                    } else {
                        self.expr(arg, &mut inner);
                    }
                }
                for place in given {
                    self.assign(place, &mut inner);
                }
                // The arguments of `x?.M(…)` may never be worked out.
                if !skipped {
                    *state = inner;
                }
            }
            Expr::Binary(BinOp::LogicalAnd | BinOp::LogicalOr, ..)
            | Expr::Unary(UnOp::Not, _)
            | Expr::IsPattern(..) => {
                let (yes, no) = self.condition(expr, state.clone());
                *state = join(yes, no);
            }
            Expr::Conditional(condition, a, b) => {
                let (mut yes, mut no) = self.condition(condition, state.clone());
                self.expr(a, &mut yes);
                self.expr(b, &mut no);
                *state = join(yes, no);
            }
            Expr::Binary(BinOp::Coalesce, left, right) => {
                self.expr(left, state);
                self.expr(right, &mut state.clone());
            }
            Expr::Lambda { params, body, .. } => {
                let mut inner = state.clone();
                for param in params {
                    self.assign(Place::Local(*param), &mut inner);
                }
                self.nested(|flow| match body.as_ref() {
                    Body::Expr(value) => flow.expr(value, &mut inner.clone()),
                    Body::Block(stmts) => {
                        flow.block(stmts, inner.clone());
                    }
                });
            }
            other => {
                let mut children = Vec::new();
                other.children(&mut children);
                for child in children {
                    self.expr(child, state);
                }
            }
        }
    }

    /// The states after a condition that held, and after one that did not.
    fn condition(&mut self, expr: &Expr, mut state: State) -> (State, State) {
        match expr {
            Expr::Bool(true) => (state, None),
            Expr::Bool(false) => (None, state),
            Expr::Unary(UnOp::Not, inner) => {
                let (yes, no) = self.condition(inner, state);
                (no, yes)
            }
            Expr::Binary(BinOp::LogicalAnd, left, right) => {
                let (yes, no) = self.condition(left, state);
                let (both, only) = self.condition(right, yes);
                (both, join(no, only))
            }
            Expr::Binary(BinOp::LogicalOr, left, right) => {
                let (yes, no) = self.condition(left, state);
                let (other, neither) = self.condition(right, no);
                (join(yes, other), neither)
            }
            Expr::IsPattern(_, inner, target) => {
                self.expr(inner, &mut state);
                let mut matched = state.clone();
                if let Some(place) = Place::of(target) {
                    self.assign(place, &mut matched);
                }
                (matched, state)
            }
            other => {
                self.expr(other, &mut state);
                (state.clone(), state)
            }
        }
    }

    /// Something with jumps of its own.
    fn nested(&mut self, go: impl FnOnce(&mut Self)) {
        let breaks = std::mem::take(&mut self.breaks);
        let continues = std::mem::take(&mut self.continues);
        go(self);
        self.breaks = breaks;
        self.continues = continues;
    }

    /// A loop's body, with the states its `break`s and `continue`s leave in.
    fn looped(&mut self, body: &[Stmt], state: State) -> (State, State) {
        self.breaks.push(None);
        self.continues.push(None);
        let end = self.block(body, state);
        let broken = self.breaks.pop().flatten();
        let continued = self.continues.pop().flatten();
        (join(end, continued), broken)
    }

    fn block(&mut self, stmts: &[Stmt], mut state: State) -> State {
        for stmt in stmts {
            state = self.stmt(stmt, state);
        }
        state
    }

    #[allow(clippy::too_many_lines)]
    fn stmt(&mut self, stmt: &Stmt, mut state: State) -> State {
        match stmt {
            Stmt::Expr(expr) | Stmt::YieldReturn(expr) => {
                self.expr(expr, &mut state);
                state
            }
            Stmt::Declare { local, value } => {
                match value {
                    Some(value) => {
                        self.expr(value, &mut state);
                        self.assign(Place::Local(*local), &mut state);
                    }
                    None => {
                        if let Some(known) = &mut state {
                            known.remove(&Place::Local(*local));
                        }
                    }
                }
                state
            }
            Stmt::Return(value) | Stmt::Throw(value) => {
                if let Some(value) = value {
                    self.expr(value, &mut state);
                }
                None
            }
            Stmt::If {
                condition,
                then,
                otherwise,
            } => {
                let (yes, no) = self.condition(condition, state);
                let then = self.block(then, yes);
                let otherwise = self.block(otherwise, no);
                join(then, otherwise)
            }
            Stmt::While { condition, body } => {
                let (yes, no) = self.condition(condition, state);
                let (_, broken) = self.looped(body, yes);
                join(no, broken)
            }
            Stmt::DoWhile { body, condition } => {
                let (end, broken) = self.looped(body, state);
                let (_, no) = self.condition(condition, end);
                join(no, broken)
            }
            Stmt::For {
                initializer,
                condition,
                step,
                body,
            } => {
                if let Some(initializer) = initializer {
                    state = self.stmt(initializer, state);
                }
                let (yes, no) = self.condition(condition, state);
                let (mut end, broken) = self.looped(body, yes);
                if let Some(step) = step {
                    self.expr(step, &mut end);
                }
                join(no, broken)
            }
            Stmt::ForEach {
                local,
                source,
                body,
            } => {
                self.expr(source, &mut state);
                let mut inner = state.clone();
                self.assign(Place::Local(*local), &mut inner);
                self.looped(body, inner);
                state
            }
            Stmt::Using {
                local,
                resource,
                body,
            } => {
                self.expr(resource, &mut state);
                if let Some(local) = local {
                    self.assign(Place::Local(*local), &mut state);
                }
                self.block(body, state)
            }
            Stmt::Fixed { local, init, body } => {
                self.expr(init, &mut state);
                self.assign(Place::Local(*local), &mut state);
                self.block(body, state)
            }
            Stmt::Lock { target, body } => {
                self.expr(target, &mut state);
                self.block(body, state)
            }
            Stmt::Checked(body) => self.block(body, state),
            Stmt::Switch { value, cases } => {
                self.expr(value, &mut state);
                self.breaks.push(None);
                let mut end = None;
                for case in cases {
                    let left = self.block(&case.body, state.clone());
                    end = join(end, left);
                }
                let broken = self.breaks.pop().flatten();
                let has_default = cases
                    .iter()
                    .any(|case| case.labels.iter().any(Option::is_none));
                let passed = if has_default { None } else { state };
                join(join(end, broken), passed)
            }
            Stmt::Try {
                body,
                catches,
                finally,
            } => {
                let mut end = self.block(body, state.clone());
                for catch in catches {
                    let mut inner = state.clone();
                    if let Some(variable) = catch.variable {
                        self.assign(Place::Local(variable), &mut inner);
                    }
                    if let Some(filter) = &catch.filter {
                        inner = self.condition(filter, inner).0;
                    }
                    let left = self.block(&catch.body, inner);
                    end = join(end, left);
                }
                if let Some(finally) = finally {
                    let after = self.block(finally, state);
                    end = match (end, after) {
                        (Some(end), Some(after)) => Some(end.union(&after).copied().collect()),
                        _ => None,
                    };
                }
                end
            }
            Stmt::Break => {
                if let Some(last) = self.breaks.last_mut() {
                    *last = join(last.take(), state);
                }
                None
            }
            Stmt::Continue => {
                if let Some(last) = self.continues.last_mut() {
                    *last = join(last.take(), state);
                }
                None
            }
            Stmt::Goto(label) => {
                let known = self.labels.remove(label).flatten();
                self.labels.insert(*label, join(known, state));
                None
            }
            Stmt::Label(label) => {
                let known = self.labels.get(label).cloned().flatten();
                join(state, known)
            }
            Stmt::YieldBreak => None,
            Stmt::LocalFunction { params, body, .. } => {
                // What it captures is looked at where it is called, which is
                // not done: only its own variables start out empty.
                let inside = mentions(body);
                let mut known: HashSet<Place> = self
                    .everywhere
                    .iter()
                    .filter(|(place, count)| inside.get(place) != Some(count))
                    .map(|(place, _)| *place)
                    .collect();
                known.extend(params.iter().map(|local| Place::Local(*local)));
                self.nested(|flow| {
                    flow.block(body, Some(known));
                });
                state
            }
            Stmt::Comment(_) | Stmt::EnterTry(_) => state,
        }
    }
}
