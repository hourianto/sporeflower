//! Case ownership is fixed before spelling: only independently entered,
//! terminal arms may share a source body. Comparison uses local/value identity,
//! never rendered text or a new evaluation of a scheduled producer.
use super::{
    Case, Statement,
    bound::{AssignmentValue, Simple},
};

use super::normalize::same_value;

/// Falling out of the last arm and taking the unmatched-key path both
/// complete the switch. Keep all explicit outward transfers and case keys.
pub(super) fn finish(label: &mut Option<String>, cases: &mut Vec<Case>) {
    if cases.last().is_some_and(|case| {
        case.default && case.keys.is_empty() && (case.body.is_empty()
            || matches!(case.body.as_slice(), [Statement::Break(target)] if target.is_none() || target == label))
    }) {
        cases.pop();
    }
    if label.is_some()
        && !cases
            .iter()
            .any(|case| super::completion::transfers_to(&case.body, label, false, false))
    {
        *label = None;
    }
}

pub(super) fn group(cases: &mut Vec<Case>) {
    // A final fallthrough into an empty switch exit has the same continuation
    // as an explicit break. Settle that continuation before grouping arms.
    for index in (0..cases.len().saturating_sub(1)).rev() {
        if matches!(cases[index + 1].body.as_slice(), [Statement::Break(None)])
            && super::completion::can_complete(&cases[index].body)
        {
            cases[index].body.push(Statement::Break(None));
        }
    }
    let mut index = 0;
    while index < cases.len() {
        if cases[index].default {
            cases[index].keys.clear();
        }
        let independent = index == 0 || terminal(&cases[index - 1].body);
        if independent && terminal(&cases[index].body) && !cases[index].scoped {
            let earlier = (0..index).find(|&earlier| {
                !cases[earlier].scoped
                    && terminal(&cases[earlier].body)
                    && same_body(&cases[earlier].body, &cases[index].body)
            });
            if let Some(earlier) = earlier {
                let case = cases.remove(index);
                merge_labels(&mut cases[earlier], case);
                continue;
            }
        }
        index += 1;
    }
    // Terminal-body grouping can introduce default ownership on an earlier
    // arm. Settle adjacent empty entries only after that ownership is final.
    for index in (0..cases.len().saturating_sub(1)).rev() {
        if cases[index].body.is_empty() && (cases[index].default || cases[index + 1].default) {
            // This includes a distinct bytecode GOTO projected away by recovery.
            let labels = cases.remove(index);
            merge_labels(&mut cases[index], labels);
        }
    }
}

/// Sort independent arms by their lowest numeric label, with default last.
/// Both ends of a fallthrough edge stay fixed. A trailing arm that completes
/// normally also stays last, where falling out of the switch is implicit.
pub(super) fn order_independent(cases: &mut [Case]) {
    for case in &mut *cases {
        case.keys.sort_unstable();
    }
    let key = |case: &Case| (case.default, case.keys.first().copied());
    let mut start = 0;
    for index in 0..cases.len() {
        if super::completion::can_complete(&cases[index].body) {
            if start < index {
                cases[start..index].sort_unstable_by_key(key);
            }
            start = (index + 2).min(cases.len());
        }
    }
    cases[start..].sort_unstable_by_key(key);
}

fn merge_labels(shared: &mut Case, incoming: Case) {
    shared.default |= incoming.default;
    if shared.default {
        // Source grouping can discover equivalent entries after graph
        // preparation. Default alone owns all keys in the shared arm.
        shared.keys.clear();
    } else {
        shared.keys.extend(incoming.keys);
    }
}

fn terminal(body: &[Statement]) -> bool {
    matches!(
        body.last(),
        Some(Statement::Break(_) | Statement::Continue(_) | Statement::Return(_))
    )
}

fn same_body(left: &[Statement], right: &[Statement]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| match (left, right) {
                (Statement::Break(a), Statement::Break(b))
                | (Statement::Continue(a), Statement::Continue(b)) => a == b,
                (Statement::Return(None), Statement::Return(None)) => true,
                (Statement::Return(Some(a)), Statement::Return(Some(b))) => same_value(a, b),
                (
                    Statement::Simple(Simple::Assign {
                        binding: a,
                        value: AssignmentValue::Value(av),
                        declaration: false,
                    }),
                    Statement::Simple(Simple::Assign {
                        binding: b,
                        value: AssignmentValue::Value(bv),
                        declaration: false,
                    }),
                ) => a.local == b.local && same_value(av, bv),
                _ => false,
            })
}

#[cfg(test)]
#[path = "../../../tests/unit/source_switches.rs"]
mod tests;
