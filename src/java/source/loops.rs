//! Recover ordinary Java loop headers from scheduled initializer/update sites.
//! Bound presentation settles exhaustion guards and post-test spelling.
use super::{Body, LoopHeader, Statement as Source, bind};
use crate::java::syntax::Expr;
use crate::java::{expr::ExprPlanner, source_updates};
use crate::{
    Result,
    classfile::JvmType,
    ir::{BlockId, LocalId, Statement, Terminator, ValueUse},
    structure::{Predicate, RegionId, Stmt},
};

pub(super) type Site = (BlockId, usize);

/// Presentation depends on the completed Java expressions. In particular,
/// substitution can expose the return that supplies an exhaustion continuation.
/// Scheduled update recognition remains in preparation below.
pub(super) fn present_statement(
    mut statement: super::bound::Statement,
    accesses: &std::collections::BTreeMap<LocalId, usize>,
) -> super::bound::Body {
    use super::bound::{LoopHeader, Statement};
    if let Statement::Block {
        label: Some(label),
        body,
    } = &mut statement
    {
        if present_exhaustion(body, label, accesses) {
            return std::mem::take(body);
        }
        terminal_exits(body, label);
        if !super::completion::transfers_to(body, &Some(label.clone()), false, false) {
            return std::mem::take(body);
        }
    }
    let Statement::Loop {
        label,
        mut header,
        mut body,
    } = statement
    else {
        return vec![statement];
    };
    remove_tail_continues(&mut body, &label);
    let mut before = Vec::new();
    let mut outward = Vec::new();
    let unconditional = match &header {
        LoopHeader::While(condition) | LoopHeader::For { condition, .. } => {
            condition.boolean_constant() == Some(true)
        }
        LoopHeader::DoWhile(_) => false,
    };
    let exits = |branch: &[Statement]| match branch {
        [Statement::Return(_)] => true,
        [prefix @ .., Statement::Break(target)] if target.is_none() || target == &label => {
            ![false, true]
                .into_iter()
                .any(|continuing| super::completion::targets_loop(prefix, &label, continuing))
        }
        _ => false,
    };
    if unconditional
        && let Some(Statement::If { yes, no, .. }) = body.first()
        && (no.is_empty() && exits(yes) || yes.is_empty() && exits(no))
        && !super::completion::breaks_loop(&body[1..], &label)
    {
        let Statement::If { condition, yes, no } = body.remove(0) else {
            unreachable!()
        };
        let (condition, mut exit) = if no.is_empty() {
            (condition.negated_test(), yes)
        } else {
            (condition, no)
        };
        if matches!(exit.last(), Some(Statement::Break(_))) {
            exit.pop();
        }
        match &mut header {
            LoopHeader::While(value)
            | LoopHeader::For {
                condition: value, ..
            } => *value = condition,
            _ => unreachable!(),
        }
        outward.extend(exit);
    }
    present_tail_filter(&mut body, &label);
    if let Some(once) = trivial_repetition(&header, accesses)
        && (!once
            || !super::completion::targets_loop(&body, &label, false)
                && !super::completion::targets_loop(&body, &label, true))
    {
        if once {
            before.extend(body);
        }
        if super::completion::can_complete(&before) {
            before.extend(outward);
        }
        return before;
    }
    if let Some((condition, end)) = post_test(&header, &body, &label)
        && !super::completion::targets_loop(&body[..end], &label, true)
    {
        header = LoopHeader::DoWhile(condition);
        body.truncate(end);
    }
    before.push(Statement::Loop {
        label,
        header,
        body,
    });
    before.extend(outward);
    before
}

