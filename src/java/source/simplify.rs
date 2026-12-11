//! Coordinate source-local substitution, choice folding and loop presentation.
//! Ordered evaluation effects and structured liveness constrain substitution.
use super::bound::{Body, Simple, Statement};
use super::evaluation::{
    Cost, Effects, Evaluation, Operation, add_counts, cost, effects, evaluate_header, evaluations,
    immediate, statement_effects, walk_body,
};
use super::normalize;
use crate::{
    ir::LocalId,
    java::syntax::{Expr, Expression},
};
use std::collections::BTreeMap;

#[derive(Clone, Default, PartialEq, Eq)]
struct Live(tinyvec::TinyVec<[u64; 1]>);

impl Live {
    fn new() -> Self {
        Self(tinyvec::TinyVec::new())
    }

    fn insert(&mut self, local: LocalId) {
        let bit = local.index();
        let word = bit / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1u64 << (bit % 64);
    }

    fn remove(&mut self, local: LocalId) {
        let bit = local.index();
        let word = bit / 64;
        if let Some(slot) = self.0.get_mut(word) {
            *slot &= !(1u64 << (bit % 64));
        }
    }

    fn contains(&self, local: LocalId) -> bool {
        let bit = local.index();
        self.0
            .get(bit / 64)
            .is_some_and(|word| (word & (1u64 << (bit % 64))) != 0)
    }

    fn union_with(&mut self, other: &Self) {
        if other.0.len() > self.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (dst, &src) in self.0.iter_mut().zip(&other.0) {
            *dst |= src;
        }
    }
}

impl Evaluation for Live {
    fn read(&mut self, _: &mut Expr, local: LocalId, _: bool) {
        self.insert(local);
    }
}

type BodyVisitor<'a> = &'a mut dyn FnMut(&mut Body, &Live, &Scope, bool);

struct Substitute<'a> {
    local: LocalId,
    value: Option<Expr>,
    moving: &'a Effects,
    prefix: Effects,
    replaced: bool,
    fits: bool,
}

#[derive(Clone, Default)]
struct Scope {
    observers: Live,
    breaks: Vec<(Option<String>, Live)>,
    continues: Vec<(Option<String>, Live)>,
    cleanup: bool,
}

impl Scope {
    fn with_break(&self, label: &Option<String>, target: &Live) -> Self {
        let mut next = self.clone();
        next.breaks.push((None, target.clone()));
        if label.is_some() {
            next.breaks.push((label.clone(), target.clone()));
        }
        next
    }

    fn with_loop(&self, label: &Option<String>, after: &Live, repeated: &Live) -> Self {
        let mut next = self.with_break(label, after);
        next.continues.push((None, repeated.clone()));
        if label.is_some() {
            next.continues.push((label.clone(), repeated.clone()));
        }
        next
    }

    fn lookup<'a>(targets: &'a [(Option<String>, Live)], label: &Option<String>) -> &'a Live {
        static EMPTY: Live = Live(tinyvec::TinyVec::Heap(Vec::new()));
        targets
            .iter()
            .rev()
            .find(|(name, _)| name == label)
            .map_or(&EMPTY, |(_, live)| live)
    }
}

impl Evaluation for Substitute<'_> {
    fn target_read(&mut self, expression: &mut Expr, local: LocalId, conditional: bool) {
        self.prefix.read(expression, local, conditional);
    }
    fn read(&mut self, expression: &mut Expr, local: LocalId, conditional: bool) {
        if local == self.local
            && (!conditional || self.moving.discardable())
            && self.fits
            && self.moving.commutes(&self.prefix)
            && let Some(value) = self.value.take()
        {
            *expression = value;
            self.replaced = true;
        } else {
            self.prefix.read(expression, local, conditional);
        }
    }
    fn write(&mut self, local: LocalId) {
        self.prefix.write(local);
    }
    fn operation(&mut self, operation: Operation) {
        self.prefix.operation(operation);
    }
}

/// This pass never consults scheduled IR. Its facts describe the expressions
/// that Java will actually evaluate, including inserted conversions.
pub(super) fn simplify(body: &mut Body, result: &super::bound::ValueType) {
    normalize::body(body, result);
    let mut uses = Effects::default();
    walk_body(body, &mut uses);
    let mut accesses = BTreeMap::new();
    add_counts(&mut accesses, uses.occurrences());
    inline_body(
        body,
        &Live::new(),
        &Scope::default(),
        &mut accesses,
        result,
        false,
    );
}

