# Clean debug builds with a private D8

Use the [project builder](../BINARIES.md#private-d8-for-clean-debug-builds) only
when many clean debug builds can share one trusted image. Compiling a new image
in each job costs much more than it saves. A worker source change, including a
change to `Dex.java`, invalidates the image even with the same locked D8.
Count only builds **between** rebuilds when deciding whether training pays.

For HomeSafe, use the [matched stability builds](#matched-homesafe-stability-builds)
to compare against Gradle. In the older debug runs, only Gradle ran the
Compose stability analyzer.

The two [clean race](../HOSTED-BENCHMARKS.md#clean-race) projects use their
own locked tools. HomeSafe uses R8 9.6.0-alpha16 and KotlinConf uses 9.3.28.
Every timed build starts with downloads and a fresh source tree on a four-CPU
16 GB GitHub Ubuntu 24.04 runner. The order reverses every round. Memory is the
largest sampled drop in system available memory during the build, in MiB.
Setup includes tracing, both GraalVM 25.0.4 image
compilations, training and checking two fresh debug builds. Break-even is the
setup time divided by the difference between median JVM and native wall time,
rounded up. It excludes storage and transfer. There is no binary distribution.

The jobs compare the complete APK, dex and class files, graphs, reports and
warnings after each timed Tandoor build. The comparison omits bookkeeping
and compares store files by name below their cache key and by SHA-256, counting
duplicates. The builder also checks full store paths against the identical
engine with native execution disabled. A program failure invalidates the run.
A D8 warning discards that request's output, including any graph, and repeats
that request on the JVM. Those retries count towards wall time.

## Matched HomeSafe stability builds

The [two-runner experiment](https://github.com/aglose/tandoor/actions/runs/53068319495)
ran `:androidApp:assembleDebug` at HomeSafe `5c903fa` with the analyzer enabled
on all three engines. It compared tuned Gradle with the shared Kotlin compiler
at `7837b77` and the same revision with private D8 and the pipe deadline
([experiment source](https://github.com/aglose/tandoor/commit/9adc827)).
These timings predate the Java worker source updates described below.

Native D8 finished first in all six rounds. The median of the within-round
time reductions was **14.1% against JVM D8** (12.1–14.8%) and **48.3% against
Gradle** (43.5–49.6%). No round reached the 75% goal.

Each triple lists **Gradle / JVM / native**. The JVM ran second in each round.
CPU time measures busy seconds across the host, excluding idle and I/O wait.

| Runner | Round | Started first | Wall s | Memory MiB | Host CPU s |
|---|---:|---|---:|---:|---:|
| [Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53068319495/job/164329644670) | 1 | Gradle | 213.715 / 126.925 / 110.286 | 6838 / 4768 / 6978 | 709.7 / 469.7 / 390.2 |
| Xeon 6975P-C | 2 | Native | 214.433 / 126.365 / 109.034 | 6745 / 4869 / 6746 | 705.9 / 466.1 / 384.9 |
| Xeon 6975P-C | 3 | Gradle | 212.500 / 125.336 / 107.194 | 6620 / 4941 / 7037 | 705.1 / 461.6 / 379.1 |
| [EPYC 9V45](https://github.com/aglose/tandoor/actions/runs/53068319495/job/164329645149) | 1 | Native | 172.979 / 111.217 / 97.742 | 6689 / 5015 / 7055 | 570.4 / 410.7 / 343.8 |
| EPYC 9V45 | 2 | Gradle | 172.252 / 106.739 / 91.244 | 6720 / 5343 / 7127 | 568.4 / 392.6 / 320.5 |
| EPYC 9V45 | 3 | Native | 175.290 / 106.404 / 90.699 | 6803 / 5691 / 6809 | 576.5 / 392.0 / 317.5 |

On each runner, all nine builds agreed on the findings in 11 stability reports.
The six Tandoor builds matched byte for byte across the 11 raw reports and
17,249 build and store files, including the signed APK. Ordered warnings
matched too. Each native build completed 268 requests without a retry or
fallback. The Gradle comparison checks APK compatibility and analyzer findings.

| Runner | Median wall s (Gradle / JVM / native) | 25% of Gradle s | Further cut needed s | Setup s | Builds to break even |
|---|---:|---:|---:|---:|---:|
| Xeon 6975P-C | 213.715 / 126.365 / 109.034 | 53.429 | 55.605 | 1,088.73 | 63 |
| EPYC 9V45 | 172.979 / 106.739 / 91.244 | 43.245 | 47.999 | 872.71 | 57 |

Compared with JVM D8, the maximum memory drop increased by 2,096 MiB on
Xeon and 1,436 MiB on EPYC. Median host CPU time with native D8 was 384.9
and 320.5 s. Even with all four CPUs busy, the target allows only 213.7 and
173.0 CPU seconds respectively. That suggests cutting CPU work is necessary.
The host totals alone cannot isolate D8's share from Kotlin and other work.

## With the shared Kotlin compiler

The [second runner](https://github.com/aglose/tandoor/actions/runs/53016387842)
adds D8 to [the shared Kotlin compiler](https://github.com/aglose/tandoor/pull/139)
at `7837b77`. Gradle uses the same best settings as the clean race. This is a
different JVM control from the first runner, so the rows are reported separately.

| App and runner | Round | Gradle s | JVM s | Native s | Gradle MiB | JVM MiB | Native MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500497) | 1 | 119.641 | 53.977 | 43.524 | 3810 | 3346 | 4284 |
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500497) | 2 | 123.866 | 53.482 | 41.606 | 4248 | 3383 | 4104 |
| [KotlinConf · Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500497) | 3 | 119.756 | 53.726 | 41.724 | 3896 | 3371 | 4349 |
| [HomeSafe · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500912) | 1 | 236.231 | 136.092 | 119.946 | 6657 | 5576 | 6783 |
| [HomeSafe · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500912) | 2 | 238.683 | 135.69 | 116.478 | 6676 | 5646 | 6926 |
| [HomeSafe · EPYC 9V74](https://github.com/aglose/tandoor/actions/runs/53016387842/job/164158500912) | 3 | 236.704 | 137.155 | 115.414 | 6736 | 5423 | 6856 |

| App | JVM median s | Native median s | Savings per pair | Completed / warning retries per build | Setup s | Builds to break even |
|---|---:|---:|---:|---:|---:|---:|
| HomeSafe | 136.092 | 116.478 | 11.9–15.9% | 268 / 0 | 1,146.28 | 59 |
| KotlinConf | 53.726 | 41.724 | 19.4–22.3% | 217 / 5 | 850.10 | 71 |

All files and warnings matched in every pair. The maximum memory drop rose
from 5,646 to 6,926 MiB on HomeSafe and from 3,383 to 4,349 MiB on KotlinConf.
These runs use one machine per app with the new JVM settings. Do not pool the
two controls or project the benefit to incremental builds or small runners.

KotlinConf's median of 41.724 s was 65.2% below Gradle's 119.756 s. A 75%
reduction would require 29.939 s, another 11.785 s less. D8 still shares the
four CPUs with Kotlin and five warning-producing requests run again on the JVM.

**HomeSafe's debug workloads differ.** Gradle also runs the Compose stability
analyzer. This Tandoor debug case leaves it out. The median is 116.478 s against
236.704 s, but this cannot establish a reduction on the same work. The Gradle
row for round three comes from the job's printed measurements. Its artifact
was written before that last Gradle build. No build was repeated to fill it in.

## Before the shared Kotlin compiler

The [first runner](https://github.com/aglose/tandoor/actions/runs/53009547814)
compared to `99a8cec` and ran the example's protocol, failure and tampering
tests. It did not time Gradle. All 17,249 HomeSafe files and 2,573 KotlinConf
files matched in each round. All warnings matched. No worker failed.

| App and runner | Round | Gradle s | JVM s | Native s | Gradle MiB | JVM MiB | Native MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| [KotlinConf · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135620056) | 1 | – | 44.77 | 38.634 | – | 3314 | 3726 |
| [KotlinConf · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135620056) | 2 | – | 45.131 | 36.698 | – | 3358 | 4099 |
| [KotlinConf · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135620056) | 3 | – | 44.618 | 36.523 | – | 3237 | 4143 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135619787) | 1 | – | 139.46 | 124.513 | – | 6552 | 6909 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135619787) | 2 | – | 137.704 | 121.579 | – | 6513 | 6795 |
| [HomeSafe · Xeon 6975P-C](https://github.com/aglose/tandoor/actions/runs/53009547814/job/164135619787) | 3 | – | 137.961 | 122.26 | – | 6483 | 6975 |

| App | JVM median s | Native median s | Savings per pair | Completed / warning retries per build | Setup s | Builds to break even |
|---|---:|---:|---:|---:|---:|---:|
| HomeSafe | 137.961 | 122.260 | 10.7–11.7% | 268 / 0 | 1,107.71 | 71 |
| KotlinConf | 44.770 | 36.698 | 13.7–18.7% | 217 / 5 | 663.77 | 83 |

## Worker changes after timing

The [worker refresh](https://github.com/aglose/tandoor/actions/runs/53033228144/job/164214540657)
tested the metadata replay change from `9386118` together with the proposed
`Tools.java` and `D8Tool.java` changes from `73b68c1`. It used the same locked
D8 9.3.28 throughout. It substituted the old `Dex.java`, `Tools.java` and
`D8Tool.java` source fingerprints one at a time. Each stale program was refused
before launch and the JVM made the expected files and warnings. A fresh
project-built image completed four requests, retried Kotlin metadata warnings
on the JVM and matched all 24 fixture files and warnings. The failure and
tampering checks passed again.

This integration check includes a deadline for blocked writes to a native
worker. Only the matched stability runs include that deadline. None of the
timed rows measure performance on the refreshed Java worker.

## What failed validation

An [earlier worker](https://github.com/aglose/tandoor/actions/runs/53000131679)
made matching files but different diagnostics on KotlinConf. Its D8 reports
exceptions while rewriting Kotlin 2.5 metadata. Their stack traces depend
on the runtime. [Repeating those requests on Java](https://github.com/aglose/tandoor/actions/runs/53004632440)
still changed line numbers when the Java worker itself was edited. That attempt
took 43.149 / 37.271, 43.331 / 36.244 and 43.364 / 35.665 s, with peak memory
3,383 / 4,181 MiB. It failed the warning check against the control. The checked
builder specializes only temporary copies of the Java binding for the image.

## Earlier prototype

The initial screen used the [one-shot worker prototype](https://github.com/aglose/tandoor/commit/3a3b7a0)
with locally available programs from [the strict build](https://github.com/aglose/tandoor/actions/runs/52965848610).
These are clean debug builds with downloads present and a fresh checkout,
four CPUs and the same Gradle settings as the [clean race](../HOSTED-BENCHMARKS.md#clean-race).
Each row gives wall time in seconds and the largest sampled drop in available
memory in MiB. Runs alternate order within each runner. The first HomeSafe
job finished before that workflow was stopped to avoid testing a faulty R8.
[The other three jobs](https://github.com/aglose/tandoor/actions/runs/52978102392)
continued with the same D8 programs.

| App | Runner | Round | Gradle | JVM | D8 program | Gradle MiB | JVM MiB | Program MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| HomeSafe | [1, Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52971829834/job/164012265931) | 1 | 246.181 | 162.031 | 144.595 | 6827 | 6562 | 6734 |
| HomeSafe | [1, Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52971829834/job/164012265931) | 2 | 246.197 | 164.036 | 142.988 | 6799 | 6519 | 6915 |
| HomeSafe | [1, Xeon 8573C](https://github.com/aglose/tandoor/actions/runs/52971829834/job/164012265931) | 3 | 245.549 | 161.985 | 142.140 | 6654 | 6564 | 6886 |
| HomeSafe | [2, EPYC 9V45](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572447) | 1 | 201.739 | 128.953 | 112.652 | 6815 | 6464 | 7314 |
| HomeSafe | [2, EPYC 9V45](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572447) | 2 | 207.352 | 131.481 | 111.637 | 6743 | 6547 | 6948 |
| HomeSafe | [2, EPYC 9V45](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572447) | 3 | 189.574 | 124.023 | 103.999 | 6747 | 6547 | 6716 |
| KotlinConf | [1, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572432) | 1 | 134.659 | 68.738 | 48.368 | 4126 | 3188 | 3126 |
| KotlinConf | [1, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572432) | 2 | 128.407 | 67.727 | 45.784 | 4224 | 3276 | 2922 |
| KotlinConf | [1, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572432) | 3 | 132.030 | 68.057 | 45.528 | 3754 | 3270 | 3041 |
| KotlinConf | [2, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572492) | 1 | 137.041 | 68.714 | 49.513 | 4302 | 3235 | 2828 |
| KotlinConf | [2, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572492) | 2 | 134.034 | 69.862 | 47.702 | 4160 | 3138 | 3050 |
| KotlinConf | [2, EPYC 7763](https://github.com/aglose/tandoor/actions/runs/52978102392/job/164034572492) | 3 | 138.721 | 70.500 | 47.901 | 4162 | 3275 | 2903 |

Across the six HomeSafe pairs the medians were 226.5, 146.7 and 127.4 s.
The program saved 10.8–16.1% per pair against the JVM. It still needed
14.2 s less to halve Gradle's time. KotlinConf took 134.3, 68.7 and 47.8 s,
saving 27.9–33.1% per pair against the JVM. The largest observed increase
in peak memory across all HomeSafe runs was 750 MiB when comparing maxima.
Small machines stay on the JVM.

These measurements cover the prototype. Its test compared APK entry names,
sizes, compression methods and CRCs outside the signature, and checked that
the process started. It could miss a native request that Java repeated.
It did not test the cost of producing a program. The private builder instead
compares the signed APK, every dex file, graphs and warnings, and rejects
any native failure during validation.