/// A labeled exit skips the loop's normal-exhaustion continuation. When the
/// last header evaluation remains available, express that distinction directly
/// after the bounded loop instead of moving the continuation inside its body.
fn present_exhaustion(
    body: &mut Body,
    exit: &str,
    accesses: &std::collections::BTreeMap<LocalId, usize>,
) -> bool {
    use super::evaluation::{Effects, effects, repeatable, walk_body};
    let [
        Source::Loop {
            label,
            header,
            body: nested,
        },
        tail @ ..,
    ] = body.as_mut_slice()
    else {
        return false;
    };
    let condition = match header {
        LoopHeader::While(condition) | LoopHeader::For { condition, .. } => condition,
        LoopHeader::DoWhile(_) => return false,
    };
    let exit = Some(exit.to_owned());
    if tail.is_empty()
        || condition.boolean_constant().is_some()
        || !repeatable(condition)
        || super::completion::breaks_loop(nested, label)
        || !super::completion::transfers_to(nested, &exit, false, false)
        || super::completion::transfers_to(tail, &exit, false, false)
    {
        return false;
    }
    let reads = effects(condition).reads;
    let mut changes = Effects::default();
    walk_body(nested, &mut changes);
    if reads.keys().any(|local| changes.writes.contains_key(local))
        // Java cannot infer that a successful rechecked bound means the body
        // ran. Keep the original exit region when a body-defined value escapes;
        // its abrupt exhaustion path can carry the definite-assignment proof.
        || changes.writes.iter().any(|(local, writes)| {
            accesses.get(local).copied().unwrap_or(0)
                != writes + changes.reads.get(local).copied().unwrap_or(0)
        })
        // Header inputs are definitely assigned before the loop. Conditional
        // exhaustion must not replace a new local's definite-assignment proof.
        || tail.iter_mut().flat_map(|statement| super::evaluation::statement_effects(statement).writes.into_keys())
            .any(|local| !reads.contains_key(&local))
    {
        return false;
    }
    let exhausted = condition.clone().negated_test();
    let destination = label.clone().or_else(|| exit.clone());
    if redirect(nested, &exit, &destination, true) {
        *label = destination;
    }
    let tail = body.split_off(1);
    body.push(Source::If {
        condition: exhausted,
        yes: tail,
        no: Vec::new(),
    });
    true
}

/// A region's lexical tail already reaches its exit. After value placement
/// removes an exhaustion store, its terminal loop owns the formerly outer exit.
fn terminal_exits(body: &mut Body, exit: &str) {
    match body.last_mut() {
        Some(Source::Loop { label, body, .. }) => {
            let destination = label.clone().or_else(|| Some(format!("{exit}_loop")));
            if redirect(body, &Some(exit.to_owned()), &destination, true) {
                *label = destination;
            }
        }
        Some(Source::If { yes, no, .. }) => {
            terminal_exits(yes, exit);
            terminal_exits(no, exit);
        }
        _ => (),
    }
}

fn redirect(body: &mut Body, from: &Option<String>, to: &Option<String>, bare: bool) -> bool {
    let mut needs_label = false;
    for statement in body {
        if let Source::Break(target) = statement
            && target == from
        {
            *target = if bare { None } else { to.clone() };
            needs_label |= !bare;
        }
        let bare = bare && !matches!(statement, Source::Loop { .. } | Source::Switch { .. });
        super::evaluation::children(statement, |nested| {
            needs_label |= redirect(nested, from, to, bare)
        });
    }
    needs_label
}

pub(super) fn prepare_body(body: &mut Body, label: &Option<String>) {
    remove_tail_continues(body, label);
    present_tail_filter(body, label);
}

fn continues_here(arm: &[Source], label: &Option<String>) -> bool {
    matches!(arm.last(), Some(Source::Continue(target)) if target.is_none() || target == label)
}

/// Consecutive short alternatives that all finish the iteration share one
/// fallthrough to the loop update. Keep each test in its original position.
pub(super) fn group_loop_cases<'a>(body: &'a mut Body, label: &Option<String>) {
    group_cases(body, label, false);
    let mut pending = vec![body];
    while let Some(parent) = pending.pop() {
        let mut visit = |body: &'a mut Body, shared_scope| {
            // A nested arm can share its explicit exit, but its fallthrough
            // might reach another switch case or more of the enclosing loop.
            if body.len() >= 3 && continues_here(body, label) {
                let exit = body.pop().unwrap();
                group_cases(body, label, shared_scope);
                body.push(exit);
            }
            if !body.is_empty() {
                pending.push(body);
            }
        };
        for statement in parent {
            match statement {
                Source::If { yes, no, .. } => {
                    visit(yes, false);
                    visit(no, false);
                }
                Source::Switch { cases, .. } => {
                    for case in cases {
                        visit(&mut case.body, !case.scoped);
                    }
                }
                _ => (),
            }
        }
    }
}

