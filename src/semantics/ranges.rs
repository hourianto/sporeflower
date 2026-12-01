//! Small interval and residue proofs for array layouts. JVM overflow is part of
//! the calculation: only powers of two divide the int overflow modulus.
use super::flow::{Graph, KeyRoot, NodeId, Op, Worklist, operands};
use crate::classfile::JvmType;
use crate::hash::HashSet;
use crate::ir::{BinaryOp, Literal, LocalId};
use crate::mappings::RecordLayout;
use std::{cell::OnceCell, collections::BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    pub min: i64,
    pub max: i64,
}
impl Range {
    fn full(ty: &JvmType) -> Self {
        let (min, max) = match ty {
            JvmType::Byte => (i8::MIN.into(), i8::MAX.into()),
            JvmType::Short => (i16::MIN.into(), i16::MAX.into()),
            JvmType::Char => (0, u16::MAX.into()),
            JvmType::Long => (i64::MIN, i64::MAX),
            _ => (i32::MIN.into(), i32::MAX.into()),
        };
        Self { min, max }
    }
    // B/C/S/Z descriptors do not narrow an incoming JVM local. Arithmetic also
    // executes at int width, irrespective of the printable local's type.
    fn runtime(ty: &JvmType) -> Self {
        Self::full(if *ty == JvmType::Long {
            &JvmType::Long
        } else {
            &JvmType::Int
        })
    }
    fn contains(self, other: Self) -> bool {
        other.min > other.max || self.min <= other.min && self.max >= other.max
    }
    fn join(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

/// Frozen intervals and cached stride-independent congruences share the same
/// occurrence dependency index as domain inference. Only recurrence joins widen;
/// scalar transfers, storage limits and occurrence guards remain explicit.
pub(super) struct Queries<'g> {
    pub graph: &'g Graph,
    pub induction: Vec<Option<Induction>>,
    bounds: OnceCell<Vec<Range>>,
    pub readers: Vec<Vec<NodeId>>,
    congruences: OnceCell<Vec<Congruence>>,
}
impl<'g> Queries<'g> {
    pub fn new(graph: &'g Graph) -> Self {
        let induction: Vec<_> = (0..graph.nodes.len())
            .map(|node| induction(graph, node))
            .collect();
        let mut readers = vec![Vec::new(); graph.nodes.len()];
        for (node, value) in graph.nodes.iter().enumerate() {
            for source in operands(&value.op) {
                readers[source].push(node);
            }
        }
        Self {
            graph,
            induction,
            bounds: OnceCell::new(),
            readers,
            congruences: OnceCell::new(),
        }
    }
    pub fn range(&self, value: NodeId) -> Range {
        self.bounds
            .get_or_init(|| intervals(self.graph, &self.induction, &self.readers))[value]
    }
}

#[cfg(test)]
fn range(graph: &Graph, value: NodeId) -> Range {
    Queries::new(graph).range(value)
}

/// Storage boundaries supply finite widening limits. Declarations never narrow
/// JVM locals; only a cast or a typed field/element operation can do that.
fn storage_bound(graph: &Graph, mut node: NodeId) -> Range {
    let mut seen = HashSet::default();
    while let Op::Copy(source) = graph.nodes[node].op {
        if !seen.insert(node) {
            return Range::runtime(&graph.nodes[node].ty);
        }
        node = source;
    }
    match &graph.nodes[node].op {
        Op::Literal(Literal::Int(value)) => Range {
            min: i64::from(*value),
            max: i64::from(*value),
        },
        Op::Literal(Literal::Long(value)) => Range {
            min: *value,
            max: *value,
        },
        Op::Cast { ty, .. } => Range::full(ty),
        Op::Field(_) | Op::ArrayLoad { .. } => Range::full(&graph.nodes[node].ty),
        Op::ArrayLength(_) => Range {
            min: 0,
            max: i32::MAX.into(),
        },
        _ => Range::runtime(&graph.nodes[node].ty),
    }
}
fn constrain(graph: &Graph, node: NodeId, mut bound: Range) -> Range {
    if let Some(key) = graph.key(node) {
        for guard in graph.nodes[node].guards.iter() {
            if guard.key != key {
                continue;
            }
            let number = guard.number;
            match guard.relation {
                0 => {
                    bound.min = bound.min.max(number);
                    bound.max = bound.max.min(number);
                }
                2 => {
                    if let Some(max) = number.checked_sub(1) {
                        bound.max = bound.max.min(max);
                    } else {
                        return Range { min: 1, max: 0 };
                    }
                }
                3 => bound.max = bound.max.min(number),
                4 => {
                    if let Some(min) = number.checked_add(1) {
                        bound.min = bound.min.max(min);
                    } else {
                        return Range { min: 1, max: 0 };
                    }
                }
                5 => bound.min = bound.min.max(number),
                _ => (),
            }
        }
    }
    bound
}
fn intervals(
    graph: &Graph,
    induction: &[Option<Induction>],
    readers: &[Vec<NodeId>],
) -> Vec<Range> {
    let count = graph.nodes.len();
    let mut cyclic = vec![false; count];
    let mut limits: Vec<_> = (0..count).map(|node| storage_bound(graph, node)).collect();
    for (node, data) in graph.nodes.iter().enumerate() {
        if let Op::Read { sources, .. } = &data.op {
            limits[node] = sources
                .iter()
                .map(|&source| storage_bound(graph, source))
                .reduce(Range::join)
                .unwrap_or(limits[node]);
            let mut pending: Vec<_> = sources.iter().copied().collect();
            let mut seen = HashSet::default();
            while let Some(source) = pending.pop() {
                if source == node {
                    cyclic[node] = true;
                    break;
                }
                if seen.insert(source) {
                    pending.extend(operands(&graph.nodes[source].op));
                }
            }
        }
    }
    fixed_point(
        readers,
        |node| limits[node],
        |node, facts| {
            let mut next = if let Some(counter) = &induction[node] {
                counter.range
            } else {
                interval(graph, node, facts, limits[node])?
            };
            if let Some(old) = facts[node] {
                next = old.join(next);
                if cyclic[node] {
                    if next.min < old.min {
                        next.min = limits[node].min;
                    }
                    if next.max > old.max {
                        next.max = limits[node].max;
                    }
                }
            }
            Some(constrain(graph, node, next))
        },
    )
}
fn interval(
    graph: &Graph,
    node: NodeId,
    facts: &[Option<Range>],
    fallback: Range,
) -> Option<Range> {
    let result = match &graph.nodes[node].op {
        Op::Copy(source) => facts[*source]?,
        Op::Read { sources, .. } => sources
            .iter()
            .filter_map(|&source| facts[source])
            .reduce(Range::join)?,
        Op::Select { yes, no, .. } => match (facts[*yes], facts[*no]) {
            (Some(yes), Some(no)) => yes.join(no),
            (yes, no) => yes.or(no)?,
        },
        Op::Cast { value, ty } => {
            let target = Range::full(ty);
            let source = facts[*value]?;
            if target.contains(source) {
                source
            } else {
                target
            }
        }
        Op::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => {
            let pair = graph
                .integer(*right)
                .map(|mask| (*left, mask))
                .or_else(|| graph.integer(*left).map(|mask| (*right, mask)));
            let Some((source, mask)) = pair else {
                return Some(fallback);
            };
            let mask = if graph.nodes[node].ty == JvmType::Long {
                mask
            } else {
                i64::from(mask as i32)
            };
            if mask == -1 {
                facts[source]?
            } else if mask >= 0 {
                Range { min: 0, max: mask }
            } else {
                Range {
                    min: if facts[source]?.min >= 0 {
                        0
                    } else {
                        fallback.min
                    },
                    max: mask & fallback.max,
                }
            }
        }
        Op::Binary { op, left, right } => {
            arithmetic(*op, facts[*left]?, facts[*right]?, &graph.nodes[node].ty)
                .unwrap_or(fallback)
        }
        _ => fallback,
    };
    Some(result)
}

fn arithmetic(op: BinaryOp, left: Range, right: Range, ty: &JvmType) -> Option<Range> {
    if left.min > left.max || right.min > right.max {
        return None;
    }
    let left = (i128::from(left.min), i128::from(left.max));
    let right = (i128::from(right.min), i128::from(right.max));
    let (min, max) = match op {
        BinaryOp::Add => (left.0 + right.0, left.1 + right.1),
        BinaryOp::Sub => (left.0 - right.1, left.1 - right.0),
        BinaryOp::Mul => {
            let values = [
                left.0 * right.0,
                left.0 * right.1,
                left.1 * right.0,
                left.1 * right.1,
            ];
            (*values.iter().min()?, *values.iter().max()?)
        }
        BinaryOp::Div if right.0 == right.1 && right.0 != 0 => {
            let values = [left.0 / right.0, left.1 / right.0];
            (*values.iter().min()?, *values.iter().max()?)
        }
        BinaryOp::Rem if right.0 == right.1 && right.0 != 0 => {
            let limit = right.0.abs() - 1;
            (
                if left.0 < 0 { left.0.max(-limit) } else { 0 },
                if left.1 > 0 { left.1.min(limit) } else { 0 },
            )
        }
        BinaryOp::Shl if right.0 == right.1 => {
            let shift = (right.0 as u32) & if *ty == JvmType::Long { 63 } else { 31 };
            (left.0 << shift, left.1 << shift)
        }
        BinaryOp::Shr if right.0 == right.1 => {
            let shift = (right.0 as u32) & if *ty == JvmType::Long { 63 } else { 31 };
            (left.0 >> shift, left.1 >> shift)
        }
        BinaryOp::Ushr if right.0 == right.1 => {
            let bits = if *ty == JvmType::Long { 64 } else { 32 };
            let shift = (right.0 as u32) & (bits - 1);
            if shift == 0 {
                left
            } else if left.0 >= 0 {
                (left.0 >> shift, left.1 >> shift)
            } else if left.1 < 0 {
                (
                    (left.0 + (1i128 << bits)) >> shift,
                    (left.1 + (1i128 << bits)) >> shift,
                )
            } else {
                (0, ((1i128 << bits) - 1) >> shift)
            }
        }
        _ => return None,
    };
    let target = Range::runtime(ty);
    (min >= i128::from(target.min) && max <= i128::from(target.max)).then_some(Range {
        min: min as i64,
        max: max as i64,
    })
}

/// A recurrence established at this particular body read. The loop's test and
/// exit reads have no qualifying body guard and deliberately get no such fact.
#[derive(Clone, Debug)]
pub(super) struct Induction {
    pub root: KeyRoot,
    pub start: i64,
    pub step: i64,
    pub range: Range,
}

pub(super) fn induction(graph: &Graph, node: NodeId) -> Option<Induction> {
    let Op::Read { local, sources } = &graph.nodes[node].op else {
        return None;
    };
    let root = KeyRoot::Local(*local, sources.clone());
    let mut start = None;
    let mut updates = Vec::new();
    let mut step = None;
    for &source in sources {
        if let Some(number) = graph.integer(source) {
            if number < 0 || start.is_some_and(|old| old != number) {
                return None;
            }
            start = Some(number);
        } else {
            let update = counter_update(graph, source, *local, sources)?;
            if update.step == 0 || step.is_some_and(|old| old != update.step) {
                return None;
            }
            step = Some(update.step);
            updates.push(update);
        }
    }
    let start = start?;
    let step = step?;
    for update in &updates {
        let body = counter_bounds(graph, update.read, &root, start, step, &[])?;
        let next = if step > 0 {
            i128::from(body.max) + i128::from(step)
        } else {
            i128::from(body.min) + i128::from(step)
        };
        // A signed positive update may wrap only into negative values. If
        // every next update and this read require a nonnegative cursor, those
        // wrapped values cannot continue the recurrence. Successful array
        // accesses supply exactly this gate, without constraining a handler.
        let gated = step > 0
            && step <= update.storage.max
            && update.storage.min < 0
            && nonnegative_guard(graph, node, &root)
            && updates
                .iter()
                .all(|update| nonnegative_guard(graph, update.read, &root));
        // A narrow local declaration alone is not a narrowing operation.
        if start < update.storage.min
            || start > update.storage.max
            || next < i128::from(update.storage.min)
            || next > i128::from(update.storage.max) && !gated
        {
            return None;
        }
    }
    // A new range test after the loop must not inherit the body's index
    // interpretation. Require the actual bound that protected each update.
    let update_reads: Vec<_> = updates.iter().map(|update| update.read).collect();
    let range = counter_bounds(graph, node, &root, start, step, &update_reads)?;
    (range.min >= 0).then_some(Induction {
        root,
        start,
        step,
        range,
    })
}

fn nonnegative_guard(graph: &Graph, node: NodeId, root: &KeyRoot) -> bool {
    graph.nodes[node].guards.iter().any(|guard| {
        guard.key.root == *root
            && guard.key.mask.is_none()
            && match guard.relation {
                0 | 5 => guard.number >= 0,
                4 => guard.number >= -1,
                _ => false,
            }
    })
}

struct CounterUpdate {
    read: NodeId,
    step: i64,
    storage: Range,
}
fn counter_update(
    graph: &Graph,
    mut node: NodeId,
    local: LocalId,
    sources: &BTreeSet<NodeId>,
) -> Option<CounterUpdate> {
    let mut storage = Range::runtime(&graph.nodes[node].ty);
    let mut seen = HashSet::default();
    loop {
        if !seen.insert(node) {
            return None;
        }
        match &graph.nodes[node].op {
            Op::Copy(value) => node = *value,
            Op::Cast { value, ty } if ty.is_int_like() || *ty == JvmType::Long => {
                let target = Range::full(ty);
                storage.min = storage.min.max(target.min);
                storage.max = storage.max.min(target.max);
                node = *value;
            }
            _ => break,
        }
    }
    let runtime = Range::runtime(&graph.nodes[node].ty);
    storage.min = storage.min.max(runtime.min);
    storage.max = storage.max.min(runtime.max);
    let Op::Binary { op, left, right } = graph.nodes[node].op else {
        return None;
    };
    let (read, step) = match op {
        BinaryOp::Add => graph
            .integer(right)
            .map(|step| (left, step))
            .or_else(|| graph.integer(left).map(|step| (right, step)))?,
        BinaryOp::Sub => (left, graph.integer(right)?.checked_neg()?),
        _ => return None,
    };
    let mut read = read;
    while let Op::Copy(value) = graph.nodes[read].op {
        if !seen.insert(read) {
            return None;
        }
        read = value;
    }
    match &graph.nodes[read].op {
        Op::Read {
            local: actual,
            sources: definitions,
        } if *actual == local && definitions == sources => Some(CounterUpdate {
            read,
            step,
            storage,
        }),
        _ => None,
    }
}

fn counter_bounds(
    graph: &Graph,
    node: NodeId,
    root: &KeyRoot,
    start: i64,
    step: i64,
    shared_with: &[NodeId],
) -> Option<Range> {
    let mut bound = None;
    for guard in graph.nodes[node].guards.iter() {
        if guard.key.root != *root || guard.key.mask.is_some() {
            continue;
        }
        if shared_with
            .iter()
            .any(|&other| !graph.nodes[other].guards.contains(guard))
        {
            continue;
        }
        let limit = match (step > 0, guard.relation) {
            (true, 2) => guard.number.checked_sub(1),
            (true, 3) | (_, 0) | (false, 5) => Some(guard.number),
            (false, 4) => guard.number.checked_add(1),
            (_, 1)
                if (i128::from(guard.number) - i128::from(start)) % i128::from(step) == 0
                    && (guard.number > start) == (step > 0) =>
            {
                guard.number.checked_sub(step)
            }
            _ => None,
        };
        if let Some(limit) = limit {
            bound = Some(bound.map_or(limit, |old: i64| {
                if step > 0 {
                    old.min(limit)
                } else {
                    old.max(limit)
                }
            }));
        }
    }
    let bound = bound?;
    let distance = if step > 0 {
        i128::from(bound) - i128::from(start)
    } else {
        i128::from(start) - i128::from(bound)
    };
    if distance < 0 {
        return None;
    }
    let end = i128::from(start) + distance / i128::from(step).abs() * i128::from(step);
    let end = i64::try_from(end).ok()?;
    Some(if step > 0 {
        Range {
            min: start,
            max: end,
        }
    } else {
        Range {
            min: end,
            max: start,
        }
    })
}

pub(super) fn slot(queries: &Queries<'_>, index: NodeId, layout: &RecordLayout) -> Option<u32> {
    let graph = queries.graph;
    let stride = i64::from(layout.stride);
    if stride == 0 {
        return None;
    }
    let offset = i64::from(layout.offset);
    if let Some(index) = graph.integer(index) {
        return (index >= offset)
            .then(|| {
                if layout.planes {
                    (index - offset) / stride
                } else {
                    (index - offset) % stride
                }
            })
            .and_then(|slot| slot.try_into().ok());
    }
    let range = queries.range(index);
    let min = range.min.max(0);
    if range.max < min {
        return None;
    }
    if layout.planes {
        if min < offset {
            return None;
        }
        let first = (min - offset) / stride;
        let last = (range.max - offset) / stride;
        return (first == last).then_some(first as u32);
    }
    let residue = residue(queries, index, stride)?;
    let first = min + (residue - min).rem_euclid(stride);
    (first >= offset && first <= range.max).then_some((residue - offset).rem_euclid(stride) as u32)
}

/// All layout strides query one congruence fixed point. A period of zero is an
/// exact value; period one is arbitrary. Joining alternatives takes their gcd,
/// so each node can lose precision only finitely, including across backedges.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Congruence {
    base: i128,
    period: u128,
}
impl Congruence {
    const ANY: Self = Self { base: 0, period: 1 };
    fn exact(value: i64) -> Self {
        Self {
            base: value.into(),
            period: 0,
        }
    }
    fn join(self, other: Self) -> Self {
        Self {
            base: self.base,
            period: gcd(
                gcd(self.period, other.period),
                (self.base - other.base).unsigned_abs(),
            ),
        }
    }
    fn bounded(mut self, range: Range, wrap: Option<u32>) -> Self {
        if let Some(bits) = wrap {
            self.period = gcd(self.period, 1u128 << bits);
        }
        if self.period != 0 {
            self.base = i128::from(range.min)
                + (self.base - i128::from(range.min)).rem_euclid(self.period as i128);
            // A physical JVM value has at most one representative of a period
            // wider than its range. Keeping that representative bounds products.
            if self.base + self.period as i128 > i128::from(range.max) {
                self.period = 0;
            }
        }
        if self.base < i128::from(range.min) || self.base > i128::from(range.max) {
            Self::ANY
        } else {
            self
        }
    }
}
fn gcd(mut left: u128, mut right: u128) -> u128 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}
fn residue(queries: &Queries<'_>, value: NodeId, stride: i64) -> Option<i64> {
    let facts = queries.congruences.get_or_init(|| congruences(queries));
    let fact = facts[value];
    fact.period
        .is_multiple_of(stride as u128)
        .then(|| fact.base.rem_euclid(stride.into()) as i64)
}
/// Bottom means no independent producer has reached the occurrence. Seedless
/// cycles become unknown after ordinary producers settle, then propagate that
/// uncertainty through any joins which had an independent seed as well.
fn fixed_point<T: Copy + PartialEq>(
    readers: &[Vec<NodeId>],
    unknown: impl Fn(NodeId) -> T,
    update: impl Fn(NodeId, &[Option<T>]) -> Option<T>,
) -> Vec<T> {
    let mut facts = vec![None; readers.len()];
    for finish in [false, true] {
        if finish {
            for (node, fact) in facts.iter_mut().enumerate() {
                fact.get_or_insert_with(|| unknown(node));
            }
        }
        let mut work = Worklist::new(facts.len());
        while let Some(node) = work.pop() {
            if let Some(next) = update(node, &facts)
                && facts[node] != Some(next)
            {
                facts[node] = Some(next);
                for &reader in &readers[node] {
                    work.enqueue(reader);
                }
            }
        }
    }
    facts.into_iter().map(Option::unwrap).collect()
}
fn congruences(queries: &Queries<'_>) -> Vec<Congruence> {
    fixed_point(
        &queries.readers,
        |_| Congruence::ANY,
        |node, facts| {
            let next = congruence(queries, node, facts)?;
            Some(facts[node].map_or(next, |old| old.join(next)))
        },
    )
}
fn congruence(
    queries: &Queries<'_>,
    node: NodeId,
    facts: &[Option<Congruence>],
) -> Option<Congruence> {
    let graph = queries.graph;
    if let Some(value) = graph.integer(node) {
        return Some(Congruence::exact(value));
    }
    if let Some(counter) = &queries.induction[node] {
        return Some(
            Congruence {
                base: counter.start.into(),
                period: counter.step.unsigned_abs().into(),
            }
            .bounded(counter.range, None),
        );
    }
    let width = if graph.nodes[node].ty == JvmType::Long {
        64
    } else {
        32
    };
    let (fact, wrap) = match &graph.nodes[node].op {
        Op::Copy(value) => return facts[*value],
        Op::Read { sources, .. } => {
            return sources
                .iter()
                .filter_map(|&source| facts[source])
                .reduce(Congruence::join);
        }
        Op::Select { yes, no, .. } => {
            return match (facts[*yes], facts[*no]) {
                (Some(yes), Some(no)) => Some(yes.join(no)),
                (yes, no) => yes.or(no),
            };
        }
        Op::Cast { value, ty } => {
            let source = queries.range(*value);
            let target = Range::full(ty);
            let bits = match ty {
                JvmType::Byte => 8,
                JvmType::Short | JvmType::Char => 16,
                JvmType::Int => 32,
                JvmType::Long => 64,
                _ => return Some(Congruence::ANY),
            };
            (facts[*value]?, (!target.contains(source)).then_some(bits))
        }
        Op::Binary { op, left, right } => {
            let a = facts[*left]?;
            let b = facts[*right]?;
            let left_range = queries.range(*left);
            let right_range = queries.range(*right);
            let checked_add = *op == BinaryOp::Add
                && left_range.min >= 0
                && right_range.min >= 0
                && queries.range(node).min >= 0;
            let wrap = (arithmetic(*op, left_range, right_range, &graph.nodes[node].ty).is_none()
                && !checked_add)
                .then_some(width);
            let fact = match op {
                BinaryOp::Add | BinaryOp::Sub => Congruence {
                    base: if *op == BinaryOp::Add {
                        a.base + b.base
                    } else {
                        a.base - b.base
                    },
                    period: gcd(a.period, b.period),
                },
                BinaryOp::Mul => Congruence {
                    base: a.base * b.base,
                    period: gcd(
                        gcd(a.period * b.period, a.period * b.base.unsigned_abs()),
                        b.period * a.base.unsigned_abs(),
                    ),
                },
                BinaryOp::Shl => {
                    let factor = 1u128 << (graph.integer(*right)? as u32 & (width - 1));
                    Congruence {
                        base: a.base * factor as i128,
                        period: a.period * factor,
                    }
                }
                BinaryOp::And => {
                    let low = |value: Congruence| {
                        if value.period == 0 {
                            u64::MAX
                        } else {
                            ((1u128 << value.period.trailing_zeros().min(64)) - 1) as u64
                        }
                    };
                    let (ka, kb) = (low(a), low(b));
                    let (va, vb) = (a.base as u64, b.base as u64);
                    let known = (ka & kb) | (ka & !va) | (kb & !vb);
                    Congruence {
                        base: (va & vb) as i64 as i128,
                        period: 1u128 << known.trailing_ones(),
                    }
                }
                _ => return Some(Congruence::ANY),
            };
            (fact, wrap)
        }
        _ => return Some(Congruence::ANY),
    };
    Some(fact.bounded(queries.range(node), wrap))
}

