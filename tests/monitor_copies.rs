use crate::common::{checked, javac};
use std::{fs, path::Path, process::Command};

#[test]
fn sparse_monitor_ranges_require_every_unprotected_field_access_to_be_nonthrowing() {
    use sporeflower::{classfile::ClassFile, java, naming::NamePlan, program::Program};
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("Sparse.java");
    fs::write(
        &source,
        r#"
        class Sparse {
            static int count;
            int value;
            void safe(Object lock) { synchronized (lock) { count += value; value++; } }
            void held(Sparse input) {
                Sparse saved = input;
                synchronized (saved) { input.value++; }
            }
            void overwritten(Sparse input) {
                Sparse saved = input;
                synchronized (saved) { input = null; input.value++; }
            }
            void guarded(Object lock, Other other) {
                synchronized (lock) { if (other != null) other.value++; }
            }
            void bypass(Object lock, Other other, boolean test) {
                if (test && other == null) return;
                synchronized (lock) { other.value++; }
            }
            void nullable(Object lock, Sparse other) { synchronized (lock) { other.value++; } }
            void division(Object lock, int by) { synchronized (lock) { count /= by; } }
            void floatDivision(Object lock, float by) { synchronized (lock) { count /= by; } }
            void doubleRemainder(Object lock, double by) { synchronized (lock) { count %= by; } }
            void foreign(Object lock) { synchronized (lock) { Other.count++; } }
            void activated(Object lock) { Other.touch(); synchronized (lock) { Other.count++; } }
            void branchLock(boolean enter) {
                if (enter) synchronized (Other.lock) { Other.count++; }
            }
            void bothPaths(Object lock, boolean test) {
                if (test) Other.touch(); else Other.count = 0;
                synchronized (lock) { Other.count++; }
            }
            void maybeLock(Object lock, boolean test) {
                synchronized (test ? Other.lock : lock) { Other.count++; }
            }
            void sometimes(Object lock, boolean activate) {
                if (activate) Other.touch();
                synchronized (lock) { Other.count++; }
            }
            void caught(Object lock) {
                try { Other.touch(); } catch (Error ignored) {}
                synchronized (lock) { Other.count++; }
            }
        }
        class Other {
            static { Escaped.saved = new Other(); }
            static Object lock = new Object();
            static int count = Integer.parseInt("bad");
            int value;
            static void touch() {}
            void afterFailure(Object lock) { synchronized (lock) { count++; } }
        }
        class Escaped {
            static Other saved;
            static Indirect second;
            static Object publish() { second = new Indirect(); throw new Error(); }
        }
        interface Defaults {
            Object value = Escaped.publish();
            default void hook() {}
        }
        class Indirect implements Defaults {
            static int count;
            void afterFailure(Object lock) { synchronized (lock) { count++; } }
        }
    "#,
    )
    .unwrap();
    checked(
        Command::new(javac())
            .args(["--release", "8", "-d"])
            .arg(work.path())
            .arg(source),
    );
    let mut classes: Vec<_> = ["Sparse", "Other", "Escaped", "Indirect", "Defaults"]
        .iter()
        .map(|name| {
            ClassFile::parse(&fs::read(work.path().join(format!("{name}.class"))).unwrap()).unwrap()
        })
        .collect();
    for method in classes.iter_mut().flat_map(|c| &mut c.methods) {
        method
            .code
            .as_mut()
            .unwrap()
            .exception_table
            .retain(|edge| edge.catch_type.is_some());
    }
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    for preserve_bytecode in [false, true] {
        let output = java::decompile_class(
            &program,
            &names,
            0,
            &java::JavaOptions {
                preserve_bytecode,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            output.source.matches("synchronized (").count(),
            8,
            "{}",
            output.source
        );
        assert_eq!(output.failed_methods, 8, "{:?}", output.diagnostics);
        assert!(
            output
                .diagnostics
                .iter()
                .any(|d| d.contains(".division") && d.contains("without releasing a monitor")),
            "{:?}",
            output.diagnostics
        );
        // The saved instance remains usable after Other.<clinit> fails, but
        // its static count access can now throw under an unreleased monitor.
        for owner in [1, 3] {
            let escaped = java::decompile_class(
                &program,
                &names,
                owner,
                &java::JavaOptions {
                    preserve_bytecode,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                escaped
                    .diagnostics
                    .iter()
                    .any(|d| d.contains(".afterFailure")),
                "{}: {:?}",
                classes[owner].name,
                escaped.diagnostics
            );
        }
        for unsafe_method in [
            "bypass",
            "overwritten",
            "nullable",
            "division",
            "foreign",
            "maybeLock",
            "sometimes",
            "caught",
        ] {
            assert!(
                output.diagnostics.iter().any(|d| d.contains(unsafe_method)),
                "{:?}",
                output.diagnostics
            );
        }
    }
}

#[test]
fn repeated_null_monitor_loads_retain_the_throwing_acquisition() {
    use sporeflower::{
        classfile::ClassFile,
        ir::decompile_method,
        structure::{PreparedIr, structure},
    };
    let mut class = ClassFile::parse(
        &fs::read("tests/fixtures/monitor_copies/classes/MonitorCopies.class").unwrap(),
    )
    .unwrap();
    // The fixture releases the parameter on both normal and exceptional exits.
    // Distinct aconst_null loads match each other but cannot release that parameter.
    for (offset, matches) in [(8, false), (23, false), (0, true)] {
        let bytes = &mut class.methods[0].code.as_mut().unwrap().bytes;
        assert_eq!(bytes[offset], 0x2a);
        bytes[offset] = 0x01;
        let ir = PreparedIr::new(decompile_method(&class, &class.methods[0]).unwrap());
        let tree = structure(&ir).unwrap();
        assert_eq!(!tree.suppressed_monitors.is_empty(), matches);
    }
    let program = sporeflower::program::Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let names = sporeflower::naming::NamePlan::build(&program, &Default::default()).unwrap();
    let output =
        sporeflower::java::decompile_class(&program, &names, 0, &Default::default()).unwrap();
    assert!(
        output
            .source
            .contains("synchronized ((java.lang.Object) null)"),
        "{}",
        output.source
    );
}

#[test]
fn separate_string_loads_release_only_the_same_interned_monitor() {
    use sporeflower::{
        classfile::{ClassFile, Constant},
        ir::decompile_method,
        structure::{PreparedIr, structure},
    };
    let mut class = ClassFile::parse(
        &fs::read("tests/fixtures/monitor_copies/classes/MonitorCopies.class").unwrap(),
    )
    .unwrap();
    let mut strings = Vec::new();
    for text in ["lock", "other"] {
        let index = class.constant_pool.entries.len() as u16;
        class
            .constant_pool
            .entries
            .extend([Constant::Utf8(text.into()), Constant::String(index)]);
        strings.push(u8::try_from(index + 1).unwrap());
    }
    for (release, matches) in [(strings[0], true), (strings[1], false)] {
        let code = class.methods[0].code.as_mut().unwrap();
        code.bytes = vec![0x12, strings[0], 0xc2, 0x12, release, 0xc3, 0xb1];
        code.exception_table.clear();
        let ir = PreparedIr::new(decompile_method(&class, &class.methods[0]).unwrap());
        assert_eq!(
            !structure(&ir).unwrap().suppressed_monitors.is_empty(),
            matches
        );
    }
}

#[test]
fn monitor_cleanup_rethrows_the_exception_from_its_actual_entry() {
    let cleared = sporeflower::classfile::ClassFile::parse(
        &fs::read("tests/fixtures/monitor_copies/classes/MonitorCopiesCleared.class").unwrap(),
    )
    .unwrap();
    let ir = sporeflower::ir::decompile_method(&cleared, &cleared.methods[0]).unwrap();
    assert!(
        sporeflower::structure::structure(&sporeflower::structure::PreparedIr::new(ir))
            .unwrap()
            .suppressed_monitors
            .is_empty(),
        "replacing the caught exception with null must not become an implicit same-exception cleanup"
    );
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let generated = work.path().join("generated");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    let class = Path::new("tests/fixtures/monitor_copies/classes/MonitorCopies.class");
    fs::copy(class, original.join("MonitorCopies.class")).unwrap();
    let support = [
        "tests/fixtures/shared_handler/EHSupport.java",
        "tests/fixtures/monitor_copies/MonitorCopiesDriver.java",
    ];
    checked(
        crate::common::compile_command()
            .args(["-classpath"])
            .arg(&original)
            .arg("-d")
            .arg(&original)
            .args(support),
    );
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(class)
            .arg(&generated)
            .args(["--no-api", "--threads", "1", "--classpath"])
            .arg(&original),
    );
    let source = generated.join("MonitorCopies.java");
    assert!(
        fs::read_to_string(&source)
            .unwrap()
            .contains("synchronized (")
    );
    checked(
        crate::common::compile_command()
            .args(["-d"])
            .arg(&rebuilt)
            .arg(source)
            .args(support),
    );
    let expected = crate::common::execute(&original, "MonitorCopiesDriver");
    let actual = crate::common::execute(&rebuilt, "MonitorCopiesDriver");
    assert_eq!(expected, actual);
    assert!(
        String::from_utf8_lossy(&actual)
            .lines()
            .all(|line| line.ends_with(":false")),
        "every normal and exceptional path must release the monitor"
    );
}

#[test]
fn finally_composes_proved_monitor_regions_without_changing_lock_ownership() {
    use sporeflower::{
        api::{ApiCatalog, ApiOptions},
        classfile::ClassFile,
        naming::NamePlan,
        program::Program,
        structure::PreparedIr,
    };
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        Command::new(javac())
            .args(["--release", "8", "-g:none", "-d"])
            .arg(&original)
            .arg("tests/fixtures/java/MonitorCleanup.java"),
    );
    let expected = crate::common::execute(&original, "MonitorCleanup");
    let classes =
        vec![ClassFile::parse(&fs::read(original.join("MonitorCleanup.class")).unwrap()).unwrap()];
    for name in [
        "nested",
        "conditional",
        "differentLocks",
        "cleanupBeforeMonitor",
    ] {
        let method = classes[0]
            .methods
            .iter()
            .find(|method| method.name == name)
            .unwrap();
        let ir = PreparedIr::new(sporeflower::ir::decompile_method(&classes[0], method).unwrap());
        let tree = sporeflower::structure::structure(&ir).unwrap();
        assert_eq!(
            format!("{tree:?}").matches("TryFinally {").count(),
            usize::from(name != "differentLocks"),
            "{name}: {tree:#?}"
        );
        if name == "cleanupBeforeMonitor" {
            assert_eq!(
                format!("{tree:?}").matches("Synchronized {").count(),
                2,
                "the retained continuation owns each nested monitor once: {tree:#?}"
            );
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
    let source = rebuilt.join("MonitorCleanup.java");
    fs::write(&source, &output.source).unwrap();
    fs::copy(
        original.join("MonitorCleanupProbe.class"),
        rebuilt.join("MonitorCleanupProbe.class"),
    )
    .unwrap();
    checked(
        Command::new(javac())
            .args(["--release", "8", "-classpath"])
            .arg(&original)
            .arg("-d")
            .arg(&rebuilt)
            .arg(&source),
    );
    assert_eq!(
        expected,
        crate::common::execute(&rebuilt, "MonitorCleanup"),
        "{}",
        output.source
    );
    if let Some(compiler) = crate::common::legacy_javac() {
        let stubs = work.path().join("api.jar");
        api.write_jar(&stubs).unwrap();
        // holdsLock is a JVM-side observation outside CLDC. Supply its helper
        // declaration to the old compiler, then retain the real implementation
        // for both executions.
        let probe = work.path().join("MonitorCleanupProbe.java");
        fs::write(
            &probe,
            "class MonitorCleanupProbe { public static native boolean held(Object lock); }",
        )
        .unwrap();
        checked(
            crate::common::legacy_command(compiler, &stubs)
                .arg("-d")
                .arg(&rebuilt)
                .arg(&source)
                .arg(&probe),
        );
        fs::copy(
            original.join("MonitorCleanupProbe.class"),
            rebuilt.join("MonitorCleanupProbe.class"),
        )
        .unwrap();
        assert_eq!(
            expected,
            crate::common::execute(&rebuilt, "MonitorCleanup"),
            "{}",
            output.source
        );
    }
}
