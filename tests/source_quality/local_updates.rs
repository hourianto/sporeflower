//! Local updates own both their committed value and their old expression result.
use super::support::{Fixture, assert_absent, assert_contains, method};
use std::{fs, path::Path, sync::OnceLock};

/// Retain the old stack operand across the arithmetic/store, as CLDC
/// optimizers do. The final DUP/store retains javac's debug-local frame too.
fn stack_countdown(directory: &Path) {
    let path = directory.join("QualityLocalUpdates.class");
    let mut bytes = fs::read(&path).unwrap();
    replace_countdown(
        &mut bytes,
        "stackCountdown",
        "(I)I",
        &[0x1a, 0x3c, 0x1a, 0x04, 0x64, 0x3b, 0x1b],
        &[0x1a, 0x59, 0x04, 0x64, 0x3b, 0x59, 0x3c],
    );
    // The long parameter leaves JVM slot 1 unused. The decrement remains in
    // slot 2 while its compact frame index is 1, as in CLDC countdown loops.
    replace_countdown(
        &mut bytes,
        "wideSlotCountdown",
        "(J)I",
        &[0x1c, 0x36, 0x05, 0x1c, 0x04, 0x64, 0x3d, 0x15, 0x05],
        &[0x1c, 0x59, 0x04, 0x64, 0x3d, 0x59, 0x36, 0x05, 0x00],
    );
    fs::write(path, bytes).unwrap();
}

fn replace_countdown(
    bytes: &mut [u8],
    name: &str,
    descriptor: &str,
    old: &[u8],
    replacement: &[u8],
) {
    assert_eq!(old.len(), replacement.len());
    let range = crate::common::classfile::code_range(bytes, name, descriptor);
    let start = range.start;
    let code = &bytes[range];
    let at = sporeflower::bytecode::decode(code)
        .unwrap()
        .into_iter()
        .map(|instruction| instruction.pc as usize)
        .find(|&pc| code[pc..].starts_with(old))
        .unwrap();
    let stack = u16::from_be_bytes(bytes[start - 8..start - 6].try_into().unwrap()).max(3);
    bytes[start - 8..start - 6].copy_from_slice(&stack.to_be_bytes());
    bytes[start + at..start + at + old.len()].copy_from_slice(replacement);
}

fn fixture(stripped: bool) -> &'static Fixture {
    static DEBUG: OnceLock<Fixture> = OnceLock::new();
    static STRIPPED: OnceLock<Fixture> = OnceLock::new();
    (if stripped { &STRIPPED } else { &DEBUG }).get_or_init(|| {
        let directory = "tests/fixtures/source_quality/local_updates";
        Fixture::build_transformed(
            directory,
            "QualityLocalUpdates",
            if stripped { "-g:none" } else { "-g" },
            stack_countdown,
        )
    })
}

#[test]
fn arithmetic_stores_and_iinc_recover_postfix_loop_guards() {
    for stripped in [false, true] {
        let padding = method(fixture(stripped).source("QualityLocalUpdates"), "padding");
        assert_contains(padding, "-- > 0");
        assert_absent(padding, "while (true)");
        for name in [
            "padding",
            "escapingCountdown",
            "iincCountdown",
            "earlyContinue",
            "addNegative",
            "stackCountdown",
        ] {
            let body = method(fixture(stripped).source("QualityLocalUpdates"), name);
            assert_contains(body, "-- > 0");
            assert_absent(body, "while (true)");
            if name != "earlyContinue" {
                assert_eq!(
                    body.matches("QualityLocalUpdates.mark(").count(),
                    1,
                    "{body}"
                );
            }
        }
    }
}

#[test]
fn ordinary_argument_consumers_evaluate_the_call_once() {
    for stripped in [false, true] {
        for name in ["callOld", "updateBeforeFailure"] {
            let body = method(fixture(stripped).source("QualityLocalUpdates"), name);
            assert_eq!(
                body.matches("QualityLocalUpdates.pair(").count(),
                1,
                "{body}"
            );
        }
    }
}

