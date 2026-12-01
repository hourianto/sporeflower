use crate::common::checked_stdout as checked;
use std::{fs, path::Path, process::Command};

fn boolean_descriptor(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    let matches: Vec<_> = bytes
        .windows(7)
        .enumerate()
        .filter_map(|(i, window)| (window == b"\0\x05(II)I").then_some(i))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "one shared constant-pool descriptor in {path:?}"
    );
    let offset = matches[0];
    bytes[offset + 3] = b'Z';
    bytes[offset + 4] = b'Z';
    fs::write(path, bytes).unwrap();
}

#[test]
fn boolean_equality_preserves_noncanonical_argument_slots() {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    let source = temp.path().join("source");
    let rebuilt = temp.path().join("rebuilt");
    let api = temp.path().join("api.jar");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    checked(
        crate::common::compile_command()
            .args(["-g:none", "-d"])
            .arg(&original)
            .args([
                "tests/fixtures/java/BooleanEquality.java",
                "tests/fixtures/java/BooleanEqualityDriver.java",
            ]),
    );
    for class in ["BooleanEquality", "BooleanEqualityDriver"] {
        boolean_descriptor(&original.join(format!("{class}.class")));
    }
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(original.join("BooleanEquality.class"))
            .arg(&source)
            .arg("--stubs")
            .arg(&api),
    );
    let text = fs::read_to_string(source.join("BooleanEquality.java")).unwrap();
    let method = |name| crate::common::source::method(&text, name);
    for name in ["equal", "different"] {
        let body = method(name);
        assert!(
            body.contains("p0 == p1") || body.contains("p0 != p1"),
            "{body}"
        );
        assert!(!body.contains("? 1 : 0)"), "{body}");
    }
    for name in ["exactlyTrue", "notExactlyTrue", "reversedTrue"] {
        let body = method(name);
        assert!(
            body.contains(" == true") || body.contains(" != true"),
            "{body}"
        );
        assert!(!body.contains("? 1 : 0)"), "{body}");
    }
    for name in ["normalizedTrue", "normalizedFalse"] {
        let body = method(name);
        assert_eq!(body.matches('?').count(), 1, "{body}");
        assert!(!body.contains("== 1") && !body.contains("!= 1"), "{body}");
    }
    checked(
        crate::common::compile_command()
            .args(["-d"])
            .arg(&rebuilt)
            .arg(source.join("BooleanEquality.java")),
    );
    fs::copy(
        original.join("BooleanEqualityDriver.class"),
        rebuilt.join("BooleanEqualityDriver.class"),
    )
    .unwrap();
    let run = |classes: &Path| {
        checked(
            Command::new(crate::common::java())
                .args(["-Xverify:all", "-cp"])
                .arg(classes)
                .arg("BooleanEqualityDriver"),
        )
    };
    assert_eq!(run(&original), run(&rebuilt));
    if let Some(legacy) = crate::common::legacy_javac() {
        checked(
            crate::common::legacy_command(legacy, &api)
                .arg("-d")
                .arg(&rebuilt)
                .arg(source.join("BooleanEquality.java")),
        );
        assert_eq!(run(&original), run(&rebuilt));
    }
}

