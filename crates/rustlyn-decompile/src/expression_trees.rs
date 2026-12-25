//! Expression trees back into the lambdas they describe.
//!
//! A lambda converted to `Expression<TDelegate>` is compiled into calls that
//! build a description of it: `Expression.Parameter` for each parameter, a
//! factory call for each node of the body, and `Expression.Lambda<TDelegate>`
//! around them. Written as those calls the tree is C# still, but not always:
//! no source can name the anonymous type a node is of, nor the class the
//! captured variables live in. This pass reads the calls back into the lambda.
//!
//! Only what the compiler writes is read back. A tree with any other node in
//! it, one made by hand, stays the calls it is.

use std::collections::HashMap;

use rustlyn_metadata::signature::{MethodSig, TypeSig};
use rustlyn_metadata::{Token, table};

use crate::ir::{BinOp, Body, Cmp, Declared, Expr, Stmt, UnOp};
use crate::names::{MethodRef, Resolver};
use crate::simplify::Typer;

const EXPRESSION: &str = "System.Linq.Expressions.Expression";

/// How many lambdas inside lambdas are read back, a round for each.
const ROUNDS: usize = 12;

/// Lambda ids of this pass start here, past those of the closures.
const FIRST_ID: u32 = 1 << 24;

/// The ids of those whose bodies are put aside. The condition of a `when` not
/// folded yet has the highest one there is.
const SET_ASIDE: u32 = 1 << 28;

/// Whether an id is of a lambda read back, its body in place.
fn is_read_back(id: u32) -> bool {
    (FIRST_ID..SET_ASIDE).contains(&id)
}

/// Reads the expression trees of a body back into lambdas. All of it is left
/// as it was when a lambda would end up reading a parameter of another that
/// could not be read.
pub fn fold(typer: &Typer<'_, '_>, stmts: &mut Vec<Stmt>) {
    if !has_trees(typer.ctx.resolver, stmts) {
        return;
    }
    let mut folded = stmts.clone();
    let mut made = Made {
        next_id: FIRST_ID,
        parameters: Vec::new(),
    };
    let mut changed = false;
    for _ in 0..ROUNDS {
        if !fold_block(typer, &mut folded, &HashMap::new(), &mut made) {
            break;
        }
        changed = true;
        let aside = set_aside(&mut folded);
        crate::simplify::simplify(typer, &mut folded);
        put_back(&mut folded, &aside);
    }
    if !changed {
        return;
    }
    if reads_loose_parameter(&folded, &made) {
        if std::env::var_os("RUSTLYN_DECOMPILE_DEBUG").is_some() {
            eprintln!("-- expression trees left: one inside another that is not read");
        }
        return;
    }
    say_types(typer, &mut folded);
    *stmts = folded;
}

/// Puts the bodies of the lambdas read back aside, for the simplifier not to
/// touch: `x == null ? null : x.Name` is another tree than `x?.Name`, which
/// is none at all. What stands in names the variables each reads, by address
/// so that none is taken for the value it holds.
#[must_use]
pub fn set_aside(stmts: &mut [Stmt]) -> Vec<(u32, Body)> {
    let mut aside = Vec::new();
    for stmt in stmts {
        stmt.map_exprs_top_down(&mut |e| {
            if let Expr::Lambda {
                id, params, body, ..
            } = e
                && is_read_back(*id)
            {
                let mut own: Vec<u16> = params.clone();
                let mut read: Vec<Expr> = Vec::new();
                if let Body::Expr(value) = body.as_ref() {
                    value.walk(&mut |inner| match inner {
                        Expr::Lambda { params, .. } => own.extend(params.iter().copied()),
                        Expr::Local(_) | Expr::Slot(_) | Expr::Arg(_) if !read.contains(inner) => {
                            read.push(inner.clone());
                        }
                        _ => {}
                    });
                }
                read.retain(|e| !matches!(e, Expr::Local(local) if own.contains(local)));
                let stand_in = Body::Expr(Box::new(Expr::Tuple(
                    read.into_iter()
                        .map(|e| Expr::unary(UnOp::AddressOf, e))
                        .collect(),
                )));
                let known = std::mem::replace(id, SET_ASIDE + aside.len() as u32);
                aside.push((known, std::mem::replace(body.as_mut(), stand_in)));
            }
        });
    }
    aside
}

/// Puts back what [`set_aside`] took.
pub fn put_back(stmts: &mut [Stmt], aside: &[(u32, Body)]) {
    if aside.is_empty() {
        return;
    }
    for stmt in stmts {
        stmt.map_exprs(&mut |e| {
            if let Expr::Lambda { id, body, .. } = e
                && let Some(at) = id.checked_sub(SET_ASIDE)
                && let Some((known, held)) = aside.get(at as usize)
            {
                **body = held.clone();
                *id = *known;
            }
        });
    }
}

