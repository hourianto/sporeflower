//! Form compact choices from complete bound expressions.
use super::{bound, evaluation};
use crate::java::syntax::{Expr, Expression as BoundExpression, Operator, Prefix};
const MAX_CHOICE_DEPTH: usize = 3;
const MAX_STATEMENT_CHOICE_NODES: usize = 24;

/// Present a complete storage decision as an initializer and guarded overrides.
/// Only local, nonthrowing defaults move; exceptional observers keep the old
/// store timing whenever evaluating the decision can fail.
pub(super) fn place_defaults(
    body: &mut bound::Body,
    result: &bound::ValueType,
    observed: &dyn Fn(crate::ir::LocalId) -> bool,
) -> bool {
    let mut output = Vec::new();
    let mut changed = false;
    // Hoisting ahead of a sole nested decision would split an else-if ladder.
    let sole_statement = body.len() == 1;
    for mut statement in std::mem::take(body) {
        if let bound::Statement::Block {
            label: Some(label),
            body,
        } = &mut statement
        {
            changed |= place_exit_default(body, label, observed);
        }
        if !sole_statement
            && let bound::Statement::If { condition, yes, no } = &mut statement
            && place_branch_defaults(condition, yes, no, observed, &mut output)
        {
            changed = true;
            if yes.is_empty() && !no.is_empty() {
                *condition = condition.clone().negated_test();
                std::mem::swap(yes, no);
            }
        }
        let candidate = owns_ladder(&statement, result)
            .then(|| ladder_default(&statement))
            .flatten();
        if candidate.is_none() && !matches!(statement, bound::Statement::Try { .. }) {
            output.push(statement);
            continue;
        }
        let summary = evaluation::statement_effects(&mut statement);
        if let Some((local, value)) = candidate
            // Pruning uses a partial equivalence test, not general expression
            // equality. Select only defaults that it can recognize again.
            && super::normalize::same_value(&value, &value)
            && !summary.reads.contains_key(&local)
            && (!summary.throws || !observed(local))
            && let Some(writes) = assignment_tree(&statement, local)
            && summary.writes.get(&local) == Some(&writes)
            && evaluation::effects(&mut value.clone()).discardable()
            && evaluation::effects(&mut value.clone()).commutes(&summary)
        {
            let mut initializer = None;
            prune_default(&mut statement, local, &value, &mut initializer);
            output.push(initializer.expect("selected default belongs to the assignment tree"));
            changed = true;
        } else if let bound::Statement::Try {
            body,
            catches,
            cleanup,
        } = &mut statement
            && cleanup.is_none()
            && catches.len() == 1
            && catches[0].catch_type == "java/lang/Throwable"
            && let [bound::Statement::Simple(bound::Simple::Assign { binding, .. })] =
                body.as_slice()
            && let [
                bound::Statement::Simple(bound::Simple::Assign {
                    binding: fallback,
                    value: bound::AssignmentValue::Value(value),
                    ..
                }),
            ] = catches[0].body.as_slice()
            && binding.local == fallback.local
            && !summary.reads.contains_key(&binding.local)
            && summary.writes.get(&binding.local) == Some(&2)
            && evaluation::effects(&mut value.clone()).discardable()
            && evaluation::effects(&mut value.clone()).commutes(&summary)
        {
            // The sole store commits only after its RHS succeeds. Every failure
            // reaches this catch before anything else can observe the local.
            output.push(catches[0].body.pop().unwrap());
            changed = true;
        }
        output.push(statement);
    }
    *body = output;
    changed
}

