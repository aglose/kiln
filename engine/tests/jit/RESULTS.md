# Kotlin compiler checkpoints stay experimental

Do not use these images in builds. The first prototype retained training paths,
failed when the tool jars moved and warmed D8 as well as Kotlin for debug.
No release, cache action, normal worker or compiler policy is changed by this
experiment. Neither probe uploaded an image. They ran on GitHub-hosted Linux
x86-64 in an empty environment with only the generated fixture, local paths,
locale and CPU settings passed to the training JVM.

## What the earlier whole builds measured

[Debug](https://github.com/aglose/tandoor/actions/runs/52958413971) and
[the other cases](https://github.com/aglose/tandoor/actions/runs/52962851162)
used HomeSafe as the target and KotlinConf as the public training app.
The reverse experiment is excluded. The reference was main at `e1751c5`
with the measurement hooks disabled. A was the *original* shared C2 trial
with a 40-byte inlining threshold, before the fourfold tier-4 thresholds
of `af723ab`. B used a restored Zulu worker in place of a cold Temurin one.
Debug and stability trained D8 for five rounds as well as Kotlin for twelve.
The changes below cannot be attributed to Kotlin alone.

One hosted runner per case with four CPUs, downloads present, no action
cache. Medians in seconds include decompression and restore, but exclude
training, packing and transfer. Memory is the maximum drop in available
memory sampled every 250 ms, in MiB. A dash means no separate A arm ran.

| Case | Main | Cold A | Restored B | B vs main, paired median | B vs A, paired median | Peak MiB, main / A / B |
|---|---:|---:|---:|---:|---:|---|
| Debug | 212.315 | 192.362 | 139.316 | -34.4% | -27.6% | 6465 / 5542 / 6488 |
| Stability | 174.141 | 148.204 | 116.321 | -33.2% | -21.5% | 6123 / 5838 / 7724 |
| Lint | 181.985 | — | 166.227 | -8.7% | — | 10083 / — / 9823 |
| Optimized | 329.105 | — | 304.499 | -7.5% | — | 4986 / — / 5346 |

Each row below gives every measurement in one round. The builds ran in the
indicated order. Each cell gives wall seconds and peak MiB.

| Case and round | Order | Main | Cold A | Restored B | B vs main | B vs A |
|---|---|---|---|---|---:|---:|
| Debug 1 | main A B | 212.315 / 6465 | 192.362 / 5542 | 139.316 / 6488 | -34.4% | -27.6% |
| Stability 1 | B A main | 173.955 / 6056 | 151.001 / 5503 | 116.275 / 7724 | -33.2% | -23.0% |
| Stability 2 | main A B | 174.326 / 6123 | 145.406 / 5838 | 116.367 / 6434 | -33.2% | -20.0% |
| Lint 1 | main B | 180.240 / 10083 | — | 165.697 / 9823 | -8.1% | — |
| Lint 2 | B main | 183.729 / 9201 | — | 166.757 / 9562 | -9.2% | — |
| Optimized 1 | B main | 329.430 / 4378 | — | 304.931 / 5262 | -7.4% | — |
| Optimized 2 | main B | 328.780 / 4986 | — | 304.067 / 5346 | -7.5% | — |

| Case | Train (s) | Checkpoint and pack (s) | Packed / raw MB |
|---|---:|---:|---:|
| Debug | 372.9 | 7.6 | 118.3 / 668 |
| Stability | 307.1 | 7.1 | 117.1 / 660 |
| Lint | 100.9 | 5.5 | 101.4 / 557 |
| Optimized | 134.1 | 6.8 | 100.9 / 564 |

All historical [comparisons](https://github.com/aglose/tandoor/blob/4ea6af256a7de91eb9e3c3aa1ac8969bc8a05658/engine/tests/jit/pairs.py)
matched on their recorded digests of classes, metadata, dex, warnings, APKs
and reports where applicable. The old comparator truncated its digests and
did not require nonempty sets or compare mapping.txt. It did not separately
time unpacking. The stricter [comparator](parity.py) and its [negative tests](test_parity.py)
cover those missing output checks for future runs. They cannot establish
parity for files that the old runs discarded.

This screen cannot establish half of Gradle's time. It lacks same-runner
Gradle controls, repeated runners, small-machine coverage and the new cold
policy. The [clean race](../../HOSTED-BENCHMARKS.md#where-tandoors-time-goes)
also puts about half of lint in lint itself and about 60% of the optimized
APK in R8, outside Kotlin. A faster Kotlin compiler alone leaves that work.

## Synthetic isolation and relocation

Both probes used Kotlin 2.5.0, a checksum-pinned Zulu 21 CRaC JDK, a 6 GiB
heap, a 40-byte inlining threshold and the same fourfold tier-4 thresholds
as the large debug cold candidate. There were no D8 requests. The only
training input was a generated Kotlin file. Unique non-sensitive markers
distinguished its filename, class name, string literal and location.
The byte scan searched the raw checkpoint for UTF-8 and UTF-16LE. A miss
does not rule out other encodings, fragments or reachable compiler state.

[The original reader](https://github.com/aglose/tandoor/actions/runs/52988427755)
left the generated filename and training directory in the 254.79 MB image
(46.85 MB compressed). Neither the symbol nor the literal was found.
The worker retained a compiler chain and a loader. Its Java working directory
differed from that of the new launcher. With absolute source and output paths,
the generated target matched cold class files, metadata and warnings on both
successful restores. Moving the jar directory prevented the first ping.

| Control | SHA checks (s) | Unpack (s) | Restore through ping (s) |
|---|---:|---:|---:|
| Changed working directory | 0.030 | 0.228 | 0.043 |
| Training directory removed | 0.030 | 0.230 | 0.046 |

These timings describe only the synthetic image. They cannot be substituted
for the larger whole-build images above.

### The reader fix did not isolate the checkpoint

[The second job](https://github.com/aglose/tandoor/actions/runs/52989415232)
ran [a regression](RequestRetention.java) and a [test launcher](CheckpointTraining.java)
without changing either production Java file. The original reader still
held the prior filename after it read the shorter checkpoint request.
The isolated launcher read its training request from a separate file, completed
three ordinary Kotlin compilations, closed and removed the file and only
started the normal worker after restore. The weak reference to the training
buffer cleared before checkpoint and stayed clear after restore.

**Serialized bytes.** The second image still contained the generated
filename, class name and working directory. The literal was not found.
This rules out treating the checkpoint as free of project data. It does
not show that a live compiler could read the symbol after restore. The
different marker hits across jobs also make a single negative scan weak
evidence of isolation.

**Live state.** One Kotlin toolchain and one class loader were still
registered. Java's `user.dir` was the training directory in every successful
handshake. With a new working directory, the OS working directory and the
identity check for the relative input agreed with the new directory. But
`Path.toAbsolutePath()` resolved both the relative source and the destination
differently from the expected paths. Removing the old directory made no
difference. Even within one runner, a relative path could mean different
things to different parts of the compiler.

| Generated test | Route before compilation | Classes, metadata and diagnostics vs cold |
|---|---|---|
| Same working directory and tools | Restore | Equal |
| Different directory, same input name but different contents | Cold | Equal |
| Wrong expected digest | Cold | Equal |
| Restore from a missing directory | Cold | Equal |
| Original directory moved away | Cold | Equal |
| Tool jars moved | Cold | Equal |

The probe checked output under the requested relative directory and checked
that the different-directory case left no output in the previous directory.
The 261.44 MB image compressed to 46.16 MB. Compilation and checkpoint took
5.285 s. For the one successful warm path, tool and image verification took
0.068 s, unpacking 0.171 s and restoring through the first ping 0.046 s.
The probes did not measure whole-build memory or speed. Only the historical
screen above did.

**Decision.** Reject a project opt-in and distribution. Stop before running
more real-project builds. The new cold policy vs restored Kotlin alone,
a same-runner Gradle control and optimized mapping parity remain unmeasured.
These tests do not justify using any of the historical gains in a forecast.

### How to interpret the fallback

The [probe](boundary.py) has one locally created image. It checks the
ordered paths and SHA-256 digests of the tool jars, compressed image and
engine file against values kept in that job's memory. It unpacks into a
private temporary directory and waits for a bounded readiness check before
submitting a compilation. On a mismatch, the process must be discarded
before a fresh JVM reads any work. Retrying after dispatch could leave
partial outputs or repeat plugin side effects.

These checks are insufficient for reuse across jobs. A candidate would need
an independent trusted producer and authenticated manifest covering the
engine, exact worker bytes and classpath order, JDK and native libraries,
all compiler and plugin bytes, startup options, heap and thread limits,
CPU features, architecture, tool paths, working directory and environment.
A digest stored beside a replaceable image cannot establish who made it.
The CPU mask and register check in this probe do not test cross-machine
restore. A machine outside a tested configuration must stay cold.

Only isolated, generated training inputs could be considered. Even a
trusted project-local producer must keep credentials, sources, reports,
signing material and per-build state out of the checkpoint. A separate
reader cannot close compiler registries or prove that every plugin is
stateless. Clearing their classloaders can also discard the optimized code
being measured. Never accept a checkpoint from a pull request. Never restore
one in a release or signing job. Existing [engine verification and release
rules](../../CI.md#compiled-outputs) remain in force.
