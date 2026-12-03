//! Immutable may-alias and publication analysis for local arrays and containers.
//! Its indexes are built before domain inference and never absorb contextual facts.
use super::super::flow::{Graph, NodeId, Op, Receiver};
use super::{bindings::Bindings, shape::has_array};
use crate::hash::HashSet;
use crate::ir::{Literal, Member};
use crate::mappings::Target;
use std::collections::BTreeSet;

const ESCAPED: u8 = 1;
const PUBLISHED: u8 = 2;
const OPAQUE: u8 = 4;

#[derive(Default)]
pub(super) struct Heap {
    pub(super) stores: Vec<Vec<(NodeId, NodeId)>>,
    calls: Vec<Vec<NodeId>>,
    publication: Vec<u8>,
    local: Vec<bool>,
    unpublished: Vec<bool>,
}

impl Heap {
    pub(super) fn analyze(graph: &Graph, bindings: &Bindings<'_, '_>) -> Self {
        // All other origins are external or empty, and cannot own stores or calls.
        if !graph.nodes.iter().any(|data| match &data.op {
            Op::Array { .. } => true,
            Op::Call {
                method,
                receiver: Receiver::New,
                ..
            } => is_container(&method.owner),
            _ => false,
        }) {
            return Self::default();
        }
        let count = graph.nodes.len();
        // One inclusion graph represents values and array contents. The extra
        // origin `count` is external uncertainty, never a local allocation.
        let external = count;
        let mut origins = vec![BTreeSet::new(); count * 2];
        let mut sources = vec![BTreeSet::new(); count * 2];
        let mut loads = Vec::new();
        let mut writes = Vec::new();
        for (node, data) in graph.nodes.iter().enumerate() {
            if matches!(data.op, Op::Unknown) {
                origins[node].insert(external);
            }
            if !data.ty.is_reference() {
                continue;
            }
            match &data.op {
                Op::Array { elements } => {
                    origins[node].insert(node);
                    sources[count + node].extend(elements);
                }
                Op::Call {
                    method,
                    receiver: Receiver::New,
                    ..
                } if is_container(&method.owner) => {
                    origins[node].insert(node);
                }
                Op::Literal(Literal::Null) => {}
                Op::Copy(value) | Op::Cast { value, .. } => {
                    sources[node].insert(*value);
                }
                Op::Read {
                    sources: inputs, ..
                } => sources[node].extend(inputs),
                Op::Select { yes, no, .. } => sources[node].extend([*yes, *no]),
                Op::ArrayLoad { array, .. } => loads.push((node, *array)),
                _ => {
                    origins[node].insert(external);
                }
            }
        }
        for sink in graph.nodes.iter().map(|node| &node.op) {
            if let Op::Store { array, value, .. } = sink {
                writes.push((*array, *value));
            }
        }
        loop {
            let mut changed = false;
            for &(array, value) in &writes {
                for &allocation in origins[array].range(..external) {
                    changed |= sources[count + allocation].insert(value);
                }
            }
            for &(node, array) in &loads {
                if origins[array].contains(&external) {
                    changed |= origins[node].insert(external);
                }
                for &allocation in origins[array].range(..external) {
                    changed |= sources[node].insert(count + allocation);
                }
            }
            for node in 0..sources.len() {
                for &source in &sources[node] {
                    let incoming = origins[source].clone();
                    let before = origins[node].len();
                    origins[node].extend(incoming);
                    changed |= origins[node].len() != before;
                }
            }
            if !changed {
                break;
            }
        }
        let mut stores = vec![Vec::new(); count];
        let mut publication = vec![0u8; count + 1];
        let mut publish = |node: NodeId, flags| {
            for &allocation in &origins[node] {
                publication[allocation] |= flags;
            }
        };
        for data in &graph.nodes {
            if let Op::Call { method, args, .. } = &data.op {
                for (index, &argument) in args.iter().enumerate() {
                    let contract = bindings.method(method, Some(index));
                    for &allocation in origins[argument].range(..external) {
                        let array = matches!(graph.nodes[allocation].op, Op::Array { .. });
                        let escapes = !(is_array_copy(method) && args.len() == 5)
                            && if array {
                                !has_array(&contract, &graph.nodes[argument].ty)
                            } else {
                                contract.container.is_none()
                            };
                        publish(allocation, PUBLISHED | if escapes { ESCAPED } else { 0 });
                    }
                }
                if is_array_copy(method) && args.len() == 5 {
                    publish(args[2], OPAQUE);
                    for &allocation in origins[args[0]].range(..external) {
                        publish(count + allocation, ESCAPED);
                    }
                }
            }
        }
        for sink in graph.nodes.iter().map(|node| &node.op) {
            match sink {
                Op::Store {
                    array,
                    index,
                    value,
                } => {
                    for &allocation in origins[*array].range(..external) {
                        stores[allocation].push((*index, *value));
                    }
                    if origins[*array].contains(&external) {
                        let bound =
                            explicit_array(graph, bindings, *array, &mut HashSet::default());
                        publish(*value, PUBLISHED | if bound { 0 } else { ESCAPED });
                    }
                }
                Op::PutField { field, value, .. } => {
                    let contract = bindings.field(field);
                    let escapes = !has_array(&contract, &graph.nodes[*value].ty)
                        && contract.container.is_none();
                    publish(*value, PUBLISHED | if escapes { ESCAPED } else { 0 });
                }
                Op::Return(value) => publish(*value, PUBLISHED),
                _ => {}
            }
        }
        // Publication follows containment with the same inclusion relation;
        // opacity belongs to the array modified by arraycopy, not its elements.
        loop {
            let mut changed = false;
            for holder in 0..count {
                for &child in &origins[count + holder] {
                    let flags = publication[holder] & (ESCAPED | PUBLISHED);
                    changed |= publication[child] & flags != flags;
                    publication[child] |= flags;
                }
            }
            if !changed {
                break;
            }
        }
        let private = |node: NodeId, flag: u8| {
            !origins[node].is_empty()
                && !origins[node].contains(&external)
                && origins[node]
                    .iter()
                    .all(|&allocation| publication[allocation] & flag == 0)
        };
        let local = (0..count).map(|node| private(node, ESCAPED)).collect();
        let unpublished = (0..count).map(|node| private(node, PUBLISHED)).collect();
        let mut calls = vec![Vec::new(); count];
        for (caller, data) in graph.nodes.iter().enumerate() {
            if let Op::Call {
                receiver: Receiver::Value(receiver),
                ..
            } = &data.op
            {
                for &allocation in origins[*receiver].range(..external) {
                    calls[allocation].push(caller);
                }
            }
        }
        Self {
            stores,
            calls,
            publication,
            local,
            unpublished,
        }
    }

