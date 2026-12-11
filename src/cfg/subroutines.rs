//! Expand legacy verifier subroutines by call context, without merging their continuations.
use super::*;
use crate::bytecode::Operand;
use crate::hash::HashMap;
use anyhow::{Context, bail, ensure};
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Debug)]
pub struct NormalizedCode {
    pub instructions: Vec<Instruction>,
    pub exception_table: Vec<ExceptionHandler>,
    /// Original byte offset for every normalized instruction, including synthetic jumps.
    pub original_pcs: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Frame {
    entry: BlockId,
    continuation: BlockId,
    return_local: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    block: BlockId,
    calls: Vec<Frame>,
    strip_return_store: bool,
}

impl NormalizedCode {
    fn emit(&mut self, mut instruction: Instruction) {
        self.original_pcs.push(instruction.pc);
        instruction.pc = self.instructions.len() as u32;
        self.instructions.push(instruction);
    }
}

/// Charge distinct call contexts before queueing them. A single block can
/// carry a long body, many switch arms, or many protected ranges. Reserve
/// space for a synthetic jump and count catch names in 16-byte chunks.
fn expansion_cost(block: &BasicBlock, instructions: &[Instruction], depth: usize) -> usize {
    let cases = match &instructions[block.end - 1].operand {
        Operand::Switch { cases, .. } => cases.len(),
        _ => 0,
    };
    let handlers = block
        .handlers
        .iter()
        .map(|edge| {
            1 + edge
                .catch_type
                .as_ref()
                .map_or(0, |name| name.len().div_ceil(16))
        })
        .sum::<usize>();
    (block.end - block.start) + 1 + depth + cases + handlers
}

/// Lexical membership follows a JSR's continuation, not its called body. A
/// finally clause can abandon its return address with break/continue/throw.
/// Code shared with an enclosing context belongs to that outer context, so a
/// transfer there ends the abandoned call before the next loop iteration.
fn memberships(
    graph: &ControlFlowGraph,
    instructions: &[Instruction],
) -> Result<IdVec<BlockId, Vec<BlockId>>> {
    let mut entries = BTreeSet::from([graph.entry]);
    for instruction in instructions
        .iter()
        .filter(|instruction| instruction.opcode == 0xa8)
    {
        entries.insert(
            graph
                .block_at_pc(
                    instructions,
                    instruction.branch_target().context("jsr without target")?,
                )
                .context("jsr target is not a block")?,
        );
    }
    let mut owners: IdVec<BlockId, _> = vec![Vec::new(); graph.blocks.len()].into();
    let mut seen: IdVec<BlockId, _> = vec![None; graph.blocks.len()].into();
    let mut total = 0usize;
    for entry in entries {
        let mut pending = vec![entry];
        while let Some(node) = pending.pop() {
            if seen[node] == Some(entry) {
                continue;
            }
            seen[node] = Some(entry);
            total += 1;
            ensure!(
                total <= 1_000_000,
                "legacy subroutine membership exceeds one million block contexts"
            );
            owners[node].push(entry);
            let block = &graph.blocks[node];
            let last = &instructions[block.end - 1];
            if last.opcode == 0xa8 {
                if block.end < instructions.len() {
                    pending.push(graph.instruction_blocks[block.end]);
                }
            } else if last.opcode != 0xa9 {
                pending.extend(block.successors.iter().copied());
            }
            pending.extend(block.handlers.iter().map(|handler| handler.target));
        }
    }
    Ok(owners)
}

/// Inline `jsr`/`ret` finally subroutines, preserving the calling continuation and
/// ordered exception regions for every clone. Common javac/KJava return-address
/// stores and nested subroutines are supported. Return-address arithmetic or
/// shuffling is rejected explicitly rather than guessed.
pub fn normalize_subroutines(
    instructions: &[Instruction],
    exceptions: &[ExceptionHandler],
) -> Result<NormalizedCode> {
    if !instructions.iter().any(|i| matches!(i.opcode, 0xa8 | 0xa9)) {
        return Ok(NormalizedCode {
            instructions: instructions.to_vec(),
            exception_table: exceptions.to_vec(),
            original_pcs: instructions.iter().map(|i| i.pc).collect(),
        });
    }
    let graph = build(instructions, exceptions)?;
    let owners = memberships(&graph, instructions)?;
    let block_at = |pc| {
        graph
            .block_at_pc(instructions, pc)
            .with_context(|| format!("subroutine target {pc} is not a block"))
    };
    let mut ids = HashMap::default();
    let mut remaining = 1_000_000usize;
    let mut intern = |state: State, queue: &mut VecDeque<State>| -> Result<u32> {
        if let Some(&id) = ids.get(&state) {
            return Ok(id);
        }
        let block = &graph.blocks[state.block];
        remaining = remaining
            .checked_sub(expansion_cost(block, instructions, state.calls.len()))
            .with_context(|| {
                format!(
                    "legacy subroutine expansion limit reached at byte {}",
                    instructions[block.start].pc
                )
            })?;
        let id = ids.len() as u32;
        queue.push_back(state.clone());
        ids.insert(state, id);
        Ok(id)
    };
    let mut queue = VecDeque::new();
    intern(
        State {
            block: graph.entry,
            calls: Vec::new(),
            strip_return_store: false,
        },
        &mut queue,
    )?;
    let mut code = NormalizedCode {
        instructions: Vec::new(),
        original_pcs: Vec::new(),
        exception_table: Vec::new(),
    };
    // Emit in discovery order. Targets hold clone IDs until every clone's
    // starting offset is known. Each original table row keeps its priority.
    let mut starts = Vec::new();
    let mut ranges: Vec<Vec<ExceptionHandler>> = vec![Vec::new(); exceptions.len()];
    while let Some(state) = queue.pop_front() {
        let start_pc = code.instructions.len() as u32;
        starts.push(start_pc);
        let block = &graph.blocks[state.block];
        let last = &instructions[block.end - 1];
        let mut next = |target: BlockId, mut calls: Vec<Frame>, strip_return_store: bool| {
            if !strip_return_store {
                if owners[target].contains(&graph.entry) {
                    calls.clear();
                } else if let Some(index) = calls
                    .iter()
                    .position(|frame| owners[target].contains(&frame.entry))
                {
                    calls.truncate(index + 1);
                }
            }
            intern(
                State {
                    block: target,
                    calls,
                    strip_return_store,
                },
                &mut queue,
            )
        };
        let fallthrough = if last.can_fall_through() {
            let &target = graph
                .instruction_blocks
                .get(block.end)
                .context("subroutine falls off code")?;
            Some(next(target, state.calls.clone(), false)?)
        } else {
            None
        };
        let jump = |target| Instruction {
            pc: last.pc,
            opcode: 0xa7,
            operand: Operand::Branch(target),
        };
        let mut skip_store = state.strip_return_store;
        for original in &instructions[block.start..block.end] {
            if skip_store {
                // The JSR call validated the first non-NOP as astore or pop.
                skip_store = original.opcode == 0;
                continue;
            }
            let mut instruction = original.clone();
            match instruction.opcode {
                0xa8 => {
                    let entry = block_at(last.branch_target().context("jsr without target")?)?;
                    ensure!(
                        !state.calls.iter().any(|frame| frame.entry == entry),
                        "recursive jsr at byte {}",
                        last.pc
                    );
                    ensure!(
                        block.end < instructions.len(),
                        "jsr has no continuation at byte {}",
                        last.pc
                    );
                    let continuation = graph.instruction_blocks[block.end];
                    let entry_block = &graph.blocks[entry];
                    let first = instructions[entry_block.start..entry_block.end]
                        .iter()
                        .find(|i| i.opcode != 0x00)
                        .context("empty jsr entry")?;
                    let return_local = match (&first.operand, first.opcode) {
                        (Operand::Local(local), 0x3a) => Some(*local),
                        (Operand::None, 0x57) => None,
                        _ => bail!(
                            "unsupported return-address manipulation at jsr entry {}: expected astore or pop",
                            first.pc
                        ),
                    };
                    let mut calls = state.calls.clone();
                    calls.push(Frame {
                        entry,
                        continuation,
                        return_local,
                    });
                    instruction = jump(next(entry, calls, true)?);
                }
                0xa9 => {
                    let Operand::Local(local) = last.operand else {
                        bail!("ret without local at byte {}", last.pc)
                    };
                    let frame = state.calls.last().context("ret without active jsr")?;
                    ensure!(
                        frame.return_local == Some(local),
                        "ret at byte {} reads a different return-address local",
                        last.pc
                    );
                    let continuation = frame.continuation;
                    let mut calls = state.calls.clone();
                    calls.pop();
                    instruction = jump(next(continuation, calls, false)?);
                }
                _ => match &mut instruction.operand {
                    Operand::Branch(pc) => *pc = next(block_at(*pc)?, state.calls.clone(), false)?,
                    Operand::Switch { default, cases } => {
                        *default = next(block_at(*default)?, state.calls.clone(), false)?;
                        for (_, pc) in cases {
                            *pc = next(block_at(*pc)?, state.calls.clone(), false)?;
                        }
                    }
                    _ => (),
                },
            }
            code.emit(instruction);
        }
        if let Some(target) = fallthrough
            && target != starts.len() as u32
        {
            code.emit(jump(target));
        }
        if code.instructions.len() as u32 == start_pc {
            // A block consisting solely of the return-address store still
            // needs a distinct location for branches and protected ranges.
            code.emit(Instruction {
                pc: last.pc,
                opcode: 0,
                operand: Operand::None,
            });
        }
        let end_pc = code.instructions.len() as u32;
        for edge in &block.handlers {
            let handler_pc = next(edge.target, state.calls.clone(), false)?;
            let row = &mut ranges[edge.table_index];
            if let Some(previous) = row.last_mut()
                && previous.end_pc == start_pc
                && previous.handler_pc == handler_pc
            {
                previous.end_pc = end_pc;
            } else {
                row.push(ExceptionHandler {
                    start_pc,
                    end_pc,
                    handler_pc,
                    catch_type: edge.catch_type.clone(),
                });
            }
        }
    }
    for instruction in &mut code.instructions {
        match &mut instruction.operand {
            Operand::Branch(target) => *target = starts[*target as usize],
            Operand::Switch { default, cases } => {
                *default = starts[*default as usize];
                for (_, target) in cases {
                    *target = starts[*target as usize];
                }
            }
            _ => (),
        }
    }
    for mut range in ranges.into_iter().flatten() {
        range.handler_pc = starts[range.handler_pc as usize];
        code.exception_table.push(range);
    }
    Ok(code)
}
