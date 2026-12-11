//! Final is a source property as well as a classfile flag. Check the selected
//! Java control flow, including dispatch backedges, before emitting declarations.
//! Relaxing a modifier never moves or suppresses an original field publication.
use super::{
    Body, LoopHeader, Statement,
    bound::Simple,
    evaluation::{self, Effects, Evaluation, visit_simples},
};
use crate::{
    java::{
        expr::ExprPlanner,
        syntax::{Expr, Expression, InitializerAccess},
    },
    program::MemberId,
};
use std::collections::{BTreeMap, BTreeSet};

const UNASSIGNED: u8 = 1;
const ASSIGNED: u8 = 2;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Exit {
    Return,
    Throw,
    Break(Option<String>),
    Continue(Option<String>),
}

#[derive(Default)]
struct Flow {
    normal: u8,
    abrupt: BTreeMap<Exit, u8>,
}

impl Flow {
    fn entry(normal: u8) -> Self {
        Self {
            normal,
            ..Self::default()
        }
    }

    fn merge(&mut self, other: Self) {
        self.normal |= other.normal;
        for (exit, state) in other.abrupt {
            *self.abrupt.entry(exit).or_default() |= state;
        }
    }

    fn take(&mut self, exit: Exit) -> u8 {
        self.abrupt.remove(&exit).unwrap_or(0)
    }
}

/// Legacy javac can reject a blank final written in two sibling catches
/// when one breaks past the normal store. Let that path supply the result
/// of the try instead. The throwing path still publishes before rethrowing.
pub(super) fn share_publications(binder: &super::bind::Binder<'_, '_, '_>, body: &mut Body) {
    let mut uses = Effects::default();
    evaluation::walk_body(body, &mut uses);
    share_in_body(binder, body, &uses);
}

fn share_in_body(binder: &super::bind::Binder<'_, '_, '_>, body: &mut Body, uses: &Effects) {
    for index in (0..body.len()).rev() {
        evaluation::children(&mut body[index], |child| share_in_body(binder, child, uses));
        let Statement::Block {
            label: label @ Some(_),
            body: nested,
        } = &mut body[index]
        else {
            continue;
        };
        let [
            ..,
            Statement::Try {
                catches,
                cleanup: None,
                ..
            },
            Statement::Simple(store),
        ] = nested.as_mut_slice()
        else {
            continue;
        };
        let Some((field, [target, result])) = publication(store) else {
            continue;
        };
        let Expression::Local { id, ty, .. } = &result.kind else {
            continue;
        };
        // A second use could observe the new value through a later exit or
        // an outer handler. A different type could add an assignment conversion.
        if uses.reads.get(id) != Some(&1) || target.source_type() != Some(ty) {
            continue;
        }
        let mut changed = false;
        for catch in catches {
            if let [.., Statement::Simple(other), Statement::Break(exit)] =
                catch.body.as_mut_slice()
                && exit == label
                && let Some((other_field, [receiver, value])) = publication(other)
                && other_field == field
                && receiver == target
            {
                *other = binder.assignment(*id, value.clone(), false);
                catch.body.pop();
                changed = true;
            }
        }
        if changed && !super::completion::transfers_to(nested, label, false, false) {
            let contents = std::mem::take(nested);
            body.splice(index..=index, contents);
        }
    }
}

fn publication(simple: &Simple) -> Option<(MemberId, &[Expr; 2])> {
    let Simple::Expression(value) = simple else {
        return None;
    };
    let InitializerAccess::Publication(field, true) =
        value.facts.details.as_ref()?.initializer_access?
    else {
        return None;
    };
    Some((field, value.plain_assignment()?))
}

