//! Java evaluates NEW before its arguments. Move straight-line effects into
//! the first argument when their local inputs can be passed by value.
use crate::{
    Result,
    classfile::{JvmType, MethodDescriptor},
    ir::{
        InvokeKind, Member, MethodIr, Statement, Terminator, ValueId, ValueKind, ValueUse,
        scheduled,
    },
    java::{context::EmissionContext, exceptions, generated},
    program::MemberId,
};
use std::{collections::BTreeMap, fmt::Write as _};

pub(super) fn arguments(
    cx: &EmissionContext<'_, '_>,
    member: MemberId,
    ir: &mut MethodIr,
) -> Result<()> {
    let sites = cx
        .program
        .source_initialization(cx.options.preserve_bytecode)
        .sites(member);
    if !sites.iter().any(|site| {
        cx.program
            .id(&site.class)
            .is_none_or(|id| !cx.program.is_own(id))
    }) || cx.types.units.capture(member.class).is_some()
        || cx.program.class(member.class).access_flags & crate::classfile::INTERFACE != 0
    {
        return Ok(());
    }
    for block in (0..ir.blocks.len()).map(crate::ir::BlockId::from_index) {
        for start in (0..ir.blocks[block].statements.len()).rev() {
            let body = &ir.blocks[block];
            let Some(&Statement::Eval(trigger)) = body.statements.get(start) else {
                continue;
            };
            let ValueKind::InitializeClass { class } = &ir.values[trigger].kind else {
                continue;
            };
            if cx.program.id(class).is_some_and(|id| cx.program.is_own(id)) {
                continue;
            }
            let pc = ir.values[trigger].pc;
            let mut end = start + 1;
            let mut effects = Vec::new();
            let allocation = loop {
                let root = match body.statements.get(end) {
                    Some(
                        Statement::Eval(id)
                        | Statement::Assign {
                            value: ValueUse::Definition(id),
                            ..
                        },
                    ) => *id,
                    None if let Terminator::Return(Some(id)) = body.terminator
                        && ir.values[id].local.is_none() =>
                    {
                        id
                    }
                    _ => break None,
                };
                if matches!(&ir.values[root].kind, ValueKind::New { class: owner, allocation_pc, .. } if owner == class && *allocation_pc == pc)
                {
                    break Some(root);
                }
                if !matches!(body.statements.get(end), Some(Statement::Eval(_)))
                    || !matches!(
                        ir.values[root].kind,
                        ValueKind::Call { .. } | ValueKind::New { .. }
                    )
                {
                    break None;
                }
                effects.push(root);
                end += 1;
            };
            let Some(allocation) = allocation else {
                continue;
            };
            if effects.is_empty() || bind(cx, member, ir, allocation, &effects)? {
                ir.blocks[block].statements.drain(start..end);
            }
        }
    }
    Ok(())
}

fn bind(
    cx: &EmissionContext<'_, '_>,
    member: MemberId,
    ir: &mut MethodIr,
    allocation: ValueId,
    prefix: &[ValueId],
) -> Result<bool> {
    let ValueKind::New {
        descriptor,
        args,
        allocation_pc,
        ..
    } = &ir.values[allocation].kind
    else {
        unreachable!()
    };
    let Some(&first) = args.first() else {
        return Ok(false);
    };
    let result = MethodDescriptor::parse(descriptor)?.parameters.remove(0);
    // A helper return narrows raw JVM slots that a constructor invocation
    // would pass unchanged. Leave such arguments at their original call.
    if matches!(
        result,
        JvmType::Boolean | JvmType::Byte | JvmType::Short | JvmType::Char
    ) {
        return Ok(false);
    }
    let pc = *allocation_pc;
    let mut captured = BTreeMap::new();
    let mut receiver = None;
    let mut thrown = exceptions::Thrown::default();
    for usage in prefix
        .iter()
        .copied()
        .map(ValueUse::Definition)
        .chain([ValueUse::Reference(first)])
    {
        for usage in scheduled::values(ir, usage) {
            let id = usage.value();
            if let Some(local) = usage.local(ir) {
                if ir.locals[local].is_this {
                    receiver = Some(id);
                } else {
                    captured.insert(local, id);
                }
            } else if ir.values[id].kind.local_write().is_some() {
                return Ok(false);
            } else {
                thrown.extend(exceptions::intrinsic_effects(cx, Some(member), ir, id));
            }
        }
    }
    if thrown.source_unknown {
        return Ok(false);
    }
    let planner = cx.expressions(ir, Some(member));
    let name = generated::symbol(
        cx.program,
        cx.types,
        &format!("$sf$argument_{}_{pc}", member.index),
    );
    let parameters: Vec<_> = captured
        .keys()
        .map(|&id| ir.locals[id].ty.clone())
        .collect();
    if parameters
        .iter()
        .map(|ty| usize::from(ty.slots()))
        .sum::<usize>()
        + usize::from(receiver.is_some())
        > 255
    {
        return Ok(false);
    }
    // A public constructor can accept null for a package-private parameter.
    // The extracted method would have to name that type in a declaration.
    if std::iter::once(&result)
        .chain(&parameters)
        .filter_map(JvmType::object_name)
        .chain(thrown.source_types.iter().map(String::as_str))
        .filter_map(|name| cx.program.id(name))
        .any(|id| {
            let class = cx.program.class(id);
            !cx.program
                .member_accessible_from(class.access_flags, id, member.class)
                || class.inner_classes.iter().any(|entry| {
                    entry.inner == class.name && entry.access_flags & crate::classfile::PUBLIC == 0
                })
        })
    {
        return Ok(false);
    }
    let declarations: Vec<_> = captured
        .keys()
        .zip(&parameters)
        .map(|(&id, ty)| format!("{} {}", cx.types.ty(ty), planner.local_name(id)))
        .collect();
    let mut source = format!(
        "private {}{} {name}({}){} {{\n",
        if receiver.is_some() { "" } else { "static " },
        cx.types.ty(&result),
        declarations.join(", "),
        generated::throws_clause(&thrown.source_types, cx.types)
    );
    for &id in prefix {
        writeln!(source, "    {};", planner.statement_root(id)?.render())?;
    }
    write!(
        source,
        "    return {};\n}}",
        planner.expected(first, &result)?.render()
    )?;
    let method = Member {
        owner: cx.program.class(member.class).name.clone(),
        name,
        descriptor: MethodDescriptor {
            parameters,
            return_type: result.clone(),
        }
        .descriptor(),
    };
    let kind = if receiver.is_some() {
        InvokeKind::Special
    } else {
        InvokeKind::Static
    };
    cx.register(&method, thrown, kind)?;
    cx.allocation_argument(source);
    let first = ir.push_value(
        ValueKind::Call {
            kind,
            method,
            receiver,
            args: captured.into_values().collect(),
        },
        result,
        ir.values[allocation].block,
        pc,
        None,
    );
    let ValueKind::New { args, .. } = &mut ir.values[allocation].kind else {
        unreachable!()
    };
    args[0] = first;
    Ok(true)
}
