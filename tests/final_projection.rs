//! JVM instance ConstantValue metadata, final updates, and write receivers.
use crate::common::{checked, classfile};
use sporeflower::classfile::{ClassFile, Constant};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn compile(sources: &[PathBuf], target: &Path) {
    fs::create_dir_all(target).unwrap();
    checked(
        crate::common::compile_command()
            .args(["-d"])
            .arg(target)
            .args(sources),
    );
}

fn patch_final(path: &Path, add_constant: bool) {
    patch_final_value(path, add_constant.then_some(4));
}

fn patch_final_value(path: &Path, constant_value: Option<i32>) {
    let mut bytes = fs::read(path).unwrap();
    classfile::make_final(
        &mut bytes,
        |field| field.name.eq_ignore_ascii_case("value") && field.descriptor == "I",
        constant_value.map(Constant::Integer),
    );
    bytes[4..8].copy_from_slice(&[0, 3, 0, 45]);
    fs::write(path, bytes).unwrap();
}

#[test]
fn sibling_catches_share_the_successful_final_store() {
    use crate::common::{execute, legacy_compile, sources};
    let work = tempfile::tempdir().unwrap();
    let input = work.path().join("TwinFinal.java");
    fs::write(
        &input,
        r#"
import java.io.IOException;
class TwinFinal {
    final String text;
    static String load(int mode) throws IOException {
        if (mode == 1) throw new IOException();
        if (mode == 2) throw new RuntimeException();
        return "ok";
    }
    TwinFinal(int mode) {
        done: {
            String loaded;
            try { loaded = load(mode); }
            catch (IOException e) { text = null; break done; }
            catch (RuntimeException e) { text = null; throw e; }
            text = loaded;
        }
        System.out.println(text);
    }
    public static void main(String[] args) {
        new TwinFinal(0);
        new TwinFinal(1);
        try { new TwinFinal(2); } catch (RuntimeException e) { System.out.println("failed"); }
    }
}
"#,
    )
    .unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    let api = work.path().join("api.jar");
    compile(&[input], &original);
    let expected = execute(&original, "TwinFinal");
    for preserve in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sporeflower"));
        if preserve {
            command.arg("--preserve-bytecode");
        }
        checked(command.arg(&original).arg(&source).arg("--stubs").arg(&api));
        let text = fs::read_to_string(source.join("TwinFinal.java")).unwrap();
        assert!(text.contains("final String text;"), "{text}");
        assert_eq!(text.matches("this.text = ").count(), 2, "{text}");
        assert!(!text.contains("break "), "{text}");
        let files = sources(&source);
        if !legacy_compile(&files, &rebuilt, &api) {
            compile(&files, &rebuilt);
        }
        assert_eq!(execute(&rebuilt, "TwinFinal"), expected);
    }
}

#[test]
fn instance_constants_and_final_updates_preserve_vm_defaults_and_write_timing() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &[PathBuf::from("tests/fixtures/java/FinalProjection.java")],
        &original,
    );
    patch_final(&original.join("FinalMetadata.class"), true);
    patch_final(&original.join("FinalUpdate.class"), false);
    patch_final(&original.join("FinalOther.class"), false);
    patch_final(&original.join("FinalEarlyRead.class"), false);
    let execute = |root: &Path, other: bool| {
        let mut command = Command::new(crate::common::java());
        command
            .args(["-Xverify:all", "-cp"])
            .arg(root)
            .arg("FinalProjection");
        if other {
            command.arg("other");
        }
        checked(&mut command).stdout
    };
    let expected = execute(&original, false);
    assert_eq!(execute(&original, true), b"7:0:0:\n");
    let input = sporeflower::input::Input::read(&original).unwrap();
    let program = sporeflower::program::Program::new(input.classes(), &[]).unwrap();
    let names = sporeflower::naming::NamePlan::build(&program, &Default::default()).unwrap();
    fs::create_dir_all(&source).unwrap();
    let mut sources = Vec::new();
    for id in 0..program.own_count() {
        let rendered =
            sporeflower::java::decompile_class(&program, &names, id, &Default::default()).unwrap();
        assert_eq!(rendered.failed_methods, 0, "{:?}", rendered.diagnostics);
        if program.class(id).name == "FinalOther" {
            assert!(
                !rendered.source.contains("final int value"),
                "{}",
                rendered.source
            );
        }
        if matches!(
            program.class(id).name.as_str(),
            "FinalMetadata" | "FinalEarlyRead"
        ) {
            assert!(
                !rendered.source.contains("final int value;"),
                "{}",
                rendered.source
            );
            assert!(
                !rendered.source.contains("final int value ="),
                "{}",
                rendered.source
            );
        }
        let path = source.join(format!("{}.java", names.class_name(id)));
        fs::write(&path, rendered.source).unwrap();
        sources.push(path);
    }
    compile(&sources, &rebuilt);
    assert_eq!(execute(&rebuilt, true), execute(&original, true));
    assert_eq!(
        String::from_utf8_lossy(&execute(&rebuilt, false)),
        String::from_utf8_lossy(&expected)
    );
    let rebuilt_metadata =
        ClassFile::parse(&fs::read(rebuilt.join("FinalMetadata.class")).unwrap()).unwrap();
    let field = rebuilt_metadata
        .fields
        .iter()
        .find(|field| field.name == "value")
        .unwrap();
    assert_eq!(field.access_flags & 0x10, 0);
    assert!(field.constant_value.is_none());
}

