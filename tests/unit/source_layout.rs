use super::*;
use crate::{
    index::test_ids::*,
    java::source::{Case, Catch},
};

fn binding(local: LocalId, name: &str) -> Binding {
    Binding {
        local,
        name: name.into(),
        ty: JvmType::Int,
        type_name: "int".into(),
        synthetic: false,
        canonical_boolean: false,
        storage: false,
    }
}

fn call(name: &str) -> Statement {
    Statement::Simple(Simple::Expression(Expr::atom(name).invoke(vec![])))
}

fn declaration(local: LocalId, name: &str) -> Statement {
    Statement::Simple(Simple::Assign {
        binding: binding(local, name),
        value: AssignmentValue::Value(Expr::integer(0, JvmType::Int, "0")),
        declaration: true,
    })
}

fn render(body: Body) -> String {
    let plan = layout(body, Default::default());
    let mut out = CodeWriter::new(1);
    out.open("void run() {");
    out.body(&plan);
    out.close("}");
    assert!(
        out.text.lines().all(|line| line.trim_end() == line),
        "{}",
        out.text
    );
    assert!(!out.text.contains("\n\n\n"), "{}", out.text);
    assert!(!out.text.contains("{\n\n"), "{}", out.text);
    assert!(!out.text.contains("\n\n    }"), "{}", out.text);
    out.text
}

#[test]
fn an_empty_guard_keeps_only_an_observable_test() {
    let guard = |condition| Statement::If {
        condition,
        yes: vec![],
        no: vec![],
    };
    let mut body = vec![
        guard(Expr::boolean(false)),
        guard(Expr::atom("observe").invoke(vec![])),
    ];
    let program = crate::program::Program::new(&[], &[]).unwrap();
    crate::java::source::effects::narrow(&program, &mut body);
    assert_eq!(body.len(), 1);
    assert!(render(body).contains("if (observe())"));
}

#[test]
fn a_single_live_arm_has_the_same_layout_under_either_branch_polarity() {
    let output = |reversed: bool| {
        let test = Expr::binary(
            Operator::Less,
            Expr::atom("read")
                .invoke(vec![])
                .with_type(Some(&JvmType::Float)),
            Expr::atom("bound").with_type(Some(&JvmType::Float)),
        );
        let mut yes = vec![call("consume")];
        let mut no = vec![];
        let condition = if reversed {
            std::mem::swap(&mut yes, &mut no);
            test.negated_test()
        } else {
            test
        };
        render(vec![Statement::If {
            condition: Expr::atom("first").invoke(vec![]),
            yes: vec![call("stop")],
            no: vec![Statement::If { condition, yes, no }],
        }])
    };
    let text = output(false);
    assert_eq!(output(true), text);
    assert!(text.contains("} else if (read() < bound) {"), "{text}");
    assert_eq!(text.matches("consume();").count(), 1);
    assert_eq!(text.matches("read()").count(), 1);
}

#[test]
fn straight_line_setup_precedes_its_label_inside_the_same_monitor() {
    let label = Some("done".to_owned());
    let mut body = vec![Statement::Synchronized {
        monitor: Expr::atom("lock"),
        body: vec![Statement::Block {
            label: label.clone(),
            body: vec![
                call("prepare"),
                Statement::If {
                    condition: Expr::atom("skip"),
                    yes: vec![Statement::Break(label)],
                    no: vec![],
                },
                call("consume"),
            ],
        }],
    }];
    let program = crate::program::Program::new(&[], &[]).unwrap();
    crate::java::source::effects::narrow(&program, &mut body);
    let text = render(body);
    let tokens = [
        "synchronized (lock)",
        "prepare();",
        "done:",
        "break done;",
        "consume();",
    ];
    assert!(
        tokens
            .windows(2)
            .all(|pair| text.find(pair[0]).unwrap() < text.find(pair[1]).unwrap()),
        "{text}"
    );
}

