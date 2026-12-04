use super::*;
use crate::index::test_ids::{B0, B1, B2, B3, B4, V0, V1};

fn guarded() -> MethodIr {
    let branch = |yes, no| Terminator::Branch {
        condition: Condition {
            left: V0,
            right: V1,
            op: CompareOp::Ne,
        },
        then_target: yes,
        else_target: no,
    };
    MethodIr {
        entry: B0,
        values: [
            ValueKind::Parameter {
                slot: 0,
                index: Some(0),
            },
            ValueKind::Literal(Literal::Int(0)),
        ]
        .into_iter()
        .map(|kind| Value {
            local: None,
            kind,
            ty: JvmType::Int,
            pc: 0,
            block: B0,
        })
        .collect(),
        blocks: [
            branch(B1, B2),
            branch(B3, B4),
            Terminator::Return(None),
            Terminator::Return(None),
            Terminator::Return(None),
        ]
        .into_iter()
        .map(|terminator| IrBlock {
            caught_exception: None,
            pc: 0,
            statements: vec![],
            terminator,
            handlers: vec![],
        })
        .collect(),
        locals: IdVec::new(),
        parameters: vec![V0],
        return_type: JvmType::Void,
        initialization_sites: vec![],
    }
}

#[test]
fn dominated_integer_tests_use_the_order_established_on_each_arm() {
    use CompareOp::*;
    for (guard, truth, test, swap_operands, expected) in [
        (Lt, true, Ne, false, Some(true)),
        (Le, true, Eq, false, None),
        (Ge, false, Le, true, Some(false)),
        (Ne, false, Le, true, Some(true)),
        (Ne, true, Gt, false, None),
    ] {
        let mut ir = guarded();
        let Terminator::Branch {
            condition,
            then_target,
            else_target,
        } = &mut ir.blocks[B0].terminator
        else {
            unreachable!()
        };
        condition.op = guard;
        if !truth {
            std::mem::swap(then_target, else_target);
        }
        let Terminator::Branch { condition, .. } = &mut ir.blocks[B1].terminator else {
            unreachable!()
        };
        condition.op = test;
        if swap_operands {
            std::mem::swap(&mut condition.left, &mut condition.right);
        }
        assert_eq!(
            dominated_comparisons(&ir)[B1],
            expected,
            "{guard:?} {truth} {test:?}"
        );
    }
}

#[test]
fn only_a_distinct_normal_arm_establishes_its_parameter_test() {
    let mut ir = guarded();
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));
    let Terminator::Branch { else_target, .. } = &mut ir.blocks[B0].terminator else {
        unreachable!()
    };
    *else_target = B1;
    assert_eq!(dominated_comparisons(&ir)[B1], None);

    let mut ir = guarded();
    ir.blocks[B0].handlers.push(crate::cfg::HandlerEdge {
        target: B1,
        catch_type: None,
        table_index: 0,
    });
    assert_eq!(dominated_comparisons(&ir)[B1], None);
}

#[test]
fn the_implicit_entry_edge_does_not_establish_a_comparison() {
    let mut ir = guarded();
    let Terminator::Branch {
        then_target,
        else_target,
        ..
    } = &mut ir.blocks[B0].terminator
    else {
        unreachable!()
    };
    *then_target = B0;
    *else_target = B1;
    assert_eq!(dominated_comparisons(&ir)[B1], Some(false));
}

#[test]
fn guard_tests_the_current_iteration_of_a_loop_phi() {
    let mut ir = guarded();
    ir.entry = ir.blocks.push(IrBlock {
        terminator: Terminator::Goto(B0),
        ..ir.blocks[B4].clone()
    });
    let initial = ir.values.push(Value {
        kind: ValueKind::Literal(Literal::Int(1)),
        block: ir.entry,
        ..ir.values[V0].clone()
    });
    ir.parameters.clear();
    ir.blocks[B3].terminator = Terminator::Goto(B0);
    ir.values[V0].kind = ValueKind::Phi {
        inputs: vec![
            PhiInput {
                block: ir.entry,
                throw_pc: None,
                value: initial,
            },
            PhiInput {
                block: B3,
                throw_pc: None,
                value: V1,
            },
        ],
        slot: Some(0),
    };
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));
}

#[test]
fn a_guard_reestablishes_its_sample_after_normal_or_exceptional_reentry() {
    let mut ir = guarded();
    ir.entry = ir.blocks.push(IrBlock {
        terminator: Terminator::Goto(B0),
        ..ir.blocks[B4].clone()
    });
    ir.values[V0].kind = ValueKind::Field {
        field: Member {
            owner: "Screen".into(),
            name: "mode".into(),
            descriptor: "I".into(),
        },
        receiver: None,
    };
    ir.parameters.clear();
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));

    // Reading the same field again can observe a different value.
    let reread = ir.values.push(Value {
        block: B1,
        ..ir.values[V0].clone()
    });
    let Terminator::Branch { condition, .. } = &mut ir.blocks[B1].terminator else {
        unreachable!()
    };
    condition.left = reread;
    assert_eq!(dominated_comparisons(&ir)[B1], None);
    let Terminator::Branch { condition, .. } = &mut ir.blocks[B1].terminator else {
        unreachable!()
    };
    condition.left = V0;

    ir.blocks[B3].terminator = Terminator::Goto(ir.entry);
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));
    ir.blocks[B3].terminator = Terminator::Goto(B0);
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));
    ir.blocks[B3].terminator = Terminator::Return(None);
    ir.blocks[B3].handlers.push(crate::cfg::HandlerEdge {
        target: B0,
        catch_type: None,
        table_index: 0,
    });
    assert_eq!(dominated_comparisons(&ir)[B1], Some(true));
}
