//! Remove CFG edges decided by literals or a dominating comparison of the same
//! immutable SSA values. Mutable storage and source-expression facts are absent.
use super::lift::{EventKind, RawIr};
use super::*;
use crate::index::{BlockId, IdVec};

pub(super) fn simplify(
    raw: &mut RawIr,
    instructions: &[Instruction],
    cfg: &ControlFlowGraph,
) -> usize {
    // The lifted IR also has a synthetic parameter prologue. A single
    // bytecode block ending in a return or throw has no edges to prune.
    let entry = &raw.ir.blocks[cfg.entry];
    if cfg.blocks.len() == 1
        && entry.handlers.is_empty()
        && matches!(
            entry.terminator,
            Terminator::Return(_) | Terminator::Throw { .. }
        )
    {
        return 0;
    }
    let mut folded = 0;
    loop {
        let mut changed = false;
        if raw.passes.fold_decisions {
            let known = dominated_comparisons(&raw.ir);
            for (id, block) in raw.ir.blocks.iter_enumerated_mut() {
                let target = match &block.terminator {
                    Terminator::Branch {
                        condition,
                        then_target,
                        else_target,
                    } => compare(
                        &raw.ir.values[condition.left].kind,
                        &raw.ir.values[condition.right].kind,
                        condition.op,
                    )
                    .or(known[id])
                    .map(|yes| if yes { *then_target } else { *else_target }),
                    Terminator::Switch {
                        value,
                        cases,
                        default,
                    } => integer(&raw.ir.values[*value].kind).map(|number| {
                        cases
                            .iter()
                            .find(|(key, _)| *key == number)
                            .map_or(*default, |(_, target)| *target)
                    }),
                    _ => None,
                };
                if let Some(target) = target {
                    folded += 1;
                    block.terminator = Terminator::Goto(target);
                    changed = true;
                }
            }
        }
        let throws: IdVec<BlockId, Vec<_>> = raw
            .events
            .iter_enumerated()
            .map(|(block, events)| {
                if raw.ir.blocks[block].handlers.is_empty() {
                    return Vec::new();
                }
                events
                    .iter()
                    .filter_map(|event| {
                        matches!(event.kind, EventKind::ThrowPoint).then_some(event.pc)
                    })
                    .collect()
            })
            .collect();
        let handlers: IdVec<BlockId, Vec<_>> = raw
            .ir
            .blocks
            .iter_enumerated()
            .map(|(block, source)| {
                if throws[block].is_empty() {
                    Vec::new()
                } else {
                    crate::cfg::dispatch::effective(&source.handlers)
                        .map(|handler| handler.target)
                        .collect()
                }
            })
            .collect();
        let successors: IdVec<BlockId, _> = raw
            .ir
            .blocks
            .iter()
            .map(|block| block.terminator.successors())
            .collect();
        let mut reachable: IdVec<BlockId, _> = vec![false; raw.ir.blocks.len()].into();
        let mut pending = vec![raw.ir.entry];
        while let Some(block) = pending.pop() {
            if std::mem::replace(&mut reachable[block], true) {
                continue;
            }
            pending.extend(&successors[block]);
            pending.extend(&handlers[block]);
        }
        for value in &mut raw.ir.values {
            if let ValueKind::Phi { inputs, .. } = &mut value.kind {
                let before = inputs.len();
                inputs.retain(|input| {
                    reachable[input.block]
                        && if let Some(pc) = input.throw_pc {
                            throws[input.block].binary_search(&pc).is_ok()
                                && handlers[input.block].contains(&value.block)
                        } else {
                            successors[input.block].contains(&value.block)
                        }
                });
                changed |= before != inputs.len();
            }
        }
        for (block, live) in reachable.iter_enumerated().map(|(id, &live)| (id, live)) {
            if live {
                // Shadowed entries still describe the lexical scope around
                // inner catches. Executable reachability must not erase them.
                continue;
            }
            changed |= !matches!(raw.ir.blocks[block].terminator, Terminator::Unreachable)
                || !raw.events[block].is_empty();
            raw.ir.blocks[block].terminator = Terminator::Unreachable;
            raw.ir.blocks[block].handlers.clear();
            raw.set_statements(block, vec![]);
            raw.ir.blocks[block].caught_exception = None;
            raw.events[block].clear();
        }
        // A shared handler's original type may have included a now-dead catch
        // edge. Its entry value is typed by the dispatch edges that still exist.
        let mut caught_types: IdVec<BlockId, _> = vec![None; raw.ir.blocks.len()].into();
        for (block, live) in reachable.iter_enumerated().map(|(id, &live)| (id, live)) {
            if !live || throws[block].is_empty() {
                continue;
            }
            for edge in crate::cfg::dispatch::effective(&raw.ir.blocks[block].handlers) {
                let incoming = JvmType::Object(
                    edge.catch_type
                        .clone()
                        .unwrap_or_else(|| "java/lang/Throwable".into()),
                );
                let fact = &mut caught_types[edge.target];
                if fact.as_ref().is_some_and(|existing| *existing != incoming) {
                    *fact = Some(JvmType::Object("java/lang/Throwable".into()));
                } else {
                    *fact = Some(incoming);
                }
            }
        }
        for (handler, block) in raw.ir.blocks.iter_enumerated_mut() {
            let caught = &mut block.caught_exception;
            if let Some(value) = *caught {
                if let Some(ty) = &caught_types[handler] {
                    raw.ir.values[value].ty = ty.clone();
                } else {
                    *caught = None;
                }
            }
        }
        if reachable.iter().any(|&live| !live) {
            // Keep IDs stable while removing facts and original store/discard
            // roots belonging to blocks with no executable entry.
            for value in &mut raw.ir.values {
                if !reachable[value.block] {
                    value.kind = ValueKind::Phi {
                        inputs: vec![],
                        slot: None,
                    };
                }
            }
            raw.retained
                .retain(|&value| reachable[raw.ir.values[value].block]);
            raw.local_accesses.retain(|access| {
                let block = cfg
                    .block_at_pc(instructions, access.pc)
                    .expect("local access belongs to a decoded instruction");
                reachable[block]
            });
        }
        if !changed {
            return folded;
        }
        super::lift::canonicalize(raw);
    }
}

