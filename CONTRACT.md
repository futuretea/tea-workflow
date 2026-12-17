# Architecture Contract (`tea-workflow`)

## 1. Core Boundary

- **Passive declarative control plane**: `tea-workflow` compiles `.twl` definitions into frozen `twl.ir.v1` graphs and advances `twl.run.v1` state transitions. Zero `std::process::Command` or subprocess/model execution is permitted anywhere in `src/`.
- **Strict closed schema with explicit `meta`**: Every TWL declaration outside `meta { ... }` is strictly closed; undeclared fields and invalid types fail at compile time with `file:line:col` spans.
- **Generic minimal kernel**: Only flat `NodeInstance` + bounded conditional edges + generic dynamic `fanout` (`(join_group_id, round)` join) + generic safety primitives live in Rust.

## 2. Module Map & Ownership

| Module | Ownership |
|---|---|
| `src/twl/` (`ast.rs`, `lexer.rs`, `parser.rs`, `expr_parser.rs`, `loader.rs`, `lowering.rs`, `checker.rs`, `expr_checker.rs`, `compiler.rs`) | Zero-dependency TWL lexer, parser, repo-relative `import` loader, bounded template expander (`depth <= 16`, `nodes <= 256`, `edges <= 1024`), strict expression type-checker, and static reachability/termination verifier |
| `src/ir.rs` | `twl.ir.v1` frozen graph IR, `ExprIr` pure evaluator, and typed `FieldType` validator |
| `src/state.rs` | `twl.run.v1` aggregate state, closed narrow status enums (`RunStatus`, `NodeStatus`, `AttemptStatus`, `DecisionStatus`) |
| `src/engine.rs`, `src/engine_checks.rs`, `src/read_scope.rs`, `src/fanout.rs` | Core state-machine transitions, concurrency scope/lock exclusions, commit-time `distinct_from` isolation, single `input_snapshot` drift pipeline, serial `fanout` rounds, and exact idempotent `complete` replay |
| `src/commands.rs`, `src/main.rs`, `src/ledger.rs`, `src/graph.rs` | 15 generic CLI subcommands, exit codes `0/1/2/3`, read-only generic ledger metrics, and Mermaid/DOT graph rendering |
| `src/store.rs`, `src/paths.rs`, `src/evidence.rs`, `src/errors.rs` | Single atomic `0o600` persistence entry (`.run.lock` + temp/fsync/rename), confined repo-relative path canonicalization, SHA-256 snapshot freshness, and Span-aware errors |

## 3. Non-Negotiable Invariants (I1–I9)

- **I1 (Error atomicity)**: Any rejected command leaves `run.json` and `revision` completely unchanged.
- **I2 (Revision monotonicity & idempotency)**: Committed non-replay mutations increment `revision` by 1; exact `(attempt_id, base_revision, result_digest)` replay returns exit 0 with unchanged `revision` (even on terminal runs); conflicting replay exits 1.
- **I3 (Terminal immutability)**: `completed`, `blocked`, and `stopped` runs reject all non-replay write commands with exit 3 and zero mutation.
- **I4 (Concurrency & activation safety)**: At most 1 active attempt per node; active attempts never overlap on `write/write`, `write/read`, or shared `locks`; edge activation fails closed on `running`/`waiting_decision` targets; `-> <fanout>` rejects while any child of the same `join_group_id` is `ready|running|waiting_decision`.
  - With `read_scope_from`, the activating attempt supplies a content-bound manifest. `begin` freezes its path, expanded members, static reads and explicit inputs together. These same roots govern the envelope, exclusions (including amendments), readonly output checks and I7 freshness until the attempt ends.
- **I5 (Commit-time identity isolation)**: `distinct_from` is evaluated at `begin` (`coordinator`), `bind`, and `complete` commit time, recording `interrupted` and direct `complete --execution` bodies into `node.executors` (excluding `not_dispatched`) and rejecting conflicting `--execution` on `bound` attempts.
- **I6 (Bounded convergence)**: `visit_count <= max_visits` and `budget.used <= budget.limit` always hold; over-limit edges atomically transition `Run -> blocked`.
- **I7 (Batch sibling drift & round isolation)**: Same-`(join_group_id, round)` succeeded sibling drift atomically transitions `Run -> blocked(batch_input_drift)` without advancing `join` or consuming `budget`.
- **I8 (Decision & finish consistency)**: `waiting_decision` maps 1:1 to `pending Decision`; `-> finish` sets `finish_reached = true` while keeping `Run: active`; explicit `finish` transitions to `completed` only when `finish_reached == true` with no active attempt, `ready` node, or pending decision (otherwise exit 2).
- **I9 (Static closure & path safety)**: TWL compilation rejects `..`, absolute/drive/backslash/control-char paths, symlinks, cyclic imports, unwired template exits, undeclared fields outside `meta`, expansion limit overflows, undeclared or ill-typed expressions/enum literals, unreachable nodes/fanouts, nodes without `on "ok"`, and dead-end traps with no path to `finish` or `block(...)`.
