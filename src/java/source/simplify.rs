//! Coordinate source-local substitution, choice folding and loop presentation.
//! Ordered evaluation effects and structured liveness constrain substitution.
use super::bound::{Body, Simple, Statement};
use super::evaluation::{
    Cost, Effects, Evaluation, Operation, add_counts, cost, effects, evaluate_header, immediate,
    statement_effects, walk_body,
};
use super::normalize;
use crate::{
    ir::LocalId,
    java::syntax::{Expr, Expression},
};
use std::collections::BTreeMap;

#[derive(Clone, Default, PartialEq, Eq)]
struct Live(Vec<u64>);

impl Live {
    fn new() -> Self {
        Self(Vec::new())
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

    fn is_subset(&self, other: &Self) -> bool {
        self.0
            .iter()
            .enumerate()
            .all(|(i, &word)| (word & !other.0.get(i).copied().unwrap_or(0)) == 0)
    }

    fn extend_ids(&mut self, ids: impl IntoIterator<Item = LocalId>) {
        for id in ids {
            self.insert(id);
        }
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
        static EMPTY: Live = Live(Vec::new());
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
            let mut header_reads = Effects::default();
            evaluate_header(header, &mut header_reads);
            let mut repeated = after.clone();
            repeated.extend_ids(header_reads.reads.keys().copied());
            let nested = scope.with_loop(label, after, &repeated);
            let first = live_before_body(body, &repeated, &nested);
            let grew = !first.is_subset(&repeated);
            repeated.union_with(&first);
            let nested = scope.with_loop(label, after, &repeated);
            if let Some(visit) = visit {
                visit(body, &repeated, &nested, false);
                return Live::new();
            }
            let mut live = if grew {
                live_before_body(body, &repeated, &nested)
            } else {
                first
            };
            if !matches!(header, super::LoopHeader::DoWhile(_)) {
                live.union_with(after);
            }
            live.extend_ids(header_reads.reads.into_keys());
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
    let mut accesses = Effects::default();
    immediate(statement, &mut accesses);
    live.extend_ids(accesses.reads.into_keys());
    live
}

/// Monotone single-local liveness transfer across a statement or slice:
/// `Live` (reads before any kill), `Dead` (kills or exits without reading),
/// or `Pass` (depends on whether the local is live afterward).
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveEffect {
    Live,
    Dead,
    Pass,
}

impl LiveEffect {
    fn from_bool(live: bool) -> Self {
        if live { Self::Live } else { Self::Dead }
    }

    fn apply(self, after: bool) -> bool {
        match self {
            Self::Live => true,
            Self::Dead => false,
            Self::Pass => after,
        }
    }

    fn compose(self, next: Self) -> Self {
        match self {
            Self::Live => Self::Live,
            Self::Dead => Self::Dead,
            Self::Pass => next,
        }
    }

    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Live, _) | (_, Self::Live) => Self::Live,
            (Self::Dead, Self::Dead) => Self::Dead,
            _ => Self::Pass,
        }
    }
}

/// Forward short-circuiting single-local liveness check used by
/// `inline_bindings` when a local is reused elsewhere in the method.
fn slice_effect(body: &mut [Statement], local: LocalId, scope: &SingleScope<'_>) -> LiveEffect {
    for statement in body {
        match statement_effect(statement, local, scope) {
            LiveEffect::Live => return LiveEffect::Live,
            LiveEffect::Dead => return LiveEffect::Dead,
            LiveEffect::Pass => {}
        }
    }
    LiveEffect::Pass
}

#[derive(Clone, Copy)]
struct SingleScope<'a> {
    outer: &'a Scope,
    observers: LiveEffect,
    breaks: &'a [(Option<String>, LiveEffect)],
    continues: &'a [(Option<String>, LiveEffect)],
}

impl<'a> SingleScope<'a> {
    fn from_scope(outer: &'a Scope, local: LocalId) -> Self {
        Self {
            outer,
            observers: LiveEffect::from_bool(outer.observers.contains(local)),
            breaks: &[],
            continues: &[],
        }
    }

    fn lookup_break(&self, label: &Option<String>, local: LocalId) -> LiveEffect {
        self.breaks
            .iter()
            .rev()
            .find(|(name, _)| name == label)
            .map_or_else(
                || LiveEffect::from_bool(Scope::lookup(&self.outer.breaks, label).contains(local)),
                |&(_, live)| live,
            )
    }

