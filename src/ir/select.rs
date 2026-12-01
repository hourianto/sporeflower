//! Recover the source owner of a choice. One result becomes a lazy expression;
//! operands of a shared consumer belong to the complete operation in each arm.
//! Scheduling retains each arm's original observable evaluation order.
use super::evaluation;
use super::lift::{Event, EventKind, RawIr};
use super::*;
use crate::hash::HashSet;
use crate::index::{BlockId, IdVec, ValueId};

pub(super) fn recover(raw: &mut RawIr, retained: Option<&HashSet<ValueId>>, code_len: usize) {
    // Limit presentation-driven duplication across the method. Large original
    // methods also need room for javac's local loads and longer jumps.
    let mut extra = ((u16::MAX as usize).saturating_sub(code_len + 1024) / 16).min(256);
    loop {
        let live = super::schedule::live_values(raw);
        let mut predecessors: IdVec<BlockId, _> = vec![Vec::new(); raw.ir.blocks.len()].into();
        let mut exceptional_entry: IdVec<BlockId, _> = vec![false; raw.ir.blocks.len()].into();
        for (source, block) in raw.ir.blocks.iter_enumerated() {
            for target in block.terminator.successors() {
                predecessors[target].push(source);
            }
            for handler in crate::cfg::dispatch::effective(&block.handlers) {
                exceptional_entry[handler.target] = true;
            }
        }
        // A short-circuit predicate can share one result arm. Recover its
        // conditional evaluation before the result diamond, so values already
        // on the stack need not acquire storage merely to cross the tests.
        if retained.is_none()
            && recover_short_circuit(raw, &predecessors, &exceptional_entry, &live)
        {
            continue;
        }
        let mut changed = false;
        for header in raw.ir.blocks.ids() {
            let Terminator::Branch {
                condition,
                then_target,
                else_target,
            } = &raw.ir.blocks[header].terminator
            else {
                continue;
            };
            let (condition, left, right) = (condition.clone(), *then_target, *else_target);
            if left == right || left == header || right == header {
                continue;
            }
            let (Terminator::Goto(join), Terminator::Goto(other)) = (
                &raw.ir.blocks[left].terminator,
                &raw.ir.blocks[right].terminator,
            ) else {
                continue;
            };
            let join = *join;
            if join != *other || [header, left, right].contains(&join) {
                continue;
            }
            if predecessors[left] != [header]
                || predecessors[right] != [header]
                || predecessors[join].len() != 2
                || !predecessors[join].contains(&left)
                || !predecessors[join].contains(&right)
            {
                continue;
            }
            if [left, right, join]
                .iter()
                .any(|&block| exceptional_entry[block])
            {
                continue;
            }
            // Pure control/return blocks can sit just outside an exception
            // table range. A source expression needs the same handlers only
            // at operations that can actually transfer to them.
            let throwing: Vec<_> = [header, left, right, join]
                .into_iter()
                .filter(|&block| {
                    matches!(raw.ir.blocks[block].terminator, Terminator::Throw { .. })
                        || raw.events[block].iter().any(|event| match event.kind {
                            EventKind::Define(value) => raw.ir.values[value].may_throw(),
                            EventKind::Action(_)
                            | EventKind::Allocate(_)
                            | EventKind::ReadTarget(_) => true,
                            EventKind::ThrowPoint => false,
                        })
                })
                .collect();
            let scope = throwing.first().copied().unwrap_or(header);
            if throwing
                .iter()
                .any(|&block| raw.ir.blocks[block].handlers != raw.ir.blocks[scope].handlers)
            {
                continue;
            }
            // Each retained definition needs its original execution path and
            // binding, even when it also supplies the result of the choice.
            if retained.is_some_and(|ids| {
                [left, right].iter().any(|&arm| {
                    raw.events[arm].iter().any(
                        |event| matches!(event.kind, EventKind::Define(id) if ids.contains(&id)),
                    )
                })
            }) {
                continue;
            }
            let handlers = raw.ir.blocks[scope].handlers.clone();
            if recover_expression(
                raw,
                [header, left, right, join],
                condition,
                &handlers,
                &live,
                retained.is_some(),
            ) || retained.is_none()
                && project_consumer(raw, &[left, right], join, Some(&handlers), &live, 1).is_some()
            {
                changed = true;
                break;
            }
        }
        // All incoming edges still execute the shared consumer when the
        // operands come from separate guards or switch cases.
        if !changed && retained.is_none() && extra != 0 {
            let mut stack_inputs: IdVec<BlockId, u8> = vec![0; raw.ir.blocks.len()].into();
            for (id, value) in raw.ir.values.iter_enumerated() {
                if live[id] && matches!(value.kind, ValueKind::Phi { slot: None, .. }) {
                    stack_inputs[value.block] = stack_inputs[value.block].saturating_add(1);
                }
            }
            for join in raw.ir.blocks.ids().filter(|&join| stack_inputs[join] >= 2) {
                let arms = predecessors[join].as_slice();
                if arms.len() < 2
                    || exceptional_entry[join]
                    || arms.contains(&join)
                    || !arms.iter().all(|&arm| {
                        matches!(raw.ir.blocks[arm].terminator,
                        Terminator::Goto(target) if target == join)
                            && raw.ir.blocks[arm].handlers == raw.ir.blocks[join].handlers
                    })
                {
                    continue;
                }
                let copies = arms.len() - 1;
                if let Some(cost) =
                    project_consumer(raw, arms, join, None, &live, extra.min(48) / copies)
                {
                    extra -= copies * cost;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

fn recover_expression(
    raw: &mut RawIr,
    [header, left, right, join]: [BlockId; 4],
    condition: Condition,
    handlers: &[crate::cfg::HandlerEdge],
    live: &IdVec<ValueId, bool>,
    stack_only: bool,
) -> bool {
    let phis: Vec<_> = raw
        .ir
        .values
        .iter_enumerated()
        .filter_map(|(id, value)| {
            (live[id] && value.block == join && matches!(value.kind, ValueKind::Phi { .. }))
                .then_some(id)
        })
        .collect();
    if phis.len() != 1 {
        return false;
    }
    // Catch locals are also outputs. Stable incoming snapshots can be
    // taken before the choice, but an arm-dependent local needs the CFG.
    if !stable_exception_inputs(raw, &[left, right], live) {
        return false;
    }
    let value = phis[0];
    let ValueKind::Phi { inputs, slot } = &raw.ir.values[value].kind else {
        unreachable!()
    };
    if inputs.len() != 2 || inputs.iter().any(|input| input.throw_pc.is_some()) {
        return false;
    }
    // Stack results and semantic Boolean producers must normalize before
    // control-flow structuring. Other storage choices retain their branch
    // scopes until source planning chooses a presentation.
    if slot.is_some() && (stack_only || raw.ir.values[value].ty != JvmType::Boolean) {
        return false;
    }
    let Some(then_value) = inputs
        .iter()
        .find(|input| input.block == left)
        .map(|input| input.value)
    else {
        return false;
    };
    let Some(else_value) = inputs
        .iter()
        .find(|input| input.block == right)
        .map(|input| input.value)
    else {
        return false;
    };
    if !region_is_expression(raw, left, &[then_value], Some(value), live)
        || !region_is_expression(raw, right, &[else_value], Some(value), live)
    {
        return false;
    }
    let pc = raw.ir.blocks[left].pc.max(raw.ir.blocks[right].pc);
    raw.ir.values[value].kind = ValueKind::Select {
        condition,
        then_value,
        else_value,
    };
    raw.ir.values[value].pc = pc;
    raw.ir.values[value].block = header;
    raw.ir.blocks[header].handlers = handlers.to_vec();
    let mut regions = [Vec::new(), Vec::new()];
    for (index, arm) in [left, right].into_iter().enumerate() {
        let events = std::mem::take(&mut raw.events[arm]);
        for event in &events {
            if let EventKind::Define(id) = event.kind {
                raw.ir.values[id].block = header;
                regions[index].push(id);
            }
        }
        raw.events[header].extend(events);
        raw.ir.blocks[arm].terminator = Terminator::Unreachable;
        raw.ir.blocks[arm].handlers.clear();
    }
    raw.conditional_regions.insert(value, regions);
    raw.events[header].push(Event {
        pc,
        kind: EventKind::Define(value),
    });
    let events = std::mem::take(&mut raw.events[join]);
    raw.events[header].extend(events);
    raw.ir.blocks[header].terminator =
        std::mem::replace(&mut raw.ir.blocks[join].terminator, Terminator::Unreachable);
    raw.ir.blocks[join].handlers.clear();
    for source in &mut raw.ir.values {
        if source.block == join {
            source.block = header;
        }
        if let ValueKind::Phi { inputs, .. } = &mut source.kind {
            for input in inputs {
                if input.block == join
                    || input.throw_pc.is_some() && [left, right].contains(&input.block)
                {
                    input.block = header;
                }
            }
        }
    }
    true
}

/// Discover an operand slice without changing the join. The last event is
/// the consumer; every earlier definition must feed that operation.
struct Consumer {
    end: usize,
    result: Option<ValueId>,
    prefix_defs: Vec<ValueId>,
    external: HashSet<ValueId>,
}

fn find_consumer(
    raw: &RawIr,
    join: BlockId,
    min_inputs: usize,
    allowance: usize,
) -> Option<Consumer> {
    let stack_input = |id: &ValueId| {
        let value = &raw.ir.values[*id];
        value.block == join && matches!(value.kind, ValueKind::Phi { slot: None, .. })
    };
    let mut definitions = Vec::new();
    for (index, event) in raw.events[join].iter().enumerate() {
        if matches!(event.kind, EventKind::ThrowPoint) {
            continue;
        }
        if definitions.len() >= allowance {
            return None;
        }
        let (result, operands) = match &event.kind {
            EventKind::Action(Statement::ConstructorCall { .. } | Statement::Monitor { .. }) => {
                return None;
            }
            EventKind::Action(action) => (None, action.operands()),
            EventKind::Define(id)
                if !matches!(
                    raw.ir.values[*id].kind,
                    ValueKind::Allocation { .. }
                        | ValueKind::New { .. }
                        | ValueKind::ArrayInitializer { .. }
                        | ValueKind::Select { .. }
                ) =>
            {
                (Some(*id), raw.ir.values[*id].kind.operands())
            }
            _ => return None,
        };
        if definitions.is_empty()
            || result.is_none_or(|id| matches!(raw.ir.values[id].kind, ValueKind::Call { .. }))
        {
            let mut roots: HashSet<_> = operands.into_iter().collect();
            for &id in definitions.iter().rev() {
                if !roots.remove(&id) {
                    return None;
                }
                raw.ir.values[id].kind.for_each_operand(|operand| {
                    roots.insert(operand);
                });
            }
            if roots.iter().filter(|id| stack_input(id)).count() >= min_inputs {
                return Some(Consumer {
                    end: index,
                    result,
                    prefix_defs: definitions,
                    external: roots,
                });
            }
        }
        let id = result?;
        if !matches!(
            raw.ir.values[id].kind,
            ValueKind::Field { .. }
                | ValueKind::ArrayLoad { .. }
                | ValueKind::ArrayLength { .. }
                | ValueKind::Binary { .. }
                | ValueKind::Unary { .. }
                | ValueKind::Cast { .. }
                | ValueKind::Literal(_)
        ) {
            return None;
        }
        definitions.push(id);
    }
    None
}

/// Bytecode can share an operation after choosing all its operands. Rebind that
/// first consumer to each incoming frame before scheduling would give its stack
/// tuple synthetic storage. A value consumer leaves one result phi; an action
/// leaves none. Existing expression ownership and ordering then apply normally.
fn project_consumer(
    raw: &mut RawIr,
    arms: &[BlockId],
    join: BlockId,
    diamond_handlers: Option<&[crate::cfg::HandlerEdge]>,
    live: &IdVec<ValueId, bool>,
    allowance: usize,
) -> Option<usize> {
    let Consumer {
        end,
        result,
        prefix_defs,
        external,
    } = find_consumer(
        raw,
        join,
        if diamond_handlers.is_some() { 1 } else { 2 },
        allowance,
    )?;
    // A recovered select keeps its arm events in the parent block. Their
    // positions describe evaluation order inside the arm, not an unconditional
    // computation that every predecessor can execute.
    if raw
        .conditional_regions
        .values()
        .flatten()
        .flatten()
        .any(|id| Some(*id) == result || prefix_defs.contains(id))
    {
        return None;
    }
    let cost = prefix_defs.len() + 1;
    let mut selected: HashSet<_> = prefix_defs.iter().copied().collect();
    let mut incoming = crate::hash::HashMap::default();
    for (value, source) in raw.ir.values.iter_enumerated() {
        if source.block != join || !live[value] && !external.contains(&value) {
            continue;
        }
        let ValueKind::Phi { inputs, slot } = &source.kind else {
            if external.contains(&value) {
                return None;
            }
            continue;
        };
        if slot.is_none() && external.contains(&value) {
            selected.insert(value);
        }
        if inputs.len() != arms.len()
            || inputs.iter().any(|input| {
                input.throw_pc.is_some()
                    || !arms.contains(&input.block)
                    || incoming.insert((value, input.block), input.value).is_some()
            })
        {
            return None;
        }
    }
    // An operand tuple is owned here only if no later computation, local state,
    // or exceptional snapshot also needs the selected stack values.
    let reads_selected =
        |operands: Vec<ValueId>| operands.iter().any(|value| selected.contains(value));
    if raw.ir.values.iter_enumerated().any(|(id, value)| {
        let mut escapes = false;
        if live[id] && Some(id) != result && !prefix_defs.contains(&id) {
            value.kind.for_each_operand(|operand| escapes |= selected.contains(&operand));
        }
        escapes
    }) || raw.events.iter_enumerated().any(|(block, events)| {
        events.iter().enumerate().any(|(position, event)| {
            (block != join || position > end)
                && matches!(&event.kind, EventKind::Action(action) if reads_selected(action.operands()))
        })
    }) || raw.ir.blocks.iter().any(|block| reads_selected(block.terminator.operands())) {
        return None;
    }
    let prefix: Vec<_> = raw.events[join].drain(..=end).collect();
    let mut results = Vec::new();
    for &arm in arms {
        if let Some(handlers) = diamond_handlers {
            raw.ir.blocks[arm].handlers = handlers.to_vec();
        }
        for event in &prefix {
            let mut event = event.clone();
            let bind = |value| incoming.get(&(value, arm)).copied().unwrap_or(value);
            match &mut event.kind {
                EventKind::Action(action) => action.map_operands(bind),
                EventKind::Define(value) => {
                    let mut source = raw.ir.values[*value].clone();
                    source.block = arm;
                    source.kind.map_operands(bind);
                    let copy = raw.ir.values.push(source);
                    incoming.insert((*value, arm), copy);
                    if Some(*value) == result {
                        results.push(PhiInput {
                            block: arm,
                            throw_pc: None,
                            value: copy,
                        });
                    }
                    *value = copy;
                }
                _ => (),
            }
            raw.events[arm].push(event);
        }
    }
    if let Some(value) = result {
        raw.ir.values[value].kind = ValueKind::Phi {
            inputs: results,
            slot: None,
        };
    }
    // Keep the moved instruction's precise catch snapshots on both paths.
    for value in &mut raw.ir.values {
        let ValueKind::Phi { inputs, .. } = &mut value.kind else {
            continue;
        };
        let mut moved = Vec::new();
        inputs.retain(|input| {
            if input.block != join
                || !input.throw_pc.is_some_and(|pc| {
                    prefix
                        .iter()
                        .any(|event| event.pc == pc && matches!(event.kind, EventKind::ThrowPoint))
                })
            {
                return true;
            }
            for &arm in arms {
                moved.push(PhiInput {
                    block: arm,
                    value: incoming
                        .get(&(input.value, arm))
                        .copied()
                        .unwrap_or(input.value),
                    ..input.clone()
                });
            }
            false
        });
        inputs.extend(moved);
    }
    Some(cost)
}

fn recover_short_circuit(
    raw: &mut RawIr,
    predecessors: &IdVec<BlockId, Vec<BlockId>>,
    exceptional_entry: &IdVec<BlockId, bool>,
    live: &IdVec<ValueId, bool>,
) -> bool {
    for header in raw.ir.blocks.ids() {
        let Terminator::Branch {
            condition,
            then_target,
            else_target,
        } = &raw.ir.blocks[header].terminator
        else {
            continue;
        };
        let (condition, then_target, else_target) = (condition.clone(), *then_target, *else_target);
        for (tail, shared) in [(then_target, else_target), (else_target, then_target)] {
            if [header, shared].contains(&tail)
                || shared == header
                || predecessors[tail] != [header]
                || exceptional_entry[tail]
                || raw.ir.blocks[tail].handlers != raw.ir.blocks[header].handlers
            {
                continue;
            }
            let Terminator::Branch {
                condition: next,
                then_target: next_then,
                else_target: next_else,
            } = &raw.ir.blocks[tail].terminator
            else {
                continue;
            };
            let (next, next_then, next_else) = (next.clone(), *next_then, *next_else);
            let other = if next_then == shared {
                next_else
            } else if next_else == shared {
                next_then
            } else {
                continue;
            };
            if [header, tail, shared].contains(&other)
                || predecessors[other] != [tail]
                || predecessors[shared].len() != 2
                || !predecessors[shared].contains(&header)
                || !predecessors[shared].contains(&tail)
            {
                continue;
            }
            let (Terminator::Goto(join), Terminator::Goto(other_join)) = (
                &raw.ir.blocks[shared].terminator,
                &raw.ir.blocks[other].terminator,
            ) else {
                continue;
            };
            if join != other_join
                || [header, tail, shared, other].contains(join)
                || !collapsed_inputs_agree(raw, header, tail, live)
                || !stable_exception_inputs(raw, &[tail], live)
                || !region_is_expression(raw, tail, &[next.left, next.right], None, live)
            {
                continue;
            }
            let pc = raw.ir.blocks[tail].pc;
            let yes = raw.ir.values.next_id();
            raw.ir.values.push(Value {
                local: None,
                kind: ValueKind::Literal(Literal::Int(1)),
                ty: JvmType::Boolean,
                pc,
                block: header,
            });
            let no = raw.ir.values.next_id();
            raw.ir.values.push(Value {
                local: None,
                kind: ValueKind::Literal(Literal::Int(0)),
                ty: JvmType::Boolean,
                pc,
                block: header,
            });
            let next_result = raw.ir.values.next_id();
            raw.ir.values.push(Value {
                local: None,
                kind: ValueKind::Select {
                    condition: next,
                    then_value: if next_then == shared { yes } else { no },
                    else_value: if next_else == shared { yes } else { no },
                },
                ty: JvmType::Boolean,
                pc,
                block: header,
            });
            let result = raw.ir.values.next_id();
            raw.ir.values.push(Value {
                local: None,
                kind: ValueKind::Select {
                    condition,
                    then_value: if then_target == shared {
                        yes
                    } else {
                        next_result
                    },
                    else_value: if else_target == shared {
                        yes
                    } else {
                        next_result
                    },
                },
                ty: JvmType::Boolean,
                pc,
                block: header,
            });
            let mut owned = Vec::new();
            let events = std::mem::take(&mut raw.events[tail]);
            for event in &events {
                if let EventKind::Define(value) = event.kind {
                    raw.ir.values[value].block = header;
                    owned.push(value);
                }
            }
            owned.push(next_result);
            raw.events[header].extend(events);
            raw.events[header].push(Event {
                pc,
                kind: EventKind::Define(next_result),
            });
            raw.events[header].push(Event {
                pc,
                kind: EventKind::Define(result),
            });
            raw.conditional_regions
                .insert(next_result, [Vec::new(), Vec::new()]);
            raw.conditional_regions.insert(
                result,
                if then_target == tail {
                    [owned, Vec::new()]
                } else {
                    [Vec::new(), owned]
                },
            );
            raw.ir.blocks[header].terminator = Terminator::Branch {
                condition: Condition {
                    op: CompareOp::Ne,
                    left: result,
                    right: no,
                },
                then_target: shared,
                else_target: other,
            };
            raw.ir.blocks[tail].terminator = Terminator::Unreachable;
            raw.ir.blocks[tail].handlers.clear();
            for value in &mut raw.ir.values {
                if let ValueKind::Phi { inputs, .. } = &mut value.kind {
                    for input in inputs {
                        if input.block == tail {
                            input.block = header;
                        }
                    }
                }
            }
            return true;
        }
    }
    false
}

/// Collapsing two predecessor edges is valid only when every surviving phi
/// observes the same incoming frame value on those edges. Stores of existing
/// values (parameters, literals, or earlier definitions) create no Define event
/// in the tail and therefore cannot be detected by expression ownership alone.
fn collapsed_inputs_agree(
    raw: &RawIr,
    header: BlockId,
    tail: BlockId,
    live: &IdVec<ValueId, bool>,
) -> bool {
    raw.ir.values.iter_enumerated().all(|(id, value)| {
        if !live[id] {
            return true;
        }
        let ValueKind::Phi { inputs, .. } = &value.kind else {
            return true;
        };
        let mut incoming = None;
        inputs.iter().all(|input| {
            if input.throw_pc.is_some() || ![header, tail].contains(&input.block) {
                return true;
            }
            if incoming.is_some_and(|value| value != input.value) {
                return false;
            }
            incoming = Some(input.value);
            true
        })
    })
}

fn stable_exception_inputs(raw: &RawIr, arms: &[BlockId], live: &IdVec<ValueId, bool>) -> bool {
    raw.ir.values.iter_enumerated().all(|(id, value)| {
        if !live[id] {
            return true;
        }
        let ValueKind::Phi { inputs, .. } = &value.kind else {
            return true;
        };
        let mut snapshot = None;
        inputs.iter().all(|input| {
            if input.throw_pc.is_none() || !arms.contains(&input.block) {
                return true;
            }
            // The caught stack value is supplied by the exceptional edge.
            if matches!(
                raw.ir.values[input.value].kind,
                ValueKind::CaughtException { .. }
            ) {
                return true;
            }
            if arms.contains(&raw.ir.values[input.value].block)
                || snapshot.is_some_and(|old| old != input.value)
            {
                return false;
            }
            snapshot = Some(input.value);
            true
        })
    })
}

/// A Java arm is an expression DAG with one escaping result. Repeated values
/// are captured at their first use inside that arm. Compare definition identity
/// and order, including nested choices, before accepting that evaluation site.
/// NEW starts allocation/class initialization before its argument expressions;
/// its constructor invocation completes afterward. Both boundaries participate.
pub(super) fn region_is_expression(
    raw: &RawIr,
    block: BlockId,
    roots: &[ValueId],
    output: Option<ValueId>,
    live: &IdVec<ValueId, bool>,
) -> bool {
    if raw.events[block]
        .iter()
        .any(|event| matches!(event.kind, EventKind::Action(_)))
    {
        return false;
    }
    let owned: HashSet<_> = raw.events[block]
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::Define(value) => Some(value),
            _ => None,
        })
        .collect();
    let nested: HashSet<_> = raw
        .conditional_regions
        .values()
        .flatten()
        .flatten()
        .copied()
        .collect();
    let original: Vec<_> = raw.events[block]
        .iter()
        .filter_map(|event| {
            let value = match event.kind {
                EventKind::Define(value)
                | EventKind::Allocate(value)
                | EventKind::ReadTarget(value) => value,
                _ => return None,
            };
            (!nested.contains(&value))
                .then(|| evaluation::original(raw, event))
                .flatten()
        })
        .collect();
    let mut evaluated = HashSet::default();
    let mut actual = Vec::new();
    for &root in roots {
        evaluation::expression(
            raw,
            root,
            true,
            |value, _| owned.contains(&value) && evaluated.insert(value),
            |operation| actual.push(operation),
        );
    }
    if actual != original {
        return false;
    }
    // Values used after the join, in another arm, or by an exception snapshot
    // constitute additional outputs even when the region has only one phi.
    let references_owned =
        |operands: Vec<ValueId>| operands.iter().any(|operand| owned.contains(operand));
    if raw.ir.values.iter_enumerated().any(|(id, value)| {
        if !live[id] || Some(id) == output || owned.contains(&id) {
            return false;
        }
        let mut escapes = false;
        value.kind.for_each_operand(|operand| {
            escapes = escapes || owned.contains(&operand);
        });
        escapes
    }) {
        return false;
    }
    if raw.events.iter().flatten().any(|event| {
        matches!(&event.kind, EventKind::Action(action) if references_owned(action.operands()))
    }) {
        return false;
    }
    if raw
        .ir
        .blocks
        .iter_enumerated()
        .any(|(id, source)| id != block && references_owned(source.terminator.operands()))
    {
        return false;
    }
    raw.captures_dominate_reads(roots, &owned)
}
