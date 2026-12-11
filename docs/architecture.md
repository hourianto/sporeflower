# Architecture

Sporeflower turns legacy JVM bytecode into Java source and can also rename the
original class files. Both outputs use original JVM class/member identities for
analysis and one `NamePlan` for output names. Java source recovery and native JAR
rewriting then follow different paths.

This guide follows those paths and explains the boundaries that matter when
changing them. Command usage is in the [README](../README.md); mapping syntax is in
[Mappings](mappings.md), and external declarations are described in
[API declarations](../api/README.md).

## Preparing a program

`src/main.rs` dispatches commands; `src/project.rs` handles project workflows.
The decompilation pipeline in `src/decompile.rs` loads application classes,
classpaths, API declarations and mappings, constructs a `Program`, resolves the
mappings, and allocates names. Reciprocal `InnerClasses` records identify
enclosing classes before name allocation. The source-unit planner and JAR
remapper use that relation when an owner changes names. Names are fixed before
class workers start.
`Program::prepare_source` computes initialization and checked-exception facts
before naming. Both merge per-method results in declaration order. Native
preparation uses the caller's Rayon pool. Browser sessions and lazy queries use
serial scans. Bundled declarations carry platform implementation facts, and an
explicit classpath replacement supersedes those facts along with the declaration.
Both output modes share the original final-field writes and constant reads.
The CLI then emits classes in parallel. Methods within a class share
imports and support members and are processed in order.

`Input` owns the parsed application classes. `Program` borrows these and the
library declarations, and owns hierarchy indexes and cached analysis facts.
Declarations keep their original names throughout this lifetime. The caches need
no invalidation while those declarations remain immutable; method working graphs
are created separately for each analysis or source-lowering request.

For in-memory callers, `src/session.rs` provides the same preparation boundary.
A `Session` accepts class bytes, a manifest and mappings, then `prepare` builds the
program, resolved mappings and names for repeated class requests. Changing an
input invalidates that prepared state. Repeating `prepare` with unchanged options
reuses it; failed preparation retains parsed classes so the caller can correct
its inputs and retry. `wasm/src/lib.rs` exposes this path to browser hosts.

## From a method to Java

The main entry is `java::decompile_class`; its method path crosses these boundaries:

| Stage | Input and work | Result / code entry |
|---|---|---|
| Decode and build control flow | Decode the method's `Code` attribute, normalize legacy JSR subroutines, and retain ordered exception handlers. | `cfg::PreparedCode`: instructions, control-flow graph and original bytecode locations. See `src/cfg/prepared.rs`. |
| Lift and schedule | Simulate JVM frames, join values and recover expressions using program facts and selected initialization triggers. Choose local storage while preserving operation order and exception state. | `ir::MethodIr`: values, blocks and locals. See `src/ir/mod.rs` and `src/ir/schedule.rs`. |
| Prepare Java target operations | Preserve linkage failures that Java cannot express directly. | A Java-target graph. See `src/java/prepare.rs`. |
| Freeze statement locations | Split nonthrowing prefixes from protected blocks so Java can see assignments before their `try` scopes. | Immutable `structure::PreparedIr`. See `src/structure/prepare.rs`. |
| Recover control flow | Prove cleanup/monitor regions and express branches, loops, switches and handlers as a tree. Select a fallback representation when ordinary regions do not fit. | `structure::StructuredMethod`, referring to the prepared graph. See `src/structure/mod.rs`. |
| Lower to source | Bind expressions while lowering control flow; resolve conversions, overloads and qualification, and record intrinsic checked effects. | One bound source tree and declaration requirements. See `src/java/source/lower.rs`, `src/java/source/bind.rs` and `src/java/expr.rs`. |
| Simplify source | Settle choices and loops, substitute single-write/single-read bindings and normalize expressions using ordered evaluation effects. | The same tree, independent of scheduled IR. See `src/java/source/simplify.rs`. |
| Finalize Java scopes | Place declarations and initializers, then settle checked catches and method effects from surviving operations. | Source with final scopes and checked effects. See `src/java/source_locals.rs` and `src/java/source/effects.rs`. |
| Write text | Render bound statements and expressions directly through `CodeWriter`. | Java method text. See `src/java/source/bound.rs`, `src/java/syntax.rs` and `src/java/body.rs`. |

