//! Authored fixture workflow only: never execute a corpus application.
use crate::common::{checked, compile, javac};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_sporeflower"))
}
fn jar(path: &Path, classes: &Path, resources: &[(&str, &[u8])]) {
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for class in crate::common::files(classes, "class") {
        archive
            .start_file(
                class
                    .strip_prefix(classes)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("/"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive.write_all(&fs::read(class).unwrap()).unwrap();
    }
    for (name, bytes) in resources {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap();
}

struct Fixture {
    _temp: tempfile::TempDir,
    jar: PathBuf,
    classes: PathBuf,
    project: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("a.java");
        fs::write(
            &source,
            "package original; public class a { public static int a() { return 7; } }\n",
        )
        .unwrap();
        let classes = temp.path().join("original classes");
        compile(&[source], &classes, None);
        let input = temp.path().join("game.jar");
        jar(
            &input,
            &classes,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMIDlet-1: Fixture, /icon.class, original.a\r\n\r\n",
                ),
                ("icon.class", b"fake class resource"),
                ("assets/data.bin", &[0, 1, 2, 255]),
            ],
        );
        let project = temp.path().join("mapping project");
        fs::create_dir_all(project.join("mappings")).unwrap();
        fs::write(
            project.join("mappings/Names.map"),
            "package game; class Engine /* was original/a */ { int value() /* was a */; }\n",
        )
        .unwrap();
        Self {
            _temp: temp,
            jar: input,
            classes,
            project,
        }
    }
    fn init(&self) {
        checked(
            cli()
                .arg("init")
                .arg("--jar")
                .arg(&self.jar)
                .arg("--project")
                .arg(&self.project)
                .args(["--threads", "1"]),
        );
    }
    fn remap(&self) {
        checked(
            cli()
                .arg("remap")
                .arg("--project")
                .arg(&self.project)
                .args(["--threads", "1"]),
        );
    }
}