#[test]
fn repeated_old_values_and_earlier_new_value_observers_keep_snapshots() {
    for stripped in [false, true] {
        for name in [
            "repeatedOld",
            "oldAfterNew",
            "olderSnapshot",
            "handlerObserved",
        ] {
            let body = method(fixture(stripped).source("QualityLocalUpdates"), name);
            assert_absent(body, "++");
        }
    }
}

#[test]
fn independent_arithmetic_sentinels_do_not_become_mutations() {
    for stripped in [false, true] {
        let body = method(
            fixture(stripped).source("QualityLocalUpdates"),
            "convergenceSentinel",
        );
        assert_contains(body, " + 1");
        assert!(
            body.matches("++").count() <= 1,
            "only the iteration counter can be updated:\n{body}"
        );
        let neighbor = method(
            fixture(stripped).source("QualityLocalUpdates"),
            "independentLoopNeighbor",
        );
        assert_contains(neighbor, " + 1");
        assert_absent(neighbor, "++");
    }
}

#[test]
fn stack_countdowns_keep_slot_identity_after_wide_locals() {
    for stripped in [false, true] {
        let body = method(
            fixture(stripped).source("QualityLocalUpdates"),
            "wideSlotCountdown",
        );
        assert_contains(body, "while (");
        assert_eq!(
            body.matches("QualityLocalUpdates.pair(").count(),
            1,
            "{body}"
        );
    }
}

#[test]
fn loop_carried_commits_keep_each_effect_in_its_loop() {
    for stripped in [false, true] {
        let source = fixture(stripped).source("QualityLocalUpdates");
        let countdown = method(source, "delayedCountdown");
        assert_contains(countdown, "-- >= 0");
        assert_absent(countdown, "while (true)");
        assert_eq!(
            countdown.matches("QualityLocalUpdates.mark(").count(),
            1,
            "{countdown}"
        );
        let increment = method(source, "delayedIncrement");
        assert_eq!(
            increment.matches("QualityLocalUpdates.mark(").count(),
            1,
            "{increment}"
        );
    }
}

#[test]
fn conditional_cursor_chains_keep_each_argument_effect_once() {
    let body = method(fixture(true).source("QualityLocalUpdates"), "chainedCursor");
    assert!(body.contains("for (") || body.contains("while ("), "{body}");
    assert_absent(body, "while (true)");
    assert_contains(body, "++");
    assert_eq!(
        body.matches("QualityLocalUpdates.mark(").count(),
        3,
        "{body}"
    );
    assert_eq!(
        body.matches("QualityLocalUpdates.pair(").count(),
        2,
        "{body}"
    );
}

#[test]
fn postponed_commits_keep_outward_and_handler_observations() {
    for stripped in [false, true] {
        let source = fixture(stripped).source("QualityLocalUpdates");
        // A separate pre-commit snapshot may use postfix syntax. The escaping
        // parameter must retain its old value when the guard rejects it.
        assert_absent(
            method(source, "observedCountdown"),
            if stripped { "p0--" } else { "remaining--" },
        );
        assert_absent(method(source, "storeCommit"), "++]");
    }
}

#[test]
fn consecutive_advances_share_one_cursor() {
    let text = method(fixture(false).source("QualityLocalUpdates"), "advance");
    assert_absent(text, "cursor2");
    assert!(text.matches("cursor += 4;").count() >= 2, "{text}");
    let fields = method(fixture(false).source("QualityLocalUpdates"), "writeFields");
    assert_absent(fields, "cursor2");
    assert_contains(fields, "value + 3;");
    assert_eq!(
        fields.matches("cursor = QualityLocalUpdates.pair(").count(),
        3,
        "{fields}"
    );
}

#[test]
fn adjacent_byte_reads_use_offsets_from_one_cursor() {
    for stripped in [false, true] {
        let word = method(fixture(stripped).source("QualityLocalUpdates"), "readWord");
        // A four-byte decoder needs only the return statement. Each address is
        // relative to the same input even when the class has no debug names.
        assert_eq!(word.matches(';').count(), 1, "{word}");
        for offset in [" + 1]", " + 2]", " + 3]"] {
            assert_contains(word, offset);
        }
    }
}
