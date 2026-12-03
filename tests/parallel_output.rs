//! Method workers must preserve source order and transactional helper state.
use crate::common::{compile, files};
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    classfile::ClassFile,
    java::{DecompiledClass, JavaOptions, SourceUnits},
    naming::{NameOverrides, NamePlan},
    program::{Libraries, Program},
};
use std::{fmt::Write as _, fs};

#[test]
fn method_workers_preserve_source_helpers_finals_and_diagnostics() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("DirectRethrows.java");
    let classes = work.path().join("classes");
    let mut additions = String::from(
        r#"
    final int fixed = log;
    static final int initial = log + 1;
    static int value;
    static int overwrite(int next) { value = next; return value; }
    static void $sf$rethrow0() {}
    static void $sf$className0() {}
"#,
    );
    for index in 0..64 {
        write!(
            additions,
            r#"
    static int work{index}(int result) {{
        for (int i = 0; i < 9; i++) {{
            try {{
                switch ((result + i) & 3) {{
                    case 0: result += i * 7; break;
                    case 1: result ^= i + 3; break;
                    default: result -= i;
                }}
                if ((result & 7) == 2) result += initial;
                else result -= value;
                if ((result & 15) == 5) result = 12 / (result & 3);
            }} catch (ArithmeticException e) {{ log += i; result = i; }}
        }}
        return result;
    }}
"#
        )
        .unwrap();
        if index % 16 == 0 {
            write!(
                additions,
                r#"
    static Object hidden{index}(Class kind) throws Exception {{
        try {{
            try {{ return make(kind); }}
            catch (Exception e) {{ log += {index}; throw e; }}
        }} finally {{ log += 2; }}
    }}
"#
            )
            .unwrap();
        }
    }
    let fixture = fs::read_to_string("tests/fixtures/java/DirectRethrows.java").unwrap();
    fs::write(
        &source,
        fixture.replace(
            "    public static void main",
            &(additions + "    public static void main"),
        ),
    )
    .unwrap();
    compile(&[source], &classes, None);
    let mut classes: Vec<_> = files(&classes, "class")
        .iter()
        .map(|path| ClassFile::parse(&fs::read(path).unwrap()).unwrap())
        .collect();
    for class in &mut classes {
        // Dropped exception attributes exercise inferred boundaries and the
        // numbered rethrow helpers used by the existing direct-rethrow fixture.
        for method in &mut class.methods {
            method.exceptions.clear();
        }
    }
    let class = classes
        .iter_mut()
        .find(|class| class.name == "DirectRethrows")
        .unwrap();
    assert!(
        class
            .methods
            .iter()
            .filter_map(|method| method.code.as_ref())
            .map(|code| code.bytes.len())
            .sum::<usize>()
            >= 4096,
        "fixture must exercise method batching"
    );
    class
        .fields
        .iter_mut()
        .find(|field| field.name == "value")
        .unwrap()
        .access_flags |= 0x0010;
    for name in ["brokenFirst", "brokenSecond"] {
        let mut method = class
            .methods
            .iter()
            .find(|method| method.name == "work0")
            .unwrap()
            .clone();
        method.name = name.into();
        method.code.as_mut().unwrap().bytes = vec![0xff];
        class.methods.push(method);
    }
    let api = ApiCatalog::bundled()
        .unwrap()
        .select(&classes, &ApiOptions::default())
        .unwrap();
    for preserve_bytecode in [false, true] {
        let serial = render(&classes, &api.classes, 1, preserve_bytecode, false);
        let result = &serial
            .iter()
            .find(|(name, _)| name == "DirectRethrows")
            .unwrap()
            .1;
        assert_eq!(result.failed_classes, 0);
        assert_eq!(result.failed_methods, 2, "{:?}", result.diagnostics);
        assert!(
            result.source.contains("$sf$rethrow1"),
            "fixture must allocate a colliding helper name"
        );
        assert!(result.source.contains("final int fixed"));
        let serial = serde_json::to_value(serial).unwrap();
        for workers in [2, 8] {
            assert_eq!(
                serde_json::to_value(render(
                    &classes,
                    &api.classes,
                    workers,
                    preserve_bytecode,
                    false
                ))
                .unwrap(),
                serial,
                "{workers} workers, preserve_bytecode={preserve_bytecode}"
            );
        }
    }
}

