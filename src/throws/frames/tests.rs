use super::*;
use crate::{
    bytecode::decode,
    cfg::PreparedCode,
    classfile::{Code, ConstantPool},
    ir::{self, Terminator, ValueKind},
};

fn fixture(bytes: &[u8], descriptor: &str, max_stack: u16, max_locals: u16) -> ClassFile {
    ClassFile {
        minor_version: 0,
        major_version: 48,
        access_flags: 0x21,
        name: "FrameProbe".into(),
        super_name: Some("java/lang/Object".into()),
        interfaces: vec![],
        constant_pool: ConstantPool::default(),
        fields: vec![],
        methods: vec![Method {
            access_flags: 9,
            name: "run".into(),
            descriptor: descriptor.into(),
            code: Some(Code {
                max_stack,
                max_locals,
                bytes: bytes.to_vec(),
                exception_table: vec![],
                line_numbers: vec![],
                local_variables: vec![],
            }),
            exceptions: vec![],
            synthetic: false,
        }],
        source_file: None,
        inner_classes: vec![],
        warnings: vec![],
    }
}

#[test]
fn wide_local_and_category_two_permutation_keep_the_same_throw_operand_in_both_domains() {
    // aload_0; lload_1; dup2_x1; pop2; wide astore 300; pop2;
    // wide aload 300; athrow. The saved reference crosses both copies of a long.
    let class = fixture(
        &[
            0x2a, 0x1f, 0x5d, 0x58, 0xc4, 0x3a, 0x01, 0x2c, 0x58, 0xc4, 0x19, 0x01, 0x2c, 0xbf,
        ],
        "(Ljava/io/IOException;J)V",
        5,
        301,
    );
    let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let method = &class.methods[0];
    let prepared = PreparedCode::new(method.code.as_ref().unwrap()).unwrap();
    let summary = analyze(
        &program,
        &class,
        method,
        &prepared.instructions,
        &prepared.graph,
    )
    .unwrap();
    let thrown = &summary.throws[&13];
    assert_eq!(thrown.source_type, "java/io/IOException");
    assert_eq!(
        thrown.origins,
        BTreeSet::from([Origin::Direct(Arc::from("java/io/IOException"))])
    );

    let ir = ir::decompile_method(&class, method).unwrap();
    let value = ir
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            Terminator::Throw { value, .. } => Some(value),
            _ => None,
        })
        .unwrap();
    assert!(matches!(
        ir.values[value].kind,
        ValueKind::Parameter { slot: 0, .. }
    ));
    assert_eq!(
        ir.values[value].ty,
        JvmType::Object("java/io/IOException".into())
    );
}

#[test]
fn numeric_operations_consume_operands_in_reference_frames_too() {
    let class = fixture(&[0x74, 0x01, 0xbf], "()V", 1, 0);
    let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let method = &class.methods[0];
    let prepared = PreparedCode::new(method.code.as_ref().unwrap()).unwrap();
    let error = analyze(
        &program,
        &class,
        method,
        &prepared.instructions,
        &prepared.graph,
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("operand stack underflow"));
    assert!(ir::decompile_method(&class, method).is_err());
}

#[test]
fn conversions_preserve_category_two_stack_shape_before_athrow() {
    // Every conversion result is popped with its JVM category before throwing
    // the untouched reference below it. No Java execution or source renderer is involved.
    for (opcode, input, discard) in [
        (0x85, 0x03, 0x58), // i2l
        (0x88, 0x09, 0x57), // l2i
        (0x8c, 0x0b, 0x58), // f2l
        (0x8f, 0x0e, 0x58), // d2l
        (0x90, 0x0e, 0x57), // d2f
    ] {
        let bytes = [0x2a, input, opcode, discard, 0xbf];
        let class = fixture(&bytes, "(Ljava/io/IOException;)V", 3, 1);
        let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
        let instructions = decode(&bytes).unwrap();
        let graph = ControlFlowGraph::build(&instructions, &[]).unwrap();
        let summary = analyze(&program, &class, &class.methods[0], &instructions, &graph).unwrap();
        assert_eq!(
            summary.throws[&4].source_type, "java/io/IOException",
            "{opcode:02x}"
        );
        assert!(
            ir::decompile_method(&class, &class.methods[0]).is_ok(),
            "{opcode:02x}"
        );
    }
}

#[test]
fn reference_array_joins_do_not_keep_the_first_incoming_element_type() {
    // Select between unrelated checked-exception arrays, then AALOAD/ATHROW.
    // The lifter's provisional phi type can come from either incoming array.
    for (first, second) in [(0x2b, 0x2c), (0x2c, 0x2b)] {
        let class = fixture(
            &[
                0x1a, 0x99, 0, 7, first, 0xa7, 0, 4, second, 0x03, 0x32, 0xbf,
            ],
            "(Z[Ljava/io/IOException;[Ljava/lang/IllegalAccessException;)V",
            2,
            3,
        );
        let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
        let method = &class.methods[0];
        let prepared = PreparedCode::for_method(method).unwrap();
        let summary = analyze(
            &program,
            &class,
            method,
            &prepared.instructions,
            &prepared.graph,
        )
        .unwrap();
        assert_eq!(summary.throws[&11].source_type, "java/lang/Throwable");
        assert_eq!(
            summary.throws[&11].origins,
            BTreeSet::from([Origin::Direct(Arc::from("java/lang/Throwable"))])
        );
    }
}

