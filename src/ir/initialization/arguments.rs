use super::*;

struct Boundary {
    block: BlockId,
    pc: u32,
}

struct LocalUses {
    spills: HashSet<LocalId>,
    liveness: Option<super::super::scheduled_liveness::LocalLiveness>,
}

/// Physical local coalescing can make a catch-visible argument an ordinary
/// assignment expression. At this point the handler reads the very same local,
/// so a throwing producer leaves its previous value intact.
pub(super) fn inline(raw: &mut RawIr, sites: &[InitializationSite]) -> bool {
    let mut changed = false;
    let mut spills = None;
    let mut boundaries: BTreeMap<_, _> = sites.iter().map(|site| (site.pc, site.block)).collect();
    for (block, events) in raw.events.iter_enumerated() {
        for event in events {
            if let EventKind::Allocate(value) = event.kind
                && matches!(
                    raw.ir.values[value].kind,
                    ValueKind::ArrayInitializer { .. }
                )
            {
                boundaries.insert(event.pc, block);
            }
        }
    }
    for (&pc, &block) in boundaries.iter().rev() {
        let site = &Boundary { block, pc };
        // Scheduling can spill several operands before the same allocation. Start
        // at the consumer and recover their bindings in reverse statement
        // order; each substitution still evaluates at its original operand.
        let pcs = raw.statement_pcs(block);
        let start = pcs
            .iter()
            .position(|&origin| origin > pc)
            .unwrap_or(pcs.len());
        let count = raw.ir.blocks[site.block].statements[start..]
            .iter()
            .take_while(|stmt| matches!(stmt, Statement::Assign { .. }))
            .count();
        for index in (start..start + count).rev() {
            changed |= inline_argument_bindings(raw, site, index, &mut spills);
        }
    }
    changed
}

fn local_uses(raw: &RawIr) -> LocalUses {
    let (reads, writes) = schedule::local_access_counts(&raw.ir);
    let mut spills: HashSet<_> = raw
        .ir
        .locals
        .ids()
        .filter(|&id| {
            let local = &raw.ir.locals[id];
            reads[id] == 1
                && writes[id] == 1
                && local.parameter.is_none()
                && !local.is_this
                && !local.needs_default
        })
        .collect();
    for access in &raw.local_accesses {
        if access.store
            && let Some(local) = raw.ir.values[access.value].local
        {
            spills.remove(&local);
        }
    }
    for &value in &raw.retained {
        if let Some(local) = raw.ir.values[value].local {
            spills.remove(&local);
        }
    }
    LocalUses {
        spills,
        liveness: raw
            .ir
            .blocks
            .iter()
            .any(|b| !b.handlers.is_empty())
            .then(|| super::super::scheduled_liveness::LocalLiveness::analyze(&raw.ir).ok())
            .flatten(),
    }
}

fn inline_argument_bindings(
    raw: &mut RawIr,
    site: &Boundary,
    start: usize,
    spills: &mut Option<LocalUses>,
) -> bool {
    let ir = &raw.ir;
    let block = &ir.blocks[site.block];
    let Some(&Statement::Assign { local, value }) = block.statements.get(start) else {
        return false;
    };
    let rhs = value.value();
    let literal = value.local(ir).is_none() && matches!(ir.values[rhs].kind, ValueKind::Literal(_));
    // Moving a definition across allocation must not carry an earlier effect with it.
    if !(literal
        || value == ValueUse::Definition(rhs) && ir.values[rhs].local == Some(local))
        || ir.values[rhs].ty != ir.locals[local].ty
        || ir.values[rhs].pc <= site.pc
        || scheduled::values(ir, ValueUse::Definition(rhs)).operations().any(|id| {
            let value = &ir.values[id];
            value.kind.local_write().is_some()
                || ir.operation_is_observable(id) && value.pc <= site.pc
                || matches!(value.kind, ValueKind::New { allocation_pc, .. } | ValueKind::ArrayInitializer { allocation_pc, .. } if allocation_pc <= site.pc)
        })
    {
        return false;
    }
    // DUP/ASTORE can leave a stack result and a separate catch-visible slot.
    // In preservation mode both bindings survive. Nest the same-type copies
    // around their producer in original write order.
    let mut bindings = vec![local];
    for statement in block.statements[start + 1..]
        .iter()
        .take(schedule::MAX_EXPRESSION_DEPTH)
    {
        let Statement::Assign { local, value } = *statement else {
            break;
        };
        let read = match value {
            ValueUse::Definition(id) if let ValueKind::Alias(source) = ir.values[id].kind => {
                ir.values[source].local
            }
            _ => value.local(ir),
        };
        if read.is_none_or(|read| !bindings.contains(&read))
            || ir.locals[local].ty != ir.values[rhs].ty
        {
            break;
        }
        bindings.push(local);
    }
    let uses = spills.get_or_insert_with(|| local_uses(raw));
    let Some(ArgumentUse {
        path,
        operand,
        consumer,
        read,
    }) = argument_binding_path(ir, site, start + bindings.len(), rhs, &bindings, uses)
    else {
        return false;
    };
    let count = bindings.len();
    let drop_spill = count == 1 && read == Some(local) && uses.spills.contains(&local);
    // Ordinary consumers need only discard scheduling temporaries. Keep named
    // or shared bindings as statements unless the original allocation requires
    // their writes to live inside its operand expression.
    if !drop_spill
        && !path.iter().any(|&(value, _)| {
            matches!(ir.values[value].kind,
            ValueKind::New { allocation_pc, .. } | ValueKind::ArrayInitializer { allocation_pc, .. }
            if allocation_pc == site.pc)
        })
    {
        return false;
    }
    let ir = &mut raw.ir;
    let mut binding = rhs;
    if drop_spill {
        // The scheduler supplied this binding solely to hold an argument on
        // the stack across another store. Its only read is being replaced.
        ir.values[rhs].local = None;
    } else {
        for local in bindings {
            binding = ir.values.push(Value {
                kind: ValueKind::InlineAssign {
                    local,
                    value: binding,
                },
                ty: ir.locals[local].ty.clone(),
                local: None,
                pc: ir.values[rhs].pc,
                block: site.block,
            });
        }
    }
    // Only rewrite this occurrence. Other expressions may reuse a pure
    // subtree without owning the catch-visible assignment.
    for &(parent, index) in path.iter().rev() {
        let mut value = ir.values[parent].clone();
        let mut position = 0;
        value.kind.map_operands(|operand| {
            let replaced = if position == index { binding } else { operand };
            position += 1;
            replaced
        });
        binding = ir.values.push(value);
    }
    let mut position = 0;
    let replace = |value| {
        let replaced = if position == operand { binding } else { value };
        position += 1;
        replaced
    };
    if let Some(statement) = ir.blocks[site.block].statements.get_mut(consumer) {
        statement.map_operands(replace);
    } else {
        ir.blocks[site.block].terminator.map_operands(replace);
    }
    raw.retain_statements(site.block, |i| !(start..start + count).contains(&i));
    true
}

