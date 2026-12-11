//! A split protection interval or an uncovered jump must not multiply source
//! constructs. The independent driver observes return values and failure order.
use super::support::{assert_absent, compact, method, word_count};
use crate::common;
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    bytecode,
    classfile::ClassFile,
    java::{JavaOptions, decompile_class},
    naming::NamePlan,
    program::Program,
};
use std::{fs, path::Path, sync::OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Coverage {
    Original,
    Split,
    Sparse,
}

impl Coverage {
    fn apply(self, class: &mut ClassFile) {
        if self == Self::Original {
            return;
        }
        for method in &mut class.methods {
            let Some(code) = method.code.as_mut() else {
                continue;
            };
            let instructions = bytecode::decode(&code.bytes).unwrap();
            // Each instruction sees the original ordering of handlers. Splitting
            // touches only table boundaries. Sparse also omits transfers that
            // cannot throw; their operand-producing instructions remain covered.
            let mut rows = Vec::new();
            for (i, op) in instructions.iter().enumerate() {
                if self == Self::Sparse
                    && (op.is_conditional() || matches!(op.opcode, 0xa7 | 0xaa | 0xab | 0xc8))
                {
                    continue;
                }
                let end = instructions
                    .get(i + 1)
                    .map_or(code.bytes.len() as u32, |next| next.pc);
                for h in &code.exception_table {
                    if h.start_pc <= op.pc && op.pc < h.end_pc {
                        rows.push(sporeflower::classfile::ExceptionHandler {
                            start_pc: op.pc,
                            end_pc: end,
                            ..h.clone()
                        });
                    }
                }
            }
            code.exception_table = rows;
        }
    }
}

struct Emission {
    coverage: Coverage,
    inspection: bool,
    source: String,
}

fn outputs() -> &'static [Emission] {
    static OUTPUTS: OnceLock<Vec<Emission>> = OnceLock::new();
    OUTPUTS.get_or_init(|| {
        let work = tempfile::tempdir().unwrap();
        let original = work.path().join("original");
        let file = work.path().join("RecoveryShapes.java");
        let rebuilt = work.path().join("rebuilt");
        common::compile(
            &common::sources(Path::new("tests/fixtures/source_quality/recovery")),
            &original,
            None,
        );
        let expected = common::execute(&original, "RecoveryDriver");
        fs::create_dir(&rebuilt).unwrap();
        fs::copy(
            original.join("RecoveryDriver.class"),
            rebuilt.join("RecoveryDriver.class"),
        )
        .unwrap();
        let bytes = fs::read(original.join("RecoveryShapes.class")).unwrap();
        let mut outputs = Vec::new();
        for coverage in [Coverage::Original, Coverage::Split, Coverage::Sparse] {
            let mut class = ClassFile::parse(&bytes).unwrap();
            coverage.apply(&mut class);
            let classes = [class];
            let api = ApiCatalog::bundled()
                .unwrap()
                .select(&classes, &ApiOptions::default())
                .unwrap();
            let program = Program::new(&classes, &api.classes).unwrap();
            let names = NamePlan::build(&program, &Default::default()).unwrap();
            for inspection in [false, true] {
                let emitted = decompile_class(
                    &program,
                    &names,
                    0,
                    &JavaOptions {
                        preserve_bytecode: inspection,
                        ..Default::default()
                    },
                )
                .unwrap();
                assert_eq!(
                    emitted.failed_methods, 0,
                    "{coverage:?}, inspection={inspection}: {:?}",
                    emitted.diagnostics
                );
                fs::write(&file, &emitted.source).unwrap();
                common::compile(std::slice::from_ref(&file), &rebuilt, None);
                assert_eq!(
                    common::execute(&rebuilt, "RecoveryDriver"),
                    expected,
                    "{coverage:?}, inspection={inspection}"
                );
                outputs.push(Emission {
                    coverage,
                    inspection,
                    source: emitted.source,
                });
            }
        }
        outputs
    })
}

fn check(name: &str, check_body: impl Fn(&str, bool)) {
    for output in outputs() {
        let body = method(&output.source, name);
        eprintln!(
            "{name}, {:?}, inspection={}",
            output.coverage, output.inspection
        );
        assert_absent(body, "$dispatch");
        assert_absent(body, "break label");
        check_body(body, output.inspection);
    }
}

