# Process wait poll and windowed evidence measurement

## Result

Two changes reduce user wait time. The process wait poll now detects a
finished test command within 5 milliseconds. It detected a finished command
within 100 milliseconds before the change. Evidence generation now reads
only the source lines that touch a mutation. It copied and split the full
source text for each mutant before the change.

## Method

All runs used Rust 1.85.1 in a `rust:1.85-slim` container with a limit of
2 CPUs and 2 GiB. The container had no network for user runs. The host load
rose sharply after 20:33, so later wall times have more noise. Instruction
counts do not depend on host load.

For the custom command sample, a crate has 30 functions and one test file.
It generates 210 mutants. The command is `mutarust --exec true .`.

For the Cargo sample, the same crate runs with `mutarust --workers 2 .`.

For the large source sample, one source file has 1600 lines and 400
functions. It generates 6000 mutants. The command is `mutarust --dry-run .`.

## Measurements

Custom command sample, wall time for 210 mutants:

| Build | Runs in milliseconds |
| --- | --- |
| Before | 1825, 1890, 1928 |
| After | about 730 to 762 |

Cargo sample, wall time for 210 mutants at 2 workers:

| Build | Runs in seconds |
| --- | --- |
| Before | 45.4, 47.0 |
| After | 44.7, 45.4 |

The Cargo difference is within run-to-run noise. Cargo test runs last
much longer than the poll interval, so the poll change does not change
Cargo time in a clear way. The poll change helps short custom commands.
It shows no Cargo regression in these runs.

Large source sample, wall time for 6000 mutants:

| Build | Runs in milliseconds |
| --- | --- |
| Before | 388, 360, 361 |
| After | 140, 111, 117, 121, 112 |

Callgrind instruction count for the large source sample fell from
5,670,799,814 to 1,139,805,955. The count excludes Cargo subprocesses.

Mutarust on its own source generates 4438 mutants. The dry run took
817 to 883 milliseconds before the change and 397 to 465 milliseconds
after the change.

The output did not change. Sorted output for 210 mutants and for 6000
mutants matched byte for byte between the old and new builds. The library
tests and the evidence and execution tests pass. One clippy finding in
`tests/execution_public.rs` exists at the base commit under Rust 1.85.1
and is not part of this change.