#[test]
fn declaration_groups_stay_together_and_separate_from_executable_work() {
    let text = render(vec![
        call("start"),
        Statement::Simple(Simple::Declare {
            binding: binding(L0, "first"),
            initialize: false,
        }),
        declaration(L1, "second"),
        call("prepare"),
        call("finish"),
    ]);
    assert!(
        text.contains(
            "start();\n\n        int first;\n        int second = 0;\n\n        prepare();\n        finish();"
        ),
        "{text}"
    );
}

#[test]
fn guarded_initializers_respect_condition_dependencies_and_exceptional_observers() {
    let value = || Expr::integer(1, JvmType::Int, "1");
    let local = || binding(L0, "x").expression();
    let assign = |local, name, value| {
        Statement::Simple(Simple::Assign {
            binding: binding(local, name),
            value: AssignmentValue::Value(value),
            declaration: false,
        })
    };
    let compare = |operand| {
        Expr::logical(
            true,
            vec![
                Expr::atom("enabled"),
                Expr::binary(Operator::Equal, operand, value()),
            ],
        )
    };
    for (condition, observed, can_move) in [
        (compare(local()), false, false),
        (
            compare(Expr::assignment(local(), value(), None)),
            false,
            false,
        ),
        (Expr::atom("enabled"), true, false),
        (Expr::atom("enabled"), false, true),
    ] {
        let mut body = vec![Statement::If {
            condition,
            yes: vec![assign(L0, "x", value())],
            no: vec![
                assign(L1, "y", Expr::atom("get").invoke(vec![])),
                assign(L0, "x", value()),
            ],
        }];
        body.push(call("finish"));
        let result = ValueType {
            ty: JvmType::Void,
            name: "void".into(),
        };
        assert_eq!(
            super::super::choices::place_defaults(&mut body, &result, &|id| id == L0 && observed),
            can_move
        );
    }
    let y = || binding(L1, "y").expression();
    let result = ValueType {
        ty: JvmType::Void,
        name: "void".into(),
    };
    for (condition, movable) in [
        (Expr::atom("enabled"), true),
        (compare(Expr::assignment(y(), value(), None)), false),
    ] {
        let mut body = vec![
            Statement::If {
                condition,
                yes: vec![assign(L0, "x", y())],
                no: vec![
                    assign(L1, "y", value()),
                    assign(L0, "x", y()),
                    call("after"),
                ],
            },
            call("finish"),
        ];
        assert_eq!(
            super::super::choices::place_defaults(&mut body, &result, &|_| false),
            movable
        );
        let text = render(body);
        assert_eq!(text.matches("x = y;").count(), 2, "{text}");
    }
}

#[test]
fn guarded_defaults_keep_later_reads_and_reassignments_in_order() {
    let store = |value| {
        Statement::Simple(Simple::Assign {
            binding: binding(L0, "x"),
            value: AssignmentValue::Value(Expr::integer(value, JvmType::Int, value.to_string())),
            declaration: false,
        })
    };
    let read = || {
        Statement::Simple(Simple::Expression(
            Expr::atom("observe").invoke(vec![binding(L0, "x").expression()]),
        ))
    };
    let mut body = vec![
        Statement::If {
            condition: Expr::atom("enabled"),
            yes: vec![store(9)],
            no: vec![store(3), read(), store(9), read()],
        },
        call("finish"),
    ];
    let result = ValueType {
        ty: JvmType::Void,
        name: "void".into(),
    };
    assert!(super::super::choices::place_defaults(
        &mut body,
        &result,
        &|_| true
    ));
    let text = render(body);
    assert_eq!(text.matches("x = 9;").count(), 2, "{text}");
    assert!(
        text.contains(
            "x = 3;\n            observe(x);\n            x = 9;\n            observe(x);"
        ),
        "{text}"
    );
}

