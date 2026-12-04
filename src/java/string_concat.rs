//! Recognize string concatenation through the original append descriptors.
//! The scheduler materializes multiply-used observable values. An entirely
//! unmapped builder spine therefore certifies fresh, nonescaping identity.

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

pub(super) struct Concatenation {
    pub parts: Vec<Part>,
    pub empty_prefix: bool,
    /// A constant '+' needs either a fresh String or the original builder's
    /// toString when its result could be empty.
    pub constant_wrapper: &'static str,
}

pub(super) fn recognize(
    program: &Program<'_>,
    ir: &MethodIr,
    root: ValueId,
) -> Option<Concatenation> {
    let mut chain = builder_chain(program, ir, root)?;
    // VM implementations differ on the identity of an empty builder's text.
    // When every part can be an empty literal, retain the original conversion
    // even in inspection output, where a local read can still look dynamic.
    let mut literal_choices = true;
    for part in &chain.parts {
        match may_have_empty_literal(program, ir, part) {
            Some(false) => {
                chain.constant_wrapper = STRING;
                return Some(chain);
            }
            Some(true) => (),
            None => literal_choices = false,
        }
    }
    (!literal_choices).then_some(chain)
}

fn builder_chain(program: &Program<'_>, ir: &MethodIr, root: ValueId) -> Option<Concatenation> {
    let (builder, mut current) = builder_root(ir, root)?;
    if [builder, STRING]
        .into_iter()
        .any(|class| program.id(class).is_some_and(|id| program.is_own(id)))
    {
        return None;
    }
    let mut parts = Vec::new();
    for _ in 0..ir.values.len() {
        if ir.values[current].local.is_some() {
            return None;
        }
        match &ir.values[current].kind {
            ValueKind::Call {
                kind: InvokeKind::Virtual,
                method,
                receiver: Some(receiver),
                args,
            } => {
                if method.owner != builder || method.name != "append" || args.len() != 1 {
                    return None;
                }
                let ty = append_type(builder, &method.descriptor)?;
                parts.push(Part { value: args[0], ty });
                current = *receiver;
            }
            ValueKind::New {
                class,
                descriptor,
                args,
                ..
            } if class == builder => {
                match (descriptor.as_str(), args.as_slice()) {
                    ("()V", []) => (),
                    ("(Ljava/lang/String;)V", [value]) => parts.push(string_seed(ir, *value)?),
                    // Capacity expressions and nullable String constructors
                    // have checks before the first append. Retain them intact.
                    _ => return None,
                }
                if parts.is_empty() {
                    return None;
                }
                parts.reverse();
                let first = &parts[0];
                // A primitive followed immediately by String already selects
                // Java's concatenation operator. Its conversion is pure, unlike
                // Object.toString, which must precede evaluation of the next
                // append argument and therefore needs the empty-string prefix.
                let primitive_string_pair = !first.ty.is_reference()
                    && parts
                        .get(1)
                        .is_some_and(|part| part.ty == JvmType::Object(STRING.into()));
                let empty_prefix = parts.len() == 1
                    || first.ty != JvmType::Object(STRING.into()) && !primitive_string_pair
                    || matches!(
                        ir.values[first.value].kind,
                        ValueKind::Literal(Literal::Null)
                    );
                return Some(Concatenation {
                    parts,
                    empty_prefix,
                    constant_wrapper: if builder == BUFFER { BUFFER } else { BUILDER },
                });
            }
            _ => return None,
        }
    }
    None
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

/// Some(true) requires an empty alternative and *only* literal-producing
/// leaves. A call or parameter leaves a runtime choice available for '+'.
fn may_have_empty_literal(program: &Program<'_>, ir: &MethodIr, part: &Part) -> Option<bool> {
    if !part.ty.is_reference() {
        return Some(false);
    }
    let mut pending = vec![part.value];
    let mut seen = crate::hash::HashSet::default();
    let mut result = None;
    while let Some(value) = pending.pop() {
        if !seen.insert(value) {
            continue;
        }
        let empty = match &ir.values[value].kind {
            ValueKind::Literal(Literal::String(text)) => text.is_empty(),
            ValueKind::Literal(_) => false,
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
            ValueKind::Field {
                field,
                receiver: None,
            } => {
                let id = program.resolve_field(&field.owner, &field.name, &field.descriptor)?;
                let super::fields::ConstantField::Known(index) =
                    super::fields::constant_field(program, id)
                else {
                    return None;
                };
                program
                    .class(id.class)
                    .constant_pool
                    .string_utf16(index)
                    .ok()?
                    .is_empty()
            }
            ValueKind::Call { .. } => {
                let nested = builder_chain(program, ir, value)?;
                pending.extend(nested.parts.into_iter().map(|part| part.value));
                continue;
            }
            _ => return None,
        };
        *result.get_or_insert(false) |= empty;
    }
    result
}