fn live_before_body(body: &mut Body, after: &Live, scope: &Scope) -> Live {
    let mut live = after.clone();
    for statement in body.iter_mut().rev() {
        live = live_before_statement(statement, &live, scope);
    }
    live
}

/// Java checks each handler from the state before its try, even if all
/// executable exceptional paths assign the local before reaching that handler.
pub(in crate::java) fn handler_inputs(
    statement: &mut Statement,
) -> impl Fn(LocalId) -> bool + use<> {
    let mut inputs = Live::new();
    if let Statement::Try {
        catches, cleanup, ..
    } = statement
    {
        for body in catches
            .iter_mut()
            .map(|catch| &mut catch.body)
            .chain(cleanup)
        {
            inputs.union_with(&live_before_body(body, &Live::new(), &Scope::default()));
        }
    }
    move |local| inputs.contains(local)
}

fn cleanup_scope(cleanup: &mut Option<Body>, after: &Live, scope: &Scope) -> (Live, Scope) {
    let Some(cleanup) = cleanup else {
        return (after.clone(), scope.clone());
    };
    let mut next = scope.clone();
    next.cleanup = true;
    let cont = live_before_body(cleanup, after, scope);
    next.observers = live_before_body(cleanup, &next.observers, scope);
    for (_, live) in next.breaks.iter_mut().chain(&mut next.continues) {
        *live = live_before_body(cleanup, live, scope);
    }
    (cont, next)
}

/// Compute locals live immediately after `statement`'s head expression,
/// optionally running `visit` on each nested body in its exact continuation
/// and handler-observer scope.
fn live_after_head(
    statement: &mut Statement,
    after: &Live,
    scope: &Scope,
    mut visit: Option<BodyVisitor<'_>>,
) -> Live {
    match statement {
        Statement::Simple(
            Simple::Assign { binding, .. }
            | Simple::Declare {
                binding,
                initialize: true,
            },
        ) => {
            let mut live = after.clone();
            live.remove(binding.local);
            live.union_with(&scope.observers);
            live
        }
        Statement::Simple(_) => {
            let mut live = after.clone();
            live.union_with(&scope.observers);
            live
        }
        Statement::Return(_) | Statement::Throw(_) => scope.observers.clone(),
        Statement::Break(label) => {
            let mut live = Scope::lookup(&scope.breaks, label).clone();
            live.union_with(&scope.observers);
            live
        }
        Statement::Continue(label) => {
            let mut live = Scope::lookup(&scope.continues, label).clone();
            live.union_with(&scope.observers);
            live
        }
        Statement::If { yes, no, .. } => {
            if let Some(visit) = visit {
                visit(yes, after, scope, true);
                visit(no, after, scope, true);
                return Live::new();
            }
            let mut live = live_before_body(yes, after, scope);
            live.union_with(&live_before_body(no, after, scope));
            live.union_with(&scope.observers);
            live
        }
        Statement::Block { label, body } => {
            let mut nested = scope.clone();
            if label.is_some() {
                nested.breaks.push((label.clone(), after.clone()));
            }
            if let Some(visit) = visit {
                visit(body, after, &nested, false);
                return Live::new();
            }
            live_before_body(body, after, &nested)
        }
        Statement::Synchronized { body, .. } => {
            if let Some(visit) = visit {
                visit(body, after, scope, false);
                return Live::new();
            }
            let mut live = live_before_body(body, after, scope);
            live.union_with(&scope.observers);
            live
        }
        Statement::Switch { label, cases, .. } => {
            let nested = scope.with_break(label, after);
            let mut live = if cases.iter().any(|case| case.default) {
                Live::new()
            } else {
                after.clone()
            };
            let mut next = after.clone();
            for case in cases.iter_mut().rev() {
                if let Some(visit) = visit.as_deref_mut() {
                    visit(&mut case.body, &next, &nested, false);
                }
                next = live_before_body(&mut case.body, &next, &nested);
                live.union_with(&next);
            }
            live.union_with(&scope.observers);
            live
        }
        Statement::Loop {
            label,
            header,
            body,
        } => {
            let mut header_reads = Live::new();
            evaluate_header(header, &mut header_reads);
            let mut repeated = after.clone();
            repeated.union_with(&header_reads);
            let nested = scope.with_loop(label, after, &repeated);
            // Liveness passes each local through independently or generates or
            // kills it. Feeding the body entry back into its own continuation
            // therefore cannot add another live local at that same entry.
            let mut live = live_before_body(body, &repeated, &nested);
            if let Some(visit) = visit {
                repeated.union_with(&live);
                let nested = scope.with_loop(label, after, &repeated);
                visit(body, &repeated, &nested, false);
                return Live::new();
            }
            if !matches!(header, super::LoopHeader::DoWhile(_)) {
                live.union_with(after);
            }
            live.union_with(&header_reads);
            live
        }
        Statement::Try {
            body,
            catches,
            cleanup,
        } => {
            if let (Some(visit), Some(cleanup)) = (visit.as_deref_mut(), cleanup.as_mut()) {
                visit(cleanup, after, scope, false);
            }
            let (cont, catch_scope) = cleanup_scope(cleanup, after, scope);
            let mut observers = catch_scope.observers.clone();
            for catch in catches.iter_mut() {
                if let Some(visit) = visit.as_deref_mut() {
                    visit(&mut catch.body, &cont, &catch_scope, false);
                }
                let mut entry = live_before_body(&mut catch.body, &cont, &catch_scope);
                if let Some(local) = catch.local {
                    entry.remove(local);
                }
                observers.union_with(&entry);
            }
            let mut protected = catch_scope;
            protected.observers = observers;
            if let Some(visit) = visit {
                visit(body, &cont, &protected, false);
                return Live::new();
            }
            let mut live = live_before_body(body, &cont, &protected);
            live.union_with(&protected.observers);
            live
        }
    }
}