    fn lookup_continue(&self, label: &Option<String>, local: LocalId) -> LiveEffect {
        self.continues
            .iter()
            .rev()
            .find(|(name, _)| name == label)
            .map_or_else(
                || {
                    LiveEffect::from_bool(
                        Scope::lookup(&self.outer.continues, label).contains(local),
                    )
                },
                |&(_, live)| live,
            )
    }
}

fn after_head_effect(
    statement: &mut Statement,
    local: LocalId,
    scope: &SingleScope<'_>,
) -> LiveEffect {
    match statement {
        Statement::Simple(
            Simple::Assign { binding, .. }
            | Simple::Declare {
                binding,
                initialize: true,
            },
        ) => {
            let normal = if binding.local == local {
                LiveEffect::Dead
            } else {
                LiveEffect::Pass
            };
            normal.join(scope.observers)
        }
        Statement::Simple(_) => LiveEffect::Pass.join(scope.observers),
        Statement::Return(_) | Statement::Throw(_) => scope.observers,
        Statement::Break(label) => scope.lookup_break(label, local).join(scope.observers),
        Statement::Continue(label) => scope.lookup_continue(label, local).join(scope.observers),
        Statement::If { yes, no, .. } => {
            if scope.observers == LiveEffect::Live {
                return LiveEffect::Live;
            }
            let yes_eff = slice_effect(yes, local, scope);
            if yes_eff == LiveEffect::Live {
                return LiveEffect::Live;
            }
            yes_eff
                .join(slice_effect(no, local, scope))
                .join(scope.observers)
        }
        Statement::Block { label, body } => {
            if label.is_some() {
                let mut breaks = scope.breaks.to_vec();
                breaks.push((label.clone(), LiveEffect::Pass));
                let nested = SingleScope {
                    breaks: &breaks,
                    ..*scope
                };
                slice_effect(body, local, &nested)
            } else {
                slice_effect(body, local, scope)
            }
        }
        Statement::Synchronized { body, .. } => {
            if scope.observers == LiveEffect::Live {
                return LiveEffect::Live;
            }
            slice_effect(body, local, scope).join(scope.observers)
        }
        Statement::Switch { label, cases, .. } => {
            if scope.observers == LiveEffect::Live {
                return LiveEffect::Live;
            }
            let mut breaks = scope.breaks.to_vec();
            breaks.push((None, LiveEffect::Pass));
            if label.is_some() {
                breaks.push((label.clone(), LiveEffect::Pass));
            }
            let nested = SingleScope {
                breaks: &breaks,
                ..*scope
            };
            let mut live = if cases.iter().any(|case| case.default) {
                LiveEffect::Dead
            } else {
                LiveEffect::Pass
            };
            let mut next = LiveEffect::Pass;
            for case in cases.iter_mut().rev() {
                next = slice_effect(&mut case.body, local, &nested).compose(next);
                live = live.join(next);
                if live == LiveEffect::Live {
                    return LiveEffect::Live;
                }
            }
            live.join(scope.observers)
        }
        Statement::Loop {
            label,
            header,
            body,
        } => {
            let mut header_reads = Effects::default();
            evaluate_header(header, &mut header_reads);
            if header_reads.reads.contains_key(&local) {
                return LiveEffect::Live;
            }
            let mut breaks = scope.breaks.to_vec();
            breaks.push((None, LiveEffect::Pass));
            if label.is_some() {
                breaks.push((label.clone(), LiveEffect::Pass));
            }
            let mut continues = scope.continues.to_vec();
            continues.push((None, LiveEffect::Pass));
            if label.is_some() {
                continues.push((label.clone(), LiveEffect::Pass));
            }
            let nested = SingleScope {
                breaks: &breaks,
                continues: &continues,
                ..*scope
            };
            let body_eff = slice_effect(body, local, &nested);
            if matches!(header, super::LoopHeader::DoWhile(_)) {
                body_eff
            } else {
                body_eff.join(LiveEffect::Pass)
            }
        }
        Statement::Try {
            body,
            catches,
            cleanup,
        } => {
            let (cont, obs, breaks_buf, continues_buf) = if let Some(cleanup) = cleanup {
                let c_eff = slice_effect(cleanup, local, scope);
                let obs = c_eff.compose(scope.observers);
                let mut breaks = Vec::new();
                for (name, live) in &scope.outer.breaks {
                    breaks.push((
                        name.clone(),
                        c_eff.compose(LiveEffect::from_bool(live.contains(local))),
                    ));
                }
                for (name, live) in scope.breaks {
                    breaks.push((name.clone(), c_eff.compose(*live)));
                }
                let mut continues = Vec::new();
                for (name, live) in &scope.outer.continues {
                    continues.push((
                        name.clone(),
                        c_eff.compose(LiveEffect::from_bool(live.contains(local))),
                    ));
                }
                for (name, live) in scope.continues {
                    continues.push((name.clone(), c_eff.compose(*live)));
                }
                (c_eff, obs, Some(breaks), Some(continues))
            } else {
                (LiveEffect::Pass, scope.observers, None, None)
            };
            let catch_scope = SingleScope {
                outer: scope.outer,
                observers: obs,
                breaks: breaks_buf.as_deref().unwrap_or(scope.breaks),
                continues: continues_buf.as_deref().unwrap_or(scope.continues),
            };
            let mut protected_obs = obs;
            for catch in catches.iter_mut() {
                if protected_obs != LiveEffect::Live && catch.local != Some(local) {
                    let entry = slice_effect(&mut catch.body, local, &catch_scope).compose(cont);
                    protected_obs = protected_obs.join(entry);
                }
            }
            if protected_obs == LiveEffect::Live {
                return LiveEffect::Live;
            }
            let protected = SingleScope {
                observers: protected_obs,
                ..catch_scope
            };
            slice_effect(body, local, &protected)
                .compose(cont)
                .join(protected_obs)
        }
    }
}