fn group_cases(body: &mut Body, label: &Option<String>, shared_scope: bool) {
    fn compact(arm: &[Source]) -> bool {
        arm.len() <= 6
            && arm.iter().all(|statement| match statement {
                Source::If { yes, no, .. } => [yes, no].into_iter().all(|part| {
                    short_flat_tail(part) || matches!(part.as_slice(), [Source::Continue(_)])
                }),
                other => matches!(
                    other,
                    Source::Simple(_) | Source::Continue(_) | Source::Return(_) | Source::Throw(_)
                ),
            })
    }
    let case = |statement: &Source| {
        matches!(statement, Source::If { yes, no, .. }
            if no.is_empty() && yes.len() > 1 && continues_here(yes, label) && compact(&yes[..yes.len() - 1]))
    };
    let Some(pair) = body.windows(2).rposition(|pair| {
        case(&pair[0])
            && matches!(&pair[1], Source::If { yes, no, .. } if compact(yes) && compact(no))
    }) else {
        return;
    };
    let end = pair + 1;
    let suffix = &body[end + 1..];
    if !suffix.is_empty() {
        let Source::If { yes, no, .. } = &body[end] else {
            unreachable!()
        };
        if !no.is_empty()
            || !continues_here(yes, label)
            || !(short_flat_tail(suffix) || yes.len() == 1 && compact(suffix))
            // An unbraced case's declarations may be referenced by later cases.
            || shared_scope && suffix.iter().any(Source::is_declaration)
        {
            return;
        }
    }
    let mut start = pair;
    // Legacy javac parses nested else arms recursively.
    while start > 0 && end - start < 127 && case(&body[start - 1]) {
        start -= 1;
    }
    let mut tail = body.split_off(end + 1);
    for arm in body.drain(start..).rev() {
        let Source::If {
            condition,
            mut yes,
            no,
        } = arm
        else {
            unreachable!()
        };
        if continues_here(&yes, label) {
            yes.pop();
        }
        let no = if tail.is_empty() { no } else { tail };
        let (condition, mut yes, no) = alternatives(condition, yes, no);
        present_tail_filter(&mut yes, label);
        tail = vec![Source::If { condition, yes, no }];
    }
    body.extend(tail);
}

/// The loop's lexical tail falls through to precisely the same update/condition
/// as a continue. Keep short, flat alternatives together instead of inventing a
/// skip guard. Large or nested suffixes still benefit from the early continue.
fn present_tail_filter(body: &mut Body, label: &Option<String>) {
    let Some(index) = body.iter().rposition(|statement| {
        matches!(statement, Source::If { yes, no, .. }
            if no.is_empty()
                && continues_here(yes, label)
                && short_flat_tail(&yes[..yes.len() - 1]))
    }) else {
        return;
    };
    let tail = &body[index + 1..];
    if tail.is_empty() || !short_flat_tail(tail) {
        return;
    }
    let tail = body.split_off(index + 1);
    let Source::If {
        condition, mut yes, ..
    } = body.pop().unwrap()
    else {
        unreachable!()
    };
    yes.pop();
    let (condition, yes, no) = alternatives(condition, yes, tail);
    body.push(Source::If { condition, yes, no });
}

fn alternatives(condition: Expr, yes: Body, no: Body) -> (Expr, Body, Body) {
    if yes.is_empty() {
        (condition.negated_test(), no, Vec::new())
    } else {
        (condition, yes, no)
    }
}

fn short_flat_tail(body: &[Source]) -> bool {
    body.len() <= 4
        && body
            .iter()
            .enumerate()
            .all(|(index, statement)| match statement {
                Source::Simple(_) => true,
                Source::Break(_) | Source::Return(_) | Source::Throw(_) => index + 1 == body.len(),
                _ => false,
            })
}

/// Normal completion already takes the owning loop's update/condition edge.
/// Only lexical tails share that edge. A finally may override a pending exit,
/// and nested loops or switch arms have their own fallthrough destinations.
fn remove_tail_continues(body: &mut Body, label: &Option<String>) {
    if continues_here(body, label) {
        body.pop();
    }
    match body.last_mut() {
        Some(Source::If { yes, no, .. }) => {
            remove_tail_continues(yes, label);
            remove_tail_continues(no, label);
        }
        Some(Source::Block { body, .. } | Source::Synchronized { body, .. }) => {
            remove_tail_continues(body, label);
        }
        Some(Source::Try { body, catches, .. }) => {
            remove_tail_continues(body, label);
            for catch in catches {
                remove_tail_continues(&mut catch.body, label);
            }
        }
        _ => (),
    }
}

