use super::*;

#[test]
fn folded_leading_tests_still_normalize_a_raw_result() {
    let raw = Expr::local(crate::ir::LocalId::from_index(0), "raw", &JvmType::Boolean);
    for (and, op) in [(true, Operator::Equal), (false, Operator::NotEqual)] {
        let one = Expr::integer(1, JvmType::Int, "1");
        let test = Expr::binary(op, one.clone(), one).grouped();
        let expr = Expr::logical(and, vec![test, raw.clone()]);
        let mut ret = Statement::Return(Some(expr));
        evaluations(&mut ret, &mut Normalize);
        let Statement::Return(Some(value)) = ret else {
            unreachable!()
        };
        assert_eq!(value.render(), "!!raw");
    }
}

#[test]
fn factoring_a_repeated_test_preserves_bits_and_local_writes() {
    let local = |index, name| {
        Expr::local(
            crate::ir::LocalId::from_index(index),
            name,
            &JvmType::Boolean,
        )
    };
    let x = local(0, "x");
    let y = local(1, "y");
    let predicate = Expr::binary(Operator::Equal, x.clone(), y.clone());
    let choice = |and, second: Expr, selected, fallback| {
        let test = Expr::logical(and, vec![x.clone(), second]);
        if and {
            Expr::conditional(test, selected, fallback)
        } else {
            Expr::conditional(test, fallback, selected)
        }
    };
    for (and, source) in [
        (true, "x && (!y || x == y)"),
        (false, "x || (!y && x == y)"),
    ] {
        let mut value = choice(and, y.clone(), predicate.clone(), x.clone().truth_value());
        assert_eq!(factored_predicate(&mut value).unwrap().render(), source);
    }
    let mut literal = choice(
        true,
        y.clone(),
        Expr::boolean(true),
        x.clone().truth_value(),
    );
    assert_eq!(factored_predicate(&mut literal).unwrap().render(), "!!x");
    let guard = Expr::binary(Operator::Equal, x.clone(), y.clone());
    let mut sequence = Expr::conditional(
        Expr::logical(true, vec![guard.clone(), y.clone(), x.clone()]),
        Expr::atom("observe")
            .invoke(vec![])
            .with_type(Some(&JvmType::Boolean))
            .with_canonical_boolean(true),
        guard,
    );
    assert_eq!(
        factored_predicate(&mut sequence).unwrap().render(),
        "x == y && (!y || !x || observe())"
    );
    for mut value in [
        choice(true, y.clone(), predicate.clone(), x.clone()),
        choice(true, y.clone(), x.clone(), x.clone().truth_value()),
        choice(
            true,
            Expr::assignment(x.clone(), y, None),
            predicate,
            x.clone().truth_value(),
        ),
    ] {
        assert!(factored_predicate(&mut value).is_none());
    }
}

#[test]
fn adjacent_guards_share_only_an_identical_abrupt_path() {
    let guard = |test: &str, transfer: Option<&str>| {
        let mut yes = vec![Statement::Simple(Simple::Expression(
            Expr::atom("observe").invoke(vec![]),
        ))];
        if let Some(label) = transfer {
            yes.push(Statement::Break(Some(label.to_owned())));
        }
        Statement::If {
            condition: Expr::atom(test).invoke(vec![]),
            yes,
            no: vec![],
        }
    };
    let mut statements = vec![
        guard("a", Some("done")),
        guard("b", Some("done")),
        guard("c", Some("done")),
        guard("d", Some("outer")),
        guard("e", None),
        guard("f", None),
    ];
    body(
        &mut statements,
        &super::super::bound::ValueType {
            ty: JvmType::Void,
            name: "void".into(),
        },
    );
    assert_eq!(statements.len(), 4);
    let Statement::If { condition, yes, .. } = &statements[0] else {
        panic!("guard");
    };
    assert_eq!(condition.render(), "a() || b() || c()");
    assert_eq!(yes.len(), 2);
}

