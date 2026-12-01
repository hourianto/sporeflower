//! Shared analyses have serial lazy entry points for standalone queries. Source
//! preparation builds the same facts in the caller's pool before class workers
//! can wait on them. Only compact per-method summaries survive a scan.
use super::{ClassId, InvocationTargets, MemberId, Program};
use crate::{
    hash::HashMap, initialization::InitializationPlan, semantics::class_names::Consumers,
    throws::ThrowsPlan,
};
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Clone, Copy)]
pub(crate) enum MethodScans {
    Serial,
    Workers,
}

impl MethodScans {
    /// Proofs that need every method can stop scheduling work on the first failure.
    pub(crate) fn all(
        self,
        mut members: impl Iterator<Item = MemberId> + Send,
        check: impl Fn(MemberId) -> bool + Sync + Send,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(self, Self::Workers) && rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            return members.par_bridge().all(check);
        }
        members.all(check)
    }

    /// Parallel collection is indexed: consumers always see class/declaration order.
    /// The serial path streams each result directly to the consumer.
    pub(crate) fn map<T: Send>(
        self,
        members: impl Iterator<Item = MemberId>,
        scan: impl Fn(MemberId) -> T + Sync + Send,
    ) -> impl Iterator<Item = T> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rayon::{iter::Either, prelude::*};
            if matches!(self, Self::Workers) && rayon::current_num_threads() > 1 {
                let methods: Vec<_> = members.collect();
                let summaries: Vec<_> = methods.into_par_iter().map(scan).collect();
                return Either::Left(summaries.into_iter());
            }
            Either::Right(members.map(scan))
        }
        #[cfg(target_arch = "wasm32")]
        members.map(scan)
    }
}

#[derive(Default)]
pub(super) struct Analyses {
    pub(super) invocation_targets: RwLock<HashMap<(ClassId, MemberId), Arc<InvocationTargets>>>,
    pub(super) constructor_receivers: RwLock<HashMap<MemberId, bool>>,
    class_names: OnceLock<Consumers>,
    throws: OnceLock<ThrowsPlan>,
    initialization: OnceLock<InitializationPlan>,
    inspection: OnceLock<InitializationPlan>,
    canonical_booleans: OnceLock<bool>,
    boolean_returns: RwLock<HashMap<MemberId, bool>>,
}

/// Build outside the lock. A Rayon worker can pick up another task that needs
/// this summary while the thread that requested it is waiting for the pool.
fn prepare<T>(slot: &OnceLock<T>, build: impl FnOnce() -> T) {
    if slot.get().is_none() {
        let _ = slot.set(build());
    }
}

impl Program<'_> {
    pub(crate) fn class_name_consumers(&self) -> &Consumers {
        self.analyses
            .class_names
            .get_or_init(|| Consumers::build(self))
    }

    pub fn throws_plan(&self) -> &ThrowsPlan {
        self.analyses
            .throws
            .get_or_init(|| ThrowsPlan::build(self, MethodScans::Serial))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_throws(&mut self, pool: &rayon::ThreadPool) {
        pool.install(|| self.prepare_source_throws());
    }

    fn prepare_source_throws(&self) {
        prepare(&self.analyses.throws, || {
            ThrowsPlan::build(self, MethodScans::Workers)
        });
    }

    /// Prepare all summaries needed by Java naming and rendering before
    /// publishing this Program. No worker holds a OnceLock while starting
    /// parallel work; serial callers may still request each summary lazily.
    pub fn prepare_source(&mut self, preserve_bytecode: bool) {
        self.prepare_source_initialization(preserve_bytecode);
        prepare(&self.analyses.canonical_booleans, || {
            crate::ir::type_facts::all_booleans_canonical(self, MethodScans::Workers)
        });
        self.prepare_analysis();
    }

    pub(crate) fn canonical_booleans(&self) -> bool {
        *self.analyses.canonical_booleans.get_or_init(|| {
            crate::ir::type_facts::all_booleans_canonical(self, MethodScans::Serial)
        })
    }

    pub(crate) fn canonical_boolean_return(
        &self,
        caller: MemberId,
        kind: crate::ir::InvokeKind,
        method: &crate::ir::Member,
    ) -> bool {
        // These final platform comparisons compute a predicate from characters
        // or geometry. Supplied replacements have no such implementation contract.
        if kind == crate::ir::InvokeKind::Virtual
            && self.can_use_platform_contract(&method.owner)
            && match method.owner.as_str() {
                "java/lang/String" => matches!(
                    (method.name.as_str(), method.descriptor.as_str()),
                    ("equals", "(Ljava/lang/Object;)Z")
                        | ("startsWith" | "endsWith", "(Ljava/lang/String;)Z")
                        | ("startsWith", "(Ljava/lang/String;I)Z")
                        | ("regionMatches", "(ZILjava/lang/String;II)Z")
                ),
                "javax/microedition/lcdui/game/Sprite" => {
                    method.name == "collidesWith"
                        && matches!(
                            method.descriptor.as_str(),
                            "(Ljavax/microedition/lcdui/Image;IIZ)Z"
                                | "(Ljavax/microedition/lcdui/game/Sprite;Z)Z"
                                | "(Ljavax/microedition/lcdui/game/TiledLayer;Z)Z"
                        )
                }
                _ => false,
            }
        {
            return true;
        }
        let Some(target) = self
            .exact_method(Some(caller.class), kind, method)
            .filter(|target| {
                self.is_own(target.class)
                    && (self.class(target.class).access_flags & crate::classfile::INTERFACE == 0
                        || self.class(target.class).name == method.owner)
            })
        else {
            return false;
        };
        let cache = &self.analyses.boolean_returns;
        if let Some(&known) = cache.read().unwrap().get(&target) {
            return known;
        }
        let known = crate::ir::type_facts::local_boolean_return(self, target).unwrap_or(false);
        cache.write().unwrap().insert(target, known);
        known
    }

    /// Eagerly compute checked-exception summaries in the current pool;
    /// standalone clients may also request them lazily.
    pub fn prepare_analysis(&mut self) {
        self.prepare_source_throws();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_initialization(&mut self) {
        self.prepare_source_initialization(false);
    }

    pub fn prepare_source_initialization(&mut self, preserve_bytecode: bool) {
        prepare(&self.analyses.initialization, || {
            InitializationPlan::build(self, MethodScans::Workers)
        });
        if preserve_bytecode {
            prepare(&self.analyses.inspection, || {
                self.initialization_plan()
                    .inspection(self, MethodScans::Workers)
            });
        }
    }

    pub fn initialization_plan(&self) -> &InitializationPlan {
        self.analyses
            .initialization
            .get_or_init(|| InitializationPlan::build(self, MethodScans::Serial))
    }

    pub(crate) fn source_initialization(&self, preserve_bytecode: bool) -> &InitializationPlan {
        if preserve_bytecode {
            self.analyses.inspection.get_or_init(|| {
                self.initialization_plan()
                    .inspection(self, MethodScans::Serial)
            })
        } else {
            self.initialization_plan()
        }
    }
}
