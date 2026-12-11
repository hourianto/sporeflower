//! Debug names describe exact JVM local lifetimes, never value dependencies.
//! Allocate one collision-free namespace before emitting headers and helper
//! bodies. Method-wide uniqueness is deliberately conservative: reconstructed
//! switches, elided try blocks, and constructor splits can widen Java scopes.
use super::{
    expr::ExprPlanner,
    source::{Body, bound::Simple, evaluation},
    syntax::Expression,
    types::TypeNames,
};
use crate::Result;
use crate::classfile::{Method, MethodDescriptor};
use crate::hash::HashSet;
use crate::index::IdVec;
use crate::ir::{Local, LocalId, MethodIr, ValueKind};
use crate::{
    naming::is_source_parameter,
    program::{MemberId, Program},
};

pub(super) fn parameters(
    method: &Method,
    member: MemberId,
    types: &TypeNames<'_>,
) -> Result<Vec<String>> {
    let descriptor = MethodDescriptor::parse(&method.descriptor)?;
    if let Some(authored) = types.names.parameter_names(member) {
        // Explicit bindings take precedence over advisory local reservations.
        // TypeNames has already selected qualifiers against these names, and
        // field accesses qualify shadowed members. Blank static final stores
        // still reserve their simple names in <clinit>, which has no parameters.
        return Ok(authored.to_vec());
    }
    let mut names = Allocator::new(types);
    let mut slot = u16::from(method.access_flags & 0x0008 == 0);
    // Slot positions identify debug entries. Keep every usable hint ahead
    // of fallbacks, including a later parameter literally named p0.
    let parameters: Vec<_> = descriptor
        .parameters
        .iter()
        .map(|ty| {
            let mut hints = method
                .code
                .iter()
                .flat_map(|code| &code.local_variables)
                .filter(|local| local.index == slot && local.start_pc == 0 && local.length != 0);
            let first = hints.next();
            let hint = first.filter(|first| {
                first.descriptor == ty.descriptor()
                    && is_source_parameter(&first.name)
                    && hints.all(|other| {
                        other.name == first.name
                            && other.descriptor == first.descriptor
                            && other.length == first.length
                    })
            });
            slot += ty.slots();
            hint.map(|hint| names.allocate(&hint.name))
        })
        .collect();
    Ok(parameters
        .into_iter()
        .enumerate()
        .map(|(index, hint)| hint.unwrap_or_else(|| names.numbered("p", index..)))
        .collect())
}

pub(super) fn apply(ir: &mut MethodIr, parameters: &[String], types: &TypeNames<'_>) {
    let mut allocator = Allocator::new(types);
    allocator.used.extend(parameters.iter().cloned());
    // Synthesized carrier bindings are also named in generated declarations.
    // Keep those identities and reserve them against advisory debug names.
    for local in &mut ir.locals {
        if local.name.starts_with('$') {
            allocator.reserve(&local.name);
        }
        if let Some(index) = local.parameter
            && let Some(name) = parameters.get(index)
        {
            local.name.clone_from(name);
        }
    }
    let caught: HashSet<_> = ir
        .blocks
        .iter()
        .filter_map(|block| block.caught_exception)
        .filter_map(|value| ir.values[value].local)
        .collect();
    let mut active = super::local_flow::active_locals(ir);
    active.extend(&caught);
    // A fallback never steals the debug name of a later local in arena order.
    let mut pending = Vec::new();
    for (id, local) in ir.locals.iter_enumerated_mut() {
        if !renameable(local) || !active.contains(&id) {
            continue;
        }
        if let Some(hint) = debug_name(local) {
            local.name = allocator.allocate(hint);
        } else {
            pending.push((id, local));
        }
    }
    for (id, local) in pending {
        let stem = if caught.contains(&id) {
            "e"
        } else {
            &local.name
        };
        local.name = allocator.allocate(stem);
    }
}

fn renameable(local: &Local) -> bool {
    !local.is_this && local.parameter.is_none() && !local.name.starts_with('$')
}

fn debug_name(local: &Local) -> Option<&str> {
    let name = &local.name_hint.as_ref()?.name;
    is_source_parameter(name).then_some(name)
}

