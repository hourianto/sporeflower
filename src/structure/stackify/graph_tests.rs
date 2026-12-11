use super::*;
const B0: crate::index::BlockId = crate::index::BlockId::from_index(0);
const B1: crate::index::BlockId = crate::index::BlockId::from_index(1);
const B2: crate::index::BlockId = crate::index::BlockId::from_index(2);
const B3: crate::index::BlockId = crate::index::BlockId::from_index(3);
const B4: crate::index::BlockId = crate::index::BlockId::from_index(4);
const B5: crate::index::BlockId = crate::index::BlockId::from_index(5);
const B6: crate::index::BlockId = crate::index::BlockId::from_index(6);
const B7: crate::index::BlockId = crate::index::BlockId::from_index(7);
const B20: crate::index::BlockId = crate::index::BlockId::from_index(20);
const B21: crate::index::BlockId = crate::index::BlockId::from_index(21);
const B22: crate::index::BlockId = crate::index::BlockId::from_index(22);
use crate::structure::FlowBlock;

fn corridor() -> FlowGraph {
    use FlowEnd::*;
    FlowGraph {
        entry: B0,
        blocks: [
            Goto(B1),
            Branch {
                then_target: B2,
                else_target: B5,
            },
            Branch {
                then_target: B3,
                else_target: B4,
            },
            Goto(B5),
            Goto(B1),
            Goto(B6),
            Return,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, end)| FlowBlock {
            pc: id as u32,
            end,
            statements_empty: false,
            duplication_cost: None,
            is_loop_update: false,
            handlers: vec![],
            may_throw: false,
        })
        .collect(),
    }
}

#[test]
fn switch_fallthrough_keeps_internal_exits_to_the_shared_case_body() {
    let mut graph = corridor();
    graph.blocks[B0].end = FlowEnd::Switch {
        cases: vec![(0, B1), (1, B2)],
        default: B3,
    };
    let owner = 5;
    let case = |key, body| SwitchCase {
        keys: vec![key],
        default: false,
        body,
    };
    let exit = || Stmt::Break { target: owner };
    let mut switch = Stmt::Switch {
        region: owner,
        head: B0,
        cases: vec![
            case(
                0,
                vec![
                    Stmt::If {
                        condition: super::super::Predicate::Atom {
                            head: B1,
                            negated: false,
                        },
                        then_body: vec![exit()],
                        else_body: vec![],
                    },
                    Stmt::Basic(B1),
                    exit(),
                ],
            ),
            case(1, vec![exit()]),
            SwitchCase {
                keys: vec![],
                default: true,
                body: vec![Stmt::Return(B3)],
            },
        ],
    };
    let mut join = vec![Stmt::Basic(B2)];
    assert!(!attach_case_entry(&mut switch, &graph, B2, 7, &mut join));
    let Stmt::Switch { cases, .. } = &mut switch else {
        unreachable!()
    };
    cases[0].body.remove(0);
    assert!(attach_case_entry(&mut switch, &graph, B2, 7, &mut join));
    let Stmt::Switch { cases, .. } = &switch else {
        unreachable!()
    };
    assert!(matches!(cases[0].body.as_slice(), [Stmt::Basic(B1)]));
    assert!(
        matches!(cases[1].body.as_slice(), [Stmt::Basic(B2), Stmt::Break { target }] if *target == owner)
    );
}

#[test]
fn loops_own_the_success_work_before_their_shared_follow() {
    let graph = corridor();
    let analysis = Analysis::new(&graph);
    let index = analysis.loop_at[B1].unwrap();
    assert_eq!(analysis.loops[index].exits, [B5]);
    assert!(analysis.loops[index].contains(B3));
    let tree = stackify(&graph, &analysis).unwrap();
    let body = crate::structure::tree::walk(&tree)
        .find_map(|statement| match statement {
            Stmt::Loop {
                header: B1, body, ..
            } => Some(body),
            _ => None,
        })
        .unwrap();
    assert!(
        crate::structure::tree::walk(body).any(|statement| matches!(statement, Stmt::Basic(B3)))
    );
    assert!(
        !crate::structure::tree::walk(body).any(|statement| matches!(statement, Stmt::Basic(B5)))
    );
}

