//! Recognize string concatenation through the original append descriptors.
//! The scheduler materializes multiply-used observable values. An entirely
//! unmapped builder spine therefore certifies fresh, nonescaping identity.

use super::syntax::{Expr, Expression};
use crate::classfile::JvmType;
use crate::ir::{InvokeKind, Literal, MethodIr, ValueId, ValueKind};
use crate::program::Program;

const BUFFER: &str = "java/lang/StringBuffer";
const BUILDER: &str = "java/lang/StringBuilder";
const STRING: &str = "java/lang/String";

pub(super) struct Part {
    pub value: ValueId,
    pub ty: JvmType,
}

fn platform_builder(program: &Program<'_>, name: &str) -> bool {
    matches!(name, BUFFER | BUILDER)
        && [name, STRING]
            .into_iter()
            .all(|class| program.id(class).is_none_or(|id| !program.is_own(id)))
}

struct Producer<'a> {
    owner: &'a str,
    receiver: Option<ValueId>,
    part: Option<Part>,
}

/// The same constructor and overload checks apply before and after the
/// scheduler's temporary locals have been substituted in the source tree.
fn producer(ir: &MethodIr, value: ValueId) -> Option<Producer<'_>> {
    match &ir.values[value].kind {
        ValueKind::Call {
            kind: InvokeKind::Virtual,
            method,
            receiver: Some(receiver),
            args,
        } if matches!(method.owner.as_str(), BUFFER | BUILDER)
            && method.name == "append"
            && args.len() == 1 =>
        {
            let ty = append_type(&method.owner, &method.descriptor)?;
            Some(Producer {
                owner: &method.owner,
                receiver: Some(*receiver),
                part: Some(Part { value: args[0], ty }),
            })
        }
        ValueKind::New {
            class,
            descriptor,
            args,
            ..
        } if matches!(class.as_str(), BUFFER | BUILDER) => {
            let seed = match (descriptor.as_str(), args.as_slice()) {
                ("()V", []) => None,
                ("(Ljava/lang/String;)V", [value]) => Some(string_seed(ir, *value)?),
                // Capacity expressions and nullable String constructors
                // have checks before the first append. Retain them intact.
                _ => return None,
            };
            Some(Producer {
                owner: class,
                receiver: None,
                part: seed,
            })
        }
        _ => None,
    }
}

pub(super) fn recognize(program: &Program<'_>, ir: &MethodIr, root: ValueId) -> Option<Vec<Part>> {
    // Builder.toString() and dynamic '+' disagree about empty string
    // identity on some compiler/runtime combinations.
    builder_chain(program, ir, root)
        .filter(|parts| parts.iter().any(|part| nonempty(program, ir, part)))
}

fn builder_chain(program: &Program<'_>, ir: &MethodIr, root: ValueId) -> Option<Vec<Part>> {
    let (builder, mut current) = builder_root(ir, root)?;
    if !platform_builder(program, builder) {
        return None;
    }
    let mut parts = Vec::new();
    for _ in 0..ir.values.len() {
        if ir.values[current].local.is_some() {
            return None;
        }
        let Producer {
            owner,
            receiver,
            part,
        } = producer(ir, current)?;
        if owner != builder {
            return None;
        }
        parts.extend(part);
        let Some(next) = receiver else {
            parts.reverse();
            return Some(parts);
        };
        current = next;
    }
    None
}

/// A lone `toString` statement is never marked. Its replacement by '+' would
/// be an illegal Java statement expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BuilderStep {
    Produce { nonempty: bool },
    Finish,
}

