use crate::common::checked_stdout as checked;
use std::{fs, path::Path, process::Command};

#[test]
fn value_exits_preserve_catch_cleanup_monitor_and_loop_observations() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-g:none", "-d"])
            .arg(&original)
            .arg("tests/fixtures/java/ValueContinuations.java"),
    );
    let class = sporeflower::classfile::ClassFile::parse(
        &fs::read(original.join("ValueContinuations.class")).unwrap(),
    )
    .unwrap();
    for name in ["caughtResult", "monitoredResult"] {
        let method = class
            .methods
            .iter()
            .find(|method| method.name == name)
            .unwrap();
        let ir = sporeflower::ir::decompile_method(&class, method).unwrap();
        let (value, _) = ir
            .values
            .iter_enumerated()
            .find(|(_, value)| {
                matches!(
                    value.kind,
                    sporeflower::ir::ValueKind::Literal(sporeflower::ir::Literal::Int(1))
                )
            })
            .unwrap();
        assert!(ir.blocks.iter().flat_map(|block| &block.statements).any(|statement|
            matches!(statement, sporeflower::ir::Statement::Assign { value: assigned, .. } if assigned.value() == value)
        ), "{name}: the true result must reach its storage");
    }
    let run = |classes: &Path| {
        checked(
            Command::new(crate::common::java())
                .args(["-Xverify:all", "-cp"])
                .arg(classes)
                .arg("ValueContinuations"),
        )
    };
    let expected = run(&original);
    let api = work.path().join("api.jar");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&original)
            .arg(&source)
            .arg("--stubs")
            .arg(&api)
            .args(["--threads", "1"]),
    );
    let java = source.join("ValueContinuations.java");
    let rendered = fs::read_to_string(&java).unwrap();
    assert!(!rendered.contains("$dispatch"), "{rendered}");
    for method in ["caughtResult", "monitoredResult", "search"] {
        let start = rendered
            .find(&format!("public static int {method}("))
            .unwrap();
        let end = rendered[start..].find("\n    }").unwrap() + start;
        let body = &rendered[start..end];
        assert_eq!(body.matches("finally").count(), 1, "{body}");
        if method == "monitoredResult" {
            assert!(body.contains("synchronized ("), "{body}");
        }
    }
    let start = rendered.find("public static int nestedRows(").unwrap();
    let end = rendered[start..].find("\n    }").unwrap() + start;
    assert!(
        !rendered[start..end].contains("while (true)"),
        "{}",
        &rendered[start..end]
    );
    assert!(
        !rendered[start..end].contains("continue label"),
        "{}",
        &rendered[start..end]
    );
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-d"])
            .arg(&rebuilt)
            .arg(&java),
    );
    assert_eq!(expected, run(&rebuilt), "{rendered}");
    if let Some(legacy) = crate::common::legacy_javac() {
        let classes = work.path().join("legacy");
        fs::create_dir_all(&classes).unwrap();
        checked(
            crate::common::legacy_command(legacy, &api)
                .arg("-d")
                .arg(&classes)
                .arg(&java),
        );
        assert_eq!(expected, run(&classes), "{rendered}");
    }
}

#[test]
fn stack_carried_array_operands_stay_with_their_producing_arms() {
    use crate::common::{compile, execute, source};
    use sporeflower::{
        bytecode::{Operand, decode},
        classfile::ClassFile,
    };

    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let output = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &["tests/fixtures/java/OperandJoin.java".into()],
        &original,
        None,
    );
    let class_path = original.join("OperandJoin.class");
    let mut bytes = fs::read(&class_path).unwrap();
    let class = ClassFile::parse(&bytes).unwrap();
    let code = crate::common::classfile::code(&mut bytes, "choose", "(ZZ)V");
    let calls: Vec<_> = decode(code)
        .unwrap()
        .into_iter()
        .filter_map(|instruction| {
            let Operand::Constant(index) = instruction.operand else {
                return None;
            };
            (instruction.opcode == 0xb8
                && class.constant_pool.member_ref(index).unwrap().name == "value")
                .then_some(instruction.pc as usize)
        })
        .collect();
    let [first, second] = calls[..] else {
        panic!("expected two value calls, got {calls:?}")
    };
    // Share the second value/store/mark sequence. The forward goto carries
    // array, index, and sign on the operand stack; the third path bypasses it.
    code[first] = 0xa7;
    code[first + 1..first + 3]
        .copy_from_slice(&i16::try_from(second - first).unwrap().to_be_bytes());
    bytes[4..8].copy_from_slice(&[0, 0, 0, 49]); // infer frames for the rewritten join
    fs::write(&class_path, bytes).unwrap();
    let expected = execute(&original, "OperandJoinDriver");
    assert_eq!(expected, b"ok\n");
    for inspection in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sporeflower"));
        if inspection {
            cmd.arg("--preserve-bytecode");
        }
        checked(cmd.arg(&class_path).arg(&output).arg("--no-api"));
        let path = output.join("OperandJoin.java");
        let emitted = fs::read_to_string(&path).unwrap();
        let body = source::method(&emitted, "choose");
        // The method has no integer or array locals in the input. Inspection
        // can spell out stack operands directly inside the two arms without an
        // extra labeled exit around them.
        let transport_locals = body
            .lines()
            .filter(|line| matches!(line.split_whitespace().next(), Some("int" | "int[]")))
            .count();
        assert!(
            transport_locals < 3 || inspection && !body.contains("break label"),
            "{body}"
        );
        // All three branches rejoin before this independent effect.
        assert_eq!(body.matches("OperandJoin.finish();").count(), 1, "{body}");
        compile(&[path], &rebuilt, None);
        fs::copy(
            original.join("OperandJoinDriver.class"),
            rebuilt.join("OperandJoinDriver.class"),
        )
        .unwrap();
        assert_eq!(execute(&rebuilt, "OperandJoinDriver"), expected);
    }
}