/// Change only the reviewed fixture's descriptor constants and NEWARRAY's
/// component kind. Its instructions still load and pass arbitrary integer slots.
fn boolean_projection_descriptors(path: &Path) {
    fn u2(bytes: &[u8], offset: usize) -> usize {
        u16::from_be_bytes(bytes[offset..offset + 2].try_into().unwrap()) as usize
    }
    fn u4(bytes: &[u8], offset: usize) -> usize {
        u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
    }
    let mut bytes = fs::read(path).unwrap();
    let mut offset = 10;
    let count = u2(&bytes, 8);
    let mut index = 1;
    let mut code_name = None;
    while index < count {
        let tag = bytes[offset];
        offset += 1;
        match tag {
            1 => {
                let length = u2(&bytes, offset);
                offset += 2;
                let text = &bytes[offset..offset + length];
                if text == b"Code" {
                    code_name = Some(index);
                }
                let replacement: Option<&[u8]> = match text {
                    b"I" => Some(b"Z"),
                    b"[B" => Some(b"[Z"),
                    b"(II)I" => Some(b"(ZI)Z"),
                    b"(II)V" => Some(b"(ZI)V"),
                    b"(I)I" => Some(b"(I)Z"),
                    b"([BI)I" => Some(b"([ZI)Z"),
                    b"(II)Ljava/lang/String;" => Some(b"(ZI)Ljava/lang/String;"),
                    b"([BI)Ljava/lang/String;" => Some(b"([ZI)Ljava/lang/String;"),
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    assert_eq!(replacement.len(), length);
                    bytes[offset..offset + length].copy_from_slice(replacement);
                }
                offset += length;
            }
            3 | 4 | 9 | 10 | 11 | 12 | 18 => offset += 4,
            5 | 6 => {
                offset += 8;
                index += 1;
            }
            7 | 8 | 16 => offset += 2,
            15 => offset += 3,
            _ => panic!("unexpected authored constant-pool tag {tag}"),
        }
        index += 1;
    }
    offset += 6; // flags, this class, superclass
    let interfaces = u2(&bytes, offset);
    offset += 2 + interfaces * 2;
    for methods in [false, true] {
        let members = u2(&bytes, offset);
        offset += 2;
        for _ in 0..members {
            let attributes = u2(&bytes, offset + 6);
            offset += 8;
            for _ in 0..attributes {
                let name = u2(&bytes, offset);
                let length = u4(&bytes, offset + 2);
                offset += 6;
                if methods && Some(name) == code_name {
                    let code_length = u4(&bytes, offset + 4);
                    let start = offset + 8;
                    let instructions =
                        sporeflower::bytecode::decode(&bytes[start..start + code_length]).unwrap();
                    for instruction in instructions {
                        if instruction.opcode == 0xbc
                            && bytes[start + instruction.pc as usize + 1] == 8
                        {
                            bytes[start + instruction.pc as usize + 1] = 4;
                        }
                    }
                }
                offset += length;
            }
        }
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn boolean_source_choices_preserve_raw_slots_and_predicate_results() {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    let generated = temp.path().join("source");
    let api = temp.path().join("api.jar");
    fs::create_dir_all(&original).unwrap();
    checked(
        crate::common::compile_command()
            .args(["-g:none", "-d"])
            .arg(&original)
            .args([
                "tests/fixtures/java/BooleanProjection.java",
                "tests/fixtures/java/BooleanProjectionDriver.java",
            ]),
    );
    for class in [
        "BooleanProjection",
        "BooleanProjectionChild",
        "BooleanProjectionDriver",
    ] {
        boolean_projection_descriptors(&original.join(format!("{class}.class")));
    }
    let run = |classes: &Path| {
        checked(
            Command::new(crate::common::java())
                .args(["-Xint", "-Xverify:all", "-cp"])
                .arg(classes)
                .arg("BooleanProjectionDriver"),
        )
    };
    let expected = run(&original);
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(original.join("BooleanProjection.class"))
            .arg(&generated)
            .arg("--stubs")
            .arg(&api),
    );
    let source = generated.join("BooleanProjection.java");
    let text = fs::read_to_string(&source).unwrap();
    let child_generated = temp.path().join("child-source");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(original.join("BooleanProjectionChild.class"))
            .arg(&child_generated)
            .args(["--no-api", "--classpath"])
            .arg(&original),
    );
    let child_source = child_generated.join("BooleanProjectionChild.java");
    let child_text = fs::read_to_string(&child_source).unwrap();
    let method = |name: &str| {
        text.split(&format!(" {name}("))
            .nth(1)
            .unwrap()
            .split("\n    }")
            .next()
            .unwrap()
    };
    for name in [
        "parameter",
        "opposite",
        "local",
        "loop",
        "nested",
        "field",
        "array",
    ] {
        assert!(
            method(name).contains(" ? ") || method(name).contains("if ("),
            "raw result was normalized in {name}: {}",
            method(name)
        );
    }
    assert!(
        method("canonical").contains("&&"),
        "{}",
        method("canonical")
    );
    for (name, operator) in [
        ("logicalAndProjection", "&&"),
        ("logicalOrProjection", "||"),
    ] {
        let body = method(name);
        assert!(body.contains(operator), "{body}");
        assert!(
            !body.contains("? true : false") && !body.contains("!!"),
            "{body}"
        );
    }
    for delegation in [
        method("BooleanProjection"),
        crate::common::source::method(&child_text, "BooleanProjectionChild"),
    ] {
        assert!(
            delegation.contains("&&") && delegation.contains("||"),
            "{delegation}"
        );
        assert!(
            !delegation.contains("? true : false") && !delegation.contains("!!"),
            "constructor arguments must project logical operands as tests: {delegation}"
        );
    }
    assert!(method("calls").contains('?'), "{}", method("calls"));
    let exact = crate::common::source::method(&text, "exactPredicate");
    assert!(
        exact.contains("return BooleanProjection.normalizeChoice(p0, p1);"),
        "{exact}"
    );
    let virtual_call = crate::common::source::method(&text, "virtualPredicate");
    assert!(virtual_call.contains("== true"), "{virtual_call}");
    assert!(
        method("canonicalLoop").contains("||"),
        "{}",
        method("canonicalLoop")
    );
    for name in [
        "eagerParameter",
        "eagerField",
        "eagerArray",
        "eagerXor",
        "eagerLoop",
    ] {
        let body = method(name);
        assert!(!body.contains(" ? 1 : 0"), "{name}: {body}");
        assert!(!body.contains(" != 0"), "{name}: {body}");
    }
    assert!(
        !method("numericSink").contains("boolean v"),
        "{}",
        method("numericSink")
    );
    for name in ["toggle", "alternateToggle"] {
        let body = method(name);
        assert_eq!(body.matches('?').count(), 1, "{name}: {body}");
        assert!(!body.contains("||"), "{name}: {body}");
        assert!(body.contains('&'), "{name}: raw mask must remain: {body}");
    }
    assert_eq!(
        method("alternateToggle").matches('&').count(),
        1,
        "the selected !selector is exactly true, but the raw saved value still needs its mask: {}",
        method("alternateToggle")
    );
    for (name, operator) in [
        ("compoundAnd", "&="),
        ("compoundOr", "|="),
        ("compoundXor", "^="),
    ] {
        assert!(method(name).contains(operator), "{name}: {}", method(name));
    }
    for name in [
        "predicateCapture",
        "predicateArrayCapture",
        "predicateCatchCapture",
        "truthArgument",
    ] {
        let body = method(name);
        assert!(
            !body.contains("? true : false") && !body.contains("!!"),
            "{name}: {body}"
        );
    }
    assert!(
        method("truthArgument").contains("exactArgument(!"),
        "{}",
        method("truthArgument")
    );
    for name in [
        "escapingCapture",
        "maskCapture",
        "predicateResultCapture",
        "exactOneResultCapture",
        "updatedProjection",
        "comparedProjection",
    ] {
        assert!(
            method(name).contains("? true : false"),
            "{name}: {}",
            method(name)
        );
    }
    for (label, legacy) in std::iter::once(("modern", None))
        .chain(crate::common::legacy_javac().map(|compiler| ("legacy", Some(compiler))))
    {
        let rebuilt = temp.path().join(label);
        fs::create_dir_all(&rebuilt).unwrap();
        if let Some(legacy) = legacy {
            checked(
                crate::common::legacy_command(legacy, &api)
                    .arg("-d")
                    .arg(&rebuilt)
                    .args([&source, &child_source]),
            );
        } else {
            checked(
                crate::common::compile_command()
                    .args(["-d"])
                    .arg(&rebuilt)
                    .args([&source, &child_source]),
            );
        }
        fs::copy(
            original.join("BooleanProjectionDriver.class"),
            rebuilt.join("BooleanProjectionDriver.class"),
        )
        .unwrap();
        let actual = run(&rebuilt);
        assert_eq!(
            String::from_utf8_lossy(&expected),
            String::from_utf8_lossy(&actual),
            "{label} must preserve raw return bits and predicate normalization\n{text}"
        );
    }
}

