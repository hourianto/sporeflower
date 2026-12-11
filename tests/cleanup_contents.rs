use crate::common::checked_stdout as checked;
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    classfile::ClassFile,
    naming::NamePlan,
    program::Program,
};
use std::{fs, process::Command};

#[test]
fn copied_cleanup_preserves_literal_contents_and_continuation_assignments() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-g:none", "-d"])
            .arg(&original)
            .arg("tests/fixtures/java/CleanupContents.java"),
    );
    let class_path = original.join("CleanupContents.class");
    let mut bytes = fs::read(&class_path).unwrap();
    let parsed = ClassFile::parse(&bytes).unwrap();
    for name in ["postCleanup", "insideCleanup"] {
        let code = crate::common::classfile::code(&mut bytes, name, "(Z)I");
        let decoded = sporeflower::bytecode::decode(code).unwrap();
        let branch = decoded
            .iter()
            .find(|instruction| instruction.is_conditional())
            .unwrap();
        let sporeflower::bytecode::Operand::Branch(join) = branch.operand else {
            panic!()
        };
        let connector=decoded.iter().find(|instruction|instruction.opcode==0xa7 && matches!(instruction.operand,sporeflower::bytecode::Operand::Branch(target) if target==join)).unwrap();
        let target = if name == "postCleanup" {
            connector.pc
        } else {
            decoded.iter().find(|instruction| {
                instruction.pc < connector.pc && instruction.opcode==0xb8
                    && matches!(instruction.operand,sporeflower::bytecode::Operand::Constant(index) if parsed.constant_pool.member_ref(index).unwrap().name=="finish")
            }).unwrap().pc
        };
        let offset = branch.pc as usize + 1;
        code[offset..offset + 2]
            .copy_from_slice(&((target as i32 - branch.pc as i32) as i16).to_be_bytes());
    }
    for name in [
        "optimizedNull",
        "overwrittenNull",
        "unknownNull",
        "throwingGuard",
        "optimizedLoop",
        "emptyEarly",
    ] {
        let code = crate::common::classfile::code(&mut bytes, name, "(Z)I");
        let decoded = sporeflower::bytecode::decode(code).unwrap();
        let (index, branch) = decoded
            .iter()
            .enumerate()
            .find(|(_, instruction)| instruction.opcode == 0xc6)
            .unwrap();
        // Model a removed cleanup test while retaining its exact continuation.
        // Only optimizedNull has a proved null input. The other three graphs
        // intentionally skip an observable cleanup and are negative proofs.
        let first = if name == "throwingGuard" {
            assert_eq!(decoded[index - 1].opcode, 0x32); // aaload
            assert_eq!(decoded[index - 2].opcode, 0x03); // iconst_0
            index - 3
        } else {
            index - 1
        };
        assert!(matches!(decoded[first].opcode, 0x19 | 0x2a..=0x2d));
        code[decoded[first].pc as usize..branch.pc as usize].fill(0x00);
        code[branch.pc as usize] = 0xa7; // ifnull -> goto, same target
    }
    // These transformed inputs use legacy instructions. The positive outside
    // edge enters a post-cleanup connector; the negative edge enters cleanup
    // itself. Execute these exact version45 graphs, without stale stack maps.
    bytes[4..8].copy_from_slice(&[0, 3, 0, 45]);
    fs::write(&class_path, &bytes).unwrap();
    let expected = checked(
        Command::new(crate::common::java())
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(&original)
            .arg("CleanupContents"),
    );
    let classes = vec![ClassFile::parse(&bytes).unwrap()];
    for name in [
        "flag",
        "unopened",
        "postCleanup",
        "optionalCleanup",
        "optimizedNull",
        "optimizedLoop",
        "emptyEarly",
        "convergingCleanup",
    ] {
        let method = classes[0]
            .methods
            .iter()
            .find(|method| method.name == name)
            .unwrap();
        let ir = sporeflower::ir::decompile_method(&classes[0], method).unwrap();
        let prepared = sporeflower::structure::PreparedIr::new(ir);
        let tree = sporeflower::structure::structure(&prepared).unwrap();
        let shape = format!("{tree:?}");
        // Edge-local literal defaults can leave explicit cleanup copies.
        // Ordinary whole-scope cleanup still recovers a Java finally.
        let expected = if matches!(name, "flag" | "postCleanup" | "optionalCleanup") {
            "TryFinally"
        } else {
            "Try"
        };
        assert!(shape.contains(expected), "{name}: {tree:#?}");
        if name == "optionalCleanup" {
            assert!(!format!("{tree:?}").contains("Throw("), "{tree:#?}");
        }
    }
    let api = ApiCatalog::bundled()
        .unwrap()
        .select(&classes, &ApiOptions::default())
        .unwrap();
    let program = Program::new(&classes, &api.classes).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let output =
        sporeflower::java::decompile_class(&program, &names, 0, &Default::default()).unwrap();
    assert_eq!(output.failed_methods, 0, "{:?}", output.diagnostics);
    assert!(!output.source.contains("$dispatch"), "{}", output.source);
    let nullable_exit = output
        .source
        .split(" int nullableExit() {")
        .nth(1)
        .unwrap()
        .split("\n    }")
        .next()
        .unwrap();
    assert!(nullable_exit.contains("finally {"), "{nullable_exit}");
    assert_eq!(
        nullable_exit.matches("CleanupContents.finish();").count(),
        1
    );
    let source = rebuilt.join("CleanupContents.java");
    fs::write(&source, &output.source).unwrap();
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-d"])
            .arg(&rebuilt)
            .arg(&source),
    );
    assert_eq!(
        expected,
        checked(
            Command::new(crate::common::java())
                .arg("-Xverify:all")
                .arg("-cp")
                .arg(&rebuilt)
                .arg("CleanupContents")
        ),
        "{}",
        output.source
    );
    if let Some(compiler) = crate::common::legacy_javac() {
        let stubs = work.path().join("api.jar");
        api.write_jar(&stubs).unwrap();
        checked(
            crate::common::legacy_command(compiler, &stubs)
                .arg("-d")
                .arg(&rebuilt)
                .arg(&source),
        );
        assert_eq!(
            expected,
            checked(
                Command::new(crate::common::java())
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(&rebuilt)
                    .arg("CleanupContents")
            ),
            "{}",
            output.source
        );
    }
}

