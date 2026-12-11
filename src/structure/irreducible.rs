//! A bounded source overlay for a shared linear prefix at two loop entries.
//! Dominators distinguish first-entry paths from loop-back paths.

use std::collections::BTreeMap;

use super::attempt::{RecoveryRejection, RecoveryResult, RejectionReason};
use super::{BlockId, FlowEnd, FlowGraph, Stmt, analysis::Analysis};

// Bound actual expanded source work, including inline expression descendants.
// Each accepted original prefix is copied once; there is no iterative cloning.
const PREFIX_COST_LIMIT: usize = super::duplication::BLOCK_COST_LIMIT;
const METHOD_COST_LIMIT: usize = 192;

pub(super) fn recover(graph: &FlowGraph, analysis: &Analysis) -> RecoveryResult<Vec<Stmt>> {
    let mut rejection = RecoveryRejection::at(graph.entry, RejectionReason::EntryPrefix);
    let mut splits = Vec::new();
    let mut total_cost = 0;
    for (prefix, data) in graph.blocks.iter_enumerated() {
        let FlowEnd::Goto(header) = data.end else {
            continue;
        };
        if !analysis.reachable[prefix]
            || prefix == graph.entry
            || analysis.dom.dominates(prefix, header)
            || !analysis.predecessors[prefix]
                .iter()
                .any(|&source| analysis.dom.dominates(header, source))
        {
            continue;
        }
        // Paths dominated by the header have already entered this loop. A
        // bypassing path owns a separate occurrence of its linear prefix.
        let incoming: Vec<_> = analysis.predecessors[prefix]
            .iter()
            .copied()
            .filter(|&source| analysis.reachable[source] && !analysis.dom.dominates(header, source))
            .collect();
        if incoming.is_empty() {
            continue;
        }
        if analysis.handler_entries[prefix]
            || analysis.handler_entries[header]
            || !data.handlers.is_empty()
        {
            rejection = RecoveryRejection::at(prefix, RejectionReason::EntryHandler);
            continue;
        }
        let Some(cost) = data
            .duplication_cost
            .map(usize::from)
            .filter(|&cost| cost <= PREFIX_COST_LIMIT && total_cost + cost <= METHOD_COST_LIMIT)
        else {
            rejection = RecoveryRejection::at(prefix, RejectionReason::EntryCost);
            continue;
        };
        splits.push((prefix, incoming));
        total_cost += cost;
    }
    if splits.is_empty() {
        return Err(rejection);
    }
    let mut overlay = graph.clone();
    let mut originals = BTreeMap::new();
    for (prefix, incoming) in splits {
        let clone = overlay.blocks.next_id();
        let mut data = graph.blocks[prefix].clone();
        // The clone owns one source occurrence on the external entry paths.
        data.statements_empty = false;
        overlay.blocks.push(data);
        overlay.blocks[prefix].duplication_cost = None;
        originals.insert(clone, prefix);
        for source in incoming {
            redirect(&mut overlay.blocks[source].end, prefix, clone);
        }
    }
    let analysis = Analysis::new(&overlay);
    let body = super::stackify::stackify(&overlay, &analysis).map_err(|mut rejection| {
        // Diagnostic locations refer to source blocks, never overlay IDs.
        rejection.block = originals
            .get(&rejection.block)
            .copied()
            .unwrap_or(rejection.block);
        rejection
    })?;
    let originals = originals
        .into_iter()
        .map(|(clone, original)| (clone, vec![Stmt::Basic(original)]))
        .collect();
    Ok(super::installation::expand(body, &originals))
}

fn redirect(end: &mut FlowEnd, from: BlockId, to: BlockId) {
    end.map_destinations(|target| if target == from { to } else { target });
}
