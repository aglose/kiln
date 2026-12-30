# Hosted Android benchmarks

Run the Android migration gate workflow on GitHub with suite `debug`, `lint`,
`lint-reads`, `restore` or `all`. The nightly schedule measures debug on the default
branch. Pull requests run synthetic checks only. Each comparison uses one
fresh GitHub-hosted Ubuntu runner. No credentials or local HomeSafe files
are needed. The source is the published revision named in homesafe_profile.py,
the last one with both Android build definitions.

Debug compares the checked-out Tandoor against the project's Gradle wrapper.
Both get Zulu 21, two workers, a 4 GiB heap and an untimed online dependency
preparation. The same source archive, SDK, wrapper and locked Tandoor inputs
are used for both pairs. Measurements are offline with output caches disabled.
Cold means an empty project output tree with dependencies already available.
Warm repeats the command unchanged. Incremental adds a Kotlin class to core-model.
Each command starts a new process. The gate compares the APKs, checks the added
class and verifies byte parity against a clean Tandoor rebuild after the edit.

Lint compares the branch it is started on with the last commit before lint kept
its results, on the same published source, and requires matching reports. See
[lint that skips](#lint-that-skips). `lint-reads` measures no time. It checks with
strace that everything lint reads decides whether it runs again.
Restore compares two pinned engines using the public release
example with separate action cache keys, so future changes to the default branch
do not change the candidates.

Only aggregate measurements, per-run numbers and hashes are archived. For debug
and lint, the summary reports median elapsed time and the largest individual
process RSS observed by GNU time, which can understate total concurrent memory.
A time or memory increase over 10% produces a warning. Two alternating pairs
are a screening measurement. Repeat on another runner before attributing a
small change to the engine. Correctness failures stop the run.

Suite `tune` compares thread, heap and JIT settings for clean debug and optimized
builds. Its eight jobs run side by side, and each builds with every setting on one
runner, in a rotated order. Every APK must have the same bytes. Compare settings only
within a job: identical builds took from 102 to 190 seconds on different runners.
On four-core runners with 16 GB, against two threads and a 3 GiB heap:

| Settings | Debug, four runners | Optimized, first two runners |
|---|---:|---:|
| 4 threads, 3 GiB | 3 to 10% less time | 10 to 11% less |
| 4 threads, 6 GiB | 5 to 13% less | 17 to 18% less |
| 4 threads, 6 GiB, C2 | 12 to 27% more | 12 to 16% less |

At 6 GiB at least 7.5 GiB of the machine's memory was left. Java's thorough compiler
(C2) shortens R8 itself but costs more in the Kotlin compiler, so C1 stays the default
for a process that builds once.