Constructor and interface initialization lowering may extract additional method
graphs. Each extracted graph needs its own `PreparedIr` and source plan.
`ir::fragments` handles rebinding values, locals and blocks;
`java::constructors` and `java::interfaces` own the respective Java
representations. Interface helpers select ordinary IR blocks and use the shared
fragment copier. Scheduled liveness determines which local values cross a helper
boundary. Interface extraction advances from one field publication to the next,
preserving callbacks that observe partial initialization.
Constructor, array and ordinary operands share scheduled first-use capture
recovery. It folds bindings only in their original evaluation order; optional
choice arms, intervening effects and handler-visible writes keep explicit storage.

For a direct `this(...)` or `super(...)`, the constructor planner supplies the
scheduled invocation and any instructions it must cross. The body binder uses
the method's own parameter names, conversions and overloads to build the first
Java statement. Declaration placement and checked-effect collection see the call.
Delaying a store to the receiver requires a separate proof over the original
constructor chain. Both output modes reuse that proof.

### Values, storage and locations

`ValueId`, `LocalId` and `BlockId` identify different things: a computed value,
mutable storage, and a control-flow block. A JVM `dup` creates another reference
to the same value. It does not authorize evaluating the value's producer twice.
Scheduled assignments record this distinction in `ValueUse`: `Definition`
evaluates a producer, while `Reference` reads assigned storage when present.
Transforms and helper extraction must preserve it.

Lifting first produces a mutable `RawIr`. Its edit methods keep statement origins
aligned when statements are emitted, removed or split. Scheduling introduces
storage boundaries and copies, and reconciles storage types and lifetimes.
Before allocation, a redundant move must be redundant on every scheduled path.
Once bindings are fixed, cleanup matching and store elimination can also use
facts established by a branch or by successful monitor acquisition.
Coalescing keeps a loop counter separate from a literal-default result in a
different JVM slot, preserving bounded search loops after storage is simplified.
Sibling exception snapshots and updates written back to their input slot
use the same interference proof as direct copies. When a calculation must
stay before a later effect, the scheduler can save the completed arithmetic
in a local instead of saving each field read separately.
An explicit literal store carried across blocks or into an exception snapshot
keeps its original binding when the incoming values agree on the phi type.
Coalescing can then preserve the initializer at its original store.
Before coalescing, local-update recovery uses original slot writes, ordered
evaluation and liveness to distinguish the old result of `i++` from its new
stored value. The source tree only chooses the spelling of the proved update.
`SourcePasses` selects optional branch folding and binding simplification for
both IR recovery and Java lowering. Inspection retains stores, discarded reads
and control decisions. Stack-only recovery can still form an array initializer
or a conditional expression without hiding a stored binding.
`ir::execution` owns ordered scheduled evaluation; local effects and semantic
occurrences are folds over it. `ir::scheduled` provides dependency walks instead
of execution traces. Scheduled liveness and raw JVM slot liveness answer different
questions.

Statement positions can change during graph rewrites. Only `PreparedIr` freezes
the positions used by structured statements, cleanup proofs and source plans.
If a later lowering changes the graph, build a new prepared graph and its plans.
Bytecode positions are a separate coordinate system: JSR normalization can clone
instructions, and `PreparedCode::original_pc` maps them back to input offsets.
Do not carry a scheduled statement position into a fresh lift of the method.

### Effects and exceptions

Scheduling must preserve calls, observable reads, writes and exceptions, including
the value of a local saved before an update. An exception edge observes the state
at its throwing instruction, with earlier writes committed and later writes
absent. Expression movement must also preserve class initialization: Java lowering
supplies explicit trigger sites when moving an allocation or inlining a constant
field read would move the original active use. For external constructors, a
first-argument helper can keep straight-line effects after `NEW`. Other shapes
resolve and initialize the class at the original boundary and report that a
runtime replacement with an abstract class can delay `InstantiationError`.
Discovery and native analysis do not insert those source triggers.