#[test]
fn simultaneous_defaults_require_independent_overwrites_in_order() {
    let store = |id, name, value| {
        Statement::Simple(Simple::Assign {
            binding: binding(id, name),
            value: AssignmentValue::Value(value),
            declaration: false,
        })
    };
    let x = || binding(L0, "x").expression();
    let y = || binding(L1, "y").expression();
    let zero = || Expr::integer(0, JvmType::Int, "0");
    let plus = |v| Expr::binary(Operator::Add, v, Expr::integer(1, JvmType::Int, "1"));
    for (first, observe_y, can_move) in [
        (plus(y()), false, false), // First override reads the previous second value.
        (Expr::atom("get").invoke(vec![]), true, false), // Catch observes y before its overwrite.
        (Expr::atom("get").invoke(vec![]), false, true),
    ] {
        for swapped in [false, true] {
            let mut yes = vec![store(L0, "x", zero()), store(L1, "y", zero())];
            let mut no = vec![store(L0, "x", first.clone()), store(L1, "y", plus(x()))];
            if swapped {
                std::mem::swap(&mut yes, &mut no);
            }
            let mut body = vec![
                Statement::If {
                    condition: Expr::atom("enabled"),
                    yes,
                    no,
                },
                call("finish"),
            ];
            let result = ValueType {
                ty: JvmType::Void,
                name: "void".into(),
            };
            assert_eq!(
                super::super::choices::place_defaults(&mut body, &result, &|id| id == L1
                    && observe_y),
                can_move
            );
            assert_eq!(matches!(body[0], Statement::Simple(_)), can_move);
        }
    }
    let mut body = vec![
        Statement::If {
            condition: Expr::atom("enabled"),
            yes: vec![store(L0, "x", plus(plus(y())))],
            no: vec![call("prepare"), store(L0, "x", zero())],
        },
        call("finish"),
    ];
    let result = ValueType {
        ty: JvmType::Void,
        name: "void".into(),
    };
    assert!(!super::super::choices::place_defaults(
        &mut body,
        &result,
        &|_| false
    ));
}

#[test]
fn short_methods_and_single_statement_guards_stay_compact() {
    let text = render(vec![
        declaration(L0, "result"),
        Statement::Return(Some(binding(L0, "result").expression())),
    ]);
    assert!(!text.contains("\n\n"), "{text}");

    let text = render(vec![
        Statement::If {
            condition: Expr::atom("done"),
            yes: vec![Statement::Return(None)],
            no: vec![],
        },
        call("finish"),
    ]);
    assert!(!text.contains("\n\n"), "{text}");
}

#[test]
fn substantial_control_flow_is_separated_from_surrounding_work() {
    let text = render(vec![
        call("prepare"),
        Statement::Loop {
            label: Some("outer".into()),
            header: LoopHeader::While(Expr::atom("ready")),
            body: vec![call("read"), call("consume")],
        },
        call("finish"),
    ]);
    assert!(
        text.contains("prepare();\n\n        outer: while (ready) {"),
        "{text}"
    );
    assert!(
        text.contains("read();\n            consume();\n        }\n\n        finish();"),
        "{text}"
    );
}

#[test]
fn single_declarations_stay_with_their_following_control_flow() {
    let text = render(vec![
        declaration(L0, "count"),
        Statement::Loop {
            label: None,
            header: LoopHeader::While(Expr::atom("ready")),
            body: vec![Statement::If {
                condition: Expr::atom("done"),
                yes: vec![Statement::Break(None)],
                no: vec![],
            }],
        },
        call("finish"),
    ]);
    assert!(
        text.contains("int count = 0;\n        while (ready) {"),
        "{text}"
    );
    assert!(text.contains("}\n        }\n\n        finish();"), "{text}");
}