fn live_before_statement(statement: &mut Statement, after: &Live, scope: &Scope) -> Live {
    let mut live = live_after_head(statement, after, scope, None);
    immediate(statement, &mut live);
    live
}

fn inline_body(
    body: &mut Body,
    continuation: &Live,
    scope: &Scope,
    accesses: &mut BTreeMap<LocalId, usize>,
    result: &super::bound::ValueType,
    preserve: bool,
) {
    if body.is_empty() {
        return;
    }
    let mut owners: Vec<_> = body
        .iter()
        .map(|statement| preserve || super::choices::owns_ladder(statement, result))
        .collect();
    // Only nested bodies consume this pass's continuations.
    let first_nested = body
        .iter()
        .position(|statement| {
            matches!(
                statement,
                Statement::If { .. }
                    | Statement::Loop { .. }
                    | Statement::Switch { .. }
                    | Statement::Try { .. }
                    | Statement::Synchronized { .. }
                    | Statement::Block { .. }
            )
        })
        .unwrap_or(body.len());
    let mut after = continuation.clone();
    for (statement, owner) in body.iter_mut().zip(&owners).skip(first_nested).rev() {
        if let Statement::Loop { label, body, .. } = statement {
            super::loops::remove_tail_continues(body, label);
        }
        let mut descend = |nested: &mut Body, after: &Live, scope: &Scope, is_if: bool| {
            let owner = *owner;
            inline_body(nested, after, scope, accesses, result, is_if && owner);
        };
        live_after_head(statement, &after, scope, Some(&mut descend));
        after = live_before_statement(statement, &after, scope);
    }
    let mut original = Effects::default();
    let nested = first_nested < body.len();
    if nested {
        walk_body(body, &mut original);
    }
    if nested
        && super::choices::place_defaults(body, result, &|local| scope.observers.contains(local))
    {
        subtract_counts(accesses, original.occurrences());
        let mut presented = Effects::default();
        walk_body(body, &mut presented);
        add_counts(accesses, presented.occurrences());
        owners = body
            .iter()
            .map(|statement| preserve || super::choices::owns_ladder(statement, result))
            .collect();
    }
    loop {
        let mut changed = inline_bindings(body, &mut owners, continuation, scope, accesses);
        changed |= present_choices(body, &mut owners, result, accesses);
        changed |= present_loops(body, &mut owners, result, accesses);
        if !changed {
            break;
        }
    }
}

