use super::*;
use crate::cfg::HandlerEdge;
use crate::index::test_ids::{B0, B1, B2, L0, L1};
use crate::ir::{IrBlock, Terminator};

#[derive(Debug)]
enum Event {
    Observe(NodeId),
    Write(LocalId, NodeId),
    Throw,
    Index(NodeId),
    Choice {
        left: NodeId,
        right: NodeId,
        op: CompareOp,
        yes: Vec<Event>,
        no: Vec<Event>,
    },
}
struct TestBlock {
    events: Vec<Event>,
    inputs: Vec<NodeId>,
}
fn plan(graph: &mut Graph, blocks: Vec<TestBlock>) -> IdVec<BlockId, Block> {
    fn events(graph: &mut Graph, input: Vec<Event>) -> Vec<NodeId> {
        input
            .into_iter()
            .map(|event| {
                let op = match event {
                    Event::Observe(node) => return node,
                    Event::Write(local, value) => Op::Write(local, value),
                    Event::Throw => Op::Throw,
                    Event::Index(value) => Op::Index(value),
                    Event::Choice {
                        left,
                        right,
                        op,
                        yes,
                        no,
                    } => Op::Choose {
                        left,
                        right,
                        op,
                        yes: events(graph, yes),
                        no: events(graph, no),
                    },
                };
                graph.add(None, true, JvmType::Void, op)
            })
            .collect()
    }
    blocks
        .into_iter()
        .map(|block| Block {
            events: events(graph, block.events),
            inputs: block.inputs,
        })
        .collect()
}

fn method(block_count: usize) -> MethodIr {
    MethodIr {
        entry: B0,
        blocks: (0..block_count)
            .map(|_| IrBlock {
                caught_exception: None,
                pc: 0,
                statements: Vec::new(),
                terminator: Terminator::Return(None),
                handlers: Vec::new(),
            })
            .collect(),
        values: IdVec::new(),
        locals: IdVec::new(),
        parameters: Vec::new(),
        return_type: JvmType::Void,
        initialization_sites: Vec::new(),
    }
}

fn graph(operations: impl IntoIterator<Item = Op>) -> Graph {
    let mut graph = Graph::default();
    for op in operations {
        graph.add(None, true, JvmType::Int, op);
    }
    graph
}

fn definitions(ids: impl IntoIterator<Item = NodeId>) -> Definitions {
    ids.into_iter()
        .map(|id| Rc::new(BTreeSet::from([id])))
        .collect()
}

fn read() -> Op {
    Op::Read {
        local: L0,
        sources: BTreeSet::new(),
    }
}

fn guard(node: NodeId) -> Rc<Guard> {
    Rc::new(Guard {
        key: Key {
            root: KeyRoot::Value(node),
            mask: None,
        },
        relation: relation(CompareOp::Ne),
        number: 42,
        dependencies: BTreeSet::new(),
    })
}

#[test]
fn assignment_and_later_storage_read_keep_their_own_types_and_definitions() {
    let mut ir = method(1);
    ir.locals.push(ir::Local {
        name_hint: None,
        name: "narrow".into(),
        ty: JvmType::Byte,
        parameter: Some(0),
        is_this: false,
        needs_default: false,
    });
    let mut value = |kind, local| {
        ir.values.push(ir::Value {
            kind,
            local,
            ty: JvmType::Int,
            pc: 0,
            block: B0,
        })
    };
    let parameter = value(
        ValueKind::Parameter {
            slot: 0,
            index: Some(0),
        },
        Some(L0),
    );
    let rhs = value(ValueKind::Literal(Literal::Int(128)), None);
    ir.parameters.push(parameter);
    ir.blocks[B0].statements.push(ir::Statement::Assign {
        local: L0,
        value: ValueUse::Definition(rhs),
    });
    ir.blocks[B0].terminator = Terminator::Return(Some(parameter));
    let graph = Graph::build(&ir);
    assert!(graph.nodes.iter().any(|node| node.value == Some(rhs)
        && node.ty == JvmType::Int
        && matches!(node.op, Op::Literal(_))));
    let read = graph
        .nodes
        .iter()
        .find(|node| node.value == Some(parameter) && matches!(node.op, Op::Read { .. }))
        .unwrap();
    assert_eq!(read.ty, JvmType::Byte);
    let Op::Read { sources, .. } = &read.op else {
        unreachable!()
    };
    assert_eq!(
        sources
            .iter()
            .map(|source| graph.nodes[*source].value)
            .collect::<Vec<_>>(),
        [Some(rhs)]
    );
}