fn projection_ir(kinds: Vec<(ValueKind, JvmType)>) -> MethodIr {
    let block = BlockId::from_index(0);
    MethodIr {
        entry: block,
        values: kinds
            .into_iter()
            .map(|(kind, ty)| ir::Value {
                kind,
                ty,
                local: None,
                pc: 0,
                block,
            })
            .collect(),
        blocks: Default::default(),
        locals: Default::default(),
        parameters: Vec::new(),
        return_type: JvmType::Void,
        initialization_sites: Vec::new(),
    }
}

fn phi(values: &[usize]) -> ValueKind {
    ValueKind::Phi {
        slot: None,
        inputs: values
            .iter()
            .map(|&value| ir::PhiInput {
                value: ValueId::from_index(value),
                block: BlockId::from_index(0),
                throw_pc: None,
            })
            .collect(),
    }
}

#[test]
fn backward_projection_keeps_cyclic_rethrows_and_cast_limits_separate() {
    let class = fixture(&[0xb1], "()V", 0, 0);
    let api = crate::api::ApiCatalog::bundled()
        .unwrap()
        .select(
            std::slice::from_ref(&class),
            &crate::api::ApiOptions::default(),
        )
        .unwrap();
    let program = Program::new(std::slice::from_ref(&class), &api.classes).unwrap();
    let throwable = JvmType::Object("java/lang/Throwable".into());
    let io = JvmType::Object("java/io/IOException".into());
    let ir = projection_ir(vec![
        (
            ValueKind::CaughtException {
                handler: BlockId::from_index(0),
            },
            throwable.clone(),
        ),
        (phi(&[0, 2]), throwable),
        (
            ValueKind::Cast {
                value: ValueId::from_index(1),
                ty: io.clone(),
            },
            io,
        ),
    ]);
    let mut query = Analysis {
        program: &program,
        ir: &ir,
        references: HashMap::default(),
    };
    for _ in 0..2 {
        let cast = query.reference(ValueId::from_index(2)).unwrap().unwrap();
        assert_eq!(&*cast.ty, "java/io/IOException");
        assert_eq!(
            cast.origins,
            BTreeSet::from([Origin::Caught {
                block: BlockId::from_index(0),
                limit: Some(Arc::from("java/io/IOException"))
            }])
        );
        let joined = query.reference(ValueId::from_index(1)).unwrap().unwrap();
        assert_eq!(&*joined.ty, "java/lang/Throwable");
        assert!(joined.origins.contains(&Origin::Caught {
            block: BlockId::from_index(0),
            limit: None
        }));
    }
}

#[test]
fn reflective_phi_queries_require_all_independent_sources_to_be_known() {
    let class = fixture(&[0xb1], "()V", 0, 0);
    let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let ty = JvmType::Object("java/lang/Class".into());
    let mut ir = projection_ir(vec![
        (
            ValueKind::Literal(Literal::Class(JvmType::Object("FrameProbe".into()))),
            ty.clone(),
        ),
        (phi(&[0, 1]), ty.clone()),
        (
            ValueKind::Parameter {
                slot: 0,
                index: Some(0),
            },
            ty,
        ),
    ]);
    let query = |ir: &MethodIr| {
        Analysis {
            program: &program,
            ir,
            references: HashMap::default(),
        }
        .names(ValueId::from_index(1), Names::Classes)
    };
    assert_eq!(query(&ir), Some(BTreeSet::from([Arc::from("FrameProbe")])));
    ir.values[ValueId::from_index(1)].kind = phi(&[0, 1, 2]);
    assert_eq!(query(&ir), None);
    ir.values[ValueId::from_index(1)].kind = phi(&[1]);
    assert_eq!(query(&ir), None);
}

#[test]
fn reference_slices_handle_deep_aliases_and_widening_backedge_casts() {
    let class = fixture(&[0xb1], "()V", 0, 0);
    let program = Program::new(std::slice::from_ref(&class), &[]).unwrap();
    let own = JvmType::Object("FrameProbe".into());
    let object = JvmType::Object("java/lang/Object".into());
    let mut kinds = vec![
        (
            ValueKind::Allocation {
                class: "FrameProbe".into(),
            },
            own.clone(),
        ),
        // The provisional phi type deliberately comes from the first input.
        (phi(&[0, 2]), own.clone()),
        (
            ValueKind::Cast {
                value: ValueId::from_index(1),
                ty: object.clone(),
            },
            object,
        ),
    ];
    for index in 3..6000 {
        kinds.push((
            ValueKind::Alias(ValueId::from_index(index - 1)),
            own.clone(),
        ));
    }
    let ir = projection_ir(kinds);
    let mut query = Analysis {
        program: &program,
        ir: &ir,
        references: HashMap::default(),
    };
    let value = query.reference(ValueId::from_index(5999)).unwrap().unwrap();
    assert_eq!(&*value.ty, "java/lang/Object");
    assert_eq!(
        &*query.reference(ValueId::from_index(1)).unwrap().unwrap().ty,
        "java/lang/Object"
    );
    assert_eq!(
        query.names(ValueId::from_index(5999), Names::Instances),
        Some(BTreeSet::from([Arc::from("FrameProbe")]))
    );
}
