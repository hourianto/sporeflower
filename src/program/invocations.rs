//! Shared JVM target identity. Each consumer decides which implementations and
//! boundary assumptions are relevant to its own proof domain.
use super::{ClassId, MemberId, Program};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) struct InvocationTargets {
    pub members: Vec<MemberId>,
}

impl Program<'_> {
    pub(crate) fn virtual_targets(
        &self,
        owner: ClassId,
        target: MemberId,
    ) -> Arc<InvocationTargets> {
        let key = (owner, target);
        if let Some(found) = self.analyses.invocation_targets.read().unwrap().get(&key) {
            return Arc::clone(found);
        }
        let method = self.method(target);
        let mut members = BTreeSet::from([target]);
        for &class in self.descendants(owner) {
            if let Some(member) =
                self.resolve_method(&self.class(class).name, &method.name, &method.descriptor)
            {
                members.insert(member);
            }
        }
        let targets = Arc::new(InvocationTargets {
            members: members.into_iter().collect(),
        });
        Arc::clone(
            self.analyses
                .invocation_targets
                .write()
                .unwrap()
                .entry(key)
                .or_insert(targets),
        )
    }
}
