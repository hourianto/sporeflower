//! Semantic meanings are presentation facts over scheduled expression occurrences.
//! They never change JVM storage or the operations which produce a value.
pub mod class_names;
mod flow;
mod infer;
mod packed;
mod ranges;

use crate::hash::{HashMap, HashSet};
use crate::ir::{BlockId, LocalId, MethodIr, ValueId};
use crate::mappings::{ContainerContract, Contract, DomainId, MappingPlan};
use crate::program::{MemberId, Program};
use std::collections::BTreeMap;

/// Sorted sparse evidence sets keep empty facts small and clones inexpensive.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FactSet<T>(Vec<T>);

impl<T> Default for FactSet<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<T> std::ops::Deref for FactSet<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}
impl<T> FactSet<T> {
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.0.retain(keep);
    }
}
impl<T: Ord> FactSet<T> {
    pub fn insert(&mut self, value: T) -> bool {
        match self.0.binary_search(&value) {
            Ok(_) => false,
            Err(index) => {
                self.0.insert(index, value);
                true
            }
        }
    }
}
impl<T: Ord> Extend<T> for FactSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        self.0.extend(values);
        self.0.sort_unstable();
        self.0.dedup();
    }
}
impl<T: Ord> FromIterator<T> for FactSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        let mut result = Self::default();
        result.extend(values);
        result
    }
}
impl<T> IntoIterator for FactSet<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<'a, T> IntoIterator for &'a FactSet<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Alternative producer meanings. Empty and known is neutral evidence (a literal),
/// while `unknown` records a real opaque alternative and survives joins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Facts {
    pub domains: FactSet<DomainId>,
    pub arrays: FactSet<Contract>,
    pub containers: FactSet<ContainerContract>,
    pub unknown: bool,
    pub class_name: bool,
    dependent: FactSet<infer::Dependent>,
}

