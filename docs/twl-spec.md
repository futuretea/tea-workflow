# TWL (Tea Workflow Lang) Specification

TWL (`.twl`) is the declarative workflow language compiled statically by `tea-workflow` into the frozen, flat graph IR `twl.ir.v1` and executed by the passive control-plane kernel `twl.run.v1`.

## Core Principles

1. **Zero side effects**: TWL has no shell execution, runtime scripting, or model calls at compile time or runtime.
2. **Strict closed schema**: Every block rejects undeclared fields and invalid types at compile time with `file:line:col` spans. Custom key-value metadata is permitted **only** inside explicit `meta { ... }` blocks.
3. **Compile-time modularity**: Supports repository-relative `import` and nested parameterized `template` / `use` with deterministic flattening into `twl.ir.v1` frozen inside `run.json` at `init`.

## Declarations (7 Core Keywords)

| Construct | Closed Allowed Fields / Sub-blocks |
|---|---|
| Top-level | `import "<rel-path>" as <alias>`, `template <name>(p1, p2 = def) { ... }`, `workflow "<id>" { ... }` |
| `workflow "<id>"` | `runs_dir` (default `".tea-workflow/runs"`), `budget` (`u64`), `entry`, `request { ... }`, `node`, `fanout`, `use`, `on <use_alias>.exit`, `meta { ... }` |
| `request` | `required = [...]`, `defaults { k = lit }`, `types { k: <type> }`, `meta { ... }` |
| `template <name>(...)` | `entry`, `node`, `fanout`, `use`, `on <use_alias>.exit`, `meta { ... }` |
| `node <id>` | `execution` (`"coordinator" \| "delegated"`), `skill`, `goal`, `inputs { k = <binding> }`, `outputs = [...]`, `read_scope = [...]`, `read_scope_from = upstream.outputs.<key>`, `write_scope = [...] \| request.scope`, `locks = [...]`, `readonly` (`bool`), `distinct_from = [...]`, `max_visits` (`>= 1`), `facts { k[?]: <type> }`, `on "<outcome>" [when <expr>] -> <target> [cost <n>]`, `meta { ... }` |
| `fanout <id>` | `items = <expr>`, `join = <node_id>`, plus `node` attributes and optional `on "needs_decision" -> pause` / `on "failed" [when <expr>] -> block("<reason>")` |
| `use [<mod>.]<tmpl> as <alias>` | `{ param = value, ... }` (validated against declared template params) |

## Field Types (`request.types` and `facts`)

`string` | `bool` | `int` | `float` | `path` | `list<path>` | `list` | `enum("a", "b", ...)`

## Key Semantics

- **Confined `import`**: Rejects leading `/`, drive `:`, `\`, control characters, `..`, symlinks, and cycles. `./` resolves relative to the importing file directory; non-`./` resolves relative to `repo_root` (or the workflow bundle directory when an explicit external workflow file path is passed to CLI commands).
- **Hard compile-time caps**: Expansion depth `<= 16`, expanded nodes/fanouts `<= 256`, expanded edges `<= 1024`, expanded template parameter value nodes `<= 1024`.
- **Template exit rewiring**: Templates emit `-> exit`; callers must wire `on <alias>.exit [when P_out] -> T [cost C_out]` (otherwise compile error `unwired-template-exit`). Internal `on O when P_in -> exit cost C_in` expands to `on O when (P_in && P_out) -> T cost (C_in + C_out)`.
- **File-path-only `inputs`**: Accepts only `request.<param>` (declared `path` or `list<path>`), `node.<id>.outputs.<key>`, `fanout.<id>.outputs.<key>`, or safe static repo-relative path literals. Human decision answers are auto-injected into `attempt.envelope.decision_answer` on the next `begin`.
- **Manifest reads**: `read_scope_from = upstream.outputs.files` binds the `files` output of the attempt that activates a node or fanout. Every incoming node must declare this key; entry and join nodes have no single direct producer and cannot use it. Declare the source once. A second activation cannot replace a pending manifest. Each new visit binds its own manifest, shared by all children of that fanout round. Item inputs may add bindings but cannot reuse an existing input key.
  - Write a non-empty UTF-8 JSON array of strings, an object with a `files` array, or one repository-relative path per line (optional `- ` or `* ` bullets and backticks). Paths are literal, with no glob expansion. `begin` rejects a changed manifest, missing members, unsafe paths and symlinks. A directory includes its recursive snapshot; traversal skips ignored directories and the runs tree, but explicit evidence paths inside that tree are included. Inside the runs tree, select evidence files or subdirectories, since a root containing the current `run.json` would invalidate itself on every transition and is rejected.
  - The envelope and the attempt's `input_snapshot` record the manifest path as `read_scope_manifest`. The envelope's `read_scope` is the canonical union of that file, its members, explicit inputs and static reads (including item additions). The same roots govern conflicts, readonly outputs and SHA-256 drift checks. Static-only workflows retain their declared `read_scope`. Use a CLI that understands `read_scope_from` for the entire run, including recovery; older binaries can discard fields they do not recognize.
- **Unified `outputs` & `readonly` boundary**: Every submitted output must fall inside `effective_write_scope ∪ <runs_dir>/<workflow_id>/<run_id>/` (where `write_scope = request.scope` tracks `Run.request.scope` dynamically, including `amend --add-scope`, for both output confinement and `I4` concurrency checks). When `readonly = true`, `write_scope` is forced empty at compile time, a non-empty `read_scope` or `read_scope_from` is required, outputs are confined to the run directory (and cannot overwrite `node.inputs` or `runs_dir`-interior `read_scope` entries; `read_scope = ["."]` excludes `runs_dir` consistently with `input_snapshot`).
- **`distinct_from` closed set**: `run.owner`, `node.<id>.executors`, `node.<id>.prior_executors`, `fanout.<id>.executors`, `fanout.<id>.prior_executors`, `self.prior_executors`. Evaluated at commit time (`begin` for `coordinator`, `bind`, and `complete`).
- **Optional `facts`**: `facts { k?: <type> }` declares an optional fact that may be omitted on `outcome = "ok"` and is type-validated when submitted (stored in `optional_facts` in `twl.ir.v1`).
- **Strict expressions (`when` / `items`)**: Read-only paths (`request.*`, `facts.*`, `node.<id>.facts.*`, `node.<id>.visits`, `budget.used`, `budget.limit`), literals, comparisons (`== != > >= < <= in`), `exists(path)`, and boolean logic (`&& || !`). All referenced `request.*`, `facts.*`, and `node.<id>.facts.*` paths must be declared; operators, enum literals, `when` conditions (`bool`), `fanout.items` (`list`), and `request.defaults` (declared in `request.types`) are statically type-checked at compile time.
- **Static reachability & termination**: All nodes and fanouts must be reachable from `entry`; every node must declare at least one `on "ok"` edge; and every node/fanout must have a path to `finish` or `block(...)` (rejecting unreachable nodes/fanouts and closed dead-end traps).
- **Decoupled `-> finish` and `finish` CLI**: `-> finish` marks `finish_reached = true` while keeping `Run: active`; explicit `tea-workflow finish` transitions to `completed` only once all active attempts, `ready` nodes, and pending decisions are settled (otherwise exit `2`).
- **Exit codes**: `0` (success or exact idempotent `complete` replay), `1` (input/compile/validation/conflict/stale revision), `2` (`finish` precondition unsatisfied), `3` (non-replay write to terminal run).