pub(super) fn check(
    expr: &ExprPlanner<'_, '_>,
    body: &mut Body,
    delegates: bool,
    initializes_fields: bool,
) {
    let program = expr.cx.program;
    let owner = expr.cx.types.owner;
    if program.class(owner).access_flags & crate::classfile::INTERFACE != 0 {
        // Interface publications are reconstructed as declaration initializers.
        return;
    }
    let mut fields = BTreeSet::new();
    visit_simples(body, &mut |simple| {
        if let Some((field, _)) = written(expr, simple) {
            fields.insert(field);
        }
    });
    let mut reads = BTreeSet::new();
    if !fields.is_empty()
        && expr
            .member
            .is_some_and(|id| program.method(id).name == "<init>")
    {
        evaluation::visit_expressions(body, |value| reads.extend(constructor_read(value)));
    }
    for field in fields {
        if !expr.cx.retains_final(field) {
            continue;
        }
        let declaration = program.field(field);
        let is_static = declaration.access_flags & crate::classfile::STATIC != 0;
        let initializer = if is_static { "<clinit>" } else { "<init>" };
        let legal_context = initializes_fields
            && expr.member.is_some_and(|member| {
                member.class == field.class && program.method(member).name == initializer
            });
        let initialized =
            is_static && declaration.constant_value.is_some() || !is_static && delegates;
        let mut check = Check {
            expr,
            field,
            invalid: !legal_context,
            read: reads.contains(&field),
        };
        let flow = check.body(body, if initialized { ASSIGNED } else { UNASSIGNED });
        let exits = flow.normal | flow.abrupt.get(&Exit::Return).copied().unwrap_or(0);
        if check.invalid || exits & UNASSIGNED != 0 {
            expr.cx.relax_final(field);
        }
    }
}

fn written(expr: &ExprPlanner<'_, '_>, simple: &Simple) -> Option<(MemberId, bool)> {
    let Simple::Expression(value) = simple else {
        return None;
    };
    let InitializerAccess::Publication(member, own_receiver) =
        value.facts.details.as_ref()?.initializer_access?
    else {
        return None;
    };
    (member.class == expr.cx.types.owner).then_some((member, own_receiver))
}

struct Check<'a, 'b, 'c> {
    expr: &'c ExprPlanner<'a, 'b>,
    field: MemberId,
    invalid: bool,
    read: bool,
}

fn constructor_read(value: &Expr) -> Option<MemberId> {
    match value.facts.details.as_ref()?.initializer_access? {
        InitializerAccess::ConstructorRead(field) => Some(field),
        InitializerAccess::Publication(..) => None,
    }
}

impl Evaluation for Check<'_, '_, '_> {
    fn finish(&mut self, value: &mut Expr) {
        self.invalid |= constructor_read(value) == Some(self.field);
    }
}