impl Facts {
    pub fn domain(&self) -> Option<DomainId> {
        (!self.unknown && self.dependent.is_empty() && self.domains.len() == 1)
            .then(|| *self.domains.iter().next().unwrap())
    }
    pub fn is_empty(&self) -> bool {
        !self.unknown
            && !self.class_name
            && self.domains.is_empty()
            && self.arrays.is_empty()
            && self.containers.is_empty()
            && self.dependent.is_empty()
    }
    pub(super) fn unknown() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }
    pub(super) fn scalar(domain: DomainId) -> Self {
        Self {
            domains: FactSet::from_iter([domain]),
            ..Self::default()
        }
    }
    pub(super) fn merge(&mut self, other: &Self) {
        self.domains.extend(other.domains.iter().copied());
        self.arrays.extend(other.arrays.iter().cloned());
        self.containers.extend(other.containers.iter().cloned());
        self.dependent.extend(other.dependent.iter().cloned());
        self.unknown |= other.unknown;
        self.class_name |= other.class_name;
    }
    pub(super) fn joined(mut self, other: &Self) -> Self {
        self.merge(other);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackedPart {
    Mask,
    ClearMask,
    ValueMask,
    Shift,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PackedConstant {
    pub domain: DomainId,
    pub field: usize,
    pub part: PackedPart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OffsetConstant {
    pub domain: DomainId,
    pub slot: i64,
    pub multiplier: i64,
    pub addend: i64,
}

/// Original bytecode destination of a class-name input. Non-scalar boundaries
/// still participate in origin connectivity, but cannot use scalar adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClassNameDestination {
    Argument { offset: u32, parameter: usize },
    Field { offset: u32 },
    ArrayArgument { offset: u32, parameter: usize },
    Return,
    ArrayStore,
    NonScalarField,
}

#[derive(Clone, Debug)]
pub struct ClassNameInput {
    pub destination: ClassNameDestination,
    pub names: Vec<String>,
    pub origins: Vec<u32>,
    /// False when an opaque alternative may already contain mapped names.
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassNameDecision {
    RewriteProducers,
    AdaptConsumers,
    Reject,
}

/// One connected component of original producers and all their consumers.
/// A component changes provenance as a unit: original text enters an adapter;
/// relocated producer text never does. Native width constraints can promote the
/// same component to adaptation without recomputing transitive closure.
#[derive(Clone, Debug)]
pub struct ClassNameGroup {
    pub origins: Vec<u32>,
    pub inputs: Vec<ClassNameInput>,
    pub decision: ClassNameDecision,
}

impl ClassNameGroup {
    pub fn require_adapter(&mut self) {
        self.decision = if self.inputs.iter().all(|input| {
            input.complete
                && matches!(
                    input.destination,
                    ClassNameDestination::Argument { .. } | ClassNameDestination::Field { .. }
                )
        }) {
            ClassNameDecision::AdaptConsumers
        } else {
            ClassNameDecision::Reject
        };
    }
}

/// Borrowed Java-facing projections of the connected adaptation plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassNameArgument<'a> {
    pub parameter: usize,
    pub names: &'a [String],
    pub origins: &'a [u32],
    pub complete: bool,
    pub translate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassNameField<'a> {
    pub offset: u32,
    pub names: &'a [String],
    pub origins: &'a [u32],
    pub complete: bool,
    pub translate: bool,
}

/// Semantic facts consumed when choosing Java names and constants.
#[derive(Default)]
pub struct Analysis {
    selectors: HashMap<ValueId, Facts>,
    literals: HashMap<ValueId, Facts>,
    switches: BTreeMap<BlockId, Facts>,
    packed: HashMap<ValueId, PackedConstant>,
    offsets: HashMap<ValueId, OffsetConstant>,
    local_names: HashMap<LocalId, String>,
    class_names: HashSet<ValueId>,
    shared_class_names: HashSet<ValueId>,
    class_name_groups: Vec<ClassNameGroup>,
    pub diagnostics: Vec<String>,
}

impl Analysis {
    pub fn analyze(
        ir: &MethodIr,
        program: &Program<'_>,
        mappings: &MappingPlan,
        member: MemberId,
    ) -> Self {
        infer::analyze(ir, program, mappings, member)
    }
    pub fn selector_domain(&self, value: ValueId) -> Option<DomainId> {
        self.selectors.get(&value).and_then(Facts::domain)
    }
    pub fn literal_domains(&self, value: ValueId) -> &[DomainId] {
        let Some(facts) = self
            .literals
            .get(&value)
            .filter(|facts| !facts.unknown && facts.dependent.is_empty())
        else {
            return &[];
        };
        &facts.domains
    }
    pub fn switch_domain(&self, block: BlockId) -> Option<DomainId> {
        self.switches.get(&block).and_then(Facts::domain)
    }
    pub fn packed_constant(&self, value: ValueId) -> Option<PackedConstant> {
        self.packed.get(&value).copied()
    }
    pub fn offset_constant(&self, value: ValueId) -> Option<OffsetConstant> {
        self.offsets.get(&value).copied()
    }
    pub fn local_name(&self, local: LocalId) -> Option<&str> {
        self.local_names.get(&local).map(String::as_str)
    }
    pub fn class_name_literal(&self, value: ValueId) -> bool {
        self.class_names.contains(&value)
    }
    /// The original literal is preserved for ordinary uses or because it joins
    /// another preserved literal at a translated class-name boundary.
    pub fn shared_class_name_literal(&self, value: ValueId) -> bool {
        self.shared_class_names.contains(&value)
    }
    pub fn class_name_groups(&self) -> &[ClassNameGroup] {
        &self.class_name_groups
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn into_class_name_groups(self) -> Vec<ClassNameGroup> {
        self.class_name_groups
    }
    fn class_name_inputs(&self) -> impl Iterator<Item = (&ClassNameInput, bool)> {
        self.class_name_groups.iter().flat_map(|group| {
            group.inputs.iter().map(move |input| {
                (
                    input,
                    input.complete && group.decision != ClassNameDecision::RewriteProducers,
                )
            })
        })
    }
    pub fn class_name_fields(&self) -> impl Iterator<Item = ClassNameField<'_>> {
        self.class_name_inputs().filter_map(|(input, translate)| {
            let ClassNameDestination::Field { offset } = input.destination else {
                return None;
            };
            Some(ClassNameField {
                offset,
                names: &input.names,
                origins: &input.origins,
                complete: input.complete,
                translate,
            })
        })
    }
    pub fn class_name_field(&self, offset: u32) -> Option<ClassNameField<'_>> {
        self.class_name_fields()
            .find(|field| field.offset == offset)
    }
    pub fn class_name_arguments(&self, offset: u32) -> impl Iterator<Item = ClassNameArgument<'_>> {
        self.class_name_inputs()
            .filter_map(move |(input, translate)| {
                let ClassNameDestination::Argument {
                    offset: pc,
                    parameter,
                } = input.destination
                else {
                    return None;
                };
                (pc == offset).then_some(ClassNameArgument {
                    parameter,
                    names: &input.names,
                    origins: &input.origins,
                    complete: input.complete,
                    translate,
                })
            })
    }
    pub fn class_name_consumers(&self) -> impl Iterator<Item = (u32, Vec<ClassNameArgument<'_>>)> {
        let mut arguments = BTreeMap::<_, Vec<_>>::new();
        for (input, translate) in self.class_name_inputs() {
            if let ClassNameDestination::Argument { offset, parameter } = input.destination {
                arguments
                    .entry(offset)
                    .or_default()
                    .push(ClassNameArgument {
                        parameter,
                        names: &input.names,
                        origins: &input.origins,
                        complete: input.complete,
                        translate,
                    });
            }
        }
        arguments.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::FactSet;

    #[test]
    fn sparse_evidence_sets_preserve_set_identity_and_independent_clones() {
        let mut values: FactSet<_> = [4, 2, 4, 3].into_iter().collect();
        assert_eq!(&*values, &[2, 3, 4]);
        assert!(!values.insert(3));
        assert!(values.insert(1));
        let mut cloned = values.clone();
        cloned.extend([7, 2, 0, 7]);
        assert_eq!(cloned, [0, 1, 2, 3, 4, 7].into_iter().collect());
        assert_eq!(&*values, &[1, 2, 3, 4]);
        cloned.retain(|value| *value % 2 == 0);
        assert_eq!(&*cloned, &[0, 2, 4]);
        values.clear();
        assert_eq!(values, FactSet::default());
    }
}