#[test]
fn shared_call_arms_keep_the_outer_test_first_and_select_one_effect() {
    fn call(name: &str) -> Expr {
        Expr::atom(name).invoke(vec![])
    }
    fn effect(name: &str) -> Body {
        vec![Statement::Simple(Simple::Expression(call(name)))]
    }
    for (nested_yes, common_yes, expected) in [
        (true, false, "outer() && inner()"),
        (true, true, "outer() && !inner()"),
        (false, true, "outer() || inner()"),
        (false, false, "outer() || !inner()"),
    ] {
        let (yes, no) = if common_yes {
            (effect("common"), effect("other"))
        } else {
            (effect("other"), effect("common"))
        };
        let nested = vec![Statement::If {
            condition: call("inner"),
            yes,
            no,
        }];
        let (yes, no) = if nested_yes {
            (nested, effect("common"))
        } else {
            (effect("common"), nested)
        };
        let mut choice = Statement::If {
            condition: call("outer"),
            yes,
            no,
        };
        merge_choice(&mut choice);
        let Statement::If { condition, yes, no } = choice else {
            panic!()
        };
        assert_eq!(condition.render(), expected);
        assert!(same_arm(
            &yes,
            &effect(if nested_yes { "other" } else { "common" })
        ));
        assert!(same_arm(
            &no,
            &effect(if nested_yes { "common" } else { "other" })
        ));
    }
}

#[test]
fn integral_literal_comparisons_normalize_after_substitution() {
    for (left, expected) in [(0, "false"), (1, "true"), (-1, "true"), (2, "true")] {
        let mut expression = Expr::binary(
            Operator::NotEqual,
            Expr::integer(left, JvmType::Int, left.to_string()),
            Expr::integer(0, JvmType::Int, "0"),
        );
        Normalize.finish(&mut expression);
        assert_eq!(expression.render(), expected);
    }
    let mut mixed = Expr::binary(
        Operator::Less,
        Expr::integer(i64::from(i32::MAX), JvmType::Int, "2147483647"),
        Expr::integer(i64::MAX, JvmType::Long, "9223372036854775807L"),
    );
    Normalize.finish(&mut mixed);
    assert_eq!(mixed.render(), "true");

    let mut unknown = Expr::binary(
        Operator::NotEqual,
        Expr::local(crate::ir::LocalId::from_index(0), "value", &JvmType::Int),
        Expr::integer(0, JvmType::Int, "0"),
    );
    Normalize.finish(&mut unknown);
    assert_eq!(unknown.render(), "value != 0");
    let mut raw_boolean = Expr::binary(
        Operator::Equal,
        Expr::local(
            crate::ir::LocalId::from_index(0),
            "value",
            &JvmType::Boolean,
        ),
        Expr::boolean(true),
    );
    Normalize.finish(&mut raw_boolean);
    assert_eq!(raw_boolean.render(), "value == true");
}

#[test]
fn null_substitution_removes_inner_cast_but_keeps_the_consumer_type() {
    let ty = JvmType::Array(Box::new(JvmType::Int));
    let mut expression =
        Expr::cast("int[]", Expr::cast("Object", Expr::atom("saved"))).with_type(Some(&ty));
    // Local substitution changes an already constructed expression. It does
    // not pass the new operand back through Expr::cast.
    let Expression::Cast { value: outer, .. } = &mut expression.kind else {
        panic!("outer cast")
    };
    let Expression::Cast { value: inner, .. } = &mut outer.kind else {
        panic!("inner cast")
    };
    **inner = Expr::null();
    normalize_conversions(&mut expression);
    assert_eq!(expression.render(), "(int[]) null");
    assert_eq!(expression.source_type(), Some(&ty));
    // An argument keeps its exact cast, while an assignment/return already
    // supplies the type and can omit the remaining null cast.
    assigned_conversion(&mut expression, &ty);
    assert_eq!(expression.render(), "null");

    let mut nonnull = Expr::cast("int[]", Expr::cast("Object", Expr::atom("saved")));
    normalize_conversions(&mut nonnull);
    assert_eq!(nonnull.render(), "(int[]) (Object) saved");
}
