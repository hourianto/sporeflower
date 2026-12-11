use crate::common::checked_stdout as checked;
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    bytecode,
    classfile::ClassFile,
    naming::NamePlan,
    program::Program,
};
use std::{fs, process::Command};

#[test]
fn never_matching_optional_catch_keeps_its_runtime_dependency() {
    check_optional_catch(
        "1 / p",
        b"owner-init\n7\n1\njava.lang.ArithmeticException\n",
    );
}

#[test]
#[ignore = "D22: the lift loses catch types used only during verification"]
fn optional_catch_on_pure_arithmetic_is_resolved_before_class_initialization() {
    check_optional_catch("p + 1", b"owner-init\n7\n2\n1\n");
}

fn check_optional_catch(expression: &str, with_sdk: &[u8]) {
    use crate::common::{compile, execute};
    use std::path::Path;
    let work = tempfile::tempdir().unwrap();
    let classes = work.path().join("classes");
    let original = work.path().join("original");
    let output = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    let java = work.path().join("OptionalCatch.java");
    fs::write(
        &java,
        r#"class OptionalCatch {
        static { System.out.println("owner-init"); }
        static int unrelated() { return 7; }
        static int value(int p) {
            try { return EXPRESSION; } catch (OptionalException e) { return 97; }
        }
    }
    class OptionalException extends RuntimeException {
        static { System.out.println("optional-init"); }
    }
    class Driver {
        public static void main(String[] args) {
            try { System.out.println(OptionalCatch.unrelated()); }
            catch (Throwable t) { System.out.println(t.getClass().getName()); }
            for (int i = 1; i >= 0; i--) {
                try { System.out.println(OptionalCatch.value(i)); }
                catch (Throwable t) { System.out.println(t.getClass().getName()); }
            }
        }
    }"#
        .replace("EXPRESSION", expression),
    )
    .unwrap();
    compile(&[java], &classes, None);
    fs::create_dir(&original).unwrap();
    fs::copy(
        classes.join("OptionalCatch.class"),
        original.join("OptionalCatch.class"),
    )
    .unwrap();
    let check = |root: &Path| {
        fs::copy(classes.join("Driver.class"), root.join("Driver.class")).unwrap();
        let missing_sdk = String::from_utf8(execute(root, "Driver")).unwrap();
        assert_eq!(
            missing_sdk,
            "java.lang.NoClassDefFoundError\n".repeat(3),
            "missing SDK in {}",
            root.display()
        );
        let cp = std::env::join_paths([root, classes.as_path()]).unwrap();
        assert_eq!(
            checked(
                Command::new(crate::common::java())
                    .args(["-Xverify:all", "-cp"])
                    .arg(cp)
                    .arg("Driver")
            ),
            with_sdk
        );
    };
    check(&original);
    for flags in [&[][..], &["--preserve-bytecode"]] {
        checked(
            Command::new(env!("CARGO_BIN_EXE_sporeflower"))
                .args(flags)
                .arg("-c")
                .arg(&classes)
                .arg(original.join("OptionalCatch.class"))
                .arg(&output),
        );
        compile(
            &[output.join("OptionalCatch.java")],
            &rebuilt,
            Some(&classes),
        );
        check(&rebuilt);
    }
}

#[test]
fn shadowed_outer_catch_needs_a_matching_failure_elsewhere() {
    use crate::common::{compile, execute, sources};
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let output = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    let java = work.path().join("ReachableCatches.java");
    fs::write(
        &java,
        r#"public class ReachableCatches {
        static int calls, fail;
        static void call(String name) {
            calls++;
            if (fail == 1) throw new IllegalArgumentException(name);
        }
        static String resolve() {
            if (fail == 2) throw new IllegalStateException();
            return "value";
        }
        static void deadOuter() {
            try {
                String name = "value";
                try { call(name); }
                catch (Exception inner) { return; }
            } catch (Exception outer) { }
        }
        static void liveOuter() {
            try {
                String name = resolve();
                try { call(name); }
                catch (Exception inner) { return; }
            } catch (Exception outer) { calls += 10; }
        }
        public static void main(String[] args) {
            for (fail = 0; fail < 3; fail++) {
                deadOuter();
                liveOuter();
                System.out.println(calls);
            }
        }
    }"#,
    )
    .unwrap();
    compile(&[java], &original, None);
    let expected = execute(&original, "ReachableCatches");
    assert_eq!(expected, b"2\n4\n15\n");
    for flags in [
        &[][..],
        &["--preserve-bytecode"],
        &["--no-api", "--preserve-bytecode"],
    ] {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_sporeflower"));
        checked(cli.args(flags).arg(&original).arg(&output));
        let source = fs::read_to_string(output.join("ReachableCatches.java")).unwrap();
        assert!(
            !source.contains("Bytecode inspection used simplified Java"),
            "{source}"
        );
        for (method, catches) in [("deadOuter", 1), ("liveOuter", 2)] {
            let body = crate::common::source::method(&source, method);
            assert_eq!(body.matches("catch (Exception").count(), catches, "{body}");
        }
        compile(&sources(&output), &rebuilt, None);
        assert_eq!(execute(&rebuilt, "ReachableCatches"), expected);
    }
}

