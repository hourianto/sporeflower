//! Recover a stored unit update at its one old-value consumer. Original frame
//! stores establish mutation; ordered effects prove the delayed commit safe.
//! The ordinary storage coalescer then joins snapshots when they do not interfere.
use super::lift::RawIr;
use super::local_effects::{self, Effect};
use super::scheduled::{self, ValueUse};
use super::{BinaryOp, JvmType, Literal, LocalId, MethodIr, Statement, ValueId, ValueKind};
use crate::index::BlockId;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
enum Consumer {
    Value(ValueId),
    Statement(usize),
    Terminator,
}

/// Keep successive array offsets relative to their common cursor. Reassociation
/// happens on immutable int SSA values, before scheduling chooses snapshots.
pub(super) fn fold_index_offsets(raw: &mut RawIr) {
    use super::lift::EventKind;
    let mut indices = None;
    for access in raw.local_accesses.iter().filter(|access| access.store) {
        let next = access.value;
        let Some((old, step)) = int_offset(&raw.ir, next) else {
            continue;
        };
        if access.replaced != Some(old) || raw.ir.values[next].block != raw.ir.values[old].block {
            continue;
        }
        let Some((base, offset)) = int_offset(&raw.ir, old) else {
            continue;
        };
        let indices = indices.get_or_insert_with(|| {
            raw.events
                .iter()
                .flatten()
                .filter_map(|event| match event.kind {
                    EventKind::Define(id) => match raw.ir.values[id].kind {
                        ValueKind::ArrayLoad { index, .. } => Some(index),
                        _ => None,
                    },
                    EventKind::Action(Statement::ArrayStore { index, .. }) => Some(index),
                    _ => None,
                })
                .collect::<crate::hash::HashSet<_>>()
        });
        if !indices.contains(&old) || !indices.contains(&base) {
            continue;
        }
        // Preserve the written strides when their sum would spell a wrapped offset.
        let Some(offset) = offset.checked_add(step) else {
            continue;
        };
        raw.ir.values[next].kind = if offset == 0 {
            ValueKind::Alias(base)
        } else {
            let at = &raw.ir.values[next];
            let right = raw.ir.push_value(
                ValueKind::Literal(Literal::Int(offset)),
                JvmType::Int,
                at.block,
                at.pc,
                None,
            );
            ValueKind::Binary {
                op: BinaryOp::Add,
                left: base,
                right,
            }
        };
    }
}

pub(super) fn recover(raw: &mut RawIr) {
    let stored: BTreeSet<_> = raw
        .local_accesses
        .iter()
        .filter(|a| a.store)
        .map(|a| a.value)
        .collect();
    let mut updates: Vec<_> = raw
        .local_accesses
        .iter()
        .filter_map(|access| {
            let (old, increment) = unit_update(&raw.ir, access.value)?;
            raw.ir.values[old].local?;
            raw.ir.values[access.value].local?;
            (access.store
                && (access.replaced == Some(old) || carried(&raw.ir, &stored, old, access.value)))
            .then_some((
                raw.ir.values[access.value].block,
                access.pc,
                access.value,
                old,
                increment,
            ))
        })
        .collect();
    updates.sort_unstable_by_key(|&(block, pc, next, ..)| (block, std::cmp::Reverse(pc), next));
    updates.dedup();
    if updates.is_empty() {
        return;
    }
    let liveness = if updates
        .iter()
        .any(|(block, ..)| !raw.ir.blocks[*block].handlers.is_empty())
    {
        let Ok(liveness) = super::scheduled_liveness::LocalLiveness::analyze(&raw.ir) else {
            return;
        };
        Some(liveness)
    } else {
        None
    };
    // This pass precedes coalescing. Keep that storage-identity precondition
    // explicit: the first read of this local must be the selected SSA read.
    let mut owners = vec![0usize; raw.ir.locals.len()];
    for value in &raw.ir.values {
        if let Some(local) = value.local {
            owners[local.index()] += 1;
        }
    }
    let mut escaped = BTreeSet::new();
    for (block, body) in raw.ir.blocks.iter_enumerated() {
        for value in body
            .statements
            .iter()
            .flat_map(|s| scheduled::statement_values(&raw.ir, s).operations())
            .chain(scheduled::terminator_values(&raw.ir, &body.terminator).operations())
        {
            if raw.ir.values[value].block != block {
                escaped.insert(value);
            }
        }
    }
    let mut budget = 1_000_000usize;
    for (block, pc, next, old, increment) in updates {
        let (Some(source), Some(destination)) =
            (raw.ir.values[old].local, raw.ir.values[next].local)
        else {
            continue;
        };
        if source == destination
            || raw.ir.locals[source].ty != JvmType::Int
            || raw.ir.locals[destination].ty != JvmType::Int
            || owners[source.index()] != 1
            || owners[destination.index()] != 1
        {
            continue;
        }
        let definitions: Vec<_> = raw.ir.blocks[block]
            .statements
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                matches!(s, Statement::Assign { value: ValueUse::Definition(v), .. } if *v == next)
                    .then_some(i)
            })
            .collect();
        let [definition] = definitions.as_slice() else {
            continue;
        };
        let targets = consumers(raw, block, old, next, pc, &escaped, &mut budget);
        let [target] = targets.as_slice() else {
            continue;
        };
        let observed = liveness.as_ref().is_some_and(|liveness| {
            crate::cfg::dispatch::effective(&raw.ir.blocks[block].handlers).any(|handler| {
                liveness
                    .at_handler(&raw.ir, handler.target)
                    .contains(&destination)
            })
        });
        let mut reached = false;
        let valid = raw.ir.blocks[block].statements[definition + 1..]
            .iter()
            .map(|s| local_effects::statement(&raw.ir, s, observed))
            .chain(std::iter::once_with(|| {
                local_effects::terminator(&raw.ir, &raw.ir.blocks[block].terminator, observed)
            }))
            .all(|effect| safe_commit(&effect, source, destination, observed, &mut reached));
        if !valid || !reached {
            continue;
        }
        let update = raw.ir.values.push(super::Value {
            local: None,
            kind: ValueKind::LocalUpdate {
                local: destination,
                value: next,
                increment,
            },
            ty: JvmType::Int,
            pc,
            block,
        });
        target.replace(raw, block, old, update);
        raw.ir.blocks[block].statements[*definition] = Statement::Assign {
            local: destination,
            value: ValueUse::Reference(old),
        };
    }
}

