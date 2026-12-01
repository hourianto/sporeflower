//! Pure local predicates simplify while heap reads and switch paths retain their effects.
use super::support::{Fixture, assert_absent, assert_contains, compact, method, word_count};
use std::sync::OnceLock;

fn body(name: &str) -> &'static str {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    method(
        FIXTURE
            .get_or_init(|| {
                Fixture::build(
                    "tests/fixtures/source_quality/branch_facts",
                    "QualityBranchFacts",
                )
            })
            .source("QualityBranchFacts"),
        name,
    )
}

#[test]
fn completed_dereferences_keep_one_original_read() {
    for name in ["completedReceiver", "completedArray"] {
        assert_eq!(body(name).matches(".length").count(), 1, "{}", body(name));
        assert_absent(body(name), "$state");
    }
}

#[test]
fn conditional_reads_writes_and_handlers_do_not_prove_nonnull() {
    for name in [
        "conditionalReceiver",
        "overwrittenReceiver",
        "caughtReceiver",
    ] {
        assert!(word_count(body(name), "null") > 0, "{}", body(name));
    }
}

#[test]
fn field_guards_keep_one_update() {
    for name in ["clamp", "instanceClamp"] {
        let body = body(name);
        assert!(compact(body).matches("if(").count() <= 2, "{body}");
        assert_eq!(body.matches("--").count(), 1, "{body}");
    }
}

#[test]
fn heap_mutation_and_synchronization_kill_field_facts() {
    for name in [
        "callChangesField",
        "writeChangesField",
        "volatileReads",
        "monitorBoundary",
        "initializerChangesField",
    ] {
        assert_contains(body(name), "<= 0");
    }
}

#[test]
fn eager_masks_preserve_effectful_and_volatile_reads() {
    assert_contains(body("nonzeroMask"), "return 3");
    assert_contains(body("effectfulMask"), "mutate()");
    assert_contains(body("volatileMask"), "changing | 1");
}

#[test]
fn path_facts_remove_neutral_short_circuit_operands() {
    assert_eq!(word_count(body("guardedComposite"), "blocked"), 1);
    assert_eq!(word_count(body("guardedConjunction"), "enabled"), 1);
    assert!(word_count(body("compoundDereference"), "null") <= 2);
    assert_eq!(word_count(body("effectfulPrefix"), "blocked"), 1);
    assert_contains(body("effectfulPrefix"), "mutateBoolean()");
}

#[test]
fn short_circuit_simplification_keeps_writes_and_effectful_prefixes() {
    assert_contains(body("changedGuard"), "||");
    assert_contains(body("changedGuard"), "mutateSelected(value)");
    assert_contains(body("determiningSuffix"), "mutateBoolean()");
}

#[test]
fn identical_complete_arms_share_one_effectful_body() {
    let body = body("sharedArms");
    assert_contains(body, "||");
    assert_eq!(body.matches("armTest(").count(), 2, "{body}");
    assert_eq!(body.matches("mutateSelected(").count(), 1, "{body}");
    assert_eq!(compact(body).matches("count=7;").count(), 1, "{body}");
}

#[test]
fn nested_switch_paths_keep_bounded_source() {
    for name in [
        "switchDefault",
        "switchSelectedCase",
        "switchEarlyBreak",
        "switchSelectedFallthrough",
    ] {
        assert!(word_count(body(name), "switch") <= 2, "{}", body(name));
        assert_absent(body(name), "$state");
    }
}

#[test]
fn switch_fallthrough_and_selector_writes_kill_exclusions() {
    for name in ["switchFallthrough", "switchChangedSelector"] {
        assert_eq!(word_count(body(name), "switch"), 2, "{}", body(name));
    }
}

#[test]
fn repeated_loop_reads_preserve_volatile_observations() {
    let plain = body("repeatedLoopBound");
    assert!(word_count(plain, "value") <= 2, "{plain}");
    let volatile = body("repeatedVolatileLoopBound");
    assert_eq!(word_count(volatile, "changing"), 2, "{volatile}");
}
