//! Projection from SSA dependencies to expressions that Java actually evaluates.
//!
//! A reference to a materialized value reads its local; its definition evaluates
//! the original operation. Inline assignments evaluate their RHS definition,
//! while phi inputs describe incoming edges and are never expression children.
//! These walks collect possible uses, not execution traces: both select arms
//! are visited and repeated uses are deduplicated. Ordered effects belong in
//! `local_effects`, which also models alternatives and writes.
pub(crate) use super::ValueUse;
use super::{LocalId, MethodIr, Statement, Terminator, ValueId, ValueKind};
use crate::hash::HashSet;
use crate::index::IdVec;

impl ValueUse {
    /// Whether evaluating this occurrence, including its evaluated operands,
    /// can observe an effect. A reference to a materialized result is a read.
    pub fn is_observable(self, ir: &MethodIr) -> bool {
        values(ir, self).observable_operations().next().is_some()
    }

    pub fn value(self) -> ValueId {
        match self {
            Self::Reference(value) | Self::Definition(value) => value,
        }
    }

    pub fn map_value(self, map: impl FnOnce(ValueId) -> ValueId) -> Self {
        match self {
            Self::Reference(value) => Self::Reference(map(value)),
            Self::Definition(value) => Self::Definition(map(value)),
        }
    }

    /// Parameters and caught exceptions are bindings even at a definition root.
    pub fn local(self, ir: &MethodIr) -> Option<LocalId> {
        let value = self.value();
        if matches!(self, Self::Reference(_))
            || matches!(
                ir.values[value].kind,
                ValueKind::Parameter { .. } | ValueKind::CaughtException { .. }
            )
        {
            ir.values[value].local
        } else {
            None
        }
    }

    /// Direct evaluated children, in source operand order. Select arms remain
    /// alternatives; callers needing path-sensitive effects must retain that.
    pub fn for_each_child(self, ir: &MethodIr, mut visit: impl FnMut(Self)) {
        if self.local(ir).is_some() {
            return;
        }
        let kind = &ir.values[self.value()].kind;
        if let Some((_, value)) = kind.local_write() {
            visit(Self::Definition(value));
            return;
        }
        match kind {
            ValueKind::Phi { .. } => {}
            kind => kind.for_each_operand(|value| visit(Self::Reference(value))),
        }
    }
}

pub(crate) fn values(ir: &MethodIr, root: ValueUse) -> Values<'_> {
    Values::new(ir, vec![root])
}

pub(crate) fn statement_values<'a>(ir: &'a MethodIr, statement: &Statement) -> Values<'a> {
    let mut roots = Vec::new();
    for_each_statement_root(statement, |root| roots.push(root));
    Values::new(ir, roots)
}

pub(crate) fn terminator_values<'a>(ir: &'a MethodIr, terminator: &Terminator) -> Values<'a> {
    let roots = terminator.operands().into_iter().map(ValueUse::Reference);
    Values::new(ir, roots.collect())
}

/// Visit the sources that can write each local. Follow scheduled expression roots
/// only when there are embedded writes, excluding stale SSA definitions.
pub(crate) fn for_each_assignment(ir: &MethodIr, mut visit: impl FnMut(LocalId, ValueUse)) {
    let nested = ir
        .values
        .iter()
        .any(|value| value.kind.local_write().is_some());
    let mut roots = Vec::new();
    for block in &ir.blocks {
        for statement in &block.statements {
            if let Statement::Assign { local, value } = statement {
                visit(*local, *value);
            }
            if nested {
                for_each_statement_root(statement, |usage| roots.push(usage));
            }
        }
        if nested {
            roots.extend(
                block
                    .terminator
                    .operands()
                    .into_iter()
                    .map(ValueUse::Reference),
            );
        }
    }
    for value in Values::new(ir, roots).operations() {
        if let Some((local, rhs)) = ir.values[value].kind.local_write() {
            visit(local, ValueUse::Definition(rhs));
        }
    }
}

