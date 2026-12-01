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
