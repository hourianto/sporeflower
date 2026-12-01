//! Propagate possible raw integer payloads through declared Boolean storage.
//! Only a method that read a newly tainted slot needs to be examined again.
use super::{
    InvokeKind, Member, Statement, Terminator, UpdateTarget, ValueId, ValueKind, ValueUse, lift,
    type_facts::CanonicalBooleans,
};
use crate::{
    classfile::{JvmType, MethodDescriptor, PRIVATE},
    hash::{HashMap, HashSet},
    program::{MemberId, MethodScans, Program},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Slot {
    Argument(MemberId, usize),
    Return(MemberId),
    Field(MemberId),
    Array,
    External,
    Unknown,
}

impl Slot {
    pub(super) fn field(program: &Program<'_>, field: &Member) -> Self {
        program
            .resolve_field(&field.owner, &field.name, &field.descriptor)
            .map_or(Self::External, |m| {
                if program.is_own(m.class) {
                    Self::Field(m)
                } else if program.is_bundled(m.class) {
                    Self::External
                } else {
                    Self::Unknown
                }
            })
    }

    pub(super) fn target(program: &Program<'_>, target: &UpdateTarget) -> Self {
        match target {
            UpdateTarget::Field { field, .. } => Self::field(program, field),
            UpdateTarget::Array { .. } => Self::Array,
        }
    }
}

#[derive(Default)]
pub(crate) struct BooleanSlots {
    raw: HashSet<Slot>,
    library_returns: std::sync::RwLock<HashMap<MemberId, bool>>,
}

impl BooleanSlots {
    pub(crate) fn canonical(&self, program: &Program<'_>, slot: Slot) -> bool {
        if self.raw.contains(&slot) {
            return false;
        }
        let open = !program.application_scope();
        match slot {
            Slot::Argument(member, _) if open => program.method(member).access_flags & PRIVATE != 0,
            Slot::Field(member) if open => program.field(member).access_flags & PRIVATE != 0,
            Slot::Array if open || program.has_explicit_libraries() => false,
            Slot::Return(member) if !program.is_own(member.class) => {
                if let Some(&known) = self.library_returns.read().unwrap().get(&member) {
                    return known;
                }
                let known = program.method(member).code.is_some()
                    && !self.scan(program, member).writes.contains(&slot);
                self.library_returns.write().unwrap().insert(member, known);
                known
            }
            Slot::Unknown => false,
            _ => true,
        }
    }

    // Visit every supplied implementation and the external boundary, if present.
    // The Boolean result lets a value proof stop after one raw return.
    pub(super) fn targets(
        program: &Program<'_>,
        caller: Option<MemberId>,
        kind: InvokeKind,
        method: &Member,
        argument: Option<usize>,
        mut visit: impl FnMut(Slot) -> bool,
    ) -> bool {
        let slot = |m: MemberId| {
            if program.is_own(m.class) {
                argument.map_or(Slot::Return(m), |i| Slot::Argument(m, i))
            } else if program.is_bundled(m.class) || argument.is_some() {
                Slot::External
            } else {
                Slot::Return(m)
            }
        };
        if let Some(target) = program.exact_method(caller.map(|m| m.class), kind, method) {
            return visit(slot(target));
        }
        let dispatch = matches!(kind, InvokeKind::Virtual | InvokeKind::Interface);
        let resolved = program.id(&method.owner).zip(program.resolve_method(
            &method.owner,
            &method.name,
            &method.descriptor,
        ));
        if let Some((owner, target)) = resolved {
            if !dispatch {
                return visit(slot(target));
            }
            if !program
                .virtual_targets(owner, target)
                .members
                .iter()
                .all(|&m| visit(slot(m)))
            {
                return false;
            }
            if !program.application_scope()
                && argument.is_none()
                && program.is_own(owner)
                && !visit(Slot::Unknown)
            {
                return false;
            }
        }
        // A missing intermediate class can hide an implementation even when the
        // symbolic interface itself resolves. The method signature still has to match.
        if dispatch {
            for &id in program.incomplete_inputs() {
                if let Some(m) = program.resolve_method(
                    &program.class(id).name,
                    &method.name,
                    &method.descriptor,
                ) && !visit(slot(m))
                {
                    return false;
                }
            }
        }
        resolved.is_some() || visit(Slot::External)
    }

    pub(crate) fn build(program: &Program<'_>, scans: MethodScans) -> Self {
        let mut slots = Self::default();
        for class in 0..program.own_count() {
            let cf = program.class(class);
            for (index, field) in cf.fields.iter().enumerate() {
                if field.descriptor == "Z"
                    && field.constant_value.is_some_and(|i| {
                        !matches!(
                            cf.constant_pool.get(i),
                            Ok(crate::classfile::Constant::Integer(0 | 1))
                        )
                    })
                {
                    slots.raw.insert(Slot::Field(MemberId { class, index }));
                }
            }
        }
        // A classpath can call back into application code through its own
        // interfaces. Only the signatures those classes reference need be open.
        if program.application_scope() {
            for id in (program.own_count()..program.classes().len())
                .take_while(|&id| !program.is_bundled(id))
            {
                let cp = &program.class(id).constant_pool;
                for (i, c) in cp.entries.iter().enumerate() {
                    use crate::classfile::Constant::*;
                    if !matches!(
                        c,
                        Fieldref { .. } | Methodref { .. } | InterfaceMethodref { .. }
                    ) {
                        continue;
                    }
                    let Ok(r) = cp.member_ref(i as u16) else {
                        continue;
                    };
                    if !r.descriptor.contains('Z')
                        || program.incomplete_inputs().is_empty()
                            && !program.id(r.owner).is_some_and(|o| {
                                program.descendants(o).iter().any(|&d| program.is_own(d))
                            })
                    {
                        continue;
                    }
                    expose(program, None, InvokeKind::Virtual, r, &mut slots.raw);
                }
            }
        }
        let mut readers: HashMap<Slot, Vec<MemberId>> = HashMap::default();
        let mut pending = Vec::new();
        for (member, scan) in scans.map(program.owned_methods(), |member| {
            (member, slots.scan(program, member))
        }) {
            for source in scan.reads {
                readers.entry(source).or_default().push(member);
            }
            pending.extend(scan.writes);
        }
        while !pending.is_empty() {
            let mut work = HashSet::default();
            for slot in pending.drain(..) {
                if slots.raw.insert(slot)
                    && let Some(methods) = readers.get(&slot)
                {
                    work.extend(methods.iter().copied());
                }
            }
            for scan in scans.map(work.into_iter(), |member| slots.scan(program, member)) {
                pending.extend(scan.writes);
            }
        }
        slots
    }

    fn scan(&self, program: &Program<'_>, member: MemberId) -> Scan {
        let class = program.class(member.class);
        let method = program.method(member);
        let mut scan = Scan::default();
        let Some(code) = &method.code else {
            if method.access_flags & crate::classfile::NATIVE != 0
                && method.descriptor.ends_with(")Z")
            {
                scan.writes.insert(Slot::Return(member));
            }
            return scan;
        };
        let Ok(instructions) = crate::bytecode::decode(&code.bytes) else {
            if method.descriptor.ends_with(")Z") {
                scan.writes.insert(Slot::Return(member));
            }
            return scan;
        };
        let sink = |ins: &crate::bytecode::Instruction| sink_at(class, method, ins);
        if !instructions.iter().any(|ins| sink(ins).is_some()) {
            return scan;
        }
        let mut unknown = |instructions: &[crate::bytecode::Instruction]| {
            for ins in instructions {
                if sink(ins).is_none() {
                    continue;
                }
                match ins.opcode {
                    0xac => {
                        scan.writes.insert(Slot::Return(member));
                    }
                    0x54 => {
                        scan.writes.insert(Slot::Array);
                    }
                    op => {
                        let kind = match op {
                            0xb7 => InvokeKind::Special,
                            0xb8 => InvokeKind::Static,
                            0xb9 => InvokeKind::Interface,
                            _ => InvokeKind::Virtual,
                        };
                        expose(
                            program,
                            Some(member),
                            kind,
                            ins.member_ref(class).unwrap(),
                            &mut scan.writes,
                        );
                    }
                }
            }
        };
        let Ok(prepared) = crate::cfg::PreparedCode::from_decoded(code, instructions) else {
            if let Ok(ins) = crate::bytecode::decode(&code.bytes) {
                unknown(&ins);
            }
            return scan;
        };
        if prepared.instructions.iter().enumerate().all(|(i, ins)| {
            sink(ins).is_none_or(|top| {
                top && i > prepared.graph.blocks[prepared.graph.instruction_blocks[i]].start
                    && matches!(prepared.instructions[i - 1].opcode, 0x03 | 0x04 | 0xc1)
            })
        }) {
            return scan;
        }
        let Ok(raw) = lift::lift(
            class,
            method,
            &prepared.instructions,
            &prepared.graph,
            false,
        ) else {
            unknown(&prepared.instructions);
            return scan;
        };
        let ir = &raw.ir;
        let facts = CanonicalBooleans::build(ir, program, Some(member), |slot| {
            // An explicit library result is proved from its own body alone.
            // Treat every incoming/called value as unknown, including recursive calls.
            program.is_own(member.class) && {
                scan.reads.insert(slot);
                self.canonical(program, slot)
            }
        });
        let raw_value = |id| !facts.value(ir, ValueUse::Reference(id));
        let mut writes = |s| {
            scan.writes.insert(s);
        };
        let call = |kind, method: &Member, args: &[ValueId], write: &mut dyn FnMut(Slot)| {
            arguments(
                program,
                Some(member),
                kind,
                method,
                |i| raw_value(args[i]),
                write,
            )
        };
        for value in &ir.values {
            match &value.kind {
                ValueKind::Call {
                    kind, method, args, ..
                } => call(*kind, method, args, &mut writes),
                ValueKind::New {
                    class,
                    descriptor,
                    args,
                    ..
                } if descriptor.contains('Z') => {
                    let ctor = Member {
                        owner: class.clone(),
                        descriptor: descriptor.clone(),
                        name: "<init>".into(),
                    };
                    call(InvokeKind::Special, &ctor, args, &mut writes);
                }
                _ => {}
            }
        }
        for event in raw.events.iter().flatten() {
            if let lift::EventKind::Action(action) = &event.kind {
                match action {
                    Statement::PutField { field, value, .. }
                        if field.descriptor == "Z" && raw_value(*value) =>
                    {
                        writes(Slot::field(program, field))
                    }
                    Statement::ArrayStore {
                        array,
                        value,
                        element_type: JvmType::Boolean | JvmType::Byte,
                        ..
                    } if !matches!(&ir.values[*array].ty,JvmType::Array(ty) if **ty==JvmType::Byte)
                        && raw_value(*value) =>
                    {
                        writes(Slot::Array)
                    }
                    Statement::ConstructorCall { method, args, .. } => {
                        call(InvokeKind::Special, method, args, &mut writes)
                    }
                    _ => {}
                }
            }
        }
        if ir.return_type == JvmType::Boolean
            && ir
                .blocks
                .iter()
                .any(|b| matches!(b.terminator,Terminator::Return(Some(v)) if raw_value(v)))
        {
            writes(Slot::Return(member));
        }
        scan
    }
}

fn expose(
    program: &Program<'_>,
    caller: Option<MemberId>,
    kind: InvokeKind,
    target: crate::classfile::MemberRef<'_>,
    writes: &mut HashSet<Slot>,
) {
    let member = target.into();
    let mut write = |s| {
        if caller.is_some() || matches!(s, Slot::Argument(_, _) | Slot::Field(_)) {
            writes.insert(s);
        }
    };
    if target.descriptor == "Z" {
        write(Slot::field(program, &member));
    } else {
        arguments(program, caller, kind, &member, |_| true, write);
    }
}

fn arguments(
    program: &Program<'_>,
    caller: Option<MemberId>,
    kind: InvokeKind,
    method: &Member,
    raw: impl Fn(usize) -> bool,
    mut write: impl FnMut(Slot),
) {
    if !method.descriptor.contains('Z') {
        return;
    }
    if let Ok(desc) = MethodDescriptor::parse(&method.descriptor) {
        for (i, ty) in desc.parameters.iter().enumerate() {
            if *ty == JvmType::Boolean && raw(i) {
                BooleanSlots::targets(program, caller, kind, method, Some(i), |s| {
                    write(s);
                    true
                });
            }
        }
    }
}

/// Some(true) denotes a sink whose only Boolean input is on top of the stack.
fn sink_at(
    class: &crate::classfile::ClassFile,
    method: &crate::classfile::Method,
    ins: &crate::bytecode::Instruction,
) -> Option<bool> {
    match ins.opcode {
        0xac if method.descriptor.ends_with(")Z") => Some(true),
        0x54 => Some(true),
        0xb3 | 0xb5 => (ins.member_ref(class)?.descriptor == "Z").then_some(true),
        0xb6..=0xb9 => {
            let desc = ins.member_ref(class)?.descriptor;
            if !desc.split(')').next()?.contains('Z') {
                return None;
            }
            let signature = MethodDescriptor::parse(desc).ok()?;
            let mut args = signature
                .parameters
                .iter()
                .enumerate()
                .filter(|(_, ty)| **ty == JvmType::Boolean);
            let (i, _) = args.next()?;
            Some(i + 1 == signature.parameters.len())
        }
        _ => None,
    }
}

#[derive(Default)]
struct Scan {
    reads: HashSet<Slot>,
    writes: HashSet<Slot>,
}
