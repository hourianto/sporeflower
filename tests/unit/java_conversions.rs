use super::*;
use crate::index::test_ids::*;
use crate::java::syntax::Operator;

#[test]
fn conditional_types_use_java_constant_representability_not_jvm_int_category() {
    for (ty, min, max) in [
        (JvmType::Byte, -128, 127),
        (JvmType::Short, -32768, 32767),
        (JvmType::Char, 0, 65535),
    ] {
        for constant in [min - 1, min, max, max + 1] {
            let expected = if min <= constant && constant <= max {
                &ty
            } else {
                &JvmType::Int
            };
            assert_eq!(
                conditional_numeric_type(&ty, None, &JvmType::Int, Some(constant)),
                Some(expected)
            );
            assert_eq!(
                conditional_numeric_type(&JvmType::Int, Some(constant), &ty, None),
                Some(expected)
            );
        }
        assert_eq!(
            conditional_numeric_type(&ty, None, &JvmType::Int, None),
            Some(&JvmType::Int)
        );
    }
    assert_eq!(
        conditional_numeric_type(&JvmType::Byte, None, &JvmType::Short, None),
        Some(&JvmType::Short)
    );
    assert_eq!(
        conditional_numeric_type(&JvmType::Byte, None, &JvmType::Char, None),
        Some(&JvmType::Int)
    );
    assert_eq!(
        conditional_numeric_type(&JvmType::Short, None, &JvmType::Char, None),
        Some(&JvmType::Int)
    );
}

#[test]
fn conditional_constants_follow_the_bound_java_operand() {
    let literal = Expr::integer(128, JvmType::Int, "128");
    let narrow = Expr::cast("byte", literal.clone()).grouped();
    assert_eq!(int_constant(&narrow), IntConstant::Known(-128));
    let local = Expr::local(L0, "x", &JvmType::Int);
    assert_eq!(int_constant(&local), IntConstant::NotConstant);
    let assignment = Expr::assignment(local, narrow.clone(), None);
    assert_eq!(int_constant(&assignment), IntConstant::NotConstant);
    let sum = Expr::binary(Operator::Add, literal, narrow);
    assert_eq!(int_constant(&sum), IntConstant::Unknown);
    let mut field = Expr::atom("x").field();
    assert_eq!(int_constant(&field), IntConstant::NotConstant);
    field.facts.possible_constant_field = true;
    assert_eq!(int_constant(&field), IntConstant::Unknown);
}

#[test]
fn unresolved_constantness_preserves_possible_narrow_types_across_nested_choices() {
    let uncertain = conditional_source_type(
        SourceType::value(&JvmType::Byte),
        IntConstant::NotConstant,
        SourceType::value(&JvmType::Int),
        IntConstant::Unknown,
    )
    .unwrap();
    assert!(!uncertain.exactly(&JvmType::Int));
    assert_eq!(
        uncertain.types().collect::<Vec<_>>(),
        vec![&JvmType::Int, &JvmType::Byte]
    );
    let nested = conditional_source_type(
        uncertain,
        IntConstant::Unknown,
        SourceType::value(&JvmType::Char),
        IntConstant::NotConstant,
    )
    .unwrap();
    assert_eq!(
        nested.types().collect::<Vec<_>>(),
        vec![&JvmType::Int, &JvmType::Char]
    );
    let mutable = conditional_source_type(
        SourceType::value(&JvmType::Byte),
        IntConstant::NotConstant,
        SourceType::value(&JvmType::Int),
        IntConstant::NotConstant,
    )
    .unwrap();
    assert!(mutable.exactly(&JvmType::Int));
}
