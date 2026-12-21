# Changelog

All notable changes to `tea-workflow` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.2] - 2026-12-20

### Fixed

- Linux optional npm platform packages (`@futuretea/tea-workflow-linux-x64-gnu` and `@futuretea/tea-workflow-linux-arm64-gnu`) now declare `"libc": ["glibc"]` instead of `"libc": ["gnu"]` so npm and pnpm install them on glibc Linux hosts.

## [0.3.1] - 2026-12-17

### Fixed

- Release workflow now skips already-published npm package versions and retries with backoff when npm returns `409 Conflict` during sequential multi-package publishing.

## [0.3.0] - 2026-12-17

### Added

- Nodes and fanouts can use `read_scope_from = upstream.outputs.files` to snapshot a manifest and its members alongside explicit inputs and static reads. Each visit binds the manifest from its activating attempt.

### Fixed

- Directory snapshots now include regular files named like ignored directories and report unreadable entries instead of silently skipping them.

## [0.2.0] - 2026-12-16

### Added

- **TWL (Tea Workflow Lang, `.twl`) static compiler**: Zero-dependency Rust lexer and parser with `file:line:col` spans, confined repo-relative `import`, nested parameterized `template`/`use` expansion (`depth <= 16`, `nodes <= 256`, `edges <= 1024`) with conditional `on <alias>.exit` rewiring, strict closed schema (`meta { ... }` escape hatch), optional `facts` (`k?: <type>`), compile-time strict expression/enum/default type checking, static reachability/termination checks, and deterministic `twl.ir.v1` JSON output.
- **Generic passive control-plane kernel (`twl.run.v1`)**: Flat `NodeInstance`, bounded conditional edges (`max_visits` / cross-stage `budget` & edge `cost`), dynamic `fanout`/`join` with serial `(join_group_id, round)` convergence, commit-time `distinct_from` identity isolation, `write_scope`/`read_scope`/`readonly`/`locks` concurrency exclusions, SHA-256 `input_snapshot` & sibling `batch_input_drift` detection, `needs_decision`/`answer`, `amend`, `recover`, `stop`, `finish`, and exact idempotent `complete` replay over atomic `0o600` persistence.
- **15 generic CLI subcommands**: `validate-def`, `compile-def`, `graph` (Mermaid & Graphviz DOT), `init`, `status`, `next`, `begin`, `bind`, `complete`, `recover`, `answer`, `amend`, `stop`, `finish`, and `ledger`.
- **Examples, docs & test suites**: Modular TWL examples (`examples/lib/review-cycle.twl`, `minimal-review.twl`, `code-and-review.twl`, `full-delivery.twl`), `docs/twl-spec.md`, companion agent skill, and parser/compiler/invariant/PBT/E2E/security regression suites.