#[test]
fn inner_method_workers_preserve_shared_static_helper_containers() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("ParallelOwner.java");
    let output = work.path().join("classes");
    let mut text = String::from(
        r#"
package original;
public class ParallelOwner {
    int bias;
    public class Part {
"#,
    );
    for index in 0..64 {
        write!(
            text,
            r#"
        public int compare{index}(long left, long right) {{ return (int) (left - right); }}
        public java.io.InputStream resource{index}(String path, int mode) {{
            int value = ParallelOwner.this.bias;
            for (int i = 0; i < 7; i++) {{
                switch ((value + i) & 3) {{
                    case 0: value += i * 7; break;
                    case 1: value ^= i + 3; break;
                    default: value -= i;
                }}
                if ((value & 7) == 2) value += mode;
                else value -= mode;
                if ((value & 15) == 5) value ^= i;
            }}
            if (value == mode) return ParallelOwner.this.getClass().getResourceAsStream(path);
            return getClass().getResourceAsStream(path);
        }}
"#
        )
        .unwrap();
    }
    text.push_str("    }\n    public Part make() { return new Part(); }\n}\n");
    fs::write(&source, text).unwrap();
    compile(&[source], &output, None);
    let mut classes: Vec<_> = files(&output, "class")
        .iter()
        .map(|path| ClassFile::parse(&fs::read(path).unwrap()).unwrap())
        .collect();
    let inner = classes
        .iter_mut()
        .find(|class| class.name.ends_with("$Part"))
        .unwrap();
    assert!(
        inner
            .methods
            .iter()
            .filter_map(|method| method.code.as_ref())
            .map(|code| code.bytes.len())
            .sum::<usize>()
            >= 4096
    );
    for method in &mut inner.methods {
        if method.name.starts_with("compare") {
            // Return the JVM comparison result directly, which requires a Java
            // helper. Keep instruction offsets and the original debug scopes.
            let code = method.code.as_mut().unwrap();
            assert_eq!(code.bytes, [0x1f, 0x21, 0x65, 0x88, 0xac]);
            code.bytes[2..4].copy_from_slice(&[0x94, 0x00]);
        }
    }
    let api = ApiCatalog::bundled()
        .unwrap()
        .select(&classes, &ApiOptions::default())
        .unwrap();
    for preserve_bytecode in [false, true] {
        let serial = render(&classes, &api.classes, 1, preserve_bytecode, true);
        assert_eq!(
            serial.len(),
            1,
            "the inner class must join its enclosing unit"
        );
        let result = &serial[0].1;
        assert_eq!(result.failed_classes, 0, "{:?}", result.diagnostics);
        assert_eq!(result.failed_methods, 0, "{:?}", result.diagnostics);
        assert!(result.source.contains("public class Part {"));
        assert!(!result.source.contains("this$0"));
        assert_eq!(
            result
                .source
                .matches("private static final class $sf$Support")
                .count(),
            1
        );
        for helper in [".$sf$cmpLong(", ".$sf$resource("] {
            assert!(
                result.source.contains(helper),
                "missing inner helper call {helper}"
            );
        }
        let serial = serde_json::to_value(serial).unwrap();
        for workers in [2, 8] {
            assert_eq!(
                serde_json::to_value(render(
                    &classes,
                    &api.classes,
                    workers,
                    preserve_bytecode,
                    true
                ))
                .unwrap(),
                serial,
                "{workers} workers, preserve_bytecode={preserve_bytecode}"
            );
        }
    }
}

fn render(
    classes: &[ClassFile],
    api: &[ClassFile],
    workers: usize,
    preserve_bytecode: bool,
    relocate: bool,
) -> Vec<(String, DecompiledClass)> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .unwrap();
    pool.install(|| {
        let mut program = Program::new(
            classes,
            Libraries {
                explicit: &[],
                bundled: api,
            },
        )
        .unwrap();
        program.prepare_source(preserve_bytecode);
        let mut overrides = NameOverrides::default();
        if relocate {
            for (id, class) in classes.iter().enumerate() {
                overrides.classes.insert(
                    id,
                    format!("relocated/{}", class.name.rsplit('/').next().unwrap()),
                );
            }
        }
        let names =
            NamePlan::build_with_overrides(&program, &Default::default(), &overrides).unwrap();
        let units = SourceUnits::new(&program, &names);
        let options = JavaOptions {
            preserve_bytecode,
            ..Default::default()
        };
        (0..program.own_count())
            .filter(|&id| units.root(id) == id)
            .map(|id| {
                (
                    program.class(id).name.clone(),
                    units.decompile(&program, &names, id, &options).unwrap(),
                )
            })
            .collect()
    })
}
