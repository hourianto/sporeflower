//! Forward must-analysis of copies and literal contents of scheduled locals.
//!
//! SSA identities can be re-evaluated on every loop iteration. Facts therefore
//! describe current local contents. A write removes its destination from its
//! previous content class; the other snapshots still agree. Exceptional entries
//! meet snapshots at throwing operations, before their result stores commit.
//! Queries and redundant-store removal share the same sparse content analysis.
use super::*;
use crate::hash::HashMap;
use crate::index::IdVec;
use std::collections::VecDeque;
use std::rc::Rc;

// Every nonliteral class points directly to its smallest local. A known
// non-null representative keeps its own entry, including for a singleton.
type Facts = HashMap<LocalId, Content>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum LiteralKey {
    Null,
    Int(i32),
    Long(i64),
    Float(u32),
    Double(u64),
    String(Vec<u16>),
    Class(JvmType),
}

impl From<&Literal> for LiteralKey {
    fn from(value: &Literal) -> Self {
        match value {
            Literal::Null => Self::Null,
            Literal::Int(value) => Self::Int(*value),
            Literal::Long(value) => Self::Long(*value),
            Literal::Float(value) => Self::Float(value.to_bits()),
            Literal::Double(value) => Self::Double(value.to_bits()),
            Literal::String(value) => Self::String(value.clone()),
            Literal::Class(value) => Self::Class(value.clone()),
        }
    }
}

#[derive(Clone, Copy)]
enum ActionKind {
    Kill { non_null: bool },
    Acquired,
    Copy(LocalId),
    Literal(Content),
}

#[derive(Clone, Copy)]
struct Action {
    local: LocalId,
    statement: usize,
    kind: ActionKind,
}

#[derive(Clone, Copy)]
struct Predecessor {
    block: BlockId,
    exceptional: bool,
    null_test: Option<(LocalId, bool)>,
}

#[derive(Clone, Default)]
struct Completion {
    normal: Option<Rc<Facts>>,
    exceptional: Option<Rc<Facts>>,
}

/// Facts refer to the exact scheduled statement positions used to build them.
/// Build a new analysis after mutating the graph or its statement lists.
pub(crate) struct AvailableCopies {
    entries: IdVec<BlockId, Option<Rc<Facts>>>,
    actions: IdVec<BlockId, Vec<Action>>,
    literals: HashMap<LiteralKey, Content>,
}

/// One exact pre-statement content view. It can answer several peer queries
/// without replaying the statement prefix.
pub(super) struct AssignmentContents {
    facts: Rc<Facts>,
    rhs: Content,
}

impl AssignmentContents {
    pub(super) fn held_by(&self, local: LocalId) -> bool {
        content(&self.facts, local) == self.rhs
    }
}

impl AvailableCopies {
    pub(crate) fn analyze(ir: &MethodIr) -> Self {
        analyze(ir, Paths::Feasible)
    }

    /// `before == statements.len()` queries the state before the terminator.
    /// This proves read identity only; it never licenses renaming destinations.
    pub(crate) fn reads_same(
        &self,
        block: BlockId,
        before: usize,
        left: LocalId,
        right: LocalId,
    ) -> bool {
        if left == right {
            return true;
        }
        let Some(facts) = self.before(block, before) else {
            return false;
        };
        content(&facts, left) == content(&facts, right)
    }

    /// Only normal-completion facts at this exact source position participate.
    /// In particular, a literal initializer is not a timeless property of its
    /// ValueId: later writes and loop reentry can replace the local's contents.
    pub(crate) fn reads_literal(
        &self,
        block: BlockId,
        before: usize,
        local: LocalId,
        literal: &Literal,
    ) -> bool {
        let expected = match literal {
            Literal::Null => Content::Null,
            _ => match self.literals.get(&LiteralKey::from(literal)) {
                Some(&value) => value,
                None => return false,
            },
        };
        self.before(block, before)
            .is_some_and(|facts| content(&facts, local) == expected)
    }

