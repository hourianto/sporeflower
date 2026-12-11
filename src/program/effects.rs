//! Original class and member facts used to refine JVM exception behavior.
use super::{ClassId, MemberId, Program};
use crate::classfile::{ABSTRACT, INTERFACE, JvmType, STATIC, VOLATILE, package};
use crate::hash::HashMap;
use crate::index::{BlockId, IdVec};
use crate::ir::failures::{Failure, FieldAccess, NULL_POINTER};
use crate::ir::{
    AvailableCopies, InvokeKind, Literal, Member, MethodIr, Statement, UpdateTarget, ValueId,
    ValueKind, scheduled,
};
use std::cell::{OnceCell, RefCell};

#[derive(Clone, Copy)]
pub(crate) struct MethodFacts<'a> {
    program: &'a Program<'a>,
    method: MemberId,
}

/// Point-sensitive proofs over one immutable scheduled method. Raw bytecode
/// handler membership remains available independently as lexical evidence.
pub(crate) struct MethodEffects<'a> {
    pub ir: &'a MethodIr,
    pub method: Option<MethodFacts<'a>>,
    copies: OnceCell<AvailableCopies>,
    owner_ready: OnceCell<bool>,
    activated: RefCell<HashMap<ClassId, IdVec<BlockId, usize>>>,
}

impl<'a> MethodEffects<'a> {
    pub fn new(ir: &'a MethodIr, method: Option<MethodFacts<'a>>) -> Self {
        Self {
            ir,
            method,
            copies: OnceCell::new(),
            owner_ready: OnceCell::new(),
            activated: RefCell::default(),
        }
    }

    pub fn available(&self) -> &AvailableCopies {
        self.copies
            .get_or_init(|| AvailableCopies::analyze(self.ir))
    }

    #[cfg(test)]
    pub fn has_copy_analysis(&self) -> bool {
        self.copies.get().is_some()
    }

    pub fn type_resolves(&self, ty: &JvmType) -> bool {
        ty.object_name().is_none_or(|name| {
            self.method
                .is_some_and(|method| method.baseline_class_resolves(name))
        })
    }

    fn receiver_nonnull(&self, receiver: ValueId, point: (BlockId, usize)) -> bool {
        self.ir.is_this(receiver)
            || self.ir.values[receiver]
                .local
                .is_some_and(|local| self.available().non_null_operand(point.0, point.1, local))
    }

    /// A read whose result is unused can disappear if every evaluated operation
    /// is inert. Ordinary field reads may still observe writes when moved or copied.
    pub fn discardable_test(&self, head: BlockId) -> bool {
        let block = &self.ir.blocks[head];
        let point = (head, block.statements.len());
        scheduled::terminator_values(self.ir, &block.terminator)
            .observable_operations()
            .all(|id| match &self.ir.values[id].kind {
                ValueKind::Field { field, receiver } => {
                    let access = FieldAccess {
                        field,
                        receiver: *receiver,
                        write: false,
                    };
                    self.ready_field(&access, point)
                        .is_some_and(|field| field.access_flags & VOLATILE == 0)
                        && receiver.is_none_or(|v| self.receiver_nonnull(v, point))
                }
                ValueKind::InstanceOf { ty, .. } | ValueKind::Literal(Literal::Class(ty)) => {
                    self.type_resolves(ty)
                }
                _ => false,
            })
    }

    /// Resolve an accessible field given a non-null receiver.
    /// A static access also requires evidence of successful class initialization.
    fn ready_field(
        &self,
        access: &FieldAccess<'_>,
        (block, index): (BlockId, usize),
    ) -> Option<&crate::classfile::Field> {
        let method = self.method?;
        let program = method.program;
        let owner = method.method.class;
        let field = access.field;
        // Initializing a library class does not prove the deployed SDK has
        // the field described by its compile-time declaration.
        let class = program
            .id(&field.owner)
            .filter(|&class| program.is_own(class))?;
        if access.receiver.is_none() {
            let initialized = class == owner
                && *self
                    .owner_ready
                    .get_or_init(|| method.initialized_on_entry());
            if !initialized
                && index
                    < self
                        .activated
                        .borrow_mut()
                        .entry(class)
                        .or_insert_with(|| method.activated_after(self.ir, class))[block]
            {
                return None;
            }
        } else if package(&field.owner) != package(&program.class(owner).name) {
            // Within a package, protected access cannot impose another receiver constraint.
            return None;
        }
        let member = program.declared_field(class, &field.name, &field.descriptor)?;
        let flags = program.field(member).access_flags;
        ((flags & STATIC != 0) == access.receiver.is_none()
            && program.member_accessible_from(flags, class, owner)
            && (!access.write || program.field_write_permitted(member, method.method)))
        .then(|| program.field(member))
    }

