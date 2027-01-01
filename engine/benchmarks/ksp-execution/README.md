# DuckDuckGo KSP execution

**Decision.** Leave the worker defaults and processor inputs unchanged. The
JIT settings failed exact diagnostic comparison, and changing resolver
strategy can alter generated files. This is evidence from earlier revisions.
It does not measure the integrated main branch at 47668f2.

## Why the first signature changed

[Host 0 of the stack race](https://github.com/aglose/tandoor/actions/runs/52994076819/job/164096403842)
started each session with a new server, primed Kotlin on a real app body edit,
then timed a second body edit, its undo and a signature change.
Here the first column includes the usually excluded priming edit. Each row gives
the median over five sessions in seconds. The KSP sum and app wall sum include
all four edits, excluding the intervening no-op. They are medians of the sums.
The undo on the old revision restored KSP files.

| Revision | Prime KSP | Body KSP | Undo KSP | Signature KSP | KSP sum | App wall sum |
|---|---:|---:|---:|---:|---:|---:|
| 99a8cec | 18.765 | 11.921 | 0.023 | 5.721 | 35.527 | 162.959 |
| c182c62 (#122) | 0 | 0 | 0 | 18.234 | 18.234 | 204.094 |
| 1117a70 | 0 | 0 | 0 | 18.469 | 18.469 | 203.715 |
| ea39cd4 | 0 | 0 | 0 | 18.058 | 18.058 | 121.070 |

App signature KSP went from the third execution to the first after #122.
The first KSP invocation cost 17.422–19.172 s on 99a8cec and 17.806–18.474 s
on c182c62. On all five runs the change made the signature itself slower.
The first call cost accounts for that shift. Running additional processors on
the preceding body edits would forfeit the earlier savings. Kotlin compilation
also changed independently, so KSP alone cannot explain the wall time.

[Per-session timings](host0.csv) include the setup edit for each Tandoor
revision. In this same race, median app signature time on ea39cd4 was 49.82 s
against 84.81 s on Gradle. For a 75% elapsed reduction it would need to be at
most 21.20 s. Low signature was 31.15 s against 28.18 s, with a target of
7.05 s. Combined-stack edits and the isolated KSP probes use different commit
bases and runners. Compare settings within each run only.

## Where the requests spent time

[Instrumented job](https://github.com/aglose/tandoor/actions/runs/53029184643)
on f6edb8a with [measurement hooks](https://github.com/aglose/tandoor/commit/94e4abb).
Pinned public DuckDuckGo playDebug at ab60c8c, three workers, 6 GiB heap, action
cache off. Here the server built the initial app before the edits, so the
compiler was already loaded. This is a cost breakdown on one runner. The
callback wrappers and stack sampler add overhead. All numbers are elapsed
seconds unless specified. Parallel calls overlap.

| Case | Wall | KSP steps | KSP calls | Inside worker | Processor process() | Provider discovery | Provider inspection | Peak tree RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| App signature | 109.827 | 20.872 | 1 | 20.735 | 16.501 | 0.001 | 0.015 | 7003 |
| Middle signature | 98.560 | 9.841 | 2 | 9.630 | 6.953 | 0.001 | 0.011 | 7543 |
| Low signature | 43.216 | 60.906 | 60 | 59.301 | 45.884 | 0.020 | 0.279 | 8657 |

The app request had 886 Kotlin source paths and 580 library entries. The
same processor loader identity appeared throughout the edits. The low edit ran
1,082 process callbacks across 60 KSP invocations and four loader identities.
Processor creation and finish together cost under 0.1 s across the low edit.
Consequently neither caching provider instances nor omitting provider discovery
would recover meaningful time. Both would add risks for stateful processors.

The shared annotation map was on 651 sampled app stacks and 1,509 low stacks.
This work is charged to the first provider to query annotations. Its callback
time is not exclusively work by that provider. The JVM compilation counter
rose 49.496 s during the app request, including concurrent compilation threads.
It cannot be subtracted from wall seconds.

The APK after the low edit matched the independently rebuilt signed APK. This
profiling job failed an additional file check. Its recursive search included
both live generated outputs and the incremental build's ksp-previous/ksp
undo copies. Those have no clean counterparts. The corrected settings screen
below excludes undo storage. The first job cannot establish generated-file
parity by itself.

[Per-invocation measurements](worker.csv) use microseconds for the worker
counters. The loader column is a JVM identity hash. The sampler slept 15 ms
between stack inspections and counted each method name at most once per
inspection. Initial app setup for this instrumented run took 515.294 s and
6,161 MiB peak, including 87 KSP calls. The final offline clean rebuild took
441.241 s with 87 KSP calls. The unchanged build ran no KSP and took 0.629 s.

## Rejected resolver change

The [JVM-only fixture](Resolution.java) writes each declaration's name in
the order returned by getSymbolsWithAnnotation. Run `bash run.sh` with the
listed jars present in the Tandoor store. With both KSP 2.3.12 and 2.3.16,
the default resolver generated `x,second,x` while experimental PSI resolution
generated `x,x,second`. The resource differs byte for byte even without Java
sources, aliases or generated source rounds. A generic engine cannot change
annotation strategy and preserve all processors' results.

## KSP-only JIT settings

The [first screen](https://github.com/aglose/tandoor/actions/runs/53033714967)
used f6edb8a and the [same engine binary](https://github.com/aglose/tandoor/commit/0e697d5)
for both arms. Each arm copied the same initial build, started a fresh server,
ran an offline unchanged build, primed on an app body edit, made a second body
edit and undid it before changing signatures. All builds used the public
DuckDuckGo revision and resource limits above. The initial build took 490.367 s,
87 KSP calls and 7,677 MiB peak.

| Setting | Prime wall | App body | Undo | App signature | App KSP | App signature peak MiB |
|---|---:|---:|---:|---:|---:|---:|
| Default | 64.812 | 28.835 | 4.719 | 118.896 | 24.362 | 5890 |
| Threshold scaling 0.25 | 63.476 | 31.485 | 4.884 | 146.611 | 28.055 | 5929 |

The earlier threshold arm stopped on app signature. The signed APK hash, live
KSP tree and executed step names matched. Both emitted 801 warnings but the
lists differed. This version of the probe recorded the category of failure
only. It cannot establish which warning differed. The setting fails both
correctness and performance screening.

### Repeated defaults after the D8 diagnostic fix

[Run 53038406905](https://github.com/aglose/tandoor/actions/runs/53038406905)
used 36e3d9d including #142. The [probe](https://github.com/aglose/tandoor/commit/bd1cddb)
compared the ordered warning objects exactly and collected differences before
failing the job. It retained the same workload as the first screen. Both
settings target only the KSP packages and KSP's shaded Kotlin compiler.
The C1 setting excluded C2 compilation of matching methods. The other setting
scaled their compilation thresholds by four.

Initial setup took 333.854 s with 87 KSP calls. Copying that state for each
arm took 4.822, 6.371, 4.310 and 4.235 s in order. Each restart ran zero
steps. Warm-up, app body and undo all ran zero KSP steps. App, middle and low
signatures ran 1, 2 and 60 KSP steps respectively, with zero restores.
[All measurements](controls.csv) use seconds and KiB. The table reports wall
times in seconds, with app KSP as a subset of the app time and peak RSS
across the three signatures in MiB.

| Setting in run order | App | App KSP | Middle | Low | Sum of three walls | Peak MiB |
|---|---:|---:|---:|---:|---:|---:|
| Default | 78.550 | 15.128 | 72.721 | 31.773 | 183.044 | 7587 |
| C1 | 86.462 | 13.535 | 88.512 | 37.150 | 212.124 | 7195 |
| Threshold scaling 4 | 88.862 | 15.335 | 78.415 | 34.731 | 202.008 | 7368 |
| Default again | 100.884 | 17.009 | 96.350 | 38.356 | 235.590 | 7138 |

All four arms agreed on step names, signed APK hashes and live KSP output
paths and digests at each signature. The final offline rebuild took 281.383 s
and matched the final incremental signed APK and all 1,560 live KSP files.
Only the last edit had a clean reference. This run did not compare the full
clean warning stream to the smaller incremental warning stream.

Every comparison against the first default had two warning records removed
and two added on app and middle signatures, including the second default.
The first changed record in each case points to
`app/src/main/java/com/duckduckgo/app/di/AppComponent.kt`. It comes from
`[Metro/SuspiciousUnusedMultibinding]`. At zero-based record 707 of 801
for app, line offset 25 in the message starts the list of similar bindings.
Its first entry changed from VpnStateCollectorPlugin to SyncEngineLifecycle
between defaults. At record 996 of 1,123 for middle it changed from
BookmarksImportScreenPromotionPlugin to SyncableDataPersister. These are
differences inside the message. Sorting the warning records cannot fix them.
The first difference has no D8 frames. The probe captured the first divergent
record only, so the second difference has no independent attribution.
All 358 low signature warnings matched across arms.

Neither setting passed exact diagnostic comparison. Both total times fall
between the two defaults on this single host. There is no supported
whole-build gain to confirm in a larger race. Keep the original resolver,
provider lifecycle, JVM settings and warning text.
