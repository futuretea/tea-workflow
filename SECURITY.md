# Security Policy

## Security Model

`tea-workflow` is designed as a passive, fail-closed control plane:

1. **Zero subprocess, script, or model execution**: `tea-workflow` contains zero `std::process::Command` calls. It never runs project build/test/shell scripts, runtime expressions with side effects, or LLM calls.
2. **Confined path canonicalization**: All repository-relative path references (`import`, `request.scope`, `inputs`, `outputs`, `amend`, `stop`, `fanout.items`) reject `..`, leading `/`, drive `:`, `\`, control characters, out-of-repo escapes, and symlinked path segments or targets via `src/paths.rs`.
3. **Bounded static TWL compilation**: Compile-time module loading detects cyclic `import`s, enforces hard caps on template expansion depth (`<= 16`), expanded nodes (`<= 256`), and expanded edges (`<= 1024`), and rejects all undeclared fields outside explicit `meta { ... }` blocks.
4. **Single commit point & atomic `0o600` persistence**: All writes go through `src/store.rs` (`atomic_write_file` with `0o600` temp-file creation, `fsync`, and atomic rename under a per-run exclusive `.run.lock` with inode verification). Run locks and JSON loads explicitly refuse symlinks.
5. **Identity isolation & tamper-resistant evidence**:
   - Single `input_snapshot` SHA-256 freshness detects input drift (`Attempt: invalidated`) and same-`(join_group_id, round)` sibling drift (`Run: blocked(batch_input_drift)`).
   - Output paths are strictly confined to `node.write_scope ∪ <runs_dir>/<workflow_id>/<run_id>/` (with `readonly = true` forbidding `write_scope`, `node.inputs` overwrites, and `runs_dir`-interior `read_scope` overwrites).
   - Commit-time `distinct_from` enforces disjoint execution identities across `run.owner`, `node.<id>.(prior_)executors`, `fanout.<id>.(prior_)executors`, and `self.prior_executors` (retaining `interrupted` and direct `complete --execution` bodies).

## Supported Versions

Security fixes are applied to the latest release on `main`.

## Reporting a Vulnerability

Please **do not** open public GitHub Issues for suspected security vulnerabilities (such as path traversal, symlink escapes, isolation bypasses, or state corruption).

Instead, report vulnerabilities privately through [GitHub Security Advisories](https://github.com/futuretea/tea-workflow/security/advisories/new) with:

- Affected `tea-workflow --version` and OS/architecture
- Minimal `.twl` definition or repository layout reproducing the issue
- Observed behavior vs expected security boundary

We aim to acknowledge reports within 72 hours and coordinate a fix and disclosure timeline.
