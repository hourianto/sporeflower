//! Java source emission from scheduled values and structured control flow.
//! The writer does no bytecode repair and never substitutes a successful body
//! for an unsupported method: failures are explicit in both source and counts.

mod array_literals;
mod body;
mod boundary;
mod class_names;
mod constructors;
mod context;
mod contracts;
mod conversions;
mod enclosing;
mod exceptions;
mod expr;
mod fields;
mod generated;
mod interfaces;
mod layout;
mod linkage;
mod literals;
mod local_flow;
mod local_names;
mod overloads;
#[cfg(not(target_arch = "wasm32"))]
mod parallel;
mod prepare;
mod resources;
mod rethrow;
mod scopes;
mod semantic;
mod source;
mod source_locals;
mod source_updates;
mod special;
mod string_concat;
mod syntax;
mod types;
mod units;
pub use units::SourceUnits;

use crate::Result;
use crate::classfile::{
    ABSTRACT, Constant, FINAL, INTERFACE, JvmType, MethodDescriptor, NATIVE, PRIVATE, PROTECTED,
    PUBLIC, STATIC, STRICT, SYNCHRONIZED, TRANSIENT, VOLATILE,
};
use crate::{
    naming::NamePlan,
    program::{ClassId, MemberId, Program},
};
use anyhow::Context;
use body::CodeWriter;
use context::{BodyKind, BodyOptions, EmissionContext};
use types::TypeNames;

#[derive(Clone, Copy, Debug)]
pub struct JavaOptions<'a> {
    pub mappings: Option<&'a crate::mappings::MappingPlan>,
    pub rename_comments: bool,
    /// Retain optional bytecode computations and decisions for inspection.
    pub preserve_bytecode: bool,
}

impl Default for JavaOptions<'_> {
    fn default() -> Self {
        Self {
            mappings: None,
            rename_comments: true,
            preserve_bytecode: false,
        }
    }
}

pub(crate) use literals::STANDARD_OWNERS as STANDARD_CONSTANT_OWNERS;
pub use semantic::domain_sources;

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecompiledClass {
    pub source: String,
    pub diagnostics: Vec<String>,
    pub failed_classes: usize,
    pub total_methods: usize,
    pub failed_methods: usize,
    pub fallback_methods: usize,
    pub inspection_fallback_methods: usize,
    pub simplifications: crate::ir::SimplificationCounts,
}

impl DecompiledClass {
    fn record_failure(&mut self, name: &str, error: anyhow::Error) {
        self.failed_classes += 1;
        self.diagnostics.push(format!("{name}: {error:#}"));
    }
}

/// Emit one standalone Java declaration, retaining binary names for references
/// to other application classes. For a project, build a shared [`SourceUnits`]
/// plan and emit each distinct [`SourceUnits::root`] once.
pub fn decompile_class(
    program: &Program<'_>,
    names: &NamePlan,
    id: ClassId,
    options: &JavaOptions<'_>,
) -> Result<DecompiledClass> {
    SourceUnits::default().standalone(program, names, id, options)
}

struct Declaration<'a> {
    types: TypeNames<'a>,
    contracts: contracts::Contracts,
    delegations: constructors::GeneratedDelegations,
}

impl<'a> Declaration<'a> {
    fn new(
        program: &Program<'_>,
        names: &'a NamePlan,
        units: &'a SourceUnits,
        id: ClassId,
        options: &JavaOptions<'_>,
    ) -> Result<Self> {
        linkage::validate_class(program, id)?;
        let contracts = contracts::Contracts::build(program, id);
        let delegations = constructors::GeneratedDelegations::build(program, id)?;
        let types = TypeNames::with_methods(
            program,
            names,
            units,
            id,
            contracts.missing.iter().map(|method| method.contract),
            &delegations.types(program)?,
            options.mappings,
        );
        Ok(Self {
            types,
            contracts,
            delegations,
        })
    }
}

