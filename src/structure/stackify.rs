//! Structure reducible graphs using dominator-owned joins and natural loops.
//! Unique-entry branch and switch arms are emitted directly in their owner.

use super::analysis::Analysis;
use super::attempt::{RecoveryRejection, RecoveryResult, RejectionReason};
use super::{
    BlockId, FlowEnd, FlowGraph, JoinBudget, JoinCost, JoinCosts, RegionId, Stmt, SwitchCase,
};
use crate::index::IdVec;
use crate::ir::{MethodIr, Statement, Terminator, local_effects};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod switch_tests;

pub(crate) fn is_loop_update(ir: &MethodIr, block: BlockId, may_throw: bool) -> bool {
    let block = &ir.blocks[block];
    if may_throw || !matches!(block.terminator, Terminator::Goto(_)) {
        return false;
    }
    let [statement @ Statement::Assign { local, .. }] = block.statements.as_slice() else {
        return false;
    };
    if ir.locals[*local].is_this {
        return false;
    }
    let effect = local_effects::statement(ir, statement, false);
    let mut reads = BTreeSet::new();
    effect.reads_before_writes(&mut reads, &mut BTreeSet::new());
    let mut writes = Vec::new();
    effect.writes(&mut |local| writes.push(local));
    reads.contains(local) && writes == [*local]
}

#[derive(Clone, Copy)]
enum Item {
    Block(BlockId),
    Loop(usize),
}

#[derive(Clone, Copy)]
struct LoopScope {
    header: BlockId,
    region: RegionId,
    follow: Option<BlockId>,
    continuation: Option<BlockId>,
}

struct Builder<'a> {
    graph: &'a FlowGraph,
    analysis: &'a Analysis,
    next_region: usize,
    leaf_budget: JoinBudget<'a>,
    scopes: Vec<LoopScope>,
    labels: BTreeMap<BlockId, RegionId>,
}

pub(super) fn stackify(graph: &FlowGraph, analysis: &Analysis) -> RecoveryResult<Vec<Stmt>> {
    stackify_with_budget(graph, analysis, JoinBudget::NONE)
}

pub(super) fn stackify_with_budget(
    graph: &FlowGraph,
    analysis: &Analysis,
    leaf_budget: JoinBudget<'_>,
) -> RecoveryResult<Vec<Stmt>> {
    if let Some((id, _)) = graph.blocks.iter_enumerated().find(|&(id, block)| {
        analysis.reachable[id] && block.may_throw && !block.handlers.is_empty()
    }) {
        return Err(RecoveryRejection::at(id, RejectionReason::ProtectedBlock));
    }
    let mut builder = Builder {
        graph,
        analysis,
        next_region: 0,
        leaf_budget,
        scopes: Vec::new(),
        labels: BTreeMap::new(),
    };
    let body = builder.level(None)?;
    Ok(simplify(body))
}