pub(crate) fn local_access_counts(ir: &MethodIr) -> (IdVec<LocalId, usize>, IdVec<LocalId, usize>) {
    let mut reads: IdVec<LocalId, _> = vec![0usize; ir.locals.len()].into();
    let mut definitions: IdVec<LocalId, _> = vec![0usize; ir.locals.len()].into();
    for block in &ir.blocks {
        for statement in &block.statements {
            if let Statement::Assign { local, .. } = statement {
                definitions[*local] += 1;
            }
            for_each_statement_root(statement, |root| {
                count_local_accesses(ir, root, &mut reads, &mut definitions)
            });
        }
        for value in block.terminator.operands() {
            count_local_accesses(ir, ValueUse::Reference(value), &mut reads, &mut definitions);
        }
    }
    (reads, definitions)
}

fn count_local_accesses(
    ir: &MethodIr,
    root: ValueUse,
    reads: &mut IdVec<LocalId, usize>,
    definitions: &mut IdVec<LocalId, usize>,
) {
    let mut work = vec![root];
    while let Some(usage) = work.pop() {
        if let Some(local) = usage.local(ir) {
            reads[local] += 1;
            continue;
        }
        if let Some((local, _)) = ir.values[usage.value()].kind.local_write() {
            definitions[local] += 1;
        }
        usage.for_each_child(ir, |child| work.push(child));
    }
}

/// Evaluated roots without traversal or deduplication, for consumers that need
/// occurrence counts or prune selected expression subtrees.
pub(crate) fn for_each_statement_root(statement: &Statement, mut visit: impl FnMut(ValueUse)) {
    match statement {
        Statement::Assign { value, .. } => visit(*value),
        Statement::Eval(value) => visit(ValueUse::Definition(*value)),
        _ => statement
            .operands()
            .into_iter()
            .for_each(|value| visit(ValueUse::Reference(value))),
    }
}

pub(crate) struct Values<'a> {
    ir: &'a MethodIr,
    pending: Vec<ValueUse>,
    seen: HashSet<ValueUse>,
}

impl<'a> Values<'a> {
    fn new(ir: &'a MethodIr, mut roots: Vec<ValueUse>) -> Self {
        roots.reverse();
        Self {
            ir,
            pending: roots,
            seen: HashSet::default(),
        }
    }

    /// Operation definitions, excluding reads of materialized locals.
    pub fn operations(self) -> impl Iterator<Item = ValueId> + 'a {
        let ir = self.ir;
        self.filter_map(move |usage| usage.local(ir).is_none().then_some(usage.value()))
    }

    pub fn local_reads(self) -> impl Iterator<Item = LocalId> + 'a {
        let ir = self.ir;
        self.filter_map(move |usage| usage.local(ir))
    }

    pub fn local_writes(self) -> impl Iterator<Item = LocalId> + 'a {
        let ir = self.ir;
        self.operations()
            .filter_map(move |value| ir.values[value].kind.local_write().map(|(local, _)| local))
    }

    pub fn observable_operations(self) -> impl Iterator<Item = ValueId> + 'a {
        let ir = self.ir;
        self.operations()
            .filter(move |&value| ir.operation_is_observable(value))
    }
}

impl Iterator for Values<'_> {
    type Item = ValueUse;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(usage) = self.pending.pop() {
            if !self.seen.insert(usage) {
                continue;
            }
            let start = self.pending.len();
            usage.for_each_child(self.ir, |child| self.pending.push(child));
            self.pending[start..].reverse();
            return Some(usage);
        }
        None
    }
}

pub(crate) fn statement_may_throw(ir: &MethodIr, statement: &Statement) -> bool {
    super::failures::statement(ir, statement, super::failures::Failure::in_source)
}

pub(crate) fn value_may_throw(ir: &MethodIr, usage: ValueUse) -> bool {
    values(ir, usage)
        .operations()
        .any(|value| ir.values[value].may_throw())
}

#[cfg(test)]
#[path = "../../tests/unit/scheduled.rs"]
mod tests;
