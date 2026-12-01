//! Required Java target lowering, before any structured or publication-site plan.
use super::{allocations, context::EmissionContext, linkage::LinkagePlan, local_names};
use crate::{Result, program::MemberId, structure::PreparedIr};

pub(super) struct PreparedBody {
    pub ir: PreparedIr,
    pub helpers: allocations::AllocationHelpers,
}

impl PreparedBody {
    pub fn new(
        cx: &EmissionContext<'_, '_>,
        linkage: &LinkagePlan,
        member: MemberId,
        parameters: &[String],
    ) -> Result<Self> {
        if let Some(diagnostic) = cx.program.throws_plan().diagnostic(member) {
            anyhow::bail!("{diagnostic}");
        }
        let (mut ir, counts) = cx.method_ir(member)?;
        cx.record_simplifications(counts);
        super::enclosing::lower(cx, member, &mut ir);
        linkage.lower(cx, member, &mut ir)?;
        let helpers = allocations::lower(cx, member, &mut ir)?;
        local_names::apply(&mut ir, parameters, cx.types);
        Ok(Self {
            ir: PreparedIr::new(ir),
            helpers,
        })
    }
}