#[test]
fn nonthrowing_control_gaps_keep_one_owned_exception_region() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-g:none", "-d"])
            .arg(&original)
            .arg("tests/fixtures/java/SparseProtection.java"),
    );
    let expected = checked(
        Command::new(crate::common::java())
            .arg("-cp")
            .arg(&original)
            .arg("SparseProtection"),
    );
    let mut class =
        ClassFile::parse(&fs::read(original.join("SparseProtection.class")).unwrap()).unwrap();
    for method in class
        .methods
        .iter_mut()
        .filter(|method| matches!(method.name.as_str(), "run" | "copiedLoops" | "impossible"))
    {
        let code = method.code.as_mut().unwrap();
        let instructions = bytecode::decode(&code.bytes).unwrap();
        if method.name == "impossible" {
            let handler = code.exception_table[0].clone();
            code.exception_table = instructions
                .iter()
                .enumerate()
                .filter(|(_, instruction)| instruction.opcode == 0xbe)
                .map(
                    |(index, instruction)| sporeflower::classfile::ExceptionHandler {
                        start_pc: instruction.pc,
                        end_pc: instructions[index + 1].pc,
                        ..handler.clone()
                    },
                )
                .collect();
            assert_eq!(code.exception_table.len(), 2);
            continue;
        }
        let mut sparse = Vec::new();
        // Removing only branch/goto instructions from the exception table changes
        // no JVM effect: these instructions cannot throw. This is the sparse table
        // shape used by optimizers, independently of any particular corpus class.
        for handler in &code.exception_table {
            let mut start = handler.start_pc;
            for (index, instruction) in instructions.iter().enumerate() {
                if instruction.pc < handler.start_pc || instruction.pc >= handler.end_pc {
                    continue;
                }
                if instruction.is_conditional() || instruction.opcode == 0xa7 {
                    if start < instruction.pc {
                        sparse.push(sporeflower::classfile::ExceptionHandler {
                            start_pc: start,
                            end_pc: instruction.pc,
                            ..handler.clone()
                        });
                    }
                    start = instructions
                        .get(index + 1)
                        .map_or(code.bytes.len() as u32, |next| next.pc);
                }
            }
            if start < handler.end_pc {
                sparse.push(sporeflower::classfile::ExceptionHandler {
                    start_pc: start,
                    ..handler.clone()
                });
            }
        }
        assert!(sparse.len() >= 2);
        // The second catch has a distinct target but can never run once its type
        // duplicates the preceding catch. Source completion must not count it.
        for handler in &mut sparse {
            if handler.catch_type.as_deref() == Some("java/lang/RuntimeException") {
                handler.catch_type = Some("java/lang/IllegalArgumentException".into());
            }
        }
        code.exception_table = sparse;
    }
    let classes = vec![class];
    let api = ApiCatalog::bundled()
        .unwrap()
        .select(&classes, &ApiOptions::default())
        .unwrap();
    let program = Program::new(&classes, &api.classes).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let output =
        sporeflower::java::decompile_class(&program, &names, 0, &Default::default()).unwrap();
    assert_eq!(output.failed_methods, 0, "{:?}", output.diagnostics);
    let run = output
        .source
        .split("int run(")
        .nth(1)
        .unwrap()
        .split("int copiedLoops(")
        .next()
        .unwrap();
    assert_eq!(
        run.matches("catch (IllegalArgumentException").count(),
        1,
        "{}",
        output.source
    );
    assert!(!output.source.contains("$dispatch"), "{}", output.source);
    assert_eq!(
        output.source.matches("SparseProtection.next()").count(),
        1,
        "shared catch loop must remain one original continuation: {}",
        output.source
    );
    let source = rebuilt.join("SparseProtection.java");
    fs::write(&source, output.source).unwrap();
    checked(
        Command::new(crate::common::javac())
            .args(["--release", "8", "-d"])
            .arg(&rebuilt)
            .arg(&source),
    );
    let actual = checked(
        Command::new(crate::common::java())
            .arg("-cp")
            .arg(&rebuilt)
            .arg("SparseProtection"),
    );
    assert_eq!(actual, expected);
}