    pub(crate) fn equals_guard_literal(
        &self,
        block: BlockId,
        before: usize,
        local: LocalId,
        literal: &Literal,
    ) -> Option<bool> {
        let facts = self.before(block, before)?;
        match (content(&facts, local), literal) {
            (Content::Integer(actual), Literal::Int(expected)) => Some(actual == *expected),
            (Content::Null, Literal::Null) => Some(true),
            (value, Literal::Null) if value.is_non_null() => Some(false),
            _ => None,
        }
    }

    pub(crate) fn reads_non_null(&self, block: BlockId, before: usize, local: LocalId) -> bool {
        self.before(block, before)
            .is_some_and(|facts| content(&facts, local).is_non_null())
    }

    /// A field receiver can be evaluated after an embedded assignment in the
    /// same expression. Entry facts apply only while that local stays intact.
    pub(crate) fn non_null_operand(
        &self,
        block: BlockId,
        statement: usize,
        local: LocalId,
    ) -> bool {
        self.reads_non_null(block, statement, local) && {
            let actions = &self.actions[block];
            let start = actions.partition_point(|a| a.statement < statement);
            !actions[start..]
                .iter()
                .take_while(|a| a.statement == statement)
                .any(|a| a.local == local)
        }
    }

    pub(super) fn assignment_contents(
        &self,
        ir: &MethodIr,
        block: BlockId,
        statement: usize,
    ) -> Option<AssignmentContents> {
        // This is the RHS's normal-completion content, not a claim that the
        // destination already contains it or that a throwing conversion commits.
        let rhs = assignment_rhs(ir, ir.blocks.get(block)?.statements.get(statement)?)?;
        let facts = self.before(block, statement)?;
        let rhs = match rhs {
            AssignmentRhs::Copy(local) => content(&facts, local),
            AssignmentRhs::Literal(literal) => *self.literals.get(&literal)?,
        };
        Some(AssignmentContents { facts, rhs })
    }

    fn before(&self, block: BlockId, before: usize) -> Option<Rc<Facts>> {
        let mut facts = self.entries.get(block).cloned().flatten()?;
        for &action in &self.actions[block] {
            if action.statement >= before {
                break;
            }
            if !transfer(&mut facts, action) {
                return None;
            }
        }
        Some(facts)
    }
}

enum AssignmentRhs {
    Copy(LocalId),
    Literal(LiteralKey),
}

pub(super) fn has_assignment_contents(ir: &MethodIr, statement: &Statement) -> bool {
    assignment_rhs(ir, statement).is_some()
}

fn assignment_rhs(ir: &MethodIr, statement: &Statement) -> Option<AssignmentRhs> {
    if let Some((_, source)) = copy(ir, statement, false) {
        return Some(AssignmentRhs::Copy(source));
    }
    let Statement::Assign { value, .. } = statement else {
        return None;
    };
    if matches!(
        ir.values[value.value()].kind,
        ValueKind::Literal(Literal::String(_) | Literal::Class(_))
    ) {
        return None;
    }
    let (_, literal) = literal_assignment(ir, statement)?;
    Some(AssignmentRhs::Literal(literal))
}

/// A copy needed on a scheduled path supplies a reaching definition for
/// allocation. Read-equivalence proofs and final store removal may also use
/// branch predicates and the normal completion of successful operations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Paths {
    Scheduled,
    Feasible,
}

impl Paths {
    fn assume<T>(self, fact: Option<T>) -> Option<T> {
        fact.filter(|_| self == Self::Feasible)
    }
}

