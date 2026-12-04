//! Pure predicate identity checks; source lowering carries no dataflow state.
use crate::classfile::VOLATILE;
use crate::ir::{
    BlockId, CompareOp, Condition, Literal, LocalId, MethodIr, Terminator, ValueId, ValueKind,
    scheduled,
};
use crate::java::expr::ExprPlanner;
use crate::structure::Predicate;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Operand {
    Local(LocalId),
    Int(i32),
    Null,
}

impl Operand {
    fn of(ir: &MethodIr, mut value: ValueId) -> Option<Self> {
        for _ in 0..ir.values.len() {
            if let Some(local) = ir.values[value].local {
                return Some(Self::Local(local));
            }
            match ir.values[value].kind {
                ValueKind::Alias(inner) => value = inner,
                ValueKind::Literal(Literal::Int(value)) => return Some(Self::Int(value)),
                ValueKind::Literal(Literal::Null) => return Some(Self::Null),
                _ => return None,
            }
        }
        None
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Test(Operand, u8, Operand);

fn test(ir: &MethodIr, head: BlockId, negated: bool) -> Option<(Test, bool)> {
    let Terminator::Branch { condition, .. } = &ir.blocks[head].terminator else {
        return None;
    };
    condition_test(ir, condition, negated)
}

fn condition_test(ir: &MethodIr, condition: &Condition, negated: bool) -> Option<(Test, bool)> {
    Some(normalize_test(
        Operand::of(ir, condition.left)?,
        condition.op,
        Operand::of(ir, condition.right)?,
        negated,
    ))
}

fn normalize_test(
    mut left: Operand,
    mut op: CompareOp,
    mut right: Operand,
    negated: bool,
) -> (Test, bool) {
    if right < left {
        std::mem::swap(&mut left, &mut right);
        op = op.reversed();
    }
    let (kind, inverse) = match op {
        CompareOp::Eq => (0, false),
        CompareOp::Ne => (0, true),
        CompareOp::Lt => (1, false),
        CompareOp::Ge => (1, true),
        CompareOp::Le => (2, false),
        CompareOp::Gt => (2, true),
    };
    (Test(left, kind, right), inverse ^ negated)
}

/// Compare scheduled local/constant tests, independently of bytecode identity.
/// Both alternatives read the same current locals and perform no operation
/// whose evaluation could distinguish their otherwise identical outcomes.
pub(in crate::java) fn same_local_predicate(
    ir: &MethodIr,
    left: &Predicate,
    right: &Predicate,
) -> bool {
    left.equivalent_by(right, &mut |a, an, b, bn| {
        test(ir, a, an).is_some_and(|a| test(ir, b, bn) == Some(a))
    })
}

/// Dropping a predicate may discard a nonvolatile field read only when its
/// receiver, resolution and class initialization have already been established.
pub(in crate::java) fn discardable(expr: &ExprPlanner<'_, '_>, predicate: &Predicate) -> bool {
    let program = expr.cx.program;
    predicate.heads().into_iter().all(|head| {
        let block = &expr.ir.blocks[head];
        scheduled::terminator_values(expr.ir, &block.terminator)
            .observable_operations()
            .all(|value| {
                let ValueKind::Field { field, receiver } = &expr.ir.values[value].kind else {
                    return false;
                };
                let Some(method) = expr.member else {
                    return false;
                };
                receiver.is_none_or(|receiver| expr.ir.is_this(receiver))
                    && program
                        .method_facts(method)
                        .ready_field(
                            expr.ir,
                            &crate::ir::failures::FieldAccess {
                                field,
                                receiver: *receiver,
                                write: false,
                            },
                            (head, block.statements.len()),
                            &expr.field_resolution,
                        )
                        .is_some_and(|field| program.field(field).access_flags & VOLATILE == 0)
            })
    })
}
