//! Extract ordinary helper bodies directly between successive field publications.
use crate::hash::{HashMap, HashSet};
use crate::index::LocalId;
use crate::ir::fragments::Rebinder;
use crate::{
    Result,
    classfile::JvmType,
    ir::{MethodIr, Statement, Terminator, Value, ValueId, ValueKind},
    program::{ClassId, Program},
};
use anyhow::ensure;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Publication {
    pub field: Option<usize>,
    pub ir: MethodIr,
    /// Original local IDs, in the same order as the extracted method's locals.
    pub locals: BTreeSet<LocalId>,
    pub direct: Option<ValueId>,
}

pub(super) fn publications(
    program: &Program<'_>,
    owner: ClassId,
    source: &MethodIr,
) -> Result<Vec<Publication>> {
    let class = program.class(owner);
    let mut starts = HashMap::<_, Vec<_>>::default();
    for site in &source.initialization_sites {
        starts
            .entry((site.block, site.statement_start))
            .or_default()
            .push(site);
    }
    let mut result = Vec::new();
    let mut assigned = HashSet::default();
    let mut cursor = (source.entry, 0);
    loop {
        let mut blocks = BTreeMap::new();
        let mut sites = Vec::new();
        let mut pending = vec![cursor.0];
        let mut publication = None;
        let mut returned = false;
        while let Some(id) = pending.pop() {
            if blocks.contains_key(&id) {
                continue;
            }
            let start = if id == cursor.0 { cursor.1 } else { 0 };
            let mut body = source.blocks[id].clone();
            body.statements.clear();
            if start != 0 {
                body.caught_exception = None;
            }
            let mut next = None;
            for position in start..=source.blocks[id].statements.len() {
                for &site in starts.get(&(id, position)).into_iter().flatten() {
                    let mut site = site.clone();
                    site.statement_start = body.statements.len();
                    sites.push(site);
                }
                let Some(statement) = source.blocks[id].statements.get(position) else {
                    break;
                };
                if let Statement::PutField {
                    field,
                    receiver: None,
                    value,
                    ..
                } = statement
                {
                    if super::super::fields::redundant_constant_store(
                        program, owner, source, field, None, *value,
                    ) {
                        continue;
                    }
                    if let Some(field) =
                        program.resolve_field(&field.owner, &field.name, &field.descriptor)
                        && field.class == owner
                    {
                        ensure!(
                            class.fields[field.index].constant_value.is_none(),
                            "interface constant is overwritten by initializer"
                        );
                        next = Some((field.index, (id, position + 1), *value));
                        body.terminator = Terminator::Return(Some(*value));
                        break;
                    }
                }
                body.statements.push(statement.clone());
            }
            if let Some(next) = next {
                ensure!(
                    publication.is_none_or(|old| old == next),
                    "interface field assignment order or continuation depends on control flow"
                );
                publication = Some(next);
            } else {
                returned |= matches!(body.terminator, Terminator::Return(_));
                pending.extend(body.terminator.successors());
            }
            pending.extend(body.handlers.iter().map(|handler| handler.target));
            // A branch to the original block starts at its first statement, not
            // at our publication cursor. Crossing that boundary repeats a store.
            ensure!(
                cursor.1 == 0 || !pending.contains(&cursor.0),
                "interface initializer reenters an earlier field assignment"
            );
            blocks.insert(id, body);
        }
        let field = publication.map(|(field, _, _)| field);
        if let Some(field) = field {
            ensure!(
                !returned,
                "interface initializer conditionally omits a field assignment"
            );
            ensure!(
                assigned.insert(field),
                "interface field {} is assigned more than once",
                class.fields[field].name
            );
        } else if blocks.values().all(|block| {
            block.statements.is_empty()
                && matches!(
                    block.terminator,
                    Terminator::Goto(_) | Terminator::Return(None)
                )
        }) {
            break;
        }
        let direct = publication
            .filter(|_| {
                blocks.values().all(|block| {
                    block.statements.is_empty()
                        && block.handlers.is_empty()
                        && matches!(
                            block.terminator,
                            Terminator::Goto(_) | Terminator::Return(_)
                        )
                })
            })
            .map(|(_, _, value)| value);
        let locals = super::super::local_flow::active_locals_in(source, blocks.values());
        let ty = field.map_or_else(
            || Ok(JvmType::Object("java/lang/Object".into())),
            |field| JvmType::parse(&class.fields[field].descriptor),
        )?;
        let (mut copy, mut ir) = Rebinder::selected(source, cursor.0, &blocks, ty);
        ir.initialization_sites = sites
            .into_iter()
            .map(|mut site| {
                site.block = copy.blocks[&site.block];
                site
            })
            .collect();
        for &local in &locals {
            copy.declare(
                &mut ir,
                local,
                source.locals[local].clone(),
                ValueKind::Phi {
                    inputs: vec![],
                    slot: None,
                },
            );
        }
        copy.copy_blocks(&mut ir, &blocks)?;
        if field.is_none() {
            let null = ir.values.push(Value {
                local: None,
                ty: ir.return_type.clone(),
                kind: ValueKind::Literal(crate::ir::Literal::Null),
                pc: 0,
                block: ir.entry,
            });
            for block in &mut ir.blocks {
                if matches!(block.terminator, Terminator::Return(None)) {
                    block.terminator = Terminator::Return(Some(null));
                }
            }
        }
        result.push(Publication {
            field,
            ir,
            locals,
            direct,
        });
        match publication {
            Some((_, next, _)) => cursor = next,
            None => break,
        }
    }
    Ok(result)
}
