# Changelog

This file records important user changes.

## 0.2.2 — 2027-01-02

A compatible release. The public library interface does not change existing functions and exports typed mutation evidence and blacklist loading.

### Added

- Public typed stable mutant IDs, blacklist checksums, mutation evidence, and blacklist loading.
- Mutant schemata compilation for eligible Cargo runs. Mutarust compiles eligible mutants into one test build, prunes uncompilable mutants from compiler error spans to warm fallback verification, and runs compiled test binaries directly.

### Fixed

- Parallel Cargo workers receive private `.cargo-lock` files instead of sharing one build lock ([#216](https://github.com/quality-gates/mutarust/issues/216)).
- Scratch workspace reset uses a root-verified snapshot instead of deleting and recopying the workspace after every mutant.
- Process wait uses event-driven `pidfd_open` on Linux and `kqueue` on macOS instead of polling. Progress reporting stops immediately on a condition variable.
- Source discovery uses one `--no-deps` `cargo metadata` command with local workspace feature resolution and shares parsed ASTs with mutation planning.
- Planning fuses 23 built-in AST mutators into one traversal, pre-checks specialized visitors, reads only lines that touch a mutant, and streams MD5 stable mutant IDs and blacklist checksums directly. See `docs/performance/poll-and-evidence-window.md` and PR #241 for measurements.
- Relative directory prefixes in source filters normalize before matching ([#226](https://github.com/quality-gates/mutarust/pull/226)).
- Updated locked `serde`, `serde_json`, `url`, and `form_urlencoded` patch versions to resolve RustSec advisories and yanked crate warnings.

## 0.2.1 — 2026-09-30

A compatible fix release. The public library interface does not change.

### Fixed

- Workspace copies skip unsupported file-system entries, such as Unix sockets and FIFOs. Mutation runs continue.

## 0.2.0 — 2026-09-26

An incompatible library release. The public `MutationResult` struct has a new required field. Command-line use does not change, except for the new checksum output.

### Fixed

- Each mutant result shows its blacklist checksum on a `Blacklist checksum:` line. `report.json` mutant records include a `blacklistChecksum` field, and the HTML report shows the checksum with the mutant evidence. Before, no output showed the checksum that `--blacklist` accepts ([#198](https://github.com/quality-gates/mutarust/issues/198)).

### Changed

- `MutationResult` has a new public `blacklist_checksum` field. Code that builds a `MutationResult` value must set it.

## 0.1.10 — 2026-09-26

A compatible release. The public library interface does not change existing functions and exports the new report seam.

### Added

- A shared `Report` trait and `Rendered` enum for report generation.
- `write_all` function to write every requested report and collect all write results.
- `selected_reports` helper to resolve active report writers from configuration flags.
- Exported report types: `FullJsonReport`, `SummaryJsonReport`, `HtmlReport`, `AgenticJsonReport`, `GitlabReport`, and `GithubAnnotations`.
- `run_for_test` test execution helper in the execution module.

### Changed

- Report generation runs through the unified report seam. If a report write fails, the command still attempts all remaining reports before exit.
- Escaped-mutant filtering and JSON serialization helpers are unified across report implementations.

## 0.1.9 — 2026-09-20

A compatible fix release. The public library interface does not change.

### Fixed

- Source filters traverse associated items in impl and trait blocks for cfg and test ranges.
- Associated items marked `#[cfg(test)]` count as unit tests for `skip_without_test`.
- The `yoke-derive` dependency is pinned to 0.8.2. The 0.8.3 version needs a newer compiler than Rust 1.85 and does not record a minimum Rust version, so fresh downstream resolutions stopped building on 1.85.

## 0.1.8 — 2026-09-11

A compatible fix release. The public library interface does not change.

### Fixed

- Coverage sources from a symlinked temporary path map back to the source workspace.
- Clean suites and mutation workers isolate Cargo workspaces that share a layout root.
- Mutation workers reset workspace files between mutants while retaining Cargo build artifacts.

## 0.1.7 — 2026-09-10

A compatible fix release. The public library interface does not change.

### Fixed

- Isolating `CARGO_HOME` keeps the registry cache, git checkouts, and credentials.
- A test binary that crashes marks a mutant as killed instead of skipped.
- The clean suite and coverage collection timeouts scale with `--timeout-coefficient`.
- Repeated mutation evidence adds location data to maintain distinct stable mutant IDs.

## 0.1.6 — 2026-09-09

A compatible fix release. The public library interface does not change.

### Fixed

- `expression/remove` no longer plans a mutant whose applied text equals the
  source, such as replacing the `true` in `a && true` or the `false` in
  `x || false`. Phantom mutants no longer count as escaped with an empty diff,
  and mutants on different operands keep distinct stable mutant IDs.
- `// mutator-disable-func` on the line before `fn` works after a doc comment.
- `--git-diff-lines` resolves the Git repository from the target path.
- `--git-diff-lines` uses the current branch when `origin/HEAD` is missing.
- Git diff hunk bodies that start with plus prefixes parse as source content.

## 0.1.5 — 2026-09-07

A compatible release. The public library interface does not change.

### Added

- Production `Dockerfile` and development `dev.Dockerfile` for container execution.
- `.dockerignore` to exclude build artifacts, git repository data, and worktrees.

## 0.1.4 — 2026-09-03

A compatible fix release. The public library interface does not change.

### Fixed

- Process management replaces fixed sleep duration loops with adaptive backoff poll intervals.
- Mutation candidate test and configuration overlap checks use binary search over sorted line ranges.
- Mutation evidence diff generation avoids full-file line allocations.
- Source candidate module discovery caches parsed ASTs to avoid multi-pass re-parsing.
- Per-test coverage collection reuses a single build directory across individual test runs.
- Parallel mutation workers share dependency build artifacts read-only with symbolic links instead of duplicating the full target directory.

## 0.1.3 — 2026-08-27

A compatible fix release. The public library interface does not change.

### Changed

- Capped Docker bench (`--cpus=1 --memory=512m --workers 1 --network=none`,
  21-mutant value fixture): wall about **5.09s** versus the 5.46s baseline.
  Cargo child time about 4.89s; Mutarust-owned share about **4%** of wall
  (≤ 5% target). Hand warm `cargo test` after one bool flip about 0.31s.
  Wall stays above 2.73s because remaining time is rustc/Cargo per mutant.

- After a clean Cargo test passes, Mutarust keeps that workspace copy and its
  target directory for the first mutation worker. The first mutant no longer
  starts from a cold Cargo build for that layout.
- Parallel mutation workers each receive a private copy of the clean suite
  build. Workers never share a writable Cargo target directory.
- The default Cargo path runs one `cargo test` per mutant. Compile failures
  are still skipped and test failures are still killed from that single
  command.
- Mutation workers no longer restore and re-read the same source file between
  mutants. The original text stays in memory and only the new mutant bytes are
  written.

### Fixed

- Planning reuses the Cargo workspace description for source candidates in the
  same package. This decreases dry-run planning time for large workspaces.

## 0.1.2 — 2026-08-05

A compatible fix release. The public library interface does not change.

### Fixed

- Mutation workers no longer oversubscribe the host CPU. Each Cargo build gets a
  `-j` limit so worker count times Cargo jobs stays near the logical CPU count.
- Each mutation worker reuses one workspace copy and its Cargo target directory
  across mutants. Later mutants rebuild only the changed crate instead of a full
  cold dependency build for every mutant.

## 0.1.1 — 2026-08-03

A compatible release. The public library interface does not change.

### Added

- License and version badges in `README.md`.
- A test that the packaged `LICENSE` file contains the MIT terms.

### Changed

- Dependency updates: `md5` to 0.8, `syn` to 3, and `toml` to 1.
- The `LICENSE` file now uses the standard MIT header text.

### Fixed

- Match-arm guards are again read correctly. In `syn` 3 a guard is part of the
  pattern. The cleanup mutator missed guard expressions, and the pattern
  recorder wrongly recorded guard bindings as arm bindings.
- Manifest and Cargo configuration files parse again with `toml` 1.

## 0.1.0 — 2026-08-03

First crates.io release.

### Added

- Mutation testing command and public mutator library for Rust.
- Release CI, user documentation site, and optional `githooks/` that mirror
  fast format, Clippy, messrust, and changed-line self-mutation checks without
  automatic activation.
- User guides for install, quick start, commands, configuration, mutators,
  reports, custom mutators, CI, release, and the domain glossary.
- Self-mutation CI workflow that builds the release command, mutates changed
  lines on pull requests, and mutates the approved production scope on main
  with 75 percent total and 80 percent covered-code score gates.
- Workspace copy support for symbolic links required by self-mutation.
- Default exclusion of `#[cfg(test)]` modules from mutation.
- Mutago v2.7.7 parity table and the final two expression mutators
  (`expression/remove`, `expression/error-guard`).
- Working `skip_without_test` and `skip_with_cfg` configuration policies.
- `--html-output` and `--ignore-msi-with-no-mutations` command options.
- Cargo package foundation.
- Installed command smoke test.
- Rust production-source discovery and `--list-files`.
- Public mutator registry and `--list-mutators`.
- `--print-ast` syntax-tree mode and Bash completion for documented options.
- Full `report.json` and compact `mutarust-summary.json` reports.
- Self-contained `mutarust-report.html` and agent-ready `mutarust-agentic.json` reports.
- GitHub Actions warnings and GitLab Code Quality report for escaped mutants.

### Fixed

- `--test-flags` now apply to normal LLVM coverage collection.