/// A private int counter is used only by its initializer, guard and update.
/// Four semantic accesses are one initializer write, one guard read, and the
/// update's read/write pair. All body, catch and outward uses are counted too.
fn trivial_repetition(
    header: &super::bound::LoopHeader,
    accesses: &std::collections::BTreeMap<LocalId, usize>,
) -> Option<bool> {
    use super::bound::{AssignmentValue, LoopHeader, Simple};
    use crate::java::syntax::{Expression, Operator};
    let LoopHeader::For {
        initializer: Some(initializer),
        condition,
        update,
    } = header
    else {
        return None;
    };
    let Simple::Assign {
        binding,
        value: AssignmentValue::Value(value),
        ..
    } = initializer.as_ref()
    else {
        return None;
    };
    if binding.ty != JvmType::Int || accesses.get(&binding.local) != Some(&4) {
        return None;
    }
    let start = bound_integer(value)?;
    let Expression::Binary(operator, operands) = &condition.kind else {
        return None;
    };
    if !matches!(operands[0].kind, Expression::Local {id, ..} if id == binding.local) {
        return None;
    }
    let limit = bound_integer(&operands[1])?;
    let Simple::Assign {
        binding: updated,
        value,
        ..
    } = update.as_ref()
    else {
        return None;
    };
    if updated.local != binding.local {
        return None;
    }
    let step = assigned_step(updated, value)?;
    let test = |value| {
        Some(match operator {
            Operator::Equal => value == limit,
            Operator::NotEqual => value != limit,
            Operator::Less => value < limit,
            Operator::LessEqual => value <= limit,
            Operator::Greater => value > limit,
            Operator::GreaterEqual => value >= limit,
            _ => return None,
        })
    };
    let once = test(start)?;
    (!once || !test(start.wrapping_add(step))?).then_some(once)
}

fn assigned_step(
    binding: &super::bound::Binding,
    value: &super::bound::AssignmentValue,
) -> Option<i32> {
    use super::bound::AssignmentValue;
    use crate::java::syntax::Expression;
    Some(match value {
        AssignmentValue::Increment { increment } => {
            if *increment {
                1
            } else {
                -1
            }
        }
        AssignmentValue::Compound { operator, value } => {
            signed_step(*operator, bound_integer(value)?)?
        }
        AssignmentValue::Value(value) => {
            let Expression::Binary(operator, operands) = &value.kind else {
                return None;
            };
            if !matches!(operands[0].kind, Expression::Local {id, ..} if id == binding.local) {
                return None;
            }
            signed_step(*operator, bound_integer(&operands[1])?)?
        }
    })
}

fn signed_step(operator: crate::java::syntax::Operator, value: i32) -> Option<i32> {
    use crate::java::syntax::Operator;
    match operator {
        Operator::Add => Some(value),
        Operator::Subtract => Some(value.wrapping_neg()),
        _ => None,
    }
}

fn bound_integer(value: &crate::java::syntax::Expr) -> Option<i32> {
    (value.source_type() == Some(&JvmType::Int))
        .then(|| {
            value
                .integer_value()
                .and_then(|value| i32::try_from(value).ok())
        })
        .flatten()
}

fn post_test(
    header: &super::bound::LoopHeader,
    body: &[super::bound::Statement],
    label: &Option<String>,
) -> Option<(crate::java::syntax::Expr, usize)> {
    use super::bound::{LoopHeader, Statement};
    if !matches!(header, LoopHeader::While(condition) if condition.boolean_constant() == Some(true))
    {
        return None;
    }
    // The terminal decision owns the repeat/exit choice, whether recovery
    // spelled its repeat as continue or left it as ordinary fallthrough.
    match body {
        [
            ..,
            Statement::If { condition, yes, no },
            Statement::Break(target),
        ] if (target.is_none() || target == label)
            && no.is_empty()
            && matches!(yes.as_slice(), [Statement::Continue(None)]) =>
        {
            Some((condition.clone(), body.len() - 2))
        }
        [.., Statement::If { condition, yes, no }]
            if no.is_empty()
                && matches!(yes.as_slice(), [Statement::Break(target)] if target.is_none() || target == label) =>
        {
            Some((condition.clone().negated_test(), body.len() - 1))
        }
        _ => None,
    }
}

pub(super) struct Parts {
    pub header: LoopHeader,
    pub body_start: usize,
    pub initializer: Option<Site>,
    pub update: Option<Site>,
}