#[test]
fn joins_report_growth_and_stabilize_without_losing_later_locals() {
    let mut state = State::Definitions(definitions([0, 1]));
    let other = State::Definitions(definitions([2, 3]));
    assert!(state.join(&other));
    let State::Definitions(sources) = &state else {
        panic!()
    };
    assert_eq!(*sources[L0], BTreeSet::from([0, 2]));
    assert_eq!(*sources[L1], BTreeSet::from([1, 3]));
    assert!(!state.join(&other));
    assert!(!state.join(&state.clone()));
}

#[test]
fn guard_joins_keep_only_common_facts_and_stabilize() {
    let mut state = State::Guards(Rc::new(BTreeSet::from([guard(0), guard(1)])));
    let other = State::Guards(Rc::new(BTreeSet::from([guard(1), guard(2)])));
    assert!(state.join(&other));
    let State::Guards(guards) = &state else {
        panic!()
    };
    assert_eq!(**guards, BTreeSet::from([guard(1)]));
    assert!(!state.join(&other));
}

#[test]
fn successful_index_bounds_do_not_reach_the_access_exception_handler() {
    let mut graph = graph([Op::Parameter(0), read(), read(), read()]);
    let blocks = plan(
        &mut graph,
        vec![
            TestBlock {
                events: vec![
                    Event::Observe(1),
                    Event::Throw,
                    Event::Index(1),
                    Event::Observe(2),
                ],
                inputs: Vec::new(),
            },
            TestBlock {
                events: vec![Event::Observe(3)],
                inputs: Vec::new(),
            },
        ],
    );
    let mut ir = method(2);
    ir.blocks[B0].handlers.push(HandlerEdge {
        target: B1,
        catch_type: None,
        table_index: 0,
    });
    graph.connect(&ir, &blocks, definitions([0]), Rc::default());
    assert_eq!(graph.nodes[1].guards.len(), 2);
    assert_eq!(graph.nodes[2].guards, graph.nodes[1].guards);
    assert!(graph.nodes[3].guards.is_empty());
}

#[test]
fn protected_choices_capture_each_throw_before_later_writes() {
    for protected in [false, true] {
        let mut graph = graph(
            (0..5)
                .map(|number| Op::Literal(Literal::Int(number)))
                .chain([read(), read(), Op::Parameter(0)]),
        );
        let blocks = plan(
            &mut graph,
            vec![
                TestBlock {
                    events: vec![
                        Event::Throw,
                        Event::Choice {
                            left: 7,
                            right: 0,
                            op: CompareOp::Eq,
                            yes: vec![Event::Write(L0, 1), Event::Throw, Event::Write(L0, 2)],
                            no: vec![Event::Choice {
                                left: 7,
                                right: 1,
                                op: CompareOp::Eq,
                                yes: vec![Event::Write(L0, 3), Event::Throw, Event::Write(L0, 4)],
                                no: vec![Event::Write(L0, 4)],
                            }],
                        },
                        Event::Observe(5),
                    ],
                    inputs: Vec::new(),
                },
                TestBlock {
                    events: vec![Event::Observe(6)],
                    inputs: Vec::new(),
                },
            ],
        );
        let mut ir = method(2);
        if protected {
            ir.blocks[B0].handlers.push(HandlerEdge {
                target: B1,
                catch_type: None,
                table_index: 0,
            });
        }
        graph.connect(
            &ir,
            &blocks,
            definitions([0]),
            Rc::new(BTreeSet::from([guard(7)])),
        );

        let Op::Read { sources, .. } = &graph.nodes[5].op else {
            panic!()
        };
        assert_eq!(*sources, BTreeSet::from([2, 4]));
        assert_eq!(*graph.nodes[5].guards, BTreeSet::from([guard(7)]));
        let Op::Read { sources, .. } = &graph.nodes[6].op else {
            panic!()
        };
        if protected {
            // Neither arm's write after its final throw reaches the handler.
            assert_eq!(*sources, BTreeSet::from([0, 1, 3]));
            assert_eq!(*graph.nodes[6].guards, BTreeSet::from([guard(7)]));
            assert!(graph.nodes[6].reachable);
        } else {
            assert!(sources.is_empty());
            assert!(graph.nodes[6].guards.is_empty());
            assert!(!graph.nodes[6].reachable);
        }
    }
}