fn declaration(
    program: &Program<'_>,
    options: &JavaOptions<'_>,
    plan: &Declaration<'_>,
    support_types: &types::TypeNames<'_>,
) -> Result<(DecompiledClass, String)> {
    let Declaration {
        types,
        contracts,
        delegations: generated_delegations,
    } = plan;
    let names = types.names;
    let id = types.owner;
    let class = program.class(id);
    let cx = EmissionContext::new(
        program,
        types,
        special::SpecialPlan::new(program, names, id),
        *options,
    );
    let linkage = linkage::LinkagePlan::new(program, types);
    let field_plan = fields::FieldPlan::new(&cx)?;
    let mut result = DecompiledClass {
        total_methods: class.methods.len(),
        ..Default::default()
    };
    if contracts.uses_cldc_error(program) {
        result.diagnostics.push(format!(
            "{}: generated methods throw java.lang.Error in place of java.lang.AbstractMethodError",
            class.name
        ));
    }
    let mut out = CodeWriter::new(1);
    let interface = class.access_flags & INTERFACE != 0;
    let interface_plan = if interface
        && (class.methods.iter().any(|m| m.name == "<clinit>")
            || class
                .fields
                .iter()
                .any(|field| field.constant_value.is_none()))
    {
        Some(
            method_artifact(&cx, "<clinit>", "()V", &mut result, &mut out, |cx| {
                interfaces::InterfacePlan::build(cx, &linkage)
            })
            .map(|artifact| cx.commit(artifact)),
        )
    } else {
        None
    };
    let interface_fields = interface_plan.as_ref().and_then(|plan| plan.as_ref().ok());
    // Type references request imports when their short spellings are selected.
    // Bind the complete body before spelling its package/import header.
    let mut static_body = CodeWriter::new(1);
    let mut static_initializers = Vec::new();
    let lower = |cx: &EmissionContext<'_, '_>, member, names: &[String]| {
        lower_method(cx, &linkage, &field_plan, member, names)
    };
    #[cfg(not(target_arch = "wasm32"))]
    let mut prepare = parallel::bodies(&cx, lower);
    for (index, method) in class.methods.iter().enumerate() {
        #[cfg(not(target_arch = "wasm32"))]
        let prepared = prepare(index);
        #[cfg(target_arch = "wasm32")]
        let prepared = None;
        if method.name == "<clinit>" && interface {
            if interface_fields.is_some() {
                continue;
            }
            result.failed_methods += 1;
            let reason = interface_plan
                .as_ref()
                .and_then(|plan| plan.as_ref().err())
                .map_or_else(
                    || "interface initialization requires source field reconstruction".to_owned(),
                    |error| format!("{error:#}"),
                );
            result.diagnostics.push(format!(
                "{}.{}{}: {reason}",
                class.name, method.name, method.descriptor
            ));
            out.line("// Decompilation failed: interface initializer could not be reconstructed.");
            continue;
        }
        let destination = if method.name == "<clinit>" {
            &mut static_body
        } else {
            &mut out
        };
        if !destination.text.is_empty() {
            destination.line("");
        }
        static_initializers.extend(emit_method(
            &cx,
            generated_delegations,
            index,
            prepared,
            lower,
            destination,
            &mut result,
        )?);
    }
    if !interface && !class.methods.iter().any(|method| method.name == "<init>") {
        constructors::absent(program, types, generated_delegations, &mut out)?;
    }
    contracts.emit(program, names, types, &mut out)?;
    let mut static_support = CodeWriter::new(1);
    let support = if types.units.capture(id).is_some() {
        &mut static_support
    } else {
        &mut out
    };
    if !interface {
        linkage.emit(&cx, support_types, support);
    }
    if let Some(diagnostic) = linkage.diagnostic(&cx) {
        result.diagnostics.push(diagnostic);
    }
    cx.emit_support(support_types, support);
    for helper in &field_plan.helpers {
        support.line("");
        support.line(helper);
    }
    let mut sibling = CodeWriter::new(1);
    if !static_support.text.is_empty() {
        let name = cx
            .inner_support_name()
            .expect("inner member helper container");
        sibling.line("");
        sibling.line(format!("private static final class {name} {{"));
        sibling.line(static_support.text.trim_matches('\n'));
        sibling.line("}");
    }
    if let Some(helper) = names.source_initialization_helper(program, id, options.preserve_bytecode)
    {
        out.line("");
        if interface {
            // Java 1.3 has no interface static methods. A nonconstant field
            // read triggers the interface itself (not its superinterfaces).
            let object = types.class("java/lang/Object");
            out.line(format!("{object} {helper} = null;"));
            out.open(format!("final class {helper}$Trigger {{"));
            out.open("public static void initialize() {");
            out.line(format!(
                "{object} ignored = {};",
                types.qualifier(&class.name).member(helper).render()
            ));
            out.close("}");
            out.close("}");
        } else {
            out.line(format!("public static void {helper}() {{}}"));
        }
    }
    if let Some(plan) = interface_fields {
        out.line("");
        out.text.push_str(&plan.helper);
        result.diagnostics.extend(plan.diagnostics.iter().cloned());
        result.fallback_methods += usize::from(plan.fallback);
    }

    let mut fields = CodeWriter::new(1);
    emit_fields(
        &cx,
        &field_plan,
        interface_fields,
        &static_initializers,
        &mut fields,
    )?;
    if !static_body.text.is_empty() {
        fields.text.push_str(&static_body.text);
        fields.line("");
    }
    let mut header = CodeWriter::new(0);
    emit_header(&cx, &mut header);
    header.text.push_str(&fields.text);
    header.text.push_str(&out.text);
    result.source = header.text;
    result.simplifications = cx.simplifications();
    result.diagnostics.extend(cx.diagnostics());
    Ok((result, sibling.text))
}