struct ArgumentUse {
    path: Vec<(ValueId, usize)>,
    operand: usize,
    consumer: usize,
    read: Option<LocalId>,
}

fn argument_binding_path(
    ir: &MethodIr,
    site: &Boundary,
    mut consumer: usize,
    rhs: ValueId,
    bindings: &[LocalId],
    uses: &LocalUses,
) -> Option<ArgumentUse> {
    // Only step past pure expressions independent of this binding. In particular, a
    // conditional operand, another NEW or a prior call can throw or skip the
    // assignment, and belongs to the ordinary allocation-region lowering.
    // Preservation may still refer to the DUPed operand, with a separate
    // alias for the slot. Both refer to the same value at this boundary.
    let alias = match ir.values[rhs].kind {
        ValueKind::Alias(source) => Some(source),
        _ => None,
    };
    let captured = |usage: ValueUse| {
        Some(usage.value()) == alias
            || usage.value() == rhs && ir.values[rhs].local.is_none()
            || usage
                .local(ir)
                .is_some_and(|local| bindings.contains(&local))
    };
    let block = &ir.blocks[site.block];
    let mut protected: HashSet<_> = scheduled::values(ir, ValueUse::Definition(rhs))
        .filter_map(|usage| usage.local(ir))
        .chain(bindings.iter().copied())
        .collect();
    for handler in crate::cfg::dispatch::effective(&block.handlers) {
        protected.extend(uses.liveness.as_ref()?.at_handler(ir, handler.target));
    }
    let independent = |usage: ValueUse| {
        scheduled::values(ir, usage).all(|usage| {
            !captured(usage)
                && (usage.local(ir).is_some()
                    || !ir.operation_is_observable(usage.value())
                    || ir.values[usage.value()]
                        .kind
                        .local_write()
                        .is_some_and(|(local, _)| !protected.contains(&local)))
        })
    };
    let (operand, mut root) = loop {
        let mut first = None;
        let mut index = 0;
        let operand = |usage| {
            if first.is_none() && !independent(usage) {
                first = Some((index, usage));
            }
            index += 1;
        };
        if let Some(statement) = block.statements.get(consumer) {
            scheduled::for_each_statement_root(statement, operand);
        } else {
            block
                .terminator
                .operands()
                .into_iter()
                .map(ValueUse::Reference)
                .for_each(operand);
        }
        if let Some(first) = first {
            break first;
        }
        // Commute only independent pure stores. Neither the delayed RHS nor
        // a handler entered before its result commits may observe their writes.
        if !matches!(block.statements.get(consumer), Some(Statement::Eval(_)))
            && !matches!(block.statements.get(consumer), Some(Statement::Assign { local, .. }) if !protected.contains(local))
        {
            return None;
        }
        consumer += 1;
    };
    let mut path = Vec::new();
    for _ in 0..schedule::MAX_EXPRESSION_DEPTH {
        let id = root.value();
        if captured(root) {
            return Some(ArgumentUse {
                path,
                operand,
                consumer,
                read: root.local(ir),
            });
        }
        if root.local(ir).is_some() {
            return None;
        }
        // Most operations evaluate every operand left-to-right before doing
        // their own work. Allocation starts before its operands; only cross
        // an allocation that already preceded the original binding.
        match ir.values[id].kind {
            ValueKind::New { allocation_pc, .. }
            | ValueKind::ArrayInitializer { allocation_pc, .. }
                if allocation_pc <= site.pc => {}
            ValueKind::New { .. }
            | ValueKind::ArrayInitializer { .. }
            | ValueKind::CompoundUpdate { .. } => return None,
            ValueKind::LocalUpdate { local, .. } if bindings.contains(&local) => return None,
            _ => (),
        }
        let mut next = None;
        let mut index = 0;
        root.for_each_child(ir, |child| {
            if next.is_none() && !independent(child) {
                next = Some((index, child));
            }
            index += 1;
        });
        let (index, child) = next?;
        // A choice always evaluates its condition; its arms may skip the write.
        if matches!(ir.values[id].kind, ValueKind::Select { .. }) && index >= 2 {
            return None;
        }
        path.push((id, index));
        root = child;
    }
    None
}