#[test]
fn remap_summary_reports_authored_coverage_and_semantics() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("a.java");
    fs::write(
        &source,
        r#"
package original;
class b { static int live; }
class Settings { static int x; int get() { return x; } }
public class a extends b implements Comparable<a> {
    static int dead;
    static final int LIMIT = 7;
    static final String TITLE = "title";
    int[] values;
    static { dead = LIMIT + TITLE.length(); }
    public int a(int n) { dead = n; return live; }
    public int b(int[] n) { values = n; return values[0]; }
    public int compareTo(a other) { return live; }
    public int c(int n) { return n; }
    public int d(int n) { return -n; }
    public int[] e(int[] n) { return n; }
}
"#,
    )
    .unwrap();
    let classes = temp.path().join("classes");
    compile(&[source], &classes, None);
    let input = temp.path().join("game.jar");
    jar(&input, &classes, &[("data.bin", &[1, 2, 3])]);
    let root = temp.path().join("project");
    fs::create_dir_all(root.join("mappings")).unwrap();
    let mapping = root.join("mappings/Names.map");
    fs::write(
        &mapping,
        r#"
package original;
@AlreadyMapped class Settings {}
@ValueDomain interface State { int READY = 1; }
@SlotDomain interface Entry { int STATE = 0; }
class Engine /* was a */ {
    int unused /* was dead */;
    @Domain(State.class) int[] states /* was values */;
    @Domain(State.class) int read(@Domain(State.class) int state) /* was a */;
    @DomainFromParameter(0) int identity(int value) /* was c */;
    @DomainFromParameter(0) int negate(int value) /* was d */;
    @Records(value = Entry.class, stride = 1)
    int[] copy(@Planes(value = Entry.class, stride = 4) int[] data) /* was e */;
}
"#,
    )
    .unwrap();
    let init = checked(
        cli()
            .arg("init")
            .arg("--jar")
            .arg(&input)
            .arg("--project")
            .arg(&root),
    );
    let coverage = "Coverage: 1/2 classes, 1/2 fields, 4/6 methods (62.5% members, 3 remaining)";
    let semantics = "Semantics: 2 domains, 2 values; scalars: 0 fields, 1 returns, 1 parameters";
    let arrays = "Arrays: 3; dimensions: 1 record, 1 plane; elements: 1";
    let init_text = String::from_utf8_lossy(&init.stderr);
    assert!(init_text.contains(coverage), "{init_text}");
    let remap = checked(
        cli()
            .arg("remap")
            .arg("--project")
            .arg(&root)
            .arg("--no-builtin-mappings"),
    );
    let text = String::from_utf8_lossy(&remap.stderr);
    for expected in [
        coverage,
        semantics,
        arrays,
        "Derived domains: 2 parameter returns",
        "Excluded: 3 unread fields, 1 already mapped classes",
        "decompiled/ (5 Java files; 3 classes,",
        "out/game-mapped.jar (3 classes, 1 resources)",
        "out/: coverage.md usage-priority.tsv semantic-summary.md",
    ] {
        assert!(text.contains(expected), "missing {expected:?}:\n{text}");
    }
    assert!(!text.contains("folded decisions"), "{text}");
    assert!(!text.contains("0 failed"), "{text}");
    let report = fs::read_to_string(root.join("out/coverage.md")).unwrap();
    assert!(report.contains(coverage), "{report}");
    let report = fs::read_to_string(root.join("out/semantic-summary.md")).unwrap();
    assert!(report.contains(semantics), "{report}");
    assert!(report.contains(arrays), "{report}");
    assert!(
        report.contains("Derived domains: 2 parameter returns"),
        "{report}"
    );
    assert!(
        report.contains("- `original/a.a(I)I`: return: `State`; parameter 0: `State`"),
        "{report}"
    );
    assert_eq!(report.matches("`original/a.a(I)I`").count(), 1);
    let usage = fs::read_to_string(root.join("out/usage-priority.tsv")).unwrap();
    let mut rows = usage.lines();
    assert_eq!(
        rows.next().unwrap(),
        "uses\tkind\towner\tname\tdescriptor\tsource_owner\tsource_name\tmapped\tstatus"
    );
    let rows: Vec<Vec<_>> = rows.map(|row| row.split('\t').collect()).collect();
    let first_unread = rows.iter().position(|row| row[8] == "UNREAD").unwrap();
    let unread = &rows[first_unread];
    assert_eq!(
        (unread[0], unread[1], unread[3], unread[7], unread[8]),
        ("2", "field", "dead", "true", "UNREAD")
    );
    assert_eq!(rows.len() - first_unread, 3);
    assert!(rows[first_unread..].iter().all(|row| row[8] == "UNREAD"));
    for name in ["LIMIT", "TITLE"] {
        let constant = rows.iter().find(|row| row[3] == name).unwrap();
        assert_eq!(
            (constant[0], constant[1], constant[7], constant[8]),
            ("0", "field", "false", "UNREAD")
        );
    }
    assert!(
        rows[..first_unread]
            .iter()
            .any(|row| row[0] == "0" && row[8] == "UNMAPPED")
    );
    assert!(
        rows.iter()
            .any(|row| row[3] == "values" && row[8] == "MAPPED")
    );
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("out/decompile.json")).unwrap()).unwrap();
    assert!(json["simplifications"]["folded_decisions"].is_number());
    assert_eq!(json["failed_methods"], 0);

    let quiet = checked(
        cli()
            .arg("remap")
            .arg("--project")
            .arg(&root)
            .arg("--quiet"),
    );
    assert!(quiet.stdout.is_empty());
    assert!(
        quiet.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    fs::write(
        root.join("mappings/Other.map"),
        "package alternative; @ValueDomain interface State { int OTHER = 2; }\n",
    )
    .unwrap();
    checked(
        cli()
            .arg("remap")
            .arg("--project")
            .arg(&root)
            .arg("--quiet"),
    );
    let report = fs::read_to_string(root.join("out/semantic-summary.md")).unwrap();
    assert!(report.contains("|`original.State`|Value|1|0|"), "{report}");
    assert!(
        report.contains("|`alternative.State`|Value|1|0|"),
        "{report}"
    );
    assert!(
        report.contains(
            "- `original/a.a(I)I`: return: `original.State`; parameter 0: `original.State`"
        ),
        "{report}"
    );
    let raw = checked(cli().arg("remap").arg("--project").arg(&root).arg("--raw"));
    let text = String::from_utf8_lossy(&raw.stderr);
    assert!(
        text.contains(
            "Coverage: 0/3 classes, 0/3 fields, 0/7 methods (0.0% members, 10 remaining)"
        ),
        "{text}"
    );
    assert!(text.contains("Semantics: 0 domains, 0 values"), "{text}");
    let report = fs::read_to_string(root.join("out/semantic-summary.md")).unwrap();
    assert!(
        report.contains("Semantics: 0 domains, 0 values"),
        "{report}"
    );
    assert!(!report.contains("## Domains"), "{report}");
    assert!(!report.contains("|Domain|"), "{report}");
    let usage = fs::read_to_string(root.join("out/usage-priority.tsv")).unwrap();
    assert!(
        usage.lines().last().unwrap().ends_with("\tfalse\tUNREAD"),
        "{usage}"
    );

    fs::write(&mapping, "class Missing {}\n").unwrap();
    let failed = cli()
        .arg("remap")
        .arg("--project")
        .arg(&root)
        .arg("--quiet")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Missing"));
}