impl Parts {
    pub fn recognize(
        binder: &bind::Binder<'_, '_, '_>,
        region: RegionId,
        header: BlockId,
        body: &[Stmt],
        continuation: Option<BlockId>,
        prior: Option<&Stmt>,
        omitted: Option<Site>,
    ) -> Result<Self> {
        let expr = binder.expr;
        let (mut condition, mut body_start) = guard(expr, body, region)?;
        if !expr.cx.passes().fold_decisions && body_start != 0 {
            let mut runtime_test = false;
            super::evaluation::visit_expression(&mut condition, |value| {
                runtime_test |= super::evaluation::requires_runtime(value)
            });
            if !runtime_test {
                // A Java constant loop condition can make the body or its
                // continuation illegal. Keep the original test as an if/break.
                condition = Expr::boolean(true);
                body_start = 0;
            }
        }
        let Some(step) = source_updates::loop_step(expr, body, header, body_start, continuation)?
        else {
            return Ok(Self {
                header: LoopHeader::While(condition),
                body_start,
                initializer: None,
                update: None,
            });
        };
        let initializer = prior
            .and_then(|prior| prior.scheduled(expr.ir))
            .and_then(|scheduled| {
                let (index, Statement::Assign { local, value }) = scheduled.iter().last()? else {
                    return None;
                };
                let site = (scheduled.block, index);
                if *local != step.local || omitted == Some(site) {
                    return None;
                }
                Some((site, *local, *value))
            });
        let initializer = initializer
            .map(|(site, local, usage)| {
                binder
                    .assign(local, usage, false)
                    .map(|value| (site, value))
            })
            .transpose()?;
        let (initializer_site, initializer) = match initializer {
            Some((site, initializer)) => (Some(site), Some(Box::new(initializer))),
            None => (None, None),
        };
        Ok(Self {
            header: LoopHeader::For {
                initializer,
                condition,
                update: Box::new(
                    binder.scheduled(&expr.ir.blocks[step.block].statements[step.statement])?,
                ),
            },
            body_start,
            initializer: initializer_site,
            update: Some((step.block, step.statement)),
        })
    }
}

fn guard(expr: &ExprPlanner<'_, '_>, body: &[Stmt], region: RegionId) -> Result<(Expr, usize)> {
    if let Some(condition) = updated_guard(expr, body, region) {
        return Ok((condition?, 2));
    }
    let mut index = 0;
    if let Some(Stmt::Basic(block)) = body.first()
        && expr.ir.blocks[*block].statements.is_empty()
    {
        index = 1;
    }
    if let Some(Stmt::If {
        condition,
        then_body,
        else_body,
    }) = body.get(index)
    {
        let exits =
            |branch: &[Stmt]| matches!(branch, [Stmt::Break { target }] if *target == region);
        if exits(then_body) && else_body.is_empty() {
            return Ok((expr.predicate(condition, true, false)?, index + 1));
        }
        if then_body.is_empty() && exits(else_body) {
            return Ok((expr.predicate(condition, false, false)?, index + 1));
        }
    }
    Ok((Expr::boolean(true), 0))
}

/// The condition owns this exact leading assignment. A continue already jumps
/// to it, unlike moving an arbitrary trailing update into a loop header.
fn updated_guard(
    expr: &ExprPlanner<'_, '_>,
    body: &[Stmt],
    region: RegionId,
) -> Option<Result<Expr>> {
    let scheduled = body.first()?.scheduled(expr.ir)?;
    let mut statements = scheduled.iter();
    let (_, Statement::Assign { local, value }) = statements.next()? else {
        return None;
    };
    if statements.next().is_some() {
        return None;
    }
    let (local, value) = (*local, *value);
    let increment = match source_updates::integer_step(expr.ir, local, value)? {
        1 => true,
        -1 => false,
        _ => return None,
    };
    let Stmt::If {
        condition: Predicate::Atom { head, negated },
        then_body,
        else_body,
    } = body.get(1)?
    else {
        return None;
    };
    let exits = |branch: &[Stmt]| matches!(branch, [Stmt::Break { target }] if *target == region);
    let invert = if exits(then_body) && else_body.is_empty() {
        true
    } else if then_body.is_empty() && exits(else_body) {
        false
    } else {
        return None;
    };
    let Terminator::Branch { condition, .. } = &expr.ir.blocks[*head].terminator else {
        return None;
    };
    if expr.ir.values[condition.left].local != Some(local)
        || !matches!(
            crate::java::conversions::source_type(expr.ir, condition.right),
            JvmType::Int | JvmType::Byte | JvmType::Short | JvmType::Char
        )
    {
        return None;
    }
    let op = if invert ^ negated {
        condition.op.inverted()
    } else {
        condition.op
    };
    Some(
        super::value(
            expr,
            ValueUse::Reference(condition.right),
            super::Context::Operand(&JvmType::Int),
            false,
        )
        .map(|right| {
            Expr::binary(
                crate::java::expr::comparison(op),
                Expr::update(
                    Expr::local(local, expr.local_name(local), &expr.ir.locals[local].ty),
                    increment,
                    false,
                ),
                right,
            )
        }),
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/source_loop_controls.rs"]
mod tests;
