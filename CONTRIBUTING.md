# Contributing to tea-workflow

Thanks for your interest in contributing to `tea-workflow`!

## Prerequisites

- **Rust** >= 1.89 (`cargo`, `rustfmt`, `clippy`)
- **Node.js** >= 18 (only needed when touching `npm/` or `scripts/stage-npm-packages.mjs`)

## Local Verification Workflow

Before opening a pull request, run the same checks enforced by CI (`.github/workflows/ci.yml`):

```bash
# 1. Verify Cargo.toml and npm package versions match
node scripts/stage-npm-packages.mjs --check-only

# 2. Check formatting (uses rustfmt.toml)
cargo fmt --check

# 3. Lint with zero warnings
cargo clippy --all-targets -- -D warnings

# 4. Run parser, compiler, core primitive, invariant, PBT, E2E, and security regression tests
cargo test

# 5. Build release binary & smoke-check bundled TWL examples
cargo build --release
for f in examples/*.twl; do
  ./target/release/tea-workflow validate-def "$f" --repo-root . --json
  ./target/release/tea-workflow compile-def "$f" --repo-root . > /dev/null
done

# 6. Optional: run tea-guard if installed locally
tea-guard check --all --format agent
```

## Architecture Boundaries

Before modifying code, read [`CONTRACT.md`](CONTRACT.md) and [`REVIEW.md`](REVIEW.md):

- **Passive control plane**: `tea-workflow` MUST NEVER execute project build/test/lint/shell commands, spawn subprocesses, or invoke models. Only read-only filesystem inspection and atomic `run.json` persistence are permitted.
- **Single persistence entry**: All persisted run state writes MUST go through `src/store.rs` (`atomic_write_file` and `with_run_lock`), enforced by `tea-guard.yaml`.
- **Strict closed TWL schema**: Reject all undeclared fields and invalid types at compile time; custom user metadata belongs exclusively inside explicit `meta { ... }` blocks.
- **Size discipline**: Keep `src/*.rs` files ≤ 600 lines, functions ≤ 80 lines, and cyclomatic complexity ≤ 15.

## Guidelines for Changes

- **Keep primitives generic**: Avoid hardcoding project-specific skill names or business presets into the binary; express workflow policy declaratively in TWL (`.twl`).
- **Prove bug fixes with regression tests**: Add a test in `tests/` that reproduces the pre-fix bug or invariant violation before applying the fix.
- **Keep docs and package versions in sync**: If you change a CLI subcommand, exit code, or TWL syntax/IR field, update `README.md`, `docs/twl-spec.md`, `examples/`, `skills/tea-workflow/SKILL.md`, and `CHANGELOG.md`. Any version bump in `Cargo.toml` must also update `version` and `optionalDependencies` in `npm/tea-workflow/package.json`.