#[test]
fn project_summary_resolves_reports_relative_to_the_invocation_directory() {
    let fixture = Fixture::new();
    fixture.init();
    let parent = fixture._temp.path();
    let project_name = fixture.project.file_name().unwrap();
    for directory in [
        PathBuf::from("reports"),
        PathBuf::from(project_name).join("reports"),
    ] {
        let output = checked(
            cli()
                .current_dir(parent)
                .arg("decompile")
                .arg("--project")
                .arg(project_name)
                .arg("-o")
                .arg(fixture.project.join("decompiled"))
                .arg("--mapping-report")
                .arg(&directory),
        );
        let text = String::from_utf8_lossy(&output.stderr);
        let project = fixture.project.canonicalize().unwrap();
        for name in ["coverage.md", "usage-priority.tsv", "semantic-summary.md"] {
            let report = parent.join(&directory).join(name).canonicalize().unwrap();
            let reports = report.parent().unwrap();
            let displayed = reports.strip_prefix(&project).unwrap_or(reports);
            assert!(
                text.lines().any(|line| line
                    == format!(
                        "  {}/: coverage.md usage-priority.tsv semantic-summary.md",
                        displayed.display()
                    )),
                "{text}"
            );
        }
        if directory == Path::new("reports") {
            assert!(
                !text.lines().any(|line| line.starts_with("  reports/:")),
                "{text}"
            );
            assert!(!fixture.project.join("reports").exists());
        }
    }
}

#[test]
fn project_maps_distinguish_explicit_fields_from_compiler_owned_captures() {
    use sporeflower::classfile::ClassFile;

    let temp = tempfile::tempdir().unwrap();
    let owner = temp.path().join("Owner.java");
    fs::write(
        &owner,
        r#"
        public class Owner {
            class Member { Owner owner() { return Owner.this; } }
            Member member() { return new Member(); }
            Object local() {
                class Local { Owner owner() { return Owner.this; } }
                return new Local();
            }
        }
    "#,
    )
    .unwrap();
    let original = temp.path().join("original");
    compile(&[owner], &original, None);
    // A compiler-owned outer reference can have an arbitrary JVM name.
    let member = original.join("Owner$Member.class");
    let mut bytes = fs::read(&member).unwrap();
    let offset = bytes.windows(6).position(|w| w == b"this$0").unwrap();
    bytes[offset..offset + 6].copy_from_slice(b"outer0");
    fs::write(member, bytes).unwrap();
    let input = temp.path().join("in.jar");
    jar(&input, &original, &[]);
    let project = temp.path().join("project");
    checked(
        cli()
            .arg("init")
            .arg("--jar")
            .arg(input)
            .arg("--project")
            .arg(&project),
    );
    let native = fs::read_to_string(project.join("out/mapping.tiny")).unwrap();
    assert!(
        native.contains("\tf\tLOwner;\tthis$0\tthis$0\n"),
        "{native}"
    );
    assert!(
        native.contains("\tf\tLOwner;\touter0\touter0\n"),
        "{native}"
    );
    let source = fs::read_to_string(project.join("decompiled/mapping.tiny")).unwrap();
    assert!(!source.contains("outer0"), "{source}");
    let alias = source
        .lines()
        .find_map(|line| line.strip_prefix("\tf\tLOwner;\tthis$0\t"))
        .unwrap();
    assert!(alias.starts_with("field_"), "{source}");
    let mut command = cli();
    command.arg("compile-stubs").arg("--project").arg(&project);
    if let Some(compiler) = crate::common::legacy_javac() {
        command
            .arg("--compiler-jar")
            .arg(compiler.canonicalize().unwrap())
            .args(["--source-level", "1.3", "--target-level", "1.1"]);
    } else {
        command.arg("--javac-bin").arg(javac());
    }
    checked(&mut command);
    let rebuilt = |class: &str| {
        ClassFile::parse(
            &fs::read(
                project
                    .join("out/compile-stubs/classes")
                    .join(format!("{class}.class")),
            )
            .unwrap(),
        )
        .unwrap()
    };
    assert!(
        rebuilt("Owner$1Local")
            .fields
            .iter()
            .any(|f| f.name == alias && f.descriptor == "LOwner;")
    );
    assert!(
        rebuilt("Owner$Member")
            .fields
            .iter()
            .any(|f| f.synthetic && f.descriptor == "LOwner;")
    );
}

#[test]
fn rename_comments_can_be_disabled_per_run_or_project() {
    let fixture = Fixture::new();
    fixture.init();
    let source = fixture.project.join("decompiled/game/Engine.java");
    let original = fs::read_to_string(&source).unwrap();
    assert!(original.contains("// $SF: renamed from: original/a\n"));
    assert!(original.contains("// $SF: renamed from: a\n"));
    let without_comments: String = original
        .split_inclusive('\n')
        .filter(|line| !line.trim_start().starts_with("// $SF: renamed from: "))
        .collect();
    for subcommand in ["decompile", "remap", "init"] {
        let mut command = cli();
        command
            .arg(subcommand)
            .arg("--project")
            .arg(&fixture.project)
            .args(["--no-rename-comments", "--threads", "1"]);
        match subcommand {
            "decompile" => {
                command
                    .arg("--output")
                    .arg(fixture.project.join("decompiled"));
            }
            "init" => {
                command.arg("--jar").arg(&fixture.jar).arg("--force");
            }
            _ => {}
        }
        checked(&mut command);
        assert_eq!(
            fs::read_to_string(&source).unwrap(),
            without_comments,
            "{subcommand}"
        );
    }
    let config = fixture.project.join("j2me.toml");
    fs::write(
        &config,
        format!(
            "rename_comments = false\n{}",
            fs::read_to_string(&config).unwrap()
        ),
    )
    .unwrap();
    fixture.remap();
    assert_eq!(fs::read_to_string(source).unwrap(), without_comments);
}

