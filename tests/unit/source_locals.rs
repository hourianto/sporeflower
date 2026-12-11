use super::*;
use crate::{classfile::JvmType, index::test_ids::*, java::syntax::Operator};

fn place(body: &mut Body, declarations: Declarations) {
    super::place(body, declarations, true);
}

fn binding(local: LocalId) -> Binding {
    Binding {
        local,
        name: format!("v{local}"),
        ty: JvmType::Int,
        type_name: "int".into(),
        synthetic: true,
        canonical_boolean: false,
        storage: false,
    }
}
fn inputs() -> Declarations {
    [L0, L1]
        .into_iter()
        .map(|local| {
            Some(Declaration {
                binding: binding(local),
                initialize: false,
                entry: false,
            })
        })
        .collect()
}
fn value() -> Expr {
    Expr::integer(1, JvmType::Int, "1")
}
fn assign(local: LocalId, value: Expr) -> Statement {
    Statement::Simple(Simple::Assign {
        binding: binding(local),
        value: AssignmentValue::Value(value),
        declaration: false,
    })
}
fn returned(local: LocalId) -> Statement {
    Statement::Return(Some(binding(local).expression()))
}
fn condition(local: LocalId) -> Expr {
    Expr::binary(Operator::Less, binding(local).expression(), value())
}
fn declared(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Simple(Simple::Assign {
            declaration: true,
            ..
        })
    )
}
fn standalone(statement: &Statement, local: LocalId, initialized: bool) -> bool {
    matches!(statement, Statement::Simple(Simple::Declare { binding, initialize })
        if binding.local == local && *initialize == initialized)
}

#[test]
fn truth_consumers_propagate_through_short_circuit_tests_and_conditional_arms() {
    let a = Expr::local(L0, "a", &JvmType::Boolean);
    let b = Expr::local(L1, "b", &JvmType::Boolean);
    let c = Expr::local(L2, "c", &JvmType::Boolean);
    let choice = Expr::conditional(a, b, c.clone());
    let accesses = |mut value: Expr, test| {
        let mut reads = Vec::new();
        evaluation::expression_accesses(&mut value, test, |local, bits| reads.push((local, bits)));
        reads
    };
    assert_eq!(
        accesses(choice.clone(), false),
        [(L0, false), (L1, true), (L2, true)]
    );
    for and in [false, true] {
        assert_eq!(
            accesses(Expr::logical(and, vec![c.clone(), choice.clone()]), false),
            [(L2, false), (L0, false), (L1, false), (L2, false)]
        );
    }
    let mask = Expr::binary(Operator::And, choice, c);
    assert_eq!(
        accesses(mask, true),
        [(L0, false), (L1, true), (L2, true), (L2, true)]
    );
}

#[test]
fn lexical_scope_escape_and_source_occurrences_choose_one_binding() {
    let mut body = vec![
        Statement::Block {
            label: None,
            body: vec![assign(L0, value())],
        },
        returned(L0),
    ];
    place(&mut body, inputs());
    assert!(standalone(&body[0], L0, false));
    let mut body = vec![assign(L0, value()), assign(L0, value()), returned(L0)];
    place(&mut body, inputs());
    assert!(declared(&body[0]));
    assert!(!declared(&body[1]));
}

#[test]
fn initializer_reads_and_excluded_bindings_keep_outer_storage() {
    let mut body = vec![assign(L0, binding(L0).expression()), returned(L0)];
    place(&mut body, inputs());
    assert!(standalone(&body[0], L0, false));

    // Parameters, lexical catches and selected-out helper fields have no input.
    let mut excluded = inputs();
    excluded[L0] = None;
    let mut body = vec![assign(L0, value()), returned(L0)];
    place(&mut body, excluded);
    assert_eq!(body.len(), 2);
    assert!(!declared(&body[0]));
}

