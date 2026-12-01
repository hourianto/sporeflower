use super::*;
use crate::java::source::completion;

fn overridden(transfer: Source) -> Body {
    vec![Source::Try {
        body: vec![transfer],
        catches: Vec::new(),
        cleanup: Some(vec![Source::Return(None)]),
    }]
}

#[test]
fn an_overriding_cleanup_does_not_remove_lexical_transfer_ownership() {
    let body = overridden(Source::Break(None));
    assert!(!completion::breaks_loop(&body, &None));
    assert!(completion::targets_loop(&body, &None, false));
    let body = overridden(Source::Continue(None));
    assert!(completion::targets_loop(&body, &None, true));
    assert!(!completion::targets_loop(&body, &None, false));
}

#[test]
fn nested_loops_own_bare_transfers_but_not_outer_labels() {
    let label = Some("outer".to_owned());
    for continuing in [false, true] {
        let transfer = |target| {
            if continuing {
                Source::Continue(target)
            } else {
                Source::Break(target)
            }
        };
        let nested = |body| {
            vec![Source::Loop {
                label: None,
                header: LoopHeader::While(Expr::boolean(true)),
                body,
            }]
        };
        assert!(!completion::targets_loop(
            &nested(overridden(transfer(None))),
            &label,
            continuing
        ));
        assert!(completion::targets_loop(
            &nested(overridden(transfer(label.clone()))),
            &label,
            continuing
        ));
    }
}

#[test]
fn tail_continue_removal_keeps_finally_overrides_and_nested_targets() {
    let label = Some("outer".to_owned());
    let mut body = vec![Source::Try {
        body: vec![Source::Continue(label.clone())],
        catches: Vec::new(),
        cleanup: Some(vec![Source::Continue(label.clone())]),
    }];
    remove_tail_continues(&mut body, &label);
    let Source::Try { body, cleanup, .. } = &body[0] else {
        panic!()
    };
    assert!(body.is_empty());
    assert!(matches!(cleanup.as_deref(), Some([Source::Continue(_)])));

    let mut body = vec![Source::Loop {
        label: None,
        header: LoopHeader::While(Expr::boolean(true)),
        body: vec![Source::Continue(label.clone())],
    }];
    remove_tail_continues(&mut body, &label);
    let Source::Loop { body, .. } = &body[0] else {
        panic!()
    };
    assert!(matches!(body.as_slice(), [Source::Continue(_)]));
}

#[test]
fn loop_alternatives_keep_outer_continues_and_open_suffixes() {
    use super::super::bound::Simple;
    let work = || Source::Simple(Simple::Expression(Expr::atom("work").invoke(Vec::new())));
    let guard = |yes| Source::If {
        condition: Expr::boolean(true),
        yes,
        no: Vec::new(),
    };
    for (first_target, last_ends_iteration) in [(Some("outer".to_owned()), true), (None, false)] {
        let mut last = vec![work()];
        if last_ends_iteration {
            last.push(Source::Continue(None));
        }
        let mut body = vec![
            guard(vec![work(), Source::Continue(first_target.clone())]),
            guard(last),
            work(),
        ];
        group_loop_cases(&mut body, &None);
        assert_eq!(body.len(), 3);
        assert!(matches!(&body[0], Source::If { yes, .. }
            if matches!(yes.last(), Some(Source::Continue(target)) if *target == first_target)));
    }
}

#[test]
fn nested_loop_alternatives_share_only_an_explicit_common_exit() {
    use super::super::{
        Case,
        bound::{Selector, Simple},
    };
    let work = || Source::Simple(Simple::Expression(Expr::atom("work").invoke(Vec::new())));
    let guard = |yes| Source::If {
        condition: Expr::boolean(true),
        yes,
        no: Vec::new(),
    };
    let ladder = |fallback| {
        vec![
            guard(vec![work(), Source::Continue(None)]),
            guard(vec![work(), Source::Continue(None)]),
            fallback,
        ]
    };
    let mut cases = Vec::new();
    for (scoped, declaration, terminal) in [
        (false, false, Some(None)),
        (false, false, None),
        (false, false, Some(Some("outer".to_owned()))),
        (false, true, Some(None)),
        (true, true, Some(None)),
    ] {
        let mut body = ladder(if declaration {
            Source::Simple(Simple::Generated {
                type_name: "int".into(),
                value: Expr::atom("value"),
            })
        } else {
            work()
        });
        body.extend(terminal.map(Source::Continue));
        cases.push(Case {
            keys: Vec::new(),
            default: false,
            scoped,
            body,
        });
    }
    let mut body = vec![
        guard(vec![Source::Switch {
            label: None,
            value: Selector {
                value: Expr::atom("index"),
                keys: Default::default(),
            },
            cases,
        }]),
        Source::Loop {
            label: None,
            header: LoopHeader::While(Expr::boolean(true)),
            body: ladder(work()),
        },
    ];
    group_loop_cases(&mut body, &None);
    let Source::If { yes, .. } = &body[0] else {
        panic!()
    };
    let Source::Switch { cases, .. } = &yes[0] else {
        panic!()
    };
    for (case, expected) in cases.iter().zip([2, 3, 4, 4, 2]) {
        assert_eq!(case.body.len(), expected);
        if expected == 2 {
            assert!(matches!(case.body.last(), Some(Source::Continue(None))));
        }
    }
    let Source::Loop { body, .. } = &body[1] else {
        panic!()
    };
    assert_eq!(body.len(), 3);
}

#[test]
fn exhaustion_keeps_assignment_proof_for_a_value_selected_in_the_loop() {
    use crate::java::source::{bound, evaluation};
    use crate::java::syntax::Operator;
    for escaping in [false, true] {
        let index = LocalId::from_index(0);
        let selected = LocalId::from_index(1);
        let mut body = vec![
            Source::Loop {
                label: None,
                header: LoopHeader::While(Expr::binary(
                    Operator::Less,
                    Expr::local(index, "index", &JvmType::Int),
                    Expr::integer(5, JvmType::Int, "5"),
                )),
                body: vec![
                    Source::Simple(bound::Simple::Assign {
                        binding: bound::Binding {
                            local: selected,
                            name: "selected".into(),
                            ty: JvmType::Int,
                            type_name: "int".into(),
                            synthetic: false,
                            canonical_boolean: false,
                            storage: true,
                        },
                        value: bound::AssignmentValue::Value(Expr::local(
                            index,
                            "index",
                            &JvmType::Int,
                        )),
                        declaration: false,
                    }),
                    Source::Break(Some("found".into())),
                ],
            },
            Source::Return(Some(Expr::integer(-1, JvmType::Int, "-1"))),
        ];
        let mut effects = evaluation::Effects::default();
        evaluation::walk_body(&mut body, &mut effects);
        if escaping {
            // The surrounding continuation returns the body-selected value.
            // Java knows the labeled block can complete only after its store;
            // repeating the bound outside the loop loses that assignment proof.
            evaluation::walk_body(
                &mut [Source::Return(Some(Expr::local(
                    selected,
                    "selected",
                    &JvmType::Int,
                )))],
                &mut effects,
            );
        }
        let mut accesses = std::collections::BTreeMap::new();
        evaluation::add_counts(&mut accesses, effects.occurrences());
        assert_eq!(present_exhaustion(&mut body, "found", &accesses), !escaping);
    }
}