#[test]
fn failed_optional_report_leaves_generated_sources_and_artifacts() {
    let fixture = Fixture::new();
    fixture.init();
    let root = &fixture.project;
    let report = root.join("out/coverage.md");
    fs::rename(&report, root.join("previous-coverage.md")).unwrap();
    fs::create_dir(&report).unwrap();
    fs::write(
        root.join("mappings/Names.map"),
        "package next; class Changed /* was original/a */ {}\n",
    )
    .unwrap();
    let failed = cli()
        .arg("remap")
        .arg("--project")
        .arg(root)
        .args(["--threads", "1"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("coverage.md"));
    assert!(root.join("decompiled/next/Changed.java").is_file());
    assert!(!root.join("decompiled/game/Engine.java").exists());
    let inputs: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join("decompiled/.sporeflower-compile.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inputs["api"]["exported"], "../out/api-stubs.jar");
    assert_eq!(inputs["classpath"], serde_json::json!([]));
    assert!(inputs["bytecode_major"].is_number());
    let mapped = sporeflower::input::Input::read(&root.join("out/game-mapped.jar")).unwrap();
    assert_eq!(mapped.classes()[0].name, "next/Changed");
    assert!(
        fs::read_to_string(root.join("out/mapping.tiny"))
            .unwrap()
            .contains("next/Changed")
    );
    fs::rename(&report, root.join("report-obstruction")).unwrap();
    fixture.remap();
    assert!(report.is_file());
    assert!(root.join("decompiled/next/Changed.java").is_file());
}

#[test]
fn bare_cli_help_and_direct_input_remain_useful() {
    let result = checked(&mut cli());
    let help = String::from_utf8(result.stdout).unwrap();
    for command in [
        "init",
        "remap",
        "extract-resources",
        "compile-stubs",
        "decompile",
    ] {
        assert!(help.contains(command), "{help}");
    }
    let fixture = Fixture::new();
    let output = fixture._temp.path().join("direct");
    checked(
        cli()
            .arg(&fixture.jar)
            .arg("-o")
            .arg(&output)
            .args(["--threads", "1"]),
    );
    assert!(output.join("original/a.java").is_file());
    assert!(output.join("mapping.tiny").is_file());
}

#[test]
fn init_remap_compile_share_names_and_preserve_authored_inputs() {
    let fixture = Fixture::new();
    fixture.init();
    let root = &fixture.project;
    assert_eq!(
        fs::read_to_string(root.join("mappings/MAPPINGS.md")).unwrap(),
        include_str!("../docs/mappings.md")
    );
    assert_eq!(
        fs::read(root.join("game.jar")).unwrap(),
        fs::read(&fixture.jar).unwrap()
    );
    assert_eq!(
        fs::read(root.join("resources/icon.class")).unwrap(),
        b"fake class resource"
    );
    assert_eq!(
        fs::read(root.join("resources/assets/data.bin")).unwrap(),
        [0, 1, 2, 255]
    );
    assert!(!root.join("resources/original/a.class").exists());
    let source = fs::read_to_string(root.join("decompiled/game/Engine.java")).unwrap();
    assert!(source.contains("static int value()"), "{source}");
    for name in [
        "mapping.tiny",
        "coverage.md",
        "usage-priority.tsv",
        "semantic-summary.md",
        "api-stubs.jar",
        "decompile.json",
        "game-mapped.jar",
    ] {
        assert!(root.join("out").join(name).is_file(), "{name}");
    }
    let mapped = sporeflower::input::Input::read(&root.join("out/game-mapped.jar")).unwrap();
    assert_eq!(mapped.classes()[0].name, "game/Engine");
    assert!(
        mapped.classes()[0]
            .methods
            .iter()
            .any(|m| m.name == "value")
    );
    let compile = || {
        checked(
            cli()
                .arg("compile-stubs")
                .arg("--project")
                .arg(root)
                .arg("--javac-bin")
                .arg(javac()),
        );
    };
    compile();
    assert!(
        root.join("out/compile-stubs/classes/game/Engine.class")
            .is_file()
    );
    fs::write(
        root.join("out/compile-stubs/classes/game/Engine.class"),
        b"edited stale class",
    )
    .unwrap();
    fs::write(
        root.join("out/compile-stubs/classes/notes.txt"),
        b"untracked output",
    )
    .unwrap();
    fs::write(
        root.join("mappings/Names.map"),
        "package next; class Renamed /* was original/a */ { int answer() /* was a */; }\n",
    )
    .unwrap();
    fixture.remap();
    assert!(!root.join("decompiled/game/Engine.java").exists());
    assert!(root.join("decompiled/next/Renamed.java").exists());
    compile();
    assert!(
        !root
            .join("out/compile-stubs/classes/game/Engine.class")
            .exists()
    );
    assert!(
        root.join("out/compile-stubs/classes/next/Renamed.class")
            .exists()
    );
    assert!(!root.join("out/compile-stubs/classes/notes.txt").exists());
}

#[test]
fn compile_saved_sources_after_original_jar_moves() {
    let fixture = Fixture::new();
    fixture.init();
    let root = &fixture.project;
    let original = root.join("game.jar");
    fs::rename(&original, fixture._temp.path().join("moved-original.jar")).unwrap();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(root)
            .arg("--javac-bin")
            .arg(javac()),
    );
    assert!(
        root.join("out/compile-stubs/classes/game/Engine.class")
            .is_file()
    );
    for command in ["remap", "decompile", "extract-resources"] {
        let result = cli()
            .arg(command)
            .arg("--project")
            .arg(root)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{command} accepted a missing JAR");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains(original.to_str().unwrap()), "{error}");
    }
}

#[test]
fn init_requires_force_and_retains_unrelated_config_and_maps() {
    let fixture = Fixture::new();
    fixture.init();
    let config = fixture.project.join("j2me.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("author_note = 'retain me'\n{original}")).unwrap();
    let before = fs::read(&config).unwrap();
    let result = cli()
        .arg("init")
        .arg("--jar")
        .arg(&fixture.jar)
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(&config).unwrap(), before);
    checked(
        cli()
            .arg("init")
            .arg("--jar")
            .arg(&fixture.jar)
            .arg("--project")
            .arg(&fixture.project)
            .args(["--force", "--threads", "1"]),
    );
    assert!(fs::read_to_string(config).unwrap().contains("retain me"));
    assert!(fixture.project.join("decompiled/game/Engine.java").exists());
}

#[test]
fn platform_init_recognizes_an_existing_hardlink_to_its_source_jar() {
    let fixture = Fixture::new();
    fs::hard_link(&fixture.jar, fixture.project.join("game.jar")).unwrap();
    let previous = fs::read(&fixture.jar).unwrap();
    fixture.init();
    assert_eq!(fs::read(&fixture.jar).unwrap(), previous);
    assert!(fixture.project.join("decompiled/game/Engine.java").exists());
}

#[test]
fn platform_compilation_handles_unicode_paths_and_saved_inputs() {
    let fixture = Fixture::new();
    fixture.init();
    let saved: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.project.join("decompiled/.sporeflower-compile.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["api"]["exported"], "../out/api-stubs.jar");
    let project = fixture._temp.path().join("проект 日本語");
    fs::rename(&fixture.project, &project).unwrap();
    let stubs = project.join("добавленные sources");
    fs::create_dir(&stubs).unwrap();
    fs::write(stubs.join("Ω.java"), "public class Ω { int value = 7; }\n").unwrap();
    let build = fixture._temp.path().join("сборка 日本語");
    let mut commands = vec![{
        let mut command = cli();
        command.arg("compile-stubs").arg("--javac-bin").arg(javac());
        command
    }];
    if let Some(legacy) = crate::common::legacy_javac() {
        // Exercise the Java launcher classpath as well as the compiler's paths.
        let jar = project.join("компилятор.jar");
        fs::copy(legacy, &jar).unwrap();
        let mut command = cli();
        command
            .arg("compile-stubs")
            .arg("--compiler-jar")
            .arg(jar.canonicalize().unwrap())
            .arg("--java-bin")
            .arg(crate::common::java())
            .args(["--source-level", "1.3", "--target-level", "1.1"]);
        commands.push(command);
    }
    for mut command in commands {
        checked(
            command
                .arg("--project")
                .arg(&project)
                .arg("--stubs-src")
                .arg(&stubs)
                .arg("--out-dir")
                .arg(&build)
                // Simulate a pre-JDK-18 locale that cannot read our UTF-8
                // argument file unless compile-stubs explicitly selects it.
                .env("JAVA_TOOL_OPTIONS", "-Dfile.encoding=US-ASCII"),
        );
        assert!(build.join("classes/game/Engine.class").is_file());
        assert!(build.join("classes/Ω.class").is_file());
    }
}

#[test]
fn platform_output_hardlink_cannot_overwrite_an_input() {
    let fixture = Fixture::new();
    let alias = fixture._temp.path().join("summary.json");
    fs::hard_link(&fixture.jar, &alias).unwrap();
    let previous = fs::read(&fixture.jar).unwrap();
    let output = fixture._temp.path().join("sources");
    let result = cli()
        .arg(&fixture.jar)
        .arg(&output)
        .arg("--json")
        .arg(alias)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("output collision"));
    assert!(!output.exists());
    assert_eq!(fs::read(&fixture.jar).unwrap(), previous);
}

#[cfg(windows)]
#[test]
fn platform_drive_relative_output_collision_is_rejected_before_writes() {
    use std::path::{Component, Prefix};
    let fixture = Fixture::new();
    let root = fixture._temp.path().canonicalize().unwrap();
    let Some(Component::Prefix(prefix)) = root.components().next() else {
        panic!("temporary directory has no drive prefix");
    };
    let drive = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => char::from(drive),
        _ => panic!("temporary directory must be on a drive for this test"),
    };
    for output in [format!("{drive}:generated"), "generated".into()] {
        let result = cli()
            .current_dir(&root)
            .arg("game.jar")
            .arg(output)
            .args(["--stubs", "generated"])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("output collision"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!root.join("generated").exists());
    }
}