#[test]
fn a_following_search_does_not_detach_the_first_searchs_success_work() {
    const B8: BlockId = BlockId::from_index(8);
    const B9: BlockId = BlockId::from_index(9);
    const B10: BlockId = BlockId::from_index(10);
    use FlowEnd::*;
    let graph = FlowGraph {
        entry: B0,
        blocks: [
            Goto(B1),
            Branch {
                then_target: B2,
                else_target: B5,
            },
            Branch {
                then_target: B3,
                else_target: B4,
            },
            Goto(B10),
            Goto(B1),
            Goto(B6),
            Branch {
                then_target: B7,
                else_target: B10,
            },
            Branch {
                then_target: B8,
                else_target: B9,
            },
            Goto(B10),
            Goto(B6),
            Return,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, end)| FlowBlock {
            pc: id as u32,
            end,
            statements_empty: false,
            duplication_cost: None,
            is_loop_update: id == 4 || id == 9,
            handlers: vec![],
            may_throw: false,
        })
        .collect(),
    };
    let analysis = Analysis::new(&graph);
    let first = &analysis.loops[analysis.loop_at[B1].unwrap()];
    assert!(first.contains(B3));
    assert!(!first.contains(B5));
    assert!(!first.contains(B6));
    assert_eq!(first.exits, [B5, B10]);
    let tree = crate::structure::stackify::stackify(&graph, &analysis).unwrap();
    let body = crate::structure::tree::walk(&tree)
        .find_map(|statement| match statement {
            Stmt::Loop {
                header: B1, body, ..
            } => Some(body),
            _ => None,
        })
        .unwrap();
    assert!(
        crate::structure::tree::walk(body).any(|statement| matches!(statement, Stmt::Basic(B3)))
    );
    assert!(
        !crate::structure::tree::walk(body)
            .any(|statement| matches!(statement, Stmt::Basic(B5) | Stmt::Basic(B10)))
    );
}

#[test]
fn inner_guard_completion_stays_outside_when_mismatch_continues_the_outer_loop() {
    const B8: BlockId = BlockId::from_index(8);
    use FlowEnd::*;
    let graph = FlowGraph {
        entry: B0,
        blocks: [
            Goto(B1),
            Branch {
                then_target: B2,
                else_target: B8,
            },
            Goto(B3),
            Branch {
                then_target: B4,
                else_target: B6,
            },
            Branch {
                then_target: B5,
                else_target: B7,
            },
            Goto(B3),
            Goto(B7),
            Goto(B1),
            Return,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, end)| FlowBlock {
            pc: id as u32,
            end,
            statements_empty: false,
            duplication_cost: None,
            is_loop_update: id == 5 || id == 7,
            handlers: vec![],
            may_throw: false,
        })
        .collect(),
    };
    let analysis = Analysis::new(&graph);
    assert!(!analysis.loops[analysis.loop_at[B3].unwrap()].contains(B6));
    let tree = stackify(&graph, &analysis).unwrap();
    let body = crate::structure::tree::walk(&tree)
        .find_map(|statement| match statement {
            Stmt::Loop {
                header: B3, body, ..
            } => Some(body),
            _ => None,
        })
        .unwrap();
    assert!(
        !crate::structure::tree::walk(body).any(|statement| matches!(statement, Stmt::Basic(B6)))
    );
}

#[test]
fn nested_search_owns_its_success_return_with_backward_loop_tests() {
    use FlowEnd::*;
    let input = graph(vec![
        Goto(B6),
        Goto(B4),
        Branch {
            then_target: B3,
            else_target: B4,
        },
        Return,
        Branch {
            then_target: B2,
            else_target: B5,
        },
        Goto(B6),
        Branch {
            then_target: B1,
            else_target: B7,
        },
        Return,
    ]);
    let analysis = Analysis::new(&input);
    let inner = analysis.loop_at[B4].unwrap();
    let outer = analysis.loop_at[B6].unwrap();
    assert_eq!(analysis.loops[inner].parent, Some(outer));
    assert!(analysis.loops[inner].contains(B3));
    assert!(!analysis.loops[inner].contains(B5));
    assert!(stackify(&input, &analysis).is_ok());
}