impl Check<'_, '_, '_> {
    fn check_reads(&self, state: u8) -> bool {
        self.read && !self.invalid && state & UNASSIGNED != 0
    }

    fn simple(&mut self, simple: &mut Simple, state: u8) -> u8 {
        if self.check_reads(state) {
            evaluation::simple(simple, self);
        }
        let Some((field, receiver)) = written(self.expr, simple) else {
            return state;
        };
        if field != self.field || state == 0 {
            return state;
        }
        if state & ASSIGNED != 0 || !receiver {
            self.invalid = true;
        }
        ASSIGNED
    }

    fn body(&mut self, body: &mut Body, state: u8) -> Flow {
        let mut flow = Flow::entry(state);
        for statement in body {
            let next = self.statement(statement, flow.normal);
            flow.normal = 0;
            flow.merge(next);
        }
        flow
    }

    fn statement(&mut self, statement: &mut Statement, state: u8) -> Flow {
        let mut flow = Flow::default();
        if self.check_reads(state) && !matches!(statement, Statement::Simple(_)) {
            evaluation::immediate(statement, self);
        }
        match statement {
            Statement::Simple(simple) => flow.normal = self.simple(simple, state),
            Statement::Return(_) => {
                flow.abrupt.insert(Exit::Return, state);
            }
            Statement::Throw(_) => {
                flow.abrupt.insert(Exit::Throw, state);
            }
            Statement::Break(label) => {
                flow.abrupt.insert(Exit::Break(label.clone()), state);
            }
            Statement::Continue(label) => {
                flow.abrupt.insert(Exit::Continue(label.clone()), state);
            }
            Statement::If { yes, no, .. } => {
                flow = self.body(yes, state);
                flow.merge(self.body(no, state));
            }
            Statement::Block { label, body } => {
                flow = self.body(body, state);
                if label.is_some() {
                    flow.normal |= flow.take(Exit::Break(label.clone()));
                }
            }
            Statement::Synchronized { body, .. } => flow = self.body(body, state),
            Statement::Switch { label, cases, .. } => {
                if !cases.iter().any(|case| case.default) {
                    flow.normal = state;
                }
                let mut fallthrough = 0;
                for case in cases {
                    let mut branch = self.body(&mut case.body, state | fallthrough);
                    fallthrough = branch.normal;
                    branch.normal = 0;
                    flow.merge(branch);
                }
                flow.normal |= fallthrough | flow.take(Exit::Break(None));
                if label.is_some() {
                    flow.normal |= flow.take(Exit::Break(label.clone()));
                }
            }
            Statement::Loop {
                label,
                header,
                body,
            } => {
                let do_while = matches!(header, LoopHeader::DoWhile(_));
                let (condition, initial) = match header {
                    LoopHeader::For {
                        initializer,
                        condition,
                        ..
                    } => (
                        condition,
                        initializer
                            .as_mut()
                            .map_or(state, |simple| self.simple(simple, state)),
                    ),
                    LoopHeader::While(condition) | LoopHeader::DoWhile(condition) => {
                        (condition, state)
                    }
                };
                if !do_while && self.check_reads(initial) {
                    evaluation::visit_expression(condition, |value| self.finish(value));
                }
                let constant = condition.boolean_constant();
                let repeats = constant != Some(false);
                let mut entry = initial;
                loop {
                    let mut iteration = self.body(body, entry);
                    let mut back = iteration.normal | iteration.take(Exit::Continue(None));
                    if label.is_some() {
                        back |= iteration.take(Exit::Continue(label.clone()));
                    }
                    if let LoopHeader::DoWhile(condition) = header
                        && self.check_reads(back)
                    {
                        evaluation::visit_expression(condition, |value| self.finish(value));
                    }
                    if let LoopHeader::For { update, .. } = header {
                        back = self.simple(update, back);
                    }
                    let exit = iteration.take(Exit::Break(None))
                        | if label.is_some() {
                            iteration.take(Exit::Break(label.clone()))
                        } else {
                            0
                        };
                    iteration.normal = exit;
                    if constant != Some(true) {
                        iteration.normal |= back;
                        if !do_while {
                            iteration.normal |= initial;
                        }
                    }
                    flow.merge(iteration);
                    let next = entry | if repeats { back } else { 0 };
                    if next == entry {
                        break;
                    }
                    entry = next;
                }
            }
            Statement::Try {
                body,
                catches,
                cleanup,
            } => {
                flow = self.body(body, state);
                // Java requires DU before every possible protected assignment
                // for a catch/finally assignment, even for precise JVM handlers.
                let mut exceptional = state;
                visit_simples(body, &mut |simple| {
                    if written(self.expr, simple).is_some_and(|(field, _)| field == self.field) {
                        exceptional |= ASSIGNED;
                    }
                });
                for catch in catches {
                    flow.merge(self.body(&mut catch.body, exceptional));
                }
                if let Some(cleanup) = cleanup {
                    let incoming = std::mem::take(&mut flow);
                    flow = self.body(cleanup, incoming.normal);
                    for (exit, state) in incoming.abrupt {
                        let mut cleaned = self.body(cleanup, state);
                        *cleaned.abrupt.entry(exit).or_default() |= cleaned.normal;
                        cleaned.normal = 0;
                        flow.merge(cleaned);
                    }
                    // An implicit exception can also run the cleanup.
                    let _ = self.body(cleanup, exceptional);
                }
            }
        }
        flow
    }
}
