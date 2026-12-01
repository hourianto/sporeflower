//! An argument region has one entry, one initialization boundary, and a uniform
//! outer exception frame. Fully owned inner handlers remain inside its helper.
use super::*;
use crate::cfg::dispatch::{effective, same_dispatch, strip_outer};
use crate::ir::scheduled::{self, ValueUse, statement_may_throw as statement_throws};
use std::ops::Range;

pub(super) struct Shape {
    pub entry: BlockId,
    pub end: BlockId,
    pub allocation_pc: u32,
    pub occurrence: usize,
    pub spans: BTreeMap<BlockId, Range<usize>>,
    pub handlers: BTreeMap<BlockId, Vec<crate::cfg::HandlerEdge>>,
}

pub(super) fn select(
    ir: &MethodIr,
    site: &crate::ir::InitializationSite,
    value: ValueId,
) -> Result<Shape> {
    let end = ir.values[value].block;
    let occurrence = super::occurrence(ir, end, value)
        .context("external allocation has no unique scheduled evaluation")?;
    let mut spans = BTreeMap::new();
    let mut handlers = BTreeMap::new();
    let mut pending = vec![site.block];
    let frame = &ir.blocks[site.block].handlers;
    ensure!(
        same_dispatch(&ir.blocks[end].handlers, frame),
        "external allocation {} at {} changes its exception frame before initialization",
        site.class,
        site.pc
    );
    while let Some(block) = pending.pop() {
        if spans.contains_key(&block) {
            continue;
        }
        let start = if block == site.block {
            site.statement_start
        } else {
            0
        };
        let stop = if block == end {
            occurrence
        } else {
            ir.blocks[block].statements.len()
        };
        ensure!(
            start <= stop,
            "allocation argument region has reversed statement boundaries"
        );
        let body = &ir.blocks[block];
        ensure!(
            !body.statements[start..stop]
                .iter()
                .any(|statement| matches!(
                    statement,
                    Statement::Monitor { .. } | Statement::ConstructorCall { .. }
                )),
            "allocation argument region crosses a monitor or receiver initialization"
        );
        let throwing =
            body.statements[start..stop]
                .iter()
                .any(|statement| statement_throws(ir, statement))
                || (block != end
                    && (matches!(body.terminator, Terminator::Throw { .. })
                        || body.terminator.operands().iter().any(|&value| {
                            scheduled::value_may_throw(ir, ValueUse::Reference(value))
                        })));
        if throwing {
            // A helper's catches run before its caller's catches. Thus owned
            // handlers must be an ordered prefix of the unchanged outer frame.
            let inner = strip_outer(&body.handlers, frame).with_context(|| {
                format!(
                    "external allocation {} at {} changes its outer argument exception frame",
                    site.class, site.pc
                )
            })?;
            let inner: Vec<_> = effective(inner).cloned().collect();
            for handler in &inner {
                ensure!(
                    handler.target != site.block,
                    "allocation argument handler reenters NEW"
                );
                pending.push(handler.target);
            }
            if !inner.is_empty() {
                handlers.insert(block, inner);
            }
        }
        spans.insert(block, start..stop);
        if block != end {
            ensure!(
                !matches!(
                    body.terminator,
                    Terminator::Return(_) | Terminator::Unreachable
                ),
                "external allocation {} at {} can return before initialization",
                site.class,
                site.pc
            );
            pending.extend(body.terminator.successors());
        }
    }
    ensure!(
        spans.contains_key(&end),
        "allocation initialization is not reachable from its NEW"
    );
    let reached = ir.reachable_blocks();
    if end != site.block {
        ensure!(
            matches!(ir.blocks[end].statements.get(occurrence), Some(Statement::Assign { value: crate::ir::ValueUse::Definition(root), .. } | Statement::Eval(root)) if *root == value),
            "cross-block allocation lacks an explicit initialization assignment"
        );
        for &source in &reached {
            for target in ir.blocks[source].terminator.successors() {
                // The initialization block's suffix/terminator is outside the
                // extracted prefix. A completed construction may loop to NEW.
                let internal = source != end && spans.contains_key(&source);
                if target == site.block {
                    ensure!(
                        !internal,
                        "allocation argument loop reexecutes NEW before initialization"
                    );
                } else if spans.contains_key(&target) {
                    ensure!(
                        internal,
                        "allocation argument region has another normal entry"
                    );
                }
            }
            for handler in effective(&ir.blocks[source].handlers) {
                ensure!(
                    !spans.contains_key(&handler.target)
                        || handler.target == site.block
                        || (source != end
                            && spans.contains_key(&source)
                            && handlers
                                .get(&source)
                                .is_some_and(|owned| owned.contains(handler))),
                    "allocation argument region has an exceptional entry"
                );
            }
        }
    }
    ensure!(
        frame
            .iter()
            .all(|handler| !spans.contains_key(&handler.target)),
        "allocation argument region contains its external handler"
    );
    let entries: BTreeSet<_> = handlers
        .values()
        .flatten()
        .map(|handler| handler.target)
        .collect();
    for &source in &reached {
        ensure!(
            !ir.blocks[source]
                .terminator
                .successors()
                .iter()
                .any(|target| entries.contains(target)),
            "allocation argument catch entry is also a normal continuation"
        );
    }
    Ok(Shape {
        entry: site.block,
        end,
        allocation_pc: site.pc,
        occurrence,
        spans,
        handlers,
    })
}

