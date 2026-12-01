//! Coordinate source-local substitution, choice folding and loop presentation.
//! Substitute single-use bindings and direct returns without handler observers.
//! Ordered evaluation effects keep movement within its original execution path.
use super::bound::{Body, Simple, Statement};
use super::evaluation::{
    Cost, Effects, Evaluation, Operation, add_counts, children, cost, effects, immediate,
    statement_effects, walk_body,
};
use super::normalize;
use crate::{
    ir::LocalId,
    java::syntax::{Expr, Expression},
};
use std::collections::{BTreeMap, BTreeSet};

struct Substitute<'a> {
    local: LocalId,
    value: Option<Expr>,
    moving: &'a Effects,
    prefix: Effects,
    replaced: bool,
    fits: bool,
}

#[derive(Clone, Copy, Default)]
struct Scope {
    cleanup: bool,
    protected: bool,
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
    let mut observers = BTreeSet::new();
    handler_observers(body, &uses, &mut observers, false);
    let mut accesses = BTreeMap::new();
    add_counts(&mut accesses, uses.occurrences());
    inline_body(
        body,
        &mut accesses,
        &observers,
        Scope::default(),
        &BTreeSet::new(),
        result,
        false,
    );
}

fn inline_body(
    body: &mut Body,
    accesses: &mut BTreeMap<LocalId, usize>,
    observers: &BTreeSet<LocalId>,
    scope: Scope,
    private_locals: &BTreeSet<LocalId>,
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
    let terminal_decision = body
        .len()
        .checked_sub(2)
        .filter(|_| matches!(body.last(), Some(Statement::Return(None))));
    let last = body.len() - 1;
    for (index, (statement, owner)) in body.iter_mut().zip(&owners).enumerate() {
        if let Statement::Loop { label, body, .. } = statement {
            super::loops::prepare_body(body, label);
        }
        let preserve = matches!(statement, Statement::If { .. }) && *owner;
        let mut private = decision_locals(
            statement,
            accesses,
            !scope.protected && terminal_decision == Some(index),
        );
        // An enclosing decision's private value can still be read after an
        // inner decision. Only its final decision shares the same lifetime.
        if index == last && matches!(statement, Statement::If { .. }) {
            private.extend(private_locals.iter().copied());
        }
        let mut nested = scope;
        if let Statement::Try { cleanup, .. } = statement {
            nested.cleanup |= cleanup.is_some();
            nested.protected = true;
        }
        children(statement, |body| {
            inline_body(
                body, accesses, observers, nested, &private, result, preserve,
            )
        });
    }
    let mut original = Effects::default();
    walk_body(body, &mut original);
    if super::choices::place_defaults(body, result, observers) {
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
        let mut changed = inline_bindings(
            body,
            &mut owners,
            accesses,
            observers,
            !scope.cleanup,
            private_locals,
        );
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
    accesses: &mut BTreeMap<LocalId, usize>,
    observers: &BTreeSet<LocalId>,
    exits_directly: bool,
    private_locals: &BTreeSet<LocalId>,
) -> bool {
    if !body
        .windows(2)
        .any(|pair| inline_candidate(&pair[0], &pair[1]))
    {
        return false;
    }
    let mut changed = false;
    let mut index = 0;
    while index + 1 < body.len() {
        if !inline_candidate(&body[index], &body[index + 1]) {
            index += 1;
            continue;
        }
        let (prefix, suffix) = body.split_at_mut(index + 1);
        let Statement::Simple(Simple::Assign { binding, value, .. }) = &prefix[index] else {
            unreachable!("inline candidate is an assignment")
        };
        let local = binding.local;
        // A direct return cannot throw after the store. Without enclosing
        // cleanup, handlers see the old value if its RHS fails, with or
        // without substitution. Cleanup can instead override the return.
        let returned = matches!(suffix.first(), Some(Statement::Return(Some(Expr {
            kind: Expression::Local { id, .. }, ..
        }))) if *id == local)
            && exits_directly;
        // Coalescing can reuse this storage elsewhere. A straight-line kill
        // or terminal consumer proves this particular definition dead too.
        if accesses.get(&local) != Some(&2)
            && (observers.contains(&local) && !returned && !private_locals.contains(&local)
                || !confined_use(suffix, local, private_locals.contains(&local)))
        {
            index += 1;
            continue;
        }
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
        for statement in &mut body[index + 1..] {
            let mut size = Cost::default();
            immediate(statement, &mut size);
            substitute.fits = replacement_cost.fits_into(&size);
            immediate(statement, &mut substitute);
            if substitute.replaced
                || !moving.commutes(&substitute.prefix)
                || !matches!(statement, Statement::Simple(_))
                || substitute.prefix.reads.contains_key(&local)
                || substitute.prefix.writes.contains_key(&local)
            {
                break;
            }
        }
        if substitute.replaced {
            subtract_counts(accesses, [(local, 2)]);
            body.remove(index);
            owners.remove(index);
            changed = true;
        } else {
            index += 1;
        }
    }
    changed
}

/// Decision arms can share physical temporary slots. Their stores are private
/// when all accesses belong to the decision, or it immediately returns without
/// an enclosing handler. Every path must define each value before reading it.
fn decision_locals(
    statement: &mut Statement,
    accesses: &BTreeMap<LocalId, usize>,
    terminal: bool,
) -> BTreeSet<LocalId> {
    if !matches!(statement, Statement::Switch { .. } | Statement::If { .. }) {
        return BTreeSet::new();
    }
    let uses = statement_effects(statement);
    let mut selector = Effects::default();
    immediate(statement, &mut selector);
    let mut private: BTreeSet<_> = uses
        .writes
        .iter()
        .filter_map(|(&local, writes)| {
            ((terminal
                || accesses.get(&local)
                    == Some(&(writes + uses.reads.get(&local).copied().unwrap_or(0))))
                && !selector.reads.contains_key(&local)
                && !selector.writes.contains_key(&local))
            .then_some(local)
        })
        .collect();
    let valid = match statement {
        Statement::Switch { cases, label, .. } => cases.iter_mut().all(|case| {
            (matches!(case.body.last(), Some(Statement::Return(_) | Statement::Throw(_)))
                || matches!(case.body.last(), Some(Statement::Break(target)) if target.is_none() || target == label))
                && private_arm(&mut case.body, &mut private, &mut BTreeSet::new(), Some(label))
        }),
        Statement::If { yes, no, .. } => {
            private_arm(yes, &mut private, &mut BTreeSet::new(), None)
                && private_arm(no, &mut private, &mut BTreeSet::new(), None)
        }
        _ => unreachable!(),
    };
    if !valid {
        private.clear();
    }
    private
}

fn private_arm(
    body: &mut Body,
    private: &mut BTreeSet<LocalId>,
    assigned: &mut BTreeSet<LocalId>,
    exit: Option<&Option<String>>,
) -> bool {
    for statement in body {
        let mut uses = Effects::default();
        immediate(statement, &mut uses);
        private.retain(|local| assigned.contains(local) || !uses.reads.contains_key(local));
        match statement {
            Statement::Simple(Simple::Assign { binding, .. }) => {
                assigned.insert(binding.local);
            }
            Statement::Simple(_) | Statement::Return(_) | Statement::Throw(_) => (),
            Statement::Break(target)
                if exit.is_some_and(|owner| target.is_none() || target == owner) => {}
            Statement::If { yes, no, .. } => {
                let mut yes_assigned = assigned.clone();
                if !private_arm(yes, private, &mut yes_assigned, exit)
                    || !private_arm(no, private, assigned, exit)
                {
                    return false;
                }
                assigned.retain(|local| yes_assigned.contains(local));
            }
            _ => return false,
        }
    }
    true
}

fn confined_use(body: &mut [Statement], local: LocalId, terminal: bool) -> bool {
    let mut consumed = false;
    for statement in body {
        if matches!(statement, Statement::Break(_)) {
            return terminal && consumed;
        }
        if !matches!(
            statement,
            Statement::Simple(_) | Statement::Return(_) | Statement::Throw(_)
        ) {
            return false;
        }
        let uses = statement_effects(statement);
        let reads = uses.reads.get(&local).copied().unwrap_or(0);
        if reads != 0 {
            if consumed || reads != 1 || uses.writes.contains_key(&local) {
                return false;
            }
            consumed = true;
        } else if uses.writes.contains_key(&local) {
            return consumed
                && matches!(statement,
                Statement::Simple(Simple::Assign { binding, .. }) if binding.local == local);
        }
        if matches!(statement, Statement::Return(_) | Statement::Throw(_)) {
            return consumed;
        }
    }
    terminal && consumed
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

/// Reads outside a protected body include its handlers, cleanup and every
/// enclosing continuation. They may observe a store when a later operand
/// throws, even when the handler itself is empty.
fn handler_observers(
    body: &mut Body,
    uses: &Effects,
    observers: &mut BTreeSet<LocalId>,
    repeats: bool,
) {
    for statement in body {
        if let Statement::Try { body, .. } = statement {
            let mut protected = Effects::default();
            walk_body(body, &mut protected);
            observers.extend(uses.reads.iter().filter_map(|(&local, &count)| {
                // An enclosing loop can reenter this same protected body after
                // its handler completes, including reads before the store.
                (repeats || count > protected.reads.get(&local).copied().unwrap_or(0))
                    .then_some(local)
            }));
        }
        let repeats = repeats || matches!(statement, Statement::Loop { .. });
        children(statement, |nested| {
            handler_observers(nested, uses, observers, repeats)
        });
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
        let original = statement_effects(&mut statement);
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
        let summary = statement_effects(tail);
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
        let original = statement_effects(&mut statement);
        if !super::completion::can_complete(&output) {
            subtract_counts(accesses, original.occurrences());
            changed = true;
            continue;
        }
        let presented = super::loops::present_statement(statement, accesses);
        subtract_counts(accesses, original.occurrences());
        let mut statements = 0;
        for mut statement in presented {
            normalize::statement(&mut statement, result);
            let summary = statement_effects(&mut statement);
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