#[test]
fn equivalent_protection_encodings_leave_the_emitted_methods_identical() {
    // Compare outputs of this build with each other, so names, formatting,
    // and new simplifications can evolve together in either mode.
    for output in outputs()
        .iter()
        .filter(|o| o.coverage != Coverage::Original)
    {
        let reference = outputs()
            .iter()
            .find(|o| o.coverage == Coverage::Original && o.inspection == output.inspection)
            .unwrap();
        for name in [
            "loop",
            "rethrowInLoop",
            "switchInTry",
            "switchAfterTry",
            "protectedChoice",
            "guardedPair",
            "guardedAlias",
            "fallback",
            "savedBeforeCall",
            "completed",
            "completedCount",
            "emptyGuards",
            "guardedCallSequence",
            "catchCallSequence",
        ] {
            assert_eq!(
                method(&output.source, name),
                method(&reference.source, name),
                "{name}, {:?}, inspection={}",
                output.coverage,
                output.inspection
            );
        }
    }
}

#[test]
fn a_success_flag_keeps_its_boolean_type_at_the_try_exit() {
    check("completed", |body, _| {
        assert_eq!(word_count(body, "int"), 0, "{body}");
        assert_eq!(word_count(body, "step"), 1, "{body}");
    });
    check("completedCount", |body, _| {
        assert_eq!(word_count(body, "boolean"), 0, "{body}");
        assert_eq!(word_count(body, "step"), 1, "{body}");
    });
}

#[test]
fn empty_inner_catch_rejoins_one_loop_inside_the_outer_handler() {
    for name in ["loop", "rethrowInLoop"] {
        check(name, |body, _| {
            assert_eq!(word_count(body, "catch"), 2, "{body}");
            assert_eq!(
                word_count(body, "while") + word_count(body, "for"),
                1,
                "{body}"
            );
            assert_eq!(word_count(body, "step"), 3, "{body}");
        });
    }
}

#[test]
fn switch_and_catches_share_their_original_boundary_and_tail() {
    for (name, covered, catches, calls) in
        [("switchInTry", true, 2, 6), ("switchAfterTry", false, 1, 5)]
    {
        check(name, |body, _| {
            assert_eq!(word_count(body, "switch"), 1, "{body}");
            assert_eq!(word_count(body, "try"), 1, "{body}");
            assert_eq!(word_count(body, "catch"), catches, "{body}");
            assert_eq!(word_count(body, "step"), calls, "{body}");
            let code = compact(body);
            let switch = code.find("switch(").unwrap();
            let catch = code.find("catch(").unwrap();
            assert_eq!(switch < catch, covered, "{body}");
        });
    }
}

#[test]
fn a_protected_choice_keeps_its_single_evaluations_across_branch_targets() {
    check("protectedChoice", |body, inspection| {
        assert_eq!(word_count(body, "catch"), 1, "{body}");
        assert_eq!(word_count(body, "step"), 5, "{body}");
        if !inspection {
            assert_eq!(word_count(body, "int"), 0, "{body}");
            assert_eq!(body.matches('?').count(), 1, "{body}");
        }
    });
}

#[test]
fn guarded_exits_and_aliases_keep_each_cleanup_inside_one_finally() {
    for (name, closes) in [("guardedPair", 2), ("guardedAlias", 1)] {
        check(name, |body, _| {
            assert_eq!(word_count(body, "finally"), 1, "{body}");
            let (protected, cleanup) = body.split_once("finally").unwrap();
            assert_eq!(word_count(protected, "close"), 0, "{body}");
            assert_eq!(word_count(cleanup, "close"), closes, "{body}");
        });
    }
}

#[test]
fn fallback_chain_uses_one_binding_while_observed_snapshots_survive() {
    check("fallback", |body, _| {
        assert_eq!(word_count(body, "String"), 1, "{body}");
        assert_eq!(word_count(body, "lookup"), 4, "{body}");
    });
    check("savedBeforeCall", |body, _| {
        assert_eq!(word_count(body, "lookup"), 2, "{body}");
        assert_eq!(word_count(body, "catch"), 1, "{body}");
    });
}

#[test]
fn empty_predicates_drop_only_discardable_reads_in_default_output() {
    check("emptyGuards", |body, inspection| {
        assert_eq!(
            word_count(body, "ordinary"),
            usize::from(inspection),
            "{body}"
        );
        assert_eq!(word_count(body, "signal"), 1, "{body}");
        assert_eq!(compact(body).matches("[0]").count(), 1, "{body}");
        assert_eq!(compact(body).matches("step(4)").count(), 1, "{body}");
    });
}

#[test]
fn shared_call_sequences_have_one_source_occurrence_after_multiple_entries() {
    for output in outputs() {
        for name in ["guardedCallSequence", "catchCallSequence"] {
            let body = method(&output.source, name);
            assert_eq!(
                word_count(body, "step"),
                4,
                "{name}, {:?}, inspection={}: {body}",
                output.coverage,
                output.inspection
            );
        }
    }
}