#[test]
fn optional_arm_follow_excludes_owned_abrupt_exits() {
    use FlowEnd::*;
    let mut graph = FlowGraph {
        entry: B0,
        blocks: [
            Goto(B1),
            Branch {
                then_target: B2,
                else_target: B7,
            },
            Branch {
                then_target: B3,
                else_target: B5,
            },
            Branch {
                then_target: B4,
                else_target: B6,
            },
            Goto(B5),
            Goto(B6),
            Goto(B1),
            Return,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, end)| FlowBlock {
            pc: id as u32,
            end,
            statements_empty: false,
            duplication_cost: None,
            is_loop_update: id == 6,
            handlers: vec![],
            may_throw: false,
        })
        .collect(),
    };
    assert!(stackify(&graph, &Analysis::new(&graph)).is_ok());

    // B4 also enters through an independent arm, so B3 cannot claim it while
    // treating B5 as its optional-arm follow.
    graph.blocks[B2].end = Branch {
        then_target: B3,
        else_target: B4,
    };
    graph.blocks[B3].end = Branch {
        then_target: B4,
        else_target: B5,
    };
    let analysis = Analysis::new(&graph);
    // The enclosing closed region can still retain B4 once in lexical form.
    assert!(stackify(&graph, &analysis).is_ok());
}

fn graph(ends: Vec<FlowEnd>) -> FlowGraph {
    FlowGraph {
        entry: B0,
        blocks: ends
            .into_iter()
            .enumerate()
            .map(|(id, end)| FlowBlock {
                pc: id as u32,
                end,
                statements_empty: false,
                duplication_cost: None,
                is_loop_update: false,
                handlers: vec![],
                may_throw: false,
            })
            .collect(),
    }
}

#[test]
fn optional_join_copies_are_confined_to_the_outer_lexical_graph() {
    use crate::structure::{structure_graph_with_budget, tree::walk};
    use FlowEnd::*;

    let branch = |then_target, else_target| Branch {
        then_target,
        else_target,
    };
    let mut input = graph(vec![
        branch(B1, B2),
        branch(B3, B4),
        branch(B3, B4),
        Goto(B4),
        Return,
        branch(B6, B7),
        Goto(B7),
        branch(B6, B0),
        Return, // catch handler
    ]);
    input.blocks[B3].duplication_cost = Some(2);
    let copies = |graph: &FlowGraph| {
        let result = structure_graph_with_budget(
            graph,
            &Default::default(),
            JoinBudget {
                remaining: 512,
                source_cost: &|_, _| Some(Default::default()),
            },
        )
        .unwrap();
        assert_eq!(result.statistics.dispatch_regions, 0);
        walk(&result.body)
            .filter(|s| matches!(s, Stmt::Basic(B3)))
            .count()
    };
    assert_eq!(copies(&input), 2);

    let handler = input.blocks.ids().last().unwrap();
    // An independent try before the join does not own the shared leaf.
    // The installed region is opaque, even if its original entry was cheap.
    let mut prefixed = input.clone();
    prefixed.blocks[B0].may_throw = true;
    let prefix = prefixed.blocks.push(prefixed.blocks[B3].clone());
    prefixed.entry = prefix;
    prefixed.blocks[prefix].end = Goto(B0);
    prefixed.blocks[prefix].may_throw = true;
    prefixed.blocks[prefix]
        .handlers
        .push(crate::cfg::HandlerEdge {
            target: handler,
            catch_type: Some("java/lang/Exception".into()),
            table_index: 0,
        });
    for catch_end in [Goto(B0), Return] {
        prefixed.blocks[handler].end = catch_end;
        assert_eq!(copies(&prefixed), 2);
        let plan = structure_graph_with_budget(
            &prefixed,
            &Default::default(),
            JoinBudget {
                remaining: 512,
                source_cost: &|_, _| Some(Default::default()),
            },
        )
        .unwrap();
        assert_eq!(
            walk(&plan.body)
                .filter(|s| matches!(s, Stmt::Basic(b) if *b == prefix))
                .count(),
            1
        );
        assert_eq!(
            walk(&plan.body)
                .filter(|s| matches!(s, Stmt::Try { .. }))
                .count(),
            1
        );
    }

    // Extending an inert table across a pure join does not change its layout.
    input.blocks[B3].handlers = prefixed.blocks[prefix].handlers.clone();
    assert_eq!(copies(&input), 2);
    input.blocks[B3].handlers.clear();

    let mut protected = input.clone();
    for block in protected.blocks.iter_mut().take(5) {
        block.may_throw = true;
        block.handlers.push(crate::cfg::HandlerEdge {
            target: handler,
            catch_type: None,
            table_index: 0,
        });
    }
    assert_eq!(copies(&protected), 1);

    // Reach the same join after a loop with two entries.
    input.blocks[B6].duplication_cost = Some(2);
    input.entry = B5;
    assert_eq!(copies(&input), 1);
}

