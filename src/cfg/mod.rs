//! Dense control-flow graphs keep normal transfer and ordered exception dispatch separate.
use crate::Result;
use crate::bytecode::Instruction;
use crate::classfile::ExceptionHandler;

pub use crate::index::BlockId;
use crate::index::IdVec;

#[derive(Clone, Debug)]
pub struct ControlFlowGraph {
    pub blocks: IdVec<BlockId, BasicBlock>,
    pub entry: BlockId,
    pub instruction_blocks: Vec<BlockId>,
}

#[derive(Clone, Debug)]
pub struct BasicBlock {
    pub id: BlockId,
    pub start: usize,
    pub end: usize,
    pub successors: Vec<BlockId>,
    pub predecessors: Vec<BlockId>,
    /// Ordered lexical table, including shadowed entries.
    /// Execution analyses use `dispatch::effective` (or `effective_with`).
    pub handlers: Vec<HandlerEdge>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandlerEdge {
    pub target: BlockId,
    pub catch_type: Option<String>,
    /// Physical row in a raw graph. A prepared graph uses the first raw row
    /// for this target and catch type, so equivalent protected regions compare equal.
    pub table_index: usize,
}

mod dominators;
pub(crate) use dominators::Dominators;
mod build;
pub use build::build;
pub mod dispatch;
mod prepared;
pub use prepared::PreparedCode;
mod subroutines;
pub use subroutines::{NormalizedCode, normalize_subroutines};

/// Depth-first postorder of the blocks reachable through the supplied edges.
pub(crate) fn postorder<I: Iterator<Item = BlockId>>(
    count: usize,
    root: BlockId,
    successors: impl Fn(BlockId) -> I,
) -> Vec<BlockId> {
    let mut visited: IdVec<BlockId, _> = vec![false; count].into();
    let mut order = Vec::new();
    let mut stack = vec![(root, successors(root))];
    visited[root] = true;
    while let Some((node, edges)) = stack.last_mut() {
        if let Some(child) = edges.next() {
            if !std::mem::replace(&mut visited[child], true) {
                stack.push((child, successors(child)));
            }
        } else {
            order.push(*node);
            stack.pop();
        }
    }
    order
}

impl ControlFlowGraph {
    pub fn build(instructions: &[Instruction], exceptions: &[ExceptionHandler]) -> Result<Self> {
        build(instructions, exceptions)
    }
    pub fn block_at_pc(&self, instructions: &[Instruction], pc: u32) -> Option<BlockId> {
        instructions
            .binary_search_by_key(&pc, |i| i.pc)
            .ok()
            .map(|i| self.instruction_blocks[i])
    }
}
