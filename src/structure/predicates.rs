//! Project source predicates and continuations after cleanup ownership is final.
//! One scoped traversal normalizes each child once. Scheduled condition effects
//! retain their evaluation point; pure exit stores follow continuation proofs.
#[cfg(test)]
use super::continuations::redirect_exits;
use super::continuations::{Bindings, Continuation, ImmediateExit, Scope};
use super::{Predicate, Stmt};
use crate::ir::MethodIr;

#[cfg(test)]
mod loop_tests;

pub(super) fn normalize(ir: &MethodIr, body: Vec<Stmt>) -> Vec<Stmt> {
    normalize_with_exit(ir, body, None)
}

// Own the pending traversal explicitly: large switch/handler ladders can have
// thousands of lexical regions even when their bytecode graph is acyclic.
// Child bodies are normalized once, then moved back into their parent.
enum Work {
    Sequence(Vec<Stmt>, Option<Continuation>, Scope, bool),
    FinishSequence {
        remaining: Vec<Stmt>,
        fragments: Vec<Vec<Stmt>>,
        scope: Scope,
        exit: Option<Continuation>,
    },
    Statement(Stmt, Option<Continuation>, Scope, bool),
    FinishStatement(Stmt, Option<Stmt>, Option<usize>, bool),
}

fn normalize_with_exit(
    ir: &MethodIr,
    body: Vec<Stmt>,
    implicit_exit: Option<Continuation>,
) -> Vec<Stmt> {
    let mut work = vec![Work::Sequence(body, implicit_exit, None, false)];
    let mut bindings = Bindings::default();
    let liveness = std::cell::OnceCell::new();
    let mut completed: Vec<Vec<Stmt>> = Vec::new();
    while let Some(task) = work.pop() {
        match task {
            Work::Sequence(mut body, exit, scope, else_if) => {
                if let Some(statement) = body.pop() {
                    work.push(Work::FinishSequence {
                        remaining: body,
                        fragments: Vec::new(),
                        scope,
                        exit: exit.clone(),
                    });
                    work.push(Work::Statement(statement, exit, scope, else_if));
                } else {
                    completed.push(Vec::new());
                }
            }
            Work::Statement(mut statement, exit, scope, else_if) => {
                if let Stmt::Continue { header } = statement
                    && let Some(target) = bindings.switch_region(scope, Some(header))
                {
                    statement = Stmt::Break { target };
                }
                if let Stmt::Break { target } = statement {
                    completed.push(bindings.transfer(ir, target, scope));
                    continue;
                }
                let guard_exit = exit.as_ref().and_then(Continuation::guard_exit);
                // Record the lexical owner once. Transfers resolve through
                // that environment when visited, without rewriting descendants.
                let scope = statement.binder().map_or(scope, |binder| {
                    let follow = match statement {
                        Stmt::Label { .. } => exit.clone(),
                        Stmt::Switch { .. } => exit.clone().filter(|exit| exit.direct_return(ir)),
                        Stmt::Loop {
                            region, ref body, ..
                        } if head_exit(ir, body, region) => {
                            exit.clone().filter(|exit| exit.direct_return(ir))
                        }
                        _ => None,
                    };
                    if matches!(statement, Stmt::Switch { .. }) {
                        bindings.bind_switch(scope, binder.region(), follow, &guard_exit)
                    } else {
                        bindings.bind(scope, binder.region(), follow)
                    }
                });
                let child_exit = match &statement {
                    Stmt::If { .. } => exit,
                    Stmt::Label { region, .. } => {
                        exit.or_else(|| Some(Continuation::from(ImmediateExit::Break(*region))))
                    }
                    Stmt::Loop { header, .. } => Some(ImmediateExit::Continue(*header).into()),
                    _ => None,
                };
                let scopes = bindings.children(ir, &statement, scope);
                // Preserve a single nested decision as an else-if ladder.
                // layout_if follows bytecode order when both entries are known.
                let else_index = match &statement {
                    Stmt::If {
                        then_body,
                        else_body,
                        ..
                    } => Some(match (entry_pc(ir, then_body), entry_pc(ir, else_body)) {
                        (Some(yes), Some(no)) if no < yes => 0,
                        _ => 1,
                    }),
                    _ => None,
                };
                let bodies: Vec<_> = statement.bodies_mut().map(std::mem::take).collect();
                if bodies.is_empty() {
                    completed.push(normalize_statement(ir, statement));
                } else {
                    work.push(Work::FinishStatement(
                        statement,
                        guard_exit,
                        bindings.switch_region(scope, None),
                        else_if,
                    ));
                    for (index, (mut body, scope)) in
                        bodies.into_iter().zip(scopes).enumerate().rev()
                    {
                        if Some(index) == else_index {
                            body.retain(|statement| !empty(ir, statement));
                        }
                        let else_if = Some(index) == else_index
                            && matches!(body.as_slice(), [Stmt::If { .. }]);
                        work.push(Work::Sequence(body, child_exit.clone(), scope, else_if));
                    }
                }
            }
            Work::FinishStatement(mut statement, guard_exit, switch, else_if) => {
                let count = statement.bodies().count();
                let normalized = completed.split_off(completed.len() - count);
                for (body, normalized) in statement.bodies_mut().zip(normalized) {
                    *body = normalized;
                }
                let mut normalized = normalize_statement(ir, statement);
                if !else_if {
                    expose_guard(ir, &mut normalized, guard_exit, switch);
                }
                completed.push(normalized);
            }
            Work::FinishSequence {
                mut remaining,
                mut fragments,
                scope,
                exit,
            } => {
                let normalized = completed.pop().unwrap();
                // A successor label can normalize to a terminal transfer.
                // Propagate that completed result to its predecessor, rather
                // than precomputing continuations from the unnormalized tree.
                let exit = normalized.iter().rev().fold(exit, |exit, statement| {
                    Continuation::before(ir, statement, exit)
                });
                fragments.push(normalized);
                if let Some(statement) = remaining.pop() {
                    work.push(Work::FinishSequence {
                        remaining,
                        fragments,
                        scope,
                        exit: exit.clone(),
                    });
                    work.push(Work::Statement(statement, exit, scope, false));
                    continue;
                }
                let mut result = Vec::new();
                for statements in fragments.into_iter().rev() {
                    // Redirecting an inner label can make its parent abrupt.
                    // Its original trailing transfer is then unreachable.
                    if !super::can_complete(&result) {
                        break;
                    }
                    append(&mut result, statements);
                }
                if matches!(
                    result.last(),
                    Some(Stmt::Continue { .. } | Stmt::Break { .. })
                ) {
                    let exit = result.pop().unwrap();
                    share_branch_exit(ir, &mut result, &exit);
                    result.push(exit);
                }
                super::stackify::inline_switch_arguments(ir, &mut result, &liveness);
                completed.push(result);
            }
        }
    }
    debug_assert_eq!(completed.len(), 1);
    completed.pop().unwrap()
}