#[test]
fn lexical_padding_leaves_decisions_and_loop_layout_invariant() {
    use crate::structure::structure_graph;
    use FlowEnd::*;

    let branch = |then_target, else_target| Branch {
        then_target,
        else_target,
    };
    for ends in [
        vec![branch(B1, B4), Goto(B2), branch(B3, B4), Return, Return],
        vec![
            Goto(B1),
            branch(B2, B5),
            Switch {
                cases: vec![(1, B3)],
                default: B4,
            },
            Goto(B1),
            Goto(B5),
            Return,
        ],
    ] {
        let mut input = graph(ends);
        let handler = input.blocks.push(input.blocks[B0].clone());
        input.blocks[handler].end = Return;
        for block in &mut input.blocks {
            block.statements_empty = true;
        }
        let expected = structure_graph(&input).unwrap().body;
        // Each mask describes the same normal graph. Only the compiler's
        // decision to cover a harmless instruction with a core catch differs.
        for mask in 1..1 << handler.index() {
            for (id, block) in input.blocks.iter_enumerated_mut() {
                block.handlers.clear();
                if mask & (1 << id.index()) != 0 {
                    block.handlers.push(crate::cfg::HandlerEdge {
                        target: handler,
                        catch_type: Some("java/lang/Exception".into()),
                        table_index: 0,
                    });
                }
            }
            let actual = structure_graph(&input).unwrap().body;
            assert_eq!(
                format!("{actual:?}"),
                format!("{expected:?}"),
                "coverage {mask:b}"
            );
        }
    }
}

#[test]
fn conditional_case_entry_emits_the_next_case_body_once() {
    use FlowEnd::*;
    let graph = graph(vec![
        Switch {
            cases: vec![(0, B1), (1, B3)],
            default: B6,
        },
        Branch {
            then_target: B3,
            else_target: B2,
        },
        Goto(B5),
        Branch {
            then_target: B4,
            else_target: B5,
        },
        Goto(B5),
        Return,
        Return,
    ]);
    let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
    assert!(
        crate::structure::tree::walk(&body)
            .any(|statement| matches!(statement, Stmt::Switch { .. }))
    );
    assert_eq!(
        crate::structure::tree::walk(&body)
            .filter(|s| matches!(s, Stmt::Basic(B3)))
            .count(),
        1
    );
}

#[test]
fn opaque_region_exits_bind_to_the_enclosing_loop() {
    use FlowEnd::*;
    let graph = graph(vec![
        Goto(B1),
        Branch {
            then_target: B2,
            else_target: B4,
        },
        Multi(vec![(B20, B1), (B21, B3), (B22, B4)]),
        Goto(B1),
        Return,
    ]);
    let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
    assert_eq!(crate::structure::statistics(&body).labeled_regions, 0);
    let Stmt::Loop { body, region, .. } = &body[1] else {
        panic!("{body:#?}")
    };
    let exits = crate::structure::tree::walk(body)
        .find_map(|statement| match statement {
            Stmt::BoundRegion { exits, .. } => Some(exits),
            _ => None,
        })
        .unwrap();
    assert!(matches!(
        exits[0].1.as_slice(),
        [Stmt::Continue { header: B1 }]
    ));
    assert!(exits[1].1.is_empty());
    assert!(matches!(exits[2].1.as_slice(), [Stmt::Break { target }] if target == region));
}

