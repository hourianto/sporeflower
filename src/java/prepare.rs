//! Required Java target lowering, before any structured or publication-site plan.
use super::{context::EmissionContext, linkage::LinkagePlan, local_names};
use crate::{Result, program::MemberId, structure::PreparedIr};

mod allocation;

pub(super) fn body(
    cx: &EmissionContext<'_, '_>,
    linkage: &LinkagePlan,
    member: MemberId,
    parameters: &[String],
) -> Result<PreparedIr> {
    if let Some(diagnostic) = cx.program.throws_plan().diagnostic(member) {
        anyhow::bail!("{diagnostic}");
    }
    let (mut ir, counts) = cx.method_ir(member)?;
    cx.record_simplifications(counts);
    super::enclosing::lower(cx, member, &mut ir);
    linkage.lower(cx, member, &mut ir)?;
    local_names::apply(&mut ir, parameters, cx.types);
    allocation::arguments(cx, member, &mut ir)?;
    Ok(PreparedIr::new(ir))
}