/// A short fallback following a run of guard arms can share their exit,
/// including the loop backedge taken by normal completion of its body.
fn share_branch_exit(ir: &MethodIr, statements: &mut Vec<Stmt>, exit: &Stmt) {
    let arm = |statement: &Stmt| match statement {
        Stmt::If {
            then_body,
            else_body,
            ..
        } if else_body.is_empty()
            && then_body.last().is_some_and(|last| {
                same_exit(std::slice::from_ref(last), std::slice::from_ref(exit))
            }) =>
        {
            Some(then_body.len() == 1)
        }
        _ => None,
    };
    let Some((end, bare)) = statements
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, s)| arm(s).map(|bare| (i, bare)))
    else {
        return;
    };
    let fallback = &statements[end + 1..];
    // A small ladder selecting a return value also belongs under its
    // positive match. Monitor releases are represented by the enclosing
    // synchronized statement in Java and add no statements to its arms.
    let choice = matches!(fallback.last(), Some(Stmt::Return(_)))
        && fallback.iter().any(|s| matches!(s, Stmt::If { .. }));
    let mut size = 0;
    let short = super::tree::walk(fallback).all(|s| {
        size +=
            match s {
                Stmt::If { .. } if choice => 1,
                Stmt::Return(_) => 1,
                Stmt::Break { .. } | Stmt::Throw(_) if !choice => 1,
                _ => {
                    let Some(scheduled) = s.scheduled(ir) else {
                        return false;
                    };
                    if choice {
                        if !scheduled.statements.iter().all(|s| {
                            matches!(s, crate::ir::Statement::Monitor { enter: false, .. })
                        }) {
                            return false;
                        }
                        0
                    } else {
                        scheduled.statements.len()
                    }
                }
            };
        size <= 4 + usize::from(choice)
    });
    // Work-bearing arms form an else-if ladder. A bare exit inverted over
    // another decision would indent its entire subtree under a new condition.
    if fallback.is_empty() || !(short || !bare && matches!(fallback, [Stmt::If { .. }])) {
        return;
    }
    let start = end
        - statements[..end]
            .iter()
            .rev()
            .take(126)
            .take_while(|s| arm(s) == Some(bare))
            .count();
    let mut tail = statements.split_off(end + 1);
    for arm in statements.drain(start..).rev() {
        let Stmt::If {
            condition,
            mut then_body,
            ..
        } = arm
        else {
            unreachable!()
        };
        then_body.pop();
        tail = vec![fold_if(condition, then_body, tail)];
    }
    statements.extend(tail);
}

/// A substantial conditional at a known exit reads more directly as a guard.
/// Expose a direct exit or an empty arm's existing continuation in the same
/// lexical scope. Keep shorter loop bodies together as ordinary alternatives.
fn expose_guard(ir: &MethodIr, body: &mut Vec<Stmt>, exit: Option<Stmt>, switch: Option<usize>) {
    let eligible = |s: &Stmt| {
        matches!(s, Stmt::Return(_) | Stmt::Continue { .. })
            || matches!(s, Stmt::Break { target } if Some(*target) == switch)
    };
    let leaves = |arm: &[Stmt], success: &[Stmt]| {
        let direct = matches!(arm, [s] if eligible(s));
        let transfer = if direct {
            arm.first()
        } else {
            exit.as_ref().filter(|s| eligible(s))
        }?;
        let work = !arm.is_empty() && !direct;
        if work
            && (matches!(transfer, Stmt::Return(_))
                || !matches!(arm, [s] if s.scheduled(ir).is_some_and(|s| s.statements.len() <= 3))
                || matches!(success, [Stmt::If { else_body, .. }] if !else_body.is_empty()))
        {
            return None;
        }
        if work || matches!(transfer, Stmt::Continue { .. }) || !substantial(success) {
            let mut size = 0;
            if !super::tree::walk(success).any(|s| {
                size += s.scheduled(ir).map_or(1, |s| s.statements.len());
                size > if work { 10 } else { 4 }
            }) {
                return None;
            }
        }
        Some((!direct).then(|| transfer.clone()))
    };
    let mut guards = Vec::new();
    while let [
        Stmt::If {
            then_body,
            else_body,
            ..
        },
    ] = body.as_slice()
    {
        let (append, negate) = if let Some(append) = leaves(else_body, then_body) {
            (append, true)
        } else if let Some(append) = leaves(then_body, else_body) {
            (append, false)
        } else {
            break;
        };
        let Stmt::If {
            condition,
            then_body,
            else_body,
        } = body.pop().unwrap()
        else {
            unreachable!()
        };
        let (condition, mut guard, success) = if negate {
            (condition.negated(), else_body, then_body)
        } else {
            (condition, then_body, else_body)
        };
        guard.extend(append);
        guards.push(Stmt::If {
            condition,
            then_body: guard,
            else_body: Vec::new(),
        });
        *body = success;
    }
    if !guards.is_empty() {
        guards.append(body);
        *body = guards;
    }
}

