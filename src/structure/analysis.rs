use super::{BlockId, FlowEnd, FlowGraph};
pub(super) use crate::cfg::Dominators;
use crate::index::IdVec;
use crate::ir::MethodIr;
use std::cell::OnceCell;

/// Cleanup and lexical catch proofs query the same immutable scheduled method.
pub(super) struct MethodAnalysis<'a> {
    pub(super) ir: &'a MethodIr,
    pub(super) method: Option<crate::program::MethodFacts<'a>>,
    pub(super) available: OnceCell<crate::ir::AvailableCopies>,
    fields: crate::program::FieldResolution,
}

impl<'a> MethodAnalysis<'a> {
    pub fn new(ir: &'a MethodIr, method: Option<crate::program::MethodFacts<'a>>) -> Self {
        Self {
            ir,
            method,
            available: OnceCell::new(),
            fields: Default::default(),
        }
    }

    pub(super) fn available(&self) -> &crate::ir::AvailableCopies {
        self.available
            .get_or_init(|| crate::ir::AvailableCopies::analyze(self.ir))
    }

    /// Refine field failures only for exception families relevant to the query.
    /// The flow graph retains its original throwing blocks for ownership.
    pub(super) fn may_throw_at(
        &self,
        failure: crate::ir::failures::Failure<'_>,
        point: (BlockId, usize),
        errors: bool,
        runtime: impl Fn(&'static str) -> bool,
    ) -> bool {
        use crate::ir::failures::{Failure, NULL_POINTER};
        match failure {
            Failure::Runtime(ty) => runtime(ty),
            Failure::StringResolution | Failure::TypeResolution(_) => errors,
            Failure::Unknown => true,
            Failure::Field(access) => {
                if let Some(value) = access.receiver
                    && runtime(NULL_POINTER)
                    && !self.ir.is_this(value)
                    && !self.ir.values[value].local.is_some_and(|local| {
                        self.available().non_null_operand(point.0, point.1, local)
                    })
                {
                    return true;
                }
                let Some(method) = self.method else {
                    return true;
                };
                // A foreign static may run its initializer. Keep its effects
                // unknown until a successful active use is established.
                (errors || access.receiver.is_none() && !method.own_declared_static(access.field))
                    && method
                        .ready_field(self.ir, &access, point, &self.fields)
                        .is_none()
            }
        }
    }
}

pub(super) struct Analysis {
    pub dom: Dominators,
    pub successors: IdVec<BlockId, Vec<BlockId>>,
    pub predecessors: IdVec<BlockId, Vec<BlockId>>,
    pub handler_entries: IdVec<BlockId, bool>,
    pub reachable: IdVec<BlockId, bool>,
    pub loops: Vec<LoopRegion>,
    pub loop_at: IdVec<BlockId, Option<usize>>,
}

#[derive(Clone, Debug)]
pub(super) struct LoopRegion {
    pub header: BlockId,
    pub nodes: Vec<BlockId>,
    pub exits: Vec<BlockId>,
    pub parent: Option<usize>,
}

impl LoopRegion {
    pub fn contains(&self, block: BlockId) -> bool {
        self.nodes.binary_search(&block).is_ok()
    }
}

pub(super) fn validate(graph: &FlowGraph) -> crate::Result<()> {
    anyhow::ensure!(
        graph.blocks.is_empty() || graph.blocks.contains_id(graph.entry),
        "control-flow entry is out of range"
    );
    for (id, block) in graph.blocks.iter_enumerated() {
        for target in block.end.successors() {
            anyhow::ensure!(
                graph.blocks.contains_id(target),
                "block {id} targets missing block {target}"
            );
        }
        for handler in &block.handlers {
            anyhow::ensure!(
                graph.blocks.contains_id(handler.target),
                "block {id} targets missing exception handler {}",
                handler.target
            );
        }
    }
    Ok(())
}

impl Analysis {
    pub fn new(graph: &FlowGraph) -> Self {
        let n = graph.blocks.len();
        let successors: IdVec<BlockId, _> = graph
            .blocks
            .iter()
            .map(|block| block.end.successors())
            .collect();
        let mut predecessors: IdVec<BlockId, _> = vec![Vec::new(); n].into();
        for (source, targets) in successors.iter_enumerated() {
            for &target in targets {
                predecessors[target].push(source);
            }
        }
        let dom = Dominators::new(&successors, &predecessors, graph.entry);
        let reachable: IdVec<BlockId, _> = dom.idom.iter().map(Option::is_some).collect();

        let mut by_header: IdVec<BlockId, Vec<BlockId>> = vec![Vec::new(); n].into();
        for (tail, targets) in successors.iter_enumerated() {
            if reachable[tail] {
                for &header in targets {
                    if dom.dominates(header, tail) {
                        by_header[header].push(tail);
                    }
                }
            }
        }
        let mut loops = Vec::new();
        let mut loop_at: IdVec<BlockId, _> = vec![None; n].into();
        let mut marked: IdVec<BlockId, _> = vec![usize::MAX; n].into();
        for (header, nodes) in by_header.iter_enumerated_mut() {
            if nodes.is_empty() {
                continue;
            }
            // All latches share the header's natural loop. Walk their union once.
            let mut pending = std::mem::take(nodes);
            marked[header] = header.index();
            nodes.push(header);
            while let Some(node) = pending.pop() {
                if marked[node] == header.index() || !dom.dominates(header, node) {
                    continue;
                }
                marked[node] = header.index();
                nodes.push(node);
                pending.extend(predecessors[node].iter().copied());
            }
            nodes.sort_unstable();
            let mut exits = Vec::new();
            for &node in nodes.iter() {
                for &target in &successors[node] {
                    if nodes.binary_search(&target).is_err() {
                        exits.push(target);
                    }
                }
            }
            exits.sort_unstable();
            exits.dedup();
            loop_at[header] = Some(loops.len());
            loops.push(LoopRegion {
                header,
                nodes: std::mem::take(nodes),
                exits,
                parent: None,
            });
        }
        for index in 0..loops.len() {
            loops[index].parent = (0..loops.len())
                .filter(|&other| {
                    other != index
                        && loops[other].nodes.len() > loops[index].nodes.len()
                        && loops[other].contains(loops[index].header)
                })
                .min_by_key(|&other| loops[other].nodes.len());
        }
        let mut handler_entries: IdVec<BlockId, _> = vec![false; n].into();
        if graph.blocks.iter().any(|block| !block.handlers.is_empty()) {
            for source in reachable_with_handlers(graph) {
                for handler in &graph.blocks[source].handlers {
                    handler_entries[handler.target] = true;
                }
            }
        }
        let mut result = Self {
            dom,
            successors,
            predecessors,
            handler_entries,
            reachable,
            loops,
            loop_at,
        };
        // Natural backedges omit one-shot exit work. Own that work up to the
        // common continuation. When every exit terminates independently, there
        // is no real follow: those terminal arms still belong inside the loop.
        // Topological order alone cannot identify this ownership.
        let postdom = OnceCell::new();
        // An inner loop may own exit work only after its enclosing loop has
        // claimed it. Bottom-tested loops often have headers in reverse PC order.
        let mut order: Vec<_> = (0..result.loops.len()).collect();
        order.sort_unstable_by_key(|&i| result.dom.preorder[result.loops[i].header]);
        for index in order {
            let lp = &result.loops[index];
            if lp.exits.len() < 2 {
                continue;
            }
            let guard = result.loop_guard(graph, index);
            let follow = postdom
                .get_or_init(|| result.postdominators())
                .common(lp.exits.iter().copied())
                .filter(|&common| graph.blocks.contains_id(common))
                .or(guard);
            if follow.is_some_and(|follow| lp.contains(follow)) {
                continue;
            }
            // The guard's normal continuation stays outside the loop even
            // when it contains work before the shared follow (for example a
            // second search). That does not prevent owning an independent
            // successful exit. Keep both destinations as boundaries: lexical
            // recovery can express success as an outward break and exhaustion
            // as ordinary loop completion, without detaching the success work.
            let mut enclosing = Vec::new();
            let mut parent = lp.parent;
            while let Some(index) = parent {
                let outer = &result.loops[index];
                enclosing.push(outer.header);
                enclosing.extend_from_slice(&outer.exits);
                parent = outer.parent;
            }
            let nodes = result.exit_region(graph, index, |node| {
                Some(node) == follow || Some(node) == guard || enclosing.contains(&node)
            });
            let parent = result.loops[index].parent;
            for (other, child) in result.loops.iter_mut().enumerate() {
                if other != index
                    && child.parent == parent
                    && nodes.binary_search(&child.header).is_ok()
                {
                    child.parent = Some(index);
                }
            }
            result.loops[index].nodes.extend(nodes);
            result.loops[index].nodes.sort_unstable();
            let lp = &result.loops[index];
            let mut exits: Vec<_> = lp
                .nodes
                .iter()
                .flat_map(|&node| result.successors[node].iter().copied())
                .filter(|&target| !lp.contains(target))
                .collect();
            exits.sort_unstable();
            exits.dedup();
            result.loops[index].exits = exits;
        }
        result
    }