fn analyze(ir: &MethodIr, paths: Paths) -> AvailableCopies {
    let mut literals = HashMap::default();
    let inline_writes = ir
        .values
        .iter()
        .any(|value| value.kind.local_write().is_some());
    let actions: IdVec<BlockId, Vec<_>> = ir
        .blocks
        .iter()
        .map(|block| {
            let mut actions = Vec::new();
            for (index, statement) in block.statements.iter().enumerate() {
                let assigned = if let Some((destination, source)) = copy(ir, statement, true) {
                    Some((destination, ActionKind::Copy(source)))
                } else if let Some((destination, literal)) = literal_assignment(ir, statement) {
                    let id = literals.len();
                    let identity = match literal {
                        LiteralKey::Null => Content::Null,
                        LiteralKey::Int(value) => Content::Integer(value),
                        LiteralKey::String(_) | LiteralKey::Class(_) => {
                            Content::ReferenceLiteral(id)
                        }
                        _ => Content::Literal(id),
                    };
                    Some((
                        destination,
                        ActionKind::Literal(*literals.entry(literal).or_insert(identity)),
                    ))
                } else {
                    paths
                        .assume(acquired_local(ir, statement))
                        .map(|local| (local, ActionKind::Acquired))
                };
                if let Some((local, kind)) = assigned {
                    actions.push(Action {
                        local,
                        statement: index,
                        kind,
                    });
                    continue;
                }
                if inline_writes {
                    super::scheduled::for_each_statement_root(statement, |root| {
                        super::local_effects::expression(ir, root).writes(&mut |local| {
                            actions.push(Action {
                                local,
                                statement: index,
                                kind: ActionKind::Kill { non_null: false },
                            });
                        });
                    });
                }
                if let Statement::Assign { local, .. } = statement {
                    actions.push(Action {
                        local: *local,
                        statement: index,
                        kind: ActionKind::Kill {
                            non_null: non_null_assignment(ir, statement) == Some(*local),
                        },
                    });
                }
            }
            if inline_writes {
                for value in block.terminator.operands() {
                    super::local_effects::expression(ir, ValueUse::Reference(value)).writes(
                        &mut |local| {
                            actions.push(Action {
                                local,
                                statement: block.statements.len(),
                                kind: ActionKind::Kill { non_null: false },
                            });
                        },
                    );
                }
            }
            actions
        })
        .collect();
    let count = ir.blocks.len();
    let mut predecessors: IdVec<BlockId, _> = vec![vec![]; count].into();
    let mut seeds: IdVec<BlockId, _> = vec![false; count].into();
    seeds[ir.entry] = true;
    for (source, block) in ir.blocks.iter_enumerated() {
        let null_test = paths.assume(non_null_edge(ir, &block.terminator));
        for target in block.terminator.successors() {
            predecessors[target].push(Predecessor {
                block: source,
                exceptional: false,
                null_test: null_test.map(|(non_null, local)| (local, target == non_null)),
            });
        }
        for handler in crate::cfg::dispatch::effective(&block.handlers) {
            predecessors[handler.target].push(Predecessor {
                block: source,
                exceptional: true,
                null_test: None,
            });
        }
    }
    // Reuse the scheduled expression's ordered effects. A handler sees every
    // possible throw, including failures before an embedded local write and
    // failures after it. Only protected blocks need these transient trees.
    let exceptional: IdVec<BlockId, Vec<_>> = ir
        .blocks
        .iter()
        .map(|block| {
            if block.handlers.is_empty() {
                Vec::new()
            } else {
                block
                    .statements
                    .iter()
                    .map(|statement| super::local_effects::statement(ir, statement, true))
                    .chain(std::iter::once(super::local_effects::terminator(
                        ir,
                        &block.terminator,
                        true,
                    )))
                    .collect()
            }
        })
        .collect();
    let caught: IdVec<BlockId, _> = ir
        .blocks
        .iter()
        .map(|block| {
            block
                .caught_exception
                .and_then(|value| ir.values[value].local)
        })
        .collect();
    let mut seed = Facts::default();
    if let Some(&receiver) = ir.parameters.first().filter(|&&value| ir.is_this(value))
        && let Some(local) = ir.values[receiver].local
    {
        seed.insert(local, Content::NonNull(local));
    }
    let entry_facts = Rc::new(seed);
    // None is the lattice's initial top. Entry knows only the receiver;
    // sharing unchanged sparse maps makes straight-line regions cheap.
    let mut outputs: IdVec<BlockId, _> = vec![Completion::default(); count].into();
    let mut entries: IdVec<BlockId, Option<Rc<Facts>>> = vec![None; count].into();
    let mut pending: VecDeque<_> = ir.blocks.ids().collect();
    let mut queued: IdVec<BlockId, _> = vec![true; count].into();
    while let Some(block) = pending.pop_front() {
        queued[block] = false;
        let incoming = incoming(
            block,
            &predecessors,
            &seeds,
            &outputs,
            &entry_facts,
            &caught,
        );
        if entries[block] == incoming {
            continue;
        }
        entries[block] = incoming.clone();
        let Some(mut facts) = incoming else {
            continue;
        };
        let mut escaping = None;
        let normal = if exceptional[block].is_empty() {
            actions[block]
                .iter()
                .all(|&action| transfer(&mut facts, action))
        } else {
            let mut actions = actions[block].iter().peekable();
            exceptional[block]
                .iter()
                .enumerate()
                .all(|(index, effect)| {
                    let mut partial = facts.clone();
                    exceptional_transfer(effect, &mut partial, &mut escaping);
                    while actions
                        .peek()
                        .is_some_and(|action| action.statement == index)
                    {
                        if !transfer(&mut facts, *actions.next().unwrap()) {
                            return false;
                        }
                    }
                    true
                })
        }
        .then_some(facts);
        if outputs[block].normal == normal && outputs[block].exceptional == escaping {
            continue;
        }
        outputs[block] = Completion {
            normal,
            exceptional: escaping,
        };
        let targets = ir.blocks[block].terminator.successors().into_iter().chain(
            crate::cfg::dispatch::effective(&ir.blocks[block].handlers)
                .map(|handler| handler.target),
        );
        for target in targets {
            if !queued[target] {
                queued[target] = true;
                pending.push_back(target);
            }
        }
    }
    AvailableCopies {
        entries,
        actions,
        literals,
    }
}