Exception handling has three views, with different consumers:

- `IrBlock::handlers` retains ordered lexical protection, including shadowed
  entries that can establish an enclosing scope. JSR expansion sees the original
  exception-table rows. The prepared graph identifies each catch by target and
  type, so splitting a range with the same ordered catches adds no block boundary.
- `cfg::dispatch` projects executable edges using first-matching-handler rules.
  Dataflow uses this view.
- Java catch eligibility depends on the final protected body and its checked
  effects. Source planning applies this without discarding the original handlers
  needed by cleanup proofs.

The exception region builder can span a gap in a protected range when normal
flow places it in the try and its operations keep their first matching handlers.
Actual protected effects establish the scope, including on separate switch arms.
For an empty catch that rejoins a loop, throwing operations on paths back to
the loop header establish its enclosing scope. This keeps the scope stable
when the exception table includes or omits a harmless jump at the header.
Recovery and Java predicate lowering query the same `MethodEffects` for a
scheduled operation's receiver, field initialization and type resolution.

Bound calls and allocations carry their intrinsic checked effects; explicit
throws carry theirs separately from the operand. Final source effect collection
runs after simplification, so deleting an operation cannot leave stale catch
eligibility. It uses the program's type hierarchy without rereading method IR.
Before declaration placement, nonthrowing prefixes can leave a try without
finally. An independently guarded nested try can also leave when its catches
cover the outer catches and its handlers cannot throw. This exposes completed
assignments to Java's definite-assignment rules without introducing default values.
Checked-exception analysis projects reference origins and reflective class values
from the lifter's original SSA graph. Reference queries solve the relevant
backward slice, including cyclic joins; reflective names use direct leaf queries.
The bytecode lifter owns stack operations,
local joins and exception-edge state for both source recovery and exception analysis.

`finally` and `synchronized` require proofs of cleanup and ownership. Equivalent
cleanup must cover every outward path before it becomes `finally`. Monitor
recovery must account for acquisitions and releases; it cannot invent a release
to make malformed bytecode look lexical. Cleanup comparison pairs operations
along each path. A shared tail in one copy can match separate identical tails
in another. It compares guards directly when present, and can project a missing
guard when its input stays stable. Operand and local identities are rebound
within the match, and literal comparisons retain exact floating-point bits.
Cleanup ownership settles before final
source continuations are projected. A cleanup witness still used by other
protected paths remains in the graph with its rethrow. A complete scope may own
failure-only cleanup whose normal exits are proved no-ops. Partial recovery needs
physical normal cleanup copies; a shared continuation alone stays after its
catch. A partial scope inside an existing try must consolidate multiple copies.
See `src/structure/finally/`,
`src/structure/synchronized.rs` and `src/structure/installation.rs`.

### Java planning and generated helpers

Java type rules depend on the expression that will actually be emitted. Binding
therefore owns conversions and overload selection, including conditional
expressions and narrow storage. `ir::boolean_slots` follows integer payloads through Boolean
fields, individual arguments, virtual implementations and returns. Boolean
arrays share a slot because references may alias. Local SSA tracks which
operands can produce values outside 0/1. Only readers of a newly affected
slot need a second scan. Failed lifts conservatively expose the destinations
identified in the bytecode. An explicit classpath method's return is checked
from its body on demand. Ordinary source assumes the Java Boolean contract
for platform methods whose implementations are absent and assumes that hidden native or
reflective code does not inject arbitrary bits into private storage.
Externally writable fields and externally callable parameters of partial
inputs remain open. Inspection of a partial input relies solely on local
value definitions, covering hidden raw writers without scanning other methods.
After source simplification, a local used only for truth tests can also omit
conversion to `0` or `1`. Exact-one comparisons and bitwise operations retain
the distinction for unverified values.
Integer writes to Boolean fields, array elements and return slots use the JVM's
low-bit conversion. A diagnostic identifies values whose high bits a legacy
VM could retain, including computed values and call arguments.
The text writer has no program-analysis context and must not make these decisions.