fn inline_bindings(
    body: &mut Body,
    owners: &mut Vec<bool>,
    continuation: &Live,
    scope: &Scope,
    accesses: &mut BTreeMap<LocalId, usize>,
) -> bool {
    if !body
        .windows(2)
        .any(|pair| inline_candidate(&pair[0], &pair[1]))
    {
        return false;
    }
    let last_reads = last_head_reads(body, continuation, scope);
    let mut keep = vec![true; body.len()];
    let mut changed = false;
    let mut index = 0;
    'assignments: while index + 1 < body.len() {
        if !inline_candidate(&body[index], &body[index + 1]) {
            index += 1;
            continue;
        }
        let Statement::Simple(Simple::Assign { binding, value, .. }) = &body[index] else {
            unreachable!("inline candidate is an assignment")
        };
        let local = binding.local;
        let mut replacement = binding.replacement(binding.assigned_value(value));
        let replacement_cost = cost(&mut replacement);
        if replacement_cost.nodes > 48 {
            index += 1;
            continue;
        }
        let moving = effects(&mut replacement);
        let mut substitute = Substitute {
            local,
            value: Some(replacement),
            moving: &moving,
            prefix: Effects::default(),
            replaced: false,
            fits: true,
        };
        let unique = accesses.get(&local) == Some(&2);
        for (next, statement) in body.iter_mut().enumerate().skip(index + 1) {
            let returned = next == index + 1
                && !scope.cleanup
                && matches!(statement, Statement::Return(Some(Expr {
                    kind: Expression::Local { id, .. }, ..
                })) if *id == local);
            let mut head = Effects::default();
            immediate(statement, &mut head);
            let single_read = head.reads.get(&local) == Some(&1);
            substitute.fits = single_read
                && (returned || unique || last_reads.binary_search(&(next, local)).is_ok());
            if substitute.fits {
                let mut size = Cost::default();
                immediate(statement, &mut size);
                substitute.fits = replacement_cost.fits_into(&size);
            }
            immediate(statement, &mut substitute);
            if substitute.replaced {
                subtract_counts(accesses, [(local, 2)]);
                keep[index] = false;
                changed = true;
                // All later consumers still have their original heads and tails.
                // Revisit candidates crossed by this move on the next pass.
                index = next;
                continue 'assignments;
            }
            if !moving.commutes(&substitute.prefix)
                || !matches!(statement, Statement::Simple(_))
                || substitute.prefix.reads.contains_key(&local)
                || substitute.prefix.writes.contains_key(&local)
                || scope.observers.contains(local) && substitute.prefix.throws
            {
                break;
            }
        }
        index += 1;
    }
    if changed {
        let mut retained = keep.iter();
        body.retain(|_| *retained.next().unwrap());
        let mut retained = keep.iter();
        owners.retain(|_| *retained.next().unwrap());
    }
    changed
}

/// Only the final reads in statement heads can consume a moved assignment.
/// Recording these positions avoids saving a full live set per statement.
fn last_head_reads(body: &mut Body, continuation: &Live, scope: &Scope) -> Vec<(usize, LocalId)> {
    let mut last_reads = Vec::new();
    let mut live = continuation.clone();
    for (index, statement) in body.iter_mut().enumerate().rev() {
        live = live_after_head(statement, &live, scope, None);
        let mut head = Effects::default();
        immediate(statement, &mut head);
        for (local, count) in head.reads.into_iter().rev() {
            if count == 1 && !live.contains(local) {
                last_reads.push((index, local));
            }
            live.insert(local);
        }
    }
    last_reads.reverse();
    last_reads
}

fn inline_candidate(statement: &Statement, next: &Statement) -> bool {
    let Statement::Simple(Simple::Assign { binding, .. }) = statement else {
        return false;
    };
    if binding.synthetic {
        return true;
    }
    // Debug names explain values consumed by other calculations. Direct
    // returns, direct copies and monitor captures already have a clear source role.
    let value = match next {
        Statement::Return(Some(value)) | Statement::Synchronized { monitor: value, .. } => value,
        Statement::Simple(Simple::Assign {
            value: super::bound::AssignmentValue::Value(value),
            ..
        }) => value,
        _ => return false,
    };
    direct_local(value) == Some(binding.local)
}

