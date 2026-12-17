# tea-workflow

A passive, declarative workflow control-plane CLI powered by **TWL (Tea Workflow Lang)** (`twl.ir.v1` + `twl.run.v1`).

`tea-workflow` compiles `.twl` definitions into a frozen, flat node graph and enforces concurrency exclusions, SHA-256 input freshness, identity isolation (`distinct_from`), bounded rework loops, dynamic `fanout`/`join`, human decisions (`needs_decision`/`answer`), scope amendments (`amend`), and atomic `0o600` persistence — with **zero subprocess, shell, script, or model execution**.

## What Is TWL?

**TWL (Tea Workflow Lang, `.twl`)** is a statically compiled, declarative language for defining **process contracts and safety interlocks** around AI coding agents and human-in-the-loop engineering workflows.

Think of it in control-engineering terms: an AI coding agent is a capable, non-deterministic **plant**; `tea-workflow` is a minimal, deterministic **passive supervisor** standing beside it.

- **What TWL owns (Control Plane)**: which step may run next, who is allowed to execute it, which repository paths it may read or write, what typed facts govern routing, and when rework loops must stop.
- **What TWL does *not* do (Execution Plane)**: it is **not** an agent framework, sandbox manager, or task runner. It never calls LLMs, executes shell commands, spawns subprocesses, or holds API keys. Your existing coding agent, subagents, IDE, CI, or human operators do the actual work and report artifacts and facts back to `tea-workflow`.

Here is a reusable review-cycle template in TWL ([examples/lib/review-cycle.twl](examples/lib/review-cycle.twl)):

```twl
template review_cycle(
  writer_skill,
  reviewer_skill,
  target_scope = ["docs"],
  max_rounds = 3
) {
  entry = write

  node write {
    execution   = "coordinator"
    skill       = writer_skill
    goal        = "Produce or revise deliverable within target_scope"
    outputs     = ["doc_ref"]
    write_scope = target_scope
    max_visits  = max_rounds
    on "ok"             -> review
    on "needs_decision" -> pause
    on "failed"         -> block("writer_failed")
  }

  node review {
    execution     = "delegated"
    skill         = reviewer_skill
    goal          = "Independently review deliverable against acceptance criteria"
    inputs {
      doc = node.write.outputs.doc_ref
    }
    outputs       = ["review_report_ref"]
    read_scope    = target_scope
    readonly      = true
    distinct_from = [run.owner, node.write.executors, self.prior_executors]
    max_visits    = max_rounds
    facts {
      verdict: enum("pass", "fail")
      blockers: int
    }
    on "ok"     -> gate
    on "failed" -> block("reviewer_failed")
  }

  node gate {
    execution  = "coordinator"
    skill      = writer_skill
    goal       = "Route review verdict to exit or bounded rework"
    max_visits = max_rounds
    on "ok" when node.review.facts.verdict == "pass" && node.review.facts.blockers == 0 -> exit
    on "ok" -> write cost 1
  }
}
```

## Why TWL?

When running multi-step engineering workflows with AI agents, teams usually run into three questions:

1. **Why not just write the workflow in prompts or Markdown checklists?**
   Prompts are **open-loop, advisory instructions**. Models skip stages, quietly review their own work, keep editing after rework limits should have tripped, or submit conclusions computed on stale files. TWL turns critical rules into **fail-closed commit-time checks** — if a rule fails, `run.json` does not advance.
2. **Why not use an active workflow platform (visual canvas, AI app builder, or hosted delivery server)?**
   Active platforms bundle runtime infrastructure (servers, databases, queues, sandboxes, model adapters) and excel at hosted UI collaboration. Even when they support loops, array iteration, or human approval nodes, they typically assume **in-memory variable flows** or **static acyclic graphs with single-target rework**, rather than multiple local coding agents concurrently editing the same Git repository.
