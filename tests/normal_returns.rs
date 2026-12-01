use crate::common::checked_stdout as checked;
use std::{fs, process::Command};

#[test]
fn calls_keep_invocation_order_initialization_exceptions_and_virtual_dispatch() {
    let work = tempfile::tempdir().unwrap();
    let original = work.path().join("original");
    let source = work.path().join("source");
    let rebuilt = work.path().join("rebuilt");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        crate::common::compile_command()
            .args(["-d"])
            .arg(&original)
            .arg("tests/fixtures/java/ConstantReturns.java"),
    );
    let expected = checked(
        Command::new(crate::common::java())
            .args(["-Xverify:all", "-cp"])
            .arg(&original)
            .arg("ConstantReturns"),
    );
    let api = work.path().join("api.jar");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&original)
            .arg(&source)
            .arg("--stubs")
            .arg(&api)
            .args(["--threads", "1"]),
    );
    let text = fs::read_to_string(source.join("ConstantReturns.java")).unwrap();
    // Literal results of separate calls no longer drive a whole-program
    // branch-folding pass. The runtime trace still checks their exact effects.
    for branch in ["1001", "1002", "1003", "1004"] {
        assert!(text.contains(branch), "{text}");
    }
    let java: Vec<_> = fs::read_dir(&source)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "java"))
        .collect();
    checked(
        crate::common::compile_command()
            .args(["-d"])
            .arg(&rebuilt)
            .args(&java),
    );
    assert_eq!(
        expected,
        checked(
            Command::new(crate::common::java())
                .args(["-Xverify:all", "-cp"])
                .arg(&rebuilt)
                .arg("ConstantReturns")
        )
    );
    if let Some(legacy) = crate::common::legacy_javac() {
        let out = work.path().join("legacy");
        fs::create_dir(&out).unwrap();
        checked(
            crate::common::legacy_command(legacy, &api)
                .arg("-d")
                .arg(&out)
                .args(&java),
        );
        assert_eq!(
            expected,
            checked(
                Command::new(crate::common::java())
                    .args(["-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("ConstantReturns")
            )
        );
    }
}