#[test]
fn extraction_replaces_generated_resources_and_rejects_archive_traversal() {
    let fixture = Fixture::new();
    fixture.init();
    let resource = fixture.project.join("resources/assets/data.bin");
    fs::write(&resource, b"local edit").unwrap();
    checked(
        cli()
            .arg("extract-resources")
            .arg("--project")
            .arg(&fixture.project),
    );
    assert_eq!(fs::read(&resource).unwrap(), [0, 1, 2, 255]);
    let unrelated = fixture.project.join("resources/notes.txt");
    fs::write(&unrelated, b"untracked notes").unwrap();
    jar(
        &fixture.project.join("game.jar"),
        &fixture.classes,
        &[("new.dat", b"fresh")],
    );
    checked(
        cli()
            .arg("extract-resources")
            .arg("--project")
            .arg(&fixture.project),
    );
    assert!(!resource.exists());
    assert!(!unrelated.exists());
    assert!(!fixture.project.join("resources/icon.class").exists());
    let fresh = fixture.project.join("resources/new.dat");
    assert_eq!(fs::read(&fresh).unwrap(), b"fresh");
    jar(
        &fixture.project.join("game.jar"),
        &fixture.classes,
        &[("../escaped.bin", b"bad")],
    );
    let result = cli()
        .arg("extract-resources")
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!fixture.project.join("escaped.bin").exists());
    assert_eq!(fs::read(&fresh).unwrap(), b"fresh");
}