/// Semantic names are a source binding overlay. The frozen scheduled graph and
/// its local identities remain unchanged, and all declarations and reads share
/// this one allocation. Authored parameters and usable debug names take priority.
pub(super) fn semantic(
    ir: &MethodIr,
    program: &Program<'_>,
    types: &TypeNames<'_>,
    analysis: &crate::semantics::Analysis,
) -> Option<IdVec<LocalId, String>> {
    let mut names: Option<IdVec<LocalId, String>> = None;
    let mut allocator = None;
    for (id, local) in ir.locals.iter_enumerated() {
        if !renameable(local) || debug_name(local).is_some() {
            continue;
        }
        if let Some(hint) = analysis
            .local_name(id)
            .filter(|hint| is_source_parameter(hint))
            && hint != local.name
        {
            let names = names.get_or_insert_with(|| {
                ir.locals
                    .iter()
                    .map(|local| local.name.clone())
                    .collect::<Vec<_>>()
                    .into()
            });
            names[id] = allocator
                .get_or_insert_with(|| Allocator::generated(ir, program, types))
                .allocate(hint);
        }
    }
    names
}

pub(super) struct Allocator<'a> {
    reserved: &'a HashSet<String>,
    used: HashSet<String>,
}

impl<'a> Allocator<'a> {
    fn new(types: &'a TypeNames<'_>) -> Self {
        Self {
            reserved: types.local_reservations(),
            used: HashSet::default(),
        }
    }

    /// Renderer-only bindings share the source local namespace. Reserve own
    /// fields too, because their accesses may have been safely unqualified
    /// before this synthetic catch parameter enters scope.
    fn source(program: &Program<'_>, types: &'a TypeNames<'_>) -> Self {
        let mut allocator = Self::new(types);
        for index in 0..program.class(types.owner).fields.len() {
            let field = MemberId {
                class: types.owner,
                index,
            };
            allocator
                .used
                .insert(types.names.field_name(field).to_owned());
        }
        allocator
    }

    pub(super) fn generated(
        ir: &MethodIr,
        program: &Program<'_>,
        types: &'a TypeNames<'_>,
    ) -> Self {
        let mut allocator = Self::source(program, types);
        allocator
            .used
            .extend(ir.locals.iter().map(|local| local.name.clone()));
        allocator
    }

    fn claim(&mut self, name: &str) -> bool {
        !self.reserved.contains(name) && self.used.insert(name.to_owned())
    }

    fn numbered(&mut self, prefix: &str, indices: impl Iterator<Item = usize>) -> String {
        indices
            .map(|index| format!("{prefix}{index}"))
            .find(|name| self.claim(name))
            .unwrap()
    }

    pub(super) fn allocate(&mut self, stem: &str) -> String {
        if self.claim(stem) {
            stem.to_owned()
        } else {
            self.numbered(stem, 2..)
        }
    }

    pub(super) fn reserve(&mut self, name: &str) {
        self.used.insert(name.to_owned());
    }

    pub(super) fn release(&mut self, allocated: &str) {
        self.used.remove(allocated);
    }
}

/// Number only surviving temporaries, in declaration order. The scheduled
/// identities stay intact through every read, assignment and loop update.
pub(super) fn compact(expr: &ExprPlanner<'_, '_>, body: &mut Body, caught: &HashSet<LocalId>) {
    let mut allocator = Allocator::source(expr.cx.program, expr.cx.types);
    // A constructor split can turn a named parameter into a private helper local.
    let mut fixed = caught.clone();
    fixed.extend(expr.ir.values.iter().filter_map(|value| {
        matches!(value.kind, ValueKind::Parameter { .. })
            .then_some(value.local)
            .flatten()
    }));
    for (id, local) in expr.ir.locals.iter_enumerated() {
        let name = expr.local_name(id);
        if !renameable(local)
            || debug_name(local).is_some()
            || name != local.name
            || fixed.contains(&id)
        {
            fixed.insert(id);
            allocator.reserve(name);
        }
    }
    let mut names: IdVec<LocalId, Option<String>> = vec![None; expr.ir.locals.len()].into();
    let mut counters = ["i", "j", "k"].into_iter();
    let mut numbers = 0..;
    evaluation::visit_simple_sites(body, &mut |simple, counter| {
        let (Simple::Declare { binding, .. } | Simple::Assign { binding, .. }) = simple else {
            return;
        };
        if fixed.contains(&binding.local) {
            return;
        }
        let name = names[binding.local].get_or_insert_with(|| {
            if counter {
                return counters
                    .find(|name| allocator.claim(name))
                    .map_or_else(|| allocator.allocate("index"), str::to_owned);
            }
            allocator.numbered("v", &mut numbers)
        });
        binding.name.clone_from(name);
    });
    evaluation::visit_expressions(body, |expr| {
        if let Expression::Local { id, name, .. } = &mut expr.kind
            && let Some(replacement) = &names[*id]
        {
            name.clone_from(replacement);
        }
    });
}
