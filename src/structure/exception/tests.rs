const B0: crate::index::BlockId = crate::index::BlockId::from_index(0);
const B1: crate::index::BlockId = crate::index::BlockId::from_index(1);
const B2: crate::index::BlockId = crate::index::BlockId::from_index(2);
const B3: crate::index::BlockId = crate::index::BlockId::from_index(3);
const B4: crate::index::BlockId = crate::index::BlockId::from_index(4);
const B5: crate::index::BlockId = crate::index::BlockId::from_index(5);
use super::*;

fn shared_catches(prefix: bool, count: usize) -> FlowGraph {
    let join = count;
    let caught = count + 1;
    let outer = count + 2;
    let entry = count + 3;
    let throw = if prefix { count + 4 } else { caught };
    let catches = vec![
        HandlerEdge {
            target: BlockId::from_index(caught),
            catch_type: Some("java/lang/Exception".into()),
            table_index: 0,
        },
        HandlerEdge {
            target: BlockId::from_index(outer),
            catch_type: None,
            table_index: 1,
        },
    ];
    let block = |id, end, handlers, may_throw| FlowBlock {
        pc: id as u32,
        end,
        handlers,
        may_throw,
        statements_empty: false,
        duplication_cost: None,
        is_loop_update: false,
    };
    let mut blocks: Vec<_> = (0..count)
        .map(|id| {
            block(
                id,
                FlowEnd::Goto(BlockId::from_index(join)),
                catches.clone(),
                true,
            )
        })
        .collect();
    blocks.push(block(join, FlowEnd::Return, vec![], false));
    let outer_coverage = vec![HandlerEdge {
        target: BlockId::from_index(outer),
        catch_type: None,
        table_index: 2,
    }];
    blocks.push(if prefix {
        block(
            caught,
            FlowEnd::Goto(BlockId::from_index(throw)),
            vec![],
            false,
        )
    } else {
        block(caught, FlowEnd::Throw, outer_coverage.clone(), true)
    });
    blocks.push(block(outer, FlowEnd::Throw, vec![], true));
    blocks.push(block(
        entry,
        FlowEnd::Switch {
            cases: (0..count - 1)
                .map(|id| (id as i32, BlockId::from_index(id)))
                .collect(),
            default: BlockId::from_index(count - 1),
        },
        catches,
        true,
    ));
    if prefix {
        blocks.push(block(throw, FlowEnd::Throw, outer_coverage, true));
    }
    FlowGraph {
        entry: BlockId::from_index(entry),
        blocks: blocks.into(),
    }
}

#[test]
fn harmless_catch_prefixes_do_not_change_shared_handler_nesting() {
    let mut statistics = Vec::new();
    for prefix in [false, true] {
        let graph = shared_catches(prefix, 12);
        let live: IdVec<BlockId, _> = vec![true; graph.blocks.len()].into();
        let ownership = region_ownership(&graph, &live);
        assert_eq!(
            catch_outer_coverage(
                &graph,
                &ownership,
                &graph.blocks[B0].handlers,
                &mut |_, _, _| false
            ),
            1
        );
        let region = candidate(&graph, &live, &ownership, B0, 0).unwrap();
        assert!(
            region.outer.is_empty(),
            "shared catch must retain its own coverage"
        );
        assert!(region.shared_catches);
        // Installing one fragment makes its catch entries normal logical
        // continuations. That must not make the remaining catches exclusive.
        let mut after = graph.clone();
        crate::structure::installation::install(
            &mut after,
            &mut BTreeMap::new(),
            crate::structure::installation::Region {
                entry: B0,
                nodes: region.nodes,
                outer: region.outer,
                end: region.end,
                body: crate::structure::installation::Body::Unexpanded(region.body),
                may_throw: true,
            },
            None,
        );
        let ownership = region_ownership(&after, &live);
        let next = candidate(&after, &live, &ownership, B1, 0).unwrap();
        assert!(next.shared_catches);
        assert!(next.outer.is_empty());
        let body = recover(&graph).unwrap();
        let stats = crate::structure::statistics(&body);
        assert_eq!(stats.dispatch_regions, 0);
        statistics.push(stats.labeled_regions);
    }
    assert_eq!(statistics[0], statistics[1]);
}