#[test]
fn opaque_region_fallback_does_not_spill_the_enclosing_switch_cases() {
    use FlowEnd::*;
    let graph = graph(vec![
        Switch {
            cases: vec![(0, B1)],
            default: B5,
        },
        Multi(vec![(B20, B2), (B21, B3)]),
        Goto(B4),
        Goto(B4),
        Goto(B6),
        Goto(B6),
        Return,
    ]);
    let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
    let Stmt::Switch { cases, .. } = &body[1] else {
        panic!("{body:#?}")
    };
    assert!(
        cases[0]
            .body
            .iter()
            .any(|statement| matches!(statement, Stmt::Basic(B4)))
    );
    assert!(
        cases[1]
            .body
            .iter()
            .any(|statement| matches!(statement, Stmt::Basic(B5)))
    );
    assert!(matches!(
        body.as_slice(),
        [
            Stmt::Basic(B0),
            Stmt::Switch { .. },
            Stmt::Basic(B6),
            Stmt::Return(B6)
        ]
    ));
}

#[test]
fn terminal_switch_arms_share_their_return_suffix_once() {
    use FlowEnd::*;
    let mut graph = graph(vec![
        Switch {
            cases: vec![(0, B1), (1, B2)],
            default: B3,
        },
        Multi(vec![(B20, B4), (B21, B5)]),
        Goto(B4),
        Goto(B5),
        Return,
        Return,
    ]);
    graph.blocks[B4].duplication_cost = Some(4);
    graph.blocks[B5].duplication_cost = Some(4);
    let analysis = Analysis::new(&graph);
    let body = stackify(&graph, &analysis).unwrap();
    let cases = crate::structure::tree::walk(&body)
        .find_map(|statement| match statement {
            Stmt::Switch { cases, .. } => Some(cases),
            _ => None,
        })
        .unwrap();
    assert_eq!(cases.len(), 3);

    assert_eq!(
        crate::structure::tree::walk(&body)
            .filter(|statement| matches!(statement, Stmt::Basic(B4)))
            .count(),
        1
    );
}

#[test]
fn interleaved_branch_pcs_keep_unique_arms_inline() {
    use FlowEnd::*;
    let graph = graph(vec![
        Branch {
            then_target: B1,
            else_target: B2,
        },
        Goto(B3),
        Goto(B4),
        Goto(B5),
        Goto(B5),
        Return,
    ]);
    let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
    assert_eq!(crate::structure::statistics(&body).labeled_regions, 0);
    let Stmt::If {
        then_body,
        else_body,
        ..
    } = &body[1]
    else {
        panic!("{body:#?}")
    };
    assert!(matches!(
        then_body.as_slice(),
        [Stmt::Basic(B1), Stmt::Basic(B3)]
    ));
    assert!(matches!(
        else_body.as_slice(),
        [Stmt::Basic(B2), Stmt::Basic(B4)]
    ));
    assert!(matches!(&body[2..], [Stmt::Basic(B5), Stmt::Return(B5)]));
}

#[test]
fn switch_driven_loops_own_their_independent_terminal_arms() {
    use FlowEnd::*;
    let graph = graph(vec![
        Switch {
            cases: vec![(1, B1), (2, B2), (3, B3)],
            default: B4,
        },
        Return,
        Throw,
        Goto(B0),
        Return,
    ]);
    let analysis = Analysis::new(&graph);
    let body = stackify(&graph, &analysis).unwrap();
    assert_eq!(crate::structure::statistics(&body).labeled_regions, 0);
    let [Stmt::Loop { body, .. }] = body.as_slice() else {
        panic!("{body:#?}")
    };
    for terminal in [B1, B2, B4] {
        assert_eq!(
            crate::structure::tree::walk(body)
                .filter(|statement| matches!(statement, Stmt::Basic(block) if *block == terminal))
                .count(),
            1
        );
    }
}

#[test]
fn coincident_branch_targets_have_one_lexical_owner() {
    let count = 40;
    let mut ends: Vec<_> = (0..count)
        .map(|index| FlowEnd::Branch {
            then_target: BlockId::from_index(index + 1),
            else_target: BlockId::from_index(index + 1),
        })
        .collect();
    ends.push(FlowEnd::Return);
    let graph = graph(ends);
    let body = stackify(&graph, &Analysis::new(&graph)).unwrap();
    for block in graph.blocks.ids() {
        assert_eq!(
            crate::structure::tree::walk(&body)
                .filter(|statement| matches!(statement, Stmt::Basic(value) if *value == block))
                .count(),
            1
        );
    }
}

