//! Source expressions recovered from def/use identity and ordered effects.
//! These folds operate before scheduling, so discarded stores cannot leave stale
//! liveness counts or duplicate a captured array/field read.
use super::lift::{EventKind, RawIr};
use super::*;
use crate::hash::HashSet;
use crate::index::{BlockId, IdVec, ValueId};

pub(super) fn recover(
    raw: &mut RawIr,
    class: &ClassFile,
    context: &MethodContext<'_>,
    code_len: usize,
) {
    if raw.passes.simplify_bindings {
        recover_casts(raw);
        super::local_updates::fold_index_offsets(raw);
        if raw.events.iter().flatten().any(|event| {
            matches!(
                event.kind,
                EventKind::Action(Statement::PutField { .. } | Statement::ArrayStore { .. })
            )
        }) {
            recover_updates(raw, class);
        }
    }
    // Dense array literals and stack-only ternaries express every element
    // store and decision. In inspection mode their arms and elements must
    // leave each explicit bytecode binding visible at its original boundary.
    let arrays = raw
        .ir
        .values
        .iter()
        .any(|value| matches!(value.kind, ValueKind::NewArray { .. }));
    let choices = if !raw.passes.fold_decisions {
        // Only a merged operand-stack value can become an inspection-mode
        // ternary. Ordinary branches and loops need no recovery analysis.
        raw.ir
            .values
            .iter()
            .any(|value| matches!(value.kind, ValueKind::Phi { slot: None, .. }))
    } else {
        raw.ir.blocks.iter().any(|block| {
            matches!(
                block.terminator,
                Terminator::Branch { .. } | Terminator::Switch { .. }
            )
        })
    };
    if arrays || choices {
        let retained =
            (!raw.passes.simplify_bindings).then(|| raw.retained.iter().copied().collect());
        if arrays {
            recover_array_initializers(raw, context.reference_assignable, retained.as_ref());
        }
        if choices {
            super::select::recover(raw, retained.as_ref(), code_len);
        }
    }
}

/// CHECKCAST establishes a reference type; repeating that same check cannot
/// change the value or throw after the first check has succeeded. Recover the
/// identity before scheduling so redundant checks do not become effect barriers
/// or force a multiply-used reference into extra locals.
fn recover_casts(raw: &mut RawIr) {
    for id in raw.ir.values.ids() {
        let ValueKind::Cast { value, ty } = &raw.ir.values[id].kind else {
            continue;
        };
        if ty.is_reference() && raw.ir.values[*value].ty == *ty {
            raw.ir.values[id].kind = ValueKind::Alias(*value);
        }
    }
}