#[test]
fn partial_input_keeps_public_boolean_normalization_with_an_internal_caller() {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    let source = temp.path().join("source");
    let rebuilt = temp.path().join("rebuilt");
    let api = temp.path().join("api.jar");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir_all(&rebuilt).unwrap();
    let boundary = temp.path().join("Boundary.java");
    let driver = temp.path().join("Driver.java");
    fs::write(&boundary, "public class Boundary { public static int normalize(int value) { return value != 0 ? 1 : 0; } static int internalCaller() { return normalize(0); } }").unwrap();
    fs::write(&driver, "public class Driver { public static void main(String[] args) { System.out.println(Boundary.normalize(2)); } }").unwrap();
    checked(
        crate::common::compile_command()
            .args(["-g:none", "-d"])
            .arg(&original)
            .arg(&boundary)
            .arg(&driver),
    );
    for name in ["Boundary", "Driver"] {
        let path = original.join(format!("{name}.class"));
        let mut bytes = fs::read(&path).unwrap();
        let offsets: Vec<_> = bytes
            .windows(6)
            .enumerate()
            .filter_map(|(offset, window)| (window == b"\0\x04(I)I").then_some(offset + 2))
            .collect();
        assert_eq!(offsets.len(), 1, "one method descriptor in {name}");
        bytes[offsets[0]..offsets[0] + 4].copy_from_slice(b"(Z)Z");
        fs::write(path, bytes).unwrap();
    }
    // The external raw caller is deliberately omitted from decompiler input.
    // An observed normalize(false) call must not close this public boundary.
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(original.join("Boundary.class"))
            .arg(&source)
            .arg("--stubs")
            .arg(&api),
    );
    let run = |classes: &Path| {
        checked(
            Command::new(crate::common::java())
                .args(["-Xverify:all", "-cp"])
                .arg(classes)
                .arg("Driver"),
        )
    };
    let expected = run(&original);
    assert_eq!(expected, b"1\n");
    checked(
        crate::common::compile_command()
            .arg("-d")
            .arg(&rebuilt)
            .arg(source.join("Boundary.java")),
    );
    fs::copy(original.join("Driver.class"), rebuilt.join("Driver.class")).unwrap();
    assert_eq!(run(&rebuilt), expected);
    if let Some(legacy) = crate::common::legacy_javac() {
        checked(
            crate::common::legacy_command(legacy, &api)
                .arg("-d")
                .arg(&rebuilt)
                .arg(source.join("Boundary.java")),
        );
        assert_eq!(run(&rebuilt), expected);
    }
}