    /// Whether an intrinsic failure can reach an observer of the specified
    /// exception families. All argument evaluations are queried separately.
    pub fn may_throw_at(
        &self,
        failure: Failure<'_>,
        point: (BlockId, usize),
        errors: bool,
        runtime: impl Fn(&'static str) -> bool,
    ) -> bool {
        match failure {
            Failure::Runtime(ty) => runtime(ty),
            Failure::StringResolution => errors,
            Failure::TypeResolution(ty) => errors && !self.type_resolves(ty),
            Failure::Unknown => true,
            Failure::Field(access) => {
                if access
                    .receiver
                    .is_some_and(|v| runtime(NULL_POINTER) && !self.receiver_nonnull(v, point))
                {
                    return true;
                }
                let Some(method) = self.method else {
                    return true;
                };
                // A foreign static may run its initializer until a successful active use.
                (errors || access.receiver.is_none() && !method.own_declared_static(access.field))
                    && self.ready_field(&access, point).is_none()
            }
        }
    }
}

impl Program<'_> {
    pub(crate) fn method_facts(&self, method: MemberId) -> MethodFacts<'_> {
        MethodFacts {
            program: self,
            method,
        }
    }
}

impl MethodFacts<'_> {
    pub(crate) fn code_len(self) -> Option<usize> {
        self.program
            .method(self.method)
            .code
            .as_ref()
            .map(|code| code.bytes.len())
    }

    pub(crate) fn can_use_platform_contract(self, name: &str) -> bool {
        self.program.can_use_platform_contract(name)
    }

    pub(crate) fn baseline_class_resolves(self, name: &str) -> bool {
        self.can_use_platform_contract(name)
            && crate::api::ApiCatalog::bundled().is_ok_and(|api| api.baseline_java_class(name))
    }

    pub(crate) fn complete_hierarchy(self, name: &str) -> bool {
        self.program
            .id(name)
            .is_some_and(|id| self.program.complete_hierarchy(id))
    }

    pub(crate) fn is_subtype(self, child: &str, parent: &str) -> bool {
        self.program.is_subtype(child, parent)
    }

    pub(crate) fn own_declared_static(self, field: &Member) -> bool {
        self.declared_static(self.method.class, field)
    }

    fn declared_static(self, owner: ClassId, field: &Member) -> bool {
        field.owner == self.program.class(owner).name
            && self
                .program
                .declared_field(owner, &field.name, &field.descriptor)
                .is_some_and(|id| self.program.field(id).access_flags & STATIC != 0)
    }

    fn initialized_on_entry(self) -> bool {
        let program = self.program;
        let owner = self.method.class;
        if program.method(self.method).access_flags & STATIC != 0 {
            return true;
        }
        // An instance can escape during initialization, including from a
        // Java 8 default-bearing superinterface, before its class fails.
        program.complete_hierarchy(owner)
            && crate::initialization::quiet_initialization(program, &program.class(owner).name)
            && program.ancestors(owner).iter().all(|&id| {
                let class = program.class(id);
                class.access_flags & INTERFACE == 0
                    || class.major_version < 52
                    || !class
                        .methods
                        .iter()
                        .any(|m| m.access_flags & (ABSTRACT | STATIC) == 0)
                    || crate::initialization::quiet_initialization(program, &class.name)
            })
    }

    // Follow paths on which this class might still be uninitialized. A normal
    // active use ends such a path. Its handler may instead have caught a failed
    // initialization, so exceptional successors remain in the search.
    fn activated_after(self, ir: &MethodIr, class: ClassId) -> IdVec<BlockId, usize> {
        let owner = &self.program.class(class).name;
        let activates = |values: scheduled::Values<'_>| {
            let mut found = false;
            for op in values.operations() {
                match &ir.values[op].kind {
                    // Either arm may be skipped; an active use in just one is
                    // not an initialization guarantee for the continuation.
                    ValueKind::Select { .. } => return false,
                    ValueKind::Call {
                        kind: InvokeKind::Static,
                        method,
                        ..
                    } => {
                        found |= method.owner == *owner
                            && self
                                .program
                                .declared_method(class, &method.name, &method.descriptor)
                                .is_some();
                    }
                    ValueKind::New { class, .. } | ValueKind::InitializeClass { class } => {
                        found |= class == owner
                    }
                    ValueKind::Field { field, receiver }
                    | ValueKind::Update {
                        target: UpdateTarget::Field { field, receiver },
                        ..
                    }
                    | ValueKind::CompoundUpdate {
                        target: UpdateTarget::Field { field, receiver },
                        ..
                    } if receiver.is_none() => found |= self.declared_static(class, field),
                    _ => (),
                }
            }
            found
        };
        // Zero means all incoming paths have already initialized the class;
        // usize::MAX means there is no unconditional active use in the block.
        let mut after: IdVec<BlockId, usize> = vec![0; ir.blocks.len()].into();
        let mut pending = vec![ir.entry];
        while let Some(node) = pending.pop() {
            if after[node] != 0 {
                continue;
            }
            let block = &ir.blocks[node];
            pending.extend(crate::cfg::dispatch::effective(&block.handlers).map(|h| h.target));
            let first = block.statements.iter().position(|stmt| {
                matches!(stmt, Statement::PutField {field:f, receiver:None,..} if self.declared_static(class, f))
                    || activates(scheduled::statement_values(ir, stmt))
            });
            after[node] = first.map_or(usize::MAX, |index| index + 1);
            if first.is_none() && !activates(scheduled::terminator_values(ir, &block.terminator)) {
                pending.extend(block.terminator.successors());
            }
        }
        after
    }
}