#[test]
fn trimmed_inner_catch_keeps_the_dispatch_of_its_field_write() {
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("Trimmed.java");
    for (receiver, on_io) in [("this", "5"), ("other", "escaped")] {
        fs::write(
            &file,
            r#"class Trimmed {
                int n;
                boolean failed;
                void step(int i) throws java.io.IOException {
                    if (i == 1) throw new java.io.IOException();
                    if (i == 2) throw new IllegalStateException();
                }
                int run(Trimmed other, int i) {
                    try {
                        try { step(i); }
                        catch (java.io.IOException e) { RECEIVER.failed = true; }
                        n++;
                    } catch (RuntimeException e) { return -1; }
                    n += 4;
                    return n;
                }
                public static void main(String[] args) {
                    for (int i = 0; i < 3; i++) {
                        try { System.out.println(new Trimmed().run(null, i)); }
                        catch (NullPointerException e) { System.out.println("escaped"); }
                    }
                }
            }"#
            .replace("RECEIVER", receiver),
        )
        .unwrap();
        crate::common::compile(std::slice::from_ref(&file), work.path(), None);
        let mut class =
            ClassFile::parse(&fs::read(work.path().join("Trimmed.class")).unwrap()).unwrap();
        let method = class.methods.iter_mut().find(|m| m.name == "run").unwrap();
        let code = method.code.as_mut().unwrap();
        let [inner, outer] = code.exception_table.as_mut_slice() else {
            panic!("expected nested catches")
        };
        // Punch a hole in the outer range at the catch entry, ending after putfield.
        let store = bytecode::decode(&code.bytes)
            .unwrap()
            .into_iter()
            .find(|i| i.pc >= inner.handler_pc && i.opcode == 0xb5)
            .unwrap();
        let mut tail = outer.clone();
        tail.start_pc = store.pc + 3;
        outer.end_pc = inner.handler_pc;
        code.exception_table.push(tail);
        let classes = [class];
        let api = ApiCatalog::bundled()
            .unwrap()
            .select(&classes, &Default::default())
            .unwrap();
        let program = Program::new(&classes, &api).unwrap();
        let names = NamePlan::build(&program, &Default::default()).unwrap();
        for preserve_bytecode in [false, true] {
            let opts = sporeflower::java::JavaOptions {
                preserve_bytecode,
                ..Default::default()
            };
            let out = sporeflower::java::decompile_class(&program, &names, 0, &opts).unwrap();
            assert_eq!(out.failed_methods, 0, "{:?}", out.diagnostics);
            let body = crate::common::source::method(&out.source, "run");
            if receiver == "this" {
                assert_eq!(body.matches("catch (RuntimeException").count(), 1, "{body}");
                let (_, inner_catch) = body.split_once("catch (IOException").unwrap();
                let (join, _) = inner_catch.split_once("catch (RuntimeException").unwrap();
                assert!(join.contains("this.n"), "{body}");
            }
            let (_, after_catch) = body.rsplit_once("return -1;").unwrap();
            assert!(
                after_catch.contains("+= 4;") || after_catch.contains("+ 4;"),
                "{body}"
            );
            fs::write(&file, out.source).unwrap();
            crate::common::compile(std::slice::from_ref(&file), work.path(), None);
            assert_eq!(
                crate::common::execute(work.path(), "Trimmed"),
                format!("5\n{on_io}\n-1\n").as_bytes()
            );
        }
    }
}