/// Whether a body describes a lambda.
#[must_use]
pub fn has_trees(resolver: Resolver<'_>, stmts: &[Stmt]) -> bool {
    let mut any = false;
    for stmt in stmts {
        stmt.walk_exprs(&mut |e| any |= lambda_call(resolver, e).is_some());
    }
    any
}

/// The arguments of a call of a static method of `Expression`, by its name.
fn factory<'e>(resolver: Resolver<'_>, expr: &'e Expr) -> Option<(&'e MethodRef, &'e [Expr])> {
    let Expr::Call {
        method,
        receiver: None,
        args,
    } = expr
    else {
        return None;
    };
    let TypeSig::Class(token) = &method.declaring else {
        return None;
    };
    (resolver.raw_name(*token).as_deref() == Some(EXPRESSION)).then_some((method, args))
}

/// `Expression.Lambda<TDelegate>(body, new ParameterExpression[] { … })`,
/// or without the type argument, as a lambda of an anonymous delegate is.
fn lambda_call<'e>(resolver: Resolver<'_>, expr: &'e Expr) -> Option<(&'e MethodRef, &'e [Expr])> {
    factory(resolver, expr)
        .filter(|(method, args)| method.name == "Lambda" && args.len() == 2)
        .filter(|(method, _)| method.type_args.len() == 1)
}

/// A parameter: its type and name.
type Parameter = (TypeSig, String);

/// What the pass made so far.
struct Made {
    next_id: u32,
    /// The variable each `ParameterExpression` became, by where it was kept.
    parameters: Vec<(VariableKey, Parameter, u16)>,
}

impl Made {
    /// The variable of a parameter, the same one each time it is asked for:
    /// a lambda inside another may read it before the other is read.
    fn variable(&mut self, typer: &Typer<'_, '_>, key: VariableKey, made: Parameter) -> u16 {
        if let Some((.., local)) = self
            .parameters
            .iter()
            .find(|(place, known, _)| *place == key && *known == made)
        {
            return *local;
        }
        let local = typer.new_local(made.0.clone());
        typer.hints.borrow_mut().insert(local, made.1.clone());
        self.parameters.push((key, made, local));
        local
    }
}

/// The parameter `Expression.Parameter(typeof(T), "x")` describes.
fn parameter(resolver: Resolver<'_>, expr: &Expr) -> Option<Parameter> {
    let (method, args) = factory(resolver, expr)?;
    match (method.name.as_str(), args) {
        ("Parameter", [Expr::TypeOf(ty), Expr::Str(name)]) => Some((ty.clone(), name.clone())),
        _ => None,
    }
}

const fn is_variable(expr: &Expr) -> bool {
    matches!(expr, Expr::Local(_) | Expr::Slot(_))
}

/// Whether a parameter is read by a lambda that was read back and is not its
/// own nor one inside its own: the one it belongs to was not.
fn reads_loose_parameter(stmts: &[Stmt], made: &Made) -> bool {
    fn loose(expr: &Expr, bound: &mut Vec<u16>, made: &Made) -> bool {
        match expr {
            Expr::Lambda { params, body, .. } => {
                let before = bound.len();
                bound.extend(params.iter().copied());
                let found = match body.as_ref() {
                    Body::Expr(value) => loose(value, bound, made),
                    Body::Block(stmts) => reads_loose_parameter(stmts, made),
                };
                bound.truncate(before);
                found
            }
            Expr::Local(local) => {
                !bound.contains(local) && made.parameters.iter().any(|(.., of)| of == local)
            }
            other => {
                let mut children = Vec::new();
                other.children(&mut children);
                children.into_iter().any(|child| loose(child, bound, made))
            }
        }
    }
    // Those inside another are looked at with it.
    let mut inside: Vec<u32> = Vec::new();
    for stmt in stmts {
        stmt.walk_exprs(&mut |e| {
            if let Expr::Lambda { id: outer, .. } = e {
                e.walk(&mut |inner| {
                    if let Expr::Lambda { id, .. } = inner
                        && id != outer
                    {
                        inside.push(*id);
                    }
                });
            }
        });
    }
    let mut found = false;
    for stmt in stmts {
        stmt.walk_exprs(&mut |e| {
            if matches!(e, Expr::Lambda { id, .. } if is_read_back(*id) && !inside.contains(id)) {
                found |= loose(e, &mut Vec::new(), made);
            }
        });
    }
    found
}