Lowering constructs bound source directly, retaining local identities, apparent
Java types, literal values, local Boolean proofs and explicit conversions. Temporary
identity supports declaration placement. The final-field check follows reads of
the constructor receiver and field writes through the same structured flow.
Static initializers retain publication identities for declaration recovery;
binding clears them from other bodies before source simplification.
Local writes retain one target across assignment, compound and increment forms.
Final simplification works on these trees without consulting bytecode or
scheduled values. `source/evaluation.rs` owns the shared ordered expression
traversal, counting actual reads and writes and distinguishing assignment targets,
conditional evaluation and effects. Binding, declaration placement and checked
effects use this traversal directly. Removing a binding preserves its
value conversion; the consumer determines which explicit casts remain. Calls
retain types that select overloads, while assignments can use implicit conversions.
Calls, fields, arrays, returns and monitor expressions use the same substitution
rules; shared snapshots and named source bindings can retain their storage.
After declaration placement the emitter numbers surviving unnamed locals
in source order. Expression layout accounts for the surrounding indentation
and statement prefix when it breaks a line.
Structured backward liveness (`source/simplify.rs`) tracks live locals across
continuations, loops, handlers and cleanup blocks. A binding can be substituted
when it is read once in the target statement, dead after that statement (or
directly returned without enclosing cleanup), and not observed by an enclosing
handler or cleanup.
Substitution moves expressions only through a straight-line evaluation region,
leaving repeated loop headers and nested exception scopes intact.
`source/normalize.rs` owns value identities and contextual conversions in one
expression pipeline. `source/simplify.rs` coordinates substitution, choice
formation and loop recovery, updating method occurrence counts as statements
change. Choice presentation finishes before loop presentation reads those counts;
finalized child scopes are not run again when a parent exposes a new expression.
Declaration placement follows this normalization, so new initializers and loop
exits get their actual source scopes. Scheduled loop-site recognition remains in
preparation; source presentation selects ordinary for, while and do-while forms.
An exhaustion continuation can use a repeated final header test only when its
inputs remain stable and no body-defined local escapes with a lost Java
definite-assignment proof. Default placement proves that every successful exit stores
the result and that moving the default cannot change a handler's view.
The same ordered effects support compact defaults. Locals observable through
handlers retain their write points, including loop retries after a caught exception.
Lowering does not run a second path-sensitive branch analysis. Loop presentation
can remove a zero-trip loop or flatten a one-trip loop when its counter is private;
it does not expand arbitrary finite loops.

Constructor bodies retain their original field writes and delegation. The source
definite-assignment check relaxes `final` when Java cannot express those writes with
that modifier; it does not inline delegated constructors or insert default stores.

Static initialization becomes an ordered sequence of field declarations and
static blocks. Recovery splits only where no local spans the boundary; it can
resume after that local's last use. Runtime assignments to final primitive or
String fields stay in blocks when a declaration would create a compile-time
constant and change initialization behavior.

Raw expression recovery normalizes stack values and Boolean predicates before
structuring; other storage joins stay structured. Source presentation considers
complete decision trees when choosing expressions or assignment ladders. Evaluation
order checks stay in the IR, and statement update spelling uses the bound source.

Generated calls need exact signatures and separate runtime/source exception
effects in `java::generated`. Use its shared symbol allocation so helper names
cannot collide with mapped members, existing calls or visible types. Planning a
body can request helpers, diagnostics and imports; `EmissionContext::artifact`
keeps those requests isolated until `commit` publishes a successful candidate to
the class. Abandoning a candidate must leave no support requests behind. Dispatch
used inside an extracted helper contributes to its owning method's fallback status.

Lowering also preserves runtime rules that Java syntax may obscure. Known missing
members retain their linkage failure after operand evaluation. An incomplete
hierarchy cannot prove that a member is missing. Final-field source eligibility
must respect original write ownership and class initialization order, even when
the emitted field has to become mutable. Exact resource-exhaustion timing,
including `OutOfMemoryError`, is outside the model.

## Mappings and native output