    pub(super) fn stores(&self, allocation: NodeId) -> &[(NodeId, NodeId)] {
        self.stores.get(allocation).map_or(&[], Vec::as_slice)
    }
    pub(super) fn calls(&self, allocation: NodeId) -> &[NodeId] {
        self.calls.get(allocation).map_or(&[], Vec::as_slice)
    }
    pub(super) fn escaped(&self, allocation: NodeId) -> bool {
        self.publication
            .get(allocation)
            .is_some_and(|flags| flags & ESCAPED != 0)
    }
    pub(super) fn opaque(&self, allocation: NodeId) -> bool {
        self.publication
            .get(allocation)
            .is_some_and(|flags| flags & OPAQUE != 0)
    }
    pub(super) fn is_local(&self, node: NodeId) -> bool {
        self.local.get(node) == Some(&true)
    }
    /// Literal enumeration needs stronger ownership than semantic propagation:
    /// even a fully annotated publication can replace elements elsewhere.
    pub(super) fn is_unpublished(&self, node: NodeId) -> bool {
        self.unpublished.get(node) == Some(&true)
    }
}

fn explicit_array(
    graph: &Graph,
    bindings: &Bindings<'_, '_>,
    node: NodeId,
    visiting: &mut HashSet<NodeId>,
) -> bool {
    if !visiting.insert(node) {
        return false;
    }
    let result = match &graph.nodes[node].op {
        Op::Field(field) => has_array(&bindings.field(field), &graph.nodes[node].ty),
        Op::Parameter(index) => bindings
            .mappings
            .contract(Target::Parameter {
                method: bindings.member,
                index: *index,
            })
            .is_some_and(|contract| has_array(contract, &graph.nodes[node].ty)),
        Op::Call { method, .. } => has_array(&bindings.method(method, None), &graph.nodes[node].ty),
        Op::Copy(value) | Op::Cast { value, .. } => {
            explicit_array(graph, bindings, *value, visiting)
        }
        Op::Read { sources, .. } => {
            !sources.is_empty()
                && sources
                    .iter()
                    .all(|&source| explicit_array(graph, bindings, source, visiting))
        }
        Op::ArrayLoad { array, .. } => explicit_array(graph, bindings, *array, visiting),
        _ => false,
    };
    visiting.remove(&node);
    result
}

pub(super) fn is_container(owner: &str) -> bool {
    matches!(owner, "java/util/Vector" | "java/util/Hashtable")
}
fn is_array_copy(method: &Member) -> bool {
    method.owner == "java/lang/System"
        && method.name == "arraycopy"
        && method.descriptor == "(Ljava/lang/Object;ILjava/lang/Object;II)V"
}
