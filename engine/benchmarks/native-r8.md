# Experimental project-built R8 on clean optimized APKs

Keep the JVM as the default. Training an image for a single job is a loss.
The [private builder](../BINARIES.md#experimental-private-r8-for-optimized-apks)
is for controlled experiments on a project with many fresh builds between
changes to its lock or worker. It does not publish a binary. These results
do not cover bundles, split APKs, local edits or release signing pipelines.

The jobs follow the [clean race](../HOSTED-BENCHMARKS.md#clean-race)
with downloads present and fresh outputs and derived libraries. Each round
runs tuned Gradle, the unchanged JVM engine and the candidate on one GitHub
Ubuntu 24.04 runner with four processors and 16 GB. The order reverses each
round and between runners. Memory is the largest sampled drop in available
system memory for each build. Setup is separate from the timed builds.
The two runners used different JVM revisions and different native code.
Compare within each job. HomeSafe's Gradle task includes a Compose stability
analyzer missing from this optimized Tandoor workload. KotlinConf has no
such difference.

## Against the JVM thresholds in #135

The [second race](https://github.com/aglose/tandoor/actions/runs/53021691080)
kept the [#135](https://github.com/aglose/tandoor/pull/135) control at
`0d2e46b` and the candidate at `f577409`. The candidate checks a separately
pinned manifest and program, starts R8 only for shrink, stages outputs and
falls back to Java if the native worker fails. A fallback fails the race.
Both workers use the project's locked D8 and R8 jars. The worker source
updates, pipe timeout fix and explicit runtime check for a missing resource
log came after timing. The timed jobs already checked log presence.

| App and runner | Round | Gradle s | JVM s | Native s | Gradle MiB | JVM MiB | Native MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| [KotlinConf · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208895) | 1 | 190.374 | 116.085 | 79.286 | 4732 | 3026 | 4312 |
| [KotlinConf · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208895) | 2 | 189.284 | 116.759 | 76.12 | 4683 | 3069 | 3605 |
| [KotlinConf · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208895) | 3 | 190.883 | 117.296 | 76.558 | 4665 | 2972 | 3926 |
| [HomeSafe · EPYC 7763](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208632) | 1 | 531.109 | 325.58 | 260.971 | 10099 | 4843 | 5117 |
| [HomeSafe · EPYC 7763](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208632) | 2 | 527.952 | 327.429 | 256.223 | 9871 | 4938 | 4870 |
| [HomeSafe · EPYC 7763](https://github.com/aglose/tandoor/actions/runs/53021691080/job/164176208632) | 3 | 530.788 | 324.03 | 254.885 | 9977 | 4866 | 5806 |

Setup includes tracing, compiling twice with GraalVM 25.0.4, training and
checking the final image against two fresh JVM builds. Break-even divides this
time by the difference between median JVM and native build times and rounds up.
It excludes storage, transfer and the separate engine build. A new lock,
variant, module, tool, worker source or builder requires a new image and pin.

| App | Gradle median s | JVM median s | Native median s | JVM shrink s | Native shrink s | Savings per pair vs JVM | Setup s | Builds to break even |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| HomeSafe | 530.788 | 325.580 | 256.223 | 186.813 | 119.241 | 19.8–21.7% | 3,058.6 | 45 |
| KotlinConf | 190.374 | 116.759 | 76.558 | 78.805 | 38.675 | 31.7–34.8% | 1,561.7 | 39 |

HomeSafe peak memory increased by 868 MiB over the JVM. Even on this uneven
comparison, a 75% reduction needs another 123.526 s, more than the median
native shrink duration. The remaining work includes Kotlin compilation and
packaging. The signed APK, mapping, `r8.json`, profiles and all 55 warnings
matched. Of 8,956 entries compared including diagnostics, only the contents
of the raw `r8/resources.txt` differed. It was present in all six builds and
also varied between repeated JVM controls.

KotlinConf peak memory increased by 1,243 MiB over the JVM. All 1,491
entries matched, including three warnings and the unsigned release APK. A
separate test made the worker exit after writing partial files. The subsequent
JVM retry matched the control and left no extra files. The median build took
59.8% less time than Gradle. Reaching 25% of Gradle time would require another
28.965 s off the 76.558 s median.

The comparison includes the entire APK, shrink reports, profiles and warnings,
as well as the remaining build outputs and derived dex files. It excludes
engine bookkeeping such as PIDs, timings, incremental state and build logs.
No measured native build needed a JVM retry. HomeSafe used R8 9.6.0-alpha16
and KotlinConf used 9.3.28.

## Earlier strict prototype

The [first comparison](https://github.com/aglose/tandoor/actions/runs/52992107150)
used `99a8cec` as the JVM control before #135. The first HomeSafe job failed
its raw byte test. The only difference in 8,956 entries was the same
[resource shrinker log](../CI.md), including both repeat JVM builds. The
second race used the #135 checker. It still compares all bytes, requires the
log to exist when it varies and rejects a difference seen only on native.
KotlinConf matched all 1,491 entries including diagnostics in the first race.

| App and runner | Round | Gradle s | JVM s | Native s | Gradle MiB | JVM MiB | Native MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004283) | 1 | 181.195 | 117.255 | 77.67 | 4755 | 3234 | 3872 |
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004283) | 2 | 181.364 | 118.217 | 75.372 | 4807 | 3083 | 4078 |
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004283) | 3 | 181.813 | 119.592 | 75.649 | 4731 | 3205 | 3814 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004640) | 1 | 370.468 | 236.956 | 188.751 | 9373 | 4308 | 5355 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004640) | 2 | 376.156 | 239.762 | 191.634 | 10275 | 4973 | 5145 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/52992107150/job/164077004640) | 3 | 367.488 | 236.612 | 192.311 | 9076 | 3985 | 4996 |

The first runner spent 1,639.0 s on HomeSafe and 1,255.9 s on KotlinConf
to build and train each program. This excludes the separate final validation
added for the second runner. HomeSafe took 236.956 → 191.634 s, a saving
of 18.7–20.3% per pair. KotlinConf took 118.217 → 75.649 s, a saving of
33.8–36.7%. Both are prototype measurements.

## Why the earlier programs failed

A program with incomplete reflection metadata omitted fields in `r8.json`.
An [earlier strict run](https://github.com/aglose/tandoor/actions/runs/52986760832)
finished its workflow but failed all four native shrink attempts across
the two tool versions. The XML input factory service lookup was missing
from the registered resources. Running the JVM fallback could mask these
failures in a timing test.

The working builder records that XML service lookup and scans the locked
jars for R8 metadata types, classes with runtime annotations on fields and
implementations. This covers classes that a single tracing build does not
visit. It keeps exact reachability checks and exits the worker on missing
registrations. The engine retries on Java. Validation rejects any such
fallback or a change in any file or diagnostic outside the documented log
variation.