impl Builder<'_> {
    fn region(&mut self) -> RegionId {
        let id = self.next_region;
        self.next_region += 1;
        id
    }

    fn level(&mut self, parent: Option<usize>) -> RecoveryResult<Vec<Stmt>> {
        let n = self.graph.blocks.len();
        let continuation = parent.and_then(|_| self.scopes.last().unwrap().continuation);
        let mut item_for: IdVec<BlockId, _> = vec![usize::MAX; n].into();
        let mut items = Vec::new();
        for (index, lp) in self.analysis.loops.iter().enumerate() {
            if lp.parent == parent {
                let item = items.len();
                for &node in &lp.nodes {
                    item_for[node] = item;
                }
                items.push(Item::Loop(index));
            }
        }
        for (node, slot) in item_for.iter_enumerated_mut() {
            if !self.analysis.reachable[node]
                || Some(node) == continuation
                || parent.is_some_and(|index| !self.analysis.loops[index].contains(node))
            {
                continue;
            }
            if *slot == usize::MAX {
                *slot = items.len();
                items.push(Item::Block(node));
            }
        }
        let count = items.len();
        let mut edges = vec![Vec::new(); count];
        let parent_header = parent.map(|index| self.analysis.loops[index].header);
        for (node, &source) in item_for.iter_enumerated() {
            if source == usize::MAX {
                continue;
            }
            for &target in &self.analysis.successors[node] {
                if Some(target) == parent_header || Some(target) == continuation {
                    continue;
                }
                let destination = item_for[target];
                if destination != usize::MAX && destination != source {
                    edges[source].push(destination);
                }
                // A direct self-edge outside a recognized loop is irreducible.
                if destination == source && matches!(items[source], Item::Block(_)) {
                    return Err(RecoveryRejection::at(node, RejectionReason::CyclicOrder));
                }
            }
        }
        let mut indegree = vec![0; count];
        for targets in &mut edges {
            targets.sort_unstable();
            targets.dedup();
            for &target in targets.iter() {
                indegree[target] += 1;
            }
        }
        let incoming = indegree.clone();
        let head_of = |item: Item| match item {
            Item::Block(block) => block,
            Item::Loop(index) => self.analysis.loops[index].header,
        };
        let mut ready = BTreeSet::new();
        for (index, &degree) in indegree.iter().enumerate() {
            if degree == 0 {
                let head = head_of(items[index]);
                ready.insert((self.graph.blocks[head].pc, head, index));
            }
        }
        let mut order = Vec::with_capacity(count);
        while let Some((_, _, item)) = ready.pop_first() {
            order.push(item);
            for &target in &edges[item] {
                indegree[target] -= 1;
                if indegree[target] == 0 {
                    let head = head_of(items[target]);
                    ready.insert((self.graph.blocks[head].pc, head, target));
                }
            }
        }
        if order.len() != count {
            let blocked = indegree.iter().position(|&degree| degree != 0).unwrap();
            return Err(RecoveryRejection::at(
                head_of(items[blocked]),
                RejectionReason::CyclicOrder,
            ));
        }
        let expected_entry = parent_header.unwrap_or(self.graph.entry);
        if order
            .first()
            .is_some_and(|&item| head_of(items[item]) != expected_entry)
        {
            return Err(RecoveryRejection::at(
                expected_entry,
                RejectionReason::RegionBoundary,
            ));
        }
        // Collapse natural loops first, then give each forward merge to its
        // immediate dominator. Unique-entry children are emitted in their
        // branch arm instead of competing in a flat bytecode-PC ordering.
        let mut inline = vec![false; count];
        let mut has_inline_child = vec![false; count];
        let mut merges = vec![Vec::new(); count];
        for &item in order.iter().skip(1) {
            let mut dominator = self.analysis.dom.idom[head_of(items[item])].unwrap();
            while item_for[dominator] == item {
                dominator = self.analysis.dom.idom[dominator].unwrap();
            }
            let owner = item_for[dominator];
            if owner == usize::MAX {
                return Err(RecoveryRejection::at(
                    head_of(items[item]),
                    RejectionReason::RegionBoundary,
                ));
            }
            inline[item] = incoming[item] == 1
                && matches!(items[owner], Item::Block(block) if match self.graph.blocks[block].end {
                    FlowEnd::Multi(_) => false,
                    FlowEnd::Branch { then_target, else_target } => then_target != else_target,
                    _ => true,
                });
            if inline[item] {
                has_inline_child[owner] = true;
            } else {
                merges[owner].push(item);
            }
        }
        // A small handler-free leaf merge before an owner's final join forces
        // sibling paths to jump over it via an outer label. Emitting it inline
        // at its incoming edges removes both the label and its break scaffolding.
        let mut duplicated = vec![false; count];
        let bare_return = |item: usize| {
            matches!(items[item], Item::Block(b)
                if self.graph.blocks[b].statements_empty
                    && matches!(self.graph.blocks[b].end, FlowEnd::Return))
        };
        for owner in 0..count {
            if self.leaf_budget.remaining == 0 {
                break;
            }
            let Item::Block(owner_block) = items[owner] else {
                continue;
            };
            if merges[owner].len() < 2 {
                continue;
            }
            let last = merges[owner].len() - 1;
            let mut keep = vec![true; merges[owner].len()];
            for index in (0..last).rev() {
                let child = merges[owner][index];
                let Item::Block(block) = items[child] else {
                    continue;
                };
                // Only duplicate when a kept later merge actually needs a label
                // (an empty trailing return folds directly into `return;` without one).
                if !merges[owner][index + 1..]
                    .iter()
                    .enumerate()
                    .any(|(offset, &later)| keep[index + 1 + offset] && !bare_return(later))
                {
                    continue;
                }
                // Direct switch case targets use ordinary fallthrough instead of duplication.
                if matches!(
                    &self.graph.blocks[owner_block].end,
                    FlowEnd::Switch { cases, default }
                        if *default == block || cases.iter().any(|&(_, target)| target == block)
                ) {
                    continue;
                }
                let data = &self.graph.blocks[block];
                if !merges[child].is_empty() || has_inline_child[child] || !data.handlers.is_empty()
                {
                    continue;
                }
                // Only duplicate into direct, non-duplicated block transfers so
                // each block's emitted copy count matches its predecessor count.
                if !self.analysis.predecessors[block].iter().all(|&pred| {
                    !self.analysis.reachable[pred] || {
                        let source = item_for[pred];
                        source != usize::MAX
                            && !duplicated[source]
                            && matches!(items[source], Item::Block(b)
                                if !matches!(self.graph.blocks[b].end, FlowEnd::Multi(_)))
                    }
                }) {
                    continue;
                }
                let Some(cost) = data.duplication_cost else {
                    continue;
                };
                let FlowEnd::Goto(target) = data.end else {
                    continue;
                };
                let dest = item_for[target];
                if target == block
                    || (dest != usize::MAX
                        && (duplicated[dest] || !merges[owner][index + 1..].contains(&dest)))
                {
                    continue;
                }
                let copies = self.analysis.predecessors[block]
                    .iter()
                    .filter(|&&pred| self.analysis.reachable[pred])
                    .count();
                if self.leaf_budget.spend(block, cost, copies) {
                    inline[child] = true;
                    duplicated[child] = true;
                    keep[index] = false;
                }
            }
            let mut index = 0;
            merges[owner].retain(|_| {
                let retained = keep[index];
                index += 1;
                retained
            });
        }
        enum Work {
            Node(usize, Option<BlockId>),
            Code(usize, Option<BlockId>),
            Edge(BlockId, Option<BlockId>),
            Join(Vec<(BlockId, RegionId)>),
            Finish(BlockId, Option<RegionId>, Vec<BlockId>),
        }
        // Normal completion of this level takes the enclosing loop's update or backedge.
        let mut work = vec![Work::Node(order[0], continuation.or(parent_header))];
        let mut results: Vec<Vec<Stmt>> = Vec::new();
        while let Some(task) = work.pop() {
            match task {
                Work::Node(item, next) => {
                    let children = &merges[item];
                    let scopes: Vec<_> = children
                        .iter()
                        .map(|&child| {
                            let head = head_of(items[child]);
                            let region = self.region();
                            self.labels.insert(head, region);
                            (head, region)
                        })
                        .collect();
                    work.push(Work::Join(scopes));
                    for (index, &child) in children.iter().enumerate().rev() {
                        let follow = children
                            .get(index + 1)
                            .map(|&child| head_of(items[child]))
                            .or(next);
                        work.push(Work::Node(child, follow));
                    }
                    work.push(Work::Code(
                        item,
                        children
                            .first()
                            .map(|&child| head_of(items[child]))
                            .or(next),
                    ));
                }
                Work::Join(scopes) => {
                    let mut children = results
                        .split_off(results.len() - scopes.len() - 1)
                        .into_iter();
                    let mut body = children.next().unwrap();
                    for (index, ((head, region), mut child)) in
                        scopes.into_iter().zip(children).enumerate()
                    {
                        self.labels.remove(&head);
                        if index == 0
                            && let [Stmt::Basic(_), switch] = body.as_mut_slice()
                            && attach_case_entry(switch, self.graph, head, region, &mut child)
                        {
                            continue;
                        }
                        body = vec![Stmt::Label { region, body }];
                        body.extend(child);
                    }
                    results.push(body);
                }
                Work::Edge(target, next) => {
                    let item = item_for[target];
                    if item != usize::MAX && inline[item] {
                        work.push(Work::Node(item, next));
                    } else {
                        results.push(self.transfer(target, next)?);
                    }
                }
                Work::Code(item, next) => match items[item] {
                    Item::Loop(index) => {
                        let head = head_of(items[item]);
                        let region = self.region();
                        let continuation = self.owned_continuation(index);
                        let follow = match self.analysis.loops[index].exits.as_slice() {
                            [follow] => Some(*follow),
                            _ => self.analysis.loop_guard(self.graph, index).or(next),
                        };
                        self.scopes.push(LoopScope {
                            header: head,
                            region,
                            follow,
                            continuation,
                        });
                        let mut inner = self.level(Some(index))?;
                        self.scopes.pop();
                        if matches!(inner.last(), Some(Stmt::Continue { header }) if *header == head)
                        {
                            inner.pop();
                        }
                        let mut body = vec![Stmt::Loop {
                            region,
                            header: head,
                            continuation,
                            body: inner,
                        }];
                        if let Some(follow) = follow {
                            body.extend(self.transfer(follow, next)?);
                        }
                        results.push(body);
                    }
                    Item::Block(block) => {
                        let end = &self.graph.blocks[block].end;
                        let targets = match end {
                            FlowEnd::Switch { cases, default } => {
                                SwitchCase::by_target(cases, *default).into_keys().collect()
                            }
                            FlowEnd::Multi(exits) => {
                                exits.iter().map(|&(_, target)| target).collect()
                            }
                            FlowEnd::Branch {
                                then_target,
                                else_target,
                            } => vec![*then_target, *else_target],
                            _ => end.successors(),
                        };
                        let region = matches!(end, FlowEnd::Switch { .. }).then(|| self.region());
                        work.push(Work::Finish(block, region, targets.clone()));
                        for target in targets.into_iter().rev() {
                            work.push(Work::Edge(target, next));
                        }
                    }
                },
                Work::Finish(block, region, targets) => {
                    let mut arms = results.split_off(results.len() - targets.len()).into_iter();
                    let mut body = vec![Stmt::Basic(block)];
                    match &self.graph.blocks[block].end {
                        FlowEnd::Goto(_) => body.extend(arms.next().unwrap()),
                        FlowEnd::Return => body.push(Stmt::Return(block)),
                        FlowEnd::Throw => body.push(Stmt::Throw(block)),
                        FlowEnd::Unreachable => body.push(Stmt::Unreachable(block)),
                        FlowEnd::Multi(exits) => {
                            body = vec![Stmt::BoundRegion {
                                head: block,
                                exits: exits
                                    .iter()
                                    .zip(arms)
                                    .map(|(&(logical, _), body)| (logical, body))
                                    .collect(),
                            }];
                        }
                        FlowEnd::Branch { .. } => body.push(super::predicates::fold_if(
                            super::Predicate::Atom {
                                head: block,
                                negated: false,
                            },
                            arms.next().unwrap(),
                            arms.next().unwrap(),
                        )),
                        FlowEnd::Switch { cases, default } => {
                            let region = region.unwrap();
                            let cases = SwitchCase::by_target(cases, *default)
                                .into_iter()
                                .zip(arms)
                                .map(|((_, mut case), mut body)| {
                                    if super::can_complete(&body) {
                                        body.push(Stmt::Break { target: region });
                                    }
                                    case.body = body;
                                    case
                                })
                                .collect();
                            body.push(Stmt::Switch {
                                region,
                                head: block,
                                cases,
                            });
                        }
                    }
                    results.push(body);
                }
            }
        }
        debug_assert_eq!(results.len(), 1);
        Ok(results.pop().unwrap())
    }

    fn transfer(&self, target: BlockId, next: Option<BlockId>) -> RecoveryResult<Vec<Stmt>> {
        if Some(target) == next {
            return Ok(Vec::new());
        }
        for scope in self.scopes.iter().rev() {
            if target == scope.header || Some(target) == scope.continuation {
                return Ok(vec![Stmt::Continue {
                    header: scope.header,
                }]);
            }
            if Some(target) == scope.follow {
                return Ok(vec![Stmt::Break {
                    target: scope.region,
                }]);
            }
        }
        if let Some(&region) = self.labels.get(&target) {
            return Ok(vec![Stmt::Break { target: region }]);
        }
        Err(RecoveryRejection::at(
            target,
            RejectionReason::RegionBoundary,
        ))
    }

    fn owned_continuation(&self, index: usize) -> Option<BlockId> {
        let lp = &self.analysis.loops[index];
        let mut backedges = self.analysis.predecessors[lp.header]
            .iter()
            .copied()
            .filter(|&source| lp.contains(source));
        let latch = backedges.next()?;
        if backedges.next().is_some()
            || latch == lp.header
            || self.analysis.handler_entries[latch]
            || !self.graph.blocks[latch].is_loop_update
            || !self.graph.blocks[latch].handlers.is_empty()
            || !matches!(self.graph.blocks[latch].end, FlowEnd::Goto(target) if target == lp.header)
            || self.analysis.predecessors[latch]
                .iter()
                .any(|&source| self.analysis.reachable[source] && !lp.contains(source))
        {
            return None;
        }
        Some(latch)
    }
}