#[test]
fn integer_boolean_storage_narrows_and_only_call_arguments_warn() {
    use crate::common::{compile, execute, sources};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("Bits.java");
    fs::write(
        &source,
        r#"
public class Bits {
    static final int marker = 2;
    static int field;
    static byte[] array = new byte[1];
    static int result(int value) { return value; }
    static void accept(int value, int ignored) {}
    static boolean test(boolean selected, int x) { return (selected ? x : 0) != 0; }
    public static void main(String[] args) {
        for (int i = -2; i < 4; i++) {
            field = i;
            array[0] = (byte)i;
            System.out.println(field + array[0] + result(i));
        }
        accept(2, 0);
    }
}
"#,
    )
    .unwrap();
    let original = dir.join("original");
    compile(&[source], &original, None);
    boolean_projection_descriptors(&original.join("Bits.class"));
    let expected = execute(&original, "Bits");
    assert_eq!(expected, b"0\n3\n0\n3\n0\n3\n");
    let generated = dir.join("generated");
    let report = dir.join("report.json");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&original)
            .arg(&generated)
            .arg("--json")
            .arg(&report),
    );
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    let warnings = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| s.contains("boolean"))
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("Bits.main([Ljava/lang/String;)V at bytecode")
            && warnings[0].contains("raw boolean integer 2"),
        "{warnings:?}"
    );
    assert!(
        fs::read_to_string(generated.join("Bits.java"))
            .unwrap()
            .contains("boolean marker = false;")
    );
    let rebuilt = dir.join("rebuilt");
    compile(&sources(&generated), &rebuilt, None);
    assert_eq!(execute(&rebuilt, "Bits"), expected);
}

#[test]
fn inherited_framework_callback_preserves_exact_boolean_comparison() {
    use crate::common::{compile, execute, sources};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let input = dir.join("input");
    let lib = dir.join("lib");
    let file = dir.join("Main.java");
    fs::write(
        &file,
        r#"
interface Callback { int value(int raw, int unused); }
class Framework { static int call(Callback cb) { return cb.value(2, 0); } }
class Base { public int value(int raw, int unused) { return raw == 1 ? 1 : 0; } }
public class Main extends Base implements Callback {
    public static void main(String[] args) { System.out.println(Framework.call(new Main())); }
}
"#,
    )
    .unwrap();
    compile(&[file], &input, None);
    for name in ["Base", "Callback", "Framework"] {
        boolean_descriptor(&input.join(format!("{name}.class")));
    }
    assert_eq!(execute(&input, "Main"), b"0\n");
    fs::create_dir(&lib).unwrap();
    for file in ["Callback.class", "Framework.class"] {
        fs::rename(input.join(file), lib.join(file)).unwrap();
    }
    fs::create_dir(input.join("META-INF")).unwrap();
    fs::write(
        input.join("META-INF/MANIFEST.MF"),
        "Manifest-Version: 1.0\nMain-Class: Main\n",
    )
    .unwrap();
    let generated = dir.join("generated");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(input)
            .arg(&generated)
            .arg("--classpath")
            .arg(&lib),
    );
    compile(&sources(&generated), &lib, Some(&lib));
    assert_eq!(execute(&lib, "Main"), b"0\n");
}