#[test]
fn an_opaque_loop_exit_does_not_evict_independent_terminal_arms() {
    use FlowEnd::*;
    let graph = graph(vec![
        Switch {
            cases: vec![(1, B1), (2, B2)],
            default: B4,
        },
        Return,
        Multi(vec![(B20, B3)]),
        Return,
        Goto(B0),
    ]);
    let analysis = Analysis::new(&graph);
    let loop_region = &analysis.loops[analysis.loop_at[B0].unwrap()];
    assert!(loop_region.contains(B1));
    assert!(!loop_region.contains(B2));
    assert!(!loop_region.contains(B3));
    let body = stackify(&graph, &analysis).unwrap();
    let nested = crate::structure::tree::walk(&body)
        .find_map(|statement| match statement {
            Stmt::Loop { body, .. } => Some(body),
            _ => None,
        })
        .unwrap();
    assert!(
        crate::structure::tree::walk(nested).any(|statement| matches!(statement, Stmt::Basic(B1)))
    );
}

#[test]
fn terminal_exit_corridors_adopt_complete_nested_loops() {
    use FlowEnd::*;
    let mut input = graph(vec![
        Goto(B1),
        Branch {
            then_target: B2,
            else_target: B7,
        },
        Branch {
            then_target: B4,
            else_target: B3,
        },
        Goto(B1),
        Branch {
            then_target: B5,
            else_target: B6,
        },
        Goto(B4),
        Return,
        Return,
    ]);
    let analysis = Analysis::new(&input);
    let outer = analysis.loop_at[B1].unwrap();
    let child = analysis.loop_at[B4].unwrap();
    assert_eq!(analysis.loops[child].parent, Some(outer));
    assert!(
        [B4, B5, B6]
            .iter()
            .all(|&block| analysis.loops[outer].contains(block))
    );
    assert!(stackify(&input, &analysis).is_ok());

    // An opaque member prevents adopting the cyclic region as a fragment.
    input.blocks[B5].end = Multi(vec![(B20, B4)]);
    let analysis = Analysis::new(&input);
    assert_eq!(analysis.loops[analysis.loop_at[B4].unwrap()].parent, None);
    assert!(!analysis.loops[analysis.loop_at[B1].unwrap()].contains(B4));
    assert!(stackify(&input, &analysis).is_ok());

    // An independently entered loop keeps its original lexical owner.
    input.blocks[B5].end = Goto(B4);
    input.blocks[B0].end = Branch {
        then_target: B1,
        else_target: B4,
    };
    let analysis = Analysis::new(&input);
    assert_eq!(analysis.loops[analysis.loop_at[B4].unwrap()].parent, None);
    assert!(stackify(&input, &analysis).is_ok());
}

#[test]
fn join_duplication_charges_every_extra_copy_of_the_shared_work() {
    use FlowEnd::*;

    // One switch arm bypasses the shared work on its way to the same suffix.
    // The other arms can either jump to the work or each own a copy.
    for (arms, cost, may_throw, budget, expected) in [
        (2, 24, true, 512, 2),
        (2, 25, true, 512, 1),
        (5, 6, false, 512, 5),
        (5, 7, false, 512, 1),
        (5, 6, false, 23, 1),
        (52, 0, false, 512, 52),
        (52, 1, true, 512, 1),
    ] {
        let leaf = BlockId::from_index(arms + 1);
        let suffix = BlockId::from_index(arms + 2);
        let mut blocks = vec![Switch {
            cases: (1..=arms)
                .map(|n| (n as i32, BlockId::from_index(n)))
                .collect(),
            default: suffix,
        }];
        blocks.extend((0..arms).map(|_| Goto(leaf)));
        blocks.extend([Goto(suffix), Return]);
        let mut input = graph(blocks);
        input.blocks[leaf].duplication_cost = Some(cost);
        input.blocks[leaf].statements_empty = cost == 0;
        input.blocks[leaf].may_throw = may_throw;
        let body = stackify_with_budget(
            &input,
            &Analysis::new(&input),
            JoinBudget {
                remaining: budget,
                source_cost: &|_, _| Some(Default::default()),
            },
        )
        .unwrap();
        let copies = crate::structure::tree::walk(&body)
            .filter(|s| matches!(s, Stmt::Basic(block) if *block == leaf))
            .count();
        assert_eq!(
            copies, expected,
            "{arms} arms, cost {cost}, budget {budget}"
        );
    }
}
