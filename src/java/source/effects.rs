//! Java's checked-catch and method-boundary rules apply to surviving bound
//! operations. Nonthrowing prefixes and independent nested guards can narrow a
//! protected source scope without changing which handlers observe failures.
use super::bound::{Body, Statement, Throw};
use crate::{
    java::{exceptions::Thrown, syntax::Expr},
    program::Program,
};

/// Narrow scopes before placing declarations. A label's straight-line prefix
/// cannot exit the label. A protected prefix can leave its try only when the
/// surrounding handlers cannot observe a failure there.
pub(super) fn narrow(program: &Program<'_>, body: &mut Body) {
    let mut result = Vec::with_capacity(body.len());
    for mut statement in std::mem::take(body) {
        super::evaluation::children(&mut statement, |body| narrow(program, body));
        if let Statement::If { condition, yes, no } = &mut statement
            && yes.is_empty()
            && no.is_empty()
            && super::evaluation::effects(condition).discardable()
        {
            continue;
        } else if let Statement::Switch { label, cases, .. } = &mut statement {
            super::switches::finish(label, cases);
        } else if let Statement::Block {
            label: Some(_),
            body,
        } = &mut statement
        {
            let prefix = body
                .iter()
                .take_while(|stmt| matches!(stmt, Statement::Simple(_)))
                .count();
            result.extend(body.drain(..prefix));
            if body.is_empty() {
                continue;
            }
        } else if let Statement::Try {
            body: protected,
            catches,
            cleanup: None,
        } = &mut statement
        {
            let mut prefix = 0;
            for statement in protected.iter_mut() {
                let safe = if let Statement::Try {
                    catches: guards,
                    cleanup: None,
                    ..
                } = statement
                {
                    catches.iter().all(|catch| {
                        guards
                            .iter()
                            .any(|guard| program.is_subtype(&catch.catch_type, &guard.catch_type))
                    }) && guards.iter_mut().all(|guard| {
                        let mut effects = super::evaluation::Effects::default();
                        super::evaluation::walk_body(&mut guard.body, &mut effects);
                        !effects.throws
                    })
                } else {
                    let mut effects = super::evaluation::Effects::default();
                    super::evaluation::walk_body(std::slice::from_mut(statement), &mut effects);
                    !effects.throws
                };
                if !safe {
                    break;
                }
                prefix += 1;
            }
            result.extend(protected.drain(..prefix));
            if prefix != 0 && protected.is_empty() {
                continue;
            }
        }
        result.push(statement);
    }
    *body = result;
}

pub(super) fn finalize(program: &Program<'_>, body: &mut Body) -> Thrown {
    let mut result = Thrown::default();
    for statement in body {
        super::evaluation::visit_immediate_expressions(statement, |expression| {
            if let Some(details) = &expression.facts.details {
                result.extend(details.throws.clone());
            }
        });
        match statement {
            Statement::Throw(value) => result.extend(value.effects.clone()),
            Statement::Try {
                body,
                catches,
                cleanup,
            } => {
                let mut protected = finalize(program, body);
                let mut witnesses = Vec::new();
                for catch in catches.iter_mut() {
                    if !protected.source_caught_by(program, Some(&catch.catch_type)) {
                        witnesses.push(Statement::If {
                            condition: Expr::boolean(false),
                            yes: vec![Statement::Throw(Throw {
                                value: Expr::cast(&catch.ty, Expr::null()),
                                // Unreachable and handled by this catch; this
                                // source-checker witness has no escaping effect.
                                effects: Thrown::default(),
                            })],
                            no: Vec::new(),
                        });
                    }
                    result.extend(finalize(program, &mut catch.body));
                }
                // Preserve the already-owned catch without reviving an operation
                // removed by source facts, loop presentation or completion.
                body.splice(..0, witnesses);
                for catch in catches {
                    protected.remove_caught(program, Some(&catch.catch_type));
                }
                result.extend(protected);
                if let Some(cleanup) = cleanup {
                    result.extend(finalize(program, cleanup));
                }
            }
            _ => super::evaluation::children(statement, |body| {
                result.extend(finalize(program, body));
            }),
        }
    }
    result
}
