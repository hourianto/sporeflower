//! Final source scopes own declarations. Binding freezes the eligible locals
//! and required entry values before normalization; this solver reads only the
//! completed bound tree after choices, substitutions and loops have settled.
use super::source::{
    bound::{AssignmentValue, Binding, Body, LoopHeader, Simple, Statement},
    evaluation,
};
use crate::{index::IdVec, ir::LocalId, java::syntax::Expr};

pub(in crate::java) type Declarations = IdVec<LocalId, Option<Declaration>>;
pub(in crate::java) struct Declaration {
    pub binding: Binding,
    pub initialize: bool,
    /// Entry values must not be reinitialized on each loop iteration.
    pub entry: bool,
}

pub(super) fn place(body: &mut Body, inputs: Declarations, simplify: bool) {
    // The bound invocation can read or update parameters. Java 1.3 starts the
    // scope for new constructor locals immediately after that first statement.
    let entry = usize::from(matches!(
        body.first(),
        Some(Statement::Simple(Simple::Delegation(_)))
    ));
    let mut scan = Scan {
        uses: vec![None; inputs.len()].into(),
        scopes: vec![Scope {
            parent: 0,
            parent_statement: 0,
            statement: 0,
            insertable: true,
        }],
    };
    walk(body, 0, &mut scan);
    let mut declarations: Vec<Vec<(usize, Declaration)>> =
        (0..scan.scopes.len()).map(|_| Vec::new()).collect();
    let mut assignments: IdVec<LocalId, bool> = vec![false; inputs.len()].into();
    for (local, declaration) in inputs.into_iter_enumerated() {
        let (Some(declaration), Some(facts)) = (declaration, &scan.uses[local]) else {
            continue;
        };
        if declaration.entry {
            declarations[0].push((entry, declaration));
            continue;
        }
        // An initial assignment can declare the local when its scope encloses
        // every occurrence, including reads in nested blocks.
        let (mut first_scope, mut statement) = facts.first_occurrence;
        let mut scope = facts.common_scope;
        if facts.starts_with_assignment && first_scope == scope {
            assignments[local] = true;
            continue;
        }
        while !scan.scopes[scope].insertable {
            scope = scan.scopes[scope].parent;
        }
        while first_scope != scope {
            statement = scan.scopes[first_scope].parent_statement;
            first_scope = scan.scopes[first_scope].parent;
        }
        declarations[scope].push((statement, declaration));
    }
    let mut apply = Apply {
        uses: scan.uses,
        simplify,
        assignments,
        declarations,
        scope: 1,
    };
    walk(body, 0, &mut apply);
}

#[derive(Clone)]
struct LocalUse {
    reads_bits: bool,
    starts_with_assignment: bool,
    first_occurrence: (usize, usize),
    common_scope: usize,
}
struct Scope {
    parent: usize,
    parent_statement: usize,
    statement: usize,
    insertable: bool,
}
struct Scan {
    uses: IdVec<LocalId, Option<LocalUse>>,
    scopes: Vec<Scope>,
}

impl Scan {
    fn local(&mut self, local: LocalId, scope: usize, assignment: bool, reads_bits: bool) {
        let facts = self.uses[local].get_or_insert_with(|| LocalUse {
            reads_bits: false,
            starts_with_assignment: assignment,
            first_occurrence: (scope, self.scopes[scope].statement),
            common_scope: scope,
        });
        facts.reads_bits |= reads_bits;
        let mut left = facts.common_scope;
        let mut right = scope;
        while left != right {
            if left > right {
                left = self.scopes[left].parent;
            } else {
                right = self.scopes[right].parent;
            }
        }
        facts.common_scope = left;
    }
}