#[test]
fn explicit_boolean_results_use_the_supplied_implementations() {
    use crate::common::compile;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let dep = dir.join("Dependency.java");
    let source = dir.join("App.java");
    fs::write(&dep, "public class Dependency { public static int raw(int i) { return i; } public static int predicate(int i) { return i == 2 ? 1 : 0; } }").unwrap();
    fs::write(&source, "public class App { public static boolean raw(int i) { return Dependency.raw(i) == 1; } public static boolean predicate(int i) { return Dependency.predicate(i) == 1; } }").unwrap();
    let lib = dir.join("lib");
    let input = dir.join("input");
    compile(&[dep], &lib, None);
    compile(&[source], &input, Some(&lib));
    for file in [lib.join("Dependency.class"), input.join("App.class")] {
        boolean_projection_descriptors(&file);
    }
    let generated = dir.join("generated");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(input)
            .arg(&generated)
            .arg("--classpath")
            .arg(lib),
    );
    let text = fs::read_to_string(generated.join("App.java")).unwrap();
    let predicate = crate::common::source::method(&text, "predicate");
    let raw = crate::common::source::method(&text, "raw");
    assert!(
        predicate.contains("return Dependency.predicate(") && !predicate.contains("== true"),
        "{predicate}"
    );
    assert!(raw.contains("== true"), "{raw}");
}

#[test]
fn partial_inspection_keeps_truth_conversion_on_private_storage() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("Getter.java");
    // The branch distinguishes a nonzero payload from a raw field transfer.
    fs::write(&source, "public class Getter { private int state; public int value(int ignored) { return state == 0 ? 0 : 1; } }").unwrap();
    let input = dir.join("input");
    crate::common::compile(&[source], &input, None);
    let class = input.join("Getter.class");
    boolean_projection_descriptors(&class);
    for inspect in [false, true] {
        let generated = dir.join(if inspect { "inspection" } else { "default" });
        let mut command = Command::new(env!("CARGO_BIN_EXE_sporeflower"));
        command.arg(&class).arg(&generated);
        if inspect {
            command.arg("--preserve-bytecode");
        }
        checked(&mut command);
        let text = fs::read_to_string(generated.join("Getter.java")).unwrap();
        let method = crate::common::source::method(&text, "value");
        if inspect {
            assert!(!method.contains("return this.state;"), "{method}");
        } else {
            assert!(method.contains("return this.state;"), "{method}");
        }
    }
}

#[test]
fn raw_arguments_propagate_only_to_their_own_consumers() {
    use crate::common::compile;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("Mixed.java");
    fs::write(
        &source,
        r#"
public class Mixed {
    private static int a, b;
    private static void first(int x, int y) { second(x,y); }
    private static void second(int x, int y) { a = x; b = y; }
    private static boolean raw() { return a == 1; }
    private static boolean clean() { return b == 1; }
    public static void main(String[] args) throws Exception {
        Class.forName("Mixed");
        first(2,1);
        System.out.println(raw());
        System.out.println(clean());
    }
}
"#,
    )
    .unwrap();
    let input = dir.join("input");
    compile(&[source], &input, None);
    let class = input.join("Mixed.class");
    let mut bytes = fs::read(&class).unwrap();
    for (from, to) in [
        (b"\x00\x05(II)V".as_slice(), b"\x00\x05(ZZ)V".as_slice()),
        (b"\x00\x01I", b"\x00\x01Z"),
    ] {
        let start = bytes.windows(from.len()).position(|v| v == from).unwrap();
        bytes[start..start + from.len()].copy_from_slice(to);
    }
    fs::write(class, bytes).unwrap();
    fs::create_dir(input.join("META-INF")).unwrap();
    fs::write(
        input.join("META-INF/MANIFEST.MF"),
        "Manifest-Version: 1.0\nMain-Class: Mixed\n",
    )
    .unwrap();
    let generated = dir.join("generated");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&input)
            .arg(&generated),
    );
    let text = fs::read_to_string(generated.join("Mixed.java")).unwrap();
    let raw = crate::common::source::method(&text, "raw");
    let clean = crate::common::source::method(&text, "clean");
    assert!(raw.contains("== true"), "{raw}");
    assert!(
        !clean.contains("== true") && !clean.contains("!!") && !clean.contains('?'),
        "{clean}"
    );
}