fn rename_comment(
    cx: &EmissionContext<'_, '_>,
    out: &mut CodeWriter,
    original: &str,
    emitted: &str,
) {
    if !cx.options.rename_comments || original == emitted {
        return;
    }
    // Reuse literal escaping: names can contain newlines or literal \u sequences,
    // which Java processes even inside comments. Drop only the surrounding quotes.
    let escaped = literals::string_literal(&original.encode_utf16().collect::<Vec<_>>());
    out.line(format!(
        "// $SF: renamed from: {}",
        &escaped[1..escaped.len() - 1]
    ));
}

fn emit_header(cx: &EmissionContext<'_, '_>, out: &mut CodeWriter) {
    let program = cx.program;
    let types = cx.types;
    let names = types.names;
    let id = types.owner;
    let class = program.class(id);
    let interface = class.access_flags & INTERFACE != 0;
    let internal = names.class_name(id);
    let simple = types.simple_name();
    let mut declaration = String::new();
    if let Some(member) = types.units.member(id) {
        declaration.push_str(access_modifier(member.flags));
        if member.flags & STATIC != 0 {
            declaration.push_str("static ");
        }
    } else if class.access_flags & PUBLIC != 0 {
        declaration.push_str("public ");
    }
    if !interface {
        if class.access_flags & FINAL != 0 {
            declaration.push_str("final ");
        }
        if class.access_flags & ABSTRACT != 0 {
            declaration.push_str("abstract ");
        }
    }
    declaration.push_str(if interface { "interface " } else { "class " });
    declaration.push_str(simple);
    if !interface
        && let Some(parent) = class
            .super_name
            .as_deref()
            .filter(|&name| name != "java/lang/Object")
    {
        declaration.push_str(" extends ");
        declaration.push_str(&types.class(parent));
    }
    if !class.interfaces.is_empty() {
        declaration.push_str(if interface {
            " extends "
        } else {
            " implements "
        });
        declaration.push_str(
            &class
                .interfaces
                .iter()
                .map(|name| types.class(name))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    declaration.push_str(" {");
    rename_comment(cx, out, &class.name, internal);
    out.open(declaration);
}

fn emit_fields(
    cx: &EmissionContext<'_, '_>,
    field_plan: &fields::FieldPlan,
    interface_fields: Option<&interfaces::InterfacePlan>,
    static_initializers: &[source::bound::Initializer],
    out: &mut CodeWriter,
) -> Result<()> {
    let class = cx.program.class(cx.types.owner);
    let field_order: Vec<_> = if let Some(plan) = interface_fields {
        class
            .fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| field.constant_value.is_some().then_some(index))
            .chain(plan.fields.iter().map(|(index, _)| *index))
            .collect()
    } else {
        let promoted: std::collections::BTreeSet<_> = static_initializers
            .iter()
            .filter_map(|initializer| match initializer {
                source::bound::Initializer::Field(index, _) => Some(*index),
                source::bound::Initializer::Block(_) => None,
            })
            .collect();
        // Existing declaration values precede the original <clinit>. All other
        // declarations are inert; initialized fields follow the ordered plan.
        (0..class.fields.len())
            .filter(|index| !promoted.contains(index))
            .collect()
    };
    let mut leading_constants = true;
    let capture = cx.types.units.capture(cx.types.owner).map(|id| id.index);
    for (position, index) in field_order
        .into_iter()
        .filter(|index| Some(*index) != capture)
        .enumerate()
    {
        let field = &class.fields[index];
        let constant = field.access_flags & (STATIC | FINAL) == STATIC | FINAL
            && field.constant_value.is_some();
        if leading_constants && !constant {
            if position > 0 {
                out.line("");
            }
            leading_constants = false;
        }
        emit_field(cx, field_plan, interface_fields, index, None, out)?;
    }
    for initializer in static_initializers {
        match initializer {
            source::bound::Initializer::Field(index, value) => {
                if leading_constants && !out.text.is_empty() {
                    out.line("");
                }
                leading_constants = false;
                emit_field(cx, field_plan, interface_fields, *index, Some(value), out)?;
            }
            source::bound::Initializer::Block(body) => {
                if !out.text.is_empty() {
                    out.line("");
                }
                out.open("static {");
                for line in body.split_terminator('\n') {
                    out.line(line);
                }
                out.close("}");
                out.line("");
                leading_constants = false;
            }
        }
    }
    if let Some(field) = interface_fields.and_then(|plan| plan.trailing_field.as_ref()) {
        out.line(field);
    }
    if !out.text.is_empty() && !class.methods.is_empty() {
        out.line("");
    }
    Ok(())
}

fn emit_field(
    cx: &EmissionContext<'_, '_>,
    field_plan: &fields::FieldPlan,
    interface_fields: Option<&interfaces::InterfacePlan>,
    index: usize,
    initializer: Option<&syntax::Expr>,
    out: &mut CodeWriter,
) -> Result<()> {
    let program = cx.program;
    let types = cx.types;
    let names = types.names;
    let id = types.owner;
    let class = program.class(id);
    let interface = class.access_flags & INTERFACE != 0;
    let field = &class.fields[index];
    rename_comment(
        cx,
        out,
        &field.name,
        names.field_name(MemberId { class: id, index }),
    );
    let ty = JvmType::parse(&field.descriptor)?;
    let flags = if interface || cx.retains_final(MemberId { class: id, index }) {
        field.access_flags
    } else {
        field.access_flags & !FINAL
    };
    let mut declaration = modifiers(flags, MemberKind::Field, interface);
    declaration.push_str(&types.ty(&ty));
    declaration.push(' ');
    declaration.push_str(names.field_name(MemberId { class: id, index }));
    // The JVM ignores ConstantValue on instance fields. Their original
    // constructor stores must retain their timing and preceding zero reads.
    if let Some(constant) =
        fields::constant_initializer(program, MemberId { class: id, index }, flags)?
    {
        declaration.push_str(" = ");
        let semantic = cx.options.mappings.and_then(|mappings| {
            let member = MemberId { class: id, index };
            let contract = mappings.contract(crate::mappings::Target::Field(member))?;
            let literal = match class.constant_pool.get(constant).ok()? {
                Constant::Integer(value) => crate::ir::Literal::Int(*value),
                Constant::Long(value) => crate::ir::Literal::Long(*value),
                Constant::String(_) => {
                    crate::ir::Literal::String(class.constant_pool.string_utf16(constant).ok()?)
                }
                _ => return None,
            };
            if contract.class_name
                && let crate::ir::Literal::String(units) = &literal
            {
                let original = String::from_utf16(units).ok()?;
                let mapped = expr::relocated_class_name(&original, names)?;
                return Some(literals::string_literal(
                    &mapped.encode_utf16().collect::<Vec<_>>(),
                ));
            }
            semantic::literal(
                cx,
                &[contract.leaf?],
                &literal,
                semantic::Scope::Field(member),
            )
            .map(|constant| constant.expression.render())
        });
        declaration.push_str(&match semantic {
            Some(semantic) => semantic,
            None => constant_value(types, class, constant, &ty)?,
        });
    } else if let Some(default) = field_plan.defaults.get(&index) {
        declaration.push_str(" = ");
        declaration.push_str(default);
    } else if let Some(value) = initializer {
        declaration.push_str(" = ");
        declaration
            .push_str(&value.render_from(layout::Line::new(out.indent * 4).after(&declaration)));
    } else if let Some(plan) = interface_fields {
        declaration.push_str(" = ");
        declaration.push_str(
            &plan
                .fields
                .iter()
                .find(|(field, _)| *field == index)
                .expect("planned field")
                .1,
        );
    } else if interface {
        declaration.push_str(" = ");
        declaration.push_str(body::default_value(&ty));
    }
    declaration.push(';');
    out.line(declaration);
    Ok(())
}

/// Keep a usable method if Java requires a rewrite that inspection normally
/// skips. Each attempt owns its imports, helper requests and rewrite counts.
fn method_artifact<T>(
    cx: &EmissionContext<'_, '_>,
    name: &str,
    descriptor: &str,
    result: &mut DecompiledClass,
    out: &mut CodeWriter,
    lower: impl Fn(&EmissionContext<'_, '_>) -> Result<T>,
) -> Result<context::Artifact<T>> {
    let reason = match cx.artifact(&lower) {
        Err(error) if cx.options.preserve_bytecode => error,
        result => return result,
    };
    let fallback = cx.artifact_with_options(
        JavaOptions {
            preserve_bytecode: false,
            ..cx.options
        },
        lower,
    );
    let Ok(fallback) = fallback else {
        return Err(reason);
    };
    out.line("// Bytecode inspection used simplified Java for this method.");
    result.inspection_fallback_methods += 1;
    result.diagnostics.push(format!(
        "{}.{name}{descriptor}: used simplified Java for bytecode inspection: {reason:#}",
        cx.program.class(cx.types.owner).name
    ));
    Ok(fallback)
}

fn emit_method(
    cx: &EmissionContext<'_, '_>,
    generated_delegations: &constructors::GeneratedDelegations,
    index: usize,
    prepared: Option<RenderedMethod>,
    lower: impl Fn(&EmissionContext<'_, '_>, MemberId, &[String]) -> Result<RenderedMethod>,
    out: &mut CodeWriter,
    result: &mut DecompiledClass,
) -> Result<Vec<source::bound::Initializer>> {
    let program = cx.program;
    let types = cx.types;
    let id = types.owner;
    let class = program.class(id);
    let method = &class.methods[index];
    let member = MemberId { class: id, index };
    let parameter_names = local_names::parameters(method, member, types)?;
    let body = match prepared {
        Some(body) => Ok(body),
        None => method_artifact(cx, &method.name, &method.descriptor, result, out, |cx| {
            lower(cx, member, &parameter_names)
        })
        .map(|artifact| cx.commit(artifact)),
    };
    let mut header = method_header(cx, index, &parameter_names, out.indent * 4)?;
    rename_comment(cx, out, &method.name, types.names.method_name(member));
    let failure = body.as_ref().err().map(|error| {
        result.failed_methods += 1;
        let diagnostic = format!(
            "{}.{}{}: {error:#}",
            class.name, method.name, method.descriptor
        );
        result.diagnostics.push(diagnostic.clone());
        diagnostic
    });
    if method.code.is_none() {
        if failure.is_some() {
            out.line("// Decompilation failed: this declaration conflicts with its external exception contract.");
        }
        out.line(format!("{header};"));
        return Ok(Vec::new());
    }
    if let Some(helper) = cx.special.helper(MemberId { class: id, index }) {
        out.open(format!("{header} {{"));
        out.line(special::forwarding_body(method, helper, &parameter_names)?);
        out.close("}");
        out.line("");
        header = special::helper_header(
            types,
            method,
            helper,
            program.method_throws(member),
            &parameter_names,
        )?;
    }
    let mut declarations = String::new();
    let initializers = match body {
        Ok(rendered) => {
            result.fallback_methods += usize::from(rendered.fallback);
            if method.name != "<clinit>" || !rendered.body.is_empty() {
                out.open(format!("{header} {{"));
                out.text.push_str(&rendered.body);
                out.close("}");
            }
            declarations = rendered.declarations;
            rendered.initializers
        }
        Err(_) => {
            let diagnostic = failure.expect("recorded method failure");
            let diagnostic =
                literals::string_literal(&diagnostic.encode_utf16().collect::<Vec<_>>());
            if method.name == "<init>" {
                constructors::emit_failure(
                    cx,
                    generated_delegations,
                    member,
                    &header,
                    &diagnostic,
                    out,
                )?;
            } else {
                out.open(format!("{header} {{"));
                let guard = if method.name == "<clinit>" {
                    "if (true) "
                } else {
                    ""
                };
                out.line(format!("{guard}throw new java.lang.Error({diagnostic});"));
                out.close("}");
            }
            Vec::new()
        }
    };
    if !declarations.is_empty() {
        out.line("");
        out.text.push_str(&declarations);
    }
    Ok(initializers)
}

#[derive(Default)]
struct RenderedMethod {
    body: String,
    declarations: String,
    fallback: bool,
    initializers: Vec<source::bound::Initializer>,
}

fn lower_method(
    cx: &EmissionContext<'_, '_>,
    linkage: &linkage::LinkagePlan,
    fields: &fields::FieldPlan,
    member: MemberId,
    parameter_names: &[String],
) -> Result<RenderedMethod> {
    let program = cx.program;
    let method = program.method(member);
    if let Some(diagnostic) = program.throws_plan().diagnostic(member) {
        anyhow::bail!("{diagnostic}");
    }
    if method.code.is_none() {
        return Ok(RenderedMethod::default());
    }
    let prepared = prepare::body(cx, linkage, member, parameter_names)?;
    let constructor = method.name == "<init>";
    Ok(if constructor {
        let defaults = fields.constructor_defaults(program, member.class, prepared.ir());
        constructors::render(cx, prepared, member, &defaults)?
    } else {
        let kind = if method.name == "<clinit>" {
            BodyKind::Initializer
        } else {
            BodyKind::Method
        };
        let body = cx.render(&prepared, Some(member), BodyOptions::original(kind))?;
        RenderedMethod {
            body: body.text,
            fallback: body.fallback,
            declarations: String::new(),
            initializers: body.initializers,
        }
    })
}

fn method_header(
    cx: &EmissionContext<'_, '_>,
    index: usize,
    parameter_names: &[String],
    indent: usize,
) -> Result<String> {
    let program = cx.program;
    let types = cx.types;
    let names = types.names;
    let owner = types.owner;
    let member = MemberId {
        class: owner,
        index,
    };
    let class = program.class(owner);
    let method = &class.methods[index];
    if method.name == "<clinit>" {
        return Ok("static".into());
    }
    let descriptor = MethodDescriptor::parse(&method.descriptor)?;
    let mut flags = contracts::method_flags(program, member);
    if cx.special.helper(member).is_some() {
        // The private implementation acquires the original monitor. Build the
        // forwarding entry's modifiers before adding type and member names.
        flags &= !SYNCHRONIZED;
    }
    let mut header = modifiers(
        flags,
        if method.name == "<init>" {
            MemberKind::Constructor
        } else {
            MemberKind::Method
        },
        class.access_flags & INTERFACE != 0,
    );
    if method.name == "<init>" {
        header.push_str(types.simple_name());
    } else {
        header.push_str(&types.ty(&descriptor.return_type));
        header.push(' ');
        header.push_str(names.method_name(member));
    }
    header.push('(');
    let hidden = usize::from(method.name == "<init>" && types.units.capture(owner).is_some());
    let parameters = descriptor
        .parameters
        .iter()
        .zip(parameter_names)
        .skip(hidden)
        .map(|(ty, name)| format!("{} {name}", types.ty(ty)))
        .collect();
    let throws = generated::throws_clause(program.method_throws(member), types);
    let line = layout::Line::new(indent).after(&header);
    header.push_str(&line.arguments(parameters, 3 + throws.len()));
    header.push(')');
    header.push_str(&throws);
    Ok(header)
}

enum MemberKind {
    Field,
    Method,
    Constructor,
}
fn access_modifier(flags: u16) -> &'static str {
    match flags & (PUBLIC | PRIVATE | PROTECTED) {
        PUBLIC => "public ",
        PRIVATE => "private ",
        PROTECTED => "protected ",
        _ => "",
    }
}