#[test]
fn source_final_policy_preserves_publications_and_expressible_finals() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &[PathBuf::from("tests/fixtures/java/FinalContexts.java")],
        &original,
    );
    for class in [
        "FinalMethodWriter",
        "FinalRepeated",
        "FinalLoop",
        "FinalHandlerRead",
    ] {
        patch_final(&original.join(format!("{class}.class")), false);
    }
    let expected = crate::common::execute(&original, "FinalContexts");
    crate::common::decompile(&original, &source);
    for class in [
        "FinalMethodWriter",
        "FinalRepeated",
        "FinalLoop",
        "FinalHandlerRead",
    ] {
        let text = fs::read_to_string(source.join(format!("{class}.java"))).unwrap();
        assert!(!text.contains("final int value"), "{text}");
    }
    for class in ["FinalOnce", "FinalBranch"] {
        let text = fs::read_to_string(source.join(format!("{class}.java"))).unwrap();
        assert!(text.contains("final int value"), "{text}");
    }
    compile(&crate::common::sources(&source), &rebuilt);
    assert_eq!(expected, crate::common::execute(&rebuilt, "FinalContexts"));
}

#[test]
fn final_publication_inside_exception_dispatch_keeps_its_original_timing() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &[PathBuf::from("tests/fixtures/java/HelperRecovery.java")],
        &original,
    );
    let path = original.join("HelperRecovery.class");
    patch_final(&path, false);
    let mut bytes = fs::read(&path).unwrap();
    let code = classfile::code_range(&bytes, "<clinit>", "()V");
    assert_eq!(&bytes[code.end..code.end + 2], &1u16.to_be_bytes());
    // Cover the handler itself and the final publication. JVM execution still
    // publishes once, but Java's dispatch loop cannot prove definite assignment.
    let end = (code.len() - 1) as u16;
    let end_offset = code.end + 4;
    bytes[end_offset..end_offset + 2].copy_from_slice(&end.to_be_bytes());
    fs::write(&path, &bytes).unwrap();
    let expected = crate::common::execute(&original, "HelperRecoveryDriver");
    let classes = [ClassFile::parse(&bytes).unwrap()];
    let program = sporeflower::program::Program::new(&classes, &[]).unwrap();
    let names = sporeflower::naming::NamePlan::build(&program, &Default::default()).unwrap();
    let rendered =
        sporeflower::java::decompile_class(&program, &names, 0, &Default::default()).unwrap();
    assert_eq!(rendered.failed_methods, 0, "{:?}", rendered.diagnostics);
    assert_eq!(rendered.fallback_methods, 1, "{}", rendered.source);
    assert!(
        !rendered.source.contains("final int VALUE"),
        "{}",
        rendered.source
    );
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("HelperRecovery.java"), &rendered.source).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    fs::copy(
        original.join("HelperRecoveryDriver.class"),
        rebuilt.join("HelperRecoveryDriver.class"),
    )
    .unwrap();
    crate::common::compile(&crate::common::sources(&source), &rebuilt, Some(&rebuilt));
    assert_eq!(
        expected,
        crate::common::execute(&rebuilt, "HelperRecoveryDriver")
    );
}

