//! Scheduled occurrences, rather than printable locals, are the semantic graph.
//! A local read is connected to the definitions which can reach that exact read.
//! Embedded writes and exceptional exits retain Java's evaluation order.
use super::Site;
use crate::classfile::JvmType;
use crate::hash::HashSet;
use crate::index::IdVec;
use crate::ir::{
    self, BinaryOp, BlockId, CompareOp, Literal, LocalId, Member, MethodIr, ValueId, ValueKind,
    ValueUse,
    execution::{Boundary, Evaluator, Fold, Operation},
};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::{borrow::Cow, rc::Rc};

pub(super) type NodeId = usize;

/// Allocation and delegation invoke the same constructor contract, but only an
/// allocation owns a new object. The distinction survives invocation lowering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Receiver {
    Static,
    Value(NodeId),
    New,
}
impl Receiver {
    pub fn value(self) -> Option<NodeId> {
        match self {
            Self::Value(node) => Some(node),
            Self::Static | Self::New => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Op {
    Unknown,
    Parameter(usize),
    Literal(Literal),
    Read {
        local: LocalId,
        sources: BTreeSet<NodeId>,
    },
    Copy(NodeId),
    Select {
        left: NodeId,
        right: NodeId,
        comparison: CompareOp,
        yes: NodeId,
        no: NodeId,
    },
    Binary {
        op: BinaryOp,
        left: NodeId,
        right: NodeId,
    },
    Cast {
        value: NodeId,
        ty: JvmType,
    },
    Field(Member),
    ArrayLoad {
        array: NodeId,
        index: NodeId,
    },
    ArrayLength(NodeId),
    Call {
        method: Member,
        receiver: Receiver,
        args: Vec<NodeId>,
        offset: u32,
    },
    Array {
        elements: Vec<NodeId>,
    },
    PutField {
        field: Member,
        value: NodeId,
        pc: Option<u32>,
    },
    Store {
        array: NodeId,
        index: NodeId,
        value: NodeId,
    },
    Return(NodeId),
    Compare {
        left: NodeId,
        right: NodeId,
        op: CompareOp,
    },
    Switch {
        block: BlockId,
        value: NodeId,
    },
    /// An operation observes a reference without forwarding its string meaning.
    Observe(NodeId),
    Write(LocalId, NodeId),
    Throw,
    /// A completed array access constrains only its normal continuation.
    Index(NodeId),
    Choose {
        left: NodeId,
        right: NodeId,
        op: CompareOp,
        yes: Vec<NodeId>,
        no: Vec<NodeId>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub value: Option<ValueId>,
    pub root: bool,
    pub site: Site,
    pub ty: JvmType,
    pub op: Op,
    pub guards: Guards,
    pub reachable: bool,
}

/// Evaluation occurrences are indexed by the original block. Its terminator
/// and handler edges remain owned by MethodIr.
#[derive(Debug)]
struct Block {
    events: Vec<NodeId>,
    inputs: Vec<NodeId>,
}

/// A pure, captured value and an optional low-bit observation of that value.
/// Different evaluations of a field or call deliberately have distinct roots.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum KeyRoot {
    Value(NodeId),
    Local(LocalId, BTreeSet<NodeId>),
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Key {
    pub root: KeyRoot,
    pub mask: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Guard {
    pub key: Key,
    pub relation: u8,
    pub number: i64,
    dependencies: BTreeSet<LocalId>,
}

type Definitions = IdVec<LocalId, Rc<BTreeSet<NodeId>>>;
// Branch snapshots share individual facts as well as unchanged sets. A fact
// can carry the full set of definitions of a local used in a comparison.
type Guards = Rc<BTreeSet<Rc<Guard>>>;

// Block entries, exceptional edges and expression occurrences share snapshots.
// A write detaches only the definitions or guards it actually changes.
#[derive(Clone, PartialEq, Eq)]
enum State {
    Definitions(Definitions),
    Guards(Guards),
}

impl State {
    fn join(&mut self, other: &Self) -> bool {
        match (self, other) {
            (Self::Definitions(current), Self::Definitions(incoming)) => {
                let mut changed = false;
                for (local, definitions) in current.iter_enumerated_mut() {
                    let other = &incoming[local];
                    if !Rc::ptr_eq(definitions, other) && !other.is_subset(definitions) {
                        Rc::make_mut(definitions).extend(other.iter().copied());
                        changed = true;
                    }
                }
                changed
            }
            (Self::Guards(current), Self::Guards(incoming)) => {
                if Rc::ptr_eq(current, incoming) || current.is_subset(incoming) {
                    return false;
                }
                Rc::make_mut(current).retain(|guard| incoming.contains(guard));
                true
            }
            _ => unreachable!("cannot join different semantic-flow passes"),
        }
    }
}

#[derive(Default)]
pub(super) struct Graph {
    empty_guards: Guards,
    pub nodes: Vec<Node>,
    pub parameters: BTreeMap<usize, NodeId>,
}

impl Graph {
    pub fn build(ir: &MethodIr) -> Self {
        let mut graph = Self::default();
        // Every uninitialized entry is explicit uncertainty; the empty set is
        // reserved for a not-yet-reached dataflow edge.
        let unknown = graph.add(
            None,
            true,
            Site {
                block: ir.entry,
                statement: 0,
            },
            JvmType::Int,
            Op::Unknown,
        );
        graph.nodes[unknown].reachable = true;
        let unknown_definitions = Rc::new(BTreeSet::from([unknown]));
        let mut definitions: IdVec<LocalId, _> = vec![unknown_definitions; ir.locals.len()].into();
        for &value in &ir.parameters {
            let op = match ir.values[value].kind {
                ValueKind::Parameter {
                    index: Some(index), ..
                } => Op::Parameter(index),
                _ => Op::Unknown,
            };
            let node = graph.add(
                Some(value),
                true,
                Site {
                    block: ir.entry,
                    statement: 0,
                },
                ir.values[value].ty.clone(),
                op,
            );
            graph.nodes[node].reachable = true;
            if let Op::Parameter(index) = graph.nodes[node].op {
                graph.parameters.insert(index, node);
            }
            if let Some(local) = ir.values[value].local {
                definitions[local] = Rc::new(BTreeSet::from([node]));
            }
        }
        let blocks = Occurrences {
            ir,
            graph: &mut graph,
            site: Site {
                block: ir.entry,
                statement: 0,
            },
        }
        .build();
        graph.connect(ir, &blocks, definitions, Rc::clone(&graph.empty_guards));
        graph
    }

    fn add(
        &mut self,
        value: Option<ValueId>,
        root: bool,
        site: Site,
        ty: JvmType,
        op: Op,
    ) -> NodeId {
        let node = self.nodes.len();
        self.nodes.push(Node {
            value,
            root,
            site,
            ty,
            op,
            guards: Rc::clone(&self.empty_guards),
            reachable: false,
        });
        node
    }

    fn effect(&mut self, site: Site, op: Op, events: &mut Vec<NodeId>) {
        let node = self.add(None, true, site, JvmType::Void, op);
        events.push(node);
    }

    fn connect(
        &mut self,
        ir: &MethodIr,
        blocks: &IdVec<BlockId, Block>,
        definitions: Definitions,
        guards: Guards,
    ) {
        // Visit forward predecessors before their joins. Repeatedly propagating
        // partial sets down a long branch is particularly costly for definitions.
        let postorder = crate::cfg::postorder(blocks.len(), ir.entry, |id| {
            let block = &ir.blocks[id];
            block
                .terminator
                .successors()
                .into_iter()
                .chain(crate::cfg::dispatch::effective(&block.handlers).map(|h| h.target))
        });
        let mut priority: IdVec<BlockId, _> = vec![0; blocks.len()].into();
        for (rank, block) in postorder.into_iter().enumerate() {
            priority[block] = rank;
        }
        self.solve(ir, blocks, State::Definitions(definitions), &priority);
        // Guard keys use the complete reaching definitions at each read.
        self.solve(ir, blocks, State::Guards(guards), &priority);
    }

    fn solve(
        &mut self,
        ir: &MethodIr,
        blocks: &IdVec<BlockId, Block>,
        initial: State,
        priority: &IdVec<BlockId, usize>,
    ) {
        let mut entries: IdVec<BlockId, Option<State>> = vec![None; blocks.len()].into();
        entries[ir.entry] = Some(initial);
        let mut queue = BinaryHeap::from([(priority[ir.entry], ir.entry)]);
        let mut queued: IdVec<BlockId, bool> = vec![false; blocks.len()].into();
        queued[ir.entry] = true;
        while let Some((_, block)) = queue.pop() {
            queued[block] = false;
            let mut state = entries[block].as_ref().unwrap().clone();
            let mut exceptional = None;
            self.replay(
                &blocks[block].events,
                &mut state,
                (!ir.blocks[block].handlers.is_empty()).then_some(&mut exceptional),
            );
            let mut propagate = |target, state: Cow<'_, State>| {
                let changed = if let Some(current) = &mut entries[target] {
                    current.join(&state)
                } else {
                    entries[target] = Some(state.into_owned());
                    true
                };
                if changed && !queued[target] {
                    queued[target] = true;
                    queue.push((priority[target], target));
                }
            };
            let inputs = &blocks[block].inputs;
            match &ir.blocks[block].terminator {
                ir::Terminator::Goto(target) => propagate(*target, Cow::Owned(state)),
                ir::Terminator::Branch {
                    condition,
                    then_target: yes,
                    else_target: no,
                } => {
                    let [left, right] = inputs[..] else {
                        unreachable!()
                    };
                    let op = condition.op;
                    if matches!(state, State::Definitions(_)) {
                        // Only guards differ by edge; reaching definitions can
                        // join an existing successor without a temporary copy.
                        propagate(*yes, Cow::Borrowed(&state));
                        propagate(*no, Cow::Owned(state));
                    } else {
                        let mut other = state.clone();
                        self.assume(&mut state, left, right, op);
                        self.assume(&mut other, left, right, op.inverted());
                        propagate(*yes, Cow::Owned(state));
                        propagate(*no, Cow::Owned(other));
                    }
                }
                ir::Terminator::Switch { cases, default, .. } => {
                    let value = inputs[0];
                    for &(number, target) in cases {
                        let arm = if let State::Guards(guards) = &state {
                            let mut guards = guards.clone();
                            self.assume_number(
                                &mut guards,
                                value,
                                i64::from(number),
                                CompareOp::Eq,
                            );
                            Cow::Owned(State::Guards(guards))
                        } else {
                            Cow::Borrowed(&state)
                        };
                        propagate(target, arm);
                    }
                    if let State::Guards(guards) = &mut state {
                        for &(number, _) in cases {
                            self.assume_number(guards, value, i64::from(number), CompareOp::Ne);
                        }
                    }
                    propagate(*default, Cow::Owned(state));
                }
                _ => {}
            }
            if let Some(state) = exceptional {
                for handler in crate::cfg::dispatch::effective(&ir.blocks[block].handlers) {
                    propagate(handler.target, Cow::Borrowed(&state));
                }
            }
        }
    }

    fn replay(
        &mut self,
        events: &[NodeId],
        state: &mut State,
        mut exceptional: Option<&mut Option<State>>,
    ) {
        for &node in events {
            match &self.nodes[node].op {
                Op::Write(local, value) => match state {
                    State::Definitions(definitions) => {
                        definitions[*local] = Rc::new(BTreeSet::from([*value]));
                    }
                    State::Guards(guards) => {
                        if guards
                            .iter()
                            .any(|guard| guard.dependencies.contains(local))
                        {
                            Rc::make_mut(guards)
                                .retain(|guard| !guard.dependencies.contains(local));
                        }
                    }
                },
                Op::Throw => {
                    if let Some(exceptional) = exceptional.as_deref_mut() {
                        if let Some(current) = exceptional {
                            current.join(state);
                        } else {
                            *exceptional = Some(state.clone());
                        }
                    }
                }
                Op::Index(index) => {
                    if let State::Guards(guards) = state {
                        let index = *index;
                        let mut checked = Rc::default();
                        self.assume_number(&mut checked, index, 0, CompareOp::Ge);
                        self.assume_number(&mut checked, index, i64::from(i32::MAX), CompareOp::Lt);
                        // Bounds describe this successful access itself too.
                        Rc::make_mut(&mut self.nodes[index].guards).extend(checked.iter().cloned());
                        Rc::make_mut(guards).extend(checked.iter().cloned());
                    }
                }
                Op::Choose {
                    left,
                    right,
                    op,
                    yes,
                    no,
                } => {
                    let (left, right, op, yes, no) = (*left, *right, *op, yes.clone(), no.clone());
                    let mut other = state.clone();
                    self.assume(state, left, right, op);
                    self.assume(&mut other, left, right, op.inverted());
                    self.replay(&yes, state, exceptional.as_deref_mut());
                    self.replay(&no, &mut other, exceptional.as_deref_mut());
                    state.join(&other);
                }
                _ => (),
            }
            self.nodes[node].reachable = true;
            match state {
                State::Definitions(definitions) => {
                    if let Op::Read { local, sources } = &mut self.nodes[node].op {
                        sources.extend(definitions[*local].iter().copied());
                    }
                }
                State::Guards(guards) => self.nodes[node].guards = guards.clone(),
            }
        }
    }

    fn assume(&self, state: &mut State, left: NodeId, right: NodeId, op: CompareOp) {
        let State::Guards(guards) = state else {
            return;
        };
        if let Some(number) = self.integer(right) {
            self.assume_number(guards, left, number, op);
        } else if let Some(number) = self.integer(left) {
            self.assume_number(guards, right, number, op.reversed());
        } else if !matches!(op, CompareOp::Eq | CompareOp::Ne) {
            // Even an unknown limit has JVM-width endpoints. In particular,
            // i < limit proves that incrementing an int i by one cannot wrap.
            // Narrow parameter descriptors are not runtime narrowing operations.
            for (value, peer, relation) in [(left, right, op), (right, left, op.reversed())] {
                let (min, max) = if self.nodes[peer].ty == JvmType::Long {
                    (i64::MIN, i64::MAX)
                } else if matches!(self.nodes[peer].op, Op::ArrayLength(_)) {
                    (0, i64::from(i32::MAX))
                } else {
                    (i64::from(i32::MIN), i64::from(i32::MAX))
                };
                let endpoint = match relation {
                    CompareOp::Lt | CompareOp::Le => max,
                    CompareOp::Gt | CompareOp::Ge => min,
                    _ => unreachable!(),
                };
                self.assume_number(guards, value, endpoint, relation);
            }
        }
    }

    fn assume_number(&self, guards: &mut Guards, node: NodeId, number: i64, op: CompareOp) {
        if let Some(key) = self.key(node) {
            let mut dependencies = BTreeSet::new();
            self.dependencies(node, &mut dependencies, &mut HashSet::default());
            Rc::make_mut(guards).insert(Rc::new(Guard {
                key,
                relation: relation(op),
                number,
                dependencies,
            }));
        }
    }

    fn dependencies(
        &self,
        node: NodeId,
        result: &mut BTreeSet<LocalId>,
        visiting: &mut HashSet<NodeId>,
    ) {
        if !visiting.insert(node) {
            return;
        }
        match &self.nodes[node].op {
            Op::Read { local, .. } => {
                result.insert(*local);
            }
            Op::Copy(value) | Op::Cast { value, .. } => self.dependencies(*value, result, visiting),
            Op::Binary { left, right, .. } => {
                self.dependencies(*left, result, visiting);
                self.dependencies(*right, result, visiting);
            }
            _ => {}
        }
    }

    pub fn integer(&self, node: NodeId) -> Option<i64> {
        self.integer_inner(node, &mut HashSet::default())
    }
    fn integer_inner(&self, node: NodeId, visiting: &mut HashSet<NodeId>) -> Option<i64> {
        if !visiting.insert(node) {
            return None;
        }
        let result = match &self.nodes[node].op {
            Op::Literal(Literal::Int(value)) => Some(i64::from(*value)),
            Op::Literal(Literal::Long(value)) => Some(*value),
            Op::Copy(value) => self.integer_inner(*value, visiting),
            Op::Read { sources, .. } => agreed(
                sources
                    .iter()
                    .map(|&source| self.integer_inner(source, visiting)),
            ),
            Op::Cast { value, ty } => {
                self.integer_inner(*value, visiting)
                    .and_then(|value| match ty {
                        JvmType::Byte => Some(i64::from(value as i8)),
                        JvmType::Short => Some(i64::from(value as i16)),
                        JvmType::Char => Some(i64::from(value as u16)),
                        JvmType::Int => Some(i64::from(value as i32)),
                        JvmType::Long => Some(value),
                        _ => None,
                    })
            }
            _ => None,
        };
        visiting.remove(&node);
        result
    }

    pub fn key(&self, node: NodeId) -> Option<Key> {
        self.key_inner(node, &mut HashSet::default())
    }
    fn key_inner(&self, node: NodeId, visiting: &mut HashSet<NodeId>) -> Option<Key> {
        if !visiting.insert(node) {
            return None;
        }
        let result = match &self.nodes[node].op {
            Op::Copy(value) => self.key_inner(*value, visiting),
            Op::Read { local, sources } => agreed(
                sources
                    .iter()
                    .map(|&source| self.key_inner(source, visiting)),
            )
            .or_else(|| {
                (!sources.is_empty()).then(|| Key {
                    root: KeyRoot::Local(*local, sources.clone()),
                    mask: None,
                })
            }),
            Op::Cast { value, ty } if *ty == JvmType::Long || self.nodes[*value].ty == *ty => {
                self.key_inner(*value, visiting)
            }
            Op::Binary {
                op: BinaryOp::And,
                left,
                right,
            } => {
                let pair = self
                    .integer(*right)
                    .map(|mask| (*left, mask))
                    .or_else(|| self.integer(*left).map(|mask| (*right, mask)));
                pair.and_then(|(value, mask)| {
                    self.key_inner(value, visiting).map(|mut key| {
                        key.mask = Some(key.mask.map_or(mask, |previous| previous & mask));
                        key
                    })
                })
            }
            Op::Literal(_) | Op::Unknown | Op::Select { .. } => None,
            _ => Some(Key {
                root: KeyRoot::Value(node),
                mask: None,
            }),
        };
        visiting.remove(&node);
        result
    }

    pub fn known_at(&self, at: NodeId, value: NodeId) -> Option<i64> {
        self.integer(value).or_else(|| {
            let key = self.key(value)?;
            self.nodes[at]
                .guards
                .iter()
                .find(|guard| guard.key == key && guard.relation == 0)
                .map(|guard| guard.number)
        })
    }
    pub fn excludes_at(&self, at: NodeId, value: NodeId, number: i64) -> bool {
        if let Some(value) = self.known_at(at, value) {
            return value != number;
        }
        self.key(value).is_some_and(|key| {
            self.nodes[at]
                .guards
                .iter()
                .any(|guard| guard.key == key && guard.relation == 1 && guard.number == number)
        })
    }
    pub fn masked_at(&self, at: NodeId, value: NodeId, mask: i64) -> Option<i64> {
        if let Some(value) = self.known_at(at, value) {
            return Some(value & mask);
        }
        let mut key = self.key(value)?;
        key.mask = Some(key.mask.map_or(mask, |previous| previous & mask));
        for guard in self.nodes[at].guards.iter() {
            if guard.key != key {
                continue;
            }
            if guard.relation == 0 {
                return Some(guard.number);
            }
            // A one-bit observation has exactly two possible values. Java's
            // branch inversion commonly emits != 0 for the selected one.
            if guard.relation == 1 && (mask as u64).is_power_of_two() {
                if guard.number == 0 {
                    return Some(mask);
                }
                if guard.number == mask {
                    return Some(0);
                }
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "../../tests/unit/semantic_flow.rs"]
mod tests;

fn agreed<T: PartialEq>(values: impl Iterator<Item = Option<T>>) -> Option<T> {
    let mut result = None;
    for value in values {
        let value = value?;
        if result.as_ref().is_some_and(|previous| *previous != value) {
            return None;
        }
        result = Some(value);
    }
    result
}
pub(super) fn relation(op: CompareOp) -> u8 {
    match op {
        CompareOp::Eq => 0,
        CompareOp::Ne => 1,
        CompareOp::Lt => 2,
        CompareOp::Le => 3,
        CompareOp::Gt => 4,
        CompareOp::Ge => 5,
    }
}

/// Semantic projection of the shared scheduled evaluator. The evaluator owns
/// storage boundaries and event order; this adapter owns occurrence identities,
/// semantic producers, and the consuming boundaries used by inference.
struct Occurrences<'a, 'g> {
    ir: &'a MethodIr,
    graph: &'g mut Graph,
    site: Site,
}

impl Occurrences<'_, '_> {
    fn build(self) -> IdVec<BlockId, Block> {
        let ir = self.ir;
        let mut evaluator = Evaluator::new(ir, self, false);
        let mut blocks = IdVec::with_capacity(ir.blocks.len());
        for (block_id, block) in ir.blocks.iter_enumerated() {
            evaluator.fold.site = Site {
                block: block_id,
                statement: 0,
            };
            let mut events = Vec::new();
            if let Some(value) = block.caught_exception {
                let node = evaluator.fold.observed(
                    Some(value),
                    true,
                    ir.values[value].ty.clone(),
                    Op::Unknown,
                    &mut events,
                );
                if let Some(local) = ir.values[value].local {
                    evaluator.fold.graph.effect(
                        evaluator.fold.site,
                        Op::Write(local, node),
                        &mut events,
                    );
                }
            }
            for (statement, action) in block.statements.iter().enumerate() {
                evaluator.fold.site.statement = statement;
                let inputs = evaluator.statement(action, &mut events);
                let site = evaluator.fold.site;
                let graph = &mut evaluator.fold.graph;
                let op = match action {
                    ir::Statement::Assign { .. } | ir::Statement::Eval(_) => continue,
                    ir::Statement::PutField {
                        field,
                        receiver,
                        pc,
                        ..
                    } => {
                        if receiver.is_some() {
                            graph.effect(site, Op::Observe(inputs[0]), &mut events);
                        }
                        Op::PutField {
                            field: field.clone(),
                            value: *inputs.last().unwrap(),
                            pc: *pc,
                        }
                    }
                    ir::Statement::ArrayStore { .. } => Op::Store {
                        array: inputs[0],
                        index: inputs[1],
                        value: inputs[2],
                    },
                    ir::Statement::ConstructorCall { method, pc, .. } => Op::Call {
                        method: method.clone(),
                        receiver: Receiver::Value(inputs[0]),
                        args: inputs[1..].to_vec(),
                        offset: *pc,
                    },
                    ir::Statement::Monitor { .. } => Op::Observe(inputs[0]),
                };
                graph.effect(site, op, &mut events);
            }
            evaluator.fold.site.statement = block.statements.len();
            let inputs = evaluator.terminator(&block.terminator, &mut events);
            let op = match &block.terminator {
                ir::Terminator::Branch { condition, .. } => Some(Op::Compare {
                    left: inputs[0],
                    right: inputs[1],
                    op: condition.op,
                }),
                ir::Terminator::Switch { .. } => Some(Op::Switch {
                    block: block_id,
                    value: inputs[0],
                }),
                ir::Terminator::Return(Some(_)) => Some(Op::Return(inputs[0])),
                ir::Terminator::Throw { .. } => Some(Op::Observe(inputs[0])),
                _ => None,
            };
            if let Some(op) = op {
                evaluator
                    .fold
                    .graph
                    .effect(evaluator.fold.site, op, &mut events);
            }
            blocks.push(Block { events, inputs });
        }
        blocks
    }

    fn observed(
        &mut self,
        value: Option<ValueId>,
        root: bool,
        ty: JvmType,
        op: Op,
        events: &mut Vec<NodeId>,
    ) -> NodeId {
        let node = self.graph.add(value, root, self.site, ty, op);
        events.push(node);
        node
    }
}

impl Fold for Occurrences<'_, '_> {
    type Value = NodeId;
    type Event = NodeId;

    fn value(&mut self, operation: Operation<'_, NodeId>, events: &mut Vec<NodeId>) -> NodeId {
        let (usage, ty, op) = match operation {
            Operation::Read(usage, local) | Operation::Previous(usage, local) => (
                usage,
                self.ir.locals[local].ty.clone(),
                Op::Read {
                    local,
                    sources: BTreeSet::new(),
                },
            ),
            Operation::Cycle(usage) => {
                (usage, self.ir.values[usage.value()].ty.clone(), Op::Unknown)
            }
            Operation::Producer(usage, inputs) => return self.producer(usage, inputs, events),
            Operation::Target(usage, target, inputs) => {
                return self.target(usage, target, inputs, events);
            }
        };
        self.observed(
            Some(usage.value()),
            matches!(usage, ValueUse::Definition(_)),
            ty,
            op,
            events,
        )
    }

    fn effect(&mut self, boundary: Boundary<NodeId, NodeId>, events: &mut Vec<NodeId>) {
        let op = match boundary {
            Boundary::Write(local, value, _) => Op::Write(local, value),
            Boundary::Throw => Op::Throw,
            Boundary::Index(value) => Op::Index(value),
            Boundary::Choice(op, [left, right], [yes, no]) => Op::Choose {
                left,
                right,
                op,
                yes,
                no,
            },
        };
        self.graph.effect(self.site, op, events);
    }
}

impl Occurrences<'_, '_> {
    fn producer(&mut self, usage: ValueUse, inputs: &[NodeId], events: &mut Vec<NodeId>) -> NodeId {
        let source = &self.ir.values[usage.value()];
        let op = match &source.kind {
            ValueKind::Literal(literal) => Op::Literal(literal.clone()),
            ValueKind::Parameter {
                index: Some(index), ..
            } => Op::Parameter(*index),
            ValueKind::Alias(_)
            | ValueKind::InlineAssign { .. }
            | ValueKind::LocalUpdate { .. } => Op::Copy(inputs[0]),
            ValueKind::Select { condition, .. } => Op::Select {
                left: inputs[0],
                right: inputs[1],
                comparison: condition.op,
                yes: inputs[2],
                no: inputs[3],
            },
            ValueKind::CompoundUpdate {
                op, operation_type, ..
            } => {
                let result = self.observed(
                    None,
                    false,
                    operation_type.clone(),
                    Op::Binary {
                        op: *op,
                        left: inputs[inputs.len() - 2],
                        right: inputs[inputs.len() - 1],
                    },
                    events,
                );
                Op::Cast {
                    value: result,
                    ty: source.ty.clone(),
                }
            }
            ValueKind::Binary { op, .. } => Op::Binary {
                op: *op,
                left: inputs[0],
                right: inputs[1],
            },
            ValueKind::Cast { ty, .. } => Op::Cast {
                value: inputs[0],
                ty: ty.clone(),
            },
            ValueKind::Field { field, .. }
            | ValueKind::Update {
                target: ir::UpdateTarget::Field { field, .. },
                ..
            } => {
                for &input in inputs {
                    self.graph.effect(self.site, Op::Observe(input), events);
                }
                Op::Field(field.clone())
            }
            ValueKind::ArrayLoad { .. }
            | ValueKind::Update {
                target: ir::UpdateTarget::Array { .. },
                ..
            } => Op::ArrayLoad {
                array: inputs[0],
                index: inputs[1],
            },
            ValueKind::ArrayLength { .. } => Op::ArrayLength(inputs[0]),
            ValueKind::Call {
                method, receiver, ..
            } => Op::Call {
                method: method.clone(),
                receiver: if receiver.is_some() {
                    Receiver::Value(inputs[0])
                } else {
                    Receiver::Static
                },
                args: inputs[usize::from(receiver.is_some())..].to_vec(),
                offset: source.pc,
            },
            ValueKind::New {
                class, descriptor, ..
            } => Op::Call {
                method: Member {
                    owner: class.clone(),
                    name: "<init>".into(),
                    descriptor: descriptor.clone(),
                },
                receiver: Receiver::New,
                args: inputs.to_vec(),
                offset: source.pc,
            },
            ValueKind::ArrayInitializer { .. } => Op::Array {
                elements: inputs.to_vec(),
            },
            ValueKind::NewArray { .. } => Op::Array {
                elements: Vec::new(),
            },
            // Phi inputs describe incoming CFG edges, not evaluated children.
            ValueKind::Phi { .. } => Op::Unknown,
            _ => {
                for &input in inputs {
                    self.graph.effect(self.site, Op::Observe(input), events);
                }
                Op::Unknown
            }
        };
        let node = self.graph.add(
            Some(usage.value()),
            matches!(usage, ValueUse::Definition(_)),
            self.site,
            source.ty.clone(),
            op,
        );
        if let ValueKind::CompoundUpdate { target, .. } = &source.kind {
            let effect = match target {
                ir::UpdateTarget::Field { field, .. } => Op::PutField {
                    field: field.clone(),
                    value: node,
                    pc: Some(source.pc),
                },
                ir::UpdateTarget::Array { .. } => Op::Store {
                    array: inputs[0],
                    index: inputs[1],
                    value: node,
                },
            };
            self.graph.effect(self.site, effect, events);
        }
        events.push(node);
        node
    }

    fn target(
        &mut self,
        usage: ValueUse,
        target: &ir::UpdateTarget,
        inputs: &[NodeId],
        events: &mut Vec<NodeId>,
    ) -> NodeId {
        let source = &self.ir.values[usage.value()];
        let op = match target {
            ir::UpdateTarget::Field { field, .. } => Op::Field(field.clone()),
            ir::UpdateTarget::Array { .. } => Op::ArrayLoad {
                array: inputs[0],
                index: inputs[1],
            },
        };
        let mut value = self.observed(None, false, source.ty.clone(), op, events);
        self.graph.effect(self.site, Op::Throw, events);
        if let ir::UpdateTarget::Array { .. } = target {
            self.graph.effect(self.site, Op::Index(inputs[1]), events);
        }
        if let ValueKind::CompoundUpdate { operation_type, .. } = &source.kind
            && source.ty != *operation_type
        {
            value = self.observed(
                None,
                false,
                operation_type.clone(),
                Op::Cast {
                    value,
                    ty: operation_type.clone(),
                },
                events,
            );
        }
        value
    }
}

pub(super) struct Worklist {
    queue: VecDeque<NodeId>,
    queued: Vec<bool>,
}

impl Worklist {
    pub fn new(count: usize) -> Self {
        Self {
            queue: (0..count).collect(),
            queued: vec![true; count],
        }
    }
    pub fn enqueue(&mut self, node: NodeId) {
        if !self.queued[node] {
            self.queued[node] = true;
            self.queue.push_back(node);
        }
    }
    pub fn pop(&mut self) -> Option<NodeId> {
        let node = self.queue.pop_front()?;
        self.queued[node] = false;
        Some(node)
    }
}

pub(super) fn operands(op: &Op) -> Vec<NodeId> {
    match op {
        Op::Read { sources, .. } => sources.iter().copied().collect(),
        Op::Copy(value) | Op::Cast { value, .. } | Op::ArrayLength(value) => vec![*value],
        Op::Select {
            left,
            right,
            yes,
            no,
            ..
        } => vec![*left, *right, *yes, *no],
        Op::Binary { left, right, .. } => vec![*left, *right],
        Op::ArrayLoad { array, index } => vec![*array, *index],
        Op::Call { receiver, args, .. } => receiver
            .value()
            .iter()
            .copied()
            .chain(args.iter().copied())
            .collect(),
        Op::Array { elements } => elements.clone(),
        Op::PutField { value, .. }
        | Op::Return(value)
        | Op::Switch { value, .. }
        | Op::Observe(value) => vec![*value],
        Op::Store {
            array,
            index,
            value,
        } => vec![*array, *index, *value],
        Op::Compare { left, right, .. } | Op::Choose { left, right, .. } => vec![*left, *right],
        _ => Vec::new(),
    }
}