#[test]
fn extraction_rejects_a_source_jar_inside_its_output_directory() {
    let fixture = Fixture::new();
    fixture.init();
    let input = fixture.project.join("resources/input.jar");
    fs::rename(fixture.project.join("game.jar"), &input).unwrap();
    fs::write(
        fixture.project.join("j2me.toml"),
        "jar = 'resources/input.jar'\n",
    )
    .unwrap();
    let before = fs::read(&input).unwrap();
    let result = cli()
        .arg("extract-resources")
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("inside resource output"));
    assert_eq!(fs::read(input).unwrap(), before);
    assert_eq!(
        fs::read(fixture.project.join("resources/assets/data.bin")).unwrap(),
        [0, 1, 2, 255]
    );
}

#[test]
fn invalid_project_mapping_keeps_previous_artifacts() {
    let fixture = Fixture::new();
    fixture.init();
    let paths = [
        "decompiled/game/Engine.java",
        "decompiled/.sporeflower-compile.json",
        "out/game-mapped.jar",
        "out/api-stubs.jar",
        "out/mapping.tiny",
    ];
    let previous: Vec<_> = paths
        .iter()
        .map(|p| fs::read(fixture.project.join(p)).unwrap())
        .collect();
    fs::write(
        fixture.project.join("mappings/Names.map"),
        "class Missing /* was absent/Class */ {}\n",
    )
    .unwrap();
    let result = cli()
        .arg("remap")
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .unwrap();
    assert!(!result.status.success());
    for (path, bytes) in paths.iter().zip(previous) {
        assert_eq!(fs::read(fixture.project.join(path)).unwrap(), bytes);
    }
}

#[test]
fn configured_compiler_is_honored_and_failure_clears_previous_classes() {
    let fixture = Fixture::new();
    fixture.init();
    let config = fixture.project.join("j2me.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!(
            "{text}\n[compiler]\nbackend = 'javac'\njavac = {}\njava_release = 8\n",
            serde_json::to_string(javac().to_str().unwrap()).unwrap()
        ),
    )
    .unwrap();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project),
    );
    let class = fixture
        .project
        .join("out/compile-stubs/classes/game/Engine.class");
    assert!(class.is_file());
    fs::write(
        fixture.project.join("decompiled/game/Engine.java"),
        "not Java",
    )
    .unwrap();
    let result = cli()
        .arg("compile-stubs")
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!class.exists());
    let report: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.project.join("out/compile-stubs/result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["success"], false);
}