#[test]
fn writes_invalidate_choice_guards_before_later_throws() {
    let mut graph = graph([
        Op::Literal(Literal::Int(0)),
        Op::Parameter(0),
        read(),
        read(),
        read(),
        read(),
        read(),
        read(),
    ]);
    let blocks = plan(
        &mut graph,
        vec![
            TestBlock {
                events: vec![
                    Event::Observe(2),
                    Event::Choice {
                        left: 2,
                        right: 0,
                        op: CompareOp::Eq,
                        yes: vec![
                            Event::Observe(3),
                            Event::Throw,
                            Event::Write(L0, 0),
                            Event::Observe(4),
                            Event::Throw,
                        ],
                        no: vec![Event::Observe(5), Event::Throw],
                    },
                    Event::Observe(6),
                ],
                inputs: Vec::new(),
            },
            TestBlock {
                events: vec![Event::Observe(7)],
                inputs: Vec::new(),
            },
        ],
    );
    let mut ir = method(2);
    ir.blocks[B0].handlers.push(HandlerEdge {
        target: B1,
        catch_type: None,
        table_index: 0,
    });
    graph.connect(&ir, &blocks, definitions([1]), Rc::default());

    assert_eq!(graph.known_at(3, 3), Some(0));
    assert!(graph.excludes_at(5, 5, 0));
    assert!(graph.nodes[4].guards.is_empty());
    assert!(graph.nodes[6].guards.is_empty());
    assert!(graph.nodes[7].guards.is_empty());
    for node in [6, 7] {
        let Op::Read { sources, .. } = &graph.nodes[node].op else {
            panic!()
        };
        assert_eq!(*sources, BTreeSet::from([0, 1]));
    }
}

#[test]
fn loop_reads_use_complete_definitions_and_keep_only_body_guards() {
    let mut graph = graph([
        Op::Literal(Literal::Int(0)),
        Op::Parameter(0),
        Op::Literal(Literal::Int(1)),
        read(),
        read(),
        read(),
    ]);
    let blocks = plan(
        &mut graph,
        vec![
            TestBlock {
                events: vec![Event::Observe(3)],
                inputs: vec![3, 0],
            },
            TestBlock {
                events: vec![Event::Observe(4), Event::Write(L0, 2)],
                inputs: Vec::new(),
            },
            TestBlock {
                events: vec![Event::Observe(5)],
                inputs: Vec::new(),
            },
        ],
    );
    let mut ir = method(3);
    ir.blocks[B0].terminator = Terminator::Branch {
        condition: ir::Condition {
            left: ValueId::from_index(0),
            right: ValueId::from_index(0),
            op: CompareOp::Eq,
        },
        then_target: B1,
        else_target: B2,
    };
    ir.blocks[B1].terminator = Terminator::Goto(B0);
    graph.connect(&ir, &blocks, definitions([1]), Rc::default());

    for node in [3, 4, 5] {
        let Op::Read { sources, .. } = &graph.nodes[node].op else {
            panic!()
        };
        assert_eq!(*sources, BTreeSet::from([1, 2]));
    }
    assert!(graph.nodes[3].guards.is_empty());
    assert_eq!(graph.known_at(4, 4), Some(0));
    assert!(graph.excludes_at(5, 5, 0));
}

#[test]
fn shared_switch_targets_merge_guards_and_revisited_definitions() {
    let mut graph = graph([
        Op::Literal(Literal::Int(2)),
        Op::Parameter(0),
        read(),
        read(),
        read(),
    ]);
    let blocks = plan(
        &mut graph,
        vec![
            TestBlock {
                events: vec![Event::Observe(2)],
                inputs: vec![2],
            },
            TestBlock {
                events: vec![Event::Observe(3), Event::Write(L0, 0)],
                inputs: Vec::new(),
            },
            TestBlock {
                events: vec![Event::Observe(4)],
                inputs: Vec::new(),
            },
        ],
    );
    let mut ir = method(3);
    ir.blocks[B0].terminator = Terminator::Switch {
        value: ValueId::from_index(0),
        cases: vec![(0, B1), (1, B1)],
        default: B2,
    };
    ir.blocks[B1].terminator = Terminator::Goto(B0);
    graph.connect(&ir, &blocks, definitions([1]), Rc::default());

    for node in [2, 3, 4] {
        let Op::Read { sources, .. } = &graph.nodes[node].op else {
            panic!()
        };
        assert_eq!(*sources, BTreeSet::from([0, 1]));
    }
    assert!(graph.nodes[2].guards.is_empty());
    assert!(graph.nodes[3].guards.is_empty());
    assert_eq!(graph.known_at(3, 3), None);
    assert!(graph.excludes_at(4, 4, 0));
    assert!(graph.excludes_at(4, 4, 1));
}

