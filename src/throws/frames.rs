//! Reference origins and reflective class values projected from the JVM lifter's
//! SSA graph. Stack operations, local joins and exception edges have one owner.
use super::scan::active_handlers;
use crate::hash::{HashMap, HashSet};
use crate::{
    Result,
    bytecode::Instruction,
    cfg::{BlockId, ControlFlowGraph},
    classfile::{ClassFile, JvmType, Method},
    ir::{self, Literal, MethodIr, Terminator, ValueId, ValueKind},
    program::Program,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Origin {
    Direct(Arc<str>),
    Caught {
        block: BlockId,
        limit: Option<Arc<str>>,
    },
}

pub(super) struct ThrowValue {
    pub source_type: String,
    pub origins: BTreeSet<Origin>,
}

#[derive(Default)]
pub(super) struct Summary {
    pub throws: BTreeMap<u32, ThrowValue>,
    /// None is an unknown Class value; an empty set denotes a null receiver.
    pub reflection: BTreeMap<u32, Option<BTreeSet<Arc<str>>>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Reference {
    ty: Arc<str>,
    origins: BTreeSet<Origin>,
}
impl Reference {
    fn direct(ty: &JvmType) -> Self {
        let ty = Arc::from(reference_name(ty));
        Self {
            origins: BTreeSet::from([Origin::Direct(Arc::clone(&ty))]),
            ty,
        }
    }
}

/// Queries visit only the SSA slice consumed by a throw or reflective call.
/// Phi/copy cycles contribute their independent definitions, not an invented
/// unknown alternative. A cycle with no independent definition stays unknown.
struct Analysis<'a, 'b> {
    program: &'a Program<'b>,
    ir: &'a MethodIr,
    references: HashMap<ValueId, Option<Reference>>,
}

#[derive(Clone, Copy)]
enum Names {
    Strings,
    Classes,
    Instances,
    Allocations,
}

pub(super) fn is_reflection(class: &ClassFile, instruction: &Instruction) -> bool {
    instruction.opcode == 0xb6
        && instruction
            .constant_index()
            .ok()
            .and_then(|index| class.constant_pool.member_ref(index).ok())
            .is_some_and(|member| {
                member.owner == "java/lang/Class"
                    && member.name == "newInstance"
                    && member.descriptor == "()Ljava/lang/Object;"
            })
}

pub(super) fn analyze(
    program: &Program<'_>,
    class: &ClassFile,
    method: &Method,
    instructions: &[Instruction],
    cfg: &ControlFlowGraph,
) -> Result<Summary> {
    let mut cfg = cfg.clone();
    for block in &mut cfg.blocks {
        block.handlers = active_handlers(program, &block.handlers).cloned().collect();
    }
    let ir = ir::lift_values(class, method, instructions, &cfg)?;
    let mut analysis = Analysis {
        program,
        ir: &ir,
        references: HashMap::default(),
    };
    let mut summary = Summary::default();
    for block in &ir.blocks {
        if let Terminator::Throw { value, pc } = block.terminator {
            let value = analysis.reference(value).unwrap_or_else(|| Some(unknown()));
            let (source_type, origins) = value.map_or_else(
                || ("java/lang/RuntimeException".into(), BTreeSet::new()),
                |value| {
                    (
                        if value.ty.as_ref() == "java/lang/Object" || value.ty.starts_with('[') {
                            "java/lang/Throwable".into()
                        } else {
                            value.ty.to_string()
                        },
                        value.origins,
                    )
                },
            );
            summary.throws.insert(
                pc,
                ThrowValue {
                    source_type,
                    origins,
                },
            );
        }
    }
    for value in &ir.values {
        if let ValueKind::Call {
            method,
            receiver: Some(receiver),
            ..
        } = &value.kind
            && method.owner == "java/lang/Class"
            && method.name == "newInstance"
            && method.descriptor == "()Ljava/lang/Object;"
        {
            let classes = analysis.names(*receiver, Names::Classes);
            summary.reflection.insert(value.pc, classes);
        }
    }
    Ok(summary)
}

impl Analysis<'_, '_> {
    // Only the requested reference slice is solved. Copies, casts and phi
    // cycles are iterative, so bytecode depth cannot consume the Rust stack.
    // A present None is null; a missing entry has no independent definition.
    fn reference(&mut self, id: ValueId) -> Option<Option<Reference>> {
        let mut pending = vec![id];
        let mut seen = HashSet::default();
        let mut nodes = Vec::new();
        while let Some(id) = pending.pop() {
            if self.references.contains_key(&id) || !seen.insert(id) {
                continue;
            }
            nodes.push(id);
            match &self.ir.values[id].kind {
                ValueKind::Alias(source)
                | ValueKind::Cast { value: source, .. }
                | ValueKind::ArrayLoad { array: source, .. } => pending.push(*source),
                ValueKind::Phi { inputs, .. } => {
                    pending.extend(inputs.iter().map(|input| input.value))
                }
                _ => {}
            }
        }
        loop {
            let mut changed = false;
            for &id in nodes.iter().rev() {
                let value = &self.ir.values[id];
                let next = match &value.kind {
                    ValueKind::Alias(source) => self.references.get(source).cloned(),
                    ValueKind::Phi { inputs, .. } => inputs
                        .iter()
                        .filter_map(|input| self.references.get(&input.value).cloned())
                        .reduce(|left, right| self.join(left, right)),
                    ValueKind::Literal(Literal::Null) => Some(None),
                    ValueKind::CaughtException { handler } => Some(Some(Reference {
                        ty: Arc::from(reference_name(&value.ty)),
                        origins: BTreeSet::from([Origin::Caught {
                            block: *handler,
                            limit: None,
                        }]),
                    })),
                    ValueKind::Cast { value, ty } => self.references.get(value).map(|value| {
                        value
                            .clone()
                            .map(|value| self.cast(value, &reference_name(ty)))
                    }),
                    ValueKind::ArrayLoad { array, .. } => self.references.get(array).map(|array| {
                        Some(
                            array
                                .as_ref()
                                .and_then(|array| match JvmType::parse(&array.ty) {
                                    Ok(JvmType::Array(element)) => {
                                        Some(Reference::direct(&element))
                                    }
                                    _ => None,
                                })
                                .unwrap_or_else(unknown),
                        )
                    }),
                    _ => Some(Some(if value.ty.is_reference() {
                        Reference::direct(&value.ty)
                    } else {
                        unknown()
                    })),
                };
                if let Some(next) = next {
                    let next = self
                        .references
                        .get(&id)
                        .map_or(next.clone(), |previous| self.join(previous.clone(), next));
                    if self.references.get(&id) != Some(&next) {
                        self.references.insert(id, next);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        self.references.get(&id).cloned()
    }

    fn join(&self, left: Option<Reference>, right: Option<Reference>) -> Option<Reference> {
        match (left, right) {
            (Some(mut left), Some(right)) => {
                left.ty = Arc::from(self.common_reference(&left.ty, &right.ty));
                left.origins.extend(right.origins);
                Some(left)
            }
            (left, right) => left.or(right),
        }
    }

    fn names(&mut self, value: ValueId, kind: Names) -> Option<BTreeSet<Arc<str>>> {
        if matches!(kind, Names::Instances) {
            if let Some(names) = self.names(value, Names::Allocations) {
                return (!names.is_empty()).then_some(names);
            }
            let reference = self.reference(value)??;
            let class = self.program.id(&reference.ty)?;
            return if self.program.class(class).access_flags & 0x0010 != 0 {
                Some(BTreeSet::from([reference.ty]))
            } else if self.program.is_own(class) {
                Some(
                    self.program.classes()[..self.program.own_count()]
                        .iter()
                        .filter(|class| self.program.is_subtype(&class.name, &reference.ty))
                        .map(|class| Arc::from(class.name.as_str()))
                        .collect(),
                )
            } else {
                None
            };
        }
        let mut pending = vec![value];
        let mut seen = HashSet::default();
        let mut result = BTreeSet::new();
        let mut seeded = false;
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let value = &self.ir.values[id];
            match &value.kind {
                ValueKind::Alias(source) | ValueKind::Cast { value: source, .. } => {
                    pending.push(*source);
                    continue;
                }
                ValueKind::Phi { inputs, .. } => {
                    pending.extend(inputs.iter().map(|input| input.value));
                    continue;
                }
                _ => seeded = true,
            }
            let names = match (&value.kind, kind) {
                (ValueKind::Literal(Literal::Null), Names::Strings) => return None,
                (ValueKind::Literal(Literal::Null), _) => BTreeSet::new(),
                (ValueKind::Literal(Literal::String(text)), Names::Strings) => {
                    BTreeSet::from([Arc::from(String::from_utf16_lossy(text))])
                }
                (ValueKind::Literal(Literal::Class(ty)), Names::Classes) => {
                    BTreeSet::from([Arc::from(reference_name(ty))])
                }
                (
                    ValueKind::Allocation { class } | ValueKind::New { class, .. },
                    Names::Allocations,
                ) => BTreeSet::from([Arc::from(class.as_str())]),
                (ValueKind::Call { method, args, .. }, Names::Classes)
                    if method.owner == "java/lang/Class"
                        && method.name == "forName"
                        && method.descriptor == "(Ljava/lang/String;)Ljava/lang/Class;" =>
                {
                    self.names(*args.first()?, Names::Strings)?
                        .iter()
                        .map(|name| Arc::from(name.replace('.', "/")))
                        .collect()
                }
                (
                    ValueKind::Call {
                        method,
                        receiver: Some(receiver),
                        ..
                    },
                    Names::Classes,
                ) if method.name == "getClass" && method.descriptor == "()Ljava/lang/Class;" => {
                    self.names(*receiver, Names::Instances)?
                }
                _ => return None,
            };
            result.extend(names);
        }
        seeded.then_some(result)
    }

    fn common_reference<'a>(&'a self, left: &'a str, right: &'a str) -> &'a str {
        if self.program.is_subtype(left, right) {
            return right;
        }
        if self.program.is_subtype(right, left) {
            return left;
        }
        let mut current = self.program.id(left);
        while let Some(class) = current {
            let Some(parent) = self.program.class(class).super_name.as_deref() else {
                break;
            };
            if self.program.is_subtype(right, parent) {
                return parent;
            }
            current = self.program.id(parent);
        }
        "java/lang/Object"
    }

    fn cast(&self, value: Reference, target: &str) -> Reference {
        Reference {
            ty: Arc::from(target),
            origins: value
                .origins
                .into_iter()
                .filter_map(|origin| {
                    Some(match origin {
                        Origin::Direct(name) => {
                            Origin::Direct(if self.program.is_subtype(&name, target) {
                                name
                            } else {
                                Arc::from(target)
                            })
                        }
                        Origin::Caught { block, limit } => Origin::Caught {
                            block,
                            limit: Some(match limit {
                                Some(limit) if self.program.is_subtype(&limit, target) => limit,
                                Some(limit) if !self.program.is_subtype(target, &limit) => {
                                    return None;
                                }
                                _ => Arc::from(target),
                            }),
                        },
                    })
                })
                .collect(),
        }
    }
}

fn unknown() -> Reference {
    Reference::direct(&JvmType::Object("java/lang/Throwable".into()))
}
fn reference_name(ty: &JvmType) -> String {
    match ty {
        JvmType::Object(name) => name.clone(),
        _ => ty.descriptor(),
    }
}