fn direct_local(mut value: &Expr) -> Option<LocalId> {
    loop {
        match &value.kind {
            Expression::Local { id, .. } => return Some(*id),
            Expression::Group(inner)
            | Expression::Commented(inner, _)
            | Expression::Cast { value: inner, .. } => value = inner,
            _ => return None,
        }
    }
}

/// Choice folding consumes a statement and possibly its adjacent guard tail.
/// Maintain only those occurrence deltas; finalized child scopes are not run
/// again when their parent exposes a new value-producing assignment.
fn present_choices(
    body: &mut Body,
    owners: &mut Vec<bool>,
    result: &super::bound::ValueType,
    accesses: &mut BTreeMap<LocalId, usize>,
) -> bool {
    let mut output = Vec::new();
    let mut output_owners = Vec::new();
    let mut summaries: Vec<Effects> = Vec::new();
    let mut changed = false;
    for (mut statement, owner) in std::mem::take(body).into_iter().zip(std::mem::take(owners)) {
        // Only an if can fold or merge its arms. Other roots keep their
        // finalized children, so count just their own normalized evaluations.
        let recursive = matches!(statement, Statement::If { .. });
        let original = presentation_effects(&mut statement, recursive);
        super::choices::append_bound(&mut output, statement, result, owner);
        subtract_counts(accesses, original.occurrences());
        let mut removed_statements = original.statements;
        while summaries.len() >= output.len() {
            let removed = summaries.pop().unwrap();
            subtract_counts(accesses, removed.occurrences());
            removed_statements += removed.statements;
        }
        output_owners.truncate(output.len() - 1);
        output_owners.push(owner);
        let tail = output.last_mut().unwrap();
        normalize::statement(tail, result);
        let summary = presentation_effects(tail, recursive);
        changed |= summary.statements < removed_statements
            || original.reads != summary.reads
            || original.writes != summary.writes;
        add_counts(accesses, summary.occurrences());
        summaries.push(summary);
    }
    *body = output;
    *owners = output_owners;
    changed
}

fn present_loops(
    body: &mut Body,
    owners: &mut Vec<bool>,
    result: &super::bound::ValueType,
    accesses: &mut BTreeMap<LocalId, usize>,
) -> bool {
    let mut output = Vec::new();
    let mut output_owners = Vec::new();
    let mut changed = false;
    for (mut statement, owner) in std::mem::take(body).into_iter().zip(std::mem::take(owners)) {
        if !super::completion::can_complete(&output) {
            subtract_counts(accesses, statement_effects(&mut statement).occurrences());
            changed = true;
            continue;
        }
        let recursive = matches!(
            statement,
            Statement::If { .. } | Statement::Loop { .. } | Statement::Block { label: Some(_), .. }
        );
        let original = presentation_effects(&mut statement, recursive);
        let presented = super::loops::present_statement(statement, accesses);
        subtract_counts(accesses, original.occurrences());
        let mut statements = 0;
        for mut statement in presented {
            normalize::statement(&mut statement, result);
            // A flattened loop or label still needs all of its former children
            // counted, even when the resulting roots cannot themselves fold.
            let summary = presentation_effects(&mut statement, recursive);
            statements += summary.statements;
            add_counts(accesses, summary.occurrences());
            output_owners.push(owner || super::choices::owns_ladder(&statement, result));
            output.push(statement);
        }
        changed |= statements < original.statements;
    }
    *body = output;
    *owners = output_owners;
    changed
}

fn presentation_effects(statement: &mut Statement, recursive: bool) -> Effects {
    if recursive {
        return statement_effects(statement);
    }
    let mut result = Effects::default();
    result.statement();
    evaluations(statement, &mut result);
    result
}

fn subtract_counts(
    counts: &mut BTreeMap<LocalId, usize>,
    removed: impl IntoIterator<Item = (LocalId, usize)>,
) {
    for (local, count) in removed {
        let previous = counts
            .get_mut(&local)
            .expect("source occurrence missing from method summary");
        *previous -= count;
        if *previous == 0 {
            counts.remove(&local);
        }
    }
}