fn substantial(body: &[Stmt]) -> bool {
    body.len() > 1 && body.iter().any(|s| s.bodies().next().is_some())
}

fn empty(ir: &MethodIr, statement: &Stmt) -> bool {
    statement
        .scheduled(ir)
        .is_some_and(|scheduled| scheduled.statements.is_empty())
}

fn head_exit(ir: &MethodIr, body: &[Stmt], region: usize) -> bool {
    let Some(Stmt::If {
        then_body,
        else_body,
        ..
    }) = body.iter().find(|statement| !empty(ir, statement))
    else {
        return false;
    };
    let leaves =
        |body: &[Stmt]| matches!(body.last(), Some(Stmt::Break { target }) if *target == region);
    // A leading normal exit can become the loop bound after result projection.
    // Tail exits keep their loop owner so do/while and preupdated tests retain
    // their existing iteration boundary instead of becoming infinite loops.
    leaves(then_body) || leaves(else_body)
}

fn normalize_statement(ir: &MethodIr, statement: Stmt) -> Vec<Stmt> {
    match statement {
        Stmt::Basic(_) | Stmt::Statements { .. } if empty(ir, &statement) => Vec::new(),
        Stmt::If {
            condition,
            mut then_body,
            mut else_body,
        } => {
            let mut continuation = shared_stores(ir, &mut then_body, &mut else_body);
            let mut statement = layout_if(ir, condition, then_body, else_body);
            if let Stmt::If { else_body, .. } = &mut statement {
                layout_else_tail(ir, else_body);
            }
            continuation.insert(0, statement);
            continuation
        }
        Stmt::Label { region, body } => {
            super::stackify::simplify_label_with_ir(region, body, Some(ir))
        }
        Stmt::Switch {
            region,
            head,
            mut cases,
        } => {
            let outward = common_switch_exit(region, &mut cases);
            let mut result = vec![Stmt::Switch {
                region,
                head,
                cases,
            }];
            result.extend(outward);
            result
        }
        Stmt::Loop {
            region,
            header,
            continuation,
            mut body,
        } => {
            // Falling through the loop body already takes its own final jump.
            if matches!(body.last(), Some(Stmt::Continue { header: target }) if *target == header) {
                body.pop();
            }
            share_branch_exit(ir, &mut body, &Stmt::Continue { header });
            let outward = loop_guard(&mut body, region, header);
            let mut result = vec![Stmt::Loop {
                region,
                header,
                continuation,
                body,
            }];
            result.extend(outward);
            result
        }
        other => vec![other],
    }
}

/// A switch with no normal exit can reach its shared outward jump after the
/// switch. Keep fallthrough and all other abrupt paths at their original sites.
fn common_switch_exit(region: usize, cases: &mut [super::SwitchCase]) -> Option<Stmt> {
    let mut exits = cases.iter().filter_map(|case| match case.body.last() {
        Some(Stmt::Break { target }) => Some(*target),
        _ => None,
    });
    let target = exits.next()?;
    if target == region
        || exits.next()? != target
        || !exits.all(|other| other == target)
        || super::switch_can_complete(region, cases)
    {
        return None;
    }
    rebind_case_exits(cases, target, region);
    Some(Stmt::Break { target })
}

fn rebind_case_exits(cases: &mut [super::SwitchCase], from: usize, to: usize) {
    for case in cases {
        if let Some(Stmt::Break { target }) = case.body.last_mut()
            && *target == from
        {
            *target = to;
        }
    }
}

/// Phi edges can repeat one local store at every leaf of a source decision.
/// Its identical scheduled suffix belongs to the decision's continuation.
/// Only direct stores move: an abrupt exit or protected child keeps its owner.
fn shared_stores(ir: &MethodIr, then_body: &mut Vec<Stmt>, else_body: &mut Vec<Stmt>) -> Vec<Stmt> {
    let mut tail = Vec::new();
    while let (Some(left), Some(right)) = (
        then_body
            .last()
            .and_then(|statement| statement.scheduled(ir)),
        else_body
            .last()
            .and_then(|statement| statement.scheduled(ir)),
    ) {
        let Some(crate::ir::Statement::Assign { local, value }) = left.statements.last() else {
            break;
        };
        if !matches!(right.statements.last(),
            Some(crate::ir::Statement::Assign { local: other, value: source })
                if other == local && source == value)
        {
            break;
        }
        tail.push(Stmt::Statements {
            block: left.block,
            start: left.range().end - 1,
            end: left.range().end,
        });
        for (body, scheduled) in [(&mut *then_body, left), (&mut *else_body, right)] {
            let end = scheduled.range().end - 1;
            if end == scheduled.start {
                body.pop();
            } else {
                *body.last_mut().unwrap() = Stmt::Statements {
                    block: scheduled.block,
                    start: scheduled.start,
                    end,
                };
            }
        }
    }
    tail.reverse();
    tail
}