#[test]
fn entry_defaults_stay_outside_repetition_but_dead_entry_values_can_initialize() {
    let mut defaults = inputs();
    let declaration = defaults[L0].as_mut().unwrap();
    declaration.initialize = true;
    declaration.entry = true;
    let mut body = vec![Statement::Loop {
        label: None,
        header: LoopHeader::While(Expr::boolean(true)),
        body: vec![assign(L0, value()), returned(L0)],
    }];
    place(&mut body, defaults);
    assert!(standalone(&body[0], L0, true));
    let Statement::Loop { body, .. } = &body[1] else {
        panic!()
    };
    assert!(!declared(&body[0]));

    let mut defaults = inputs();
    defaults[L0].as_mut().unwrap().initialize = true;
    let mut body = vec![assign(L0, value()), returned(L0)];
    place(&mut body, defaults);
    assert_eq!(body.len(), 2);
    assert!(declared(&body[0]));
}

#[test]
fn handlers_need_defaults_only_for_locals_read_before_their_own_writes() {
    let mut body = vec![Statement::Try {
        body: vec![assign(L0, value()), assign(L1, value())],
        catches: vec![crate::java::source::Catch {
            local: None,
            catch_type: "java/lang/Exception".into(),
            ty: "Exception".into(),
            name: "e".into(),
            body: vec![assign(L1, binding(L0).expression()), returned(L1)],
        }],
        cleanup: None,
    }];
    place(&mut body, inputs());
    assert!(standalone(&body[0], L0, true));
    assert!(standalone(&body[1], L1, false));
}

#[test]
fn constructor_entry_declarations_follow_explicit_delegation() {
    let mut declarations = inputs();
    let local = declarations[L0].as_mut().unwrap();
    local.entry = true;
    local.initialize = true;
    let call = Expr::atom("super").invoke(vec![]);
    let mut body = vec![Statement::Simple(Simple::Delegation(call)), returned(L0)];
    place(&mut body, declarations);
    assert!(standalone(&body[1], L0, true));
}

#[test]
fn for_update_accesses_place_body_assignments_outside_the_header() {
    let mut declarations = inputs();
    declarations[L0] = None;
    let mut body = vec![Statement::Loop {
        label: None,
        header: LoopHeader::For {
            initializer: None,
            condition: Expr::boolean(true),
            update: Box::new(Simple::Assign {
                binding: binding(L1),
                value: AssignmentValue::Compound {
                    operator: Operator::Add,
                    value: binding(L0).expression(),
                },
                declaration: false,
            }),
        },
        body: vec![assign(L1, value()), Statement::Continue(None)],
    }];
    place(&mut body, declarations);
    assert!(standalone(&body[0], L1, false));
    let Statement::Loop { body, .. } = &body[1] else {
        panic!()
    };
    assert!(!declared(&body[0]));
}

#[test]
fn final_branches_hoist_to_their_common_source_scope_and_drop_erased_bindings() {
    let mut body = vec![Statement::Block {
        label: None,
        body: vec![
            Statement::If {
                condition: Expr::boolean(true),
                yes: vec![assign(L0, value())],
                no: vec![assign(L0, value())],
            },
            returned(L0),
        ],
    }];
    place(&mut body, inputs());
    let [Statement::Block { body, .. }] = body.as_slice() else {
        panic!()
    };
    assert!(standalone(&body[0], L0, false));
    let mut body = Vec::new();
    place(&mut body, inputs());
    assert!(body.is_empty());
}

#[test]
fn final_choice_initializer_stays_after_preceding_effects() {
    let call = |number| {
        Expr::atom("mark").invoke(vec![Expr::integer(
            number,
            JvmType::Int,
            number.to_string(),
        )])
    };
    let mut body = vec![
        Statement::Simple(Simple::Expression(call(7))),
        assign(
            L0,
            Expr::conditional(Expr::local(L1, "flag", &JvmType::Boolean), call(1), call(2)),
        ),
        Statement::Return(Some(Expr::binary(
            Operator::Add,
            binding(L0).expression(),
            binding(L0).expression(),
        ))),
    ];
    let mut declarations = inputs();
    declarations[L1] = None;
    place(&mut body, declarations);
    assert_eq!(body.len(), 3);
    assert!(matches!(body[0], Statement::Simple(Simple::Expression(_))));
    assert!(declared(&body[1]));
}