fn statement_effect(
    statement: &mut Statement,
    local: LocalId,
    scope: &SingleScope<'_>,
) -> LiveEffect {
    let mut accesses = Effects::default();
    immediate(statement, &mut accesses);
    if accesses.reads.contains_key(&local) {
        return LiveEffect::Live;
    }
    after_head_effect(statement, local, scope)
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
    let mut after = continuation.clone();
    for (statement, owner) in body.iter_mut().zip(&owners).rev() {
        if let Statement::Loop { label, body, .. } = statement {
            super::loops::prepare_body(body, label);
        }
        let mut descend = |nested: &mut Body, after: &Live, scope: &Scope, is_if: bool| {
            let owner = *owner;
            inline_body(nested, after, scope, accesses, result, is_if && owner);
        };
        live_after_head(statement, &after, scope, Some(&mut descend));
        after = live_before_statement(statement, &after, scope);
    }
    let mut original = Effects::default();
    walk_body(body, &mut original);
    if super::choices::place_defaults(body, result, &|local| scope.observers.contains(local)) {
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
    let mut changed = false;
    let mut index = 0;
    while index + 1 < body.len() {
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
        let single_scope = SingleScope::from_scope(scope, local);
        let cont_live = continuation.contains(local);
        for offset in 0..body.len() - (index + 1) {
            let next = index + offset + 1;
            let (statement, tail) = body[next..].split_first_mut().unwrap();
            let returned = offset == 0
                && !scope.cleanup
                && matches!(statement, Statement::Return(Some(Expr {
                    kind: Expression::Local { id, .. }, ..
                })) if *id == local);
            let mut head = Effects::default();
            immediate(statement, &mut head);
            let single_read = head.reads.get(&local) == Some(&1);
            let dead_after = single_read
                && (returned
                    || unique
                    || match after_head_effect(statement, local, &single_scope) {
                        LiveEffect::Live => false,
                        LiveEffect::Dead => true,
                        LiveEffect::Pass => {
                            !slice_effect(tail, local, &single_scope).apply(cont_live)
                        }
                    });
            substitute.fits = dead_after;
            if substitute.fits {
                let mut size = Cost::default();
                immediate(statement, &mut size);
                substitute.fits = replacement_cost.fits_into(&size);
            }
            immediate(statement, &mut substitute);
            if substitute.replaced
                || !moving.commutes(&substitute.prefix)
                || !matches!(statement, Statement::Simple(_))
                || substitute.prefix.reads.contains_key(&local)
                || substitute.prefix.writes.contains_key(&local)
                || scope.observers.contains(local) && substitute.prefix.throws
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