/// Give a loop's single guarded normal exit to the loop itself. The original
/// outward transfer stays immediately after it, under the same handler and
/// monitor parents. Both transfers skip an owned iteration update, and no
/// return value is evaluated until the identical exit has actually been taken.
fn loop_guard(
    body: &mut Vec<Stmt>,
    region: super::RegionId,
    header: super::BlockId,
) -> Option<Stmt> {
    // An empty loop can encode its test as an explicit backedge followed by
    // its exit. Make that same edge the implicit end of the loop body.
    if let [
        Stmt::If {
            condition,
            then_body,
            else_body,
        },
        Stmt::Break { target },
    ] = body.as_slice()
        && *target == region
        && else_body.is_empty()
        && matches!(then_body.as_slice(), [Stmt::Continue { header: target }] if *target == header)
    {
        *body = vec![Stmt::If {
            condition: condition.clone().negated(),
            then_body: vec![Stmt::Break { target: region }],
            else_body: Vec::new(),
        }];
        return None;
    }
    let [
        Stmt::If {
            then_body,
            else_body,
            ..
        },
        rest @ ..,
    ] = body.as_mut_slice()
    else {
        return None;
    };
    let [transfer] = then_body.as_mut_slice() else {
        return None;
    };
    let outward = match transfer {
        Stmt::Return(_) => true,
        Stmt::Break { target } => *target != region,
        Stmt::Continue { header: target } => *target != header,
        _ => false,
    };
    if !outward || !else_body.is_empty() || super::contains_break(rest, region) {
        return None;
    }
    // Direct scope is important: the loop is the only binder being removed
    // from this transfer's ancestry. A different target retains its owner,
    // even while independently recovered inner regions still reuse IDs.
    Some(std::mem::replace(transfer, Stmt::Break { target: region }))
}

fn append(result: &mut Vec<Stmt>, statements: Vec<Stmt>) {
    for statement in statements {
        if let Stmt::Break { target } = statement
            && let Some(Stmt::Switch { region, cases, .. }) = result.last_mut()
        {
            rebind_case_exits(cases, target, *region);
        }
        let Stmt::If {
            mut condition,
            mut then_body,
            mut else_body,
        } = statement
        else {
            result.push(statement);
            continue;
        };
        // Keep an abrupt arm as the guard. With two abrupt arms,
        // prefer the direct exit and expose the nested decisions.
        if !super::can_complete(&else_body)
            && (super::can_complete(&then_body)
                || direct_exit(&else_body)
                    && (!direct_exit(&then_body) || else_body.len() < then_body.len()))
        {
            condition = condition.negated();
            std::mem::swap(&mut then_body, &mut else_body);
        }
        let continuation = if super::can_complete(&then_body) {
            Vec::new()
        } else {
            std::mem::take(&mut else_body)
        };
        let guard = Stmt::If {
            condition,
            then_body,
            else_body,
        };
        for mut next in std::iter::once(guard).chain(continuation) {
            // Moving an abrupt alternative out of an else creates a new
            // boundary. Merge the guards after that boundary is established.
            if let (
                Some(Stmt::If {
                    condition: a,
                    then_body: first,
                    else_body: left,
                }),
                Stmt::If {
                    condition: b,
                    then_body: second,
                    else_body: right,
                },
            ) = (result.last_mut(), &mut next)
                && left.is_empty()
                && right.is_empty()
                && same_exit(first, second)
            {
                let left = std::mem::replace(a, Predicate::And(Vec::new()));
                let right = std::mem::replace(b, Predicate::And(Vec::new()));
                *a = left.combine(right, false);
            } else {
                result.push(next);
            }
        }
    }
}

fn direct_exit(body: &[Stmt]) -> bool {
    let Some((exit, prefix)) = body.split_last() else {
        return false;
    };
    matches!(
        exit,
        Stmt::Return(_) | Stmt::Throw(_) | Stmt::Break { .. } | Stmt::Continue { .. }
    ) && prefix
        .iter()
        .all(|statement| matches!(statement, Stmt::Basic(_) | Stmt::Statements { .. }))
}

/// Prefer input layout when both arms have an identifiable entry. In ordinary
/// compiler output the fallthrough arm precedes the jump target, including the
/// last pair in an else-if ladder. Apply this after region recovery: swapping
/// whole scoped arms cannot change handler ownership or predicate evaluation.
/// Abrupt guards and empty arms still use their existing presentation rules.
fn layout_if(
    ir: &MethodIr,
    condition: Predicate,
    then_body: Vec<Stmt>,
    else_body: Vec<Stmt>,
) -> Stmt {
    match (entry_pc(ir, &then_body), entry_pc(ir, &else_body)) {
        (Some(yes), Some(no)) if yes != no => {
            if no < yes {
                Stmt::If {
                    condition: condition.negated(),
                    then_body: else_body,
                    else_body: then_body,
                }
            } else {
                Stmt::If {
                    condition,
                    then_body,
                    else_body,
                }
            }
        }
        _ => fold_if(condition, then_body, else_body),
    }
}