/// A default belongs before a decision when every override immediately leaves
/// that decision and the old destination is never observed while deciding.
/// Keep placement inside its guarding branch, whose condition may read the old
/// value, and preserve exceptional observers just as for assignment ladders.
fn place_exit_default(
    body: &mut bound::Body,
    exit: &str,
    observed: &dyn Fn(crate::ir::LocalId) -> bool,
) -> bool {
    let mut changed = false;
    if let Some(bound::Statement::If { yes, no, .. }) = body.last_mut() {
        changed |= place_exit_default(yes, exit, observed);
        changed |= place_exit_default(no, exit, observed);
    }
    let Some((last, prefix)) = body.split_last_mut() else {
        return changed;
    };
    let bound::Statement::Simple(bound::Simple::Assign {
        binding,
        value: bound::AssignmentValue::Value(value),
        declaration: false,
    }) = last
    else {
        return changed;
    };
    let local = binding.local;
    let moving = evaluation::effects(value);
    let mut crossed = evaluation::Effects::default();
    evaluation::walk_body(prefix, &mut crossed);
    if prefix.is_empty()
        || crossed.reads.contains_key(&local)
        || crossed.throws && observed(local)
        || !moving.discardable()
        || !moving.commutes(&crossed)
        || !closed_overrides(prefix, local, exit, &[])
            .is_some_and(|writes| writes != 0 && crossed.writes.get(&local) == Some(&writes))
    {
        return changed;
    }
    let default = body.pop().unwrap();
    body.insert(0, default);
    true
}

fn closed_overrides(
    body: &[bound::Statement],
    local: crate::ir::LocalId,
    exit: &str,
    owners: &[(Option<String>, bool)],
) -> Option<usize> {
    use bound::{Simple, Statement};
    let mut writes = 0;
    let mut index = 0;
    while index < body.len() {
        let statement = &body[index];
        if matches!(statement, Statement::Simple(Simple::Assign { binding, .. }) if binding.local == local)
            && matches!(body.get(index + 1), Some(Statement::Break(Some(target))) if target == exit)
        {
            writes += 1;
            index += 2;
            continue;
        }
        match statement {
            Statement::Break(target) if !owners.iter().any(|(owner, _)| owner == target) => {
                return None;
            }
            Statement::Continue(target)
                if !owners
                    .iter()
                    .any(|(owner, looping)| *looping && owner == target) =>
            {
                return None;
            }
            Statement::If { yes, no, .. } => {
                writes += closed_overrides(yes, local, exit, owners)?;
                writes += closed_overrides(no, local, exit, owners)?;
            }
            Statement::Loop { label, body, .. } | Statement::Block { label, body } => {
                let mut nested = owners.to_vec();
                let looping = matches!(statement, Statement::Loop { .. });
                nested.extend(label.clone().map(|label| (Some(label), looping)));
                if looping {
                    nested.push((None, true));
                }
                writes += closed_overrides(body, local, exit, &nested)?;
            }
            Statement::Switch { label, cases, .. } => {
                let mut nested = owners.to_vec();
                nested.extend([(label.clone(), false), (None, false)]);
                for case in cases {
                    writes += closed_overrides(&case.body, local, exit, &nested)?;
                }
            }
            Statement::Try { .. } | Statement::Synchronized { .. } => return None,
            _ => (),
        }
        index += 1;
    }
    Some(writes)
}

fn local_assignment(statement: &bound::Statement) -> Option<(crate::ir::LocalId, &Expr)> {
    match statement {
        bound::Statement::Simple(bound::Simple::Assign {
            binding,
            value: bound::AssignmentValue::Value(value),
            declaration: false,
        }) => Some((binding.local, value)),
        _ => None,
    }
}

fn assignment_tree(statement: &bound::Statement, local: crate::ir::LocalId) -> Option<usize> {
    match statement {
        bound::Statement::If { yes, no, .. } if yes.len() == 1 && no.len() == 1 => {
            Some(assignment_tree(&yes[0], local)? + assignment_tree(&no[0], local)?)
        }
        _ => (local_assignment(statement)?.0 == local).then_some(1),
    }
}

/// A speculative initializer should be a value already at hand. Arithmetic
/// and other computations belong to the path that originally evaluated them.
fn plain_default(statement: &bound::Statement) -> bool {
    local_assignment(statement).is_some_and(|(_, value)| {
        value.integer_value().is_some()
            || matches!(
                value.kind,
                BoundExpression::Atom(_)
                    | BoundExpression::Local { .. }
                    | BoundExpression::Null
                    | BoundExpression::Boolean(_)
            )
    })
}

