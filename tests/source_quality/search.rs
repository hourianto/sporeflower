//! Search exits own their effects, while an exhausted scan falls into its fallback.
use super::support::{Fixture, assert_absent, compact, method};
use std::sync::OnceLock;

fn fixture(stripped: bool) -> &'static Fixture {
    static NAMED: OnceLock<Fixture> = OnceLock::new();
    static STRIPPED: OnceLock<Fixture> = OnceLock::new();
    if stripped {
        STRIPPED.get_or_init(|| {
            Fixture::build_stripped(
                "tests/fixtures/source_quality/search",
                "QualitySearchDriver",
            )
        })
    } else {
        NAMED.get_or_init(|| {
            Fixture::build(
                "tests/fixtures/source_quality/search",
                "QualitySearchDriver",
            )
        })
    }
}

#[test]
fn default_result_does_not_replace_the_bounded_search_counter() {
    for stripped in [false, true] {
        let body = method(fixture(stripped).source("QualitySearch"), "selectedIndex");
        assert_eq!(compact(body).matches("for(").count(), 1, "{body}");
        for syntax in ["label", "while (true)", "; true;"] {
            assert_absent(body, syntax);
        }
        assert!(body.contains(".length;"), "{body}");
        assert_eq!(body.matches("candidate(").count(), 1, "{body}");
    }
}

#[test]
fn search_defaults_stay_inside_their_enabling_guard() {
    for stripped in [false, true] {
        let body = method(fixture(stripped).source("QualitySearch"), "guardedSearch");
        assert_absent(body, "label");
        assert_eq!(compact(body).matches("for(").count(), 1, "{body}");
        assert_eq!(body.matches("candidate(").count(), 1, "{body}");
    }
}

#[test]
fn search_exits_preserve_definite_assignment_of_selected_values() {
    for stripped in [false, true] {
        let source = fixture(stripped).source("QualitySearch");
        for name in ["selectedValue", "selectedArray"] {
            let body = method(source, name);
            assert_absent(body, "= null;");
            assert_absent(body, "selected = 0;");
        }
    }
}

#[test]
fn successful_search_work_stays_inside_each_bounded_scan() {
    for stripped in [false, true] {
        let source = fixture(stripped).source("QualitySearch");
        for (name, loops) in [("fallbackSearch", 2), ("chainedFallback", 3)] {
            let body = method(source, name);
            assert_eq!(compact(body).matches("for(").count(), loops, "{body}");
            assert_eq!(compact(body).matches(":{").count(), 1, "{body}");
            assert_eq!(compact(body).matches("choose(").count(), loops, "{body}");
            assert_absent(body, "while (true)");
            assert_absent(body, "; true;");
        }
    }
}

#[test]
fn fallback_exhaustion_keeps_the_enclosing_iteration_continuation() {
    for stripped in [false, true] {
        let body = method(fixture(stripped).source("QualitySearch"), "nestedFallback");
        assert_eq!(compact(body).matches("for(").count(), 3, "{body}");
        assert_eq!(compact(body).matches(":{").count(), 1, "{body}");
        assert_absent(body, "while (true)");
        assert_absent(body, "; true;");
    }
}

#[test]
fn finite_search_decisions_keep_bounded_control() {
    for stripped in [false, true] {
        for name in ["oneShotChoice", "exhaustionEffects", "wrappedChoice"] {
            let body = method(fixture(stripped).source("QualitySearch"), name);
            for syntax in ["while (true)", "; true;", "$state"] {
                assert_absent(body, syntax);
            }
        }
    }
}

#[test]
fn private_search_results_keep_each_probe_once() {
    for stripped in [false, true] {
        for (name, probes) in [("oneShotChoice", 3), ("wrappedChoice", 1)] {
            let body = method(fixture(stripped).source("QualitySearch"), name);
            assert!(super::support::word_count(body, "boolean") <= 1, "{body}");
            assert_eq!(compact(body).matches("probe(").count(), probes, "{body}");
        }
    }
}

#[test]
fn observed_repeating_and_protected_control_keeps_its_loop() {
    for name in [
        "observedCounter",
        "twoTrips",
        "protectedRepeat",
        "effectfulBound",
    ] {
        let body = method(fixture(false).source("QualitySearch"), name);
        assert!(body.contains("for (") || body.contains("while ("), "{body}");
    }
}
