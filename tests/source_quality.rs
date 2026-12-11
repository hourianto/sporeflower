//! Protect readable Java constructs with focused source contracts and shared
//! runtime round trips. Only already-good output belongs in this suite.

mod aoe;
mod boolean_choices;
mod branch_facts;
mod checked_effects;
mod choices;
mod cleanup;
mod cleanup_ownership;
mod compound_targets;
mod control_flow;
mod expressions;
mod local_updates;
mod recovery;
mod scopes;
mod search;
mod shared_tails;
mod single_iteration;
mod static_initializers;
mod storage_expressions;
mod support;
