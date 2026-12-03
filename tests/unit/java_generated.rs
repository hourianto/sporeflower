use crate::Result;
use crate::classfile::{ClassFile, Code, ExceptionHandler, Method};
use crate::ir::Member;
use crate::java::{
    body::CodeWriter, context::EmissionContext, expr::Helper, special::SpecialPlan,
    types::TypeNames,
};
use crate::naming::NamePlan;
use crate::program::{MemberId, Program};

fn fixture() -> ClassFile {
    let mut class = ClassFile::parse(include_bytes!(
        "../fixtures/legacy/classes/pkg/TestConsecutiveReads.class"
    ))
    .unwrap();
    class.methods = vec![Method {
        name: "run".into(),
        descriptor: "()V".into(),
        access_flags: 9,
        exceptions: Vec::new(),
        synthetic: false,
        code: Some(Code {
            max_stack: 1,
            max_locals: 1,
            bytes: vec![0x01, 0xbf, 0x4b, 0x2a, 0xbf],
            exception_table: vec![ExceptionHandler {
                start_pc: 0,
                end_pc: 5,
                handler_pc: 2,
                catch_type: None,
            }],
            line_numbers: Vec::new(),
            local_variables: Vec::new(),
        }),
    }];
    class.fields.clear();
    class
}

#[test]
fn failed_body_candidate_cannot_publish_support_or_generated_contracts() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let member = Member {
        owner: classes[0].name.clone(),
        name: "$candidate".into(),
        descriptor: "()V".into(),
    };
    let failed: Result<crate::java::context::Artifact<()>> = cx.artifact(|candidate| {
        candidate.helper(Helper::CompareLong);
        candidate.register(&member, Default::default(), crate::ir::InvokeKind::Static)?;
        anyhow::bail!("unrepresentable candidate")
    });
    assert!(failed.is_err());
    let mut output = CodeWriter::new(1);
    cx.emit_support(&types, &mut output);
    assert!(output.text.is_empty());
    assert!(
        cx.generated
            .borrow()
            .get(&member.owner, &member.name, &member.descriptor)
            .is_none()
    );
    let accepted = cx
        .artifact(|candidate| {
            candidate.helper(Helper::CompareLong);
            candidate.register(&member, Default::default(), crate::ir::InvokeKind::Static)
        })
        .unwrap();
    assert!(
        cx.generated
            .borrow()
            .get(&member.owner, &member.name, &member.descriptor)
            .is_none()
    );
    cx.commit(accepted);
    cx.emit_support(&types, &mut output);
    assert!(output.text.contains("$sf$cmpLong"));
    assert!(
        cx.generated
            .borrow()
            .get(&member.owner, &member.name, &member.descriptor)
            .is_some()
    );
}

#[test]
fn helper_symbols_reserve_mapped_members_and_nested_binary_names() {
    let mut nested = fixture();
    nested.name = "Other".into();
    let classes = [fixture(), nested];
    let program = Program::new(&classes, &[]).unwrap();
    let mut overrides = crate::naming::NameOverrides::default();
    overrides.classes.insert(0, "mapped/Owner".into());
    overrides.classes.insert(1, "mapped/Owner$$Preinit0".into());
    overrides
        .methods
        .insert(MemberId { class: 0, index: 0 }, "$preinit0".into());
    let names = NamePlan::build_with_overrides(&program, &Default::default(), &overrides).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    assert_eq!(super::symbol(&program, &types, "$Preinit0"), "$Preinit0_");
    assert_eq!(super::symbol(&program, &types, "$preinit0"), "$preinit0_");
    assert_eq!(super::symbol(&program, &types, "run"), "run_");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn independent_method_artifacts_merge_support_and_count_only_their_own_rewrites() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    cx.record_simplifications(crate::ir::SimplificationCounts {
        folded_decisions: 7,
        redundant_field_reads: 11,
    });
    let empty = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let first = empty
        .artifact(|worker| {
            worker.helper(Helper::CompareLong);
            worker.record_diagnostics(["first".to_owned()]);
            worker.record_simplifications(crate::ir::SimplificationCounts {
                folded_decisions: 2,
                redundant_field_reads: 3,
            });
            Ok(1)
        })
        .unwrap();
    let second = empty
        .artifact(|worker| {
            worker.helper(Helper::CompareFloatLess);
            worker.record_diagnostics(["second".to_owned()]);
            worker.record_simplifications(crate::ir::SimplificationCounts {
                folded_decisions: 5,
                redundant_field_reads: 7,
            });
            Ok(2)
        })
        .unwrap();
    assert_eq!(cx.publish_independent(first), Some(1));
    assert_eq!(cx.publish_independent(second), Some(2));
    assert_eq!(cx.simplifications().folded_decisions, 14);
    assert_eq!(cx.simplifications().redundant_field_reads, 21);
    assert_eq!(cx.diagnostics(), ["first", "second"]);
    let mut output = CodeWriter::new(1);
    cx.emit_support(&types, &mut output);
    assert!(output.text.contains("$sf$cmpLong"));
    assert!(output.text.contains("$sf$cmpFloatL"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_earlier_generated_member_invalidates_a_speculative_method() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let candidate = cx
        .artifact(|worker| {
            worker.helper(Helper::CompareLong);
            Ok(())
        })
        .unwrap();
    cx.register(
        &Member {
            owner: classes[0].name.clone(),
            name: "$earlier".into(),
            descriptor: "()V".into(),
        },
        Default::default(),
        crate::ir::InvokeKind::Static,
    )
    .unwrap();
    assert!(cx.publish_independent(candidate).is_none());
    let mut output = CodeWriter::new(1);
    cx.emit_support(&types, &mut output);
    assert!(output.text.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn conflicting_numbered_helper_requests_retry_in_serial_order() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let matching = cx
        .artifact(|worker| Ok(worker.rethrow(&[], false)))
        .unwrap();
    let artifact = cx
        .artifact(|worker| Ok(worker.rethrow(&["java/io/IOException".into()], false)))
        .unwrap();
    assert_eq!(cx.rethrow(&[], false), "$sf$rethrow0");
    assert!(cx.publish_independent(artifact).is_none());
    assert_eq!(
        cx.rethrow(&["java/io/IOException".into()], false),
        "$sf$rethrow1"
    );
    assert_eq!(
        cx.publish_independent(matching).as_deref(),
        Some("$sf$rethrow0")
    );
    assert_eq!(
        cx.rethrow(&["java/io/IOException".into()], false),
        "$sf$rethrow1"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn numbered_helpers_do_not_invalidate_independent_method_artifacts() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let first = cx
        .artifact(|worker| {
            worker.helper(Helper::CompareLong);
            Ok(1)
        })
        .unwrap();
    let second = cx
        .artifact(|worker| {
            worker.helper(Helper::CompareFloatLess);
            Ok(2)
        })
        .unwrap();
    assert_eq!(
        cx.rethrow(&["java/io/IOException".into()], false),
        "$sf$rethrow0"
    );
    assert_eq!(cx.publish_independent(first), Some(1));
    assert_eq!(cx.publish_independent(second), Some(2));
    let mut output = CodeWriter::new(1);
    cx.emit_support(&types, &mut output);
    assert!(output.text.contains("$sf$cmpLong"));
    assert!(output.text.contains("$sf$cmpFloatL"));
    assert!(output.text.contains("$sf$rethrow0"));
}
