//! Java 1.3 primitive conversions used at source expression boundaries.
use super::syntax::{Expr, Expression};
use crate::classfile::JvmType;
use crate::ir::{Literal, MethodIr, ValueId, ValueKind};

/// Known types of the emitted Java expression, including null's bottom type.
/// Stored values and assignment expressions have their declaration's type;
/// an inline conditional may have a narrower type than its JVM int category.
/// If constantness is unresolved, `ty` is an upper bound and `types()` retains
/// the possible narrow types instead of claiming that the expression is int.
#[derive(Clone, Copy)]
pub(super) struct SourceType<'a> {
    pub ty: &'a JvmType,
    pub null: bool,
    alternatives: u8,
}

impl<'a> SourceType<'a> {
    pub fn value(ty: &'a JvmType) -> Self {
        Self {
            ty,
            null: false,
            alternatives: 0,
        }
    }

    pub fn types(self) -> impl Iterator<Item = &'a JvmType> {
        [
            Some(self.ty),
            (self.alternatives & 1 != 0).then_some(&JvmType::Byte),
            (self.alternatives & 2 != 0).then_some(&JvmType::Short),
            (self.alternatives & 4 != 0).then_some(&JvmType::Char),
        ]
        .into_iter()
        .flatten()
    }

    pub fn exactly(self, ty: &JvmType) -> bool {
        !self.null && self.alternatives == 0 && self.ty == ty
    }

    fn including(mut self, ty: &'a JvmType) -> Self {
        if self.ty == ty {
            return self;
        }
        let bit = |ty: &JvmType| match ty {
            JvmType::Byte => 1,
            JvmType::Short => 2,
            JvmType::Char => 4,
            _ => 0,
        };
        let upper = if widening(self.ty, ty) {
            ty
        } else if widening(ty, self.ty) {
            self.ty
        } else {
            &JvmType::Int
        };
        self.alternatives |= bit(self.ty) | bit(ty);
        self.alternatives &= !bit(upper);
        self.ty = upper;
        self
    }
}

pub(super) use crate::ir::type_facts::{numeric, promoted, widening};

pub(super) fn source_type(ir: &MethodIr, value: ValueId) -> &JvmType {
    ir.values[value]
        .local
        .map(|local| &ir.locals[local].ty)
        .unwrap_or(&ir.values[value].ty)
}

/// A materialized literal denotes its current local contents when read, not its
/// original initializer. Only an evaluated null definition has null's bottom
/// reference type and can rely on the surrounding assignment/choice context.
pub(super) fn null_literal(ir: &MethodIr, value: ValueId, root: bool) -> bool {
    (root || ir.values[value].local.is_none())
        && matches!(ir.values[value].kind, ValueKind::Literal(Literal::Null))
}

/// Java 1.3 conditional typing follows the emitted arms after their conversions.
/// Representable int constants and the byte/short pair are special cases before
/// ordinary binary numeric promotion. References are made explicit by the
/// expression planner, which retains its proven common reference type.
fn conditional_numeric_type<'a>(
    left: &'a JvmType,
    left_constant: Option<i32>,
    right: &'a JvmType,
    right_constant: Option<i32>,
) -> Option<&'a JvmType> {
    use JvmType::*;
    if !numeric(left) || !numeric(right) {
        return None;
    }
    if left == right {
        return Some(left);
    }
    if matches!((left, right), (Byte, Short) | (Short, Byte)) {
        return Some(&Short);
    }
    for (narrow, other, constant) in [(left, right, right_constant), (right, left, left_constant)] {
        if matches!(narrow, Byte | Short | Char)
            && *other == Int
            && constant.is_some_and(|value| {
                crate::ir::type_facts::IntegralRange::of_type(narrow)
                    .is_some_and(|range| range.min <= value && value <= range.max)
            })
        {
            return Some(narrow);
        }
    }
    Some(match promoted(left, right)? {
        Double => &Double,
        Float => &Float,
        Long => &Long,
        _ => &Int,
    })
}