pub(super) fn mark(program: &Program<'_>, ir: &MethodIr, id: ValueId, expr: &mut Expr) {
    let step = match &expr.kind {
        Expression::Invocation { arguments, .. } if arguments.is_empty() => {
            let Some((owner, _)) = builder_root(ir, id) else {
                return;
            };
            if !platform_builder(program, owner) {
                return;
            }
            BuilderStep::Finish
        }
        Expression::Invocation { .. } | Expression::New { .. } => {
            let Some(Producer { owner, part, .. }) = producer(ir, id) else {
                return;
            };
            if !platform_builder(program, owner) {
                return;
            }
            BuilderStep::Produce {
                nonempty: part.is_some_and(|part| nonempty(program, ir, &part)),
            }
        }
        _ => return,
    };
    expr.facts
        .details
        .get_or_insert_with(Default::default)
        .builder = Some(step);
}

/// Substitution proves the builder is fresh and unshared only if the entire
/// receiver chain reaches the marked constructor. The bound arguments already
/// carry the conversions required by the original overload at each call.
pub(super) fn inlined_parts(expr: &Expr) -> Option<Vec<Expr>> {
    let step = |expr: &Expr| expr.facts.details.as_ref()?.builder;
    if step(expr)? != BuilderStep::Finish {
        return None;
    }
    let mut current = expr;
    let mut parts = Vec::new();
    let mut nonempty = false;
    loop {
        let Expression::Invocation { target, .. } = &current.kind else {
            return None;
        };
        let Expression::Member { receiver, .. } = &target.kind else {
            return None;
        };
        current = receiver;
        let BuilderStep::Produce { nonempty: known } = step(current)? else {
            return None;
        };
        nonempty |= known;
        match &current.kind {
            Expression::New { arguments, .. } => {
                if !nonempty {
                    return None;
                }
                parts.extend(arguments.iter().cloned());
                parts.reverse();
                return Some(parts);
            }
            Expression::Invocation { arguments, .. } => parts.push(arguments.first()?.clone()),
            _ => return None,
        }
    }
}

fn builder_root(ir: &MethodIr, root: ValueId) -> Option<(&str, ValueId)> {
    let mut current = root;
    for _ in 0..ir.values.len() {
        if current != root && ir.values[current].local.is_some() {
            return None;
        }
        match &ir.values[current].kind {
            ValueKind::Call {
                kind: InvokeKind::Static,
                method,
                receiver: None,
                args,
            } if method.owner == STRING
                && method.name == "valueOf"
                && method.descriptor == "(Ljava/lang/Object;)Ljava/lang/String;"
                && args.len() == 1 =>
            {
                // Accept conversions only if the final spine proves a fresh,
                // nonescaping builder. Its nonnull text makes every wrapper
                // transparent, including valueOf(valueOf(builder)).
                current = args[0];
            }
            ValueKind::Call {
                kind: InvokeKind::Virtual,
                method,
                receiver: Some(receiver),
                args,
            } if matches!(method.owner.as_str(), BUFFER | BUILDER)
                && method.name == "toString"
                && method.descriptor == "()Ljava/lang/String;"
                && args.is_empty() =>
            {
                return Some((method.owner.as_str(), *receiver));
            }
            _ if current != root => {
                let JvmType::Object(builder) = &ir.values[current].ty else {
                    return None;
                };
                return matches!(builder.as_str(), BUFFER | BUILDER)
                    .then_some((builder.as_str(), current));
            }
            _ => return None,
        }
    }
    None
}

fn append_type(builder: &str, descriptor: &str) -> Option<JvmType> {
    let (argument, result) = descriptor.strip_prefix('(')?.split_once(')')?;
    if result.strip_prefix('L')?.strip_suffix(';')? != builder {
        return None;
    }
    Some(match argument {
        "Z" => JvmType::Boolean,
        "C" => JvmType::Char,
        "I" => JvmType::Int,
        "J" => JvmType::Long,
        "F" => JvmType::Float,
        "D" => JvmType::Double,
        "Ljava/lang/String;" => JvmType::Object(STRING.into()),
        "Ljava/lang/Object;" => JvmType::Object("java/lang/Object".into()),
        // char[] appends characters and throws on null; Java string
        // conversion of an array has different contents/behavior.
        _ => return None,
    })
}