/// DUP preserves an lvalue's evaluated receiver/index across its read and write.
/// A postfix result keeps the old value, a prefix result keeps the narrowed new
/// value, and compound assignments keep the read boundary before the RHS.
fn recover_updates(raw: &mut RawIr, class: &ClassFile) {
    let (live, mut uses) = super::schedule::live_reads(raw);
    for block in raw.events.ids() {
        let mut remove = vec![false; raw.events[block].len()];
        for end in 0..raw.events[block].len() {
            let Some((stored, target, target_type)) =
                stored_target(&raw.events[block][end].kind, class)
            else {
                continue;
            };
            // Z descriptors alone do not prove canonical boolean operands.
            if !super::type_facts::numeric(&target_type) {
                continue;
            }
            let Some(operation) =
                super::update_computation::computation(&raw.ir, stored, &target_type, false)
            else {
                continue;
            };
            let read = operation.read;
            if raw.ir.values[read].block != block
                || !reads_target(&target, &raw.ir.values[read].kind)
            {
                continue;
            }
            let increment = operation.unit_step(&raw.ir, &target_type);
            // A store may narrow an int without narrowing a DUP left on
            // the stack. Prefix ++/-- yield the narrowed Java result.
            let result = match (increment, uses[read], uses[stored]) {
                (Some(_), _, 1) => read, // postfix or discarded
                (Some(_), 1, _) if raw.ir.values[stored].ty == target_type => stored,
                (None, 1, 1) => stored, // compound
                _ => continue,
            };
            let Some(start) = raw.events[block][..end]
                .iter()
                .position(|event| matches!(event.kind, EventKind::Define(id) if id == read))
            else {
                continue;
            };
            let start_pc = raw.events[block][start].pc;
            let end_pc = raw.events[block][end].pc;
            if !same_exception_frame(raw, block, start_pc, end_pc, &live) {
                continue;
            }
            // Only the selected result may be used outside this operation.
            let mut spine = HashSet::default();
            let mut value = stored;
            while spine.insert(value) && value != read && (value == stored || uses[value] == 1) {
                value = match raw.ir.values[value].kind {
                    ValueKind::Alias(inner) | ValueKind::Cast { value: inner, .. } => inner,
                    ValueKind::Binary { left, .. } => left,
                    _ => break,
                };
            }
            if value != read {
                continue;
            }
            let right = operation.right;
            let Some(rhs) = confined_rhs(&raw.ir, right, block, start_pc, &uses) else {
                continue;
            };
            if (start + 1..end).any(|i| {
                !remove[i]
                    && match raw.events[block][i].kind {
                        EventKind::Define(value) => {
                            !spine.contains(&value)
                                && !rhs.contains(&value)
                                && raw.ir.operation_is_observable(value)
                        }
                        EventKind::ReadTarget(value) | EventKind::Allocate(value) => {
                            !rhs.contains(&value)
                        }
                        EventKind::Action(_) => true,
                        EventKind::ThrowPoint => false,
                    }
            }) {
                continue;
            }
            // Keep counts current for an enclosing update such as a[i] += b[j]++.
            target.for_each_operand(|operand| uses[operand] -= 1);
            uses[read] -= 1;
            uses[stored] -= 1;
            let kind = if let Some(increment) = increment {
                uses[right] -= 1;
                remove[end] = true;
                ValueKind::Update {
                    target,
                    increment,
                    postfix: result == read,
                }
            } else {
                let kind = ValueKind::CompoundUpdate {
                    target,
                    op: operation.op,
                    right,
                    operation_type: operation.ty.clone(),
                };
                raw.ir.values[stored].pc = end_pc;
                raw.events[block][start].kind = EventKind::ReadTarget(stored);
                raw.events[block][end].kind = EventKind::Define(stored);
                kind
            };
            for (event, removed) in raw.events[block][start..end]
                .iter()
                .zip(&mut remove[start..end])
            {
                if let EventKind::Define(id) = event.kind
                    && spine.contains(&id)
                    && (increment.is_none() || id != result)
                {
                    *removed = true;
                }
            }
            for value in spine {
                if value != result {
                    raw.ir.values[value].kind = ValueKind::retired();
                }
            }
            raw.ir.values[result].kind = kind;
            raw.ir.values[result].ty = target_type;
        }
        let mut remove = remove.into_iter();
        raw.events[block].retain(|_| !remove.next().unwrap());
    }
}

/// RHS operations born after the target read must stay inside the expression.
/// Shared snapshots need their original stores.
fn confined_rhs(
    ir: &MethodIr,
    right: ValueId,
    block: BlockId,
    start_pc: u32,
    uses: &IdVec<ValueId, usize>,
) -> Option<HashSet<ValueId>> {
    let mut rhs = HashSet::default();
    let mut pending = vec![(right, 0)];
    while let Some((value, depth)) = pending.pop() {
        if !rhs.insert(value) {
            continue;
        }
        let source = &ir.values[value];
        if source.block != block || source.pc <= start_pc {
            continue;
        }
        if depth >= 32
            || (uses[value] != 1 && !source.kind.is_plain_literal())
            // Java cannot begin an allocation before the target read and
            // then resume it in the RHS.
            || matches!(source.kind, ValueKind::New { allocation_pc, .. } if allocation_pc <= start_pc)
        {
            return None;
        }
        if !matches!(source.kind, ValueKind::Phi { .. }) {
            source
                .kind
                .for_each_operand(|operand| pending.push((operand, depth + 1)));
        }
    }
    Some(rhs)
}

fn stored_target(
    event: &EventKind,
    class: &crate::classfile::ClassFile,
) -> Option<(ValueId, UpdateTarget, JvmType)> {
    match event {
        EventKind::Action(Statement::PutField {
            field,
            receiver,
            value,
            ..
        }) => {
            // Reading a final's VM default and publishing once must remain a
            // primitive write for constructor final-initialization projection.
            if field.owner == class.name
                && class.fields.iter().any(|declaration| {
                    declaration.name == field.name
                        && declaration.descriptor == field.descriptor
                        && declaration.access_flags & crate::classfile::FINAL != 0
                })
            {
                return None;
            }
            Some((
                *value,
                UpdateTarget::Field {
                    field: field.clone(),
                    receiver: *receiver,
                },
                JvmType::parse(&field.descriptor).ok()?,
            ))
        }
        EventKind::Action(Statement::ArrayStore {
            array,
            index,
            value,
            element_type,
        }) => Some((
            *value,
            UpdateTarget::Array {
                array: *array,
                index: *index,
                element_type: element_type.clone(),
            },
            element_type.clone(),
        )),
        _ => None,
    }
}