    fn postdominators(&self) -> Dominators {
        // All real exits share a synthetic successor. Non-terminating sink SCCs
        // also reach it for analysis only, so an infinite arm never accidentally
        // postdominates code on a returning arm.
        let virtual_exit = self.successors.next_id();
        let mut reverse = self.predecessors.clone();
        let mut forward = self.successors.clone();
        reverse.push(Vec::new());
        forward.push(Vec::new());
        let mut reaches_exit: IdVec<BlockId, _> = vec![false; self.successors.len()].into();
        let mut pending = Vec::new();
        for (id, targets) in self.successors.iter_enumerated() {
            if targets.is_empty() && self.reachable[id] {
                pending.push(id);
                reverse[virtual_exit].push(id);
                forward[id].push(virtual_exit);
            }
        }
        while let Some(id) = pending.pop() {
            if std::mem::replace(&mut reaches_exit[id], true) {
                continue;
            }
            pending.extend(self.predecessors[id].iter().copied());
        }
        for id in self.successors.ids() {
            if self.reachable[id] && !reaches_exit[id] {
                reverse[virtual_exit].push(id);
                forward[id].push(virtual_exit);
            }
        }
        Dominators::new(&reverse, &forward, virtual_exit)
    }

    pub(super) fn loop_guard(&self, graph: &FlowGraph, index: usize) -> Option<BlockId> {
        let lp = &self.loops[index];
        let exit = |block: BlockId| {
            let FlowEnd::Branch {
                then_target,
                else_target,
            } = graph.blocks[block].end
            else {
                return None;
            };
            match (lp.contains(then_target), lp.contains(else_target)) {
                (true, false) => Some(else_target),
                (false, true) => Some(then_target),
                _ => None,
            }
        };
        exit(lp.header).or_else(|| {
            lp.nodes
                .iter()
                .copied()
                .filter(|&node| self.successors[node].contains(&lp.header))
                .find_map(exit)
        })
    }