/// Older javac versions seed concatenation with String.valueOf rather than an
/// empty builder. Preserve conversion boundaries while recognizing the forms
/// whose result cannot be null. An arbitrary Object.toString may return null,
/// in which case the StringBuffer(String) constructor must still throw.
fn string_seed(ir: &MethodIr, value: ValueId) -> Option<Part> {
    if matches!(
        ir.values[value].kind,
        ValueKind::Literal(Literal::String(_))
    ) {
        return Some(Part {
            value,
            ty: JvmType::Object(STRING.into()),
        });
    }
    if ir.values[value].local.is_some() {
        return None;
    }
    let ValueKind::Call {
        kind: InvokeKind::Static,
        method,
        receiver: None,
        args,
    } = &ir.values[value].kind
    else {
        return None;
    };
    if method.owner != STRING || method.name != "valueOf" || args.len() != 1 {
        return None;
    }
    let ty = match method.descriptor.as_str() {
        "(Z)Ljava/lang/String;" => JvmType::Boolean,
        "(C)Ljava/lang/String;" => JvmType::Char,
        "(I)Ljava/lang/String;" => JvmType::Int,
        "(J)Ljava/lang/String;" => JvmType::Long,
        "(F)Ljava/lang/String;" => JvmType::Float,
        "(D)Ljava/lang/String;" => JvmType::Double,
        "(Ljava/lang/Object;)Ljava/lang/String;"
            if ir.values[args[0]].ty == JvmType::Object(STRING.into()) =>
        {
            JvmType::Object(STRING.into())
        }
        "([C)Ljava/lang/String;" => {
            return Some(Part {
                value,
                ty: JvmType::Object(STRING.into()),
            });
        }
        _ => return None,
    };
    Some(Part { value: args[0], ty })
}

/// A single guaranteed character rules out the empty result. For choices
/// and joins every input must supply one, including through local copies.
fn nonempty(program: &Program<'_>, ir: &MethodIr, part: &Part) -> bool {
    if !part.ty.is_reference() || matches!(ir.values[part.value].ty, JvmType::Array(_)) {
        return true;
    }
    let mut pending = vec![part.value];
    let mut seen = crate::hash::HashSet::default();
    let mut leaf = false;
    while let Some(value) = pending.pop() {
        if !seen.insert(value) {
            continue;
        }
        let known = match &ir.values[value].kind {
            ValueKind::Literal(Literal::String(text)) => !text.is_empty(),
            ValueKind::Literal(_) => true,
            ValueKind::Alias(source)
            | ValueKind::Cast { value: source, .. }
            | ValueKind::InlineAssign { value: source, .. } => {
                pending.push(*source);
                continue;
            }
            ValueKind::Select {
                then_value,
                else_value,
                ..
            } => {
                pending.extend([*then_value, *else_value]);
                continue;
            }
            ValueKind::Phi { inputs, .. } => {
                pending.extend(inputs.iter().map(|input| input.value));
                continue;
            }
            ValueKind::Call { .. } => builder_chain(program, ir, value).is_some_and(|parts| {
                parts.iter().any(|part| {
                    !part.ty.is_reference()
                        || matches!(
                            &ir.values[part.value].kind,
                            ValueKind::Literal(Literal::String(text)) if !text.is_empty()
                        )
                })
            }),
            ValueKind::Field {
                field,
                receiver: None,
            } => program
                .resolve_field(&field.owner, &field.name, &field.descriptor)
                .is_some_and(|id| {
                    let super::fields::ConstantField::Known(index) =
                        super::fields::constant_field(program, id)
                    else {
                        return false;
                    };
                    program
                        .class(id.class)
                        .constant_pool
                        .string_utf16(index)
                        .is_ok_and(|text| !text.is_empty())
                }),
            _ => false,
        };
        if !known {
            return false;
        }
        leaf = true;
    }
    leaf
}