/// Move shared leading stores in order. Move a whole remaining default arm
/// only when its stores are available across the guard and each destination
/// is definitely overwritten before the other path can observe the old value.
fn place_branch_defaults(
    condition: &mut Expr,
    yes: &mut bound::Body,
    no: &mut bound::Body,
    observed: &dyn Fn(crate::ir::LocalId) -> bool,
    output: &mut bound::Body,
) -> bool {
    if yes.is_empty() || no.is_empty() {
        return false;
    }
    let guard = std::cell::LazyCell::new(|| evaluation::effects(condition));
    let movable = |local, value: &Expr| {
        let moving = evaluation::effects(&mut value.clone());
        !guard.reads.contains_key(&local)
            && !guard.writes.contains_key(&local)
            && !(guard.throws && observed(local))
            && moving.discardable()
            && moving.commutes(&guard)
    };
    let common = yes
        .iter()
        .zip(&*no)
        .take_while(|(a, b)| {
            local_assignment(a).zip(local_assignment(b)).is_some_and(
                |((id, value), (other, rhs))| {
                    id == other && super::normalize::same_value(value, rhs) && movable(id, value)
                },
            )
        })
        .count();
    output.extend(yes.drain(..common));
    no.drain(..common);

    let defaults = |arm: &bound::Body, other: &bound::Body| {
        !arm.is_empty()
            && other.len() > 1
            && arm.len() <= other.len()
            && arm.iter().all(plain_default)
    };
    let taken = match (defaults(yes, no), defaults(no, yes)) {
        (true, false) => (yes, no),
        (false, true) => (no, yes),
        _ => return common != 0,
    };
    let (arm, other) = taken;
    let mut crossed = evaluation::Effects::default();
    let mut items = other.iter_mut().enumerate();
    let mut redundant = Vec::new();
    for assignment in arm.iter() {
        let (local, value) = local_assignment(assignment).unwrap();
        if !movable(local, value) {
            return common != 0;
        }
        loop {
            let Some((index, item)) = items.next() else {
                return common != 0;
            };
            let write = local_assignment(item);
            let overwrite = write.is_some_and(|(id, _)| id == local);
            // Keep authored groups with different write order in their arms.
            if arm.len() > 1 && !overwrite {
                return common != 0;
            }
            if overwrite
                && write.is_some_and(|(_, rhs)| super::normalize::same_value(value, rhs))
                && !crossed.writes.contains_key(&local)
                && evaluation::effects(&mut value.clone()).commutes(&crossed)
            {
                redundant.push(index);
            }
            let bound::Statement::Simple(simple) = item else {
                return common != 0;
            };
            evaluation::simple(simple, &mut crossed);
            if crossed.reads.contains_key(&local) || crossed.throws && observed(local) {
                return common != 0;
            }
            if overwrite {
                break;
            }
        }
    }
    output.append(arm);
    for index in redundant.into_iter().rev() {
        other.remove(index);
    }
    true
}

fn ladder_default(statement: &bound::Statement) -> Option<(crate::ir::LocalId, Expr)> {
    match statement {
        bound::Statement::If { condition, yes, no } if yes.len() == 1 && no.len() == 1 => {
            // In the final diamond, a negated test normally selects the default:
            // `if (!enabled) default; else override` becomes a positive guard.
            let branch = if matches!(condition.kind, BoundExpression::Prefix(Prefix::Not, _))
                && matches!(yes[0], bound::Statement::Simple(_))
            {
                &yes[0]
            } else {
                &no[0]
            };
            ladder_default(branch)
        }
        _ => local_assignment(statement).map(|(local, value)| (local, value.clone())),
    }
}

fn prune_default(
    statement: &mut bound::Statement,
    local: crate::ir::LocalId,
    value: &Expr,
    initializer: &mut Option<bound::Statement>,
) {
    let bound::Statement::If { condition, yes, no } = statement else {
        return;
    };
    for body in [&mut *yes, &mut *no] {
        if matches!(body.as_slice(), [bound::Statement::Simple(bound::Simple::Assign {
            binding, value: bound::AssignmentValue::Value(other), ..
        })] if binding.local == local && super::normalize::same_value(value, other))
        {
            let assignment = body.pop();
            if initializer.is_none() {
                *initializer = assignment;
            }
        } else {
            for child in &mut *body {
                prune_default(child, local, value, initializer);
            }
            body.retain_mut(|child| match child {
                bound::Statement::If { condition, yes, no } => {
                    !yes.is_empty()
                        || !no.is_empty()
                        || !evaluation::effects(condition).discardable()
                }
                _ => true,
            });
        }
    }
    if yes.is_empty() && !no.is_empty() {
        *condition = condition.clone().negated_test();
        std::mem::swap(yes, no);
    }
}