/// Before the sole old read, neither snapshot may change and the updated one
/// cannot be observed. Conditional evaluation must reach that read on all arms.
fn safe_commit(
    effect: &Effect,
    old: LocalId,
    next: LocalId,
    observed: bool,
    reached: &mut bool,
) -> bool {
    if *reached {
        return true;
    }
    match effect {
        Effect::Read(local) if *local == old => {
            *reached = true;
            true
        }
        Effect::Read(local) => *local != next,
        Effect::Write { local, .. } => *local != old && *local != next,
        Effect::Throw => !observed,
        Effect::Sequence(effects) => effects
            .iter()
            .all(|e| safe_commit(e, old, next, observed, reached)),
        Effect::Choice(yes, no) => {
            let mut other = *reached;
            safe_commit(yes, old, next, observed, reached)
                && safe_commit(no, old, next, observed, &mut other)
                && *reached == other
        }
        Effect::Empty => true,
    }
}

fn unit_update(ir: &MethodIr, value: ValueId) -> Option<(ValueId, bool)> {
    let (left, step) = int_offset(ir, value)?;
    (step == 1 || step == -1).then_some((left, step == 1))
}

fn int_offset(ir: &MethodIr, value: ValueId) -> Option<(ValueId, i32)> {
    let ValueKind::Binary {
        op: op @ (BinaryOp::Add | BinaryOp::Sub),
        left,
        right,
    } = ir.values[value].kind
    else {
        return None;
    };
    let ValueKind::Literal(Literal::Int(step)) = ir.values[right].kind else {
        return None;
    };
    let offset = if op == BinaryOp::Sub {
        step.wrapping_neg()
    } else {
        step
    };
    (ir.values[value].ty == JvmType::Int).then_some((left, offset))
}

fn carried(ir: &MethodIr, stored: &BTreeSet<ValueId>, old: ValueId, next: ValueId) -> bool {
    let mut seen = BTreeSet::new();
    let mut pending = vec![old];
    while let Some(value) = pending.pop() {
        if value == next {
            return true;
        }
        if !seen.insert(value) {
            continue;
        }
        if let ValueKind::Phi {
            slot: Some(_),
            inputs,
        } = &ir.values[value].kind
        {
            pending.extend(
                inputs
                    .iter()
                    .filter(|i| i.throw_pc.is_none())
                    .map(|i| i.value),
            );
        } else if stored.contains(&value)
            && let Some((previous, _)) = unit_update(ir, value)
        {
            pending.push(previous);
        }
    }
    false
}

impl Consumer {
    fn replace(self, raw: &mut RawIr, block: BlockId, old: ValueId, replacement: ValueId) {
        let map = |value| if value == old { replacement } else { value };
        match self {
            Self::Value(value) => raw.ir.values[value].kind.map_operands(map),
            Self::Statement(index) => raw.ir.blocks[block].statements[index].map_operands(map),
            Self::Terminator => raw.ir.blocks[block].terminator.map_operands(map),
        }
    }
}

fn consumers(
    raw: &RawIr,
    block: BlockId,
    old: ValueId,
    next: ValueId,
    pc: u32,
    escaped: &BTreeSet<ValueId>,
    budget: &mut usize,
) -> Vec<Consumer> {
    let mut pending = Vec::new();
    let mut targets = Vec::new();
    for (index, statement) in raw.ir.blocks[block].statements.iter().enumerate() {
        scheduled::for_each_statement_root(statement, |usage| {
            pending.push((usage, Consumer::Statement(index)))
        });
    }
    pending.extend(
        raw.ir.blocks[block]
            .terminator
            .operands()
            .into_iter()
            .map(|v| (ValueUse::Reference(v), Consumer::Terminator)),
    );
    while let Some((usage, owner)) = pending.pop() {
        let Some(remaining) = budget.checked_sub(1) else {
            return Vec::new();
        };
        *budget = remaining;
        if usage == ValueUse::Reference(old) {
            let eligible = match owner {
                Consumer::Value(value) => {
                    raw.ir.values[value].pc >= pc && !escaped.contains(&value)
                }
                Consumer::Statement(index) => raw.statement_pcs(block)[index] >= pc,
                Consumer::Terminator => true,
            };
            if !eligible {
                return Vec::new();
            }
            targets.push(owner);
        } else if usage.value() != next {
            if matches!(
                raw.ir.values[usage.value()].kind,
                ValueKind::LocalUpdate { .. }
            ) {
                if raw.ir.values[usage.value()]
                    .kind
                    .local_write()
                    .map(|(local, _)| local)
                    == raw.ir.values[old].local
                    || scheduled::values(&raw.ir, usage)
                        .any(|child| child == ValueUse::Reference(old))
                {
                    return Vec::new();
                }
                continue;
            }
            usage.for_each_child(&raw.ir, |child| {
                pending.push((child, Consumer::Value(usage.value())))
            });
        }
    }
    targets
}