/// The selected blocks are the sole graph projection used by local ownership
/// and rebinding. Their IDs still refer to the caller until Rebinder compacts it.
pub(super) fn project(ir: &MethodIr, shape: &Shape) -> BTreeMap<BlockId, IrBlock> {
    let caught: BTreeSet<_> = shape
        .handlers
        .values()
        .flatten()
        .map(|edge| edge.target)
        .collect();
    shape
        .spans
        .iter()
        .map(|(&id, span)| {
            let block = &ir.blocks[id];
            (
                id,
                IrBlock {
                    pc: block.pc,
                    caught_exception: caught
                        .contains(&id)
                        .then_some(block.caught_exception)
                        .flatten(),
                    statements: block.statements[span.clone()].to_vec(),
                    terminator: if id == shape.end {
                        Terminator::Return(None)
                    } else {
                        block.terminator.clone()
                    },
                    handlers: shape.handlers.get(&id).cloned().unwrap_or_default(),
                },
            )
        })
        .collect()
}

pub(super) fn written(ir: &MethodIr, blocks: &BTreeMap<BlockId, IrBlock>) -> BTreeSet<LocalId> {
    let mut written = BTreeSet::new();
    for block in blocks.values() {
        written.extend(
            block
                .caught_exception
                .and_then(|value| ir.values[value].local),
        );
        for statement in &block.statements {
            written.extend(statement_assignments(ir, statement));
        }
        for value in block.terminator.operands() {
            written.extend(value_assignments(ir, ValueUse::Reference(value)));
        }
    }
    written
}

/// Replace the region with its explicit NEW/helper at the original entry.
pub(super) fn place(ir: &mut MethodIr, shape: &Shape, value: ValueId) {
    if shape.entry == shape.end {
        ir.blocks[shape.entry]
            .statements
            .drain(shape.spans[&shape.entry].clone());
        return;
    }
    let initialization = ir.blocks[shape.end].statements[shape.occurrence].clone();
    ir.blocks[shape.end].statements.drain(..=shape.occurrence);
    ir.blocks[shape.entry]
        .statements
        .truncate(shape.spans[&shape.entry].start);
    ir.blocks[shape.entry].statements.push(initialization);
    ir.blocks[shape.entry].terminator = Terminator::Goto(shape.end);
    ir.values[value].block = shape.entry;
    if shape
        .handlers
        .values()
        .flatten()
        .any(|handler| handler.target == shape.end)
    {
        ir.blocks[shape.end].caught_exception = None;
    }
    for &block in shape.spans.keys() {
        if block == shape.entry || block == shape.end {
            continue;
        }
        ir.blocks[block].statements.clear();
        ir.blocks[block].terminator = Terminator::Unreachable;
        ir.blocks[block].handlers.clear();
        ir.blocks[block].caught_exception = None;
    }
}