#[test]
fn a_type_test_outside_the_catch_all_allows_shared_cleanup_only_if_its_target_resolves() {
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("TypeTestCleanup.java");
    fs::write(
        &file,
        r#"class TypeTestCleanup {
            static native void action();
            static native void clean();
            static boolean probe(Object value) {
                boolean result = false;
                try { action(); }
                catch (Exception e) { result = value instanceof java.io.UnsupportedEncodingException; }
                finally { clean(); }
                return result;
            }
            static boolean covered(Object value) {
                boolean result = false;
                try { action(); }
                catch (Throwable e) { result = value instanceof java.io.UnsupportedEncodingException; }
                finally { clean(); }
                return result;
            }
            static boolean element(Object[] values) {
                boolean result = false;
                try { action(); }
                catch (Exception e) { result = values[0] instanceof java.io.UnsupportedEncodingException; }
                finally { clean(); }
                return result;
            }
        }"#,
    )
    .unwrap();
    crate::common::compile(&[file], work.path(), None);
    let mut class =
        ClassFile::parse(&fs::read(work.path().join("TypeTestCleanup.class")).unwrap()).unwrap();
    for probe in class
        .methods
        .iter_mut()
        .filter(|m| m.name == "probe" || m.name == "element")
    {
        let code = probe.code.as_mut().unwrap();
        let test = bytecode::decode(&code.bytes)
            .unwrap()
            .into_iter()
            .find(|i| i.opcode == 0xc1)
            .unwrap()
            .pc;
        // The original handler skips cleanup if evaluating the operand or
        // resolving the target fails, as in UC Browser 8.2.
        let initial = code.exception_table.len();
        code.exception_table
            .retain(|h| h.catch_type.is_some() || !(h.start_pc..h.end_pc).contains(&test));
        assert_eq!(code.exception_table.len() + 1, initial);
    }
    const CORE: &str = "java/io/UnsupportedEncodingException";
    for (target, guaranteed) in [
        (CORE, true),
        ("[Ljava/io/UnsupportedEncodingException;", true),
        ("[[Ljavax/microedition/io/SocketConnection;", false),
        ("[[I", true),
    ] {
        let mut class = class.clone();
        for constant in &mut class.constant_pool.entries {
            if let sporeflower::classfile::Constant::Utf8(name) = constant
                && name == CORE
            {
                target.clone_into(name);
            }
        }
        let classes = [class];
        let api = ApiCatalog::bundled()
            .unwrap()
            .select(&classes, &Default::default())
            .unwrap();
        // Explicit classpath replacements can differ on the device.
        let replacement: Vec<_> = api
            .classes
            .iter()
            .filter(|c| c.name == CORE)
            .cloned()
            .collect();
        for override_target in [false, true] {
            let libraries = sporeflower::program::Libraries {
                explicit: if override_target { &replacement } else { &[] },
                bundled: &api.classes,
            };
            let shared = guaranteed && !(override_target && target.contains(CORE));
            let program = Program::new(&classes, libraries).unwrap();
            let names = NamePlan::build(&program, &Default::default()).unwrap();
            for preserve_bytecode in [false, true] {
                let options = sporeflower::java::JavaOptions {
                    preserve_bytecode,
                    ..Default::default()
                };
                let out =
                    sporeflower::java::decompile_class(&program, &names, 0, &options).unwrap();
                assert_eq!(out.failed_methods, 0, "{:?}", out.diagnostics);
                let body = crate::common::source::method(&out.source, "probe");
                assert!(body.contains("instanceof "), "{body}");
                assert_eq!(
                    body.matches(".clean();").count() == 1,
                    shared,
                    "{target}: {body}"
                );
                assert_eq!(body.contains("finally {"), shared, "{target}: {body}");
                // The catch-all's only unshadowed edge protects the type test.
                // Keep that lexical witness even when its class is guaranteed.
                let covered = crate::common::source::method(&out.source, "covered");
                assert!(covered.contains("finally {"), "{target}: {covered}");
                assert_eq!(
                    covered.matches(".clean();").count(),
                    1,
                    "{target}: {covered}"
                );
                let element = crate::common::source::method(&out.source, "element");
                assert!(!element.contains("finally {"), "{element}");
            }
        }
    }
}
