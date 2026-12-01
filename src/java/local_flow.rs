//! Read/write facts for scheduled Java locals, including assignments inside expressions.
#[cfg(test)]
use crate::ir::ValueKind;
use crate::ir::scheduled;
use crate::ir::{MethodIr, Statement, ValueUse, local_effects};
use std::collections::BTreeSet;

pub(super) fn value_reads(ir: &MethodIr, usage: ValueUse) -> BTreeSet<crate::ir::LocalId> {
    let mut reads = BTreeSet::new();
    local_effects::expression(ir, usage).reads_before_writes(&mut reads, &mut BTreeSet::new());
    reads
}

pub(super) fn statement_reads(
    ir: &MethodIr,
    statement: &Statement,
) -> BTreeSet<crate::ir::LocalId> {
    let mut reads = BTreeSet::new();
    local_effects::statement(ir, statement, false)
        .reads_before_writes(&mut reads, &mut BTreeSet::new());
    reads
}

#[cfg(test)]
pub(super) fn value_assignments(ir: &MethodIr, usage: ValueUse) -> BTreeSet<crate::ir::LocalId> {
    scheduled::values(ir, usage).local_writes().collect()
}

#[cfg(test)]
pub(super) fn statement_assignments(
    ir: &MethodIr,
    statement: &Statement,
) -> BTreeSet<crate::ir::LocalId> {
    let mut result: BTreeSet<_> = scheduled::statement_values(ir, statement)
        .local_writes()
        .collect();
    if let Statement::Assign { local, .. } = statement {
        result.insert(*local);
    }
    result
}

fn collect_accesses(
    ir: &MethodIr,
    values: scheduled::Values<'_>,
    result: &mut BTreeSet<crate::ir::LocalId>,
) {
    for usage in values {
        if let Some(local) = usage.local(ir) {
            result.insert(local);
        } else if let Some((local, _)) = ir.values[usage.value()].kind.local_write() {
            result.insert(local);
        }
    }
}

fn collect_statement_accesses(
    ir: &MethodIr,
    statement: &Statement,
    result: &mut BTreeSet<crate::ir::LocalId>,
) {
    collect_accesses(ir, scheduled::statement_values(ir, statement), result);
    if let Statement::Assign { local, .. } = statement {
        result.insert(*local);
    }
}

pub(super) fn active_locals(ir: &MethodIr) -> BTreeSet<crate::ir::LocalId> {
    active_locals_in(ir, ir.blocks.iter())
}

pub(super) fn active_locals_in<'a>(
    ir: &MethodIr,
    blocks: impl Iterator<Item = &'a crate::ir::IrBlock>,
) -> BTreeSet<crate::ir::LocalId> {
    let mut result = BTreeSet::new();
    for block in blocks {
        result.extend(
            block
                .caught_exception
                .and_then(|value| ir.values[value].local),
        );
        for statement in &block.statements {
            collect_statement_accesses(ir, statement, &mut result);
        }
        for value in block.terminator.operands() {
            collect_accesses(
                ir,
                scheduled::values(ir, ValueUse::Reference(value)),
                &mut result,
            );
        }
    }
    result
}

pub(super) fn live_at_entry(ir: &MethodIr) -> crate::Result<BTreeSet<crate::ir::LocalId>> {
    Ok(crate::ir::scheduled_liveness::LocalLiveness::analyze(ir)?.at(ir.entry))
}

#[cfg(test)]
#[path = "../../tests/unit/local_flow.rs"]
mod tests;