#[test]
fn compilation_rejects_inputs_inside_its_class_output() {
    let fixture = Fixture::new();
    fixture.init();
    let classes = fixture.project.join("out/compile-stubs/classes");
    fs::create_dir_all(&classes).unwrap();
    let source = classes.join("Custom.java");
    fs::write(&source, "class Custom {}\n").unwrap();
    let library = classes.join("Library.class");
    fs::copy(fixture.classes.join("original/a.class"), &library).unwrap();
    for option in ["--decompiled-src", "--classpath"] {
        let result = cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg(option)
            .arg(&classes)
            .arg("--api-stubs")
            .arg(fixture.project.join("out/api-stubs.jar"))
            .arg("--javac-bin")
            .arg(javac())
            .output()
            .unwrap();
        assert!(!result.status.success(), "{option}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("input"));
        assert_eq!(fs::read_to_string(&source).unwrap(), "class Custom {}\n");
        assert!(library.is_file());
    }
    let compiler = classes.join("compiler.jar");
    fs::write(&compiler, b"compiler input").unwrap();
    let result = cli()
        .arg("compile-stubs")
        .arg("--project")
        .arg(&fixture.project)
        .args(["--compiler", "ecj", "--compiler-jar"])
        .arg(&compiler)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("input"));
    assert_eq!(fs::read(compiler).unwrap(), b"compiler input");
}

#[test]
fn explicit_legacy_compiler_uses_exported_cldc_bootclasspath() {
    let Some(compiler) = crate::common::legacy_javac() else {
        return;
    };
    let fixture = Fixture::new();
    fixture.init();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--compiler-jar")
            .arg(compiler)
            .args(["--source-level", "1.3", "--target-level", "1.1"]),
    );
    let classes =
        sporeflower::input::Input::read(&fixture.project.join("out/compile-stubs/classes"))
            .unwrap();
    assert_eq!(classes.classes()[0].major_version, 45);
}

#[test]
fn configured_classpath_and_api_follow_a_moved_project() {
    let fixture = Fixture::new();
    let sdk_source = fixture._temp.path().join("Utility.java");
    fs::write(
        &sdk_source,
        "package sdk; public class Utility { public static int number() { return 3; } }\n",
    )
    .unwrap();
    let sdk_classes = fixture._temp.path().join("sdk classes");
    compile(&[sdk_source], &sdk_classes, None);
    let source = fixture._temp.path().join("a.java");
    fs::write(&source, "package original; public class a { public static int a() { return sdk.Utility.number(); } }\n").unwrap();
    compile(&[source], &fixture.classes, Some(&sdk_classes));
    jar(&fixture.jar, &fixture.classes, &[]);
    jar(&fixture.project.join("sdk.jar"), &sdk_classes, &[]);
    // Init with --force must keep project classpath settings already authored.
    fs::write(
        fixture.project.join("j2me.toml"),
        "jar = 'game.jar'\nclasspath = ['sdk.jar']\n",
    )
    .unwrap();
    checked(
        cli()
            .arg("init")
            .arg("--jar")
            .arg(&fixture.jar)
            .arg("--project")
            .arg(&fixture.project)
            .args(["--force", "--threads", "1"]),
    );
    let moved = fixture._temp.path().join("moved project");
    fs::rename(&fixture.project, &moved).unwrap();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&moved)
            .arg("--javac-bin")
            .arg(javac()),
    );
    assert!(
        moved
            .join("out/compile-stubs/classes/game/Engine.class")
            .exists()
    );
}

#[test]
fn compile_uses_the_api_exported_for_external_semantic_mappings() {
    let fixture = Fixture::new();
    let source = fixture._temp.path().join("a.java");
    fs::write(
        &source,
        "package original; public class a { public static int a() { return 1; } }\n",
    )
    .unwrap();
    compile(&[source], &fixture.classes, None);
    jar(&fixture.jar, &fixture.classes, &[]);
    fixture.init();
    fs::rename(
        fixture.project.join("mappings/Names.map"),
        fixture.project.join("mappings/Names.saved"),
    )
    .unwrap();
    let extra = fixture._temp.path().join("external.map");
    fs::write(
        &extra,
        "package game; import javax.microedition.lcdui.CanvasGameAction; class Engine /* was original/a */ { @Domain(CanvasGameAction.class) int value() /* was a */; }\n",
    )
    .unwrap();
    checked(
        cli()
            .arg("remap")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--mappings")
            .arg(&extra)
            .args(["--threads", "1"]),
    );
    let source = fs::read_to_string(fixture.project.join("decompiled/game/Engine.java")).unwrap();
    assert!(source.contains("Canvas.UP"), "{source}");
    // Compilation checks the source already generated, even if the author has
    // since begun a mapping edit that is not valid enough to regenerate yet.
    fs::write(
        fixture.project.join("mappings/Names.map"),
        "class Missing /* was absent/Class */ {}\n",
    )
    .unwrap();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--javac-bin")
            .arg(javac()),
    );
    let classes =
        sporeflower::input::Input::read(&fixture.project.join("out/compile-stubs/classes"))
            .unwrap();
    assert!(
        classes
            .classes()
            .iter()
            .any(|class| class.name == "game/Engine")
    );
}