pub(super) fn eliminate(raw: &mut super::lift::RawIr, paths: Paths) {
    let removable = |ir: &MethodIr, statement: &Statement| {
        if paths == Paths::Feasible {
            has_assignment_contents(ir, statement)
        } else {
            copy(ir, statement, false).is_some()
        }
    };
    if !raw.ir.blocks.iter().any(|block| {
        block
            .statements
            .iter()
            .any(|statement| removable(&raw.ir, statement))
    }) {
        return;
    }
    let analysis = analyze(&raw.ir, paths);
    for (block, actions) in analysis.actions.iter_enumerated() {
        let Some(mut facts) = analysis.entries[block].clone() else {
            continue;
        };
        let mut removed = Vec::new();
        for &action in actions {
            let statement = raw.ir.blocks[block].statements.get(action.statement);
            let removable = statement.is_some_and(|statement| removable(&raw.ir, statement));
            let repeated = match action.kind {
                ActionKind::Copy(source) => Some(content(&facts, source)),
                ActionKind::Literal(literal) => Some(literal),
                ActionKind::Kill { .. } | ActionKind::Acquired => None,
            };
            if removable && repeated == Some(content(&facts, action.local)) {
                removed.push(action.statement);
            }
            transfer(&mut facts, action);
        }
        if !removed.is_empty() {
            raw.retain_statements(block, |index| removed.binary_search(&index).is_err());
        }
    }
}

