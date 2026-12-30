# Hosted Android benchmarks

Run the Android migration gate workflow on GitHub with suite `debug`, `lint`,
`restore` or `all`. The nightly schedule measures debug on the default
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

Lint compares two pinned engine commits on the same published source and requires
matching reports. Restore compares two pinned engines using the public release
example with separate action cache keys. These manual experiments remain pinned
so future changes to the default branch do not change the candidates.

Only aggregate measurements, per-run numbers and hashes are archived. For debug
and lint, the summary reports median elapsed time and the largest individual
process RSS observed by GNU time, which can understate total concurrent memory.
A time or memory increase over 10% produces a warning. Two alternating pairs
are a screening measurement. Repeat on another runner before attributing a
small change to the engine. Correctness failures stop the run.