/// A switch case can also be the first dominator join when its predecessor
/// falls through into it. Publish that body under the actual bytecode key.
fn attach_case_entry(
    switch: &mut Stmt,
    graph: &FlowGraph,
    target: BlockId,
    join: RegionId,
    child: &mut Vec<Stmt>,
) -> bool {
    let Stmt::Switch {
        head,
        region: owner,
        cases,
    } = switch
    else {
        return false;
    };
    let FlowEnd::Switch {
        cases: keys,
        default,
    } = &graph.blocks[*head].end
    else {
        unreachable!()
    };
    let entry = if *default == target {
        cases.iter().position(|case| case.default)
    } else {
        keys.iter()
            .find(|(_, block)| *block == target)
            .and_then(|(key, _)| cases.iter().position(|case| case.keys.contains(key)))
    };
    let Some(entry) = entry else { return false };
    let owner = *owner;
    let exits = |case: &SwitchCase| matches!(case.body.last(), Some(Stmt::Break { target }) if *target == owner);
    if entry == 0
        || !matches!(cases[entry].body.as_slice(), [Stmt::Break { target }] if *target == owner)
        || !exits(&cases[entry - 1])
        || cases.iter().enumerate().any(|(i, case)| {
            let direct = exits(case);
            super::contains_break(&case.body, join)
                || super::contains_break(&case.body[..case.body.len() - usize::from(direct)], owner)
                || (i != entry && i != entry - 1 && direct)
        })
        || super::contains_break(child, owner)
    {
        return false;
    }
    cases[entry - 1].body.pop();
    if super::can_complete(child) {
        child.push(Stmt::Break { target: owner });
    }
    cases[entry].body = std::mem::take(child);
    true
}