fn reads_target(target: &UpdateTarget, kind: &ValueKind) -> bool {
    match (target, kind) {
        (
            UpdateTarget::Field { field, receiver },
            ValueKind::Field {
                field: source,
                receiver: object,
            },
        ) => field == source && receiver == object,
        (
            UpdateTarget::Array {
                array,
                index,
                element_type,
            },
            ValueKind::ArrayLoad {
                array: source,
                index: subscript,
                element_type: ty,
            },
        ) => array == source && index == subscript && element_type == ty,
        _ => false,
    }
}

fn recover_array_initializers(
    raw: &mut RawIr,
    reference_assignable: Option<ReferenceAssignable<'_>>,
    retained: Option<&crate::hash::HashSet<ValueId>>,
) {
    let live = super::schedule::live_values(raw);
    for block in raw.events.ids() {
        // Inner arrays complete first, exposing their initializer as one value
        // when a containing multidimensional initializer is considered.
        #[expect(
            clippy::needless_collect,
            reason = "Snapshot array identities before rewriting values and removing events below"
        )]
        let arrays: Vec<_> = raw.events[block]
            .iter()
            .filter_map(|event| match event.kind {
                EventKind::Define(value)
                    if matches!(raw.ir.values[value].kind, ValueKind::NewArray { .. }) =>
                {
                    Some(value)
                }
                _ => None,
            })
            .collect();
        for array in arrays.into_iter().rev() {
            let ValueKind::NewArray {
                element_type,
                dimensions,
            } = &raw.ir.values[array].kind
            else {
                continue;
            };
            if dimensions.len() != 1 || retained.is_some_and(|ids| ids.contains(&array)) {
                continue;
            }
            let ValueKind::Literal(Literal::Int(length)) = raw.ir.values[dimensions[0]].kind else {
                continue;
            };
            if length <= 0 || length > 65535 {
                continue;
            }
            let element_type = element_type.clone();
            let Some(start) = raw.events[block]
                .iter()
                .position(|event| matches!(event.kind, EventKind::Define(value) if value == array))
            else {
                continue;
            };
            let mut written = Vec::new();
            let mut stores = Vec::new();
            for position in start + 1..raw.events[block].len() {
                match &raw.events[block][position].kind {
                    EventKind::Action(Statement::ArrayStore {
                        array: target,
                        index,
                        value,
                        ..
                    }) if *target == array => {
                        let ValueKind::Literal(Literal::Int(index)) = raw.ir.values[*index].kind
                        else {
                            break;
                        };
                        if index < 0
                            || index >= length
                            || *value == array
                            // AASTORE checks the runtime component type. A
                            // Java initializer requiring a downcast would
                            // replace ArrayStoreException by ClassCastException.
                            || (element_type.is_reference()
                                && !matches!(raw.ir.values[*value].kind, ValueKind::Literal(Literal::Null))
                                && super::values::join_type(&raw.ir.values[*value].ty, &element_type) != element_type
                                && !reference_assignable.is_some_and(|assignable| assignable(&raw.ir.values[*value].ty, &element_type)))
                            || written
                                .last()
                                .is_some_and(|&(previous, _)| previous >= index)
                        {
                            break;
                        }
                        written.push((index, *value));
                        stores.push(position);
                        if index == length - 1 {
                            break;
                        }
                    }
                    // The initialized prefix is complete before its first
                    // escape or independent statement. Later writes remain
                    // ordinary stores and retain their original effects.
                    EventKind::Action(_) => break,
                    EventKind::Define(value) => {
                        if retained.is_some_and(|ids| ids.contains(value))
                            || raw.ir.values[*value].kind.operands().contains(&array)
                        {
                            break;
                        }
                    }
                    EventKind::ReadTarget(_) => break,
                    EventKind::ThrowPoint | EventKind::Allocate(_) => {}
                }
            }
            if stores.is_empty() || retained.is_some() && written.len() != length as usize {
                continue;
            }
            // In-bounds literal default stores cannot change a fresh array or
            // throw. Leave the allocation at its original position and remove
            // only those stores; signed floating zero must remain distinct.
            if retained.is_none()
                && written
                    .iter()
                    .all(|&(_, value)| array_default(&element_type, &raw.ir.values[value].kind))
            {
                let mut position = 0;
                raw.events[block].retain(|_| {
                    let keep = stores.binary_search(&position).is_err();
                    position += 1;
                    keep
                });
                continue;
            }
            let defaults = length as usize - written.len();
            // Compare the source syntax, excluding unchanged RHS expressions:
            // each indexed store removes six tokens (a [ i ] = ;), while an
            // initializer adds one separator per written value and two tokens
            // per padded default. Its braces replace the size and one comma.
            // Small rows can also remove their temporary and publication into
            // an enclosing literal. Keep those concise tables even when their
            // padding alone costs more than the removed stores.
            if length > 16 && defaults * 2 > written.len() * 5 {
                continue;
            }
            let end = *stores.last().unwrap();
            let allocation_pc = raw.ir.values[array].pc;
            let mut dependencies = crate::hash::HashSet::default();
            let mut work: Vec<_> = written.iter().map(|&(_, value)| value).collect();
            while let Some(value) = work.pop() {
                if !dependencies.insert(value)
                    || matches!(raw.ir.values[value].kind, ValueKind::Phi { .. })
                {
                    continue;
                }
                raw.ir.values[value]
                    .kind
                    .for_each_operand(|operand| work.push(operand));
            }
            if raw.events[block][start + 1..end].iter().any(|event| {
                matches!(event.kind, EventKind::Define(value) if raw.ir.operation_is_observable(value)
                    && !matches!(raw.ir.values[value].kind, ValueKind::Allocation {..}) && !dependencies.contains(&value))
            }) { continue; }
            if !same_exception_frame(raw, block, allocation_pc, raw.events[block][end].pc, &live) {
                continue;
            }
            let elements = if defaults == 0 {
                written.into_iter().map(|(_, value)| value).collect()
            } else {
                let default = raw.ir.values.next_id();
                let literal = match &element_type {
                    JvmType::Boolean
                    | JvmType::Byte
                    | JvmType::Char
                    | JvmType::Short
                    | JvmType::Int => Literal::Int(0),
                    JvmType::Long => Literal::Long(0),
                    JvmType::Float => Literal::Float(0.0),
                    JvmType::Double => Literal::Double(0.0),
                    JvmType::Object(_) | JvmType::Array(_) => Literal::Null,
                    JvmType::Void => continue,
                };
                raw.ir.values.push(Value {
                    local: None,
                    kind: ValueKind::Literal(literal),
                    ty: element_type.clone(),
                    pc: allocation_pc,
                    block,
                });
                let mut elements = vec![default; length as usize];
                for (index, value) in written {
                    elements[index as usize] = value;
                }
                elements
            };
            raw.ir.values[array].pc = raw.events[block][end].pc;
            raw.ir.values[array].kind = ValueKind::ArrayInitializer {
                element_type,
                values: elements,
                allocation_pc,
            };
            raw.events[block][end].kind = EventKind::Define(array);
            raw.events[block][start].kind = EventKind::Allocate(array);
            let mut position = 0;
            raw.events[block].retain(|_| {
                let keep = position == end || stores.binary_search(&position).is_err();
                position += 1;
                keep
            });
        }
    }
}