/// Unknown constantness is not evidence that Java applies numeric promotion.
/// Keep all possible conditional types until a consumer can select a safe
/// descriptor conversion. This also covers source rewrites whose constantness
/// is not expressed by the original IR producer (for example concatenation).
pub(super) fn conditional_source_type<'a>(
    left: SourceType<'a>,
    left_constant: IntConstant,
    right: SourceType<'a>,
    right_constant: IntConstant,
) -> Option<SourceType<'a>> {
    let mut result: Option<SourceType<'a>> = None;
    let mut include = |ty| {
        result = Some(result.map_or(SourceType::value(ty), |known| known.including(ty)));
    };
    for left in left.types() {
        for right in right.types() {
            let ty = conditional_numeric_type(
                left,
                left_constant.known(),
                right,
                right_constant.known(),
            )?;
            include(ty);
            for (narrow, other, constant) in
                [(left, right, right_constant), (right, left, left_constant)]
            {
                if *other == JvmType::Int
                    && matches!(narrow, JvmType::Byte | JvmType::Short | JvmType::Char)
                    && constant == IntConstant::Unknown
                {
                    include(narrow);
                }
            }
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IntConstant {
    Known(i32),
    NotConstant,
    Unknown,
}

impl IntConstant {
    fn known(self) -> Option<i32> {
        match self {
            Self::Known(value) => Some(value),
            _ => None,
        }
    }
}

/// Classify the Java arm after binding. Known literals and primitive casts
/// give exact representability. For more complex constant expressions retain
/// both possible conditional types until the consumer selects its conversion.
pub(super) fn int_constant(value: &Expr) -> IntConstant {
    if let Some(value) = value
        .integer_value()
        .and_then(|value| i32::try_from(value).ok())
    {
        return IntConstant::Known(value);
    }
    match &value.kind {
        Expression::Group(value) | Expression::Commented(value, _) => int_constant(value),
        Expression::Cast {
            value: inner,
            primitive: true,
            ..
        } => match int_constant(inner) {
            IntConstant::Known(constant) => match value.source_type() {
                Some(JvmType::Byte) => IntConstant::Known(i32::from(constant as i8)),
                Some(JvmType::Short) => IntConstant::Known(i32::from(constant as i16)),
                Some(JvmType::Char) => IntConstant::Known(i32::from(constant as u16)),
                Some(JvmType::Int | JvmType::Long) => IntConstant::Known(constant),
                _ => IntConstant::Unknown,
            },
            constant => constant,
        },
        Expression::Local { .. }
        | Expression::Assignment { .. }
        | Expression::Update { .. }
        | Expression::Invocation { .. }
        | Expression::Index(_) => IntConstant::NotConstant,
        Expression::Field(_) if !value.may_be_constant() => IntConstant::NotConstant,
        _ => IntConstant::Unknown,
    }
}

/// A B/S/C descriptor leaves the incoming int slot intact. Even an apparent
/// widening (byte to short) may therefore be an explicit JVM narrowing.
pub(super) fn narrows_parameter(ir: &MethodIr, value: ValueId, ty: &JvmType) -> bool {
    matches!(ty, JvmType::Byte | JvmType::Short | JvmType::Char)
        && matches!(ir.values[value].kind, ValueKind::Parameter { .. })
        && widening(source_type(ir, value), ty)
}

/// Remove only the outer conversion which the surrounding context will perform
/// itself. Intermediate narrowing or floating-point rounding stays explicit.
pub(super) fn widened_operand(
    ir: &MethodIr,
    value: ValueId,
    expected: &JvmType,
    root: bool,
) -> Option<ValueId> {
    if !root && ir.values[value].local.is_some() {
        return None;
    }
    let ValueKind::Cast { value, ty } = &ir.values[value].kind else {
        return None;
    };
    (ty == expected
        && numeric(ty)
        && widening(source_type(ir, *value), ty)
        && !narrows_parameter(ir, *value, ty))
    .then_some(*value)
}

/// Select operands together: dropping both widening casts independently can
/// change an operation back to int arithmetic and introduce overflow/division.
pub(super) fn binary_operands(
    ir: &MethodIr,
    left: ValueId,
    right: ValueId,
    ty: &JvmType,
) -> (ValueId, ValueId) {
    let mut left = left;
    let mut right = right;
    if let Some(inner) = widened_operand(ir, right, ty, false)
        && promoted(source_type(ir, left), source_type(ir, inner)).as_ref() == Some(ty)
    {
        right = inner;
    }
    if let Some(inner) = widened_operand(ir, left, ty, false)
        && promoted(source_type(ir, inner), source_type(ir, right)).as_ref() == Some(ty)
    {
        left = inner;
    }
    (left, right)
}

#[cfg(test)]
#[path = "../../tests/unit/java_conversions.rs"]
mod tests;