    /// Own the maximal safe part of the exit corridors. An opaque or cyclic
    /// exit stays outside without ejecting unrelated terminal arms. Every owned
    /// node remains dominated by the header and has no outside incoming edge.
    fn exit_region(
        &self,
        graph: &FlowGraph,
        index: usize,
        boundary: impl Fn(BlockId) -> bool,
    ) -> Vec<BlockId> {
        let lp = &self.loops[index];
        // A subsequent natural loop can be part of a successful exit arm.
        // Its backedges are certified already; admit or reject the whole loop
        // and its nested children, never a fragment of its cyclic body.
        let mut group: IdVec<BlockId, Option<usize>> = vec![None; graph.blocks.len()].into();
        for (other, child) in self.loops.iter().enumerate() {
            if other != index
                && child.parent == lp.parent
                && self.dom.dominates(lp.header, child.header)
            {
                for &node in &child.nodes {
                    group[node] = Some(other);
                }
            }
        }
        let mut candidate: IdVec<BlockId, _> = vec![false; graph.blocks.len()].into();
        let mut pending = lp.exits.clone();
        while let Some(node) = pending.pop() {
            if candidate[node]
                || boundary(node)
                || lp.contains(node)
                || !self.dom.dominates(lp.header, node)
                || self.handler_entries[node]
                || self.loop_at[node].is_some() && group[node].is_none()
                || lp
                    .parent
                    .is_some_and(|parent| !self.loops[parent].contains(node))
                || graph.blocks[node].may_throw
                    && graph.blocks[node].handlers != graph.blocks[lp.header].handlers
                || matches!(
                    graph.blocks[node].end,
                    FlowEnd::Multi(_) | FlowEnd::Unreachable
                )
            {
                continue;
            }
            candidate[node] = true;
            pending.extend(self.successors[node].iter().copied());
        }
        // Ignoring certified natural backedges leaves the forward DAG. Any
        // remaining cycle and its downstream nodes stay outside this owner.
        let mut incoming: IdVec<BlockId, usize> = self
            .predecessors
            .iter_enumerated()
            .map(|(node, sources)| {
                sources
                    .iter()
                    .filter(|&&source| candidate[source] && !self.dom.dominates(node, source))
                    .count()
            })
            .collect();
        let mut pending: Vec<_> = graph
            .blocks
            .ids()
            .filter(|&node| candidate[node] && incoming[node] == 0)
            .collect();
        let mut acyclic: IdVec<BlockId, _> = vec![false; graph.blocks.len()].into();
        while let Some(node) = pending.pop() {
            acyclic[node] = true;
            for &target in &self.successors[node] {
                if candidate[target] && !self.dom.dominates(target, node) {
                    incoming[target] -= 1;
                    if incoming[target] == 0 {
                        pending.push(target);
                    }
                }
            }
        }
        candidate = acyclic;
        let mut pending: Vec<_> = graph
            .blocks
            .ids()
            .filter(|&node| {
                candidate[node]
                    && self.predecessors[node].iter().any(|&source| {
                        self.reachable[source] && !lp.contains(source) && !candidate[source]
                    })
            })
            .collect();
        for (other, child) in self.loops.iter().enumerate() {
            if group[child.header] == Some(other)
                && child.nodes.iter().any(|&node| !candidate[node])
            {
                pending.extend(child.nodes.iter().copied().filter(|&node| candidate[node]));
            }
        }
        while let Some(node) = pending.pop() {
            if std::mem::replace(&mut candidate[node], false) {
                if let Some(other) = group[node] {
                    pending.extend(
                        self.loops[other]
                            .nodes
                            .iter()
                            .copied()
                            .filter(|&node| candidate[node]),
                    );
                }
                pending.extend(
                    self.successors[node]
                        .iter()
                        .copied()
                        .filter(|&target| candidate[target]),
                );
            }
        }
        graph.blocks.ids().filter(|&node| candidate[node]).collect()
    }
}

pub(super) fn reachable_with_handlers(graph: &FlowGraph) -> Vec<BlockId> {
    reachability_with_handlers(graph)
        .into_iter_enumerated()
        .filter_map(|(node, seen)| seen.then_some(node))
        .collect()
}

pub(super) fn reachability_with_handlers(graph: &FlowGraph) -> IdVec<BlockId, bool> {
    let mut seen: IdVec<BlockId, _> = vec![false; graph.blocks.len()].into();
    let mut pending = vec![graph.entry];
    while let Some(node) = pending.pop() {
        if std::mem::replace(&mut seen[node], true) {
            continue;
        }
        pending.extend(graph.blocks[node].end.successors());
        for handler in crate::cfg::dispatch::effective(&graph.blocks[node].handlers)
            .filter(|_| graph.blocks[node].may_throw)
        {
            pending.push(handler.target);
        }
    }
    seen
}