pub(super) fn simplify(body: Vec<Stmt>) -> Vec<Stmt> {
    let mut result = Vec::new();
    for stmt in body {
        match stmt.map_bodies(simplify) {
            Stmt::Label { region, body } => result.extend(simplify_label(region, body)),
            other => result.push(other),
        }
    }
    result
}

/// Reduce one label after its children have already been normalized. Keeping
/// this separate from `simplify` avoids revisiting the full descendant tree at
/// every enclosing label in a shared-handler continuation ladder.
pub(super) fn simplify_label(region: RegionId, body: Vec<Stmt>) -> Vec<Stmt> {
    simplify_label_with_ir(region, body, None)
}

pub(super) fn simplify_label_with_ir(
    region: RegionId,
    mut body: Vec<Stmt>,
    costs: Option<&JoinCosts>,
) -> Vec<Stmt> {
    // A different arm may still need the label. Falling off a terminal
    // catch or conditional arm already reaches it, even in that case.
    let mut tails = vec![&mut body];
    while let Some(tail) = tails.pop() {
        if matches!(tail.last(), Some(Stmt::Break { target }) if *target == region) {
            tail.pop();
        } else if let Some(
            last @ (Stmt::Try { .. } | Stmt::If { .. } | Stmt::Synchronized { .. }),
        ) = tail.last_mut()
        {
            tails.extend(last.bodies_mut());
        }
    }
    if !super::contains_break(&body, region) {
        return body;
    }
    if let Some(threaded) = thread_tail(&body, region, Vec::new(), costs, 0) {
        return threaded;
    }
    vec![Stmt::Label { region, body }]
}