#[test]
fn raw_arguments_survive_failed_lifts_and_unresolved_interface_dispatch() {
    use crate::common::{compile, execute, javac};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("RawDriver.java");
    fs::write(
        &source,
        r#"
interface Check { int isOne(int bits, int ignored); }
abstract class Middle implements Check {}
class Impl extends Middle {
    public static void main(String[] args) { RawDriver.main(args); }
    public int isOne(int bits, int ignored) { return bits == 1 ? 17 : 98; }
}
class Exact {
    static int fromFailed(int bits, int ignored) { return bits == 1 ? 17 : 98; }
    static int ordinary(int bits, int ignored) { return bits == 1 ? 17 : 98; }
}
public class RawDriver {
    static int fromInterface(Check receiver) { return receiver.isOne(2, 0); }
    static int ordinaryCaller() { return Exact.ordinary(1, 0); }
    public static void main(String[] args) {
        Runnable marker = () -> {};
        marker.run();
        System.out.println(Exact.fromFailed(2, 0));
        System.out.println(fromInterface(new Impl()));
        System.out.println(ordinaryCaller());
    }
}
"#,
    )
    .unwrap();
    let input = dir.join("input");
    fs::create_dir_all(input.join("META-INF")).unwrap();
    fs::write(
        input.join("META-INF/MANIFEST.MF"),
        "Manifest-Version: 1.0\nMain-Class: RawDriver\n",
    )
    .unwrap();
    checked(
        Command::new(javac())
            .args(["-source", "8", "-target", "8", "-g:none", "-d"])
            .arg(&input)
            .arg(source),
    );
    for name in ["RawDriver", "Check", "Impl", "Exact"] {
        boolean_descriptor(&input.join(format!("{name}.class")));
    }
    let expected = execute(&input, "RawDriver");
    assert_eq!(expected, b"98\n98\n17\n");
    for missing in ["Check.class", "Middle.class"] {
        let rebuilt = dir.join(missing).with_extension("rebuilt");
        fs::create_dir(&rebuilt).unwrap();
        for name in ["RawDriver.class", "Check.class", "Middle.class"] {
            fs::copy(input.join(name), rebuilt.join(name)).unwrap();
        }
        let withheld = dir.join(missing);
        fs::rename(input.join(missing), &withheld).unwrap();
        let generated = rebuilt.join("source");
        let output = Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&input)
            .arg(&generated)
            .output()
            .unwrap();
        fs::rename(withheld, input.join(missing)).unwrap();
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{diagnostics}");
        assert!(diagnostics.contains("invokedynamic"), "{diagnostics}");
        let exact = fs::read_to_string(generated.join("Exact.java")).unwrap();
        let ordinary = crate::common::source::method(&exact, "ordinary");
        assert!(!ordinary.contains("== true"), "{ordinary}");

        // The original caller supplies the integer 2 through each Boolean descriptor.
        // Its invokedynamic prevents lifting main, and one dispatch link was absent.
        compile(
            &[generated.join("Exact.java"), generated.join("Impl.java")],
            &rebuilt,
            Some(&rebuilt),
        );
        assert_eq!(
            execute(&rebuilt, "RawDriver"),
            expected,
            "withheld {missing}"
        );
    }
    // Classpath callers have no source-analysis pass of their own. Here the
    // resolved library interface has no visible application subclass because
    // the class that connects it to Impl is available only at runtime.
    let library = dir.join("caller-library");
    let runtime = dir.join("external-runtime");
    fs::create_dir(&library).unwrap();
    fs::create_dir(&runtime).unwrap();
    for file in ["RawDriver.class", "Check.class"] {
        fs::rename(input.join(file), library.join(file)).unwrap();
        fs::copy(library.join(file), runtime.join(file)).unwrap();
    }
    fs::rename(input.join("Middle.class"), runtime.join("Middle.class")).unwrap();
    fs::write(
        input.join("META-INF/MANIFEST.MF"),
        "Manifest-Version: 1.0\nMain-Class: Impl\n",
    )
    .unwrap();
    let external_source = dir.join("external-source");
    checked(
        Command::new(env!("CARGO_BIN_EXE_sporeflower"))
            .arg(&input)
            .arg(&external_source)
            .arg("--classpath")
            .arg(&library),
    );
    compile(
        &[
            external_source.join("Exact.java"),
            external_source.join("Impl.java"),
        ],
        &runtime,
        Some(&runtime),
    );
    assert_eq!(execute(&runtime, "Impl"), expected);
}