pub(super) fn offset_literal(
    queries: &Queries<'_>,
    mut index: NodeId,
    layout: &RecordLayout,
    slot: u32,
) -> Option<NodeId> {
    let graph = queries.graph;
    if layout.planes || layout.stride == 0 {
        return None;
    }
    if layout.offset == 0 && graph.integer(index) == Some(i64::from(slot)) {
        return Some(index);
    }
    // A captured address still names the offset in its defining expression.
    // Multiple reaching definitions need separate literal demands; leave them
    // alone rather than choosing one producer arbitrarily.
    let mut visiting = HashSet::default();
    loop {
        if !visiting.insert(index) {
            return None;
        }
        index = match &graph.nodes[index].op {
            Op::Copy(source) => *source,
            Op::Read { sources, .. } if sources.len() == 1 => *sources.first()?,
            _ => break,
        };
    }
    if let Op::Binary {
        op: BinaryOp::Add,
        left,
        right,
    } = graph.nodes[index].op
    {
        for (literal, base) in [(right, left), (left, right)] {
            if graph.integer(literal) == Some(i64::from(slot))
                && residue(queries, base, i64::from(layout.stride))
                    == Some(i64::from(layout.offset % layout.stride))
            {
                return Some(literal);
            }
        }
    }
    None
}