#[test]
fn relaxed_constantvalue_fields_keep_conditional_narrowing_and_string_freshness() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &[PathBuf::from("tests/fixtures/java/FinalConstants.java")],
        &original,
    );
    for class in [
        "FinalConstantReset",
        "FinalConstantInit",
        "FinalConstantStable",
        "FinalConstantResetOrder",
    ] {
        patch_final(&original.join(format!("{class}.class")), true);
    }
    for name in [
        "FinalConstantReset",
        "FinalConstantInit",
        "FinalConstantStable",
        "FinalConstantConsumer",
    ] {
        let path = original.join(format!("{name}.class"));
        let mut bytes = fs::read(&path).unwrap();
        // IRETURN narrows to byte. Removing I2B requires the source consumer to supply its cast.
        classfile::replace_opcode(&mut bytes, "read", "(ZB)B", 0x91, 0x00);
        fs::write(path, bytes).unwrap();
    }
    let expected = crate::common::execute(&original, "FinalConstants");
    assert_eq!(expected, b"4\n1\n-127\n-127\n5\n4\nfalse\nfalse\n4\n");
    crate::common::decompile(&original, &source);
    for class in ["FinalConstantReset", "FinalConstantInit"] {
        let text = fs::read_to_string(source.join(format!("{class}.java"))).unwrap();
        assert!(!text.contains("final int value"), "{text}");
    }
    let stable = fs::read_to_string(source.join("FinalConstantStable.java")).unwrap();
    assert!(stable.contains("final int value = 4;"), "{stable}");
    compile(&crate::common::sources(&source), &rebuilt);
    assert_eq!(expected, crate::common::execute(&rebuilt, "FinalConstants"));
}

#[test]
fn mutable_nondefault_constantvalue_before_superclass_initialization_is_explicitly_unsupported() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    compile(
        &[PathBuf::from("tests/fixtures/java/FinalPreparation.java")],
        &original,
    );
    patch_final(&original.join("FinalPreparedChild.class"), true);
    assert_eq!(
        crate::common::execute(&original, "FinalPreparation"),
        b"4:9\n"
    );
    let input = sporeflower::input::Input::read(&original).unwrap();
    for ordinary_writer in [false, true] {
        let mut classes = input.classes().to_vec();
        let child = classes
            .iter()
            .position(|class| class.name == "FinalPreparedChild")
            .unwrap();
        if !ordinary_writer {
            classes[child]
                .methods
                .retain(|method| method.name != "reset");
        }
        let program = sporeflower::program::Program::new(&classes, &[]).unwrap();
        let names = sporeflower::naming::NamePlan::build(&program, &Default::default()).unwrap();
        let error =
            sporeflower::java::decompile_class(&program, &names, child, &Default::default())
                .unwrap_err();
        let text = format!("{error:#}");
        assert!(
            text.contains("ConstantValue of mutable field FinalPreparedChild.value"),
            "{text}"
        );
        assert!(text.contains("superclass initialization"), "{text}");
    }
}

#[test]
fn default_constantvalue_does_not_reset_a_superclass_callback_write() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    compile(
        &[PathBuf::from(
            "tests/fixtures/java/FinalDefaultPreparation.java",
        )],
        &original,
    );
    patch_final_value(&original.join("FinalZeroChild.class"), Some(0));
    patch_final(&original.join("FinalStableChild.class"), true);
    let expected = crate::common::execute(&original, "FinalDefaultPreparation");
    assert_eq!(expected, b"7:7:7\n4:4\n");
    crate::common::decompile(&original, &source);
    let zero = fs::read_to_string(source.join("FinalZeroChild.java")).unwrap();
    assert!(zero.contains("static int value;"), "{zero}");
    let stable = fs::read_to_string(source.join("FinalStableChild.java")).unwrap();
    assert!(stable.contains("static final int value = 4;"), "{stable}");
    compile(&crate::common::sources(&source), &rebuilt);
    assert_eq!(
        expected,
        crate::common::execute(&rebuilt, "FinalDefaultPreparation")
    );
}