// Dominator emission already owns ordinary branch and switch bodies. Remaining
// labels come from shared joins and installed exception regions. Thread only a
// lexical continuation; never move following work into a loop or protected scope.
fn thread_tail(
    body: &[Stmt],
    region: RegionId,
    mut tail: Vec<Stmt>,
    costs: Option<&JoinCosts>,
    depth: usize,
) -> Option<Vec<Stmt>> {
    if depth > 128 {
        return None;
    }
    for statement in body.iter().rev() {
        if matches!(statement, Stmt::Break { target } if *target == region) {
            tail.clear();
            continue;
        }
        if !references_region(statement, region) {
            tail.insert(0, statement.clone());
            continue;
        }
        let mut statement = statement.clone();
        match &mut statement {
            Stmt::If {
                condition,
                then_body,
                else_body,
            } => {
                if !tail.is_empty()
                    && super::can_complete(then_body)
                    && super::can_complete(else_body)
                    && bounded_tail_calls(costs?, &tail, 2)? > 1
                {
                    return None;
                }
                let yes = thread_tail(then_body, region, tail.clone(), costs, depth + 1)?;
                let no = thread_tail(
                    else_body,
                    region,
                    std::mem::take(&mut tail),
                    costs,
                    depth + 1,
                )?;
                statement = super::predicates::fold_if(condition.clone(), yes, no);
            }
            Stmt::Switch {
                region: owner,
                cases,
                ..
            } => {
                if !tail.is_empty() {
                    if !cases.iter().any(|case| case.default)
                        || tail.iter().any(|s| references_region(s, *owner))
                    {
                        return None;
                    }
                    let owners: Vec<_> = cases
                        .iter()
                        .enumerate()
                        .filter_map(|(index, case)| {
                            super::contains_break(&case.body, *owner).then_some(index)
                        })
                        .collect();
                    let split = owners.len() > 1
                        && cases.iter().all(|case| !super::can_complete(&case.body))
                        && costs.and_then(|costs| bounded_tail_calls(costs, &tail, owners.len()))
                            .is_some_and(|calls| {
                                if calls <= 1 {
                                    return true;
                                }
                                // These direct exits become ordinary switch breaks.
                                let labeled_exits = cases.iter().filter(|case| {
                                    matches!(case.body.last(), Some(Stmt::Break { target }) if *target == region)
                                }).count();
                                calls * (owners.len() - 1) < labeled_exits
                            });
                    if split {
                        // Every case ends abruptly, so these copies are mutually
                        // exclusive. Append after the case's protected scopes;
                        // their handlers must never acquire the shared effects.
                        for &index in &owners {
                            let body = thread_tail(
                                &cases[index].body,
                                *owner,
                                Vec::new(),
                                costs,
                                depth + 1,
                            )?;
                            if !super::can_complete(&body) {
                                return None;
                            }
                            cases[index].body = body;
                            cases[index].body.extend(tail.iter().cloned());
                            if super::can_complete(&cases[index].body) {
                                cases[index].body.push(Stmt::Break { target: *owner });
                            }
                        }
                        tail.clear();
                    } else {
                        let mut owner_case = None;
                        for (index, case) in cases.iter().enumerate() {
                            let breaks = super::contains_break(&case.body, *owner);
                            let falls = super::can_complete(&case.body);
                            if breaks || index + 1 == cases.len() && falls {
                                if let Some(previous) = owner_case
                                    && cases[previous + 1..=index].iter().any(|case|
                                    !case.body.is_empty() && !matches!(case.body.as_slice(), [Stmt::Break { target }] if target == owner)) {
                                        return None;
                                }
                                if falls && index + 1 < cases.len() && !cases[index + 1..].iter().any(|case|
                                matches!(case.body.as_slice(), [Stmt::Break { target }] if target == owner)) {
                                return None;
                            }
                                if super::tree::walk(&case.body).any(|s| matches!(s,
                                Stmt::TryFinally { body, cleanup, .. } if !super::can_complete(cleanup) && super::contains_break(body, *owner))) {
                                return None;
                            }
                                owner_case = Some(index);
                            }
                        }
                        let index = owner_case?;
                        for case in &mut cases[..index] {
                            case.body =
                                thread_tail(&case.body, *owner, Vec::new(), costs, depth + 1)?;
                        }
                        cases[index].body =
                            thread_tail(&cases[index].body, *owner, Vec::new(), costs, depth + 1)?;
                        cases[index].body.append(&mut tail);
                        if super::can_complete(&cases[index].body) {
                            cases[index].body.push(Stmt::Break { target: *owner });
                        }
                    }
                }
                for case in cases {
                    rebind(&mut case.body, region, *owner)?;
                }
            }
            Stmt::Loop {
                region: owner,
                body,
                ..
            } if tail.is_empty() => rebind(body, region, *owner)?,
            Stmt::Label { .. } | Stmt::Try { .. } | Stmt::Synchronized { .. }
                if tail.is_empty() =>
            {
                for body in statement.bodies_mut() {
                    *body = thread_tail(body, region, Vec::new(), costs, depth + 1)?;
                }
            }
            Stmt::TryFinally { body, cleanup, .. }
                if tail.is_empty() && !super::contains_break(cleanup, region) =>
            {
                *body = thread_tail(body, region, Vec::new(), costs, depth + 1)?;
            }
            _ => return None,
        }
        tail.insert(0, statement);
    }
    Some(tail)
}

