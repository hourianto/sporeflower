use super::*;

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