#[test]
fn integer_queries_share_diamond_results_and_reject_cycles() {
    let mut graph = graph([Op::Literal(Literal::Int(7))]);
    let mut previous = 0;
    for _ in 0..40 {
        let copy = graph.add(None, true, JvmType::Int, Op::Copy(previous));
        previous = graph.add(
            None,
            true,
            JvmType::Int,
            Op::Read {
                local: L0,
                sources: BTreeSet::from([previous, copy]),
            },
        );
    }
    assert_eq!(graph.integer(previous), Some(7));
    assert_eq!(graph.integer(previous), Some(7));

    let cycle = graph.nodes.len();
    graph.add(None, true, JvmType::Int, Op::Copy(cycle + 1));
    graph.add(
        None,
        true,
        JvmType::Int,
        Op::Read {
            local: L0,
            sources: BTreeSet::from([previous, cycle]),
        },
    );
    assert_eq!(graph.integer(cycle), None);
    assert_eq!(graph.integer(cycle + 1), None);
    assert_eq!(graph.integer(previous), Some(7));
}

#[test]
fn cyclic_key_queries_keep_their_own_recursion_root() {
    let graph = graph([
        Op::Read {
            local: L0,
            sources: BTreeSet::from([1]),
        },
        Op::Read {
            local: L1,
            sources: BTreeSet::from([0]),
        },
    ]);
    let first = Some(Key {
        root: KeyRoot::Local(L1, BTreeSet::from([0])),
        mask: None,
    });
    let second = Some(Key {
        root: KeyRoot::Local(L0, BTreeSet::from([1])),
        mask: None,
    });
    for _ in 0..3 {
        assert_eq!(graph.key(0), first);
        assert_eq!(graph.key(1), second);
    }
}

#[test]
fn key_queries_share_acyclic_diamond_results() {
    let mut graph = graph([Op::Parameter(0)]);
    let mut previous = 0;
    for _ in 0..40 {
        let copy = graph.add(None, true, JvmType::Int, Op::Copy(previous));
        previous = graph.add(
            None,
            true,
            JvmType::Int,
            Op::Read {
                local: L0,
                sources: BTreeSet::from([previous, copy]),
            },
        );
    }
    assert_eq!(
        graph.key(previous),
        Some(Key {
            root: KeyRoot::Value(0),
            mask: None
        })
    );
    assert_eq!(graph.key(previous - 1), graph.key(previous));
}

#[test]
fn cached_keys_match_uncached_queries_across_cyclic_graphs() {
    fn uncached(graph: &Graph, node: NodeId, visiting: &mut HashSet<NodeId>) -> Option<Key> {
        if !visiting.insert(node) {
            return None;
        }
        let result = match &graph.nodes[node].op {
            Op::Copy(value) => uncached(graph, *value, visiting),
            Op::Read { local, sources } => agreed(
                sources
                    .iter()
                    .map(|&source| uncached(graph, source, visiting)),
            )
            .or_else(|| {
                (!sources.is_empty()).then(|| Key {
                    root: KeyRoot::Local(*local, sources.clone()),
                    mask: None,
                })
            }),
            Op::Literal(_) | Op::Unknown => None,
            Op::Parameter(_) => Some(Key {
                root: KeyRoot::Value(node),
                mask: None,
            }),
            _ => unreachable!(),
        };
        visiting.remove(&node);
        result
    }
    let mut random = 7u32;
    for _ in 0..400 {
        let mut next = || {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            (random >> 16) as usize
        };
        let graph = graph((0..12).map(|_| match next() % 5 {
            0 => Op::Parameter(0),
            1 => Op::Unknown,
            2 => Op::Copy(next() % 12),
            _ => Op::Read {
                local: if next() % 2 == 0 { L0 } else { L1 },
                sources: BTreeSet::from([next() % 12, next() % 12]),
            },
        }));
        let start = next() % 12;
        for offset in 0..24 {
            let node = (start + offset) % 12;
            assert_eq!(
                graph.key(node),
                uncached(&graph, node, &mut HashSet::default())
            );
        }
    }
}