fn rebind(body: &mut [Stmt], from: RegionId, to: RegionId) -> Option<()> {
    for statement in body {
        if statement
            .binder()
            .is_some_and(|binder| binder.region() == from)
        {
            continue;
        }
        if matches!(statement, Stmt::Dispatch { .. })
            || statement
                .binder()
                .is_some_and(|binder| binder.region() == to)
                && references_region(statement, from)
        {
            return None;
        }
        if let Stmt::Break { target } = statement
            && *target == from
        {
            *target = to;
        }
        for body in statement.bodies_mut() {
            rebind(body, from, to)?;
        }
    }
    Some(())
}

fn bounded_tail_calls(costs: &JoinCosts, tail: &[Stmt], copies: usize) -> Option<usize> {
    let ir = costs.ir;
    let mut source = JoinCost::default();
    let mut cost = 0;
    for statement in tail {
        cost += match statement {
            Stmt::Break { .. } | Stmt::Continue { .. } => 1,
            Stmt::Basic(block) | Stmt::Statements { block, .. }
                if ir.blocks.contains_id(*block) =>
            {
                let scheduled = statement.scheduled(ir)?;
                let linear = super::duplication::linear_cost(ir, *block)?;
                costs.add(&mut source, *block, scheduled.statements, copies);
                usize::from(linear)
            }
            _ => return None,
        };
        if cost > super::duplication::BLOCK_COST_LIMIT {
            return None;
        }
    }
    let extra = cost * (copies - 1);
    (source.growth(cost * copies) <= 12 * copies && extra <= 512 && source.growth(extra) <= 32)
        .then_some(source.independent_calls)
}