/// Folds the lambdas of a block whose parameters are made in it, or in one
/// around it.
fn fold_block(
    typer: &Typer<'_, '_>,
    stmts: &mut Vec<Stmt>,
    outer: &HashMap<VariableKey, u16>,
    made: &mut Made,
) -> bool {
    let resolver = typer.ctx.resolver;
    let mut known = outer.clone();
    // The arrays and methods kept in a variable while a lambda inside was
    // described.
    let mut held: HashMap<VariableKey, Expr> = HashMap::new();
    let mut changed = false;
    for stmt in stmts.iter_mut() {
        if let Stmt::Expr(Expr::Assign(target, value)) = &*stmt
            && let Some(key) = VariableKey::of(target)
            && let Some(parameter) = parameter(resolver, value)
        {
            known.insert(key, made.variable(typer, key, parameter));
            continue;
        }
        for block in stmt.blocks_mut() {
            changed |= fold_block(typer, block, &known, made);
        }
        let mut nested = false;
        own_exprs(stmt, &mut |expr| {
            // Innermost first: one lambda a round for each depth, the outer
            // ones finding those in them already read.
            if let Some(read) = read_lambda(typer, expr, (&known, &held), made) {
                *expr = read;
                nested = true;
            }
        });
        changed |= nested;
        if let Stmt::Expr(Expr::Assign(target, value)) = &*stmt {
            if let Some(key) = VariableKey::of(target) {
                match part_of(value) {
                    Some(part) => held.insert(key, part),
                    None => held.remove(&key),
                };
            } else if let Expr::Index { array, indices } = target.as_ref()
                && let Some(key) = VariableKey::of(array)
                && let Some(Expr::NewArray {
                    items: Some(items), ..
                }) = held.get_mut(&key)
                && let [Expr::Int(at)] = indices.as_slice()
                && let Some(item) = usize::try_from(*at).ok().and_then(|at| items.get_mut(at))
            {
                *item = (**value).clone();
            }
        }
    }
    if changed {
        drop_unread_parts(stmts, &held);
        drop_unread_parameters(resolver, stmts);
    }
    changed
}

/// What a node is given beside other nodes: an array, its items not there yet
/// for `null`s, or a method.
fn part_of(value: &Expr) -> Option<Expr> {
    match value {
        Expr::NewArray { items: Some(_), .. } => Some(value.clone()),
        Expr::NewArray {
            element,
            size,
            items: None,
        } => match size.as_ref() {
            Expr::Int(count) => Some(Expr::NewArray {
                element: element.clone(),
                size: size.clone(),
                items: Some(vec![Expr::Null; usize::try_from(*count).ok()?]),
            }),
            _ => None,
        },
        other => method_info(other).map(|_| other.clone()),
    }
}

/// Removes the variables that held parts of a tree and are read no more, with
/// the stores that filled them.
fn drop_unread_parts(stmts: &mut Vec<Stmt>, held: &HashMap<VariableKey, Expr>) {
    loop {
        let mut reads: HashMap<VariableKey, usize> = HashMap::new();
        for stmt in stmts.iter() {
            stmt.walk_exprs(&mut |e| {
                if let Some(key) = VariableKey::of(e) {
                    *reads.entry(key).or_default() += 1;
                }
            });
        }
        // The variable a statement does nothing but fill.
        let filled = |stmt: &Stmt| match stmt {
            Stmt::Expr(Expr::Assign(target, value)) => match target.as_ref() {
                Expr::Index { array, indices }
                    if indices.iter().all(Expr::is_constant) && !reads_itself(value, array) =>
                {
                    VariableKey::of(array)
                }
                other => VariableKey::of(other).filter(|_| part_of(value).is_some()),
            },
            _ => None,
        };
        for stmt in stmts.iter() {
            if let Some(key) = filled(stmt)
                && let Some(count) = reads.get_mut(&key)
            {
                *count -= 1;
            }
        }
        let before = stmts.len();
        stmts.retain(|stmt| {
            filled(stmt)
                .is_none_or(|key| !held.contains_key(&key) || reads.get(&key).copied() != Some(0))
        });
        if stmts.len() == before {
            return;
        }
    }
}

fn reads_itself(value: &Expr, variable: &Expr) -> bool {
    value.count(&|e| e == variable) > 0
}

/// Rewrites the expressions of a statement that are in no block of it.
fn own_exprs(stmt: &mut Stmt, rewrite: &mut dyn FnMut(&mut Expr)) {
    let blocks: Vec<Vec<Stmt>> = stmt.blocks_mut().into_iter().map(std::mem::take).collect();
    stmt.map_exprs(rewrite);
    for (place, block) in stmt.blocks_mut().into_iter().zip(blocks) {
        *place = block;
    }
}