/// Inspect the complete tree before its children choose their presentation.
/// Storage and return decisions retain their ladder; a single diamond remains
/// an expression. Stack-join assignments can still form nested expressions.
pub(super) fn owns_ladder(statement: &bound::Statement, result: &bound::ValueType) -> bool {
    if !matches!(statement, bound::Statement::If { yes, no, .. } if yes.len() == 1 && no.len() == 1)
    {
        return false;
    }
    let mut pending = vec![statement];
    let mut destination = None;
    let mut decisions = 0;
    let mut storage = false;
    let mut boolean = result.ty == crate::classfile::JvmType::Boolean;
    while let Some(statement) = pending.pop() {
        let target = match statement {
            bound::Statement::If { yes, no, .. } if yes.len() == 1 && no.len() == 1 => {
                decisions += 1;
                pending.extend([&yes[0], &no[0]]);
                continue;
            }
            bound::Statement::Simple(bound::Simple::Assign { binding, .. }) => {
                storage |= binding.storage;
                boolean = binding.ty == crate::classfile::JvmType::Boolean;
                Some(binding.local)
            }
            bound::Statement::Return(Some(_)) => None,
            _ => return false,
        };
        if destination.is_some_and(|previous| previous != target) {
            return false;
        }
        destination = Some(target);
    }
    destination.is_some()
        && !boolean
        && decisions
            > if storage || destination == Some(None) {
                1
            } else {
                MAX_CHOICE_DEPTH
            }
}

pub(super) fn append_bound(
    body: &mut bound::Body,
    statement: bound::Statement,
    result: &bound::ValueType,
    preserve: bool,
) {
    let mut statement = match statement {
        bound::Statement::If {
            condition,
            mut yes,
            no,
        } if !preserve && yes.len() == 1 && no.len() == 1 => {
            let candidate = match (&yes[0], &no[0]) {
                (bound::Statement::Return(Some(a)), bound::Statement::Return(Some(b))) => {
                    choose_return(&condition, a, b, result)
                }
                (
                    bound::Statement::Simple(bound::Simple::Assign {
                        binding: a,
                        value: av,
                        declaration: false,
                    }),
                    bound::Statement::Simple(bound::Simple::Assign {
                        binding: b,
                        value: bv,
                        declaration: false,
                    }),
                ) if a.local == b.local => choose(
                    &condition,
                    &a.assigned_value(av),
                    &b.assigned_value(bv),
                    &a.value_type(),
                ),
                (
                    bound::Statement::Simple(bound::Simple::Expression(a)),
                    bound::Statement::Simple(bound::Simple::Expression(b)),
                ) => project_store(&condition, a, b),
                _ => None,
            };
            if let Some(value) = candidate {
                match yes.pop().unwrap() {
                    bound::Statement::Return(_) => bound::Statement::Return(Some(value)),
                    bound::Statement::Simple(bound::Simple::Assign { binding, .. }) => {
                        bound::Statement::Simple(bound::Simple::Assign {
                            binding,
                            value: bound::AssignmentValue::Value(value),
                            declaration: false,
                        })
                    }
                    bound::Statement::Simple(bound::Simple::Expression(_)) => {
                        bound::Statement::Simple(bound::Simple::Expression(value))
                    }
                    _ => unreachable!(),
                }
            } else {
                bound::Statement::If { condition, yes, no }
            }
        }
        statement => statement,
    };
    if let bound::Statement::Simple(bound::Simple::Expression(outer)) = &mut statement
        && let Some(bound::Statement::Simple(bound::Simple::Expression(inner))) = body.last()
        && let Some(chain) = chain_stores(inner, outer)
    {
        *outer = chain;
        body.pop();
    }
    if let bound::Statement::If { condition, yes, no } = &mut statement
        && !yes.is_empty()
        && !no.is_empty()
        && !matches!(no.as_slice(), [bound::Statement::If { .. }])
        && prefer_inverse(condition)
    {
        let original = std::mem::replace(condition, Expr::boolean(false));
        *condition = original.negated_test();
        std::mem::swap(yes, no);
    }
    if let bound::Statement::Return(Some(value)) = statement {
        if let Some(bound::Statement::Block {
            label: Some(label),
            body,
        }) = body.last_mut()
            && evaluation::effects(&mut value.clone()).discardable()
            && evaluation::effects(&mut value.clone()).reads.is_empty()
        {
            constant_exit(body, label, &value);
        }
        // Consider the entire adjacent sequence, never an arbitrary short tail
        // of a large lookup. The final expression shares the inliner's budget.
        let guards: Vec<_> = body.iter().rev().map_while(return_guard).collect();
        if guards.is_empty()
            || preserve
            || guards.len() > 1 && result.ty != crate::classfile::JvmType::Boolean
        {
            body.push(bound::Statement::Return(Some(value)));
            return;
        }
        let mut candidate = value.clone();
        let mut fits = true;
        for (condition, yes) in &guards {
            if let Some(value) = choose_return(condition, yes, &candidate, result) {
                candidate = value;
            } else {
                fits = false;
                break;
            }
        }
        if fits {
            body.truncate(body.len() - guards.len());
            body.push(bound::Statement::Return(Some(candidate)));
        } else {
            body.push(bound::Statement::Return(Some(value)));
        }
    } else {
        body.push(statement);
    }
}

