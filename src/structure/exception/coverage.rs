//! Can these additional lexical handlers change JVM dispatch at this block?
use crate::cfg::HandlerEdge;
use crate::cfg::dispatch::{effective_with, same_dispatch, same_handler};
use crate::index::BlockId;
use crate::ir::failures;
use crate::structure::FlowGraph;
use crate::structure::analysis::MethodAnalysis;

/// A shadowed membership still marks lexical nesting if its catch can win
/// elsewhere, including another range sharing the same handler.
pub(in crate::structure) fn retain_live_catches(
    analysis: &MethodAnalysis<'_>,
    graph: &mut FlowGraph,
) {
    let Some(facts) = analysis.method else { return };
    if graph.blocks.iter().all(|block| block.handlers.is_empty()) {
        return;
    }
    let mut live = std::collections::BTreeSet::new();
    for (id, block) in analysis.ir.blocks.iter_enumerated() {
        for edge in effective_with(&block.handlers, |a, b| facts.is_subtype(a, b)) {
            let catch = (edge.target, edge.catch_type.as_deref());
            if !live.contains(&catch) && !admits(analysis, id, &[], std::slice::from_ref(edge)) {
                live.insert(catch);
            }
        }
    }
    for block in &mut graph.blocks {
        block.handlers.retain(|edge| {
            let ty = edge.catch_type.as_deref();
            // Verification can resolve a catch class even if no operation
            // ever throws it. A compile-time dependency may be absent at run time.
            live.contains(&(edge.target, ty))
                || ty.is_some_and(|name| {
                    !facts.can_use_platform_contract(name)
                        || !crate::api::ApiCatalog::bundled()
                            .is_ok_and(|api| api.baseline_java_class(name))
                })
        });
    }
}

pub(in crate::structure) fn admits(
    analysis: &MethodAnalysis<'_>,
    block: BlockId,
    short: &[HandlerEdge],
    long: &[HandlerEdge],
) -> bool {
    let Some(facts) = analysis.method else {
        return false;
    };
    if short.len() >= long.len() || !facts.can_use_platform_contract("java/lang/Exception") {
        return false;
    }
    let mut retained = short.iter().peekable();
    let mut unchanged_errors = true;
    let mut unchanged_runtime = true;
    for edge in long {
        if retained.next_if(|h| same_handler(h, edge)).is_some() {
            continue;
        }
        let disjoint = |family| {
            edge.catch_type.as_deref().is_some_and(|ty| {
                facts.complete_hierarchy(ty)
                    && facts.complete_hierarchy(family)
                    && !facts.is_subtype(ty, family)
                    && !facts.is_subtype(family, ty)
            })
        };
        // Error and Exception are separate platform families even when the
        // caller omitted their boot declarations.
        unchanged_errors &= disjoint("java/lang/Error")
            || facts.can_use_platform_contract("java/lang/Error")
                && edge
                    .catch_type
                    .as_deref()
                    .is_some_and(|ty| facts.is_subtype(ty, "java/lang/Exception"));
        unchanged_runtime &= disjoint("java/lang/RuntimeException");
    }
    if retained.next().is_some() {
        return false;
    }

    let prefix = same_dispatch(short, &long[..short.len()]);
    let same_runtime = |ty| {
        // A bundled profile can omit a concrete VM exception. Its exact class
        // is unnecessary when no added handler can catch the runtime family.
        if unchanged_runtime
            && facts.can_use_platform_contract(ty)
            && facts.can_use_platform_contract("java/lang/RuntimeException")
        {
            return true;
        }
        let catches = |h: &&HandlerEdge| {
            h.catch_type
                .as_deref()
                .is_none_or(|t| facts.is_subtype(ty, t))
        };
        let original = short.iter().find(catches);
        if prefix && original.is_some() {
            return true;
        }
        facts.complete_hierarchy(ty)
            && match (original, long.iter().find(catches)) {
                (Some(a), Some(b)) => same_handler(a, b),
                (None, None) => true,
                _ => false,
            }
    };
    let changed = |failure, point| {
        analysis.may_throw_at(failure, point, !unchanged_errors, |ty| !same_runtime(ty))
    };
    let ir = analysis.ir;
    let body = &ir.blocks[block];
    !body
        .statements
        .iter()
        .enumerate()
        .any(|(i, stmt)| failures::statement(ir, stmt, |f| changed(f, (block, i))))
        && !failures::terminator(ir, &body.terminator, |f| {
            changed(f, (block, body.statements.len()))
        })
}