#[test]
fn classpath_overrides_have_the_same_precedence_in_generation_and_compilation() {
    let fixture = Fixture::new();
    let sdk_source = fixture._temp.path().join("Utility.java");
    fs::write(
        &sdk_source,
        "package sdk; public class Utility { public static int old() { return 0; } }\n",
    )
    .unwrap();
    let old_classes = fixture._temp.path().join("old sdk");
    compile(std::slice::from_ref(&sdk_source), &old_classes, None);
    let old_sdk = fixture.project.join("sdk-old.jar");
    jar(&old_sdk, &old_classes, &[]);
    fs::write(
        &sdk_source,
        "package sdk; public class Utility { public static int number() { return 3; } }\n",
    )
    .unwrap();
    let new_classes = fixture._temp.path().join("new sdk");
    compile(&[sdk_source], &new_classes, None);
    let new_sdk = fixture._temp.path().join("sdk-new.jar");
    jar(&new_sdk, &new_classes, &[]);
    let source = fixture._temp.path().join("a.java");
    fs::write(&source, "package original; public class a { public static int a() { return sdk.Utility.number(); } }\n").unwrap();
    compile(&[source], &fixture.classes, Some(&new_classes));
    jar(&fixture.jar, &fixture.classes, &[]);
    fixture.init();
    let config = fixture.project.join("j2me.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("classpath = ['sdk-old.jar']\n{text}")).unwrap();
    checked(
        cli()
            .arg("remap")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--classpath")
            .arg(&new_sdk)
            .args(["--threads", "1"]),
    );
    // Generation-time CLI inputs survive into a separate compile invocation.
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--javac-bin")
            .arg(javac()),
    );
    // Explicit compiler overrides still win; repeated paths keep their latest
    // position instead of accidentally reviving the earlier SDK declaration.
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--classpath")
            .arg(&old_sdk)
            .arg("--classpath")
            .arg(&new_sdk)
            .arg("--javac-bin")
            .arg(javac()),
    );
    let failed = cli()
        .arg("compile-stubs")
        .arg("--project")
        .arg(&fixture.project)
        .arg("--classpath")
        .arg(&old_sdk)
        .arg("--javac-bin")
        .arg(javac())
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(errors.contains("number()"), "{errors}");
}

#[test]
fn custom_source_directories_require_explicit_inputs_and_direct_exports_supply_them() {
    let fixture = Fixture::new();
    fixture.init();
    let custom = fixture._temp.path().join("custom sources");
    fs::create_dir(&custom).unwrap();
    fs::write(custom.join("Custom.java"), "class Custom {}\n").unwrap();
    let failed = cli()
        .arg("compile-stubs")
        .arg("--project")
        .arg(&fixture.project)
        .arg("--decompiled-src")
        .arg(&custom)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(errors.contains("no saved compilation inputs"), "{errors}");
    assert!(errors.contains("--api-stubs"), "{errors}");
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--decompiled-src")
            .arg(&custom)
            .arg("--api-stubs")
            .arg(fixture.project.join("out/api-stubs.jar"))
            .arg("--javac-bin")
            .arg(javac()),
    );
    // A direct command's source directory carries its own API export, separate
    // from the project's remapped sources and API artifact.
    let direct = fixture._temp.path().join("direct sources");
    let direct_api = fixture._temp.path().join("direct-api.jar");
    checked(
        cli()
            .arg(&fixture.jar)
            .arg("--output")
            .arg(&direct)
            .arg("--stubs")
            .arg(&direct_api)
            .args(["--threads", "1"]),
    );
    fs::rename(
        fixture.project.join("out/api-stubs.jar"),
        fixture.project.join("out/unused-api.jar"),
    )
    .unwrap();
    checked(
        cli()
            .arg("compile-stubs")
            .arg("--project")
            .arg(&fixture.project)
            .arg("--decompiled-src")
            .arg(&direct)
            .arg("--javac-bin")
            .arg(javac()),
    );
    assert!(
        fixture
            .project
            .join("out/compile-stubs/classes/original/a.class")
            .is_file()
    );
}

#[cfg(unix)]
#[test]
fn extraction_replaces_resource_symlinks_without_touching_their_targets() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.init();
    let destination = fixture.project.join("resources/assets/data.bin");
    let outside = fixture._temp.path().join("outside.bin");
    fs::rename(&destination, &outside).unwrap();
    symlink(&outside, &destination).unwrap();
    let before = fs::read(&outside).unwrap();
    checked(
        cli()
            .arg("extract-resources")
            .arg("--project")
            .arg(&fixture.project),
    );
    assert_eq!(fs::read(outside).unwrap(), before);
    assert!(!fs::symlink_metadata(&destination).unwrap().is_symlink());
    assert_eq!(fs::read(destination).unwrap(), [0, 1, 2, 255]);
}