/// Removes the parameters made for nothing now.
fn drop_unread_parameters(resolver: Resolver<'_>, stmts: &mut Vec<Stmt>) {
    let mut index = 0;
    while index < stmts.len() {
        let unread = match &stmts[index] {
            Stmt::Expr(Expr::Assign(target, value))
                if is_variable(target) && parameter(resolver, value).is_some() =>
            {
                let is_target = |e: &Expr| e == target.as_ref();
                // Up to where the variable is made again.
                let until = stmts[index + 1..]
                    .iter()
                    .position(|stmt| {
                        matches!(stmt, Stmt::Expr(Expr::Assign(other, _)) if other == target)
                    })
                    .map_or(stmts.len(), |at| index + 1 + at);
                stmts[index + 1..until]
                    .iter()
                    .all(|stmt| crate::simplify::count_in_stmt_deep(stmt, &is_target) == 0)
            }
            _ => false,
        };
        if unread {
            stmts.remove(index);
        } else {
            index += 1;
        }
    }
}

/// A variable as a key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum VariableKey {
    Local(u16),
    Slot(u32),
}

impl VariableKey {
    const fn of(expr: &Expr) -> Option<Self> {
        match expr {
            Expr::Local(at) => Some(Self::Local(*at)),
            Expr::Slot(at) => Some(Self::Slot(*at)),
            _ => None,
        }
    }
}

/// The lambda an `Expression.Lambda` call describes, as `Expression<D>`.
fn read_lambda(
    typer: &Typer<'_, '_>,
    expr: &Expr,
    (known, held): (&HashMap<VariableKey, u16>, &HashMap<VariableKey, Expr>),
    made: &mut Made,
) -> Option<Expr> {
    let resolver = typer.ctx.resolver;
    let (method, args) = lambda_call(resolver, expr)?;
    let items = array(&args[1])?;
    let mut params = Vec::with_capacity(items.len());
    for item in items {
        params.push(match VariableKey::of(item) {
            Some(key) => *known.get(&key)?,
            None => {
                let (ty, name) = parameter(resolver, item)?;
                let local = typer.new_local(ty);
                typer.hints.borrow_mut().insert(local, name);
                local
            }
        });
    }
    let Some(body) = (Reader { typer, known, held }).node(&args[0]) else {
        if std::env::var_os("RUSTLYN_DECOMPILE_DEBUG").is_some() {
            eprintln!(
                "-- expression tree left as it is: {}",
                crate::print::stmt_text(typer.ctx, &Stmt::Expr(args[0].clone()))
            );
        }
        return None;
    };
    let id = made.next_id;
    made.next_id += 1;
    let ty = crate::stack::substitute(&method.sig.returns, &method.declaring, &method.type_args);
    Some(Expr::Cast(
        ty,
        Box::new(Expr::Lambda {
            id,
            outs: vec![false; params.len()],
            params,
            declared: Box::new(Declared::default()),
            body: Box::new(Body::Expr(Box::new(body))),
        }),
    ))
}

/// The items of an array made in place.
fn array(expr: &Expr) -> Option<&[Expr]> {
    match expr {
        Expr::NewArray {
            items: Some(items), ..
        } => Some(items),
        Expr::NewArray { size, .. } if matches!(size.as_ref(), Expr::Int(0)) => Some(&[]),
        Expr::Call {
            method,
            receiver: None,
            args,
        } if method.name == "Empty" && args.is_empty() => Some(&[]),
        _ => None,
    }
}