#[test]
fn shared_and_cloned_cleanup_tails_emit_one_finally_for_all_three_exits() {
    use crate::common::{compile, execute, source};
    use sporeflower::bytecode::{Operand, decode};

    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let rebuilt = work.path().join("rebuilt");
    let output = work.path().join("CleanupContents.java");
    compile(
        &["tests/fixtures/java/CleanupContents.java".into()],
        &original,
        None,
    );
    let path = original.join("CleanupContents.class");
    let authored_trace = execute(&original, "CleanupContents");
    let mut bytes = fs::read(&path).unwrap();
    let class = ClassFile::parse(&bytes).unwrap();
    let range = crate::common::classfile::code_range(&bytes, "splitTail", "(Z)I");
    let start = range.start;
    let code = &bytes[range];
    let calls: Vec<_> = decode(code)
        .unwrap()
        .into_iter()
        .filter_map(|instruction| {
            let Operand::Constant(index) = instruction.operand else {
                return None;
            };
            (instruction.opcode == 0xb8
                && class.constant_pool.member_ref(index).unwrap().name == "finish")
                .then_some(start + instruction.pc as usize)
        })
        .collect();
    assert_eq!(calls.len(), 6);
    bytes[4..8].copy_from_slice(&[0, 3, 0, 45]); // branch targets use inferred verifier frames

    // Each normal return and the exceptional cleanup can join its two arms
    // before finish(), independently of the other two copies.
    for layout in 0..9 {
        let mut variant = bytes.clone();
        for (copy, arms) in calls.as_chunks::<2>().0.iter().enumerate() {
            if layout & (1 << copy) != 0 {
                let offset = (arms[1] - arms[0]) as i16;
                variant[arms[0]] = 0xa7;
                variant[arms[0] + 1..arms[0] + 3].copy_from_slice(&offset.to_be_bytes());
            }
        }
        // This return really skips finish(). Its trace, including thrown
        // exceptions, must differ from the other layouts when this arm runs.
        if layout == 8 {
            variant[calls[0]..calls[0] + 3].fill(0x00);
        }
        fs::write(&path, &variant).unwrap();
        let expected = execute(&original, "CleanupContents");
        assert_eq!(expected == authored_trace, layout < 8, "layout {layout}");
        let classes = [ClassFile::parse(&variant).unwrap()];
        let api = ApiCatalog::bundled()
            .unwrap()
            .select(&classes, &Default::default())
            .unwrap();
        let program = Program::new(&classes, &api.classes).unwrap();
        let names = NamePlan::build(&program, &Default::default()).unwrap();
        for preserve_bytecode in [false, true] {
            let options = sporeflower::java::JavaOptions {
                preserve_bytecode,
                ..Default::default()
            };
            let java = sporeflower::java::decompile_class(&program, &names, 0, &options).unwrap();
            assert_eq!(java.failed_methods, 0, "{:?}", java.diagnostics);
            if layout < 8 {
                let method = source::method(&java.source, "splitTail");
                assert_eq!(
                    method.matches("finally {").count(),
                    1,
                    "layout {layout}: {method}"
                );
                assert_eq!(
                    method.matches("CleanupContents.close(").count(),
                    1,
                    "{method}"
                );
                assert_eq!(
                    method.matches("CleanupContents.clear(").count(),
                    1,
                    "{method}"
                );
                assert!(
                    !method.contains("catch (") && !method.contains("label"),
                    "{method}"
                );
            }
            fs::write(&output, java.source).unwrap();
            compile(std::slice::from_ref(&output), &rebuilt, None);
            assert_eq!(
                expected,
                execute(&rebuilt, "CleanupContents"),
                "layout {layout}, inspection {preserve_bytecode}"
            );
        }
    }
}