/// Each tuple identifies a literal and the equal expression slot * stride +
/// addend. The header may be a separate term, as in header + i + planeBase.
pub(super) fn plane_offsets(
    graph: &Graph,
    index: NodeId,
    layout: &RecordLayout,
) -> Vec<(NodeId, i64, i64)> {
    if !layout.planes || layout.stride == 0 {
        return Vec::new();
    }
    fn terms(graph: &Graph, node: NodeId, constants: &mut Vec<(NodeId, i64)>) {
        if let Some(number) = graph.integer(node) {
            constants.push((node, number));
        } else if let Op::Binary {
            op: BinaryOp::Add,
            left,
            right,
        } = graph.nodes[node].op
        {
            terms(graph, left, constants);
            terms(graph, right, constants);
        }
    }
    let mut constants = Vec::new();
    terms(graph, index, &mut constants);
    let total: i128 = constants
        .iter()
        .map(|(_, number)| i128::from(*number))
        .sum();
    let stride = i64::from(layout.stride);
    let offset = i64::from(layout.offset);
    constants
        .into_iter()
        .filter_map(|(node, number)| {
            let adjusted = number.checked_sub(offset)?;
            if adjusted >= 0 && adjusted % stride == 0 {
                Some((node, adjusted / stride, offset))
            } else if number >= 0
                && number % stride == 0
                && total - i128::from(number) == i128::from(offset)
            {
                Some((node, number / stride, 0))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
pub(super) fn test_graph(ops: Vec<(JvmType, Op)>) -> Graph {
    use super::{Site, flow::Node};
    use crate::{
        index::IdVec,
        ir::{BlockId, IrBlock, MethodIr, Terminator},
    };
    let block = BlockId::from_index(0);
    let ir = MethodIr {
        entry: block,
        values: IdVec::new(),
        blocks: vec![IrBlock {
            caught_exception: None,
            pc: 0,
            statements: Vec::new(),
            terminator: Terminator::Unreachable,
            handlers: Vec::new(),
        }]
        .into(),
        locals: IdVec::new(),
        parameters: Vec::new(),
        return_type: JvmType::Void,
        initialization_sites: Vec::new(),
    };
    let mut graph = Graph::build(&ir);
    graph.nodes = ops
        .into_iter()
        .map(|(ty, op)| Node {
            value: None,
            root: true,
            site: Site {
                block,
                statement: 0,
            },
            ty,
            op,
            guards: Default::default(),
            reachable: true,
        })
        .collect();
    graph
}

#[cfg(test)]
#[path = "../../tests/unit/semantic_ranges.rs"]
mod tests;