fn copy(ir: &MethodIr, statement: &Statement, explicit_alias: bool) -> Option<(LocalId, LocalId)> {
    let Statement::Assign { local, value } = statement else {
        return None;
    };
    let source = value.local(ir).or_else(|| {
        // Inspection retains original stores as named alias definitions.
        if explicit_alias
            && ir.values[value.value()].ty.is_reference()
            && let ValueKind::Alias(inner) = ir.values[value.value()].kind
        {
            ValueUse::Reference(inner).local(ir)
        } else {
            None
        }
    })?;
    let destination_type = &ir.locals[*local].ty;
    let source_type = &ir.locals[source].ty;
    // Reference conversions retain identity on normal completion. Primitive
    // narrowing/boolean conversions are operations, not identity relations.
    (source != *local
        && (destination_type == source_type
            || (destination_type.is_reference() && source_type.is_reference())))
    .then_some((*local, source))
}

fn literal_assignment(ir: &MethodIr, statement: &Statement) -> Option<(LocalId, LiteralKey)> {
    let Statement::Assign { local, value } = *statement else {
        return None;
    };
    if value.local(ir).is_some() {
        return None;
    }
    let value = value.value();
    let ValueKind::Literal(literal) = &ir.values[value].kind else {
        return None;
    };
    let from = &ir.values[value].ty;
    let to = &ir.locals[local].ty;
    let integral = |value: i32, ty: &JvmType| match ty {
        JvmType::Boolean => matches!(value, 0 | 1),
        JvmType::Byte => i8::try_from(value).is_ok(),
        JvmType::Short => i16::try_from(value).is_ok(),
        JvmType::Char => u16::try_from(value).is_ok(),
        JvmType::Int => true,
        _ => false,
    };
    // Track only value-preserving primitive conversions. In particular, a
    // truncated byte, int-to-float rounding, or int-to-boolean truth conversion
    // cannot inherit the literal's original numeric identity.
    let exact = match literal {
        Literal::Null => to.is_reference(),
        Literal::Int(value) => integral(*value, from) && integral(*value, to),
        Literal::Long(_) => *from == JvmType::Long && *to == JvmType::Long,
        Literal::Float(_) => *from == JvmType::Float && *to == JvmType::Float,
        Literal::Double(_) => *from == JvmType::Double && *to == JvmType::Double,
        Literal::String(_) | Literal::Class(_) => from.is_reference() && to.is_reference(),
    };
    exact.then(|| (local, LiteralKey::from(literal)))
}

fn non_null_edge(ir: &MethodIr, terminator: &Terminator) -> Option<(BlockId, LocalId)> {
    let Terminator::Branch {
        condition,
        then_target,
        else_target,
    } = terminator
    else {
        return None;
    };
    if then_target == else_target {
        return None;
    }
    let target = match condition.op {
        CompareOp::Eq => else_target,
        CompareOp::Ne => then_target,
        _ => return None,
    };
    let local = [
        (condition.left, condition.right),
        (condition.right, condition.left),
    ]
    .into_iter()
    .find_map(|(value, null)| {
        let null = &ir.values[null];
        (null.local.is_none() && matches!(null.kind, ValueKind::Literal(Literal::Null)))
            .then_some(ir.values[value].local)
            .flatten()
    })?;
    Some((*target, local))
}

fn acquired_local(ir: &MethodIr, statement: &Statement) -> Option<LocalId> {
    match *statement {
        Statement::Monitor { value, enter: true } => ValueUse::Reference(value).local(ir),
        _ => None,
    }
}

