//! Lower the largest methods first, then publish their body artifacts in declaration order.
use super::{RenderedMethod, context::EmissionContext, local_names};
use crate::{Result, classfile::Method, program::MemberId};
use rayon::prelude::*;
use std::cmp::Reverse;

fn code_size(method: &Method) -> usize {
    method.code.as_ref().map_or(0, |code| code.bytes.len())
}

pub(super) fn bodies(
    cx: &EmissionContext<'_, '_>,
    lower: impl Fn(&EmissionContext<'_, '_>, MemberId, &[String]) -> Result<RenderedMethod> + Sync,
) -> impl FnMut(usize) -> Option<RenderedMethod> {
    let owner = cx.types.owner;
    let program = cx.program;
    let class = program.class(owner);
    let active = rayon::current_thread_index().is_some()
        && rayon::current_num_threads() > 1
        && class.methods.iter().map(code_size).sum::<usize>() >= 4096;
    let mut pending = Vec::new().into_iter();
    move |index| {
        if active && pending.len() == 0 && cx.can_lower_independently() {
            let mut bytes = 0;
            let count = class.methods[index..]
                .iter()
                .take((rayon::current_num_threads() * 8).min(128))
                .take_while(|method| {
                    let size = code_size(method);
                    let allowed = bytes == 0 || bytes + size <= 64 * 1024;
                    bytes += size;
                    allowed
                })
                .count();
            let mut bodies: Vec<_> = (0..count).map(|_| None).collect();
            let mut jobs: Vec<_> = (index..)
                .zip(&mut bodies)
                .filter_map(|(index, slot)| {
                    let member = MemberId {
                        class: owner,
                        index,
                    };
                    let method = program.method(member);
                    (method.code.is_some()
                        && (method.name != "<clinit>"
                            || class.access_flags & crate::classfile::INTERFACE == 0))
                        .then(|| (member, code_size(method), cx.types.for_artifact(), slot))
                })
                .collect();
            jobs.sort_unstable_by_key(|(_, size, _, _)| Reverse(*size));
            let special = &cx.special;
            let options = cx.options;
            jobs.into_iter()
                .par_bridge()
                .for_each(|(member, _, types, slot)| {
                    let worker = EmissionContext::new(program, &types, special.clone(), options);
                    *slot = worker
                        .into_artifact(|worker| {
                            let names =
                                local_names::parameters(program.method(member), member, &types)?;
                            lower(worker, member, &names)
                        })
                        .ok();
                });
            pending = bodies.into_iter();
        }
        pending
            .next()
            .flatten()
            .and_then(|artifact| cx.publish_independent(artifact))
    }
}
