//! Interface fields are initialized in bytecode assignment order. Each helper
//! returns one field's value, so callbacks observe the same partially initialized
//! interface; a single eager snapshot of every field would change that behavior.
use super::{
    body::CodeWriter,
    context::{BodyKind, BodyOptions, EmissionContext, ParameterOrigin},
    special::SpecialPlan,
};
use crate::hash::HashSet;
use crate::index::LocalId;
use crate::structure::PreparedIr;
use crate::{
    Result,
    classfile::JvmType,
    ir::{Literal, MethodIr, ValueId, ValueKind},
    program::{MemberId, Program},
};
use std::collections::BTreeSet;

pub struct InterfacePlan {
    /// Field indices and expressions, already ordered by actual initialization.
    pub fields: Vec<(usize, String)>,
    /// Extra field needed only when effects follow the last field assignment.
    pub trailing_field: Option<String>,
    /// Indented member class containing the initializer methods.
    pub helper: String,
    pub diagnostics: Vec<String>,
    pub fallback: bool,
}

mod graph;

impl InterfacePlan {
    pub fn build(
        parent: &EmissionContext<'_, '_>,
        linkage: &super::linkage::LinkagePlan,
    ) -> Result<Self> {
        let program = parent.program;
        let types = parent.types;
        let owner = types.owner;
        let helper_name = super::generated::symbol(program, types, "$Init");
        let mut cx = EmissionContext::new(program, types, SpecialPlan::default(), parent.options)
            .stable_local_names();
        cx.helper_container = Some(helper_name.clone());
        let class = program.class(owner);
        let member = class
            .methods
            .iter()
            .position(|method| method.name == "<clinit>")
            .map(|index| MemberId {
                class: owner,
                index,
            });
        let mut out = CodeWriter::new(1);
        out.open(format!("final class {helper_name} {{"));
        let mut fallback = false;
        let mut helper_used = false;
        let prepared = member
            .map(|member| -> Result<_> {
                let body = super::prepare::PreparedBody::new(&cx, linkage, member, &[])?;
                let allocation = body.helpers.render(&cx, member)?;
                fallback |= allocation.fallback;
                helper_used |= !allocation.text.is_empty();
                out.text.push_str(&allocation.text);
                Ok(body.ir)
            })
            .transpose()?;
        let publications = prepared.as_ref().map_or_else(
            || Ok(Vec::new()),
            |prepared| graph::publications(program, owner, prepared.ir()),
        )?;
        let assigned: HashSet<_> = publications.iter().filter_map(|part| part.field).collect();
        let mut shared = BTreeSet::new();
        for part in &publications {
            let locals: Vec<_> = part.locals.iter().copied().collect();
            shared.extend(
                super::local_flow::live_at_entry(&part.ir)?
                    .into_iter()
                    .map(|local| locals[local.index()]),
            );
        }
        for &local in &shared {
            let local = &prepared.as_ref().unwrap().ir().locals[local];
            out.line(format!(
                "private static {} {};",
                types.ty(&local.ty),
                local.name
            ));
        }
        // Direct expressions share semantic analysis, but each has isolated
        // support requests so one helper cannot capture subsequent fields.
        let initializer = prepared
            .as_ref()
            .map(|body| cx.expressions(body.ir(), member));
        let mut fields = Vec::new();
        let mut trailing_field = None;
        for (index, part) in publications.into_iter().enumerate() {
            let ty = &part.ir.return_type;
            let method_name = format!(
                "{}{index}",
                if part.field.is_some() {
                    "value"
                } else {
                    "finish"
                }
            );
            if let (Some(field), Some(value)) = (part.field, part.direct)
                && part.locals.is_empty()
                && !compile_time_constant(program, prepared.as_ref().unwrap().ir(), value)
            {
                let direct =
                    EmissionContext::new(program, types, SpecialPlan::default(), parent.options)
                        .stable_local_names();
                *direct.generated.borrow_mut() = cx.generated.borrow().clone();
                if let Ok(candidate) = direct.artifact(|probe| {
                    initializer
                        .as_ref()
                        .unwrap()
                        .with_context(probe)
                        .assigned(value, ty)
                }) && !candidate.needs_helpers()
                {
                    let expression = direct.commit(candidate);
                    cx.record_diagnostics(direct.diagnostics());
                    fields.push((field, expression.render()));
                    continue;
                }
            }
            helper_used = true;
            out.open(format!(
                "private static {} {method_name}() {{",
                types.ty(ty)
            ));
            let declared = part
                .locals
                .iter()
                .enumerate()
                .filter(|(_, local)| !shared.contains(local))
                .map(|(index, _)| LocalId::from_index(index))
                .collect();
            let body = cx.render(
                &PreparedIr::new(part.ir),
                member,
                BodyOptions {
                    kind: BodyKind::Helper,
                    parameters: ParameterOrigin::Captured,
                    indent: 3,
                    declared: Some(&declared),
                },
            )?;
            fallback |= body.fallback;
            out.text.push_str(&body.text);
            out.close("}");
            if let Some(field) = part.field {
                fields.push((field, format!("{helper_name}.{method_name}()")));
            } else {
                let mut name = "$initialized".to_owned();
                while class.fields.iter().enumerate().any(|(index, _)| {
                    types.names.field_name(MemberId {
                        class: owner,
                        index,
                    }) == name
                }) {
                    name.push('_');
                }
                trailing_field = Some(format!("Object {name} = {helper_name}.{method_name}();"));
            }
        }
        // Nonconstant interface fields with no bytecode assignment retain default
        // values without becoming compile-time constants in the rebuilt class.
        for (index, field) in class.fields.iter().enumerate() {
            if field.constant_value.is_some() || assigned.contains(&index) {
                continue;
            }
            helper_used = true;
            let ty = JvmType::parse(&field.descriptor)?;
            let method_name = format!("default{index}");
            out.line(format!(
                "private static {} {method_name}() {{ return {}; }}",
                types.ty(&ty),
                super::body::default_value(&ty)
            ));
            fields.push((index, format!("{helper_name}.{method_name}()")));
        }
        let mut diagnostics = cx.diagnostics();
        if let Some(diagnostic) = linkage.diagnostic(&cx) {
            diagnostics.push(diagnostic);
        }
        let before_linkage = out.text.len();
        linkage.emit(&cx, cx.types, &mut out);
        helper_used |= out.text.len() != before_linkage;
        cx.emit_support(cx.types, &mut out);
        out.close("}");
        parent.record_simplifications(cx.simplifications());
        Ok(Self {
            diagnostics,
            fallback,
            fields,
            trailing_field,
            helper: if helper_used { out.text } else { String::new() },
        })
    }
}

fn compile_time_constant(program: &Program<'_>, ir: &MethodIr, value: ValueId) -> bool {
    match &ir.values[value].kind {
        ValueKind::Literal(
            Literal::Int(_)
            | Literal::Long(_)
            | Literal::Float(_)
            | Literal::Double(_)
            | Literal::String(_),
        ) => true,
        ValueKind::Unary { value, .. } | ValueKind::Cast { value, .. } => {
            compile_time_constant(program, ir, *value)
        }
        ValueKind::Binary { left, right, .. } => {
            compile_time_constant(program, ir, *left) && compile_time_constant(program, ir, *right)
        }
        ValueKind::Field {
            field,
            receiver: None,
        } => program
            .resolve_field(&field.owner, &field.name, &field.descriptor)
            .is_some_and(|id| program.field(id).constant_value.is_some()),
        _ => false,
    }
}
