---
name: tea-workflow
description: Use the tea-workflow passive control-plane CLI (`validate-def`, `compile-def`, `init`, `status`, `next`, `begin`, `bind`, `complete`, `recover`, `answer`, `amend`, `stop`, `finish`, `ledger`) to author TWL (`.twl`) workflows and drive verifiable runs.
---

# tea-workflow Agent Skill

Guide AI coding agents to author external declarative **TWL (`.twl`)** workflow definitions and drive runs through `tea-workflow` — a single-binary, passive Rust control plane (`twl.ir.v1` + `twl.run.v1`) with zero subprocess/model execution, atomic `0o600` `run.json` persistence, SHA-256 `input_snapshot` freshness, commit-time `distinct_from` isolation, dynamic `fanout`/`join`, human decisions, and scope amendments.

## Core Rules

1. **Respect the passive control-plane boundary**: `tea-workflow` never runs project builds/tests/linters or invokes models. You (the host agent) execute node work and produce outputs; `tea-workflow` verifies contracts and commits transitions. Always pass `--json` when scripting.
2. **Never hand-edit `run.json`**: Do not manually modify `run.json` or `.run.lock`. If a command fails validation, fix the underlying artifact/payload and retry with the current `--revision`, or escalate via `needs_decision` / `amend` / `stop`.
3. **Honor `distinct_from` identity isolation**: Never reuse `run.owner`, a node's producer (including `interrupted` attempts), or `self.prior_executors` where forbidden. Always pass real `--execution` identity on `bind` or `complete`.
4. **Respect exit codes strictly**:
   - `0`: Success (including exact idempotent `complete` replay, even on terminal runs).
   - `1`: Input, TWL compile, schema, path-safety, conflict, or stale `--revision` error.
   - `2`: `finish` preconditions not yet satisfied (`finish_reached`, active attempts, `ready` nodes, or pending decisions).
   - `3`: Non-replay mutating command on a terminal run (`completed` / `blocked` / `stopped`).
5. **Strict TWL closed schema**: Keep custom metadata inside `meta { ... }` blocks and validate every `.twl` edit with `tea-workflow validate-def` and `tea-workflow compile-def`.

## Workflows

### 1. Detect Installation

1. Check locally without hitting the network: `command -v tea-workflow` or `test -x node_modules/.bin/tea-workflow`.
2. If not installed, offer installation options:
   - Homebrew: `brew install futuretea/tap/tea-workflow`
   - npm / pnpm (prebuilt native binaries, zero `postinstall`): `npx @futuretea/tea-workflow --version` or `pnpm add -D @futuretea/tea-workflow`
   - Cargo from source: `cargo install --git https://github.com/futuretea/tea-workflow` or `cargo install --path <repo>`
   - GitHub Releases: download the platform binary and verify `SHA256SUMS.txt` from `https://github.com/futuretea/tea-workflow/releases`

### 2. Author or Validate TWL Definitions (`.twl`)

1. Start from `examples/lib/review-cycle.twl` and `examples/{minimal-review,code-and-review,full-delivery}.twl`, referencing `docs/twl-spec.md`.
   For a scope determined by the preceding step, declare `read_scope_from = upstream.outputs.files` on the receiving node or fanout. Every activating node must output `files`, a non-empty manifest of repository-relative paths. Use the `begin` envelope's resolved `read_scope` for the current attempt.
2. Validate and inspect the flattened `twl.ir.v1` JSON:
   ```bash
   tea-workflow validate-def path/to/workflow.twl --repo-root . --json
   tea-workflow compile-def path/to/workflow.twl --repo-root .
   ```

### 3. Drive a Run Through the Control-Plane Loop

1. **Initialize a run** (top-level request envelope requires `owner`, `scope`, and `params`):
   ```bash
   tea-workflow init \
     --workflow examples/minimal-review.twl \
     --repo-root . \
     --run-id <id> \
     --request '{"owner":"coord","scope":["docs"],"params":{"request_ref":"docs/request.md"}}' \
     --begin-next \
     --json
   ```
2. **Inspect and begin ready nodes**:
   ```bash
   tea-workflow next --run <run.json> --json
   tea-workflow begin --run <run.json> --node <node-id> --revision <rev> --json
   ```
   - `coordinator` nodes auto-bind `run.owner`; `delegated` nodes start `prepared` and bind via `bind` (or `--execution` on `complete`).
   - All declared `outputs` must fall inside `node.write_scope ∪ <runs_dir>/<workflow_id>/<run_id>/` (`readonly = true` nodes output strictly to the run directory).
3. **Commit results, decisions, recovery, scope amendments, and closure**:
   ```bash
   tea-workflow bind --run <run.json> --attempt <att-id> --execution '<json>' --revision <rev> --json
   tea-workflow complete --run <run.json> --attempt <att-id> --result '<json>' --revision <rev> --begin-next --json
   tea-workflow recover --run <run.json> --attempt <att-id> --reason not_dispatched|interrupted --revision <rev> --json
   tea-workflow answer --run <run.json> --decision <dec-id> --payload '<json>' --revision <rev> --json
   tea-workflow amend --run <run.json> --add-scope <path> --source-ref <file> --revision <rev> --json
   tea-workflow stop --run <run.json> --reason-ref <file> --revision <rev> --json
   tea-workflow finish --run <run.json> --revision <rev> --json
   tea-workflow ledger --runs-root .tea-workflow/runs --json
   ```

## Anti-Patterns

| Anti-Pattern | What to Do Instead |
|---|---|
| Editing `run.json` by hand | Use `answer`, `amend`, `recover`, `stop`, or start a new `--run-id` |
| Putting scalar params into `inputs {}` | Put file paths (`path` / `list<path>`) in `inputs {}`; read scalars via `request.*` / `meta` |
| Submitting a delegated `complete` with a conflicting `--execution` or producer identity | Pass the real independent execution identity matching `bind` |
| Ignoring exit code `2` or `3` | Inspect `status --json` / `next --json`; on exit `3` stop mutating the terminal run |