/// Child normalization can turn a ladder's final pair into an abrupt guard
/// followed by its successful arm. Keep that pair in the ladder when the input
/// places the successful arm first. Both scopes stay inside the same `else`.
fn layout_else_tail(ir: &MethodIr, body: &mut Vec<Stmt>) {
    let [
        Stmt::If {
            then_body,
            else_body,
            ..
        },
        tail @ ..,
    ] = body.as_slice()
    else {
        return;
    };
    if !else_body.is_empty()
        || super::can_complete(then_body)
        || substantial(tail) && matches!(then_body.as_slice(), [Stmt::Return(_)])
    {
        return;
    }
    let (Some(exit), Some(success)) = (entry_pc(ir, then_body), entry_pc(ir, tail)) else {
        return;
    };
    if success >= exit {
        return;
    }
    let mut statements = std::mem::take(body).into_iter();
    let Stmt::If {
        condition,
        then_body,
        ..
    } = statements.next().unwrap()
    else {
        unreachable!()
    };
    body.push(layout_if(ir, condition, then_body, statements.collect()));
}

fn entry_pc(ir: &MethodIr, mut body: &[Stmt]) -> Option<u32> {
    let block = loop {
        break match body.first()? {
            Stmt::Basic(block)
            | Stmt::Statements { block, .. }
            | Stmt::Return(block)
            | Stmt::Throw(block)
            | Stmt::Unreachable(block) => *block,
            Stmt::If { condition, .. } => {
                let mut condition = condition;
                loop {
                    match condition {
                        Predicate::Atom { head, .. } => break *head,
                        Predicate::And(terms) | Predicate::Or(terms) => {
                            condition = terms.first()?
                        }
                        Predicate::Select {
                            condition: test, ..
                        } => condition = test,
                    }
                }
            }
            Stmt::Loop { header, .. } => *header,
            Stmt::Switch { head, .. } => *head,
            Stmt::Label { body: inner, .. }
            | Stmt::Try { body: inner, .. }
            | Stmt::TryFinally { body: inner, .. } => {
                body = inner;
                continue;
            }
            // A transfer's destination is not the position of the transfer.
            // Unknown or synthetic entries do not justify changing layout.
            _ => return None,
        };
    };
    ir.blocks.get(block).map(|block| block.pc)
}

pub(super) fn fold_if(
    mut condition: Predicate,
    mut then_body: Vec<Stmt>,
    mut else_body: Vec<Stmt>,
) -> Stmt {
    if then_body.is_empty() && !else_body.is_empty() {
        condition = condition.negated();
        std::mem::swap(&mut then_body, &mut else_body);
    }
    // Conditional bytecodes commonly jump over the matching arm to the next
    // test. Keep that decision chain in `else`, where Java can express it at
    // one indentation level, rather than nesting the whole chain in `then`.
    if matches!(then_body.as_slice(), [Stmt::If { .. }])
        && !else_body.is_empty()
        && !matches!(else_body.as_slice(), [Stmt::If { .. }])
    {
        condition = condition.negated();
        std::mem::swap(&mut then_body, &mut else_body);
    }
    while else_body.is_empty()
        && matches!(then_body.as_slice(), [Stmt::If { else_body, .. }] if else_body.is_empty())
    {
        let Stmt::If {
            condition: next,
            then_body: body,
            ..
        } = then_body.pop().unwrap()
        else {
            unreachable!()
        };
        condition = condition.combine(next, true);
        then_body = body;
    }
    Stmt::If {
        condition,
        then_body,
        else_body,
    }
}

