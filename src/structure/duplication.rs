//! Source costs for shared continuations and irreducible loop-entry prefixes.
use crate::index::IdVec;
use crate::ir::{
    BlockId, Literal, LocalId, MethodIr, PhiInput, Statement, Terminator, Value, ValueKind,
    scheduled,
};
use std::cell::OnceCell;

/// Only an original source join can spend the method's optional copy budget.
/// Structural entry splitting has its own budget for irreducible loops.
#[derive(Clone, Copy)]
pub(super) struct JoinBudget<'a> {
    pub remaining: usize,
    pub source_cost: &'a dyn Fn(BlockId, usize) -> Option<JoinCost>,
}

impl JoinBudget<'_> {
    pub const NONE: Self = Self {
        remaining: 0,
        source_cost: &|_, _| None,
    };

    pub fn spend(&mut self, block: BlockId, cost: u16, copies: usize) -> bool {
        let extra = usize::from(cost) * copies.saturating_sub(1);
        if extra > self.remaining
            || !(self.source_cost)(block, copies).is_some_and(|source| source.growth(extra) <= 24)
        {
            return false;
        }
        self.remaining -= extra;
        true
    }
}

/// Source operations added by copying a join, and edge stores that can fold back
/// into its consuming expression. Each such store has a statement and a local
/// read in the shared form; the operand expression itself appears in either form.
#[derive(Default)]
pub(super) struct JoinCost {
    pub independent_calls: usize,
    saved_stores: usize,
}

impl JoinCost {
    pub fn growth(&self, extra: usize) -> usize {
        extra.saturating_sub(2 * self.saved_stores)
    }
}

pub(super) struct JoinCosts<'a> {
    pub ir: &'a MethodIr,
    reads: OnceCell<IdVec<LocalId, usize>>,
}

impl<'a> JoinCosts<'a> {
    pub fn new(ir: &'a MethodIr) -> Self {
        Self {
            ir,
            reads: OnceCell::new(),
        }
    }

    pub fn add(
        &self,
        cost: &mut JoinCost,
        block: BlockId,
        statements: &[Statement],
        copies: usize,
    ) {
        for statement in statements {
            let mut calls = 0;
            let mut spills = 0;
            for usage in scheduled::statement_values(self.ir, statement) {
                let value = &self.ir.values[usage.value()];
                if let Some(local) = usage.local(self.ir) {
                    spills += self.operand_stores(block, value, local, copies);
                } else if matches!(value.kind, ValueKind::Call { .. } | ValueKind::New { .. }) {
                    calls += 1;
                }
            }
            cost.saved_stores += spills;
            // A call chain is one source statement. Count it once unless its
            // own disappearing operand bindings cover the invocations it adds.
            cost.independent_calls += usize::from(calls * copies > spills);
        }
    }

    fn operand_stores(
        &self,
        block: BlockId,
        value: &Value,
        local: LocalId,
        copies: usize,
    ) -> usize {
        let ValueKind::Phi { inputs, slot } = &value.kind else {
            return 0;
        };
        if value.block != block
            || inputs.len() < 2
            || self
                .reads
                .get_or_init(|| scheduled::local_access_counts(self.ir).0)[local]
                != 1
        {
            return 0;
        }
        if slot.is_none() {
            return copies;
        }
        if self.ir.locals[local].name_hint.is_some() {
            return 0;
        }
        // A JVM slot can outlive a branch. Credit only actual constant stores
        // immediately supplying this sole read. Omitted arms may contain any
        // of the proven stores, so subtract them before counting the saving.
        let folded = inputs
            .iter()
            .filter(|input| self.constant_input(block, local, input))
            .count();
        folded.saturating_sub(inputs.len().saturating_sub(copies))
    }

    fn constant_input(&self, block: BlockId, local: LocalId, input: &PhiInput) -> bool {
        let pred = &self.ir.blocks[input.block];
        if input.throw_pc.is_some()
            || !matches!(pred.terminator, Terminator::Goto(target) if target == block)
        {
            return false;
        }
        for statement in pred.statements.iter().rev() {
            let Statement::Assign { local: dst, value } = statement else {
                break;
            };
            if *dst == local {
                return value.value() == input.value
                    && super::continuations::pure_expression(self.ir, *value, true);
            }
        }
        false
    }
}

pub(super) const BLOCK_COST_LIMIT: usize = 48;

pub(super) fn linear_cost(ir: &MethodIr, block: crate::ir::BlockId) -> Option<u16> {
    let block = &ir.blocks[block];
    if !matches!(block.terminator, Terminator::Goto(_)) {
        return None;
    }
    let mut cost = 0;
    let mut pending = Vec::new();
    for statement in &block.statements {
        if matches!(
            statement,
            Statement::Monitor { .. } | Statement::ConstructorCall { .. }
        ) {
            return None;
        }
        cost += 1;
        scheduled::for_each_statement_root(statement, |root| pending.push(root));
        if cost + pending.len() > BLOCK_COST_LIMIT {
            return None;
        }
    }
    while let Some(usage) = pending.pop() {
        cost += 1;
        if cost > BLOCK_COST_LIMIT {
            return None;
        }
        if usage.local(ir).is_some() {
            continue;
        }
        match &ir.values[usage.value()].kind {
            // An unmaterialized phi or an uninitialized allocation has no
            // independently repeatable Java expression at this boundary.
            ValueKind::Phi { .. } | ValueKind::Allocation { .. } => return None,
            ValueKind::Literal(Literal::String(text)) => cost += text.len().div_ceil(16),
            _ => usage.for_each_child(ir, |child| {
                if pending.len() <= BLOCK_COST_LIMIT {
                    pending.push(child);
                }
            }),
        }
        if cost + pending.len() > BLOCK_COST_LIMIT {
            return None;
        }
    }
    u16::try_from(cost).ok()
}