fn array_default(element_type: &JvmType, value: &ValueKind) -> bool {
    match (element_type, value) {
        (
            JvmType::Boolean | JvmType::Byte | JvmType::Char | JvmType::Short | JvmType::Int,
            ValueKind::Literal(Literal::Int(0)),
        )
        | (JvmType::Long, ValueKind::Literal(Literal::Long(0)))
        | (JvmType::Object(_) | JvmType::Array(_), ValueKind::Literal(Literal::Null)) => true,
        (JvmType::Float, ValueKind::Literal(Literal::Float(value))) => value.to_bits() == 0,
        (JvmType::Double, ValueKind::Literal(Literal::Double(value))) => value.to_bits() == 0,
        _ => false,
    }
}

/// A Java expression has one lexical catch context. Grouping bytecode effects
/// into that expression is sound only when handlers observe the same locals at
/// every possible throw point in the group.
pub(super) fn same_exception_frame(
    raw: &RawIr,
    block: BlockId,
    start: u32,
    end: u32,
    live: &IdVec<ValueId, bool>,
) -> bool {
    if raw.ir.blocks[block].handlers.is_empty() {
        return true;
    }
    for (id, value) in raw.ir.values.iter_enumerated() {
        if !live.get(id).copied().unwrap_or(false) {
            continue;
        }
        let ValueKind::Phi { inputs, .. } = &value.kind else {
            continue;
        };
        let mut source = None;
        for input in inputs {
            if input.block != block || !input.throw_pc.is_some_and(|pc| start <= pc && pc <= end) {
                continue;
            }
            if source.is_some_and(|old| old != input.value) {
                return false;
            }
            source = Some(input.value);
        }
    }
    true
}
