//! Bound source growth when splitting a shared irreducible loop-entry prefix.
use crate::ir::scheduled;
use crate::ir::{Literal, MethodIr, Statement, Terminator, ValueKind};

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