fn non_null_assignment(ir: &MethodIr, statement: &Statement) -> Option<LocalId> {
    let Statement::Assign { local, value } = *statement else {
        return None;
    };
    (value.local(ir).is_none()
        && matches!(
            ir.values[value.value()].kind,
            ValueKind::New { .. } | ValueKind::NewArray { .. } | ValueKind::ArrayInitializer { .. }
        ))
    .then_some(local)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Content {
    Local(LocalId),
    NonNull(LocalId),
    Literal(usize),
    Integer(i32),
    Null,
    ReferenceLiteral(usize),
}

impl Content {
    fn is_non_null(self) -> bool {
        matches!(self, Self::NonNull(_) | Self::ReferenceLiteral(_))
    }

    fn representative(self) -> Option<LocalId> {
        match self {
            Self::Local(local) | Self::NonNull(local) => Some(local),
            Self::Literal(_) | Self::Integer(_) | Self::Null | Self::ReferenceLiteral(_) => None,
        }
    }

    fn represented_by(self, local: LocalId) -> Self {
        if matches!(self, Self::NonNull(_)) {
            Self::NonNull(local)
        } else {
            Self::Local(local)
        }
    }
}

fn content(facts: &Facts, local: LocalId) -> Content {
    facts.get(&local).copied().unwrap_or(Content::Local(local))
}

fn common_contents(left: &Facts, right: &Facts) -> Facts {
    // Refine classes by pairs of incoming identities. A shared-object copy on
    // one predecessor and two nulls on another still prove equality at the join.
    // A local absent from the left is its own nullable representative, so
    // only explicit left entries can contribute an entry to the result.
    let mut result = Facts::default();
    let mut differing = Vec::new();
    for (&local, &a) in left {
        let b = content(right, local);
        if a == b {
            result.insert(local, a);
            continue;
        }
        // A nullable representative is implicit in its map. When it also
        // belongs to the right-hand class it remains this pair's smallest
        // member; every other implicit left root remains absent in the meet.
        if let Content::Local(root) = a
            && content(right, root) == b
        {
            result.insert(local, a);
            continue;
        }
        differing.push((local, (a, b)));
    }
    differing.sort_unstable_by_key(|&(local, _)| local);
    let mut groups = HashMap::<(Content, Content), Content>::default();
    for (local, pair) in differing {
        let shared = *groups.entry(pair).or_insert_with(|| {
            if pair.0.is_non_null() && pair.1.is_non_null() {
                Content::NonNull(local)
            } else {
                Content::Local(local)
            }
        });
        if shared != Content::Local(local) {
            result.insert(local, shared);
        }
    }
    result
}

fn incoming(
    block: BlockId,
    predecessors: &IdVec<BlockId, Vec<Predecessor>>,
    seeds: &IdVec<BlockId, bool>,
    outputs: &IdVec<BlockId, Completion>,
    entry_facts: &Rc<Facts>,
    caught: &IdVec<BlockId, Option<LocalId>>,
) -> Option<Rc<Facts>> {
    if seeds[block] || predecessors[block].is_empty() {
        return Some(entry_facts.clone());
    }
    let mut result = None;
    for predecessor in &predecessors[block] {
        let completion = &outputs[predecessor.block];
        let facts = if predecessor.exceptional {
            &completion.exceptional
        } else {
            &completion.normal
        };
        if let Some(facts) = facts {
            if let Some((local, non_null)) = predecessor.null_test {
                let mut edge = facts.clone();
                if refine_nullness(&mut edge, local, non_null) {
                    meet(&mut result, &edge);
                }
            } else {
                meet(&mut result, facts);
            }
        }
    }
    let mut result = result?;
    if let Some(local) = caught[block] {
        kill(&mut result, local);
    }
    Some(result)
}

fn meet(result: &mut Option<Rc<Facts>>, facts: &Rc<Facts>) {
    *result = Some(match result {
        None => facts.clone(),
        Some(old) => intersection(old, facts),
    });
}

fn intersection(left: &Rc<Facts>, right: &Rc<Facts>) -> Rc<Facts> {
    let (small, large) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    if Rc::ptr_eq(small, large)
        || small
            .iter()
            .all(|(local, fact)| large.get(local) == Some(fact))
    {
        Rc::clone(small)
    } else {
        Rc::new(common_contents(small, large))
    }
}

fn kill(facts: &mut Rc<Facts>, local: LocalId) {
    transfer(
        facts,
        Action {
            local,
            statement: 0,
            kind: ActionKind::Kill { non_null: false },
        },
    );
}

/// Internal writes can precede a later failure of the same expression. Forget
/// their old identities at the precise write, while keeping unaffected local
/// snapshots. Completed statements still use the canonical normal transfers.
fn exceptional_transfer(
    effect: &super::local_effects::Effect,
    facts: &mut Rc<Facts>,
    escaping: &mut Option<Rc<Facts>>,
) {
    use super::local_effects::Effect;
    match effect {
        Effect::Throw => meet(escaping, facts),
        Effect::Write { local, .. } => kill(facts, *local),
        Effect::Sequence(effects) => {
            for effect in effects {
                exceptional_transfer(effect, facts, escaping);
            }
        }
        Effect::Choice(left, right) => {
            let mut other = facts.clone();
            exceptional_transfer(left, facts, escaping);
            exceptional_transfer(right, &mut other, escaping);
            *facts = intersection(facts, &other);
        }
        Effect::Empty | Effect::Read(_) => (),
    }
}

// A branch refines every snapshot of the tested value. An impossible edge
// contributes no facts, including when it would otherwise seed a loop.
fn refine_nullness(facts: &mut Rc<Facts>, local: LocalId, non_null: bool) -> bool {
    let previous = content(facts, local);
    let Content::Local(root) = previous else {
        return previous.is_non_null() == non_null;
    };
    let refined = if non_null {
        Content::NonNull(root)
    } else {
        Content::Null
    };
    let facts = Rc::make_mut(facts);
    for value in facts.values_mut() {
        if *value == previous {
            *value = refined;
        }
    }
    facts.insert(root, refined);
    true
}

fn transfer(facts: &mut Rc<Facts>, action: Action) -> bool {
    let written = action.local;
    let assigned = match action.kind {
        // Successful acquisition proves non-null for the current content and
        // all its copies. A later reassignment uses the ordinary kill rules.
        ActionKind::Acquired => {
            return refine_nullness(facts, written, true);
        }
        ActionKind::Copy(source) => Some(content(facts, source)),
        ActionKind::Literal(literal) => Some(literal),
        ActionKind::Kill { non_null } => non_null.then_some(Content::NonNull(written)),
    };
    // Allocating into an already non-null representative still creates a new
    // object. Its previous snapshots must separate before retaining the fact.
    if !matches!(action.kind, ActionKind::Kill { non_null: true })
        && assigned == Some(content(facts, written))
        || assigned.is_none()
            && !facts.contains_key(&written)
            && !facts
                .values()
                .any(|value| *value == Content::Local(written))
    {
        return true;
    }
    let facts = Rc::make_mut(facts);
    // Removing the representative must preserve the other captured values.
    let old = content(facts, written);
    facts.remove(&written);
    if old.representative() == Some(written)
        && let Some(replacement) = facts
            .iter()
            .filter_map(|(&local, &value)| (value == old).then_some(local))
            .min()
    {
        for value in facts.values_mut() {
            if *value == old {
                *value = old.represented_by(replacement);
            }
        }
        if facts[&replacement] == Content::Local(replacement) {
            facts.remove(&replacement);
        }
    }
    // Equal-content writes returned above, so removing written cannot change
    // the source's class representative.
    let Some(assigned) = assigned else {
        return true;
    };
    if let Some(representative) = assigned.representative()
        && written < representative
    {
        for value in facts.values_mut() {
            if *value == assigned {
                *value = assigned.represented_by(written);
            }
        }
        facts.insert(representative, assigned.represented_by(written));
        if matches!(assigned, Content::NonNull(_)) {
            facts.insert(written, Content::NonNull(written));
        }
    } else {
        facts.insert(written, assigned);
    }
    true
}

#[cfg(test)]
#[path = "../../tests/unit/available_copies.rs"]
mod tests;
