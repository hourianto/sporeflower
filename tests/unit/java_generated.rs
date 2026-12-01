use super::*;
use crate::classfile::{ClassFile, Code, ExceptionHandler, Method};
use crate::ir::ValueUse;
use crate::java::{expr::Helper, special::SpecialPlan};
use crate::naming::NamePlan;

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
            // A self-protected catch/rethrow forces explicit dispatch.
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
fn allocation_artifact_retains_dispatch_recovery_from_its_helper() {
    let classes = [fixture()];
    let program = Program::new(&classes, &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let member = MemberId { class: 0, index: 0 };
    let ir = crate::ir::decompile_method(&classes[0], &classes[0].methods[0]).unwrap();
    let helpers = AllocationHelpers(vec![AllocationHelper {
        header: "private static void extracted() {".into(),
        ir: PreparedIr::new(ir),
        carrier: String::new(),
    }]);
    let rendered = helpers.render(&cx, member).unwrap();
    assert!(rendered.fallback, "{}", rendered.text);
    assert!(rendered.text.contains("switch"), "{}", rendered.text);
}

#[test]
fn captured_helper_parameters_do_not_inherit_original_caller_facts() {
    use crate::classfile::Constant;
    let mut class = fixture();
    class.name = "BooleanCaptures".into();
    class.constant_pool = Default::default();
    class.constant_pool.entries = vec![
        Constant::Unusable,
        Constant::Utf8(class.name.clone()),
        Constant::Class(1),
        Constant::Utf8("run".into()),
        Constant::Utf8("(Z)Z".into()),
        Constant::NameAndType {
            name_index: 3,
            descriptor_index: 4,
        },
        Constant::Methodref {
            class_index: 2,
            name_and_type_index: 5,
        },
    ];
    let method = &mut class.methods[0];
    method.descriptor = "(Z)Z".into();
    method.access_flags = 0x000a;
    let code = method.code.as_mut().unwrap();
    code.bytes = vec![0x1a, 0x99, 0, 5, 0x04, 0xac, 0x03, 0xac];
    code.exception_table.clear();
    let mut caller = method.clone();
    caller.name = "caller".into();
    caller.descriptor = "()V".into();
    caller.access_flags = 9;
    caller.code.as_mut().unwrap().bytes = vec![0x04, 0xb8, 0, 6, 0x57, 0xb1];
    class.methods.push(caller);
    let classes = [class];
    let program = Program::new(&classes, &[]).unwrap();
    let member = MemberId { class: 0, index: 0 };
    assert!(program.canonical_boolean_parameter(member, 0));
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 0, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let ir = crate::ir::decompile_method(&classes[0], &classes[0].methods[0]).unwrap();
    let original = cx
        .render(
            &PreparedIr::new(ir.clone()),
            Some(member),
            BodyOptions::original(BodyKind::Method),
        )
        .unwrap();
    assert!(original.text.contains("return p0;"), "{}", original.text);
    // Extraction can give an unrelated captured Boolean parameter index zero.
    // Its enclosing member remains useful for names, but cannot prove its bits.
    let helpers = AllocationHelpers(vec![AllocationHelper {
        header: "private static boolean extracted(boolean p0)".into(),
        ir: PreparedIr::new(ir),
        carrier: String::new(),
    }]);
    let rendered = helpers.render(&cx, member).unwrap();
    // Both spellings normalize arbitrary nonzero parameter bits to exactly 1.
    // Extraction must not reuse the original member's canonical-input proof.
    assert!(
        rendered.text.contains("return !!p0;")
            || rendered.text.contains("return p0 ? true : false;"),
        "{}",
        rendered.text
    );
    assert!(!rendered.text.contains("return p0;"), "{}", rendered.text);
}

#[test]
fn extracted_helpers_keep_original_special_call_resolution() {
    use crate::classfile::Constant;
    let mut base = fixture();
    base.name = "BaseFlags".into();
    base.methods[0].name = "check".into();
    base.methods[0].descriptor = "()Z".into();
    base.methods[0].access_flags = 1;
    let code = base.methods[0].code.as_mut().unwrap();
    code.bytes = vec![0x05, 0xac]; // Raw 2 from the symbolic target.
    code.exception_table.clear();
    let mut middle = base.clone();
    middle.name = "MiddleFlags".into();
    middle.super_name = Some(base.name.clone());
    middle.methods[0].code.as_mut().unwrap().bytes = vec![0x04, 0xac];
    let mut child = base.clone();
    child.name = "ChildFlags".into();
    child.super_name = Some(middle.name.clone());
    child.access_flags = 0x0021; // ACC_SUPER selects MiddleFlags.check.
    child.methods[0].name = "run".into();
    child.constant_pool.entries = vec![
        Constant::Unusable,
        Constant::Utf8(base.name.clone()),
        Constant::Class(1),
        Constant::Utf8("check".into()),
        Constant::Utf8("()Z".into()),
        Constant::NameAndType {
            name_index: 3,
            descriptor_index: 4,
        },
        Constant::Methodref {
            class_index: 2,
            name_and_type_index: 5,
        },
    ];
    child.methods[0].code.as_mut().unwrap().bytes =
        vec![0x2a, 0xb7, 0, 6, 0x99, 0, 5, 0x04, 0xac, 0x03, 0xac];
    let classes = [base, middle, child];
    let program = Program::new(&classes, &[]).unwrap();
    let member = MemberId { class: 2, index: 0 };
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let units = crate::java::SourceUnits::default();
    let types = TypeNames::with_methods(&program, &names, &units, 2, [], &[], None);
    let cx = EmissionContext::new(&program, &types, SpecialPlan::default(), Default::default());
    let ir = crate::ir::decompile_method(&classes[2], &classes[2].methods[0]).unwrap();
    let body = cx
        .render(
            &PreparedIr::new(ir),
            Some(member),
            BodyOptions::captured(BodyKind::Helper),
        )
        .unwrap();
    assert!(body.text.contains("return super.check();"), "{}", body.text);
}

#[test]
fn allocation_extraction_uses_ordered_dispatch_across_table_ranges() {
    use crate::classfile::Constant;
    let mut class = fixture();
    class.name = "Probe".into();
    class.major_version = 49;
    class.constant_pool = Default::default();
    class.constant_pool.entries = vec![
        Constant::Unusable,
        Constant::Utf8("External".into()),
        Constant::Class(1),
        Constant::Utf8("Probe".into()),
        Constant::Class(3),
        Constant::Utf8("tick".into()),
        Constant::Utf8("()I".into()),
        Constant::NameAndType {
            name_index: 5,
            descriptor_index: 6,
        },
        Constant::Methodref {
            class_index: 4,
            name_and_type_index: 7,
        },
        Constant::Utf8("<init>".into()),
        Constant::Utf8("(I)V".into()),
        Constant::NameAndType {
            name_index: 9,
            descriptor_index: 10,
        },
        Constant::Methodref {
            class_index: 2,
            name_and_type_index: 11,
        },
    ];
    let method = &mut class.methods[0];
    method.descriptor = "()LExternal;".into();
    let code = method.code.as_mut().unwrap();
    code.max_stack = 2;
    code.max_locals = 3;
    // Save NEW, evaluate tick under a catch-all, then initialize with its
    // result. The second catch has a different result but can never execute.
    code.bytes = vec![
        0xbb, 0, 2, 0x4c, 0xb8, 0, 8, 0x3b, 0xa7, 0, 15, 0x4d, 0x04, 0x3b, 0xa7, 0, 9, 0x4d, 0x05,
        0x3b, 0xa7, 0, 3, 0x2b, 0x1a, 0xb7, 0, 12, 0x2b, 0xb0,
    ];
    code.exception_table = vec![ExceptionHandler {
        start_pc: 4,
        end_pc: 8,
        handler_pc: 11,
        catch_type: None,
    }];
    // NEW, tick and <init> have separate table entries for the same outer
    // catch. Only tick has the additional, argument-local recovery above.
    let outer_handler = code.bytes.len() as u32;
    code.bytes.extend([0x57, 0x01, 0xb0]); // pop; return null
    for (start_pc, end_pc) in [(0, 4), (4, 23), (23, outer_handler)] {
        code.exception_table.push(ExceptionHandler {
            start_pc,
            end_pc,
            handler_pc: outer_handler,
            catch_type: None,
        });
    }
    class.methods.push(Method {
        name: "tick".into(),
        descriptor: "()I".into(),
        access_flags: 0x109,
        code: None,
        exceptions: vec![],
        synthetic: false,
    });
    let render = |class: &ClassFile| {
        let program = Program::new(std::slice::from_ref(class), &[]).unwrap();
        let names = NamePlan::build(&program, &Default::default()).unwrap();
        let output =
            crate::java::decompile_class(&program, &names, 0, &Default::default()).unwrap();
        assert_eq!(output.failed_methods, 0, "{:?}", output.diagnostics);
        output.source
    };
    let expected = render(&class);
    class.methods[0]
        .code
        .as_mut()
        .unwrap()
        .exception_table
        .insert(
            1,
            ExceptionHandler {
                start_pc: 4,
                end_pc: 8,
                handler_pc: 17,
                catch_type: Some("java/lang/Exception".into()),
            },
        );
    assert_eq!(render(&class), expected);

    // With only the outer catch, the stack argument belongs directly in NEW.
    let code = class.methods[0].code.as_mut().unwrap();
    code.max_stack = 3;
    code.bytes = vec![
        0xbb, 0, 2, 0x59, 0xb8, 0, 8, 0xb7, 0, 12, 0xb0, 0x57, 0x01, 0xb0,
    ];
    code.exception_table = [(0, 3), (3, 10)]
        .map(|(start_pc, end_pc)| ExceptionHandler {
            start_pc,
            end_pc,
            handler_pc: 11,
            catch_type: None,
        })
        .to_vec();
    let direct = render(&class);
    assert!(direct.contains("new External(Probe.tick())"), "{direct}");

    // Inspection keeps the unused slot store between the producer and its
    // consumer. It does not need an allocation helper merely to retain it.
    let code = class.methods[0].code.as_mut().unwrap();
    code.bytes = vec![
        0xbb, 0, 2, 0x59, 0xb8, 0, 8, 0x3b, 0x01, 0x4d, 0x1a, 0xb7, 0, 12, 0xb0,
    ];
    code.exception_table.clear();
    let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let names = NamePlan::build(&program, &Default::default()).unwrap();
    let output = crate::java::decompile_class(
        &program,
        &names,
        0,
        &crate::java::JavaOptions {
            preserve_bytecode: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(output.failed_methods, 0, "{:?}", output.diagnostics);
    assert!(!output.source.contains("$sf$argument"), "{}", output.source);
    assert!(output.source.contains(" = null;"), "{}", output.source);

    // The same intervening store is a barrier when a catch observes it. A
    // failing tick must leave five in the slot; a failing constructor sees zero.
    class.methods[0].descriptor = "()I".into();
    let code = class.methods[0].code.as_mut().unwrap();
    code.bytes = vec![
        0x08, 0x3d, 0xbb, 0, 2, 0x59, 0xb8, 0, 8, 0x3b, 0x03, 0x3d, 0x1a, 0xb7, 0, 12, 0x57, 0x1c,
        0xac, 0x4c, 0x1c, 0xac,
    ];
    code.exception_table = vec![ExceptionHandler {
        start_pc: 2,
        end_pc: 16,
        handler_pc: 19,
        catch_type: None,
    }];
    let observed = render(&class);
    assert!(observed.contains("$sf$argument"), "{observed}");
}

#[test]
fn allocation_captures_preserve_branch_and_exceptional_assignment_boundaries() {
    use crate::index::test_ids::*;
    use crate::ir::{CompareOp, Condition, Literal};
    let condition = Condition {
        op: CompareOp::Eq,
        left: V0,
        right: V4,
    };
    let mut ir = MethodIr {
        entry: B0,
        values: [
            ValueKind::Parameter {
                slot: 0,
                index: Some(0),
            },
            ValueKind::Phi {
                inputs: vec![],
                slot: None,
            },
            ValueKind::Phi {
                inputs: vec![],
                slot: None,
            },
            ValueKind::Phi {
                inputs: vec![],
                slot: None,
            },
            ValueKind::Literal(Literal::Int(0)),
            ValueKind::Call {
                kind: InvokeKind::Static,
                method: Member {
                    owner: "Effects".into(),
                    name: "run".into(),
                    descriptor: "()I".into(),
                },
                receiver: None,
                args: vec![],
            },
            ValueKind::InlineAssign {
                local: L3,
                value: V4,
            },
            ValueKind::Select {
                condition: condition.clone(),
                then_value: V6,
                else_value: V4,
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(index, kind)| Value {
            local: (index < 4).then_some(LocalId::from_index(index)),
            kind,
            ty: JvmType::Int,
            pc: 0,
            block: B0,
        })
        .collect(),
        blocks: (0..5)
            .map(|_| IrBlock {
                caught_exception: None,
                pc: 0,
                statements: vec![],
                terminator: Terminator::Goto(B4),
                handlers: vec![],
            })
            .collect(),
        locals: (0..4)
            .map(|index| Local {
                name_hint: None,
                name: format!("v{index}"),
                ty: JvmType::Int,
                parameter: None,
                is_this: false,
                needs_default: false,
            })
            .collect(),
        parameters: vec![V0],
        return_type: JvmType::Int,
        initialization_sites: vec![],
    };
    ir.blocks[B0].terminator = Terminator::Branch {
        condition,
        then_target: B1,
        else_target: B2,
    };
    ir.blocks[B1].statements.push(Statement::Assign {
        local: L1,
        value: ValueUse::Reference(V5),
    });
    ir.blocks[B2].statements.push(Statement::Assign {
        local: L1,
        value: ValueUse::Reference(V4),
    });
    for block in [B1, B2, B3] {
        ir.blocks[block].statements.push(Statement::Assign {
            local: L2,
            value: ValueUse::Reference(V4),
        });
    }
    ir.blocks[B4].terminator = Terminator::Return(None);
    let shape = graph::Shape {
        entry: B0,
        end: B4,
        allocation_pc: 0,
        occurrence: 0,
        spans: ir
            .blocks
            .iter_enumerated()
            .map(|(block, body)| (block, 0..body.statements.len()))
            .collect(),
        handlers: BTreeMap::from([(
            B1,
            vec![crate::cfg::HandlerEdge {
                target: B3,
                catch_type: None,
                table_index: 0,
            }],
        )]),
    };
    ir.blocks[B1].handlers = shape.handlers[&B1].clone();
    let captures = |ir: &mut MethodIr, arguments: &[ValueId]| {
        let result = ir.push_value(
            ValueKind::Call {
                kind: InvokeKind::Static,
                method: Member {
                    owner: "Effects".into(),
                    name: "consume".into(),
                    descriptor: "()I".into(),
                },
                receiver: None,
                args: arguments.to_vec(),
            },
            JvmType::Int,
            B4,
            0,
            None,
        );
        ir.blocks[B4].terminator = Terminator::Return(Some(result));
        LocalLiveness::analyze(ir)
            .unwrap()
            .before_statement(ir, B0, 0)
            .unwrap()
    };
    assert_eq!(captures(&mut ir, &[]), BTreeSet::from([L0]));
    // Both normal arms assign L1, but its throwing producer can enter the catch
    // before committing. The tail must still capture its incoming value.
    assert_eq!(captures(&mut ir, &[V1, V2]), BTreeSet::from([L0, L1]));
    assert_eq!(captures(&mut ir, &[V7, V3]), BTreeSet::from([L0, L3]));
    // Argument order matters: a definite capture supplies the following read.
    assert_eq!(captures(&mut ir, &[V6, V3]), BTreeSet::from([L0]));
    assert_eq!(captures(&mut ir, &[V3, V6]), BTreeSet::from([L0, L3]));
    assert_eq!(
        graph::written(&ir, &graph::project(&ir, &shape)),
        BTreeSet::from([L1, L2])
    );

    // A graph edit needs a new solution: now the catch also commits L1.
    ir.blocks[B3].statements[0] = Statement::Assign {
        local: L1,
        value: ValueUse::Reference(V4),
    };
    assert_eq!(captures(&mut ir, &[V1, V2]), BTreeSet::from([L0, L2]));

    // The extraction boundary can follow a caller-local definition. Reading
    // the block entry would miss this required helper parameter.
    ir.blocks[B0].statements.push(Statement::Assign {
        local: L0,
        value: ValueUse::Reference(V4),
    });
    let live = LocalLiveness::analyze(&ir).unwrap();
    assert!(!live.at(B0).contains(&L0));
    assert!(live.before_statement(&ir, B0, 1).unwrap().contains(&L0));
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
    let failed: Result<super::super::context::Artifact<()>> = cx.artifact(|candidate| {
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
    assert_eq!(
        super::super::generated::symbol(&program, &types, "$Preinit0"),
        "$Preinit0_"
    );
    assert_eq!(
        super::super::generated::symbol(&program, &types, "$preinit0"),
        "$preinit0_"
    );
    assert_eq!(
        super::super::generated::symbol(&program, &types, "run"),
        "run_"
    );
}
