use super::*;
use crate::index::test_ids::*;

#[test]
fn short_circuit_and_result_folds_preserve_the_live_read_index() {
    let condition = |left, right| Condition {
        op: CompareOp::Ne,
        left,
        right,
    };
    let branch = |condition, then_target, else_target| Terminator::Branch {
        condition,
        then_target,
        else_target,
    };
    let input = |block, value| PhiInput {
        block,
        throw_pc: None,
        value,
    };
    let literal = |n| ValueKind::Literal(Literal::Int(n));
    let blocks = [
        branch(condition(V0, V1), B1, B2),
        branch(condition(V2, V1), B2, B3),
        Terminator::Goto(B4),
        Terminator::Goto(B4),
        Terminator::Return(Some(V5)),
    ];
    let mut raw = RawIr::new(MethodIr {
        entry: B0,
        blocks: blocks
            .into_iter()
            .map(|terminator| IrBlock {
                pc: 0,
                statements: vec![],
                terminator,
                caught_exception: None,
                handlers: vec![],
            })
            .collect(),
        values: [
            (
                B0,
                ValueKind::Parameter {
                    slot: 0,
                    index: Some(0),
                },
            ),
            (B0, literal(0)),
            (
                B1,
                ValueKind::Binary {
                    op: BinaryOp::Add,
                    left: V0,
                    right: V0,
                },
            ),
            (B2, literal(1)),
            (B3, literal(2)),
            (
                B4,
                ValueKind::Phi {
                    slot: None,
                    inputs: vec![input(B2, V3), input(B3, V4)],
                },
            ),
        ]
        .into_iter()
        .map(|(block, kind)| Value {
            block,
            kind,
            pc: 0,
            ty: JvmType::Int,
            local: None,
        })
        .collect(),
        parameters: vec![V0],
        return_type: JvmType::Int,
        locals: IdVec::new(),
        initialization_sites: vec![],
    });
    for (block, id) in [(B0, V1), (B1, V2), (B2, V3), (B3, V4)] {
        raw.events[block].push(Event {
            kind: EventKind::Define(id),
            pc: 0,
        });
    }
    raw.retained.push(V0);
    raw.events[B4].push(Event {
        kind: EventKind::Action(Statement::Eval(V0)),
        pc: 0,
    });
    let mut cached = None;
    let predecessors = vec![vec![], vec![B0], vec![B0, B1], vec![B1], vec![B2, B3]].into();
    let exceptional_entry = vec![false; 5].into();
    assert!(recover_short_circuit(
        &mut raw,
        &predecessors,
        &exceptional_entry,
        &mut cached
    ));

    let index = cached.as_mut().unwrap();
    let check = |raw: &RawIr, index: &ChoiceUses| {
        let fresh = ChoiceUses::new(raw);
        assert_eq!(index.live, fresh.live);
        assert_eq!(index.reads, fresh.reads);
        assert_eq!(index.phis, fresh.phis);
        assert_eq!(index.catch_phis, fresh.catch_phis);
        assert_eq!(index.reads[V0], 4); // One header read, two operands, one action.
    };
    check(&raw, index);
    let Terminator::Branch { condition, .. } = raw.ir.blocks[B0].terminator.clone() else {
        unreachable!()
    };
    assert!(recover_expression(
        &mut raw,
        [B0, B2, B3, B4],
        condition,
        &[],
        index,
        false
    ));
    check(&raw, index);
}