3. **Why a dedicated compiled `.twl` language instead of raw YAML or JSON?**
   Exported canvas YAML/JSON is a serialization format (node UUIDs, coordinates, untyped payloads), not an authorable engineering language. TWL gives you repo-relative `import`, parameterized `template`/`use` with compile-time exit rewiring, a strictly closed schema (custom keys only inside `meta { ... }`), and `file:line:col` compile diagnostics — so workflows live in Git and get code-reviewed like source code.

### What TWL Enforces Out of the Box

- **Repository-native safety interlocks**:
  - **Commit-time identity isolation (`distinct_from`)**: mechanically blocks self-review and cross-round/cross-stage executor reuse (`run.owner`, `node.<id>.executors`, `fanout.<id>.executors`, `self.prior_executors`).
  - **Filesystem scope & concurrency exclusion**: `write_scope`, `read_scope`, [manifest-based `read_scope_from`](docs/twl-spec.md#key-semantics), `readonly`, and `locks` prevent concurrent write/write or write/read collisions, while confined path canonicalization rejects `..`, symlinks, and out-of-repo paths.
  - **SHA-256 input & sibling freshness**: `input_snapshot` rejects commits when inputs drifted underneath an attempt; `batch_input_drift` blocks parallel `fanout` joins if a sibling drifted.
  - **Auditable exception paths**: evidence-backed scope expansion (`amend`), explicit crash/interruption accounting (`recover`), optimistic `--revision` concurrency, and exact idempotent `complete` replay.
- **Flat bounded graphs & cross-stage rework budgets**: express explicit `review -> admission -> fix -> validation` cycles, conditional jump-backs, and runtime `fanout`/`join` with a single run-wide `budget` where only rework edges consume `cost`.
- **Zero-execution single binary**: no daemon, no database, no Docker socket, no model credentials — one static Rust binary writing atomic `0o600` `run.json` files beside any coding agent.

| Dimension | Prompt / Markdown Checklists | Active Execution Platforms | TWL (`tea-workflow`) |
|---|---|---|---|
| **Enforcement model** | Open-loop; relies on model compliance | Active server runs nodes & models | Passive fail-closed supervisor; host runs tools/models |
| **Multi-agent repo safety** | None | Container/role isolation; in-memory variables | `distinct_from`, `write_scope`/`readonly`/`locks`, SHA-256 `input_snapshot` & `batch_input_drift` |
| **Cycles & rework budgets** | Informal | Container loops or DAG + single upstream reject | Arbitrary bounded graphs (`max_visits` + cross-stage `budget`/`cost`) |
| **Workflow authoring** | Prose in Markdown | Visual canvas / serialized YAML or DB JSON | Git-native `.twl` DSL (`import`, `template`/`use`, closed schema, `file:line:col` checks) |
| **Runtime footprint** | Zero | Server + DB + queue/sandbox + CLI adapters | Single passive Rust binary + atomic `run.json` (`0o600`) |

**When *not* to use TWL**: if you want a self-hosted web workbench with built-in chat, Docker sandboxes, user accounts, and team dashboards, use an active delivery platform; if you only run deterministic build scripts, use Make or CI. Use TWL when you already have coding agents and want **hard, verifiable process guarantees inside your repository** with zero runtime infrastructure.

## How TWL Works

```mermaid
flowchart LR
  A["1. Author .twl (import, template, workflow)"] -->|"validate-def / compile-def"| B["2. Freeze into run.json (init -> twl.ir.v1)"]
  B --> C["3. Acquire work (next / begin)"]
  C --> D["Host executes externally (agent, subagent, human)"]
  D -->|"bind + complete"| E["Verify interlocks and commit"]
  E -->|"more ready nodes"| C
  E -->|"finish_reached and settled"| F["Close run (finish -> completed)"]
```

1. **Author & statically check (`.twl`)**: Compose workflows from 7 closed declarations (`import`, `template`, `workflow`, `request`, `node`, `fanout`, `use`). Run `validate-def`, `compile-def`, and `graph --format mermaid|dot` to verify schemas, template exit wiring, expansion limits (`depth <= 16`, `nodes <= 256`, `edges <= 1024`), and topology before spending a single token.
2. **Freeze into a run (`init`)**: `tea-workflow init` compiles the `.twl` graph, validates `request` types and required parameters, and freezes `twl.ir.v1` inside `run.json` (`0o600`, guarded by `.run.lock`). Later `.twl` edits never mutate in-flight runs.
3. **Drive the passive control loop**:
   - **`next` / `begin`**: Checks `write/read/locks` concurrency exclusions, freezes a SHA-256 `input_snapshot` of inputs and `read_scope`, and emits a structured task envelope.
   - **Host executes externally**: Your agent or human performs the task and writes outputs inside `node.write_scope` or the run directory.
   - **`bind` + `complete`**: Binds delegated execution identity (for `distinct_from`), verifies output paths, `readonly` boundaries, input/sibling drift, typed `facts`, and `when` guards, then atomically commits `run.json` with `revision + 1`. Rejected commits leave `run.json` unchanged; exact `(attempt_id, base_revision, result_digest)` replays return exit `0`.
   - **Exceptions & closure**: Handle human escalations (`answer`), scope expansions (`amend`), interrupted attempts (`recover`), cancellations (`stop`), and clean closure (`finish`, which exits `2` until `finish_reached == true` and all work is settled).

> In day-to-day use, humans author and review `.twl` definitions while your coding agent drives the `--json` CLI loop automatically via the companion skill ([skills/tea-workflow/SKILL.md](skills/tea-workflow/SKILL.md)).

## Installation

- **Homebrew**:
  ```bash
  brew install futuretea/tap/tea-workflow
  ```
- **npm / pnpm** (prebuilt native binaries, zero `postinstall`):
  ```bash
  npx @futuretea/tea-workflow --version
  pnpm add -D @futuretea/tea-workflow
  ```
- **Cargo from source** (Rust >= 1.89):
  ```bash
  cargo install --git https://github.com/futuretea/tea-workflow
  ```

## Quick Start

Run a full minimal write → independent review → gate → finish cycle using [examples/minimal-review.twl](examples/minimal-review.twl):

```bash
# 1. Validate, inspect compiled IR, and render a flowchart
tea-workflow validate-def examples/minimal-review.twl --repo-root . --json
tea-workflow compile-def examples/minimal-review.twl --repo-root .
tea-workflow graph examples/minimal-review.twl --repo-root . --format mermaid

# 2. Initialize a run and begin the entry node (draft.write#1, revision 2)
mkdir -p docs
printf '# Request\n\nWrite a short design note.\n' > docs/request.md
tea-workflow init \
  --workflow examples/minimal-review.twl \
  --repo-root . \
  --run-id demo-1 \
  --request '{"owner":"coord-1","scope":["docs"],"params":{"request_ref":"docs/request.md"}}' \
  --begin-next \
  --json

RUN=.tea-workflow/runs/minimal-review/demo-1/run.json
RUN_DIR=.tea-workflow/runs/minimal-review/demo-1

# 3. Host writes docs/draft.md, then commits draft.write#1 and starts draft.review#1 (revision 4)
printf '# Draft\n\nInitial proposal.\n' > docs/draft.md
tea-workflow complete \
  --run "$RUN" \
  --attempt draft.write#1 \
  --revision 2 \
  --result '{"outcome":"ok","outputs":{"doc_ref":"docs/draft.md"}}' \
  --begin-next \
  --json

# 4. Independent review: same owner ("coord-1") is rejected by distinct_from (exit 1, revision unchanged)
printf '# Review\n\nLooks good.\n' > "$RUN_DIR/review.md"
tea-workflow complete \
  --run "$RUN" \
  --attempt draft.review#1 \
  --revision 4 \
  --execution '{"body":"coord-1","mode":"delegated"}' \
  --result '{"outcome":"ok","outputs":{"review_report_ref":".tea-workflow/runs/minimal-review/demo-1/review.md"},"facts":{"verdict":"pass","blockers":0}}' \
  --json
# -> {"error":"execution identity 'coord-1' violates distinct_from on node 'draft.review'"}

# 5. Commit review with an independent reviewer ("reviewer-1"), advancing to draft.gate#1 (revision 6)
tea-workflow complete \
  --run "$RUN" \
  --attempt draft.review#1 \
  --revision 4 \
  --execution '{"body":"reviewer-1","mode":"delegated"}' \
  --result '{"outcome":"ok","outputs":{"review_report_ref":".tea-workflow/runs/minimal-review/demo-1/review.md"},"facts":{"verdict":"pass","blockers":0}}' \
  --begin-next \
  --json

# 6. Complete gate (sets finish_reached=true, revision 7) and close the run (status=completed, revision 8)
tea-workflow complete --run "$RUN" --attempt draft.gate#1 --revision 6 --result '{"outcome":"ok"}' --json
tea-workflow finish --run "$RUN" --revision 7 --json
```

## 15 Generic CLI Subcommands

| Command | Purpose |
|---|---|
| `validate-def <file.twl>` | Parse, expand, and statically validate a TWL definition |
| `compile-def <file.twl>` | Output deterministic `twl.ir.v1` JSON |
| `graph [<file.twl> \| --run <run.json>]` | Render a workflow definition or live run state as Mermaid or Graphviz DOT (`--format mermaid\|dot`, optional `--all-edges`) |
| `init` | Compile & freeze workflow into a new `run.json` (optional `--begin-next`) |
| `status` | Inspect run state, active attempts, budget, and pending decisions |
| `next` | List currently `ready` nodes |
| `begin --node <id>` | Start an attempt on a `ready` node, freezing `input_snapshot` |
| `bind` | Bind a delegated execution identity to a `prepared` attempt |
| `complete` | Commit outputs, facts, and outcome (`ok` / `needs_decision` / `failed`) |
| `recover` | Recover an active attempt as `not_dispatched` or `interrupted` |
| `answer` | Answer a pending `Decision` and return its node to `ready` |
| `amend` | Expand authorized `Run.request.scope` with frozen `--source-ref` evidence |
| `stop` | Transition an active run to terminal `stopped` with frozen `--reason-ref` |
| `finish` | Transition an active run to terminal `completed` once settled |
| `ledger` | Aggregate read-only generic run metrics across a runs directory |

### Exit Codes

- `0`: Success (or exact idempotent `complete` replay).
- `1`: Input, compile, validation, path-safety, conflict, or stale `--revision` error.
- `2`: `finish` preconditions not yet satisfied (`finish_reached`, active attempts, ready nodes, or pending decisions).
- `3`: Non-replay mutating command on a terminal run (`completed` / `blocked` / `stopped`).

## Examples & Documentation

- [docs/twl-spec.md](docs/twl-spec.md): TWL language and IR specification
- [examples/lib/review-cycle.twl](examples/lib/review-cycle.twl): Reusable parameterized review-cycle template
- [examples/minimal-review.twl](examples/minimal-review.twl): Minimal review workflow
- [examples/manifest-review.twl](examples/manifest-review.twl): Independent review of files selected by the preceding step
- [examples/code-and-review.twl](examples/code-and-review.twl): Code intake + review cycle workflow
- [examples/full-delivery.twl](examples/full-delivery.twl): Multi-cycle delivery + parallel `fanout`/`join` audit workflow
- [CONTRACT.md](CONTRACT.md) & [REVIEW.md](REVIEW.md): Architecture contract and review checklist
- [skills/tea-workflow/SKILL.md](skills/tea-workflow/SKILL.md): Companion agent skill