#[test]
fn loop_transfers_stay_attached_to_their_body() {
    for (transfer, text) in [
        (Statement::Break(None), "break;"),
        (Statement::Continue(None), "continue;"),
    ] {
        let output = render(vec![Statement::Loop {
            label: None,
            header: LoopHeader::While(Expr::atom("ready")),
            body: vec![
                Statement::If {
                    condition: Expr::atom("needsUpdate"),
                    yes: vec![call("read"), call("consume")],
                    no: vec![],
                },
                transfer,
            ],
        }]);
        assert!(
            output.contains(&format!("}}\n            {text}")),
            "{output}"
        );
    }
}

#[test]
fn branch_and_exception_continuations_remain_attached_to_their_blocks() {
    let text = render(vec![
        Statement::If {
            condition: Expr::atom("first"),
            yes: vec![call("prepare"), call("read")],
            no: vec![Statement::If {
                condition: Expr::atom("second"),
                yes: vec![call("retry")],
                no: vec![call("skip")],
            }],
        },
        Statement::Try {
            body: vec![call("open"), call("read")],
            catches: vec![Catch {
                local: None,
                catch_type: "java/lang/Exception".into(),
                ty: "Exception".into(),
                name: "failure".into(),
                body: vec![call("recover")],
            }],
            cleanup: Some(vec![call("close")]),
        },
    ]);
    for continuation in [
        "} else if (second) {",
        "} else {",
        "} catch (Exception failure) {",
        "} finally {",
    ] {
        assert!(text.contains(continuation), "{text}");
    }
    assert!(
        text.contains("skip();\n        }\n\n        try {"),
        "{text}"
    );
    assert!(
        text.contains("recover();\n        } finally {\n            close();"),
        "{text}"
    );
}

#[test]
fn switch_labels_and_do_while_conditions_stay_attached() {
    let text = render(vec![
        Statement::Switch {
            label: None,
            value: Selector {
                value: Expr::atom("kind"),
                keys: BTreeMap::from([
                    (1, Expr::integer(1, JvmType::Int, "1")),
                    (2, Expr::integer(2, JvmType::Int, "2")),
                ]),
            },
            cases: vec![
                Case {
                    keys: vec![1, 2],
                    default: false,
                    scoped: false,
                    body: vec![call("consume"), Statement::Break(None)],
                },
                Case {
                    keys: vec![],
                    default: true,
                    scoped: false,
                    body: vec![Statement::Break(None)],
                },
            ],
        },
        Statement::Loop {
            label: None,
            header: LoopHeader::DoWhile(Expr::atom("ready")),
            body: vec![call("read"), call("consume")],
        },
        call("finish"),
    ]);
    assert!(
        text.contains("case 1:\n            case 2:\n                consume();"),
        "{text}"
    );
    assert!(
        text.contains("} while (ready);\n\n        finish();"),
        "{text}"
    );
}

#[test]
fn leading_constants_are_separated_from_state_without_reordering_fields() {
    use crate::{
        classfile::{ClassFile, Constant, Field},
        java::decompile_class,
        naming::NamePlan,
        program::Program,
    };

    let mut class = ClassFile::parse(include_bytes!(
        "../fixtures/legacy/classes/pkg/TestConsecutiveReads.class"
    ))
    .unwrap();
    class.methods.clear();
    let constant = class.constant_pool.entries.len() as u16;
    class.constant_pool.entries.push(Constant::Integer(3));
    class.fields = [
        ("READY", 0x0019, true),
        ("DONE", 0x0019, true),
        ("shared", 0x0009, false),
        ("count", 0x0002, false),
        ("LATE", 0x0019, true),
    ]
    .into_iter()
    .map(|(name, access_flags, initialized)| Field {
        access_flags,
        name: name.into(),
        descriptor: "I".into(),
        constant_value: initialized.then_some(constant),
        synthetic: false,
    })
    .collect();
    let classes = [class];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let text = decompile_class(&program, &names, 0, &Default::default())
        .unwrap()
        .source;
    assert!(
        text.contains("READY = 3;\n    public static final int DONE = 3;\n\n    public static int shared;\n    private int count;\n    public static final int LATE = 3;"),
        "{text}"
    );
}