fn same_exit(left: &[Stmt], right: &[Stmt]) -> bool {
    match (left, right) {
        ([Stmt::Break { target: a }], [Stmt::Break { target: b }]) => a == b,
        ([Stmt::Continue { header: a }], [Stmt::Continue { header: b }]) => a == b,
        (
            [
                Stmt::DispatchContinue {
                    region: a,
                    target: x,
                },
            ],
            [
                Stmt::DispatchContinue {
                    region: b,
                    target: y,
                },
            ],
        ) => a == b && x == y,
        ([Stmt::Return(a)], [Stmt::Return(b)])
        | ([Stmt::Throw(a)], [Stmt::Throw(b)])
        | ([Stmt::Jump(a)], [Stmt::Jump(b)]) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    const B0: crate::index::BlockId = crate::index::BlockId::from_index(0);
    const B1: crate::index::BlockId = crate::index::BlockId::from_index(1);
    const B2: crate::index::BlockId = crate::index::BlockId::from_index(2);
    const B4: crate::index::BlockId = crate::index::BlockId::from_index(4);
    const B5: crate::index::BlockId = crate::index::BlockId::from_index(5);
    const B6: crate::index::BlockId = crate::index::BlockId::from_index(6);
    const B10: crate::index::BlockId = crate::index::BlockId::from_index(10);
    const B12: crate::index::BlockId = crate::index::BlockId::from_index(12);
    const L0: crate::index::LocalId = crate::index::LocalId::from_index(0);
    const L1: crate::index::LocalId = crate::index::LocalId::from_index(1);
    const V0: crate::index::ValueId = crate::index::ValueId::from_index(0);
    const V1: crate::index::ValueId = crate::index::ValueId::from_index(1);
    const V5: crate::index::ValueId = crate::index::ValueId::from_index(5);
    use super::*;
    use crate::classfile::JvmType;
    use crate::ir::{BinaryOp, IrBlock, Literal, Terminator, Value, ValueKind};

    fn empty_ir() -> MethodIr {
        MethodIr {
            entry: B0,
            values: vec![].into(),
            blocks: vec![].into(),
            locals: vec![].into(),

            parameters: vec![],
            return_type: JvmType::Void,

            initialization_sites: vec![],
        }
    }

    #[test]
    fn shared_case_exits_require_the_same_switch_continuation() {
        use crate::structure::SwitchCase;
        let arm = |default, target| SwitchCase {
            default,
            keys: if default { vec![] } else { vec![0] },
            body: vec![Stmt::Break { target }],
        };
        let mut cases = [arm(false, 1), arm(true, 1)];
        assert!(matches!(
            common_switch_exit(2, &mut cases),
            Some(Stmt::Break { target: 1 })
        ));
        assert!(
            cases
                .iter()
                .all(|case| matches!(case.body[..], [Stmt::Break { target: 2 }]))
        );

        let mut cases = [arm(false, 1), arm(true, 1)];
        cases[0].body.insert(
            0,
            Stmt::If {
                condition: Predicate::Atom {
                    head: B0,
                    negated: false,
                },
                then_body: vec![Stmt::Break { target: 2 }],
                else_body: vec![],
            },
        );
        assert!(common_switch_exit(2, &mut cases).is_none());

        let mut code = vec![Stmt::Switch {
            region: 2,
            head: B0,
            cases: cases.to_vec(),
        }];
        append(&mut code, vec![Stmt::Break { target: 1 }]);
        let [Stmt::Switch { cases, .. }, Stmt::Break { target: 1 }] = &code[..] else {
            panic!()
        };
        assert!(
            cases
                .iter()
                .all(|case| matches!(case.body.last(), Some(Stmt::Break { target: 2 })))
        );
    }

    fn returning_ir() -> MethodIr {
        let mut ir = empty_ir();
        ir.values = [
            ValueKind::Literal(Literal::Int(17)),
            ValueKind::Parameter {
                slot: 0,
                index: Some(0),
            },
            ValueKind::Binary {
                op: BinaryOp::Add,
                left: V0,
                right: V1,
            },
            ValueKind::Binary {
                op: BinaryOp::Div,
                left: V0,
                right: V1,
            },
            ValueKind::InlineAssign {
                local: L0,
                value: V0,
            },
        ]
        .into_iter()
        .map(|kind| Value {
            local: None,
            kind,
            ty: JvmType::Int,
            pc: 0,
            block: B0,
        })
        .collect();
        ir.values[crate::index::ValueId::from_index(1)].local =
            Some(crate::index::LocalId::from_index(0));
        ir.locals.push(crate::ir::Local {
            name_hint: None,
            name: "result".into(),
            ty: JvmType::Int,
            parameter: Some(0),
            is_this: false,
            needs_default: false,
        });
        ir.blocks.push(IrBlock {
            caught_exception: None,
            pc: 0,
            statements: Vec::new(),
            terminator: Terminator::Return(Some(V0)),
            handlers: Vec::new(),
        });
        ir.blocks.push(IrBlock {
            caught_exception: None,
            pc: 1,
            statements: vec![crate::ir::Statement::Assign {
                local: L0,
                value: crate::ir::ValueUse::Reference(V0),
            }],
            terminator: Terminator::Return(None),
            handlers: Vec::new(),
        });
        ir
    }

    #[test]
    fn return_continuations_bound_expansion_and_reject_effects_or_throwing_operands() {
        let mut ir = returning_ir();
        for (value, eligible, constant) in [
            (0, true, true),
            (1, true, false),
            (2, true, false),
            (3, false, false),
            (4, false, false),
        ] {
            ir.blocks[B0].terminator =
                Terminator::Return(Some(crate::index::ValueId::from_index(value)));
            assert_eq!(ImmediateExit::return_expression(&ir, B0, false), eligible);
            assert_eq!(ImmediateExit::return_expression(&ir, B0, true), constant);
        }
        let mut operand = crate::index::ValueId::from_index(0);
        for _ in 0..5 {
            let value = ir.values.next_id();
            ir.values.push(Value {
                local: None,
                kind: ValueKind::Binary {
                    op: BinaryOp::Add,
                    left: operand,
                    right: operand,
                },
                ty: JvmType::Int,
                pc: 0,
                block: B0,
            });

            operand = value;
        }
        ir.blocks[B0].terminator = Terminator::Return(Some(operand));
        assert!(!ImmediateExit::return_expression(&ir, B0, false));
    }

    #[test]
    fn return_continuations_respect_cleanup_and_shadowed_label_boundaries() {
        let mut ir = returning_ir();
        let original = vec![
            Stmt::TryFinally {
                body: vec![Stmt::Synchronized {
                    monitor: V0,
                    body: vec![Stmt::Break { target: 9 }],
                }],
                cleanup: vec![Stmt::Basic(B1)],
                handler: B2,
            },
            Stmt::Label {
                region: 9,
                body: vec![Stmt::Break { target: 9 }],
            },
        ];
        let mut literal = original.clone();
        redirect_exits(&ir, &mut literal, 9, &ImmediateExit::Return(B0).into());
        assert!(
            super::super::tree::walk(&literal)
                .any(|statement| matches!(statement, Stmt::Return(B0)))
        );
        assert!(
            matches!(&literal[1], Stmt::Label { body, .. } if matches!(body.as_slice(), [Stmt::Break { target: 9 }]))
        );
        ir.blocks[B0].terminator = Terminator::Return(Some(V1));
        let mut dependent = original.clone();
        redirect_exits(&ir, &mut dependent, 9, &ImmediateExit::Return(B0).into());
        assert_eq!(format!("{dependent:?}"), format!("{original:?}"));
        ir.blocks[B1].statements.clear();
        redirect_exits(&ir, &mut dependent, 9, &ImmediateExit::Return(B0).into());
        assert!(
            super::super::tree::walk(&dependent)
                .any(|statement| matches!(statement, Stmt::Return(B0)))
        );
    }

    #[test]
    fn nested_terminal_regions_bind_before_child_recovery() {
        let mut ir = returning_ir();
        ir.values.push(Value {
            local: None,
            kind: ValueKind::Literal(Literal::Int(31)),
            ty: JvmType::Int,
            pc: 2,
            block: B2,
        });

        ir.blocks.push(IrBlock {
            caught_exception: None,
            pc: 2,
            statements: Vec::new(),
            terminator: Terminator::Return(Some(V5)),
            handlers: Vec::new(),
        });
        let body = vec![
            Stmt::Label {
                region: 0,
                body: vec![
                    Stmt::Label {
                        region: 1,
                        body: vec![Stmt::TryFinally {
                            body: vec![
                                Stmt::Label {
                                    region: 2,
                                    body: vec![
                                        Stmt::Label {
                                            region: 3,
                                            body: vec![Stmt::If {
                                                condition: Predicate::Atom {
                                                    head: B0,
                                                    negated: false,
                                                },
                                                then_body: vec![Stmt::Break { target: 3 }],
                                                else_body: vec![Stmt::Break { target: 2 }],
                                            }],
                                        },
                                        Stmt::Break { target: 1 },
                                    ],
                                },
                                Stmt::Break { target: 0 },
                            ],
                            cleanup: vec![Stmt::Basic(B1)],
                            handler: B0,
                        }],
                    },
                    Stmt::Return(B0),
                ],
            },
            Stmt::Return(B2),
        ];
        let body = normalize(&ir, body);
        assert_eq!(
            crate::structure::statistics(&body).labeled_regions,
            0,
            "{body:#?}"
        );
        for expected in [0, 2] {
            assert!(
                super::super::tree::walk(&body).any(
                    |statement| matches!(statement, Stmt::Return(block) if block.index() == expected)
                ),
                "{body:#?}"
            );
        }
    }

    #[test]
    fn normalized_successors_supply_the_previous_regions_continuation() {
        let ir = returning_ir();
        let body = vec![
            Stmt::Label {
                region: 0,
                body: vec![Stmt::Loop {
                    region: 1,
                    header: B0,
                    continuation: None,
                    body: vec![Stmt::If {
                        condition: Predicate::Atom {
                            head: B0,
                            negated: false,
                        },
                        then_body: vec![Stmt::Break { target: 0 }],
                        else_body: vec![Stmt::Break { target: 1 }],
                    }],
                }],
            },
            Stmt::Label {
                region: 2,
                body: vec![Stmt::Break { target: 2 }],
            },
            Stmt::Return(B0),
        ];
        let body = normalize(&ir, body);
        assert_eq!(
            crate::structure::statistics(&body).labeled_regions,
            0,
            "{body:#?}"
        );
    }

    #[test]
    fn deep_forward_regions_do_not_use_recursive_normalization() {
        let mut body = vec![Stmt::Continue { header: B0 }];
        for region in 0..8192 {
            body = vec![Stmt::Label { region, body }];
        }
        assert!(matches!(
            normalize(&empty_ir(), body).as_slice(),
            [Stmt::Continue { header: B0 }]
        ));
    }

    #[test]
    fn deep_bound_forward_regions_resolve_at_the_transfer_once() {
        let ir = returning_ir();
        let mut body = vec![Stmt::Break { target: 8191 }];
        for region in 0..8192 {
            body = vec![Stmt::Label { region, body }];
        }
        body.push(Stmt::Return(B0));
        assert!(matches!(
            normalize(&ir, body).as_slice(),
            [Stmt::Return(B0)]
        ));
    }

    #[test]
    fn result_stores_keep_cleanup_and_enclosing_iteration_ownership() {
        let mut ir = returning_ir();
        ir.locals.push(crate::ir::Local {
            name_hint: None,
            name: "observed".into(),
            ty: JvmType::Int,
            parameter: None,
            is_this: false,
            needs_default: false,
        });
        ir.blocks.push(IrBlock {
            caught_exception: None,
            pc: 2,
            statements: vec![crate::ir::Statement::Assign {
                local: L1,
                value: crate::ir::ValueUse::Reference(V1),
            }],
            terminator: Terminator::Return(None),
            handlers: Vec::new(),
        });
        let continuation =
            Continuation::before(&ir, &Stmt::Basic(B1), Some(ImmediateExit::Break(9).into()))
                .unwrap();
        let mut bindings = Bindings::default();
        let scope = bindings.bind(None, 7, Some(continuation));
        for cleanup in [
            vec![Stmt::Basic(B1)],
            vec![Stmt::Basic(B2)],
            vec![Stmt::Continue { header: B12 }],
            vec![Stmt::Break { target: 11 }],
        ] {
            let statement = Stmt::TryFinally {
                body: Vec::new(),
                cleanup,
                handler: B0,
            };
            let scope = bindings.children(&ir, &statement, scope)[0];
            assert!(matches!(
                bindings.transfer(&ir, 7, scope).as_slice(),
                [Stmt::Break { target: 7 }]
            ));
        }
        let statement = Stmt::TryFinally {
            body: Vec::new(),
            cleanup: Vec::new(),
            handler: B0,
        };
        let inner = bindings.children(&ir, &statement, scope)[0];
        assert!(matches!(
            bindings.transfer(&ir, 7, inner).as_slice(),
            [Stmt::Break { target: 7 }]
        ));
        let statement = Stmt::Synchronized {
            monitor: V0,
            body: Vec::new(),
        };
        let inner = bindings.children(&ir, &statement, scope)[0];
        assert!(matches!(
            bindings.transfer(&ir, 7, inner).as_slice(),
            [Stmt::Break { target: 7 }]
        ));
        let statement = Stmt::Loop {
            region: 3,
            header: B4,
            continuation: None,
            body: Vec::new(),
        };
        let inner = bindings.children(&ir, &statement, scope)[0];
        assert!(matches!(
            bindings.transfer(&ir, 7, inner).as_slice(),
            [Stmt::Basic(B1), Stmt::Break { target: 9 }]
        ));
        assert!(
            Continuation::before(
                &ir,
                &Stmt::Basic(B1),
                Some(ImmediateExit::Continue(B10).into()),
            )
            .is_none()
        );
    }

    #[test]
    fn identical_result_tails_share_a_label_without_crossing_another_cleanup() {
        let mut ir = returning_ir();
        ir.blocks.push(ir.blocks[B1].clone());
        // Independent SSA constants still describe the same physical store.
        let literal = ir.values.push(ir.values[V0].clone());
        ir.blocks[B2].statements = vec![crate::ir::Statement::Assign {
            local: L0,
            value: crate::ir::ValueUse::Reference(literal),
        }];
        let continuation = |block| {
            Continuation::before(
                &ir,
                &Stmt::Basic(block),
                Some(ImmediateExit::Break(10).into()),
            )
            .unwrap()
        };
        let cleanup = Stmt::TryFinally {
            body: Vec::new(),
            cleanup: vec![Stmt::Basic(B1)],
            handler: B0,
        };
        for intervening_cleanup in [false, true] {
            let mut bindings = Bindings::default();
            let mut outer = bindings.bind(None, 9, Some(continuation(B1)));
            if intervening_cleanup {
                outer = bindings.children(&ir, &cleanup, outer)[0];
            }
            let inner = bindings.bind(outer, 8, Some(continuation(B2)));
            let protected = bindings.children(&ir, &cleanup, inner)[0];
            let result = bindings.transfer(&ir, 8, protected);
            assert!(matches!(result.as_slice(), [Stmt::Break { target }]
                if *target == if intervening_cleanup { 8 } else { 9 }));
        }
        let mut bindings = Bindings::default();
        let outer = bindings.bind(None, 9, Some(continuation(B1)));
        let middle = bindings.bind(outer, 8, Some(continuation(B2)));
        let inner = bindings.bind(middle, 7, Some(continuation(B1)));
        // A copied terminal break would bind to this nested owner. Sharing the
        // outer continuation instead exits it before executing the same store.
        let shadowed = bindings.bind(inner, 10, None);
        let protected = bindings.children(&ir, &cleanup, shadowed)[0];
        assert!(matches!(
            bindings.transfer(&ir, 7, protected).as_slice(),
            [Stmt::Break { target: 9 }]
        ));
        let between = bindings.bind(outer, 10, None);
        let inner = bindings.bind(between, 8, Some(continuation(B2)));
        let protected = bindings.children(&ir, &cleanup, inner)[0];
        assert!(matches!(
            bindings.transfer(&ir, 8, protected).as_slice(),
            [Stmt::Break { target: 8 }]
        ));
        ir.values[literal].kind = ValueKind::Literal(Literal::Int(18));
        let mut bindings = Bindings::default();
        let outer = bindings.bind(
            None,
            9,
            Some(
                Continuation::before(&ir, &Stmt::Basic(B1), Some(ImmediateExit::Break(10).into()))
                    .unwrap(),
            ),
        );
        let inner = bindings.bind(
            outer,
            8,
            Some(
                Continuation::before(&ir, &Stmt::Basic(B2), Some(ImmediateExit::Break(10).into()))
                    .unwrap(),
            ),
        );
        let protected = bindings.children(&ir, &cleanup, inner)[0];
        assert!(matches!(
            bindings.transfer(&ir, 8, protected).as_slice(),
            [Stmt::Break { target: 8 }]
        ));
    }

    #[test]
    fn iteration_tail_labels_bind_the_enclosing_header() {
        let ir = empty_ir();
        let tail = Stmt::Label {
            region: 2,
            body: vec![Stmt::Loop {
                region: 3,
                header: B4,
                continuation: None,
                body: vec![Stmt::If {
                    condition: Predicate::Atom {
                        head: B5,
                        negated: false,
                    },
                    then_body: vec![Stmt::Break { target: 2 }],
                    else_body: vec![Stmt::Break { target: 3 }],
                }],
            }],
        };
        let body = normalize(
            &ir,
            vec![Stmt::Loop {
                region: 0,
                header: B1,
                continuation: Some(B6),
                body: vec![tail],
            }],
        );
        assert_eq!(crate::structure::statistics(&body).labeled_regions, 0);
        let Stmt::Loop {
            body,
            continuation: Some(B6),
            ..
        } = &body[0]
        else {
            panic!("{body:#?}")
        };
        let Stmt::Loop {
            body, header: B4, ..
        } = &body[0]
        else {
            panic!("{body:#?}")
        };
        assert!(
            matches!(body.last(), Some(Stmt::Break { target: 3 })),
            "{body:#?}"
        );
        assert!(matches!(
            &body[0], Stmt::If { then_body, .. }
                if matches!(then_body.as_slice(), [Stmt::Continue { header: B1 }])
        ));
    }
}