fn modifiers(flags: u16, kind: MemberKind, interface: bool) -> String {
    let mut text = String::new();
    if !interface {
        text.push_str(access_modifier(flags));
        if flags & STATIC != 0 {
            text.push_str("static ");
        }
        if flags & FINAL != 0 {
            text.push_str("final ");
        }
    }
    let specific: &[(u16, &str)] = match kind {
        MemberKind::Field => &[(VOLATILE, "volatile "), (TRANSIENT, "transient ")],
        MemberKind::Method => &[
            (SYNCHRONIZED, "synchronized "),
            (NATIVE, "native "),
            (ABSTRACT, "abstract "),
            (STRICT, "strictfp "),
        ],
        MemberKind::Constructor => &[],
    };
    for &(flag, keyword) in specific {
        if flags & flag != 0 && !(interface && flag == ABSTRACT) {
            text.push_str(keyword);
        }
    }
    text
}

fn constant_value(
    types: &TypeNames<'_>,
    class: &crate::classfile::ClassFile,
    index: u16,
    ty: &JvmType,
) -> Result<String> {
    let literal = match class.constant_pool.get(index).context("field constant")? {
        Constant::Integer(value) => Some(crate::ir::Literal::Int(*value)),
        Constant::Long(value) => Some(crate::ir::Literal::Long(*value)),
        Constant::Float(value) => Some(crate::ir::Literal::Float(*value)),
        Constant::Double(value) => Some(crate::ir::Literal::Double(*value)),
        _ => None,
    };
    if let Some(literal) = literal
        && let Some(constant) = literals::standard_constant(types, &literal, ty)
    {
        return Ok(constant.render());
    }
    Ok(
        match class.constant_pool.get(index).context("field constant")? {
            Constant::Integer(value) if *ty == JvmType::Boolean => (value & 1 != 0).to_string(),
            Constant::Integer(value) if *ty == JvmType::Char => {
                literals::char_literal(*value as u16)
            }
            Constant::Integer(value) => value.to_string(),
            Constant::Long(value) => format!("{value}L"),
            Constant::Float(value) => literals::float_literal(*value),
            Constant::Double(value) => literals::double_literal(*value),
            Constant::String(_) => {
                literals::string_literal(&class.constant_pool.string_utf16(index)?)
            }
            other => anyhow::bail!("invalid field ConstantValue {other:?}"),
        },
    )
}
