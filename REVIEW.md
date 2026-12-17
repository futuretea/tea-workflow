# Code Review Checklist (`tea-workflow`)

Read `CONTRACT.md` before reviewing any change. Flag any violation as a blocking finding:

1. **Passive control-plane boundary**: Zero `std::process::Command`, shell invocation, runtime scripting, or model calls anywhere in `src/`.
2. **Single atomic persistence entry**: Every persisted write routes through `src/store.rs` (`atomic_write_file` / `atomic_write_json` inside `with_run_lock`); zero raw `fs::write` or `OpenOptions` outside `src/store.rs`.
3. **Confined path safety**: All `import`, `request.scope`, `inputs`, `outputs`, `amend`, `stop`, and `fanout.items` paths reject `..`, leading `/`, drive `:`, `\`, control chars, out-of-repo paths, and symlinks via `src/paths.rs`.
4. **TWL compiler closure & remapping**: Template expansion enforces `depth <= 16`, `nodes <= 256`, `edges <= 1024`, `unwired-template-exit`, closed fields outside `meta`, and consistent namespace remapping across `node`/`fanout` IDs, `inputs`, `distinct_from`, `when` expressions, and `on <alias>.exit` conjunctions.
5. **Engine pre-check ordering & atomicity**: Exact idempotent `complete` replay runs before terminal/revision checks; all contract/scope/identity/drift/target-active/fanout-serial checks execute before committing any mutation to `run.json`.
6. **Single `input_snapshot` & `readonly` output boundary**: `input_snapshot` passes `Some(&state.runs_dir)` to exclude `runs_dir`; all `outputs` fall within `node.write_scope ∪ <runs_dir>/<workflow_id>/<run_id>/`, and `readonly = true` never overwrites `node.inputs` or `runs_dir`-interior `read_scope` while allowing `read_scope = ["."]` to write reports into the run directory.
7. **Exit code contract**: `0` (success/idempotent replay), `1` (validation/compile/path/conflict/stale revision), `2` (`finish` precondition unsatisfied), `3` (non-replay write to terminal run).
8. **Size & hygiene gates**: `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `tea-guard check --all --format agent` all pass with 0 errors and 0 warnings.