/// A constant return can be evaluated before cleanup without changing its
/// result or throwing. Cleanup still runs and may override the pending exit.
fn constant_exit(body: &mut bound::Body, label: &str, value: &Expr) {
    for statement in body {
        if matches!(statement, bound::Statement::Break(Some(target)) if target == label) {
            *statement = bound::Statement::Return(Some(value.clone()));
        }
        evaluation::children(statement, |body| constant_exit(body, label, value));
    }
}

fn return_guard(statement: &bound::Statement) -> Option<(&Expr, &Expr)> {
    if let bound::Statement::If { condition, yes, no } = statement
        && no.is_empty()
        && let [bound::Statement::Return(Some(value))] = yes.as_slice()
    {
        Some((condition, value))
    } else {
        None
    }
}

fn choose_return(
    condition: &Expr,
    yes: &Expr,
    no: &Expr,
    result: &bound::ValueType,
) -> Option<Expr> {
    // Do not grow statement returns into nested numeric/reference choices.
    // Existing stack-join ternaries, including nested ones, are untouched.
    if result.ty != crate::classfile::JvmType::Boolean && (is_choice(yes) || is_choice(no)) {
        return None;
    }
    let mut value = choose(condition, yes, no, result)?;
    // Separate returns already have a readable statement form. Folding them
    // should make a compact choice, not combine two substantial call trees.
    // Stack-join assignments still use the larger expression budget below.
    if result.ty != crate::classfile::JvmType::Boolean
        && evaluation::cost(&mut value).nodes > MAX_STATEMENT_CHOICE_NODES
    {
        return None;
    }
    Some(value)
}

/// Complementary boolean arms materialize the truth of the test, including
/// when the input boolean slot may contain a noncanonical value.
fn projection(condition: &Expr, yes: &Expr, no: &Expr) -> Option<Expr> {
    let yes = yes.boolean_constant()?;
    (yes != no.boolean_constant()?).then(|| {
        if yes {
            condition.clone()
        } else {
            condition.clone().negated_test()
        }
        .truth_value()
    })
}

// In a simple Java assignment the address is computed before the RHS, but
// the store (including any null or bounds failure) still comes after it.
fn can_move_address(target: &Expr, across: &Expr) -> bool {
    let address = evaluation::address_effects(&mut target.clone());
    address.discardable() && address.commutes(&evaluation::effects(&mut across.clone()))
}

fn chain_stores(inner: &Expr, outer: &Expr) -> Option<Expr> {
    let [target, value] = outer.plain_assignment()?;
    let mut previous = inner.plain_assignment()?;
    // Keep chains short. A repeated literal is useful for array fills, but
    // independent field defaults are clearer on their own lines.
    if let Some(first) = previous[1].plain_assignment() {
        previous = first;
    }
    match &value.kind {
        BoundExpression::Local { .. } => {}
        BoundExpression::Integer { .. } | BoundExpression::Boolean(_) | BoundExpression::Null
            if matches!(target.kind, BoundExpression::Index(_))
                && matches!(previous[0].kind, BoundExpression::Index(_)) => {}
        _ => return None,
    }
    if value != &previous[1]
        || target.source_type()? != inner.source_type()?
        || inner.facts.details.is_some()
        || outer.facts.details.is_some()
        || !can_move_address(target, inner)
    {
        return None;
    }
    let mut chain = Expr::assignment(target.clone(), inner.clone(), None);
    (evaluation::cost(&mut chain).nodes <= MAX_STATEMENT_CHOICE_NODES).then_some(chain)
}

