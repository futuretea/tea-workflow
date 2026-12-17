# Repository Maintenance Guidelines

## Core Boundary

- `tea-workflow` is a passive, declarative control-plane CLI driven by **TWL (Tea Workflow Lang, `.twl`)**.
- The compiler and controller MUST NEVER execute project build/test/lint/shell commands, spawn subprocesses, run runtime scripts, or invoke models; only read-only filesystem inspection and atomic `run.json` persistence are permitted.
- Keep workflow orchestration generic and externally defined in TWL (`twl.ir.v1` + `twl.run.v1`). Do not hardcode opinionated business presets or external skill trees into the binary.
- Strictly reject all undeclared TWL fields and invalid types at compile time; custom metadata is allowed ONLY inside explicit `meta { ... }` blocks.

## Repo Contract

- Before changing code or reviewing changes, read `REVIEW.md` and `CONTRACT.md`.
- Maintain all architecture and primitive invariants defined in `CONTRACT.md`.
- All persistence writes must go through `src/store.rs` (`atomic_write_file`).

## Verification

- Run `cargo fmt --check`, `cargo test`, and `cargo clippy --all-targets -- -D warnings`.
- When `tea-guard` is installed, run `tea-guard check --all --format agent`.