/// The method or constructor a `MethodInfo` argument is of.
fn method_info(expr: &Expr) -> Option<MethodRef> {
    let handle = match expr {
        Expr::Cast(_, inner) | Expr::As(_, inner) => inner.as_ref(),
        other => other,
    };
    match handle {
        Expr::Call { method, args, .. } if method.name == "GetMethodFromHandle" => {
            match args.first()? {
                Expr::FunctionPointer(target) => Some(target.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

struct Reader<'t, 'c, 'a> {
    typer: &'t Typer<'c, 'a>,
    /// The variable of each parameter in sight.
    known: &'t HashMap<VariableKey, u16>,
    /// What the other variables hold of the tree.
    held: &'t HashMap<VariableKey, Expr>,
}

impl Reader<'_, '_, '_> {
    /// An expression, or what the variable it is holds.
    fn part<'e>(&'e self, expr: &'e Expr) -> &'e Expr {
        VariableKey::of(expr)
            .and_then(|key| self.held.get(&key))
            .unwrap_or(expr)
    }

    fn nodes(&self, expr: &Expr) -> Option<Vec<Expr>> {
        array(self.part(expr))?
            .iter()
            .map(|item| self.node(item))
            .collect()
    }

    /// The receiver a node names, `null` for a static member.
    #[allow(clippy::option_option)]
    fn receiver(&self, expr: &Expr) -> Option<Option<Box<Expr>>> {
        match expr {
            Expr::Null => Some(None),
            Expr::Cast(_, inner) if matches!(inner.as_ref(), Expr::Null) => Some(None),
            other => Some(Some(Box::new(self.node(other)?))),
        }
    }

    /// The expression a node describes.
    fn node(&self, expr: &Expr) -> Option<Expr> {
        let read = self.described(expr);
        if read.is_none() && std::env::var_os("RUSTLYN_DECOMPILE_DEBUG").is_some() {
            eprintln!(
                "-- expression node not read: {}",
                crate::print::stmt_text(self.typer.ctx, &Stmt::Expr(expr.clone())).trim_end()
            );
        }
        read
    }

    #[allow(clippy::too_many_lines)]
    fn described(&self, expr: &Expr) -> Option<Expr> {
        // A parameter, this lambda's or one's around it.
        if let Some(key) = VariableKey::of(expr) {
            return self.known.get(&key).map(|local| Expr::Local(*local));
        }
        // A lambda inside, given as the delegate it converts to.
        if let Expr::Cast(_, inner) = expr
            && matches!(inner.as_ref(), Expr::Lambda { id, .. } if is_read_back(*id))
        {
            return Some((**inner).clone());
        }
        let expr = match expr {
            // A node given as the type the factory takes.
            Expr::Cast(_, inner) if factory(self.typer.ctx.resolver, inner).is_some() => inner,
            other => other,
        };
        let (method, args) = factory(self.typer.ctx.resolver, expr)?;
        let name = method.name.as_str();
        if let Some(op) = binary_operator(name) {
            return self.binary(op, args);
        }
        if let Some((op, checked)) = arithmetic_operator(name) {
            let [left, right, rest @ ..] = args else {
                return None;
            };
            if rest.len() > 1 {
                return None;
            }
            let (left, right) = (self.node(left)?, self.node(right)?);
            let whole = if checked {
                // What converts without checking was not written: `n + 1`
                // with `n` an `int?` makes the `1` one too.
                Expr::binary(op, self.implied(&left, &right), self.implied(&right, &left))
            } else {
                // `d * 2` with `d` a `decimal?` makes the `2` a `decimal`
                // and then one that may be missing, a cast each.
                let twice = |side: &Expr| {
                    matches!(side, Expr::Cast(_, inner) if matches!(inner.as_ref(),
                        Expr::Cast(_, literal) if literal.is_constant()))
                };
                let once = |side: &Expr, other: &Expr| match self.implied(side, other) {
                    Expr::Cast(_, literal) if twice(side) => *literal,
                    _ => side.clone(),
                };
                Expr::binary(op, once(&left, &right), once(&right, &left))
            };
            return Some(if checked {
                Expr::Checked(Box::new(whole))
            } else {
                whole
            });
        }
        match (name, args) {
            ("Constant", [value, Expr::TypeOf(ty)]) => self.constant(value, ty),
            // The class the captured variables are in, or `this`.
            ("Constant", [value]) if !value.is_constant() => self.constant(value, &TypeSig::Object),
            ("Field", [receiver, field]) => {
                let Expr::Call {
                    method,
                    args: handle,
                    ..
                } = field
                else {
                    return None;
                };
                let Some(Expr::Field {
                    receiver: None,
                    field,
                }) = handle.first()
                else {
                    return None;
                };
                (method.name == "GetFieldFromHandle").then_some(())?;
                Some(Expr::Field {
                    receiver: self.receiver(receiver)?,
                    field: field.clone(),
                })
            }
            ("Property", [receiver, getter]) => {
                let getter = method_info(self.part(getter))?;
                let property = getter.name.strip_prefix("get_")?.to_string();
                Some(Expr::Property {
                    receiver: self.receiver(receiver)?,
                    ty: Some(crate::stack::substitute(
                        &getter.sig.returns,
                        &getter.declaring,
                        &getter.type_args,
                    )),
                    declaring: getter.declaring,
                    name: property,
                })
            }
            ("Call", [receiver, called, given]) => {
                let called = method_info(self.part(called))?;
                let receiver = self.receiver(receiver)?;
                let args = self.nodes(given)?;
                Some(match receiver {
                    Some(receiver)
                        if called.name == "get_Item"
                        // A string's own, which has another name.
                        || called.name == "get_Chars"
                            && called.declaring == TypeSig::String =>
                    {
                        Expr::Indexer { receiver, args }
                    }
                    receiver => Expr::Call {
                        method: called,
                        receiver,
                        args,
                    },
                })
            }
            ("Convert", [operand, Expr::TypeOf(ty), ..]) => {
                Some(Expr::Cast(ty.clone(), Box::new(self.node(operand)?)))
            }
            ("ConvertChecked", [operand, Expr::TypeOf(ty)]) => {
                Some(Expr::CheckedCast(ty.clone(), Box::new(self.node(operand)?)))
            }
            ("Negate" | "UnaryPlus", [operand, ..]) => {
                let op = if name == "Negate" {
                    UnOp::Neg
                } else {
                    UnOp::Plus
                };
                Some(Expr::unary(op, self.node(operand)?))
            }
            ("NegateChecked", [operand]) => Some(Expr::Checked(Box::new(Expr::unary(
                UnOp::Neg,
                self.node(operand)?,
            )))),
            ("Not", [operand, declared]) => {
                let op = match method_info(self.part(declared))?.name.as_str() {
                    "op_LogicalNot" => UnOp::Not,
                    _ => UnOp::BitNot,
                };
                Some(Expr::unary(op, self.node(operand)?))
            }
            ("Not", [operand]) => {
                let operand = self.node(operand)?;
                let ty = self.typer.type_of(&operand)?;
                let ty = match &ty {
                    TypeSig::Generic { arguments, .. }
                        if self.typer.ctx.resolver.is_nullable(&ty) =>
                    {
                        arguments.first()?.clone()
                    }
                    _ => ty,
                };
                let op = if ty == TypeSig::Boolean {
                    UnOp::Not
                } else {
                    UnOp::BitNot
                };
                Some(Expr::unary(op, operand))
            }
            ("Coalesce", [left, right]) => Some(Expr::binary(
                BinOp::Coalesce,
                self.node(left)?,
                self.node(right)?,
            )),
            ("Condition", [condition, a, b]) => Some(Expr::Conditional(
                Box::new(self.node(condition)?),
                Box::new(self.node(a)?),
                Box::new(self.node(b)?),
            )),
            ("ArrayLength", [operand]) => Some(Expr::Length(Box::new(self.node(operand)?))),
            ("ArrayIndex", [operand, index]) => Some(Expr::Index {
                array: Box::new(self.node(operand)?),
                indices: match array(index) {
                    Some(_) => self.nodes(index)?,
                    None => vec![self.node(index)?],
                },
            }),
            ("TypeIs", [operand, Expr::TypeOf(ty)]) => {
                Some(Expr::Is(ty.clone(), Box::new(self.node(operand)?)))
            }
            ("TypeAs", [operand, Expr::TypeOf(ty)]) => {
                Some(Expr::As(ty.clone(), Box::new(self.node(operand)?)))
            }
            ("New", [Expr::TypeOf(ty)]) => Some(Expr::NewOf(ty.clone())),
            ("New", [constructor, given, ..]) => Some(Expr::New {
                ctor: method_info(self.part(constructor))?,
                args: self.nodes(given)?,
                initializer: Vec::new(),
            }),
            ("New", [constructor]) => Some(Expr::New {
                ctor: method_info(self.part(constructor))?,
                args: Vec::new(),
                initializer: Vec::new(),
            }),
            ("NewArrayInit", [Expr::TypeOf(element), given]) => {
                let items = self.nodes(given)?;
                Some(Expr::NewArray {
                    element: element.clone(),
                    size: Box::new(Expr::Int(items.len() as i64)),
                    items: Some(items),
                })
            }
            ("NewArrayBounds", [Expr::TypeOf(element), sizes]) => {
                let mut sizes = self.nodes(sizes)?;
                Some(Expr::NewArray {
                    element: element.clone(),
                    size: Box::new(if sizes.len() == 1 {
                        sizes.pop()?
                    } else {
                        Expr::Tuple(sizes)
                    }),
                    items: None,
                })
            }
            ("MemberInit", [made, bindings]) => {
                let members = array(self.part(bindings))?
                    .iter()
                    .map(|binding| self.binding(binding))
                    .collect::<Option<Vec<_>>>()?;
                self.initialized(made, members)
            }
            ("ListInit", [made, elements]) => {
                let members = array(self.part(elements))?
                    .iter()
                    .map(|element| {
                        let (method, args) = factory(self.typer.ctx.resolver, element)?;
                        let [adder, given] = args else {
                            return None;
                        };
                        (method.name == "ElementInit" && method_info(adder)?.name == "Add")
                            .then_some(())?;
                        let mut given = self.nodes(given)?;
                        Some((
                            String::new(),
                            if given.len() == 1 {
                                given.pop()?
                            } else {
                                Expr::Tuple(given)
                            },
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?;
                self.initialized(made, members)
            }
            ("Invoke", [called, given]) => {
                let called = self.node(called)?;
                let declaring = self.typer.type_of(&called)?;
                let args = self.nodes(given)?;
                self.typer
                    .ctx
                    .resolver
                    .is_delegate(&declaring)
                    .then_some(())?;
                Some(Expr::Call {
                    method: invoke_of(declaring, args.len()),
                    receiver: Some(Box::new(called)),
                    args,
                })
            }
            // A lambda inside, read already.
            ("Quote", [quoted]) => match quoted {
                Expr::Cast(_, inner) if matches!(inner.as_ref(), Expr::Lambda { .. }) => {
                    Some((**inner).clone())
                }
                _ => None,
            },
            ("Default", [Expr::TypeOf(ty)]) => Some(Expr::Default(ty.clone())),
            _ => None,
        }
    }

    /// An operand without the conversion to the other's type that C# makes
    /// by itself.
    fn implied(&self, side: &Expr, other: &Expr) -> Expr {
        let resolver = self.typer.ctx.resolver;
        let Expr::Cast(to, inner) = side else {
            return side.clone();
        };
        let Some(from) = self.typer.type_of(inner) else {
            return side.clone();
        };
        let bare = |ty: &TypeSig| match ty {
            TypeSig::Generic { arguments, .. } if resolver.is_nullable(ty) => {
                arguments.first().cloned().unwrap_or(TypeSig::Object)
            }
            other => other.clone(),
        };
        let widens =
            bare(&from) == bare(to) || crate::simplify::implicit_numeric(&bare(&from), &bare(to));
        if widens && self.typer.type_of(other).as_ref() == Some(to) {
            (**inner).clone()
        } else {
            side.clone()
        }
    }

    /// A comparison or a logical operator, with whether a lifted one gives a
    /// `null` and the operator's method after the operands.
    fn binary(&self, op: Operator, args: &[Expr]) -> Option<Expr> {
        let [left, right, rest @ ..] = args else {
            return None;
        };
        let (mut left, mut right) = (self.node(left)?, self.node(right)?);
        // A `null` an operator somebody declared is given is of its type, and
        // no test for one.
        if let Some(operator) = rest.last().and_then(|e| method_info(self.part(e))) {
            for side in [&mut left, &mut right] {
                if matches!(side, Expr::Null) {
                    *side = Expr::Cast(operator.declaring.clone(), Box::new(Expr::Null));
                }
            }
        }
        Some(match op {
            Operator::Compare(op) => {
                let float = matches!(
                    self.typer.type_of(&left),
                    Some(TypeSig::Single | TypeSig::Double)
                );
                Expr::Compare {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    float,
                    unordered: false,
                }
            }
            Operator::Binary(op) => Expr::binary(op, left, right),
        })
    }

    /// `new C { A = 1 }`, or `new C { 1, 2 }`.
    fn initialized(&self, made: &Expr, members: Vec<(String, Expr)>) -> Option<Expr> {
        match self.node(made)? {
            Expr::New { ctor, args, .. } => Some(Expr::New {
                ctor,
                args,
                initializer: members,
            }),
            _ => None,
        }
    }

    /// `A = value`, from `Expression.Bind`.
    fn binding(&self, binding: &Expr) -> Option<(String, Expr)> {
        let (method, args) = factory(self.typer.ctx.resolver, binding)?;
        let [member, value] = args else {
            return None;
        };
        (method.name == "Bind").then_some(())?;
        let name = match member {
            Expr::Call { method, args, .. } if method.name == "GetFieldFromHandle" => {
                match args.first()? {
                    Expr::Field { field, .. } => field.name.clone(),
                    _ => return None,
                }
            }
            other => method_info(other)?.name.strip_prefix("set_")?.to_string(),
        };
        Some((name, self.node(value)?))
    }

    /// A literal, `this`, or the instance the captured variables are in.
    fn constant(&self, value: &Expr, ty: &TypeSig) -> Option<Expr> {
        let resolver = self.typer.ctx.resolver;
        let value = match value {
            Expr::Box(_, inner) => inner.as_ref(),
            Expr::Cast(TypeSig::Object, inner) => inner.as_ref(),
            other => other,
        };
        match value {
            Expr::This | Expr::TypeOf(_) => Some(value.clone()),
            Expr::Null => Some(Expr::Null),
            Expr::Local(_) | Expr::Slot(_) => {
                let holder = self.typer.type_of(value)?;
                crate::closures::display_row(resolver, &holder).map(|_| value.clone())
            }
            literal if literal.is_constant() || is_wrapped_constant(literal) => {
                let mut literal = literal.clone();
                crate::fit::fit_value(self.typer, &mut literal, ty);
                if self.typer.type_of(&literal).as_ref() != Some(ty) {
                    literal = Expr::Cast(ty.clone(), Box::new(literal));
                }
                Some(literal)
            }
            // A `decimal`'s literal is text, or its constructor.
            Expr::Raw(_) => Some(value.clone()),
            _ => None,
        }
    }
}

/// `(byte)5`, `(E)3`: a constant made another type's.
fn is_wrapped_constant(expr: &Expr) -> bool {
    match expr {
        Expr::Cast(_, inner) => inner.is_constant() || is_wrapped_constant(inner),
        Expr::Unary(UnOp::Neg, inner) => inner.is_constant(),
        Expr::Default(_) => true,
        _ => false,
    }
}

enum Operator {
    Compare(Cmp),
    Binary(BinOp),
}

fn binary_operator(name: &str) -> Option<Operator> {
    Some(match name {
        "Equal" => Operator::Compare(Cmp::Eq),
        "NotEqual" => Operator::Compare(Cmp::Ne),
        "LessThan" => Operator::Compare(Cmp::Lt),
        "LessThanOrEqual" => Operator::Compare(Cmp::Le),
        "GreaterThan" => Operator::Compare(Cmp::Gt),
        "GreaterThanOrEqual" => Operator::Compare(Cmp::Ge),
        "AndAlso" => Operator::Binary(BinOp::LogicalAnd),
        "OrElse" => Operator::Binary(BinOp::LogicalOr),
        _ => return None,
    })
}

/// The operator of an arithmetic node, and whether it checks for overflow.
fn arithmetic_operator(name: &str) -> Option<(BinOp, bool)> {
    if let Some(unchecked) = name.strip_suffix("Checked") {
        return match unchecked {
            "Add" | "Subtract" | "Multiply" => {
                arithmetic_operator(unchecked).map(|(op, _)| (op, true))
            }
            _ => None,
        };
    }
    let op = match name {
        "Add" => BinOp::Add,
        "Subtract" => BinOp::Sub,
        "Multiply" => BinOp::Mul,
        "Divide" => BinOp::Div,
        "Modulo" => BinOp::Rem,
        "And" => BinOp::And,
        "Or" => BinOp::Or,
        "ExclusiveOr" => BinOp::Xor,
        "LeftShift" => BinOp::Shl,
        "RightShift" => BinOp::Shr,
        _ => return None,
    };
    Some((op, false))
}

/// The `Invoke` of a delegate, as far as calling it says.
fn invoke_of(declaring: TypeSig, count: usize) -> MethodRef {
    MethodRef {
        token: Token::new(table::MEMBER_REF, 0),
        name: "Invoke".into(),
        declaring,
        sig: MethodSig {
            instance: true,
            arity: 0,
            returns: TypeSig::Object,
            returns_required: Vec::new(),
            parameters: vec![TypeSig::Object; count],
            parameters_required: vec![Vec::new(); count],
            sentinel: None,
            returns_modifiers: Vec::new(),
            parameters_modifiers: vec![Vec::new(); count],
        },
        type_args: Vec::new(),
        out_params: Vec::new(),
        param_names: Vec::new(),
        param_defaults: Vec::new(),
        is_extension: false,
        is_virtual: false,
    }
}

/// `(Expression<D>)(x => …)` only where nothing else says the type: not where
/// it goes into a variable or a parameter of it, or is returned as it.
fn say_types(typer: &Typer<'_, '_>, stmts: &mut [Stmt]) {
    let returns = typer.ctx.returns.clone();
    let strip = |expr: &mut Expr, wanted: &TypeSig| {
        if let Expr::Cast(ty, inner) = expr
            && ty == wanted
            && matches!(inner.as_ref(), Expr::Lambda { id, .. } if is_read_back(*id))
        {
            let inner = std::mem::replace(inner.as_mut(), Expr::Null);
            *expr = inner;
        }
    };
    for stmt in stmts.iter_mut() {
        if let Stmt::Return(Some(value)) = stmt {
            strip(value, &returns);
        }
        stmt.map_exprs(&mut |expr| match expr {
            Expr::Assign(target, value) => {
                if let Some(ty) = typer.type_of(target) {
                    strip(value, &ty);
                }
            }
            Expr::Call { method, args, .. }
            | Expr::New {
                ctor: method, args, ..
            } => {
                for (arg, param) in args.iter_mut().zip(&method.sig.parameters) {
                    let param =
                        crate::stack::substitute(param, &method.declaring, &method.type_args);
                    strip(arg, &param);
                }
            }
            _ => {}
        });
        for block in stmt.blocks_mut() {
            say_types(typer, block);
        }
    }
}