/// A shared call can cost more argument spills than repeating the call at the
/// ends of independent switch arms. Keep it outside every arm's protected
/// children, and let source substitution fold the adjacent argument stores.
pub(super) fn inline_switch_arguments(
    ir: &MethodIr,
    body: &mut Vec<Stmt>,
    liveness: &std::cell::OnceCell<Option<crate::ir::scheduled_liveness::LocalLiveness>>,
) {
    let mut index = 0;
    while index + 1 < body.len() {
        let (before, after) = body.split_at_mut(index + 1);
        let Stmt::Switch { region, cases, .. } = &mut before[index] else {
            index += 1;
            continue;
        };
        if !argument_spills_pay_for_call(ir, cases, *region, &after[..1], liveness) {
            index += 1;
            continue;
        }
        let terminal = after
            .get(1)
            .filter(|s| matches!(s, Stmt::Return(_)))
            .cloned();
        for case in cases {
            if matches!(case.body.last(), Some(Stmt::Break { target }) if target == region) {
                case.body.pop();
                case.body.push(after[0].clone());
                case.body
                    .push(terminal.clone().unwrap_or(Stmt::Break { target: *region }));
            }
        }
        body.drain(index + 1..index + 2 + usize::from(terminal.is_some()));
        index += 1;
    }
}

fn argument_spills_pay_for_call(
    ir: &MethodIr,
    cases: &[SwitchCase],
    region: RegionId,
    tail: &[Stmt],
    liveness: &std::cell::OnceCell<Option<crate::ir::scheduled_liveness::LocalLiveness>>,
) -> bool {
    let [statement] = tail else { return false };
    let Some(scheduled) = statement.scheduled(ir) else {
        return false;
    };
    let [Statement::Eval(value)] = scheduled.statements else {
        return false;
    };
    if !matches!(ir.values[*value].kind, crate::ir::ValueKind::Call { .. })
        || !cases.iter().any(|case| case.default)
        || crate::ir::scheduled::statement_values(ir, &scheduled.statements[0])
            .take(13)
            .count()
            > 12
    {
        return false;
    }
    let mut reads = BTreeSet::new();
    local_effects::statement(ir, &scheduled.statements[0], false)
        .reads_before_writes(&mut reads, &mut BTreeSet::new());
    let mut handlers =
        crate::cfg::dispatch::effective(&ir.blocks[scheduled.block].handlers).peekable();
    if handlers.peek().is_some() {
        let Some(liveness) =
            liveness.get_or_init(|| crate::ir::scheduled_liveness::LocalLiveness::analyze(ir).ok())
        else {
            return false;
        };
        // A catch can observe argument storage after this call fails. Those
        // stores must remain visible, so copies cannot remove their spills and
        // would additionally widen Java's definite-assignment merge.
        if handlers.any(|handler| !reads.is_disjoint(&liveness.at_handler(ir, handler.target))) {
            return false;
        }
    }
    let mut owners = 0;
    for case in cases {
        if super::can_complete(&case.body) {
            return false;
        }
        let direct = matches!(case.body.last(), Some(Stmt::Break { target }) if *target == region);
        let prefix = &case.body[..case.body.len() - usize::from(direct)];
        if super::contains_break(prefix, region) {
            return false;
        }
        if !direct {
            continue;
        }
        owners += 1;
        let mut assigned = BTreeSet::new();
        'suffix: for statement in prefix.iter().rev() {
            let Some(scheduled) = statement.scheduled(ir) else {
                break;
            };
            for statement in scheduled.statements.iter().rev() {
                match statement {
                    Statement::Assign { local, value }
                        if reads.contains(local)
                            && super::continuations::pure_expression(ir, *value, false) =>
                    {
                        assigned.insert(*local);
                    }
                    _ => break 'suffix,
                }
            }
        }
        if assigned.len() < 2 {
            return false;
        }
    }
    owners >= 2
}