#[test]
fn an_empty_catch_can_rejoin_its_enclosing_loop_before_an_unprotected_exit() {
    // The empty B2 catch and normal flow meet at B1. A loop there can retry
    // protected work, but a straight exit leads only to the unprotected tail.
    let mut graph = shared_catches(false, 1);
    graph.blocks[B2].end = FlowEnd::Goto(B1);
    graph.blocks[B2].may_throw = false;
    let tail = graph.blocks.push(graph.blocks[B1].clone());
    graph.blocks[tail].may_throw = true;
    let retry = graph.blocks.push(graph.blocks[B1].clone());
    graph.blocks[retry].end = FlowEnd::Goto(B0);
    graph.blocks[retry].may_throw = true;
    graph.blocks[retry].handlers = graph.blocks[B2].handlers.clone();
    for (outer_layers, loops, expected) in [(0, true, 1), (1, false, 0), (1, true, 1)] {
        graph.entry = if loops { B1 } else { B0 };
        graph.blocks[B1].end = if loops {
            FlowEnd::Branch {
                then_target: retry,
                else_target: tail,
            }
        } else {
            FlowEnd::Goto(tail)
        };
        graph.blocks[B1].handlers = graph.blocks[B2].handlers[..outer_layers].to_vec();
        let live = reachability_with_handlers(&graph);
        let ownership = region_ownership(&graph, &live);
        assert_eq!(
            catch_outer_coverage(
                &graph,
                &ownership,
                &graph.blocks[B0].handlers,
                &mut |_, _, _| false
            ),
            expected
        );
    }
}

#[test]
fn retry_scope_follows_all_throwing_routes_across_sparse_connectors() {
    // The switch can retry the protected B0 on either arm or leave the loop.
    // Neither retry arm dominates B0. Omitting exception-table entries on the
    // switch, the catch binding, or its goto changes no observable operation.
    let mut graph = shared_catches(false, 1);
    graph.entry = B1;
    let outer = graph.blocks[B2].handlers.clone();
    let catch_join = graph.blocks.push(graph.blocks[B1].clone());
    let retry_a = graph.blocks.push(graph.blocks[B1].clone());
    let retry_b = graph.blocks.push(graph.blocks[B1].clone());
    let exit = graph.blocks.push(graph.blocks[B1].clone());
    graph.blocks[B1].end = FlowEnd::Switch {
        cases: vec![(0, retry_a), (1, retry_b)],
        default: exit,
    };
    graph.blocks[B2].end = FlowEnd::Goto(catch_join);
    graph.blocks[catch_join].end = FlowEnd::Goto(B1);
    graph.blocks[retry_a].end = FlowEnd::Goto(B0);
    graph.blocks[retry_b].end = FlowEnd::Goto(B0);
    graph.blocks[exit].may_throw = true;

    for covered_retry_arms in 0..4 {
        for (bit, arm) in [retry_a, retry_b].into_iter().enumerate() {
            graph.blocks[arm].may_throw = true;
            graph.blocks[arm].handlers = outer[..(covered_retry_arms >> bit & 1)].to_vec();
        }
        for pure_coverage in 0..8 {
            for (bit, node) in [B1, B2, catch_join].into_iter().enumerate() {
                graph.blocks[node].handlers = outer[..(pure_coverage >> bit & 1)].to_vec();
            }
            for catch_can_throw in [false, true] {
                graph.blocks[B2].may_throw = catch_can_throw;
                let live = reachability_with_handlers(&graph);
                let ownership = region_ownership(&graph, &live);
                let expected = if catch_can_throw {
                    graph.blocks[B2].handlers.len()
                } else {
                    usize::from(covered_retry_arms == 3)
                };
                assert_eq!(
                    catch_outer_coverage(
                        &graph,
                        &ownership,
                        &graph.blocks[B0].handlers,
                        &mut |_, _, _| false
                    ),
                    expected,
                    "retry arms {covered_retry_arms}, pure coverage {pure_coverage}, throwing catch {catch_can_throw}"
                );
                let tree = recover(&graph).unwrap();
                let catches = |statement: &Stmt, handler| matches!(statement, Stmt::Try { catches, .. } if catches.iter().any(|c| c.handler == handler));
                let nested = crate::structure::tree::walk(&tree).any(|outer| {
                    matches!(outer, Stmt::Try { body, .. } if catches(outer, B3)
                        && crate::structure::tree::walk(body).any(|inner| catches(inner, B2)))
                });
                assert_eq!(nested, expected == 1, "{tree:#?}");
                assert_eq!(
                    crate::structure::statistics(&tree).dispatch_regions,
                    0,
                    "{tree:#?}"
                );
                assert_eq!(
                    crate::structure::tree::walk(&tree)
                        .filter(|stmt| catches(stmt, B2))
                        .count(),
                    1,
                    "{tree:#?}"
                );
            }
        }
    }
}