`mappings` binds names and semantic contracts to original JVM members before
source emission. `semantics` interprets those contracts over scheduled expression
occurrences and reaching definitions, rather than printable local names. Its
results guide typed Java expressions; the renderer does not infer meanings from
strings. Array shapes, container contents and packed layouts are independent
facts, and unknown or conflicting evidence must not become a unique meaning.
Occurrence flow uses the method's original terminators and exceptional edges.
Producers, stores, returns and observations share one occurrence graph and operand
index, so inference and class-name consumers see the same use boundaries.
Heap origins, contents and publication share one inclusion relation; their
separate flags retain the distinctions needed by mapping contracts.
Numeric queries reuse finite interval and congruence results over that graph.
Interval widening uses actual recurrence and storage boundaries; congruence joins
retain only residues shared by every reaching definition, including JVM wrapping.

Native remapping starts with `Input::read_for_remap`, which retains original class
and resource bytes beside the parsed declarations. `Program::from_input` borrows
that input for analysis and rewriting. Ordinary source-only loading omits these
bytes. Detaching parsed classes with `Input::into_classes` drops the retained bytes.

`src/remap/` patches references in the original class files. Existing instruction
widths, bytecode offsets, exception ranges and opaque attributes remain intact.
Supported class-name consumers may need appended adapter methods with verifier
metadata appropriate to the original class-file version. Shared literal producers
and consumers must agree on relocation or adaptation before edits are committed;
ordinary text uses must remain ordinary text. Resource aliases preserve relative
lookups when packages move. Java-only helpers and semantic domain declarations
do not become native bytecode declarations.

When an outer class is renamed, members and local classes that share its
`SourceFile` attribute follow the new Java filename. A package move keeps the
original filename.

## Recovery, failures and output

Control-flow recovery collapses natural loops, assigns forward joins to their
immediate dominators, emits unique-entry branch and switch arms directly, and
can inline a small handler-free leaf merge when a later join would otherwise
force an outer label. When the method has bytecode headroom, the outer graph
charges a shared budget for all extra copies, including those in separate
switch arms. Layout accounts for temporary assignments needed by a shared
tail. It can credit a single-use stack operand or an unnamed JVM slot supplied
by a constant at the end of an incoming branch. Independent calls stay
together when distributing them would only remove a label. For a switch,
the cost also includes how many cases would need a labeled break to bypass
the shared calls.
Installed try and finally bodies keep one occurrence and leave the budget
available to independent, handler-free joins.
Loop ownership includes dominated exit corridors and whole subsequent natural
loops belonging to a terminal branch. Their certified backedges remain inside
the admitted region; partial ownership is rejected. Handler and opaque-region
boundaries remain outward exits, and the header or latch's exhaustion edge stays
the normal follow. An unsupported corridor does not exclude unrelated terminal
arms. Bounded entry duplication uses header domination to separate first-entry
paths from paths already inside the loop. The rewritten graph must pass the same
structurer before it replaces explicit runtime dispatch.
Lexical continuation normalization handles remaining shared joins and installed
exception regions. It moves single-owner tails into their exits and can copy
small straight-line tails into mutually exclusive conditional or non-fallthrough
switch arms under a fixed cost budget. Large shared tails remain single occurrences.
`StructuredMethod::recovery_attempts` records rejected strategies and selected
fallbacks; speculative pattern probes do not belong in that history. Limits can
force storage, select another representation, or fail a method, so they need an
explicit contract at the phase that enforces them.

Failure to prove `finally` can leave ordinary cleanup code. Unrecovered monitor
operations fail source lowering. A method reconstruction error produces a
diagnostic and an explicit error body; other methods can still be emitted.
A dispatch body is a successful fallback and is counted separately from failed
methods. Fatal command errors stop the request, and Rust panics are not caught by
these `Result` boundaries.

The CLI validates artifact paths and reads inputs before clearing generated
output directories. `src/artifact_plan.rs` checks role collisions and input aliases;
`src/output.rs` implements disposable directories and direct file writes. A failed
source write can leave partial output for the next run to replace. Native JAR
writing uses temporary-file replacement after all classes succeed.

`src/compile_inputs.rs` saves API, classpath and bytecode-version settings in the
source tree. `src/compiler.rs` consumes that context without rebuilding mappings
or requiring the original JAR. Project-owned paths are stored relative to the
source tree so that moving the project preserves them.