fn project_store(condition: &Expr, yes: &Expr, no: &Expr) -> Option<Expr> {
    let (a, b) = (yes.plain_assignment()?, no.plain_assignment()?);
    if a[0] != b[0] || yes.facts != no.facts {
        return None;
    }
    let rhs = if let Some(value) = projection(condition, &a[1], &b[1]) {
        value
    } else {
        // Keep both assignment conversions intact. Different operand types
        // could trigger numeric promotion or require a new reference cast.
        let ty = a[0].source_type()?;
        if a[1].source_type() != Some(ty)
            || b[1].source_type() != Some(ty)
            || [condition, &a[1], &b[1]]
                .into_iter()
                .any(|value| evaluation::expression_mutates(&mut value.clone()))
        {
            return None;
        }
        let mut value = Expr::conditional(condition.clone(), a[1].clone(), b[1].clone());
        let cost = evaluation::cost(&mut value);
        if cost.nodes > MAX_STATEMENT_CHOICE_NODES || cost.conditional_depth > 2 {
            return None;
        }
        value
    };
    if !can_move_address(&a[0], condition) {
        return None;
    }
    Some(Expr {
        facts: yes.facts.clone(),
        ..Expr::assignment(a[0].clone(), rhs, None)
    })
}

fn choose(condition: &Expr, yes: &Expr, no: &Expr, result: &bound::ValueType) -> Option<Expr> {
    if result.ty == crate::classfile::JvmType::Boolean
        && let Some(value) = projection(condition, yes, no)
    {
        return Some(value);
    }
    let logical = result.ty == crate::classfile::JvmType::Boolean
        && (yes.boolean_constant().is_some() && no.canonical_boolean()
            || no.boolean_constant().is_some() && yes.canonical_boolean());
    if !logical
        && [condition, yes, no]
            .into_iter()
            .any(|value| evaluation::expression_mutates(&mut value.clone()))
    {
        return None;
    }
    let mut value = if logical {
        match (yes.boolean_constant(), no.boolean_constant()) {
            (Some(value), _) => Expr::logical(
                !value,
                vec![
                    if value {
                        condition.clone()
                    } else {
                        condition.clone().negated_test()
                    },
                    no.clone(),
                ],
            ),
            (_, Some(value)) => Expr::logical(
                !value,
                vec![
                    if value {
                        condition.clone().negated_test()
                    } else {
                        condition.clone()
                    },
                    yes.clone(),
                ],
            ),
            _ => unreachable!(),
        }
    } else {
        Expr::conditional(
            condition.clone(),
            result.operand(yes.clone()),
            result.operand(no.clone()),
        )
    };
    evaluation::expression_fits(&mut value).then_some(value)
}

fn is_choice(value: &Expr) -> bool {
    match &value.kind {
        BoundExpression::Conditional(_) => true,
        BoundExpression::Group(value)
        | BoundExpression::Commented(value, _)
        | BoundExpression::Cast { value, .. } => is_choice(value),
        _ => false,
    }
}

fn prefer_inverse(condition: &Expr) -> bool {
    let BoundExpression::Logical { and: false, parts } = &condition.kind else {
        return false;
    };
    let mut negative = [0, 0];
    let mut pending: Vec<_> = parts.iter().collect();
    while let Some(value) = pending.pop() {
        match &value.kind {
            BoundExpression::Logical { parts, .. } => pending.extend(parts),
            BoundExpression::Group(value) | BoundExpression::Commented(value, _) => {
                pending.push(value);
            }
            BoundExpression::Prefix(Prefix::Not, _)
            | BoundExpression::Binary(Operator::NotEqual, _) => negative[0] += 1,
            // Neither direction of an ordered comparison has positive polarity.
            BoundExpression::Binary(
                Operator::Less | Operator::LessEqual | Operator::Greater | Operator::GreaterEqual,
                _,
            ) => (),
            _ => negative[1] += 1,
        }
    }
    negative[1] < negative[0]
}