fn integer(value: &ValueKind) -> Option<i32> {
    match value {
        ValueKind::Literal(Literal::Int(value)) => Some(*value),
        _ => None,
    }
}

fn dominated_comparisons(ir: &MethodIr) -> IdVec<BlockId, Option<bool>> {
    let successors: IdVec<BlockId, Vec<BlockId>> = ir
        .blocks
        .iter()
        .map(|block| {
            let mut targets = block.terminator.successors();
            targets.extend(block.handlers.iter().map(|handler| handler.target));
            targets.sort_unstable();
            targets.dedup();
            targets
        })
        .collect();
    let mut predecessors: IdVec<BlockId, Vec<BlockId>> = vec![Vec::new(); ir.blocks.len()].into();
    for (source, targets) in successors.iter_enumerated() {
        for &target in targets {
            predecessors[target].push(source);
        }
    }
    let dom = crate::cfg::Dominators::new(&successors, &predecessors, ir.entry);
    // On the last normal entry to the arm, the guard observed this definition.
    // Reexecuting a definition that dominates the guard must pass back through
    // the arm before reaching a block dominated by the arm.
    let same = |left: ValueId, right: ValueId, guard: BlockId| match (
        &ir.values[left].kind,
        &ir.values[right].kind,
    ) {
        (ValueKind::Literal(a), ValueKind::Literal(b)) => a.same_constant(b),
        _ => left == right && dom.dominates(ir.values[left].block, guard),
    };
    ir.blocks
        .iter_enumerated()
        .map(|(block, body)| {
            let Terminator::Branch { condition, .. } = &body.terminator else {
                return None;
            };
            let mut parent = dom.idom[block];
            while let Some(guard) = parent {
                if guard == block {
                    break;
                }
                if let Terminator::Branch {
                    condition: previous,
                    then_target,
                    else_target,
                } = &ir.blocks[guard].terminator
                    && then_target != else_target
                {
                    let op = if same(condition.left, previous.left, guard)
                        && same(condition.right, previous.right, guard)
                    {
                        previous.op
                    } else if same(condition.left, previous.right, guard)
                        && same(condition.right, previous.left, guard)
                    {
                        previous.op.reversed()
                    } else {
                        if guard == ir.entry {
                            break;
                        }
                        parent = dom.idom[guard];
                        continue;
                    };
                    for (target, truth) in [(*then_target, true), (*else_target, false)] {
                        if target != ir.entry
                            && predecessors[target].as_slice() == [guard]
                            && dom.dominates(target, block)
                            && !ir.blocks[guard]
                                .handlers
                                .iter()
                                .any(|handler| handler.target == target)
                            && let Some(result) = implied_comparison(op, truth, condition.op)
                        {
                            return Some(result);
                        }
                    }
                }
                if guard == ir.entry {
                    break;
                }
                parent = dom.idom[guard];
            }
            None
        })
        .collect()
}

// JVM branches compare ints (including fcmp results) or test reference equality.
// The latter only distinguishes Equal from the two unequal outcomes.
fn implied_comparison(guard: CompareOp, truth: bool, test: CompareOp) -> Option<bool> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let mut results = [Less, Equal, Greater]
        .into_iter()
        .filter(|&order| guard.test(Some(order)) == truth)
        .map(|order| test.test(Some(order)));
    let first = results.next()?;
    results.all(|result| result == first).then_some(first)
}

fn compare(left: &ValueKind, right: &ValueKind, op: CompareOp) -> Option<bool> {
    let order = if let (Some(left), Some(right)) = (integer(left), integer(right)) {
        left.cmp(&right)
    } else {
        match (left, right) {
            (ValueKind::Literal(Literal::Null), ValueKind::Literal(Literal::Null))
                if matches!(op, CompareOp::Eq | CompareOp::Ne) =>
            {
                std::cmp::Ordering::Equal
            }
            _ => return None,
        }
    };
    Some(op.test(Some(order)))
}

#[cfg(test)]
#[path = "../../tests/unit/feasible.rs"]
mod tests;
