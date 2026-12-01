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
fn loop_carried_identity_is_not_a_persistent_comparison_fact() {
    let mut ir = guarded();
    ir.values[V0].kind = ValueKind::Phi {
        inputs: vec![],
        slot: Some(0),
    };
    assert_eq!(dominated_comparisons(&ir)[B1], None);
}

#[test]
fn an_entry_sample_is_stable_until_a_normal_or_exception_edge_can_reenter_it() {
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

    ir.blocks[B4].terminator = Terminator::Goto(ir.entry);
    assert_eq!(dominated_comparisons(&ir)[B1], None);
    ir.blocks[B4].terminator = Terminator::Goto(B0);
    assert_eq!(dominated_comparisons(&ir)[B1], None);
    ir.blocks[B4].terminator = Terminator::Return(None);
    ir.blocks[B4].handlers.push(crate::cfg::HandlerEdge {
        target: B0,
        catch_type: None,
        table_index: 0,
    });
    assert_eq!(dominated_comparisons(&ir)[B1], None);
}