#[test]
fn successive_loops_after_an_inner_catch_share_one_enclosing_handler() {
    // B4 starts the outer try, B0 is an independently caught loop, and B1
    // starts a second loop inside the same outer try. Its exit can throw
    // outside that try. The second loop never retries the first one.
    let mut graph = shared_catches(false, 1);
    let outer = graph.blocks[B2].handlers.clone();
    graph.entry = B4;
    graph.blocks[B4].end = FlowEnd::Goto(B0);
    graph.blocks[B4].handlers = outer.clone();
    graph.blocks[B0].end = FlowEnd::Branch {
        then_target: B0,
        else_target: B1,
    };
    graph.blocks[B2].end = FlowEnd::Goto(B1);
    graph.blocks[B2].may_throw = false;
    let arm = graph.blocks.push(graph.blocks[B4].clone());
    graph.blocks[arm].end = FlowEnd::Goto(B1);
    let exit = graph.blocks.push(graph.blocks[B3].clone());
    graph.blocks[B1].end = FlowEnd::Branch {
        then_target: arm,
        else_target: exit,
    };
    for coverage in 0..4 {
        for (bit, node) in [B1, B2].into_iter().enumerate() {
            graph.blocks[node].handlers = outer[..(coverage >> bit & 1)].to_vec();
        }
        let body = recover(&graph).unwrap();
        let catches = |tree: &[Stmt], handler| {
            crate::structure::tree::walk(tree)
            .filter(|s| matches!(s, Stmt::Try { catches, .. } if catches.iter().any(|c| c.handler == handler)))
            .count()
        };
        assert_eq!(catches(&body, B3), 1, "{body:#?}");
        let inside = crate::structure::tree::walk(&body)
            .find_map(|s| match s {
                Stmt::Try { catches, body } if catches.iter().any(|c| c.handler == B3) => {
                    Some(body)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(catches(inside, B2), 1, "{body:#?}");
    }
}

#[test]
fn an_exclusively_owned_inner_catch_retains_its_outer_scope() {
    for prefix in [false, true] {
        let mut graph = shared_catches(prefix, 1);
        graph.entry = B0;
        graph.blocks[B4].end = FlowEnd::Unreachable;
        graph.blocks[B4].handlers.clear();
        let live: IdVec<BlockId, _> = graph.blocks.ids().map(|id| id != B4).collect();
        let ownership = region_ownership(&graph, &live);
        let region = candidate(&graph, &live, &ownership, B0, 0).unwrap();
        assert_eq!(region.outer.len(), 1);
        assert!(!region.shared_catches);
        assert_eq!(
            crate::structure::statistics(&recover(&graph).unwrap()).dispatch_regions,
            0
        );
    }
}

#[test]
fn nested_exception_edges_cannot_use_a_sibling_as_a_normal_exit() {
    // B0 can dispatch to either B2 or B3. Only the tail of B2's catch
    // dispatches to B3, so B3 cannot simply enclose that whole catch.
    let mut graph = shared_catches(true, 1);
    graph.entry = B0;
    graph.blocks[B2].may_throw = true;
    let body = recover(&graph).unwrap();
    let uses = crate::structure::tree::walk(&body)
        .filter(|stmt| matches!(stmt, Stmt::Basic(block) if *block == B3))
        .count();
    assert_eq!(uses, 1, "{body:#?}");
    assert_eq!(crate::structure::statistics(&body).dispatch_regions, 0);
}

#[test]
fn a_synthetic_dominating_header_precedes_its_numbered_fragments() {
    let handler = HandlerEdge {
        target: B4,
        catch_type: Some("java/io/IOException".into()),
        table_index: 0,
    };
    let original = FlowGraph {
        entry: B0,
        blocks: [
            FlowEnd::Branch {
                then_target: B1,
                else_target: B2,
            },
            FlowEnd::Goto(B3),
            FlowEnd::Goto(B3),
            FlowEnd::Return,
            FlowEnd::Return,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, end)| FlowBlock {
            pc: id as u32,
            end,
            handlers: if id < 3 {
                vec![handler.clone()]
            } else {
                vec![]
            },
            may_throw: id == 1 || id == 2,
            statements_empty: id == 0,
            duplication_cost: None,
            is_loop_update: false,
        })
        .collect(),
    };
    for mapping in [[0, 1, 2, 3, 4], [4, 0, 1, 2, 3]] {
        let mapping: IdVec<BlockId, _> = mapping.into_iter().map(BlockId::from_index).collect();
        for preserve_header_coverage in [false, true] {
            let mut graph = original.clone();
            graph.entry = mapping[original.entry];
            for (id, block) in original.blocks.iter_enumerated() {
                let mut block = block.clone();
                block.end.map_destinations(|target| mapping[target]);
                for handler in &mut block.handlers {
                    handler.target = mapping[handler.target];
                }
                graph.blocks[mapping[id]] = block;
            }
            if !preserve_header_coverage {
                graph.blocks[graph.entry].handlers.clear();
            }
            let body = recover(&graph).unwrap();
            assert!(
                matches!(body.as_slice(), [Stmt::Try { catches, .. }] if catches.len() == 1),
                "{body:#?}"
            );
        }
    }
}

#[test]
fn shadowed_table_suffixes_still_prove_enclosing_catch_scopes() {
    for (inner_type, throwing_catch) in [
        (Some("java/lang/Exception"), true),
        (None, true),
        (Some("java/lang/Exception"), false),
        (None, false),
    ] {
        let outer = HandlerEdge {
            target: B5,
            catch_type: Some("java/lang/Exception".into()),
            table_index: 1,
        };
        let inner = HandlerEdge {
            target: B4,
            catch_type: inner_type.map(String::from),
            table_index: 0,
        };
        let graph = FlowGraph {
            entry: B0,
            blocks: [
                (FlowEnd::Goto(B1), vec![outer.clone()]),
                (FlowEnd::Goto(B2), vec![inner, outer.clone()]),
                (FlowEnd::Goto(B3), vec![outer.clone()]),
                (FlowEnd::Return, vec![]),
                (
                    FlowEnd::Goto(B2),
                    if throwing_catch { vec![outer] } else { vec![] },
                ),
                (FlowEnd::Return, vec![]),
            ]
            .into_iter()
            .enumerate()
            .map(|(id, (end, handlers))| FlowBlock {
                pc: id as u32,
                end,
                handlers,
                may_throw: !matches!(id, 3 | 5) && (id != 4 || throwing_catch),
                statements_empty: false,
                duplication_cost: None,
                is_loop_update: false,
            })
            .collect(),
        };
        let body = recover(&graph).unwrap();
        let catches: Vec<_> = crate::structure::tree::walk(&body)
            .filter_map(|statement| {
                if let Stmt::Try { catches, .. } = statement {
                    Some(catches)
                } else {
                    None
                }
            })
            .flatten()
            .map(|catch| catch.handler)
            .collect();
        assert_eq!(catches, [BlockId::from_index(5), B4], "{body:#?}");
        assert_eq!(crate::structure::statistics(&body).dispatch_regions, 0);
    }
}