trait Visitor {
    fn enter(&mut self, parent: usize, insertable: bool) -> usize;
    fn statement(&mut self, _index: usize, _scope: usize) {}
    fn simple(&mut self, _value: &mut Simple, _scope: usize) {}
    fn expression(&mut self, _value: &mut Expr, _scope: usize, _test: bool) {}
    fn finish(&mut self, _body: &mut Body, _scope: usize) {}
}
impl Visitor for Scan {
    fn enter(&mut self, parent: usize, insertable: bool) -> usize {
        let scope = self.scopes.len();
        self.scopes.push(Scope {
            parent,
            parent_statement: self.scopes[parent].statement,
            statement: 0,
            insertable,
        });
        scope
    }
    fn statement(&mut self, index: usize, scope: usize) {
        self.scopes[scope].statement = index;
    }
    fn simple(&mut self, value: &mut Simple, scope: usize) {
        if let Simple::Assign {
            binding,
            value: AssignmentValue::Value(value),
            ..
        } = value
        {
            // The initializer runs before the new binding takes its value.
            self.expression(value, scope, false);
            self.local(binding.local, scope, true, false);
        } else {
            evaluation::simple_accesses(value, |local, bits| self.local(local, scope, false, bits));
        }
    }
    fn expression(&mut self, value: &mut Expr, scope: usize, test: bool) {
        evaluation::expression_accesses(value, test, |local, bits| {
            self.local(local, scope, false, bits)
        });
    }
}
struct Apply {
    uses: IdVec<LocalId, Option<LocalUse>>,
    simplify: bool,
    assignments: IdVec<LocalId, bool>,
    declarations: Vec<Vec<(usize, Declaration)>>,
    scope: usize,
}
impl Visitor for Apply {
    fn enter(&mut self, _parent: usize, _insertable: bool) -> usize {
        let scope = self.scope;
        self.scope += 1;
        scope
    }
    fn simple(&mut self, value: &mut Simple, _scope: usize) {
        if let Simple::Assign {
            binding,
            value: AssignmentValue::Value(value),
            declaration,
        } = value
        {
            // The final source tree can use a raw copy when every read tests
            // zero/nonzero. Value escapes and compound updates keep the projection.
            if self.simplify
                && binding.ty == crate::classfile::JvmType::Boolean
                && self.uses[binding.local]
                    .as_ref()
                    .is_some_and(|usage| !usage.reads_bits)
            {
                super::source::normalize_test(value);
            }
            *declaration = std::mem::take(&mut self.assignments[binding.local]);
        }
    }
    fn finish(&mut self, body: &mut Body, scope: usize) {
        let mut declarations = std::mem::take(&mut self.declarations[scope]);
        if declarations.is_empty() {
            return;
        }
        // Positions refer to the completed tree scanned above. Stable ordering
        // keeps declarations at one site in their existing local order.
        declarations.sort_by_key(|(statement, _)| *statement);
        let statements = std::mem::take(body);
        body.reserve(statements.len() + declarations.len());
        let mut declarations = declarations.into_iter().peekable();
        for (index, mut statement) in statements.into_iter().enumerate() {
            let mut inputs = None;
            while declarations.peek().is_some_and(|(at, _)| *at == index) {
                let (_, declaration) = declarations.next().unwrap();
                // A default satisfies Java's definite-assignment rule while
                // keeping the actual write at its original exception boundary.
                let handler_reads =
                    inputs.get_or_insert_with(|| super::source::handler_inputs(&mut statement));
                let initialize = declaration.initialize || handler_reads(declaration.binding.local);
                body.push(Statement::Simple(Simple::Declare {
                    binding: declaration.binding,
                    initialize,
                }));
            }
            body.push(statement);
        }
        debug_assert!(declarations.next().is_none());
    }
}

fn nested(body: &mut Body, parent: usize, visitor: &mut impl Visitor) {
    let scope = visitor.enter(parent, true);
    walk(body, scope, visitor);
}
fn walk(body: &mut Body, scope: usize, visitor: &mut impl Visitor) {
    for (index, statement) in body.iter_mut().enumerate() {
        visitor.statement(index, scope);
        match statement {
            Statement::Simple(value) => visitor.simple(value, scope),
            Statement::Return(Some(value)) => {
                visitor.expression(value, scope, false);
            }
            Statement::Throw(value) => visitor.expression(&mut value.value, scope, false),
            Statement::If { condition, .. } => visitor.expression(condition, scope, true),
            Statement::Loop { header, body, .. } => {
                match header {
                    LoopHeader::For {
                        initializer,
                        condition,
                        update,
                    } => {
                        let inner = visitor.enter(scope, false);
                        if let Some(initializer) = initializer {
                            visitor.simple(initializer, inner);
                        }
                        visitor.expression(condition, inner, true);
                        nested(body, inner, visitor);
                        visitor.simple(update, inner);
                    }
                    LoopHeader::While(condition) => {
                        visitor.expression(condition, scope, true);
                        nested(body, scope, visitor);
                    }
                    LoopHeader::DoWhile(condition) => {
                        nested(body, scope, visitor);
                        visitor.expression(condition, scope, true);
                    }
                }
                continue;
            }
            Statement::Switch { value, .. } => visitor.expression(&mut value.value, scope, false),
            Statement::Synchronized { monitor, .. } => visitor.expression(monitor, scope, false),
            _ => (),
        }
        evaluation::children(statement, |body| nested(body, scope, visitor));
    }
    visitor.finish(body, scope);
}

#[cfg(test)]
#[path = "../../tests/unit/source_locals.rs"]
mod tests;