/// Find free transfers, respecting binders which reuse a private region ID.
fn references_region(statement: &Stmt, region: RegionId) -> bool {
    let mut pending = vec![statement];
    while let Some(statement) = pending.pop() {
        match statement {
            Stmt::Break { target } | Stmt::DispatchContinue { region: target, .. }
                if *target == region =>
            {
                return true;
            }
            Stmt::Dispatch { exits, .. } if exits.iter().any(|&(_, target)| target == region) => {
                return true;
            }
            _ => (),
        }
        if statement
            .binder()
            .is_none_or(|binder| binder.region() != region)
        {
            pending.extend(statement.bodies().flatten());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    const B0: crate::index::BlockId = crate::index::BlockId::from_index(0);
    const B1: crate::index::BlockId = crate::index::BlockId::from_index(1);
    const B2: crate::index::BlockId = crate::index::BlockId::from_index(2);
    const B3: crate::index::BlockId = crate::index::BlockId::from_index(3);
    const B4: crate::index::BlockId = crate::index::BlockId::from_index(4);
    const B5: crate::index::BlockId = crate::index::BlockId::from_index(5);
    use super::*;
    use crate::structure::{FlowBlock, Predicate};

    #[test]
    fn forward_decisions_share_the_tail_without_repeating_effects() {
        fn decision(head: usize, then_body: Vec<Stmt>) -> Stmt {
            Stmt::If {
                condition: Predicate::Atom {
                    head: BlockId::from_index(head),
                    negated: false,
                },
                then_body,
                else_body: vec![],
            }
        }
        fn execute(body: &[Stmt], bits: u32, trace: &mut Vec<usize>) -> Option<usize> {
            fn test(predicate: &Predicate, bits: u32) -> bool {
                match predicate {
                    Predicate::Atom { head, negated } => {
                        (bits & (1 << head.index()) != 0) != *negated
                    }
                    Predicate::And(terms) => terms.iter().all(|term| test(term, bits)),
                    Predicate::Or(terms) => terms.iter().any(|term| test(term, bits)),
                    Predicate::Select { condition, yes, no } => {
                        test(if test(condition, bits) { yes } else { no }, bits)
                    }
                }
            }
            for statement in body {
                let exit = match statement {
                    Stmt::Basic(block) => {
                        trace.push(block.index());
                        None
                    }
                    Stmt::Break { target } => Some(*target),
                    Stmt::If {
                        condition,
                        then_body,
                        else_body,
                    } => execute(
                        if test(condition, bits) {
                            then_body
                        } else {
                            else_body
                        },
                        bits,
                        trace,
                    ),
                    Stmt::Label { region, body } => {
                        execute(body, bits, trace).filter(|exit| exit != region)
                    }
                    _ => panic!("unexpected statement"),
                };
                if exit.is_some() {
                    return exit;
                }
            }
            None
        }
        let body = vec![
            Stmt::Basic(B0),
            decision(0, vec![Stmt::Basic(B1), Stmt::Break { target: 7 }]),
            Stmt::Basic(B2),
            decision(
                1,
                vec![Stmt::If {
                    condition: Predicate::Atom {
                        head: B2,
                        negated: false,
                    },
                    then_body: vec![Stmt::Basic(B3), Stmt::Break { target: 7 }],
                    else_body: vec![Stmt::Break { target: 7 }],
                }],
            ),
            Stmt::Basic(B4),
            decision(3, vec![Stmt::Break { target: 7 }]),
            Stmt::Basic(B5),
        ];
        let original = vec![Stmt::Label { region: 7, body }];
        let recovered = simplify(original.clone());
        assert!(!super::super::contains_break(&recovered, 7));
        assert!(!matches!(recovered.first(), Some(Stmt::Label { .. })));
        for bits in 0..16 {
            let mut expected = vec![];
            let mut actual = vec![];
            assert_eq!(
                execute(&original, bits, &mut expected),
                execute(&recovered, bits, &mut actual)
            );
            assert_eq!(expected, actual, "branch choices {bits:04b}");
        }
    }

    #[test]
    fn consecutive_forward_regions_do_not_accumulate_lexical_depth() {
        let count = 4096;
        let mut blocks = Vec::with_capacity(count * 2 + 1);
        for index in 0..count {
            for end in [
                FlowEnd::Branch {
                    then_target: BlockId::from_index(index * 2 + 2),
                    else_target: BlockId::from_index(index * 2 + 1),
                },
                FlowEnd::Goto(BlockId::from_index(index * 2 + 2)),
            ] {
                blocks.push(FlowBlock {
                    pc: blocks.len() as u32,
                    statements_empty: false,
                    duplication_cost: None,
                    is_loop_update: false,
                    end,
                    may_throw: false,
                    handlers: Vec::new(),
                });
            }
        }
        blocks.push(FlowBlock {
            pc: blocks.len() as u32,
            statements_empty: false,
            duplication_cost: None,
            is_loop_update: false,
            end: FlowEnd::Return,
            may_throw: false,
            handlers: Vec::new(),
        });
        let graph = FlowGraph {
            entry: B0,
            blocks: blocks.into(),
        };
        let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
        let mut pending = vec![(&body, 0)];
        while let Some((body, depth)) = pending.pop() {
            assert!(depth <= 2, "unrelated branches share a lexical scope");
            for statement in body {
                match statement {
                    Stmt::If {
                        then_body,
                        else_body,
                        ..
                    } => {
                        pending.push((then_body, depth + 1));
                        pending.push((else_body, depth + 1));
                    }
                    Stmt::Label { body, .. } => pending.push((body, depth + 1)),
                    _ => (),
                }
            }
        }
    }
}