#[test]
fn for_initializer_scope_follows_final_counter_uses() {
    let loop_statement = || {
        let Statement::Simple(initializer) = assign(L0, value()) else {
            unreachable!()
        };
        Statement::Loop {
            label: None,
            header: LoopHeader::For {
                initializer: Some(Box::new(initializer)),
                condition: condition(L0),
                update: Box::new(Simple::Assign {
                    binding: binding(L0),
                    value: AssignmentValue::Increment { increment: true },
                    declaration: false,
                }),
            },
            body: vec![returned(L0)],
        }
    };
    let mut body = vec![loop_statement()];
    place(&mut body, inputs());
    let Statement::Loop {
        header:
            LoopHeader::For {
                initializer: Some(initializer),
                ..
            },
        ..
    } = &body[0]
    else {
        panic!()
    };
    assert!(matches!(
        initializer.as_ref(),
        Simple::Assign {
            declaration: true,
            ..
        }
    ));

    let mut body = vec![loop_statement(), returned(L0)];
    place(&mut body, inputs());
    assert!(standalone(&body[0], L0, false));
    let Statement::Loop {
        header:
            LoopHeader::For {
                initializer: Some(initializer),
                ..
            },
        ..
    } = &body[1]
    else {
        panic!()
    };
    assert!(matches!(
        initializer.as_ref(),
        Simple::Assign {
            declaration: false,
            ..
        }
    ));
}

#[test]
fn post_test_condition_reads_outside_the_loop_body_scope() {
    let mut body = vec![Statement::Loop {
        label: None,
        header: LoopHeader::DoWhile(condition(L0)),
        body: vec![assign(L0, value())],
    }];
    place(&mut body, inputs());
    assert!(standalone(&body[0], L0, false));
    let Statement::Loop { body, .. } = &body[1] else {
        panic!()
    };
    assert!(!declared(&body[0]));
}

#[test]
fn standalone_declarations_follow_unrelated_statements_before_first_containing_statement() {
    let unrelated = || Statement::Simple(Simple::Expression(Expr::atom("mark").invoke(vec![])));
    let mut body = vec![
        unrelated(),
        Statement::Block {
            label: None,
            body: vec![unrelated(), assign(L1, value())],
        },
        unrelated(),
        Statement::If {
            condition: Expr::boolean(true),
            yes: vec![assign(L0, value())],
            no: vec![assign(L0, value())],
        },
        returned(L0),
        returned(L1),
    ];
    place(&mut body, inputs());
    assert!(matches!(body[0], Statement::Simple(Simple::Expression(_))));
    assert!(standalone(&body[1], L1, false));
    assert!(matches!(body[2], Statement::Block { .. }));
    assert!(matches!(body[3], Statement::Simple(Simple::Expression(_))));
    assert!(standalone(&body[4], L0, false));
    assert!(matches!(body[5], Statement::If { .. }));
}

#[test]
fn header_uses_place_declarations_before_the_loop_and_entry_defaults_stay_at_entry() {
    let mut declarations = inputs();
    declarations[L1].as_mut().unwrap().entry = true;
    declarations[L1].as_mut().unwrap().initialize = true;
    let mut body = vec![
        Statement::Simple(Simple::Expression(Expr::atom("mark").invoke(vec![]))),
        Statement::Loop {
            label: None,
            header: LoopHeader::DoWhile(condition(L0)),
            body: vec![assign(L0, value()), returned(L1)],
        },
    ];
    place(&mut body, declarations);
    assert!(standalone(&body[0], L1, true));
    assert!(matches!(body[1], Statement::Simple(Simple::Expression(_))));
    assert!(standalone(&body[2], L0, false));
    assert!(matches!(body[3], Statement::Loop { .. }));
}
