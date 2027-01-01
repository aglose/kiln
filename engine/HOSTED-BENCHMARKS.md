# Hosted Android benchmarks

Run the Android migration gate workflow on GitHub with suite `debug`,
`optimized`, `optimized-edits`, `clean-optimized`, `lint`, `lint-reads`, `lint-tune`, `lint-reuse`, `restore`, `tune`, `r8`,
`device`, `plugin`, `clean`, `defaults`, `unsigned` or `all`. The nightly schedule measures debug on the
default branch. Pull requests run synthetic checks only. Each comparison runs on a
fresh GitHub-hosted Ubuntu runner. No credentials or local HomeSafe files
are needed. The Gradle comparisons use HomeSafe
[`5c903fa`](https://github.com/codeAbode87/HomeSafe/commit/5c903fafb2c5d3898e03519ec8501ad559c2d217),
the last revision with both Android build definitions.

Debug compares the checked-out Tandoor against the project's Gradle wrapper.
Both get Zulu 21, two workers, a 4 GiB heap and an untimed online dependency
preparation. The same source archive, SDK, wrapper and locked Tandoor inputs
are used for both pairs. Measurements are offline with output caches disabled.
Cold means an empty project output tree with dependencies already available.
Warm repeats the command unchanged. Incremental adds a Kotlin class to core-model.
Each command starts a new process. The gate compares the APKs, checks the added
class and verifies byte parity against a clean Tandoor rebuild after the edit.

Optimized uses the same protocol for `benchmarkRelease`, with four workers
and a 6 GiB heap on each side. Gradle runs `:androidApp:assembleBenchmarkRelease`
with `--no-daemon --max-workers=4 --no-build-cache`, in-process Kotlin and
Parallel GC. The project's configuration cache remains enabled. Tandoor runs
`build :androidApp --variant benchmarkRelease --once --locked` with
`TANDOOR_CACHE=off`. Both use `--offline` after preparation. Each pair starts
with fresh project directories and retains dependency stores. Warm and
incremental commands keep the preceding project outputs.

Both APKs use the tracked debug key and the reviewed fake startup fixture.
The incremental edit adds a Kotlin class to the app with `@Keep` so R8 has
to retain it. The gate checks the class, signer, alignment, profileable
manifest, fixture in DEX, obfuscation, R8 class inventories and baseline
profiles. It also checks that a clean Tandoor rebuild reproduces the edited
APK byte for byte. This is a static comparison. It does not measure startup.

Lint compares the branch it is started on with the last commit before a
[clean run got faster](#clean-lint), on the same published source, with four threads
and a 6 GiB heap, and requires matching reports. `lint-reads` measures no time. It
checks with strace that everything lint reads decides whether it runs again.
`lint-tune` starts lint's Java process again with each setting of a plan, and
`lint-reuse` passes lint results from one runner to another.
Restore compares two pinned engines using the public release
example with separate action cache keys, so future changes to the default branch
do not change the candidates.

Only aggregate measurements, per-run numbers and hashes are archived.
Debug and lint report median elapsed time and the largest individual process
RSS observed by GNU time, which can understate total concurrent memory.
A time or memory increase over 10% produces a warning. Two alternating pairs
are a screening measurement. Repeat on another runner before attributing a
small change to the engine. Correctness failures stop the run.

## Clean race

`gh workflow run engine-clean-race.yml --ref BRANCH -f app=all -f cases=all -f kind=both -f tandoor=COMMIT`
races Gradle and Tandoor on clean builds. The [harness](tests/clean_race.py) builds with both tools on the same
runner, one after the other. Two neighbouring builds make a pair, and who starts changes with every pair and every
runner. These results are for engine
[`514e75d`](https://github.com/aglose/tandoor/commit/514e75da176bcbacba321fca89e227b8b9b2eb70), HomeSafe
[`5c903fa`](https://github.com/codeAbode87/HomeSafe/commit/5c903fafb2c5d3898e03519ec8501ad559c2d217) and KotlinConf
[`2e543d6`](https://github.com/JetBrains/kotlinconf-app/commit/2e543d696f2916d1de652fd6df1772d370f7c65d)
on GitHub's `ubuntu-24.04` runners with four processors and 16 GB. Every pair of a finished job is listed.
Compare seconds only within a runner: the same build took up to 1.8 times as long on another one.

New reports use a target of 25% of each paired Gradle time. They show the median target and the median
of the paired gaps in seconds, plus the number of pairs at or below target on each runner. The workflow
lists missing results separately. Check [workload differences](#what-is-not-equal) and the output checks
before treating any timing as a like-for-like result. The historical tables below retain their original metrics.

### Downloads present, nothing else

No outputs, no build cache and nothing derived from libraries: Gradle keeps its distribution, `modules-2`, JDKs and
`~/.konan`, Tandoor keeps the files of its store. Both build offline. This is stricter than the older comparisons on
this page, which kept converted libraries. Six pairs on two runners per case, 54 in all. Tandoor was faster in each.
Memory is how far the machine's available memory fell, in GiB.

|App|Case|Pairs|Gradle, median (range)|Tandoor, median (range)|Change, median (range)|Peak memory, Gradle / Tandoor|
|---|---|---:|---:|---:|---:|---:|
|HomeSafe|debug APK|6|238.0 (235–247)|154.1 (152–160)|-35.6% (-36.8 to -31.8)|6.6 / 6.4|
|HomeSafe|optimized APK|6|540.6 (539–549)|339.5 (336–342)|-37.5% (-37.9 to -36.9)|11.7 / 4.8|
|HomeSafe|release bundle|6|478.8 (412–536)|301.2 (260–339)|-37.0% (-37.7 to -34.8)|9.8 / 4.8|
|HomeSafe|lint|6|326.0 (316–343)|231.2 (225–244)|-29.0% (-29.7 to -28.6)|11.8 / 9.5|
|HomeSafe|debug APK with stability reports|6|202.9 (182–217)|143.9 (128–157)|-28.9% (-32.8 to -27.3)|6.6 / 6.0|
|KotlinConf|debug APK|6|116.6 (109–123)|58.5 (55–62)|-49.8% (-51.5 to -47.9)|4.4 / 3.3|
|KotlinConf|optimized APK|6|174.7 (147–202)|116.7 (99–137)|-33.1% (-33.8 to -32.2)|4.6 / 3.1|
|KotlinConf|release bundle|6|147.9 (143–152)|98.7 (97–102)|-32.9% (-36.3 to -28.7)|4.6 / 3.2|
|KotlinConf|lint|6|87.9 (69–107)|36.1 (28–43)|-59.3% (-59.6 to -57.7)|3.5 / 2.5|

### A fresh CI job without a cache

The historical tables below timed engine installation after cache restore and SDK setup. The current harness starts
the pinned download and attestation check inside the timer, alongside restore and SDK setup, as in the
[CI action](CI.md#the-engine). The restore interval includes launching the installer. `engine wait` measures only
the remaining wait for verification before building. The race still builds with the requested revision.

Every build starts with no downloads. The time also includes the Android SDK packages that the runner lacks and, for
Tandoor, the download and attestation check of its program, 4 to 6 s. Checkout and `setup-java` are the same for both
and not included. Four pairs per case for HomeSafe and eight for KotlinConf, 52 in all. Tandoor was faster in each.

|App|Case|Pairs|Gradle, median (range)|Tandoor, median (range)|Change, median (range)|Peak memory, Gradle / Tandoor|
|---|---|---:|---:|---:|---:|---:|
|HomeSafe|debug APK|4|340.0 (305–370)|203.2 (185–219)|-40.2% (-41.1 to -39.1)|6.7 / 6.5|
|HomeSafe|optimized APK|4|462.4 (453–473)|283.7 (272–298)|-38.3% (-40.6 to -36.9)|9.5 / 4.6|
|HomeSafe|release bundle|4|471.6 (420–528)|282.0 (252–312)|-40.3% (-40.9 to -39.9)|9.6 / 4.6|
|HomeSafe|lint|4|541.5 (525–558)|361.3 (361–367)|-33.3% (-35.3 to -30.1)|12.3 / 9.7|
|HomeSafe|debug APK with stability reports|4|309.7 (260–372)|197.8 (155–236)|-37.6% (-40.5 to -34.2)|6.3 / 5.9|
|KotlinConf|debug APK|8|150.4 (135–184)|55.6 (51–76)|-61.6% (-65.0 to -57.4)|4.1 / 3.3|
|KotlinConf|optimized APK|8|216.8 (176–279)|122.3 (99–145)|-44.3% (-48.6 to -42.1)|4.8 / 3.1|
|KotlinConf|release bundle|8|222.7 (213–258)|119.6 (108–146)|-45.1% (-55.5 to -42.9)|4.8 / 3.2|
|KotlinConf|lint|8|139.4 (131–173)|43.4 (39–54)|-68.5% (-71.5 to -65.9)|3.6 / 2.7|

### A fresh CI job with a cache

A project's default branch filled the caches: [setup-gradle](https://github.com/gradle/actions) v6.5.0 for Gradle and
`actions/cache` for Tandoor. Each holds what all cases of one app need: downloads and what the tool derives from
libraries. Gradle's build cache and Tandoor's action cache are left out, as they hold outputs of the app's own modules.
Times include restoring the cache.

| Restored | HomeSafe | KotlinConf |
|---|---:|---:|
| Gradle: distribution, modules, transforms, generated accessors, JDK for HomeSafe | 1,116 MB | 722 MB |
| Tandoor: `files`, unpacked and compiled libraries, and libraries converted to dex, from its store | 412 MB | 219 MB |

Four pairs on two runners per case, 36 in all. Tandoor was faster in each, but by less than 10% (in bold) for
KotlinConf's two builds with R8.

|App|Case|Pairs|Gradle, median (range)|Tandoor, median (range)|Change, median (range)|Peak memory, Gradle / Tandoor|
|---|---|---:|---:|---:|---:|---:|
|HomeSafe|debug APK|4|236.8 (207–264)|187.3 (164–209)|-20.7% (-22.2 to -19.6)|5.9 / 6.0|
|HomeSafe|optimized APK|4|397.8 (293–522)|293.8 (217–370)|-26.8% (-29.2 to -23.6)|8.5 / 4.9|
|HomeSafe|release bundle|4|437.3 (401–473)|328.6 (296–347)|-26.5% (-28.5 to -20.5)|9.0 / 4.8|
|HomeSafe|lint|4|392.5 (331–454)|314.3 (266–367)|-19.7% (-22.0 to -17.5)|11.6 / 9.2|
|HomeSafe|debug APK with stability reports|4|228.9 (186–275)|199.0 (164–234)|-13.1% (-15.1 to -11.1)|5.7 / 5.9|
|KotlinConf|debug APK|4|61.5 (52–75)|42.8 (36–46)|-30.4% (-38.2 to -30.1)|3.2 / 2.5|
|KotlinConf|optimized APK|4|121.6 (97–152)|113.2 (91–134)|**-7.8%** (-11.7 to -4.1)|4.2 / 2.9|
|KotlinConf|release bundle|4|126.6 (99–151)|112.4 (90–135)|**-9.9%** (-14.6 to -8.2)|4.1 / 2.7|
|KotlinConf|lint|4|53.5 (47–56)|40.7 (36–44)|-22.9% (-28.9 to -17.2)|2.9 / 2.7|

In KotlinConf's optimized APK and bundle both tools spend much of the time in the same R8. There Tandoor also
downloads and checks its program (5 s), installs lint's SDK package (2 s) and runs the fatal lint check while no step
runs (6 to 8 s).

Every Tandoor build in this table found all converted libraries, 232 for HomeSafe and 212 for KotlinConf, and the
harness stops if one does not. This matters: a store with only `files`, as HomeSafe's CI kept at this revision, makes every debug
build convert them again. Two earlier races had that cache filled wrongly by the harness, and their numbers for builds with a cache
are not used.

### Settings

Gradle has a build daemon, four workers, parallel projects and the project's own configuration cache, with
`--no-build-cache`. The rest is the fastest that we found for each case. `kind=tune` races settings of Gradle against
each other, twice each in mirrored order on one runner. Seconds, with the chosen settings in bold:

| Case | Project's own | 6 GiB | and Kotlin in Gradle's JVM | and 512 MiB for compiled code | and only C1 |
|---|---|---|---|---|---|
| HomeSafe debug APK | 279.8 / 267.5 | 260.9 / 251.9 | 300.1 / 274.8 | 255.6 / 250.2 | **207.2 / 208.3** |
| HomeSafe optimized APK | 440.4 / 450.9 | 1126.5 / 1175.1 | 439.9 / 442.4 | 404.6 / 429.4 | 456.4 / 475.0 |
| HomeSafe lint | 371.0 / 384.7 | 360.0 / 690.2 | 436.1 / 523.6 | 348.2 / 339.2 | 401.1 / 396.8 |
| KotlinConf debug APK | 188.2 / 161.3 | 162.6 / 148.2 | 154.5 / 160.0 | 154.6 / 150.2 | **114.7 / 122.9** |
| KotlinConf optimized APK | 239.5 / 235.0 | 224.1 / 229.0 | 395.7 / 380.4 | 216.9 / 218.9 | **183.0 / 184.5** |
| KotlinConf lint | 127.4 / 127.7 | 125.2 / 123.1 | 128.0 / 128.0 | 121.1 / 123.5 | **97.9 / 98.7** |

For R8 and HomeSafe's lint, a separate Kotlin daemon (4 GiB, C1) next to a Gradle JVM with 6 GiB and both compilers
was as fast or faster. On other runners, against Kotlin in Gradle's JVM with 512 MiB for compiled code:

| Case | Kotlin in Gradle's JVM | Kotlin daemon with C1 |
|---|---|---|
| HomeSafe optimized APK | 507.4 / 501.3 | **494.8 / 494.4** |
| HomeSafe release bundle | 550.6 / 548.0 | **550.8 / 546.8** |
| HomeSafe lint | 396.4 / 400.3 | **369.4 / 372.7** |

KotlinConf's bundle has the settings of its optimized APK, and HomeSafe's stability case those of its debug APK; these
two were not tuned. Without more room for compiled code some builds took two to three times as long, up to 1,425 s.
Tandoor has no settings. It chose four threads and 6 GiB on all runners.

The tuning ran in [1](https://github.com/aglose/tandoor/actions/runs/52857965131),
[2](https://github.com/aglose/tandoor/actions/runs/52859252656),
[3](https://github.com/aglose/tandoor/actions/runs/52876279955) and
[4](https://github.com/aglose/tandoor/actions/runs/52864323832).

### What is not equal

- HomeSafe's Gradle build always runs its Compose stability analyzer. Tandoor's debug, optimized, bundle and lint cases
  do not. The case with stability reports is the equal one: there Tandoor runs the analyzer as well, with HomeSafe's own overlay.
- HomeSafe asks Gradle for an Azul JDK 21 and Gradle downloads it. Tandoor ran on the Temurin 21 of the job.
- KotlinConf has no stability case, because it has no analyzer.
- HomeSafe's release bundle needs a signing key and a Firebase file. Both tools got the same made-up ones.
- KotlinConf's Tandoor project is converted by a script. For the race it also checks a release for fatal lint findings, as
  Gradle does by default, and keeps preview tools out of the release. HomeSafe turns that lint check off.

The checks of outputs passed for every pair: classes, resources, manifests, R8's inventory and lint findings of
HomeSafe. Two clean Tandoor builds always had the same contents. In KotlinConf each tool reported three lint findings.
Only Gradle reported `NotShrinkingResources`, while Tandoor reported a second `UnusedResources`. The race also reported
different locations for one `UnusedResources` and one `UnusedAttribute`. Those location differences need a fresh comparison.
The harness added `app/androidApp` twice to SDK lint's checkout-relative paths. It now resolves them from the checkout
and compares the message and all locations, including columns. In the optimized APK 181 entries besides the manifest
and resource table, which agree, have other bytes, such as the baseline profile.

### Where Tandoor's time goes

One more build of each tool on each runner wrote down its steps. The longest chain of steps that wait for each other,
in seconds, for both runners:

| Case | Wall time | R8 | Kotlin | Other steps on the chain | No step at work |
|---|---:|---:|---:|---:|---:|
|HomeSafe debug APK|156 / 153|0 / 0|123 / 135|19 / 4|1 / 1|
|HomeSafe optimized APK|341 / 336|201 / 198|126 / 122|14 / 14|1 / 1|
|HomeSafe release bundle|333 / 270|193 / 155|123 / 99|15 / 14|1 / 1|
|HomeSafe lint|243 / 225|0 / 0|112 / 106|3 / 3|129 / 116|
|HomeSafe debug APK with stability reports|149 / 140|0 / 0|133 / 127|4 / 3|1 / 1|
|KotlinConf debug APK|56 / 61|0 / 0|31 / 35|5 / 5|0 / 0|
|KotlinConf optimized APK|132 / 98|85 / 63|31 / 23|7 / 6|8 / 6|
|KotlinConf release bundle|99 / 97|64 / 62|23 / 23|6 / 6|6 / 6|
|KotlinConf lint|43 / 28|0 / 0|32 / 20|2 / 2|9 / 6|

R8, Kotlin, D8 and lint are the same programs that Gradle runs. Tandoor's own work is within the last two columns, but D8 and
javac also count as "other steps", and lint and KotlinConf's fatal lint check as "no step at work".

- **HomeSafe with R8.** One chain fills the build: `:resources`, `core-model`, `core-data`, `shared`, `kit`,
  `finance`, `app`, `androidApp`, then R8. Kotlin's largest steps are `:resources` and `:finance`, 32 to 44 s each.
  After R8 the Compose mapping takes 7 to 8 s.
- **HomeSafe debug.** The chain is 139 to 141 of 153 to 156 s. Converting libraries and modules to dex takes 200
  thread-seconds beside it.
- **HomeSafe lint.** Lint starts when all Kotlin is compiled and takes 116 to 129 s, half of the build.
- **KotlinConf debug.** The chain is only 36 to 40 of 56 to 61 s. The rest is the conversion of libraries to dex, 118 to
  129 thread-seconds.
- **KotlinConf with R8.** R8 takes two thirds. The fatal lint check takes 6 to 8 s in which no step runs,
  while Gradle runs it beside other tasks.

### What to fix next

1. **R8**, 155 to 201 s in HomeSafe and 62 to 85 s in KotlinConf. In KotlinConf, C1 alone made Gradle's whole
   optimized build 16% faster (217–219 to 183–185 s) and HomeSafe's slower. Tandoor always gives R8 both
   compilers. Whether C1 helps it in small apps was not measured.
2. **HomeSafe's Kotlin chain**, 99 to 135 s: only less work in `:resources` and `:finance` or fewer modules in a row shorten it.
3. **HomeSafe's lint**, 116 to 129 s that start only after the last compilation.
4. **KotlinConf's fatal lint check** beside other steps: up to 6 to 8 s, about 6%. [#124](https://github.com/aglose/tandoor/pull/124)
   does that on large enough machines, and measured 3% less time for KotlinConf's bundle. It came after this race.
5. **Fixed costs of a job.** Tandoor's program takes 4 to 6 s to download and check, 5% of KotlinConf's cached optimized build.
6. **Converted libraries in the CI cache.** A job that keeps only the store's `files` converts all libraries again. Keep its `dex` folder
   too, or the action cache.

### Kotlin: what was tried and left out

Three ideas to shorten the Kotlin part of clean HomeSafe builds. None saved 2%, so the engine did not change.

[A profile](https://github.com/aglose/tandoor/actions/runs/52926716161) of one debug build with Kotlin's own timers,
on a slow runner (221 s), splits the chain of modules that all others wait for. Seconds while other steps run:

| Module | Frontend and IR | Lowering and class files |
|---|---:|---:|
| `:resources` | 49.0 | 7.3 |
| `:core-model` | 5.2 | 2.1 |
| `:core-data` | 12.4 | 9.1 |
| `:shared` | 10.9 | 3.9 |
| `:kit` | 4.0 | 2.1 |

- **Work repeated for each module.** Setting up the compiler (class path, plugins) took 2.9 s for all 17 modules
  together, of 758 s of processor time. No snapshots or caches for later builds are written with `--once`. Samples show no
  single place in the compiler that takes much. There is nothing worth sharing.
- **Kotlin's header mode** (`-Xheader-mode`, 2.5.0) to publish declarations early. The compiler failed in 9 of the
  17 modules of HomeSafe. Where it did not, metadata differed from that of the full compile, except for `:resources`: private
  members are missing, for example. That can change what consumers compile to.
- **Declarations before classes** for modules with nothing but generated Compose resources
  ([code](https://github.com/aglose/tandoor/tree/a73291d1e2ff9c2352bec464da3e269fdc5236e0)). The generated accessors
  are compiled without their values first, the modules above start, and the real classes must then give the same
  `abi.jar`. All results were the same, but the chain gets only 1 to 4 s shorter, because the second compile slows down
  what runs next to it.
- **Three steps at a time** instead of four, as the runners have two cores with two threads each
  ([code](https://github.com/aglose/tandoor/commit/32035172776b012c53fd8465d5b402c27f5436c6)). In one debug pair
  `:finance` compiled in 23 instead of 40 s, but the threads together got less done.
- **Guessing a step's length from the size of its sources** in a first build, to start the longest chain first. A
  simulation with measured times gave less than 1%. It was not built.

Each against main at the time, three alternating pairs on one runner per case, without an action cache. Negative is
faster. Outputs did not differ in any pair.

| Change | Case | Main, median (s) | Time, each pair | Processor time, median | Peak memory, median |
|---|---|---:|---|---:|---:|
| [Declarations first, real compile beside them](https://github.com/aglose/tandoor/actions/runs/52929058168) | debug | 139.5 | +2.1%, +2.5%, +1.4% | +5.5% | +1.1% |
| | optimized | 336.7 | +2.8%, +2.2%, +1.1% | +4.4% | +1.4% |
| [Declarations first, real compile after them](https://github.com/aglose/tandoor/actions/runs/52938494918) | debug | 164.1 | +2.3%, -1.9%, -2.1% | +8.5% | +6.5% |
| | optimized | 263.0 | -1.8%, -1.5%, +1.0% | +3.1% | +0.4% |
| [Three steps at a time](https://github.com/aglose/tandoor/actions/runs/52944217657) | debug | 134.4 | -1.4%, +2.5%, +6.9% | -7.1% | -2.6% |
| | optimized | 241.7 | +0.7%, +0.3%, -0.2% | -1.2% | +0.1% |

**What limits it.** Main's debug builds here used 3.2 to 3.4 of the four processors on average. With all four busy from
start to end they would take 15 to 20% less, and half of Gradle's time needs 23% less. So a better order alone cannot get
there: the compilers and D8 have to use less processor time. In the optimized APK R8 takes about 60% of the time.

### Every pair, downloads present

[HomeSafe debug](https://github.com/aglose/tandoor/actions/runs/52876683691),
[HomeSafe lint and stability](https://github.com/aglose/tandoor/actions/runs/52881972311),
[HomeSafe optimized and bundle](https://github.com/aglose/tandoor/actions/runs/52883554117),
[KotlinConf](https://github.com/aglose/tandoor/actions/runs/52877787466).

|App|Case|Runner|Processor|Gradle (s)|Tandoor (s)|Change (%)|
|---|---|---:|---|---|---|---|
|HomeSafe|debug APK|0|EPYC 9V74|237.3 / 235.0 / 247.2|151.8 / 160.3 / 156.3|-36.1 / -31.8 / -36.8|
|HomeSafe|debug APK|1|EPYC 9V74|238.3 / 238.2 / 237.7|154.1 / 154.2 / 152.4|-35.4 / -35.3 / -35.9|
|HomeSafe|optimized APK|0|EPYC 7763|539.5 / 545.4 / 549.4|338.8 / 339.4 / 342.1|-37.2 / -37.8 / -37.7|
|HomeSafe|optimized APK|1|EPYC 7763|539.6 / 539.3 / 541.6|340.7 / 339.6 / 336.4|-36.9 / -37.0 / -37.9|
|HomeSafe|release bundle|0|EPYC 7763|536.3 / 531.3 / 532.5|334.0 / 339.0 / 338.3|-37.7 / -36.2 / -36.5|
|HomeSafe|release bundle|1|EPYC 9V74|411.8 / 416.7 / 426.4|268.4 / 260.1 / 266.5|-34.8 / -37.6 / -37.5|
|HomeSafe|lint|0|Intel(R) Xeon(R) 6973P-C|343.2 / 343.5 / 332.6|241.2 / 243.6 / 234.2|-29.7 / -29.1 / -29.6|
|HomeSafe|lint|1|Xeon 6975P-C|316.2 / 316.3 / 319.5|225.0 / 224.9 / 228.2|-28.8 / -28.9 / -28.6|
|HomeSafe|debug APK with stability reports|0|Xeon 6975P-C|216.9 / 216.7 / 215.6|153.3 / 155.0 / 156.7|-29.3 / -28.5 / -27.3|
|HomeSafe|debug APK with stability reports|1|EPYC 9V45|187.0 / 182.2 / 190.2|134.5 / 128.1 / 127.7|-28.1 / -29.7 / -32.8|
|KotlinConf|debug APK|0|EPYC 9V74|113.4 / 109.0 / 113.3|56.0 / 55.2 / 54.9|-50.6 / -49.3 / -51.5|
|KotlinConf|debug APK|1|Xeon 8573C|119.8 / 122.7 / 119.7|62.4 / 61.1 / 61.0|-47.9 / -50.2 / -49.0|
|KotlinConf|optimized APK|0|EPYC 7763|201.9 / 201.7 / 200.8|136.8 / 134.1 / 132.9|-32.2 / -33.5 / -33.8|
|KotlinConf|optimized APK|1|EPYC 9V74|148.6 / 147.1 / 147.8|100.5 / 98.8 / 98.6|-32.4 / -32.9 / -33.3|
|KotlinConf|release bundle|0|EPYC 9V74|149.5 / 151.9 / 149.2|97.9 / 96.8 / 98.4|-34.5 / -36.3 / -34.0|
|KotlinConf|release bundle|1|Xeon 6975P-C|142.8 / 146.6 / 144.7|101.8 / 100.1 / 99.0|-28.7 / -31.7 / -31.6|
|KotlinConf|lint|0|EPYC 7763|105.0 / 107.3 / 106.4|42.8 / 43.4 / 43.1|-59.2 / -59.6 / -59.5|
|KotlinConf|lint|1|EPYC 9V45|69.2 / 68.7 / 70.9|29.3 / 28.5 / 28.8|-57.7 / -58.6 / -59.3|

### Every pair, fresh job without a cache

[Both apps](https://github.com/aglose/tandoor/actions/runs/52892963852), and
[KotlinConf before that](https://github.com/aglose/tandoor/actions/runs/52885132796) as runners 2 and 3.

|App|Case|Runner|Processor|Gradle (s)|Tandoor (s)|Change (%)|
|---|---|---:|---|---|---|---|
|HomeSafe|debug APK|0|EPYC 9V74|319.6 / 304.8|188.5 / 184.5|-41.0 / -39.5|
|HomeSafe|debug APK|1|EPYC 9V74|360.4 / 369.8|219.4 / 217.8|-39.1 / -41.1|
|HomeSafe|optimized APK|0|EPYC 9V74|452.5 / 457.3|274.6 / 271.6|-39.3 / -40.6|
|HomeSafe|optimized APK|1|EPYC 9V74|472.7 / 467.5|298.2 / 292.7|-36.9 / -37.4|
|HomeSafe|release bundle|0|Xeon 8573C|527.7 / 519.7|311.8 / 312.5|-40.9 / -39.9|
|HomeSafe|release bundle|1|Xeon 6975P-C|420.4 / 423.5|252.2 / 251.8|-40.0 / -40.5|
|HomeSafe|lint|0|EPYC 7763|524.8 / 531.5|367.0 / 361.0|-30.1 / -32.1|
|HomeSafe|lint|1|EPYC 7763|551.5 / 558.2|361.3 / 361.3|-34.5 / -35.3|
|HomeSafe|debug APK with stability reports|0|EPYC 9V45|261.4 / 260.1|161.2 / 154.9|-38.3 / -40.5|
|HomeSafe|debug APK with stability reports|1|EPYC 9V74|358.0 / 372.0|235.7 / 234.4|-34.2 / -37.0|
|KotlinConf|debug APK|0|EPYC 9V74|159.9 / 157.0|56.8 / 55.0|-64.5 / -65.0|
|KotlinConf|debug APK|1|Xeon 6975P-C|136.8 / 136.2|53.3 / 50.5|-61.0 / -62.9|
|KotlinConf|debug APK|2|EPYC 7763|183.9 / 175.3|76.3 / 74.6|-58.5 / -57.4|
|KotlinConf|debug APK|3|Xeon 6975P-C|143.7 / 135.3|56.2 / 51.2|-60.9 / -62.2|
|KotlinConf|optimized APK|0|Xeon 6975P-C|182.9 / 176.1|100.9 / 98.5|-44.8 / -44.0|
|KotlinConf|optimized APK|1|EPYC 7763|251.9 / 242.6|144.6 / 138.7|-42.6 / -42.8|
|KotlinConf|optimized APK|2|Xeon 6975P-C|191.1 / 182.4|106.0 / 105.6|-44.5 / -42.1|
|KotlinConf|optimized APK|3|EPYC 7763|278.6 / 270.7|143.2 / 143.1|-48.6 / -47.2|
|KotlinConf|release bundle|0|EPYC 9V74|242.3 / 224.7|107.9 / 107.8|-55.5 / -52.0|
|KotlinConf|release bundle|1|EPYC 7763|255.8 / 257.7|146.0 / 144.7|-42.9 / -43.8|
|KotlinConf|release bundle|2|EPYC 9V74|218.5 / 216.2|117.6 / 119.8|-46.2 / -44.6|
|KotlinConf|release bundle|3|EPYC 9V74|213.1 / 220.7|119.5 / 120.2|-43.9 / -45.5|
|KotlinConf|lint|0|EPYC 7763|172.5 / 161.6|53.7 / 54.3|-68.9 / -66.4|
|KotlinConf|lint|1|EPYC 9V74|135.9 / 131.4|46.4 / 42.1|-65.9 / -68.0|
|KotlinConf|lint|2|EPYC 9V45|138.4 / 141.1|39.4 / 42.2|-71.5 / -70.1|
|KotlinConf|lint|3|EPYC 9V74|140.4 / 135.4|44.5 / 42.3|-68.3 / -68.8|

### Every pair, fresh job with a cache

[Both apps](https://github.com/aglose/tandoor/actions/runs/52923296233).

|App|Case|Runner|Processor|Gradle (s)|Tandoor (s)|Change (%)|
|---|---|---:|---|---|---|---|
|HomeSafe|debug APK|0|EPYC 7763|263.6 / 260.3|208.6 / 209.2|-20.9 / -19.6|
|HomeSafe|debug APK|1|EPYC 9V74|213.2 / 206.6|165.9 / 164.0|-22.2 / -20.6|
|HomeSafe|optimized APK|0|EPYC 9V45|294.2 / 293.4|224.9 / 217.4|-23.6 / -25.9|
|HomeSafe|optimized APK|1|EPYC 7763|522.1 / 501.4|369.6 / 362.8|-29.2 / -27.6|
|HomeSafe|release bundle|0|Xeon 8573C|472.5 / 472.7|337.6 / 346.6|-28.5 / -26.7|
|HomeSafe|release bundle|1|EPYC 9V74|402.2 / 401.4|319.6 / 295.9|-20.5 / -26.3|
|HomeSafe|lint|0|EPYC 7763|453.7 / 444.6|359.8 / 366.8|-20.7 / -17.5|
|HomeSafe|lint|1|EPYC 9V74|340.4 / 330.5|265.5 / 268.7|-22.0 / -18.7|
|HomeSafe|debug APK with stability reports|0|Xeon 6975P-C|191.2 / 185.6|164.5 / 165.0|-14.0 / -11.1|
|HomeSafe|debug APK with stability reports|1|EPYC 7763|274.6 / 266.5|233.0 / 234.0|-15.1 / -12.2|
|KotlinConf|debug APK|0|EPYC 7763|74.9 / 66.0|46.3 / 45.8|-38.2 / -30.5|
|KotlinConf|debug APK|1|Xeon 6975P-C|57.0 / 51.8|39.8 / 36.1|-30.1 / -30.2|
|KotlinConf|optimized APK|0|Xeon 8573C|152.2 / 144.7|134.4 / 131.8|-11.7 / -8.9|
|KotlinConf|optimized APK|1|EPYC 9V45|98.6 / 97.1|94.5 / 90.7|-4.1 / -6.6|
|KotlinConf|release bundle|0|EPYC 9V45|106.6 / 98.9|91.0 / 90.3|-14.6 / -8.7|
|KotlinConf|release bundle|1|Xeon 8573C|150.7 / 146.6|133.8 / 134.6|-11.2 / -8.2|
|KotlinConf|lint|0|EPYC 9V45|54.4 / 47.2|38.7 / 36.4|-28.9 / -22.8|
|KotlinConf|lint|1|EPYC 9V74|55.5 / 52.6|42.8 / 43.6|-23.0 / -17.2|

## Optimized Gradle comparison

This older comparison ran Kotlin in Gradle's JVM without more room for compiled code. The [clean race](#clean-race)
found faster settings for Gradle and should be used for clean builds.

In the [two-pair run](https://github.com/aglose/tandoor/actions/runs/52772300491)
on a four-CPU Ubuntu runner, the wrapper ran first in pair 1 and Tandoor
(`532531f`) first in pair 2. Both used Zulu 21. Gradle used its normal
tiered compilation. Tandoor used C1 with a separate tiered JVM for R8.
The parity checks passed for every phase. Gradle and Tandoor APKs differ
in bytes. The two clean Tandoor APKs matched each other, and so did the two
edited ones.

| Phase | Gradle seconds (1 / 2) | Tandoor seconds (1 / 2) | Gradle median | Tandoor median | Time change |
|---|---:|---:|---:|---:|---:|
| Cold | 361.122 / 365.766 | 282.651 / 286.028 | 363.44 | 284.34 | -21.8% |
| Warm | 8.407 / 8.215 | 1.669 / 1.312 | 8.31 | 1.49 | -82.1% |
| Incremental | 199.426 / 203.032 | 182.022 / 185.205 | 201.23 | 183.61 | -8.8% |

The original job reported peak process RSS of 112 / 902 / 111 MiB for
Gradle and 5207 / 27 / 4259 MiB for Tandoor (cold / warm / incremental).
GNU time can miss Gradle's single-use build JVM even with `--no-daemon`.
The cold and incremental readings are consistent with measuring the wrapper
alone. These measurements cannot establish which builder uses less memory.
The optimized summary now omits the RSS comparison and keeps the raw values
in the metrics file.

## Tuning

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
for Kotlin in a process that builds once.

## Settings chosen by Tandoor

Suite `defaults` compares unset `TANDOOR_THREADS` and `TANDOOR_HEAP` with the tuned
values set by hand. The [eight-runner experiment](https://github.com/aglose/tandoor/actions/runs/52830414319)
used engine `5e34f03`, HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
and Temurin 21. Each runner made alternating pairs of clean, offline builds with the
action cache off. Without variables Tandoor chose four threads and 6 GiB on all six
whole runners, which reported 15,701 or 15,983 MiB, and the job checks that. Before this
change it chose 3 GiB for HomeSafe, which [took longer](#tuning).

On runners 3 the timed builds ran in a systemd scope (cgroup v2) with `CPUQuota=200%`,
`MemoryMax=7G` and no swap. There Tandoor saw 2 CPUs and 7,168 MiB and chose two threads
and 3 GiB, the same as before this change. The kernel killed nothing.

Values are set by hand / unset. RSS is the largest single process, and available memory
is the minimum of the whole machine, also for the builds in a scope.

| Build | Runner and pair | First | Wall (s) | Change | Peak RSS (MiB) | Available (MiB) |
|---|---|---|---:|---:|---:|---:|
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445155) | 0.1 | set | 186.1 / 186.3 | +0.1% | 6363 / 6385 | 8579 / 8568 |
| Debug | 0.2 | unset | 185.8 / 186.7 | +0.5% | 6427 / 6395 | 8535 / 8548 |
| Debug | 0.3 | set | 185.2 / 186.3 | +0.6% | 6395 / 6412 | 8552 / 8534 |
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445396) | 1.1 | unset | 118.2 / 118.0 | -0.1% | 6399 / 6389 | 8294 / 8295 |
| Debug | 1.2 | set | 120.5 / 121.3 | +0.7% | 6374 / 6405 | 8324 / 8295 |
| Debug | 1.3 | unset | 121.9 / 119.7 | -1.8% | 6424 / 6427 | 8280 / 8251 |
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445225) | 2.1 | set | 116.4 / 115.1 | -1.1% | 6462 / 6442 | 8228 / 8247 |
| Debug | 2.2 | unset | 114.9 / 115.9 | +0.9% | 6417 / 6377 | 8280 / 8325 |
| Debug | 2.3 | set | 115.6 / 115.3 | -0.2% | 6365 / 6389 | 8334 / 8287 |
| [Debug, 2 CPUs and 7 GB](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445319) | 3.1 | unset | 248.0 / 248.3 | +0.1% | 3734 / 3745 | 11261 / 11249 |
| Debug, 2 CPUs and 7 GB | 3.2 | set | 248.9 / 247.1 | -0.7% | 3742 / 3759 | 11252 / 11227 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538444852) | 0.1 | set | 401.8 / 398.1 | -0.9% | 5187 / 5231 | 9746 / 9710 |
| Optimized | 0.2 | unset | 398.6 / 409.6 | +2.8% | 5162 / 5157 | 9784 / 9782 |
| Optimized | 0.3 | set | 398.0 / 406.2 | +2.1% | 5217 / 5091 | 9723 / 9815 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445308) | 1.1 | unset | 397.3 / 397.3 | +0.0% | 5135 / 5248 | 9788 / 9698 |
| Optimized | 1.2 | set | 390.7 / 397.0 | +1.6% | 5233 / 5137 | 9679 / 9793 |
| Optimized | 1.3 | unset | 396.4 / 395.7 | -0.2% | 5249 / 5158 | 9668 / 9759 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445009) | 2.1 | set | 332.1 / 325.5 | -2.0% | 5154 / 5150 | 9790 / 9795 |
| Optimized | 2.2 | unset | 329.5 / 328.1 | -0.4% | 5217 / 5191 | 9728 / 9754 |
| Optimized | 2.3 | set | 332.9 / 333.8 | +0.3% | 5166 / 5159 | 9778 / 9770 |
| [Optimized, 2 CPUs and 7 GB](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445371) | 3.1 | unset | 507.0 / 495.6 | -2.2% | 3775 / 3753 | 11160 / 11191 |
| Optimized, 2 CPUs and 7 GB | 3.2 | set | 510.0 / 514.7 | +0.9% | 3740 / 3739 | 11158 / 11191 |

Both sides run with the same settings, so the differences of -2.2 to +2.8% show the
noise between runs and not a gain. All debug APKs on the four runners had one SHA-256
digest, and so had all optimized ones.

Not measured: the 6 GiB heap on larger runners or in projects smaller than HomeSafe, real
cgroup v1 machines (unit tests cover their limits), less than 7 GB, and Macs, whose
choice did not change.

## Isolating R8

Suite `r8` uses the tuning fixture, HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
and Temurin 21. Each of four fresh runners builds three alternating pairs of
clean `benchmarkRelease` APKs offline after an untimed preparation. Two start
with the original engine and two with the changed engine. Both get four
threads and a 6 GiB heap. Every APK on a runner must have identical bytes.

Wall time includes process startup and shutdown. The shrink step includes
worker replacement and R8 processing. Peak RSS is the largest single process
in each command. The minimum available memory sampled across the machine
every half second also covers concurrent processes.

The [four-runner experiment](https://github.com/aglose/tandoor/actions/runs/52772118825)
compared `ff1650e` (one C1 JVM) with `f0d70e4` (C1 for compilation, a separate
tiered JVM for R8). On each runner the median paired reduction in wall time
exceeded 12%, above the 3% threshold for keeping the change. All 24 measured
APKs and the four preparation APKs had the same SHA-256 digest,
`cda873a2a63d20ed5cfcbdc4df761fbb5f6ae037e0d2ee2a1b8310fb10bf4853`.

Each cell shows the original and changed engine, in that order. Times are
medians in seconds, RSS is the maximum and available memory is the minimum
in MiB. Percentage changes are medians of the three within-pair changes.

| Runner | Wall (s) | Wall change | Shrink (s) | Shrink change | Peak RSS | Available |
|---|---:|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302626) | 304.0 / 265.9 | -12.4% | 190.3 / 154.0 | -19.1% | 6912 / 5213 | 7728 / 9436 |
| [1](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302884) | 345.0 / 296.9 | -13.6% | 219.7 / 171.8 | -20.6% | 6916 / 5245 | 8018 / 9688 |
| [2](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339303027) | 331.5 / 289.4 | -13.6% | 211.3 / 168.7 | -21.2% | 6952 / 5258 | 8000 / 9673 |
| [3](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302722) | 398.6 / 339.0 | -15.0% | 252.2 / 194.4 | -22.9% | 6913 / 5213 | 7992 / 9674 |

<details>
<summary>All three pairs on each runner</summary>

The first column gives the runner and pair number. Values remain in
original / changed order even when the split JVM ran first.

| Pair | First | Wall (s) | Wall change | Shrink (s) | Peak RSS (MiB) | Available (MiB) |
|---|---|---:|---:|---:|---:|---:|
| 0.1 | C1 | 304.022 / 267.877 | -11.9% | 191.2 / 156.1 | 6908 / 5213 | 7742 / 9436 |
| 0.2 | split | 304.822 / 265.922 | -12.8% | 190.3 / 154.0 | 6912 / 5179 | 7728 / 9479 |
| 0.3 | C1 | 297.766 / 260.847 | -12.4% | 186.8 / 148.7 | 6673 / 5125 | 7972 / 9536 |
| 1.1 | split | 345.360 / 292.851 | -15.2% | 219.7 / 169.7 | 6908 / 5188 | 8038 / 9768 |
| 1.2 | C1 | 345.000 / 300.150 | -13.0% | 220.5 / 175.3 | 6916 / 5245 | 8018 / 9688 |
| 1.3 | split | 343.588 / 296.855 | -13.6% | 216.5 / 171.8 | 6889 / 5152 | 8068 / 9790 |
| 2.1 | C1 | 331.470 / 286.373 | -13.6% | 211.3 / 165.7 | 6906 / 5258 | 8048 / 9673 |
| 2.2 | split | 337.369 / 291.276 | -13.7% | 215.4 / 169.7 | 6881 / 5167 | 8074 / 9790 |
| 2.3 | C1 | 327.792 / 289.419 | -11.7% | 207.6 / 168.7 | 6952 / 5048 | 8000 / 9912 |
| 3.1 | split | 397.749 / 341.394 | -14.2% | 252.0 / 195.9 | 6900 / 5175 | 7993 / 9740 |
| 3.2 | C1 | 398.653 / 336.944 | -15.5% | 253.5 / 192.6 | 6889 / 5118 | 8000 / 9777 |
| 3.3 | split | 398.608 / 338.995 | -15.0% | 252.2 / 194.4 | 6913 / 5213 | 7992 / 9674 |

</details>

For a one-shot build, Tandoor waits for the compiler JVM to exit before
starting R8 and starts a fresh C1 JVM only if later steps need it. The
resident server already allows C2 and keeps its shared JVM. A cache hit
bypasses the switch. This experiment measures clean, optimized builds of
one app. Smaller shrink jobs may recover less than the extra startup cost.

## Compiler plugins with restored actions

`gh workflow run engine-homesafe.yml --ref BRANCH -f suite=plugin` turns on the
Skydoves stability plugin in 11 modules of HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa),
as its CI does. The plugin writes `stability-info.json` for each module. A first debug
build fills the action cache. Every measured build is a new checkout that has the
downloads and those actions, but no libraries converted to dex, so all settings convert
them again. Baseline is the engine before `outputs` (`b1a2e6a`). Undeclared is the engine
with this change and the same project. Declared names the report folder in
[`outputs`](COMPILER_PLUGINS.md#declare-what-a-plugin-writes).

These are the four pairs on each runner of
[this run](https://github.com/aglose/tandoor/actions/runs/52836083267):

| Runner | Setting | Seconds | Median change in pairs | Restored steps |
|---|---|---|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52836083267/job/163557662674), 4 threads, 6 GiB | Baseline | 83.554 / 81.189 / 84.075 / 86.111 | | 46 of 372 |
| 0 | Undeclared | 80.636 / 80.969 / 83.984 / 84.903 | -0.8% | 46 of 372 |
| 0 | Declared | 29.344 / 29.146 / 30.215 / 30.403 | -64.4% | 57 of 372 |
| [1](https://github.com/aglose/tandoor/actions/runs/52836083267/job/163557662692), 2 threads, 3 GiB | Baseline | 115.417 / 125.300 / 115.634 / 114.701 | | 46 of 372 |
| 1 | Undeclared | 116.562 / 120.567 / 114.302 / 122.286 | -0.1% | 46 of 372 |
| 1 | Declared | 43.498 / 43.573 / 44.232 / 44.058 | -62.0% | 57 of 372 |
| [2](https://github.com/aglose/tandoor/actions/runs/52836083267/job/163557662872), 4 threads, 6 GiB | Baseline | 74.638 / 78.598 / 78.905 / 78.898 | | 46 of 372 |
| 2 | Undeclared | 77.184 / 81.808 / 81.237 / 74.041 | +3.2% | 46 of 372 |
| 2 | Declared | 29.201 / 29.675 / 29.345 / 27.046 | -62.5% | 57 of 372 |
| [3](https://github.com/aglose/tandoor/actions/runs/52836083267/job/163557662452), 2 threads, 3 GiB | Baseline | 143.192 / 142.993 / 142.319 / 141.859 | | 46 of 372 |
| 3 | Undeclared | 142.242 / 142.542 / 142.086 / 140.093 | -0.5% | 46 of 372 |
| 3 | Declared | 53.197 / 53.221 / 52.741 / 52.186 | -62.9% | 57 of 372 |

Undeclared does the same work as baseline, so its differences show the noise. The build
that fills the cache took as long with a declaration as without one: 149.9 against
148.3 seconds, 191.1 against 188.3, 141.6 against 142.4 and 230.2 against 233.2. The
actions of the 11 modules take 73 MB more on disk (190.6 instead of 117.6 MB, before a
CI cache compresses them). All 15 APKs of a runner had the same bytes, and so had the
reports of all 11 modules, whether written or restored.

## Optimized builds after a Kotlin edit

The original Gradle comparison recorded wall times, so the [step profile](https://github.com/aglose/tandoor/actions/runs/52810963243)
repeated the cold build and the same `@Keep` edit on a fresh runner. This used
the dual-build revision, Zulu 21, four workers, a 6 GiB heap, an offline store
and no action cache. The times below belong to that runner alone. Both APK
hashes matched their counterparts in the original comparison.

| Elapsed seconds | Cold | Edit |
|---|---:|---:|
| Before shrink | 119.224 | 8.450 |
| Shrink, including worker replacement | 183.808 | 193.685 |
| From shrink completion to the end of the graph | 7.505 | 11.281 |
| Outside the scheduled graph | 0.068 | 0.087 |
| Whole command | 310.605 | 213.503 |
| Longest dependency path | 310.536 | 213.415 |

On the edit, R8 occupied 91% of wall time. The critical path went through
app Kotlin (6.34 s), javac (0.11 s), profile rule expansion (1.95 s), shrink,
library dex (1.98 s), Compose mapping (8.82 s) and APK packaging (0.48 s).
On the cold build, eight dependent Kotlin steps accounted for 116.92 s on
the critical path. The gap between the longest dependency path and elapsed
graph time was under 0.01 s in both builds. The baseline profile already
ran alongside Compose mapping. This APK path had no bundle, separate
global synthetics or vital lint work. Optimized resource shrinking is
inside R8.

<details>
<summary>Time summed across scheduled steps, including checks for unchanged inputs</summary>

Parallel work overlaps. Counts cover scheduled nodes, including ones that
only checked their inputs. Times are seconds.

| Step | Count | Cold | Edit |
|---|---:|---:|---:|
| Library resources | 64 | 0.020 | 0.018 |
| Generate | 17 | 0.142 | 0.040 |
| Resources | 17 | 0.026 | 0.003 |
| Manifest | 17 | 0.531 | 0.003 |
| KSP | 1 | 9.059 | 0.003 |
| Kotlin | 17 | 268.163 | 6.367 |
| javac | 17 | 0.383 | 0.114 |
| Other | 1 | 0.002 | 0.000 |
| Link | 1 | 0.285 | 0.013 |
| Java file merge | 1 | 0.039 | 0.009 |
| Profile rules | 1 | 1.784 | 1.947 |
| Shrink | 1 | 183.808 | 193.685 |
| Library dex | 1 | 0.059 | 1.984 |
| Small resources | 1 | 0.081 | 0.000 |
| Compose mapping | 1 | 7.207 | 8.817 |
| Profile | 1 | 0.490 | 0.479 |
| APK | 1 | 0.238 | 0.481 |

</details>

The [instrumented revision](https://github.com/aglose/tandoor/commit/a9c477c09319922b9e29d68ceaa009d788fdba03)
recorded dependency edges and elapsed step times. It sampled the active
worker's Linux CPU counters every 250 ms and summed JVM pause durations.
Each command started three JVMs. On the edit the first used 13.72 CPU-seconds
before shrink and the last used 7.99 CPU-seconds after shrink. Although
three scheduler slots stayed idle during shrink, R8 itself used about 3.7
of four CPUs. Its JVM used 713.01 CPU-seconds, including 239.43 for C2,
16.70 for C1, 384.86 for the R8 pool and 27.22 for GC threads. GC pauses
totaled 8.09 seconds. Cold shrink used 676.44 CPU-seconds, including 234.93
for C2, with 7.59 seconds of GC pauses.

### R8 settings tried

In the [screening run](https://github.com/aglose/tandoor/actions/runs/52814573441)
each job restored the same pre-edit project outputs before each invocation,
then rebuilt with the kept class added. Only R8's JVM or pool changed. Each
job tried four alternatives once, with unchanged runs at the beginning and
end. Changes below compare wall time with the mean of those two controls
on that runner. All 24 edited APKs had the same bytes.

Limiting the bytecode size of frequently inlined methods to 100 bytes
(`-XX:FreqInlineSize=100`) gave the largest reduction in the screen. C2 CPU
time fell from 210 to 152 seconds on that runner. Delaying tier 4 compilation
also looked promising, but limiting the number of compiler threads actually
slowed the build. Enlarging the young generation cost about 1 GiB of extra
peak RSS. The other pool sizes and work stealing saved at most 1.1%.
Only the inlining limit went on to paired verification.

Time from JVM startup through preparing the R8 command was 0.43–0.73 s.
This excludes work R8 does inside `R8.run`, including reading library jars.
Even eliminating all the measured setup time would save less than 0.5%.
We left class loading, archive handling and the class-file inputs unchanged.

<details>
<summary>All screening measurements by runner</summary>

Wall and shrink are seconds, RSS is the largest individual process in MiB,
and C2 is sampled CPU-seconds in the shrink JVM. The [experiment code](https://github.com/aglose/tandoor/commit/16594fe)
records the exact options. Tier 4 multipliers scale the invocation, minimum
invocation, compile and back-edge thresholds together.

| Runner | R8 change | Wall | Wall change | Shrink | C2 CPU | Peak RSS |
|---|---|---:|---:|---:|---:|---:|
| [gc](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602261) | Control before | 177.412 | — | 163.459 | 195.28 | 4251 |
| gc | Initial heap 6 GiB | 175.447 | -0.1% | 161.507 | 197.77 | 4307 |
| gc | 2 parallel GC threads | 175.023 | -0.4% | 161.199 | 192.48 | 4263 |
| gc | NewRatio=1 | 168.803 | -3.9% | 155.300 | 189.98 | 5285 |
| gc | G1 GC | 186.272 | +6.0% | 172.733 | 209.59 | 3968 |
| gc | Control after | 173.942 | — | 160.319 | 194.72 | 4286 |
| [inlining](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602638) | Control before | 185.116 | — | 168.093 | 212.82 | 4255 |
| inlining | MaxInlineLevel=6 | 182.625 | -0.5% | 165.636 | 198.65 | 4261 |
| inlining | FreqInlineSize=100 | 167.892 | -8.5% | 149.736 | 152.49 | 4230 |
| inlining | Tier 4 ×16 | 172.534 | -6.0% | 155.787 | 156.52 | 4246 |
| inlining | CompileThresholdScaling=4 | 178.602 | -2.7% | 162.103 | 189.59 | 4239 |
| inlining | Control after | 181.981 | — | 165.291 | 206.49 | 4256 |
| [jit](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602431) | Control before | 233.344 | — | 215.283 | 272.98 | 4253 |
| jit | Tier 4 ×2 | 232.416 | +0.1% | 214.344 | 260.71 | 4233 |
| jit | Tier 4 ×4 | 229.074 | -1.3% | 211.023 | 249.45 | 4239 |
| jit | Tier 4 ×8 | 224.309 | -3.4% | 206.348 | 224.17 | 4250 |
| jit | CICompilerCount=2 | 242.196 | +4.3% | 223.978 | 186.23 | 4210 |
| jit | Control after | 230.958 | — | 212.937 | 266.28 | 4241 |
| [pool](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602311) | Control before | 175.765 | — | 161.970 | 194.39 | 4274 |
| pool | 3 workers | 174.999 | -1.0% | 161.282 | 206.47 | 4267 |
| pool | 2 workers | 182.543 | +3.2% | 168.633 | 216.01 | 4283 |
| pool | Work stealing, 4 workers | 174.905 | -1.1% | 161.016 | 197.48 | 4281 |
| pool | 6 workers | 179.593 | +1.6% | 165.588 | 188.39 | 4260 |
| pool | Control after | 177.912 | — | 163.906 | 197.75 | 4282 |

</details>

### Paired verification

The [verification run](https://github.com/aglose/tandoor/actions/runs/52820822369)
compared `2532fdb` with `71157d5`. Dispatch `optimized-edits` to compare
that baseline with the checked-out engine. Each of two fresh four-CPU
runners uses Zulu 21, four threads and a 6 GiB heap. Each engine starts
with fresh project outputs for every pair and builds the original APK
offline, then adds the same kept Kotlin class and rebuilds. The order
reverses every pair and starts differently on the two runners. The action
cache stays off. Preparation and clean verification are outside the timer.

Only the one-shot shrink JVM gets `-XX:FreqInlineSize=100`. This changes
HotSpot's own compilation budget, leaving R8's program optimization rules,
threads and heap alone. Median paired time fell **11.7% and 12.2% after
the edit** and **5.1% and 4.9% cold**. Every pair improved, though one
cold pair saved only 1.1%. Maximum cold RSS rose by 38 MiB on runner 0.
The result is specific to this app and runner class. The experiment
compared two Tandoor versions, so it gives no new margin against Gradle.

Every signed APK, final Compose and R8 mapping, and API 28 and 31 install
profile matched across engines and runners for its source state. Both
engines' clean builds of the edited sources also matched the incremental
builds. The signed APK hashes matched those of the earlier Gradle comparison.

Values are baseline / candidate. Times are medians in seconds. Changes
are medians of the three within-pair percentages. RSS is the maximum
individual process reading in MiB.

| Runner | Phase | Wall | Wall change | Shrink | Shrink change | Peak RSS |
|---|---|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505842554) | cold | 399.7 / 379.3 | -5.1% | 223.3 / 200.6 | -10.2% | 5215 / 5253 |
| [0](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505842554) | edit | 241.9 / 216.5 | -11.7% | 223.4 / 197.8 | -12.6% | 4266 / 4227 |
| [1](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505841681) | cold | 268.2 / 254.4 | -4.9% | 154.6 / 141.4 | -9.2% | 5266 / 5204 |
| [1](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505841681) | edit | 173.6 / 153.5 | -12.2% | 159.9 / 140.0 | -13.3% | 4274 / 4273 |

<details>
<summary>Every pair, baseline / candidate</summary>

| Runner | Phase | Pair | First | Wall (s) | Wall change | Shrink (s) | Peak RSS (MiB) | Minimum available (MiB) |
|---|---|---:|---|---:|---:|---:|---:|---:|
| 0 | cold | 1 | baseline | 399.403 / 395.103 | -1.1% | 223.3 / 210.5 | 5031 / 5253 | 9915 / 9666 |
| 0 | cold | 2 | candidate | 400.929 / 379.258 | -5.4% | 223.4 / 200.6 | 5067 / 5148 | 9888 / 9775 |
| 0 | cold | 3 | baseline | 399.749 / 379.183 | -5.1% | 222.9 / 199.7 | 5215 / 5202 | 9719 / 9714 |
| 0 | edit | 1 | baseline | 247.316 / 216.542 | -12.4% | 228.6 / 197.8 | 4239 / 4208 | 10726 / 10746 |
| 0 | edit | 2 | candidate | 241.522 / 220.528 | -8.7% | 223.2 / 202.0 | 4225 / 4199 | 10705 / 10737 |
| 0 | edit | 3 | baseline | 241.875 / 213.667 | -11.7% | 223.4 / 195.3 | 4266 / 4227 | 10666 / 10698 |
| 1 | cold | 1 | candidate | 268.506 / 256.670 | -4.4% | 154.6 / 143.2 | 5151 / 5204 | 9499 / 9467 |
| 1 | cold | 2 | baseline | 267.681 / 254.438 | -4.9% | 155.8 / 141.4 | 5217 / 5136 | 9450 / 9526 |
| 1 | cold | 3 | candidate | 268.220 / 251.622 | -6.2% | 154.3 / 140.0 | 5266 / 5172 | 9381 / 9474 |
| 1 | edit | 1 | candidate | 168.147 / 156.815 | -6.7% | 154.8 / 143.1 | 4251 / 4239 | 10429 / 10442 |
| 1 | edit | 2 | baseline | 173.616 / 151.027 | -13.0% | 159.9 / 137.7 | 4245 / 4273 | 10433 / 10399 |
| 1 | edit | 3 | candidate | 174.811 / 153.488 | -12.2% | 161.5 / 140.0 | 4274 / 4250 | 10405 / 10443 |

</details>

### Delaying tier 4 in the one-shot R8 JVM

The [earlier screen](#r8-settings-tried) tried later tier 4 compilation
and a smaller inlining limit separately. The [new screen](https://github.com/aglose/tandoor/actions/runs/52940767770)
kept the 100-byte inlining limit and delayed tier 4 as well. C2 takes
CPU time away from R8 and has only one shrink step to earn it back.

Seconds for R8 alone, two passes in opposite orders on one EPYC 9V74.
The last column shows CPU-seconds in C2. Disabling C2 saved time on
KotlinConf but cost about 29% on HomeSafe, so we kept both compilers.

| Input | Original | C1 only | Tier 4 ×4 | Tier 4 ×16 | C2 CPU, original → ×16 |
|---|---:|---:|---:|---:|---:|
| KotlinConf | 71.5 / 70.8 | 57.9 / 57.5 | 68.1 / 66.8 | 63.3 / 64.5 | 102 / 103 → 68 / 72 |
| HomeSafe | 148.7 / 150.1 | 193.3 / 192.3 | 146.3 / 145.3 | 142.3 / 143.9 | 152 / 153 → 103 / 104 |

The [whole-build race](https://github.com/aglose/tandoor/actions/runs/52971156284)
used Temurin 21, four CPUs and about 16 GiB on each Linux runner.
HomeSafe `5c903fa` and KotlinConf `2e543d6` each built a clean optimized
APK three times per setting per runner. Downloads were present, action
caching was off and each build started fresh. The [control](https://github.com/aglose/tandoor/commit/61a8052)
had the optional program disabled, and the [candidate](https://github.com/aglose/tandoor/commit/4bf1311)
used the same JVM path with higher thresholds. Both came from `e1751c5`.
The control also had dispatch code for that disabled option. The timing
comparison predates the resource guard.

Original / ×16. Times are medians in seconds. Changes are medians of
within-pair percentages. Memory is the largest drop in machine-wide
available memory, sampled every 250 ms in MiB, including other processes.

| App and runner | Wall | Change | R8 | CPU | Memory |
|---|---:|---:|---:|---:|---:|
| [HomeSafe 1](https://github.com/aglose/tandoor/actions/runs/52971156284/job/164009313383) | 253.8 / 247.1 | −2.6% | 149.9 / 143.2 | 876.6 / 830.8 | 5135 / 4925 |
| [HomeSafe 2](https://github.com/aglose/tandoor/actions/runs/52971156284/job/164009313419) | 258.2 / 255.8 | −1.0% | 155.2 / 151.1 | 900.2 / 871.0 | 5318 / 4891 |
| [KotlinConf 1](https://github.com/aglose/tandoor/actions/runs/52971156284/job/164009313407) | 126.9 / 121.1 | −4.4% | 87.7 / 82.0 | 401.9 / 364.7 | 3136 / 3040 |
| [KotlinConf 2](https://github.com/aglose/tandoor/actions/runs/52971156284/job/164009313414) | 97.0 / 91.7 | −3.5% | 65.9 / 61.7 | 296.5 / 270.7 | 3223 / 3089 |

<details>
<summary>All twelve pairs on four CPUs</summary>

| App and runner | Pair | First | Wall (s) | Change | R8 (s) | CPU (s) | Memory (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|
| HomeSafe 1 | 1 | original | 249.135 / 246.425 | -1.1% | 147.4 / 143.2 | 858.0 / 828.8 | 4988 / 4925 |
| HomeSafe 1 | 2 | ×16 | 253.777 / 247.081 | -2.6% | 149.9 / 143.0 | 876.6 / 830.8 | 4878 / 4836 |
| HomeSafe 1 | 3 | original | 256.558 / 248.485 | -3.1% | 153.4 / 144.4 | 884.6 / 835.2 | 5135 / 4685 |
| HomeSafe 2 | 1 | ×16 | 260.470 / 255.963 | -1.7% | 155.2 / 152.2 | 909.1 / 871.9 | 4949 / 4613 |
| HomeSafe 2 | 2 | original | 255.568 / 253.890 | -0.7% | 151.4 / 149.9 | 891.4 / 866.5 | 4802 / 4449 |
| HomeSafe 2 | 3 | ×16 | 258.238 / 255.751 | -1.0% | 155.7 / 151.1 | 900.2 / 871.0 | 5318 / 4891 |
| KotlinConf 1 | 1 | original | 126.946 / 121.304 | -4.4% | 88.1 / 82.4 | 402.9 / 366.2 | 3136 / 3001 |
| KotlinConf 1 | 2 | ×16 | 126.932 / 119.745 | -5.7% | 87.7 / 80.9 | 401.9 / 360.8 | 3104 / 3040 |
| KotlinConf 1 | 3 | original | 125.906 / 121.081 | -3.8% | 87.0 / 82.0 | 399.0 / 364.7 | 3068 / 2973 |
| KotlinConf 2 | 1 | ×16 | 98.612 / 91.653 | -7.1% | 65.6 / 61.7 | 295.1 / 270.7 | 3223 / 3089 |
| KotlinConf 2 | 2 | original | 94.904 / 91.600 | -3.5% | 65.9 / 61.3 | 296.5 / 267.4 | 3205 / 3001 |
| KotlinConf 2 | 3 | ×16 | 96.962 / 95.117 | -1.9% | 66.9 / 64.3 | 302.5 / 277.2 | 3157 / 3044 |

</details>

The APK race compared the names, sizes, compression methods and CRCs
of unsigned entries, plus hashes of the final mapping, configuration
and seeds. These agreed throughout. It did not compare complete signed
archives or warnings.

R8 still took 58–59% of HomeSafe's wall time and 67–68% of KotlinConf's.
It needs the application classes before it can begin. These pairs did
not time Gradle, so they do not establish how close either build came
to half of Gradle's time.

#### Checking the guarded default against main

The [identity test](https://github.com/aglose/tandoor/blob/f6edb8a52e0066796a014ba4b1587f5a5f2bd0b6/engine/tests/r8_jit.py) compared `99a8cec` with [3150117](https://github.com/aglose/tandoor/commit/3150117),
with the same engine sources apart from the R8 JVM options. Each case
started with an online control to fetch dependencies, then one offline pair.
The test sampled R8's command line. All four tier 4 flags appeared only
on the four-CPU candidate. The machines reported 15,983 MiB and used
a 6 GiB heap. No Gradle timings were collected.

The table gives the offline pairs, original / guarded. These single
checks establish output parity. They are too few for a speed claim.
KotlinConf's APK lost 0.10 s overall despite a shorter shrink step.

| Build | First | Wall (s) | R8 (s) | Memory (MiB) | Files checked | Warnings |
|---|---|---:|---:|---:|---:|---:|
| [HomeSafe APK](https://github.com/aglose/tandoor/actions/runs/52988609581/job/164065239019) | original | 205.90 / 197.19 | 121.17 / 113.48 | 4894 / 4948 | 109 | 55 |
| HomeSafe bundle | guarded | 198.68 / 195.59 | 116.87 / 112.00 | 4599 / 4339 | 109 | 54 |
| [KotlinConf APK](https://github.com/aglose/tandoor/actions/runs/52993625768/job/164082155329) | original | 97.14 / 97.24 | 67.19 / 64.03 | 3139 / 2964 | 95 | 3 |
| KotlinConf bundle | guarded | 99.12 / 94.57 | 68.67 / 61.71 | 3124 / 2963 | 95 | 3 |

The complete APKs and bundles matched byte for byte, including the
signatures on HomeSafe. KotlinConf's release fixture explicitly builds
unsigned archives. The first job passed both HomeSafe checks but stopped
each KotlinConf check at its first unsigned control. The second job
checked KotlinConf in its configured signing mode.

All warnings, profiles, mappings, DEX files and R8 metadata matched.
The only difference among the files checked was HomeSafe's
[`r8/resources.txt` debug log](CI.md#compiled-outputs). R8 can report
different references for the same kept resource. For both the APK and
bundle, the log also differed between two clean builds of the original
engine. The test requires the file to remain present and fails if it
changes only on the candidate. It never rewrites the log.

A further clean KotlinConf APK ran with a two-CPU quota, an 8 GiB
cgroup limit and no swap. The guarded engine saw 2 CPUs and 8,192 MiB,
chose two threads and a 3 GiB heap, and passed none of the four new
flags. All 95 files and three warnings matched. The build took 143.17 s,
used 2,065 MiB by the same machine-wide measure and had zero OOM kills.

The [two-CPU screen](https://github.com/aglose/tandoor/actions/runs/52985309322)
tested the earlier **unguarded** setting with CPU affinity and a 3 GiB
heap. It imposed no machine-wide memory limit. On one KotlinConf runner
the median fell from 236.34 to 222.08 s. Peak memory fell from 2,232
to 2,128 MiB. This single runner gives no basis for changing the default
on small machines.

| KotlinConf pair | First | Wall (s) | R8 (s) | Memory (MiB) |
|---|---|---:|---:|---:|
| 1 | original | 236.337 / 222.075 | 173.0 / 158.9 | 2232 / 2110 |
| 2 | ×16 | 239.237 / 221.698 | 176.0 / 157.7 | 2144 / 2128 |
| 3 | original | 231.913 / 227.872 | 169.4 / 163.4 | 2148 / 2121 |

### Two JVM changes for minified builds

The [KotlinConf comparison](https://github.com/aglose/tandoor/actions/runs/53036410972)
measured each change alone and both together. Sharing the Kotlin compiler saved
work during the compilation that precedes fatal lint checks. Running R8 on C1
avoided spending CPU time on HotSpot’s tier 4 compiler. The compiler count
fell from two to one in separate probes. We also checked the JVM options of
each worker in every timed build.

| Build | Tuned Gradle s | Main s | Share Kotlin s | C1 for R8 s | Both s | Both vs main | Both vs Gradle | Target s | Gap s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| APK | 132.36 | 89.25 | 84.07 | 82.85 | 76.05 | −14.96% | −44.16% | 33.09 | 42.65 |
| Bundle | 137.49 | 87.16 | 80.53 | 79.35 | 75.75 | −13.40% | −45.49% | 34.37 | 41.31 |

Times are medians of six clean builds per case. Percentages and gaps are
medians within pairs. On each runner 0 of 3 pairs per case reached the
target of 25% of Gradle time. R8 alone still took 53.61 s for APKs and
53.42 s for bundles with both changes. The combined build beat main in all
12 rounds, by 9.79–22.25% for APKs and 11.07–18.99% for bundles.

Sharing alone saved a median 6.52% on APKs and 7.34% on bundles. C1 alone
saved 8.21% and 7.72%. Its one loss was APK round 1 on runner 0, 3.34%
slower overall even though R8 took 0.43 s less. Peak memory from main to
both changed from 3,113 to 3,099 MiB on APKs and 3,046 to 3,076 MiB on
bundles. This measures the largest drop in available host memory sampled
every 250 ms. CPU seconds cover the whole machine.

The [harness](https://github.com/aglose/tandoor/blob/cd8d4a7b002807e0d25c64ff15ae745c4bca3069/engine/tests/optimized_pairs.py)
used [main](https://github.com/aglose/tandoor/commit/f6edb8a52e0066796a014ba4b1587f5a5f2bd0b6),
[compiler sharing](https://github.com/aglose/tandoor/commit/6ffffa214605c4b977df8d111b54d6b15985abd9)
and [the R8 patch](https://github.com/aglose/tandoor/commit/8d4d792aa8687334b31f093dfd8c8e718049969b)
on each. The measurements precede integration with newer main, including
the optional native D8 worker. KotlinConf `2e543d6` used Temurin 21, four
CPUs, a 6 GiB engine heap and the [tuned Gradle command](#settings) with
Kotlin in process and C1. Each offline build started fresh with downloads
present and the action cache off. Gradle, main and the three candidates all
ran the same release task with fatal lint checks. The order was main, sharing, C1, both, Gradle on runner 0
in round 1. It reversed with each round and each runner.

All 41 engine comparisons matched on 1,124 files and three warnings,
including complete unsigned APK or bundle bytes, class files, Kotlin
metadata, DEX, shrink reports, mappings and profiles. Each APK comparison to Gradle
reported one difference, identical across engine versions within each round.
The bundle checks reported none.
See the [existing differences](#what-is-not-equal). A separate APK build
with a two-CPU quota, 8 GiB and no swap kept two compiler loads, the
original R8 flags and a 3 GiB heap. It took 119.45 s, used 1,908 MiB
and matched the same outputs with no OOM kill. No speed claim is made for that configuration.

<details>
<summary>Every round and setup costs</summary>

Runner [0](https://github.com/aglose/tandoor/actions/runs/53036410972/job/164225045114)
was an EPYC 9V45 with 15,983 MiB. Runner
[1](https://github.com/aglose/tandoor/actions/runs/53036410972/job/164225045519)
was a Xeon 6975P-C with 15,701 MiB. Elapsed times below are in Gradle /
main / sharing / C1 / both order. Other columns give main / both.

| Build and runner | Round | First | Elapsed s | R8 s | Peak MiB | CPU s |
|---|---:|---|---|---|---|---|
| APK 0 | 1 | main | 124.968 / 77.943 / 77.918 / 80.545 / 70.313 | 52.334 / 49.878 | 3028 / 3099 | 229.0 / 192.2 |
| APK 0 | 2 | gradle | 124.570 / 85.341 / 76.710 / 78.437 / 73.133 | 58.374 / 52.065 | 3113 / 3080 | 251.0 / 200.7 |
| APK 0 | 3 | main | 125.287 / 86.834 / 81.499 / 77.025 / 67.510 | 59.121 / 47.586 | 2887 / 3061 | 254.6 / 185.5 |
| APK 1 | 1 | gradle | 139.429 / 93.578 / 86.909 / 85.163 / 78.973 | 63.886 / 55.15 | 3008 / 3092 | 276.9 / 213.6 |
| APK 1 | 2 | main | 142.653 / 94.578 / 88.053 / 86.691 / 79.047 | 64.391 / 55.214 | 2977 / 2821 | 278.8 / 213.8 |
| APK 1 | 3 | gradle | 142.757 / 91.669 / 86.650 / 85.396 / 78.990 | 61.781 / 55.194 | 3090 / 3000 | 269.6 / 213.7 |
| Bundle 0 | 1 | main | 130.656 / 85.229 / 78.969 / 76.045 / 69.046 | 57.742 / 48.493 | 3046 / 2896 | 250.7 / 188.4 |
| Bundle 0 | 2 | gradle | 128.945 / 81.208 / 75.245 / 75.492 / 70.643 | 55.149 / 49.741 | 2986 / 3076 | 237.7 / 193.3 |
| Bundle 0 | 3 | main | 132.418 / 85.973 / 78.652 / 76.420 / 73.866 | 59.093 / 52.967 | 2881 / 2909 | 252.3 / 200.5 |
| Bundle 1 | 1 | gradle | 144.322 / 90.142 / 84.968 / 83.975 / 78.225 | 60.795 / 54.467 | 3017 / 2974 | 266.2 / 212.0 |
| Bundle 1 | 2 | main | 142.555 / 88.348 / 83.725 / 83.265 / 78.570 | 59.644 / 54.586 | 2784 / 2875 | 262.0 / 212.7 |
| Bundle 1 | 3 | gradle | 143.143 / 89.835 / 82.088 / 82.280 / 77.639 | 60.845 / 53.871 | 2987 / 2910 | 265.7 / 210.6 |

Setup covers SDK and fixture preparation with binaries, JDK and checkout
already available. The initial builds fetch dependencies. The engine
builds outside the rounds also log compiler loads. The sharing probe
uses the populated download store.

| Build and runner | Setup s | Initial Gradle s | Initial main s | Sharing probe s |
|---|---:|---:|---:|---:|
| APK 0 | 35.58 | 202.49 | 86.11 | 80.67 |
| APK 1 | 33.49 | 187.84 | 92.36 | 85.13 |
| Bundle 0 | 22.60 | 199.34 | 85.28 | 80.02 |
| Bundle 1 | 16.52 | 187.37 | 91.97 | 84.61 |

</details>

#### Where C1 applies

The [profile](https://github.com/aglose/tandoor/actions/runs/53029190191)
counted 93.9 MB of uncompressed program classes in KotlinConf and
186.6 MB in HomeSafe. The [earlier isolated test](https://github.com/aglose/tandoor/actions/runs/52940767770/job/163911178466)
also tried enlarged inputs. C1 won at 104.1 MB and lost at 118.4 MB.
This only informed the conservative 96 MiB cutoff. Program size is a
heuristic and shrink cost also depends on the rules. The default applies
only to eligible four-CPU runs without resource shrinking, feature splits
or bytecode instrumentation.

On HomeSafe with the stability analyzer, R8 took 133.91 of 255.22 s
for the APK and 134.05 of 254.81 s for the bundle. Delaying tier 4
further to ×64 raised shrink time to 157.04 and 146.07 s, so we kept ×16.
The signed products, mappings, 11 analyzer reports and warnings matched.
The raw resource debug log varied between main runs and with ×64.
Profile generation already overlapped Compose mapping, which took
6.07 and 6.06 s. Packaging took 0.25 and 1.53 s. This single screen
included no Gradle timing.

## Clean optimized APKs and Play bundles

The [clean profile](https://github.com/aglose/tandoor/actions/runs/52848259682)
used HomeSafe [915a19c](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
with Zulu 21, four threads, a 6 GiB heap and no action cache. Each runner
built once with an empty dependency store and again offline in a new tree.
The SDK and Tandoor executable were already present. The signed artifact
and mapping matched across both builds on each runner.

| Build | Wall (s) | Fetch | Before R8 | R8 | After R8 | Critical path | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| [benchmarkRelease APK](https://github.com/aglose/tandoor/actions/runs/52848259682/job/163599124681), empty store | 255.21 | 0.76 | 108.23 | 139.38 | 6.34 | 253.06 | 5049 |
| APK, offline | 250.89 | 0.001 | 105.63 | 138.92 | 6.30 | 250.21 | 5179 |
| [release bundle](https://github.com/aglose/tandoor/actions/runs/52848259682/job/163599124931), empty store | 265.53 | 1.02 | 110.28 | 144.74 | 7.57 | 261.84 | 5108 |
| Bundle, offline | 260.79 | 0.001 | 109.63 | 143.58 | 7.53 | 260.57 | 5260 |

Before and after refer to the scheduled graph. Fetch and other startup
work are outside it. Each empty store needed 324 files (334 MB). The
project and lock checks before fetch took at most 16 ms. Neither build
ran vital lint. Both used three worker JVMs in sequence.

The [dependency timeline](https://github.com/aglose/tandoor/commit/a7f30e5)
shows where the offline builds spent their time. The eight Kotlin steps
on the longest path took 30.57, 3.04, 14.42, 8.15, 4.27, 37.94, 3.09 and
1.52 seconds for the APK, and 31.55, 3.24, 15.96, 8.75, 4.22, 38.64, 3.28
and 1.70 for the bundle. KSP started immediately and finished in 8.10 and
8.50 seconds alongside the first Kotlin compile. Its consumer finished
by 15.06 and 15.78 seconds. Resource linking finished within one second.

The first chain ran mostly serially. At 56.27 and 59.61 seconds four
Kotlin tasks could run at once. Together they reserved 1,800 of 5,200 MiB
in the scheduler. The longest path was within 0.63 seconds of the whole
scheduled graph, leaving little to gain from reordering. The first JVM
used 272 and 280 CPU-seconds, including 26 and 27 in C1. GC stopped it
for 6.36 and 6.72 seconds. After the last Kotlin step, javac took 0.31
and 0.36 seconds, then profile expansion 1.61 and 1.66 seconds. After
R8, Compose mapping took 6.01 and 6.06 seconds, and packaging 0.23 and
1.41 seconds.

There was no separate library dex conversion on the way to R8. The
existing ABI writer reads finished class files. It cannot provide earlier
headers for inline bodies or plugin-generated declarations. R8 needs the
program classes and expanded profile, and reads library classes inside
`R8.run`. Earlier measurements put JVM startup and command preparation
under 0.74 seconds. We kept a single live worker, kept verification on
and did not try a separate CDS training build.

### Screening the compiler JVM

The [first screen](https://github.com/aglose/tandoor/actions/runs/52848449147)
ran the APK graph up to R8 on four runners. Each measured four settings
once between two C1 controls, always offline from fresh outputs. Every
run produced the same 8,176 Kotlin and Java class files. These percentages
compare time **before shrink** with the mean of the two controls on the
same runner. They are exploratory, and exclude R8 and packaging.

| [Setting](https://github.com/aglose/tandoor/commit/b3a57b2) | First control (s) | Trial (s) | Last control (s) | Change | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|
| C1 inline limit 70 | 115.12 | 119.97 | 114.48 | +4.5% | 5749 |
| C1 inline limit 20 | 115.12 | 113.03 | 114.48 | -1.5% | 5266 |
| Thresholds ×0.25 | 115.12 | 117.36 | 114.48 | +2.2% | 5016 |
| Thresholds ×4 | 115.12 | 115.10 | 114.48 | +0.3% | 5378 |
| C2 defaults | 163.28 | 177.92 | 166.98 | +7.7% | 5132 |
| C2 hot inline limit 100 | 163.28 | 150.01 | 166.98 | -9.2% | 6335 |
| C2 hot inline limit 40 | 163.28 | 142.71 | 166.98 | -13.6% | 5108 |
| C2 limit 100 and later tier 4 | 163.28 | 161.10 | 166.98 | -2.4% | 4989 |
| NewRatio=1 | 118.98 | 118.41 | 119.68 | -0.8% | 5978 |
| Initial heap 6 GiB | 118.98 | 115.02 | 119.68 | -3.6% | 5153 |
| Two GC threads | 118.98 | 119.00 | 119.68 | -0.3% | 5107 |
| G1 | 118.98 | 130.91 | 119.68 | +9.7% | 5177 |
| Disable incremental compilation | 85.29 | 81.99 | 89.80 | -6.3% | 5249 |
| Let Kotlin load plugins itself | 85.29 | 80.24 | 89.80 | -8.3% | 5843 |
| Share a build session per compiler | 85.29 | 82.66 | 89.80 | -5.6% | 5056 |
| Disable lookup tracking | 85.29 | 86.87 | 89.80 | -0.8% | 5204 |

The [second screen](https://github.com/aglose/tandoor/actions/runs/52852824473)
used two more runners with opposite trial orders. Each setting now allowed
C2 with a 40-byte frequent inlining limit unless indicated. All 8,176 class
files still matched. Times are seconds before R8, with changes relative
to each runner's own C1 controls.

| [Trial](https://github.com/aglose/tandoor/commit/ad74850) | [Left](https://github.com/aglose/tandoor/actions/runs/52852824473/job/163614506650) | [Right](https://github.com/aglose/tandoor/actions/runs/52852824473/job/163614506566) |
|---|---:|---:|
| C1 controls, before / after | 113.07 / 113.47 | 169.80 / 168.63 |
| C2, limit 40 | 106.22 (−6.2%) | 150.40 (−11.1%) |
| Limit 20 | 109.85 (−3.0%) | 150.01 (−11.3%) |
| Two JIT threads | 103.94 (−8.2%) | 140.04 (−17.2%) |
| Let Kotlin load plugins itself | 92.27 (−18.5%) | 124.08 (−26.7%) |
| Initial heap 6 GiB | 108.02 (−4.6%) | 149.32 (−11.8%) |
| Share a build session per compiler | 105.96 (−6.5%) | 148.72 (−12.1%) |

The largest gain came from loading the Kotlin compiler once instead of
twice. With a single compiler, C2 used 94 and 118 CPU-seconds, down from
110 and 136 with the same inlining limit and two compiler copies. We did
not disable incremental compilation or lookup tracking, change GC or keep
sessions open. The JIT thread count stayed at the JVM default.

### Full clean pairs

Each group below uses four new Temurin 21 runners, two for the
`benchmarkRelease` APK and two for the `release` Play bundle. Each runner
reverses the order between three pairs and starts opposite its counterpart.
Every timed command uses four threads, 6 GiB, `--once --locked --offline`,
fresh project outputs and `TANDOOR_CACHE=off`. The APK uses the public
startup fixture. Bundles use a synthetic Firebase client and one throwaway
RSA signing key per runner. Signed bundles can only be compared within
a runner. Each pair must reproduce the signed artifact and final mapping,
plus the APK install profiles for API 28 and 31. The lock must stay intact.

Tables show baseline / candidate. Times are medians, RSS the maximum
for any one process. Changes are the medians of the three within-pair
percentages. The machines differed substantially, so only compare the two
engines within a row. A runner number in another table is a new machine.

#### C2 alone

[First comparison](https://github.com/aglose/tandoor/actions/runs/52852765324)
of `aa5f23c` and `4358f1b`. Only the compiler JVM switched to tiered
compilation with `-XX:FreqInlineSize=40`. The separate R8 worker retained
its 100-byte limit. Three of four runners fell short of a 3% improvement.
One APK pair slowed down 4.2%. We ruled out changing the JIT alone.

| Build and runner | Wall (s) | Change | Before R8 (s) | Change | R8 (s) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| APK 0 | 239.1 / 248.1 | -1.3% | 99.0 / 103.0 | +1.1% | 134.6 / 138.9 | 5221 / 5167 |
| APK 1 | 253.2 / 250.8 | -1.0% | 107.6 / 102.4 | -4.8% | 141.0 / 142.7 | 5191 / 5094 |
| Bundle 0 | 393.0 / 376.0 | -4.3% | 175.8 / 155.8 | -11.5% | 207.4 / 209.5 | 5232 / 5259 |
| Bundle 1 | 257.3 / 246.8 | -2.1% | 107.5 / 99.3 | -6.0% | 141.8 / 140.0 | 5218 / 5128 |

<details>
<summary>All alternating pairs</summary>

| Build and runner | Pair | First | Wall (s) | Change | Before R8 (s) | R8 (s) | After R8 (s) | RSS (MiB) | Minimum available (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| APK 0 | 1 | baseline | 251.5 / 248.1 | -1.4% | 102.0 / 103.0 | 143.8 / 139.4 | 5.6 / 5.6 | 5044 / 4723 | 9883 / 10202 |
| APK 0 | 2 | candidate | 239.1 / 249.2 | +4.2% | 99.0 / 104.6 | 134.6 / 138.9 | 5.4 / 5.6 | 5221 / 5167 | 9716 / 9781 |
| APK 0 | 3 | baseline | 235.9 / 232.9 | -1.3% | 97.3 / 98.4 | 133.1 / 129.0 | 5.5 / 5.4 | 5047 / 4783 | 9886 / 10165 |
| APK 1 | 1 | candidate | 252.0 / 250.8 | -0.5% | 107.6 / 102.4 | 138.1 / 142.0 | 6.3 / 6.3 | 5186 / 5094 | 9476 / 9588 |
| APK 1 | 2 | baseline | 253.2 / 250.5 | -1.0% | 105.6 / 101.4 | 141.0 / 142.7 | 6.5 / 6.3 | 5191 / 4615 | 9470 / 10064 |
| APK 1 | 3 | candidate | 259.5 / 253.8 | -2.2% | 109.2 / 103.1 | 144.0 / 144.4 | 6.3 / 6.3 | 5133 / 5088 | 9529 / 9577 |
| Bundle 0 | 1 | baseline | 392.8 / 373.6 | -4.9% | 175.8 / 154.2 | 207.1 / 209.4 | 9.9 / 10.0 | 5232 / 5259 | 9711 / 9668 |
| Bundle 0 | 2 | candidate | 393.4 / 376.6 | -4.3% | 176.0 / 155.8 | 207.4 / 210.8 | 9.9 / 9.9 | 5157 / 5254 | 9771 / 9681 |
| Bundle 0 | 3 | baseline | 393.0 / 376.0 | -4.3% | 174.1 / 156.4 | 208.9 / 209.5 | 10.0 / 10.0 | 5194 / 5227 | 9716 / 9705 |
| Bundle 1 | 1 | candidate | 257.3 / 246.8 | -4.1% | 107.9 / 99.2 | 141.8 / 140.0 | 7.5 / 7.5 | 5218 / 4675 | 9443 / 9977 |
| Bundle 1 | 2 | baseline | 257.4 / 251.9 | -2.1% | 107.5 / 103.4 | 142.3 / 140.9 | 7.5 / 7.5 | 5171 / 5128 | 9491 / 9518 |
| Bundle 1 | 3 | candidate | 250.8 / 245.5 | -2.1% | 105.6 / 99.3 | 137.7 / 138.7 | 7.5 / 7.5 | 5151 / 4826 | 9494 / 9827 |

</details>

#### One compiler and limited tiered compilation

The [combined run](https://github.com/aglose/tandoor/actions/runs/52857399257)
compared `8d0652d` with `5492827`. It used the same 40-byte inlining
limit for the compiler, and let Kotlin load Metro in its own plugin
loader. The compiler class path already contains the other approved
plugins. Metro and its bundled dependencies stay out of that class path.
The worker passes the same ordered `-Xplugin` arguments and options.

From this run onward, both versions built their Java helpers outside the
timer. The unmeasured builds counted definitions of `K2JVMCompiler` via
JVM class-load logging. All four runners went from two definitions to
one. Each version also had to reproduce the same changed output after
adding a kept class to the app. All checks passed.

All 12 pairs improved, yet the first APK runner saved only 0.6% overall.
Its pre-R8 work fell 8.8% while R8 took longer in all three pairs. On
the second APK and bundle runners the largest RSS increased by 812 and
853 MiB respectively. At least 8,838 MiB remained available.

| Build and runner | Wall (s) | Change | Before R8 (s) | Change | R8 (s) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| APK 0 | 229.4 / 228.5 | -0.6% | 93.3 / 85.1 | -8.8% | 128.1 / 134.9 | 5223 / 4989 |
| APK 1 | 296.9 / 266.6 | -10.2% | 124.5 / 98.2 | -22.0% | 163.8 / 161.3 | 5257 / 6069 |
| Bundle 0 | 237.3 / 225.5 | -5.0% | 97.3 / 87.4 | -11.0% | 137.1 / 130.5 | 5246 / 5106 |
| Bundle 1 | 277.6 / 254.4 | -9.0% | 114.6 / 93.7 | -18.7% | 155.8 / 152.6 | 5219 / 6072 |

<details>
<summary>All alternating pairs</summary>

| Build and runner | Pair | First | Wall (s) | Change | Before R8 (s) | R8 (s) | After R8 (s) | RSS (MiB) | Minimum available (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| APK 0 | 1 | baseline | 229.4 / 228.5 | -0.4% | 93.3 / 85.1 | 130.6 / 137.9 | 5.4 / 5.5 | 5200 / 4885 | 9744 / 10059 |
| APK 0 | 2 | candidate | 230.6 / 229.3 | -0.6% | 97.0 / 88.8 | 128.1 / 134.9 | 5.5 / 5.5 | 5115 / 4989 | 9829 / 9973 |
| APK 0 | 3 | baseline | 220.1 / 214.2 | -2.7% | 90.7 / 80.2 | 123.9 / 128.6 | 5.4 / 5.4 | 5223 / 4870 | 9725 / 10084 |
| APK 1 | 1 | candidate | 294.4 / 262.4 | -10.9% | 124.1 / 96.0 | 163.2 / 159.4 | 7.1 / 7.0 | 5211 / 6069 | 9688 / 8844 |
| APK 1 | 2 | baseline | 296.9 / 266.6 | -10.2% | 126.0 / 98.2 | 163.8 / 161.3 | 7.0 / 7.1 | 5163 / 4890 | 9748 / 9993 |
| APK 1 | 3 | candidate | 297.1 / 269.0 | -9.5% | 124.5 / 98.6 | 165.5 / 163.3 | 7.1 / 7.0 | 5257 / 5042 | 9670 / 9837 |
| Bundle 0 | 1 | baseline | 243.5 / 235.8 | -3.2% | 98.1 / 87.4 | 138.9 / 141.7 | 6.4 / 6.6 | 5119 / 5084 | 9811 / 9846 |
| Bundle 0 | 2 | candidate | 237.3 / 225.5 | -5.0% | 93.6 / 89.6 | 137.1 / 129.3 | 6.5 / 6.5 | 5161 / 5106 | 9775 / 9830 |
| Bundle 0 | 3 | baseline | 237.0 / 218.9 | -7.6% | 97.3 / 82.0 | 133.2 / 130.5 | 6.5 / 6.3 | 5246 / 4873 | 9692 / 10069 |
| Bundle 1 | 1 | candidate | 273.5 / 254.4 | -7.0% | 114.6 / 93.7 | 150.8 / 152.6 | 8.1 / 8.0 | 5219 / 5066 | 9715 / 9853 |
| Bundle 1 | 2 | baseline | 277.6 / 246.3 | -11.3% | 113.7 / 90.7 | 155.8 / 147.5 | 8.1 / 8.1 | 5140 / 6072 | 9801 / 8838 |
| Bundle 1 | 3 | candidate | 283.8 / 258.1 | -9.0% | 118.5 / 96.3 | 157.1 / 153.7 | 8.1 / 8.1 | 5114 / 4974 | 9809 / 9936 |

</details>

#### One compiler with C1

The [compiler sharing control](https://github.com/aglose/tandoor/actions/runs/52859646657)
compared the same baseline with `1886995`, using the shared compiler
and the existing C1 policy. Every runner loaded one compiler instead of
two. The gains exceeded 3% on two of the four runners. All four saw
higher peak RSS. The screens above compare both JIT policies on the same
machines where indicated. This group of full builds used fresh machines,
so it cannot quantify the additional gain from switching C1 to C2.

| Build and runner | Wall (s) | Change | Before R8 (s) | Change | R8 (s) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| APK 0 | 222.8 / 219.7 | -0.5% | 85.6 / 86.3 | +0.7% | 131.5 / 125.9 | 5251 / 5911 |
| APK 1 | 330.5 / 318.4 | -3.7% | 139.8 / 128.0 | -7.5% | 182.9 / 180.0 | 5289 / 6085 |
| Bundle 0 | 253.4 / 249.8 | -0.9% | 107.5 / 100.2 | -5.7% | 138.4 / 142.7 | 5193 / 6257 |
| Bundle 1 | 387.8 / 368.5 | -3.9% | 169.5 / 160.9 | -5.0% | 205.1 / 198.3 | 5186 / 5949 |

<details>
<summary>All alternating pairs</summary>

| Build and runner | Pair | First | Wall (s) | Change | Before R8 (s) | R8 (s) | After R8 (s) | RSS (MiB) | Minimum available (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| APK 0 | 1 | baseline | 222.8 / 225.1 | +1.1% | 85.6 / 86.3 | 131.9 / 133.6 | 5.2 / 5.2 | 5251 / 5911 | 9707 / 9061 |
| APK 0 | 2 | candidate | 220.8 / 219.7 | -0.5% | 84.0 / 88.6 | 131.5 / 125.9 | 5.3 / 5.1 | 5149 / 5352 | 9794 / 9601 |
| APK 0 | 3 | baseline | 230.9 / 203.6 | -11.8% | 95.0 / 80.5 | 130.9 / 118.1 | 5.0 / 5.0 | 5201 / 5842 | 9752 / 9101 |
| APK 1 | 1 | candidate | 332.2 / 322.0 | -3.1% | 140.9 / 128.0 | 183.0 / 185.7 | 8.2 / 8.2 | 5289 / 5971 | 9617 / 8928 |
| APK 1 | 2 | baseline | 330.5 / 318.4 | -3.7% | 139.8 / 130.1 | 182.4 / 180.0 | 8.2 / 8.3 | 5249 / 6085 | 9650 / 8806 |
| APK 1 | 3 | candidate | 329.0 / 313.7 | -4.6% | 137.7 / 127.4 | 182.9 / 178.1 | 8.4 / 8.1 | 5224 / 5803 | 9682 / 9108 |
| Bundle 0 | 1 | baseline | 257.3 / 249.8 | -2.9% | 108.3 / 99.6 | 141.4 / 142.7 | 7.5 / 7.5 | 5151 / 6257 | 9496 / 8419 |
| Bundle 0 | 2 | candidate | 251.8 / 249.6 | -0.9% | 106.2 / 100.2 | 138.1 / 141.9 | 7.4 / 7.5 | 5193 / 5831 | 9432 / 8810 |
| Bundle 0 | 3 | baseline | 253.4 / 253.9 | +0.2% | 107.5 / 101.8 | 138.4 / 144.5 | 7.5 / 7.5 | 5112 / 5977 | 9509 / 8677 |
| Bundle 1 | 1 | candidate | 387.8 / 372.5 | -3.9% | 169.5 / 161.1 | 207.6 / 200.9 | 10.6 / 10.5 | 5145 / 5949 | 9748 / 8966 |
| Bundle 1 | 2 | baseline | 393.2 / 368.5 | -6.3% | 177.5 / 159.8 | 205.1 / 198.3 | 10.5 / 10.3 | 5186 / 5949 | 9725 / 8959 |
| Bundle 1 | 3 | candidate | 375.9 / 368.2 | -2.1% | 168.6 / 160.9 | 197.0 / 197.0 | 10.2 / 10.1 | 5096 / 5897 | 9817 / 9040 |

</details>

#### Final policy on four fresh runners

The [confirmation run](https://github.com/aglose/tandoor/actions/runs/52866451371)
compared `8d0652d` with [69825df](https://github.com/aglose/tandoor/commit/69825df).
Only clean one-shot minified builds with enough resources and a mix of
eligible Kotlin 2.5.0 modules with and without Metro get the combined
change. See the [selection rules](DESIGN.md#sharing-the-kotlin-compiler). Each baseline
loaded two compilers and each candidate loaded one. Sampling confirmed
C1 on every baseline and the 40-byte limit on every candidate.

Median paired wall time fell **5.0–8.4% for the APK** and **9.4–10.1% for
the bundle**. Pre-R8 time fell 13.2–23.1%. All 12 pairs improved, the
smallest gain being 4.1%. Maximum process RSS rose by 804 MiB on the
second bundle runner, with 8,692 MiB still available. The other three
peaks fell. All signed outputs, mappings and APK install profiles
matched by source state within their runners. All mappings, APKs and
install profiles also matched across runners by variant and source state.

| Build and runner | Wall (s) | Change | Before R8 (s) | Change | R8 (s) | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| APK 0 | 209.7 / 192.5 | -8.4% | 85.9 / 72.6 | -15.5% | 118.6 / 115.0 | 5234 / 5110 |
| APK 1 | 225.3 / 215.0 | -5.0% | 91.6 / 79.3 | -13.2% | 128.2 / 130.4 | 5228 / 5130 |
| Bundle 0 | 260.3 / 236.0 | -9.4% | 108.7 / 86.6 | -20.2% | 144.0 / 141.8 | 5222 / 5052 |
| Bundle 1 | 258.0 / 232.0 | -10.1% | 109.8 / 84.0 | -23.1% | 141.3 / 140.5 | 5137 / 5941 |

<details>
<summary>All alternating pairs</summary>

| Build and runner | Pair | First | Wall (s) | Change | Before R8 (s) | R8 (s) | After R8 (s) | RSS (MiB) | Minimum available (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| APK 0 | 1 | baseline | 209.7 / 191.9 | -8.5% | 88.2 / 71.8 | 116.6 / 115.0 | 4.9 / 5.1 | 5138 / 5110 | 9812 / 9849 |
| APK 0 | 2 | candidate | 208.2 / 193.7 | -7.0% | 84.5 / 75.3 | 118.6 / 113.4 | 5.1 / 5.0 | 5143 / 5034 | 9821 / 9911 |
| APK 0 | 3 | baseline | 210.2 / 192.5 | -8.4% | 85.9 / 72.6 | 119.2 / 115.0 | 5.0 / 4.9 | 5234 / 5006 | 9708 / 9926 |
| APK 1 | 1 | candidate | 225.3 / 200.9 | -10.8% | 91.6 / 75.4 | 128.2 / 120.1 | 5.4 / 5.3 | 5186 / 5086 | 9764 / 9871 |
| APK 1 | 2 | baseline | 224.2 / 215.0 | -4.1% | 91.4 / 79.3 | 127.4 / 130.4 | 5.3 / 5.2 | 5228 / 5003 | 9744 / 9954 |
| APK 1 | 3 | candidate | 227.3 / 215.8 | -5.0% | 92.1 / 79.9 | 129.8 / 130.5 | 5.3 / 5.3 | 5166 / 5130 | 9780 / 9978 |
| Bundle 0 | 1 | baseline | 260.3 / 239.0 | -8.2% | 108.7 / 86.7 | 144.0 / 144.8 | 7.5 / 7.5 | 5026 / 4809 | 9622 / 9835 |
| Bundle 0 | 2 | candidate | 259.0 / 233.3 | -9.9% | 106.3 / 85.2 | 145.1 / 140.6 | 7.5 / 7.5 | 5132 / 4949 | 9496 / 9679 |
| Bundle 0 | 3 | baseline | 260.4 / 236.0 | -9.4% | 109.3 / 86.6 | 143.5 / 141.8 | 7.5 / 7.5 | 5222 / 5052 | 9429 / 9575 |
| Bundle 1 | 1 | candidate | 261.6 / 236.4 | -9.6% | 109.8 / 85.7 | 144.1 / 143.2 | 7.6 / 7.6 | 5112 / 5067 | 9548 / 9589 |
| Bundle 1 | 2 | baseline | 257.2 / 229.0 | -11.0% | 110.4 / 82.6 | 139.3 / 139.0 | 7.5 / 7.5 | 5137 / 5941 | 9517 / 8692 |
| Bundle 1 | 3 | candidate | 258.0 / 232.0 | -10.1% | 109.2 / 84.0 | 141.3 / 140.5 | 7.5 / 7.5 | 5056 / 5118 | 9600 / 9544 |

</details>

To repeat, dispatch the Android migration gate with `suite=clean-optimized`.
It compares the dispatched ref against `8d0652d`. This measures HomeSafe
on four-CPU Linux runners. No other app, heap size, restored action
cache or Gradle comparison was measured here. The 4 MiB source threshold
limits the change to large builds and is not a measured break-even point.
The measured policy was carried onto `297751f` after the clean debug and
compiler-plugin cache changes landed.

## Compiling for clean lint

Standalone, non-vital lint can now use the [shared Kotlin compiler](DESIGN.md#sharing-the-kotlin-compiler)
on large mixed Metro projects. This changes only how the worker loads plugins
and compiles hot code. The [comparison](https://github.com/aglose/tandoor/commit/09a3f5a)
ran HomeSafe at `5c903fa` against `438a8a0` on two four-CPU Linux runners
([0](https://github.com/aglose/tandoor/actions/runs/52926820760),
[1](https://github.com/aglose/tandoor/actions/runs/52931201219)). Each timed
`lint :androidApp --variant debug --once --locked --json --offline` started
from downloads alone with the action cache off, Temurin 21 and SDK tools 24.0.

Median wall time fell from 229.4 to 215.2 s. The median paired change was
−5.8%, with all six pairs faster. CPU time rose in every pair. The new
compiler takes advantage of spare CPU early in the build, leaving less
room to overlap analysis with compilation. The highest observed memory
use rose from 9,730 to 10,512 MiB. The server, vital lint, two-thread
runs and the default 3 GiB compiler heap on an 8 GiB machine keep their
previous policy.

Each cell gives base / change. The split is the creation of `LintJobs.java`
after compiling and preparing reports. CPU is machine-wide busy time and
memory is the largest drop in available memory sampled every 250 ms.

| Runner | Pair | First | Wall (s) | Change | Before lint (s) | Lint and finish (s) | CPU (s) | Memory (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| 0 | 1 | base | 245.3 / 225.1 | -8.3% | 119.0 / 95.7 | 126.3 / 129.4 | 778.2 / 801.9 | 9730 / 10512 |
| 0 | 2 | change | 246.5 / 229.7 | -6.8% | 118.3 / 99.1 | 128.2 / 130.7 | 782.3 / 822.8 | 9505 / 9475 |
| 0 | 3 | base | 252.1 / 231.1 | -8.3% | 119.2 / 102.5 | 133.0 / 128.6 | 812.3 / 818.5 | 9492 / 9453 |
| 1 | 1 | change | 211.7 / 201.5 | -4.8% | 97.8 / 86.7 | 113.9 / 114.9 | 686.6 / 732.8 | 9398 / 9516 |
| 1 | 2 | base | 213.5 / 205.3 | -3.9% | 95.7 / 87.8 | 117.8 / 117.4 | 698.5 / 746.9 | 9513 / 9425 |
| 1 | 3 | change | 206.6 / 201.1 | -2.6% | 97.8 / 87.2 | 108.7 / 113.9 | 667.7 / 731.1 | 9385 / 9413 |

Every run reproduced the same 8,237 files on its runner, including classes,
17 reports, their text and status, and derived baselines. The complete JSON
including warnings matched byte for byte. Source baselines and locks stayed
unchanged. The worker ran with C1 on the base and a 40-byte hot inlining
limit on the change. The [compiler fixture](tests/lint_keep.py) also counts
compiler loads with both policies.

## Lint that skips

Tandoor used to analyse all 17 lint reports of HomeSafe again on every run. The
table compares that engine with one that keeps results, on three fresh four-CPU
runners with two alternating pairs each. Both use `TANDOOR_THREADS=2`, a 4 GiB
heap, `--offline` and no action cache. Clean means without Tandoor's outputs. Each
edit adds one Kotlin file with a finding to a module and follows the phase above
it. Seconds are pair 1 / pair 2, and the change is that of their medians. RSS is
the largest single process in any run of the phase, original / changed.

| Runner | Phase | Original (s) | Changed (s) | Change | Reports analysed | Peak RSS (MiB) |
|---|---|---:|---:|---:|---:|---:|
| [1](https://github.com/aglose/tandoor/actions/runs/52786647570) | Clean | 292.4 / 286.8 | 292.9 / 289.6 | +0.6% | 17 | 4640 / 4430 |
| 1 | Nothing changed | 158.5 / 155.4 | 0.6 / 0.6 | -99.6% | 0 | 3747 / 30 |
| 1 | Edit in `features/atlas` | 176.8 / 172.0 | 52.6 / 51.1 | -70.3% | 3 | 3737 / 1934 |
| 1 | Edit in `core-model` | 170.4 / 168.8 | 143.3 / 142.3 | -15.8% | 14 | 3718 / 3732 |
| [2](https://github.com/aglose/tandoor/actions/runs/52786660234) | Clean | 195.2 / 206.0 | 196.3 / 210.3 | +1.3% | 17 | 4654 / 4621 |
| 2 | Nothing changed | 109.0 / 114.8 | 0.5 / 0.6 | -99.5% | 0 | 3728 / 30 |
| 2 | Edit in `features/atlas` | 122.4 / 126.4 | 36.3 / 39.9 | -69.4% | 3 | 3681 / 1990 |
| 2 | Edit in `core-model` | 116.3 / 119.6 | 100.8 / 108.4 | -11.3% | 14 | 3710 / 3728 |
| [3](https://github.com/aglose/tandoor/actions/runs/52776373041) | Clean | 265.7 / 285.7 | 269.3 / 281.1 | -0.2% | 17 | 4451 / 4636 |
| 3 | Nothing changed | 145.4 / 155.6 | 0.5 / 0.6 | -99.6% | 0 | 3681 / 30 |
| 3 | Edit in `features/atlas` | 159.4 / 171.1 | 47.4 / 51.5 | -70.1% | 3 | 3762 / 2013 |
| 3 | Edit in `core-model` | 156.8 / 164.2 | 127.2 / 139.0 | -17.1% | 14 | 3715 / 3676 |

A run without a change starts no Java at all. An edit in
`features/atlas` reruns three reports. Most modules use `core-model`, so an edit
there reruns 14 and saves little. A clean run differs by -0.2 to +1.3%, within
the 1 to 8% between two identical runs on one runner.

In every phase both engines wrote the same bytes into all report files, and the
original engine analyses everything each time. A clean run after both edits gave
the same bytes again. Runners 1 and 2 ran `022a5d6` against `1517883`, runner 3 the
older `37e052d` against `ff1650e`. Later commits put a few more files on the list
that decides whether lint runs and give lint its name in the descriptor. They were
not timed again.

Not measured here: runs without `--offline`, and projects with one combined report, which runs as a whole.

## Clean lint

A fresh runner has no results to skip. This is where its time went on HomeSafe, 17
reports, four CPUs, `TANDOOR_THREADS=4`, 6 GiB for Kotlin, three reports side by side
in one Java process with a 4 GiB heap, all as HomeSafe's own gate runs it.

| Part of a clean `tandoor lint` | Time |
|---|---:|
| Tandoor compiles the modules and merges manifests | 107 to 167 s, 43 to 45% |
| Lint's Java process | 131 to 219 s |
| - Java starts, before the first report | 1.2 to 1.8 s |
| - lanes without a report at the end | 1 to 3 s in all |
| - pauses of the garbage collector, which are part of all others | 11 to 14 s |

These are clean runs in eight jobs, each on a runner of its own, 238 to 386 s in total. In
HomeSafe's gate the tests have compiled everything, so there the Java process is nearly
all of it. Where that was counted, it kept 3.9 of the four processors busy, and the
compilation before it 2.6.
Of 500 to 832 s of processor time in lint's process, Java's thorough compiler took 15%,
the garbage collector 5 to 8% and the fast compiler 4%.

Samples of the threads that make reports, from before the changes
([run](https://github.com/aglose/tandoor/actions/runs/52811616971)):

| Work | Share |
|---|---:|
| Checks of Kotlin and Java sources, with all analysis they ask for | 79% |
| - of that, finding the method in a jar for a Kotlin function or property | 28% |
| `JoinEffectDetector`, one check that follows values through the whole module | 17% |
| Class path, compiler environment and databases for all 17 reports | 3% |

No module is analysed for two reports, so there is nothing to share between them. The
`resources` module takes as long as the largest ones, though nobody wrote Kotlin in it:
Compose generates accessors for about 5,000 strings. Tandoor hands them to lint as
ordinary sources. Lint would skip them if they were marked as generated, but might then
miss findings, so they are not.

### What changed

- **Methods are looked up once.** A HomeSafe run asks 2.1 million times which method a
  Kotlin function stands for, and 99.6% of these are repeats. The share above fell to
  6%, and lint allocated 68 instead of 98 GB.
- **No collections because of compiled code.** Java collected the whole heap each time it
  had filled another sixth of the room for compiled code, 4 to 6 s in each run.

Only lint's Java process, two alternating pairs on each runner, seconds. All reports and
lint's text had the same bytes.

| Change | Runner | Without | With | Change |
|---|---|---:|---:|---:|
| Methods looked up once | [1](https://github.com/aglose/tandoor/actions/runs/52828442199) | 135.1 / 135.4 | 121.5 / 123.7 | -9.3% |
| | [2](https://github.com/aglose/tandoor/actions/runs/52833097151) | 208.6 / 207.1 | 179.5 / 176.5 | -14.4% |
| Compiled code, on top of that | [3](https://github.com/aglose/tandoor/actions/runs/52843622905) | 121.6 / 120.5 | 115.4 / 117.5 | -3.8% |
| | [4](https://github.com/aglose/tandoor/actions/runs/52843631736) | 150.2 / 147.9 | 140.8 / 144.7 | -4.2% |
| | [5](https://github.com/aglose/tandoor/actions/runs/52851154506) | 101.7 / 103.0 | 99.1 / 100.8 | -2.3% |

The whole `tandoor lint` against `6446619`, the commit of main before both changes, two
alternating pairs on each of two more runners. Each edit follows the phase above it. RSS is
the largest single process in any run of the phase.

| Runner | Phase | Before (s) | After (s) | Change | Peak RSS (MiB) |
|---|---|---:|---:|---:|---:|
| [6](https://github.com/aglose/tandoor/actions/runs/52851114846) | Clean | 240.5 / 244.7 | 219.7 / 228.7 | -7.6% | 5059 / 5137 |
| 6 | Nothing changed | 0.50 / 0.50 | 0.52 / 0.54 | +5.8% | 33 / 32 |
| 6 | Edit in `features/atlas` | 45.7 / 49.0 | 43.0 / 44.9 | -7.1% | 2290 / 2170 |
| 6 | Edit in `core-model` | 120.8 / 126.2 | 106.8 / 110.1 | -12.2% | 4621 / 4780 |
| [7](https://github.com/aglose/tandoor/actions/runs/52851124770) | Clean | 242.3 / 236.0 | 224.2 / 218.6 | -7.4% | 5024 / 5152 |
| 7 | Nothing changed | 0.50 / 0.50 | 0.52 / 0.51 | +3.6% | 32 / 32 |
| 7 | Edit in `features/atlas` | 45.0 / 45.1 | 43.3 / 40.7 | -6.8% | 2317 / 2152 |
| 7 | Edit in `core-model` | 121.0 / 124.5 | 106.3 / 103.6 | -14.5% | 4506 / 4747 |

All report files had the same bytes on both sides, and again in a clean run after both
edits. A run without a change took 0.01 to 0.04 s longer. Tandoor now also looks for a
`pin-set` that may expire. On the fastest runner the second change alone saved less than
the 3% that was asked of it.

### What was tried and left out

Two alternating runs of lint's process on one runner, against what was current then. A
range means two runners. Unless noted, all reports had the same bytes.

| Setting | Change |
|---|---:|
| One report at a time | +50.3% |
| Two at a time | +3.1% |
| Four at a time | -0.6 to +1.6% on five runners, about 0.6 GiB more memory |
| Java's own thresholds for the thorough compiler | +5.0% |
| Only the fast compiler | +82.5% |
| One compiler thread less | +2.0% |
| Two threads for the garbage collector | +6%, two runs against one |
| Serial collector | +19%, two runs against one |
| 6 GiB heap | +2%, one run against one |
| 6 GiB heap, 3 GiB of it for new objects | +4%, two runs against one |
| Archive of loaded classes (AppCDS) | -2.5%, without the time to make it, which a fresh runner has to spend |
| No verification of loaded classes | -0.3% |
| More room for classes at the start | -0.9 to -3.2%, and nothing on top of the change for compiled code |
| The same with a 5 GiB heap | -0.2 to -2.1% |
| Lint while modules still compile | -2.5 to -9.7% of the whole run, at best |

The job for heap and collector was cancelled near its end, so its percentages come from
fewer runs. The last row is an upper bound: lint got a finished copy of the project 15 s
after the compilation of another one had started. Real reports would have to wait for the
classes they read, two large Java processes would share 16 GB, and where tests have
compiled the app before, as in HomeSafe's gate, nothing would be gained.

With four reports at a time, 13 of them had other text on the console. Lint's XML parser
then says, with the time, that more than three of it are at work. The report files were the
same. Tandoor runs four on larger machines and now leaves this line out, after which the
text [was the same](https://github.com/aglose/tandoor/actions/runs/52851154506). The profiler also
saw 5% of the time in making `NullPointerException`s. Java's own log of exceptions
[has none](https://github.com/aglose/tandoor/actions/runs/52834539012), so that was wrong.

### Hot method inlining in SDK lint

With three reports running at once, Java spent about 70 CPU-seconds in
C2 in the [flight recording experiment](https://github.com/aglose/tandoor/actions/runs/52834539012).
K2 session creation accounted for just 2.6% of lint worker samples. Jar
symbol resolution accounted for 5.3%, including 3.2% for properties. We
[tried caching more symbol lookups](https://github.com/aglose/tandoor/actions/runs/52927878038/job/163863247531),
including each distinct kind of property access. The only complete pair
was 169.7 / 167.6 s. A second trial took 168.3 s before the final control
stalled and we cancelled the job. We dropped this change.

The [inlining screen](https://github.com/aglose/tandoor/actions/runs/52927878038/job/163863247151)
replayed all 17 reports in opposite orders of settings. The reports, text
and exit status matched in every replay. The job completed before the
separate lookup experiment was cancelled.

| Hot method byte limit | SDK lint (s) | CPU (s) | Peak process RSS (MiB) |
|---|---:|---:|---:|
| JVM default | 125.1 / 124.1 | 476 / 471 | 4755 |
| 100 | 109.5 / 109.8 | 402 / 402 | 4714 |
| 40 | 107.8 / 108.0 | 376 / 376 | 4710 |
| 70 | 106.4 / 106.4 | 386 / 385 | 4680 |

We chose `-XX:FreqInlineSize=70` for lint processes with at least three
reports running side by side. An explicit user limit takes priority.
Two-thread runs and machines with 8 GiB keep their existing settings.
The change affects only the JVM that runs lint. Repeat the screen with
`suite=lint-tune` and `plans=["inline"]`.

The [full comparison](https://github.com/aglose/tandoor/commit/e70f4b7)
ran against `438a8a0` on HomeSafe `5c903fa` with Temurin 21, SDK tools
24.0 and four CPUs ([0](https://github.com/aglose/tandoor/actions/runs/52931428152),
[1](https://github.com/aglose/tandoor/actions/runs/52934535479)).
Each `lint :androidApp --variant debug --once --locked --json --offline`
started from downloads only with the action cache off. Median wall time
fell from 233.2 to 215.3 s, with a median paired change of −8.3%.
The whole JSON including warnings, class files, 17 reports, status files
and text matched byte for byte within each runner. Baselines and locks
stayed unchanged.

Each cell gives base / change. The split is the creation of `LintJobs.java`.
CPU is machine-wide busy time and memory is the largest drop in available
memory sampled every 250 ms.

| Runner | Pair | First | Wall (s) | Change | Before lint (s) | Lint and finish (s) | CPU (s) | Memory (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| 0 | 1 | base | 240.9 / 219.9 | -8.7% | 118.4 / 115.6 | 122.5 / 104.4 | 771.4 / 675.8 | 9705 / 9475 |
| 0 | 2 | change | 235.8 / 218.5 | -7.4% | 114.2 / 114.6 | 121.7 / 103.8 | 759.3 / 673.9 | 9447 / 9479 |
| 0 | 3 | base | 236.1 / 221.4 | -6.2% | 114.5 / 115.2 | 121.6 / 106.2 | 761.6 / 682.7 | 9529 / 9528 |
| 1 | 1 | change | 230.6 / 212.2 | -8.0% | 110.8 / 110.5 | 119.8 / 101.6 | 746.4 / 655.2 | 9353 / 8768 |
| 1 | 2 | base | 225.1 / 203.8 | -9.5% | 108.6 / 107.3 | 116.5 / 96.4 | 730.1 / 631.2 | 9501 / 9330 |
| 1 | 3 | change | 224.6 / 204.8 | -8.8% | 108.7 / 107.2 | 115.9 / 97.6 | 727.2 / 633.5 | 9225 / 9434 |

### Transparent huge pages in SDK lint

On Linux with `[madvise]` selected in the kernel's transparent huge page
policy, Tandoor asks the SDK lint JVM for huge pages when it can run at
least three reports together. Explicit page settings take precedence.
A missing policy, two threads, an 8 GiB machine or a single report keeps
the previous command. With the kernel interface hidden, Temurin 21
warned and disabled the option in a standalone startup test. Tandoor
avoids requesting it in that case.

The [screen](https://github.com/aglose/tandoor/actions/runs/52988545836/job/164065032109)
replayed the 17 reports of HomeSafe `5c903fa` under each setting twice
in opposite orders. All 62 report, text, status and baseline files were
identical. The two controls took 149.54 / 150.44 s and huge pages took
137.34 / 135.49 s. Reducing the maximum inlining depth to six took
146.87 / 153.44 s, later C1 compilation 150.52 / 148.98 s and forced
inlining of hash map reads 148.75 / 147.83 s. Only huge pages went on
to full builds. To replay just that comparison use `suite=lint-tune`
with `plans=["pages"]`.

The [full comparison](https://github.com/aglose/tandoor/commit/c4ba1f3)
used the clean race's downloads-only setup and Gradle settings on two
four-CPU Ubuntu runners with Temurin 21 and SDK command-line tools 24.0.
Each round ran Gradle, base `99a8cec` and change `771042a` in that order
or its reverse. Both engines ran `lint :androidApp --variant debug --once
--locked --json --offline` with the action cache off. Runner
[0](https://github.com/aglose/tandoor/actions/runs/53001610336/job/164108957413)
had a Xeon 6973P-C and
[1](https://github.com/aglose/tandoor/actions/runs/53001610336/job/164108957915)
a Xeon Platinum 8573C. All 8,237 files checked on each runner, including
classes, reports, text, status and derived baselines, matched byte for
byte, as did the full JSON with warnings. Source baselines and locks
stayed unchanged. Both engines matched Gradle's 165 findings every time.

CPU is machine-wide busy time, memory the drop in available memory sampled
every 250 ms. The last column is peak anonymous huge pages in the changed
lint JVM, sampled once a second. The base had zero throughout.

| Runner | Round | First | Gradle (s) | Base (s) | Change (s) | vs base | CPU (s), base / change | Memory (MiB), Gradle / base / change | Huge pages (MiB) |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| 0 | 1 | Gradle | 310.299 | 182.317 | 173.435 | -4.9% | 639.2 / 611.8 | 12872 / 9500 / 9313 | 4306 |
| 0 | 2 | change | 306.822 | 180.656 | 173.669 | -3.9% | 633.1 / 611 | 11853 / 9426 / 9369 | 4344 |
| 0 | 3 | Gradle | 304.619 | 182.865 | 173.965 | -4.9% | 642.1 / 612.3 | 11866 / 9489 / 9373 | 4292 |
| 1 | 1 | change | 351.173 | 206.211 | 197.599 | -4.2% | 733.2 / 703.2 | 11579 / 9348 / 9476 | 4300 |
| 1 | 2 | Gradle | 351.544 | 206.447 | 196.422 | -4.9% | 731 / 697.2 | 10545 / 8668 / 9291 | 4358 |
| 1 | 3 | change | 353.211 | 208.434 | 198.005 | -5.0% | 738.7 / 703.6 | 11617 / 9319 / 9492 | 4326 |

Median wall time fell from 194.5 to 185.2 s. The median paired reduction
was 4.9% against base and 43.8% against Gradle. Half of Gradle's median
330.7 s is still 19.8 s away. CPU time fell in every round. Peak memory
across runners was 9,500 / 9,492 MiB, but on runner 1 the change used
128 to 623 MiB more in all three rounds. These results cover one app
and two Intel runners.

## Lint results from another runner

One hosted job ran HomeSafe's host tests, then `tandoor lint --offline`, and handed over
the 119 files of the store's `actions/` folder, 121 MB or 21 MB compressed, with all 17 lint
results. [Another](https://github.com/aglose/tandoor/actions/runs/52833122676) started from
them with an empty output folder. Both had runner image 20261129.29.1. Each row is one run.
After each, lint ran again without any cache and wrote the same bytes.

| Lint after the host tests | From the other runner (s) | Without a cache (s) | Reports analysed |
|---|---:|---:|---:|
| Nothing changed | 15.2 | 122.6 / 123.1 | 0 |
| New file in `features/atlas` | 43.1 | 124.1 | 3 |
| Another in `core-model` | 107.1 | 121.4 | 14 |

Both runners made the same list of inputs for every report. After the host tests alone
`tandoor lint --offline` failed on both, because 11 libraries that only lint reads were
missing. They were fetched before the measurement. [What a job
needs](CACHE.md#lint) lists the conditions. One pair of runners is no proof of the
seconds. It shows that results are found and what they are worth.

## Assembling device tests together

The [initial trace](https://github.com/aglose/tandoor/actions/runs/52811013071)
took 250.09 s including dependency preparation. Across 12 test modules,
no two modules' test compilation, resource link, dex or APK steps overlapped.
For example, finance finished packaging at 219.33 s, fitness started compiling
at 219.42 s and finished packaging at 229.05 s, then home started at 229.09 s.
Times in traces start at the first scheduler invocation.

Suite `device` compares `2532fdb` with the dispatched engine using HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa).
The [four-runner comparison](https://github.com/aglose/tandoor/actions/runs/52812879599)
used `ac1eaf0`, Temurin 21, four CPUs, four threads and a 6 GiB heap.
Both binaries recorded the scheduler's existing step timings after the workers
joined. The benchmark retained only numbered test steps, timings, memory and
hashes. It used the project's public debug key for all APKs.

After an untimed online preparation, each invocation ran
`device-test` with all 12 modules, `--variant debug --assemble-only --locked --offline --json`
and the action cache off. Cold starts with an empty project output tree and the
dependency store populated. Unchanged repeats that command in a new process.
After-app starts with an empty output tree, builds `:androidApp` with the same
binary, then times only device assembly. Each runner reversed the order for
the second pair. Even-numbered runners started with the original engine.

In runner 0's first cold pair the peak number of test modules compiling
Kotlin at once rose from one to four. Up to four test dex steps, two resource
links and two APK writes also overlapped within their respective step kinds.
The following Kotlin intervals show the change in seconds.

| Module | Original | Shared plan |
|---|---:|---:|
| finance | 245.43–253.82 | 164.66–178.76 |
| fitness | 254.93–266.62 | 162.01–182.41 |
| home | 268.25–278.41 | 165.11–182.86 |

Wall time includes startup and shutdown. Memory columns give original / shared
in MiB. GNU time reports the largest individual process RSS. Available memory
is the machine-wide minimum sampled every half second.

| Runner | Phase | Pair | Original (s) | Shared (s) | Change | Peak RSS | Available |
|---|---|---:|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878271) | Cold | 1 | 295.301 | 228.714 | -22.5% | 6860 / 6996 | 8037 / 7819 |
| 0 | Cold | 2 | 296.927 | 231.489 | -22.0% | 6945 / 6985 | 7930 / 7856 |
| [1](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878888) | Cold | 1 | 194.382 | 154.134 | -20.7% | 6838 / 7046 | 8096 / 7818 |
| 1 | Cold | 2 | 194.934 | 153.736 | -21.1% | 6771 / 6987 | 8140 / 7852 |
| [2](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878994) | After-app | 1 | 69.231 | 38.860 | -43.9% | 3161 / 3903 | 11507 / 10710 |
| 2 | After-app | 2 | 69.230 | 38.999 | -43.7% | 3192 / 4024 | 11425 / 10553 |
| [3](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878816) | After-app | 1 | 73.130 | 41.036 | -43.9% | 3154 / 4056 | 11781 / 10833 |
| 3 | After-app | 2 | 72.216 | 42.228 | -41.5% | 3129 / 4025 | 11831 / 10829 |
| [0](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878271) | Unchanged | 1 | 0.812 | 0.433 | -46.7% | 36 / 67 | 14817 / 14761 |
| 0 | Unchanged | 2 | 0.893 | 0.439 | -50.8% | 35 / 67 | 14725 / 14698 |
| [1](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878888) | Unchanged | 1 | 0.678 | 0.350 | -48.4% | 36 / 68 | 14729 / 14642 |
| 1 | Unchanged | 2 | 0.721 | 0.351 | -51.3% | 35 / 67 | 14831 / 14851 |

Median within-pair reductions were 21.6% cold, 43.8% after the app build
and 49.6% unchanged. The last saves less than half a second. Parallel work
increased peak RSS, especially after the app build (up to 4056 MiB, up from
3192 MiB). At least 7818 MiB remained available in every measured invocation.

All 24 measured invocations matched the preparation builds byte for byte
for the app and 12 test APKs. The four sets of 13 SHA-256 values also matched
across runners. Every lock file stayed unchanged. The timings exclude later
changes to share the heap setting and record the worker PID across variant
folders, reuse the plan's D8 key and simplify diagnostics. This fixture uses
one debug variant. It measures assembly only, excluding installation and tests.

## Clean debug builds

`gh workflow run engine-homesafe.yml --ref BRANCH -f suite=clean` builds the debug
APK of HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
with the engine before these changes (main at `aa5f23c`) and with the branch. Four runners do
this side by side, two with four threads and a 6 GiB heap and two with two threads and
3 GiB, as in HomeSafe's CI. Every build gets a new checkout, one compiler JVM
(`--once`) and a store that holds only downloads, so all 232 libraries are converted
to dex. The order alternates. Another setting also has the converted libraries of an
earlier build in its action cache and nothing else. Next, each engine gets all actions
that its own first build left, as in a job that restores main's outputs. All APKs of a
shard must have the same bytes. Then both engines build an unchanged tree and two small
edits five times in turn, and the last edited APK must equal that of a clean build.

### Where the time goes

These numbers are from [a run](https://github.com/aglose/tandoor/actions/runs/52814037305)
of the engine before the changes. Thread-seconds by kind of step:

| Steps | 4 threads, EPYC 9V74 | 2 threads, Xeon 6975P-C |
|---|---:|---:|
| Kotlin | 307 | 178 |
| Libraries to dex | 131 | 77 |
| Modules to dex | 76 | 43 |
| KSP | 20 | 6 |
| Resources, linking, manifests | 3 | 3 |
| Merging, packaging and signing | under 1 | under 1 |
| Wall time (s) | 157–161 | 153–154 |

- The first build, which also downloads, took only 2 to 3 seconds longer than later ones.
- With two threads, both are busy to the end, so only less work helps.
- With four threads, 154 of 157 seconds were one chain: `:resources` resources 1.8,
  `:resources` Kotlin 61.0, `core-model` 4.3, `core-data` 15.9, `shared` 10.0, `kit` 4.6,
  `fitness` 32.9, its dex 10.2 and the APK 0.2, and some short steps between them. The
  first Kotlin compilation took 61 seconds next to three conversions of libraries, and
  35 seconds if they were converted already. A hosted runner with four CPUs has two cores,
  and two threads on one core slow each other down.
- Memory never held a step back. At least 8.4 GiB stayed free with four threads and
  10.8 GiB with two.

### What changed

1. **The action cache keeps converted libraries.** Before, they were only in the store's
   `dex` folder, so a job that restored `actions` converted all of them again.
2. **Libraries are converted on threads that nothing else needs,** if Tandoor has more
   threads than the machine has cores. A conversion then starts only if no other step could,
   and leaves one core to the others: on these runners one runs at a time while anything
   else does. With as many threads as cores nothing changes.

### Results

[The final run](https://github.com/aglose/tandoor/actions/runs/52853981776), three
rounds. Changes are medians of pairs on one runner. All 16 of these builds on a runner,
with and without restored actions, had the same APK bytes.

| Runner | Before (s) | Now (s) | Change | Now, with converted libraries (s) | Change |
|---|---|---|---:|---|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416491), 4 threads, EPYC 9V74 | 156.1 / 156.6 / 156.5 | 150.7 / 149.9 / 150.7 | -3.7% | 131.7 / 129.9 / 130.1 | -16.9% |
| [1](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416777), 2 threads, Xeon 6975P-C | 156.9 / 154.0 / 155.0 | 158.9 / 157.3 / 154.9 | +1.3% | 137.1 / 135.6 / 133.3 | -12.6% |
| [2](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416542), 4 threads, EPYC 9V74 | 159.6 / 161.2 / 161.2 | 154.3 / 153.6 / 154.1 | -4.5% | 135.7 / 136.6 / 135.2 | -15.2% |
| [3](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416273), 2 threads, EPYC 9V74 | 166.0 / 165.5 / 166.3 | 169.7 / 165.7 / 167.2 | +0.5% | 141.2 / 141.0 / 141.3 | -15.0% |

With four threads `:resources` Kotlin now takes 39 instead of 61 seconds, `shared` is
compiled after 75 instead of 93 to 96 and `fitness` after 115 instead of 132 to 137. The
conversions end last, with the build, rather than after 60 seconds. The machine spent 5%
less CPU time (519 against 545 seconds) and is busy to the end, so the chain is no longer the limit.
With two threads change 2 does nothing and the differences are noise.

Converted libraries saved 12.6% to 16.9% here, and 13.6% to 20.2% in eight more jobs of runs
[1](https://github.com/aglose/tandoor/actions/runs/52832541401) and
[2](https://github.com/aglose/tandoor/actions/runs/52836148391). They take 61.4 MB in the
action cache, or 22.2 MB of the 67.4 MB that a compressed cache entry with everything
now has (45.2 MB before). That is 18 to 35 seconds of work, so it pays for itself on any
connection above about 1 MB/s, and there is no switch for it.

With all actions of an earlier build, 290 of 372 steps are restored instead of 57. What
was left before was converting libraries:

| Runner | Before (s) | Now (s) | Change |
|---|---|---|---:|
| 0 | 35.9 / 36.1 / 35.7 | 0.93 / 0.93 / 0.92 | -97.4% |
| 1 | 36.7 / 36.9 / 36.8 | 1.03 / 1.02 / 1.04 | -97.2% |
| 2 | 36.7 / 36.5 / 36.7 | 0.94 / 0.94 / 0.94 | -97.4% |
| 3 | 41.7 / 41.4 / 41.5 | 1.25 / 1.25 / 1.24 | -97.0% |

Small edits in a tree that was built before, medians of five, before / now in
seconds. The 6.4% on runner 2 are 10 ms, and did not show on the others:

| Runner | Unchanged | Edit in `fitness` | Edit in `core-model` |
|---|---|---|---|
| 0 | 0.156 / 0.150, -3.2% | 27.822 / 27.892, +0.5% | 9.524 / 9.581, +0.5% |
| 1 | 0.137 / 0.137, +0.0% | 27.147 / 27.032, -0.2% | 8.766 / 8.668, -0.0% |
| 2 | 0.152 / 0.163, +6.4% | 29.036 / 29.168, -0.2% | 10.001 / 10.076, -0.9% |
| 3 | 0.175 / 0.178, +1.1% | 27.653 / 27.686, -0.4% | 9.429 / 9.457, +0.0% |

For change 2 [a run](https://github.com/aglose/tandoor/actions/runs/52842422626) compared
three rules on four runners, all with four threads (its check of the synthetic fixtures
failed because the settings in the script had other names):

| Runner | Two at a time, longest step first | Two at a time, others first | One at a time, others first (chosen) |
|---|---:|---:|---:|
| EPYC 7763 | -1.5% | -3.5% | -4.5% |
| EPYC 9V74 | -2.5% | -3.3% | -5.4% |
| Xeon 6973P-C | -1.4% | -1.9% | -5.2% |
| Xeon 8370C | -4.6% | -5.7% | -6.7% |

### Tried and rejected

A change had to save about 3% on two runners. The APKs were the same unless noted. Runs:
[A](https://github.com/aglose/tandoor/actions/runs/52814037305),
[B](https://github.com/aglose/tandoor/actions/runs/52823851077), three rounds on each of
four runners. Changes are medians of pairs on each runner.

| Idea | Four threads | Two threads | Run |
|---|---|---|---|
| Full JIT (C2) for the compilers | +59% and +75% | +28% and +31% | A |
| Heap at full size from the start, larger first metaspace | -1.0% and -0.1% | -1.4% and -0.4% | A |
| Four JIT threads | -1.4% and +0.7% | +0.4% twice | B |
| Holding conversions back with two threads as well | see change 2 | +0.8% to +1.7% | B |
| Shorter code for Compose resource paths | -2.2% and -1.9% | -0.6% and -1.0% | B |

- **Compose resource paths.** `:resources` starts the critical path. Joining the constant
  parts of each path in the generated source cut its compile time on one machine from 13.9
  to 12.4 seconds with the same classes, but little of that arrived in the whole build.
  Explicit types and imports in that source saved nothing. `emptySet()` instead of
  `setOf()` changed 55 classes.
- **A class archive (CDS) for the compiler process.** A third compilation of the same
  module in one JVM took as long as the first (14.3, 12.9 and 13.7 seconds), so starting
  up is not what costs time.
- **No verification of bytecode.** The build failed.
- **Several backend threads in Kotlin** (`-Xbackend-threads`). Kotlin 2.5.0 generated wrong code.
- **Compression, signing, linking, downloads and memory estimates** take too little time
  or never hold a step back, as shown above.
- **Splitting `:resources` or compiling against its header first** was not tried. Both add
  work, which costs time with two threads.

## One cold Kotlin compiler for debug APKs

The [shared compiler](DESIGN.md#sharing-the-kotlin-compiler) now covers clean one-shot debug APKs with a mix of Metro and non-Metro Kotlin modules. A smaller build stays on C1. From 4 MiB of Kotlin source the compiler JVM uses a 40-byte hot inlining limit and waits longer before spending CPU on tier 4. D8 runs in this JVM too.

The [confirmation run](https://github.com/aglose/tandoor/actions/runs/52988745526) used [this harness](https://github.com/aglose/tandoor/tree/7c7b2ac93f243d8c6db958440feb3a7d63e1ac08/engine/tests) to compare [main](https://github.com/aglose/tandoor/commit/99a8cecfee66b0662d836ea53b824e2107065cd9) with [the candidate](https://github.com/aglose/tandoor/commit/af723ab7485166fc6689c35db36eab47f4b6d566) and the [tuned Gradle command](#settings). Only downloads were present. Each of two four-CPU Linux runners per case ran three rounds, reversing the order on the second round and swapping the starting order between runners. Memory is the maximum drop in available host memory sampled every 250 ms. CPU seconds measure work on the entire host. Absolute times are medians of six builds. Percentages are medians of the six within-runner changes.

| Build | Gradle s | Main s | Candidate s | vs main | vs Gradle | Maximum MiB, main / candidate |
|---|---:|---:|---:|---:|---:|---:|
| HomeSafe debug | 272.47 | 181.56 | 158.50 | −11.8% | −41.1% | 6454 / 5607 |
| HomeSafe stability | 257.19 | 187.37 | 153.86 | −17.7% | −40.0% | 6279 / 5274 |
| KotlinConf debug | 92.00 | 45.68 | 40.46 | −11.2% | −56.0% | 3277 / 3406 |

An untimed build counted one compiler load per candidate. The sampled JVM flags showed C1 on every main build and both KotlinConf versions. Every HomeSafe candidate used delayed tier 4. Within each runner the two engine versions agreed on all class files, Kotlin metadata, DEX files, warnings and complete signed APK bytes. HomeSafe had 8,176 classes, 17 metadata files and 55 warnings. All 11 stability reports also matched when enabled. KotlinConf had 1,021 classes, four metadata files and 2,012 warnings.

Gradle passed the clean race’s APK checks and produced equivalent stability findings. Gradle always runs HomeSafe’s stability analyzer, so stability is the like-for-like case. The debug row omits it on both Tandoor versions. The runs used the same JDK setup and project revisions as the [clean race](#what-is-not-equal). These measurements cover clean builds with the action cache off. Later integrations with main’s Metro edit, R8 and action cache changes are outside the timings.

The [isolation test](https://github.com/aglose/tandoor/actions/runs/52988745526/job/164070113390) compared Kotlin 2.4.21 and Metro 1.6.0 against main. It counted two compiler loads on tiny inputs, two on two threads, one on the eligible mixed project and two again with a custom AllOpen plugin. The classes, metadata, DEX, APK and diagnostics matched main. Both timed apps used Kotlin 2.5.0 and Metro 1.6.1. No speedup was measured on 2.4.21, two CPUs or 8 GiB.

The compiler and bundled Compose, serialization and Parcelize plugins had no class name conflicts in the inspected 2.3.21, 2.4.21 and 2.5.0 JARs. The stability analyzer bundled 994 classes also found on the Kotlin 2.5.0 compiler class path. It stays in the per-compilation loader. Matching class names alone cannot establish that a tool set works. Kotlin 2.3.21 and unknown plugin bytes therefore keep their previous behavior.

On HomeSafe the median remaining gap to half of Gradle’s time was 22.4 s for debug and 24.7 s for stability. The compiler and D8 still keep the CPUs busy. Even dividing the candidate’s median CPU time by four gives 147 s for debug and 142 s for stability. These host-wide CPU samples suggest that the compilers and D8 still have to do less work. KotlinConf finished 5.5 s below half of Gradle’s time, with maximum memory use 129 MiB above main.

<details>
<summary>Every round, in Gradle / main / candidate order</summary>

| Runner | Round | First | Seconds | vs main | vs Gradle | Peak MiB | CPU s |
|---|---:|---|---:|---:|---:|---:|---:|
| HomeSafe debug 0 | 1 | main | 214.31 / 140.04 / 127.49 | -9.0% | -40.5% | 6531 / 5624 / 5607 | 716.2 / 475.9 / 469.9 |
| HomeSafe debug 0 | 2 | gradle | 220.83 / 141.47 / 129.32 | -8.6% | -41.4% | 6588 / 6308 / 4891 | 732.0 / 481.9 / 477.1 |
| HomeSafe debug 0 | 3 | main | 212.80 / 141.00 / 127.04 | -9.9% | -40.3% | 6683 / 6376 / 5146 | 705.8 / 481.1 / 469.1 |
| HomeSafe debug 1 | 1 | gradle | 326.76 / 223.74 / 187.88 | -16.0% | -42.5% | 6708 / 6454 / 5070 | 1104.0 / 765.4 / 700.4 |
| HomeSafe debug 1 | 2 | main | 324.10 / 222.94 / 192.21 | -13.8% | -40.7% | 6514 / 6337 / 5254 | 1097.3 / 762.8 / 715.0 |
| HomeSafe debug 1 | 3 | gradle | 327.17 / 221.65 / 187.67 | -15.3% | -42.6% | 6496 / 6414 / 5176 | 1105.8 / 754.3 / 698.2 |
| HomeSafe stability 0 | 1 | main | 303.39 / 219.18 / 182.18 | -16.9% | -40.0% | 6579 / 6034 / 5262 | 1013.0 / 747.8 / 678.2 |
| HomeSafe stability 0 | 2 | gradle | 307.48 / 218.99 / 180.04 | -17.8% | -41.4% | 6680 / 6279 / 5154 | 1024.6 / 746.4 / 672.1 |
| HomeSafe stability 0 | 3 | main | 300.56 / 220.33 / 178.84 | -18.8% | -40.5% | 6559 / 6090 / 5260 | 983.4 / 750.0 / 663.8 |
| HomeSafe stability 1 | 1 | gradle | 213.82 / 153.78 / 128.88 | -16.2% | -39.7% | 6731 / 6073 / 4815 | 713.9 / 519.3 / 475.3 |
| HomeSafe stability 1 | 2 | main | 209.83 / 155.76 / 125.98 | -19.1% | -40.0% | 6468 / 5925 / 5274 | 697.4 / 525.8 / 466.4 |
| HomeSafe stability 1 | 3 | gradle | 210.12 / 155.59 / 128.15 | -17.6% | -39.0% | 6591 / 5888 / 5130 | 698.2 / 525.4 / 474.5 |
| KotlinConf debug 0 | 1 | main | 90.86 / 45.46 / 40.03 | -11.9% | -55.9% | 4201 / 3277 / 3344 | 246.7 / 145.5 / 131.6 |
| KotlinConf debug 0 | 2 | gradle | 94.17 / 45.81 / 40.96 | -10.6% | -56.5% | 3610 / 3173 / 3401 | 247.1 / 145.8 / 134.2 |
| KotlinConf debug 0 | 3 | main | 92.10 / 45.84 / 40.88 | -10.8% | -55.6% | 3924 / 3087 / 3406 | 244.5 / 145.9 / 133.4 |
| KotlinConf debug 1 | 1 | gradle | 91.91 / 45.55 / 39.90 | -12.4% | -56.6% | 4231 / 3263 / 3321 | 258.7 / 146.5 / 132.4 |
| KotlinConf debug 1 | 2 | main | 92.53 / 46.53 / 41.40 | -11.0% | -55.3% | 4182 / 3031 / 3393 | 260.5 / 150.2 / 137.4 |
| KotlinConf debug 1 | 3 | gradle | 89.96 / 44.55 / 39.47 | -11.4% | -56.1% | 4261 / 3275 / 3219 | 249.3 / 143.7 / 131.3 |

</details>

### Clean debug compiler screens

The [earlier debug experiment](#tried-and-rejected) used separate Kotlin loaders with full C2. These screens used one loader and a 40-byte limit unless stated otherwise. Each row gives both whole-build times in seconds for a setting on one runner. The second round reversed the order. Only the Kotlin and JVM loading policy changed. All recorded output checks passed. The percentages compare means against the original engine on that runner. These exploratory builds predate the eligibility checks. The final comparison below uses separate binaries.

<details>
<summary>Every screening pair, including slower settings</summary>

[Screen 52958413876](https://github.com/aglose/tandoor/actions/runs/52958413876)

| Setting | HomeSafe debug | HomeSafe stability | KotlinConf debug |
|---|---:|---:|---:|
| Control | 154.08 / 159.64 | 125.67 / 128.62 | 59.67 / 59.98 |
| C1 | 153.30 / 152.89 (-2.4%) | 109.55 / 113.92 (-12.1%) | 54.21 / 54.02 (-9.5%) |
| C2 | 142.42 / 146.20 (-8.0%) | 117.59 / 117.57 (-7.5%) | 64.21 / 64.04 (+7.2%) |
| C2 ×4 | 137.90 / 142.95 (-10.5%) | 113.94 / 113.02 (-10.8%) | 62.01 / 61.10 (+2.9%) |
| C2, inline 20 | 146.91 / 150.66 (-5.1%) | 121.06 / 127.71 (-2.2%) | 63.51 / 62.98 (+5.7%) |
| C2, two JIT threads total | 146.93 / 148.42 (-5.9%) | 119.51 / 127.85 (-2.7%) | 61.87 / 61.07 (+2.7%) |

[Screen 52965629672](https://github.com/aglose/tandoor/actions/runs/52965629672)

| Setting | HomeSafe debug | HomeSafe stability | KotlinConf debug |
|---|---:|---:|---:|
| Control | 191.57 / 191.08 | 171.83 / 172.21 | 44.46 / 44.72 |
| C1 | 187.56 / 188.62 (-1.7%) | 153.14 / 153.06 (-11.0%) | 39.98 / 39.57 (-10.8%) |
| C2 ×4 | 168.96 / 172.88 (-10.7%) | 136.86 / 138.02 (-20.1%) | 46.69 / 46.76 (+4.8%) |
| C2 ×8 | 169.80 / 174.76 (-10.0%) | 137.76 / 137.37 (-20.0%) | 46.26 / 45.92 (+3.4%) |
| C2 ×16 | 179.20 / 174.34 (-7.6%) | 144.93 / 142.73 (-16.4%) | 46.44 / 46.33 (+4.0%) |
| C2 ×32 | 188.37 / 184.88 (-2.5%) | 155.80 / 156.78 (-9.1%) | 48.21 / 48.05 (+7.9%) |
| C2 ×8, Tier3DelayOn=0 | 171.47 / 170.88 (-10.5%) | 140.64 / 140.87 (-18.2%) | 45.74 / 46.26 (+3.2%) |

</details>

The ×4 tier 4 thresholds saved 10.5% and 10.7% on HomeSafe debug. ×8 performed similarly but further delays gave up part of the gain. The stability build favored C1 on one runner and ×4 on the other. On KotlinConf, C1 won on both runners and every C2 setting lost. KotlinConf also uses Metro, so these results say nothing about accelerating a project without Metro.

## Replacing the last APK

On ext4, renaming a new file over an existing one first writes the whole new file to disk. A quick edit
then waits for the disk at the very end. Tandoor now swaps the two names on Linux (`RENAME_EXCHANGE`) and removes the old file. That
does not wait. Readers still see either the old or the new APK, never a part of one. What it gives up:
the rename also protected against a power cut. Now one in the moments after a build can leave a damaged APK, although the write to disk is started at once.

The rename alone, six alternating pairs on each of six runners ([run](https://github.com/aglose/tandoor/actions/runs/52967758089)):

| Disk | 50 MB before, ms | after, ms | 175 MB before, ms | after, ms |
|---|---:|---:|---:|---:|
| Azure NVMe, 5 runners | 173 to 235 | 2.2 to 2.5 | 711 to 892 | 7 to 9 |
| EC2, 1 runner | 12.8 | 1.4 | 44 | 5 |

Whole edits of HomeSafe's app module (175 MB debug APK) with a warm server, five alternating rounds on each of two runners
([run](https://github.com/aglose/tandoor/actions/runs/52968230097)). Medians, and the change of every pair:

| Runner | Edit | Gradle, s | Before, s | After, s | Change of each pair, ms | `apk` step, ms |
|---|---|---:|---:|---:|---|---:|
| fast disk | body | 2.46 | 0.69 | 0.65 | -58, -9, -38, -39, -29 | 185 to 143 |
| fast disk | undo | 1.47 | 0.63 | 0.58 | -2, -68, -26, -28, -52 | 186 to 137 |
| fast disk | signature | 3.75 | 1.12 | 1.06 | -64, -83, +19, -53, -73 | 175 to 134 |
| slow disk | body | 2.29 | 1.40 | 0.72 | -432, -483, -672, -719, -732 | 967 to 143 |
| slow disk | undo | 1.43 | 1.36 | 0.88 | -615, -488, -471, -467, -361 | 969 to 126 |
| slow disk | signature | 3.59 | 1.76 | 1.01 | -763, -752, -713, -697, -823 | 971 to 122 |

Peak memory stayed the same (859 MiB against 864). KotlinConf on a fast disk
([run](https://github.com/aglose/tandoor/actions/runs/52963180922)) gained 2 to 18 ms in the `apk` step of every edit, which is lost in the noise of
the whole build. macOS keeps the plain rename, as do file systems without the exchange.

## The setup of a CI job

What a job without a cache does before its build, and how much of it the build has to wait for. "Before" fetches the engine and then
runs `sdkmanager`, as `actions/engine` did. "After" is the action with [`sdk_packages.py`](sdk_packages.py) beside the engine and
`ndk-later: true`. The same engine then builds the debug APK. Three pairs on each runner, in alternating order, from empty
stores and with nothing in the page cache. Checkout and `setup-java` are not in the times. Each pair made the same APK.

| App | Runner | Before, s | After, s | Change of each pair |
|---|---|---:|---:|---|
| HomeSafe debug | EPYC 9V74 ([A](https://github.com/aglose/tandoor/actions/runs/52927462260)) | 180.4 | 162.4 | -10.0%, -9.6%, -11.1% |
| HomeSafe debug | Xeon 6975P-C ([B](https://github.com/aglose/tandoor/actions/runs/52931570323)) | 161.5 | 146.3 | -10.8%, -6.8%, -9.4% |
| HomeSafe debug | EPYC 9V45 (B) | 149.2 | 131.9 | -3.6%, -12.8%, -11.6% |
| KotlinConf debug | EPYC 9V74 (B) | 55.5 | 54.0 | -7.4%, -3.2%, -2.5% |
| KotlinConf debug | EPYC 9V74 (B) | 59.0 | 59.2 | +2.7%, -0.9%, -3.8% |
| KotlinConf lint | EPYC 7763 (A) | 53.1 | 49.1 | -8.4%, -9.2%, -6.2% |

Seconds are medians of each side. Run A did not yet read the JDK into memory. In it KotlinConf's debug job gained nothing (+5.7%, +1.0%,
-1.0%): `sdkmanager` had done that for the build by the way. In a second job of run A for HomeSafe the first build failed, with the
setup as before, so that runner has no pair. Peak memory of HomeSafe's debug build was 5.8 to 6.5 GiB before and 5.1 to 6.6 after.

Single packages on two runners, three installations each: the NDK took 16.7 to 23.6 s with `sdkmanager` and 5.1 to 6.0 s with the script,
the command line tools 4.0 to 4.7 s and 0.7 to 1.2 s. All 8,995 and 305 files had the same content, links and permissions.
With nothing to install `sdkmanager` took 8 s on a cold machine and the script 0.1 s. None of this is special to Tandoor: a job with Gradle
that uses the script saves the same, except for the start before the NDK is there.

What is left is GitHub's attestation of the engine, 3 to 5 s of waiting for the network. The download itself takes 0.3 s.

### With a cache

Three arms on one runner, three rounds in changing order, with `actions/cache` restoring downloads and converted libraries
([run](https://github.com/aglose/tandoor/actions/runs/52940540503)). A: engine, `sdkmanager`, cache, one after the other. B: the action as
above, then the cache. C: `step: start`, the cache, `step: finish`. All three have the same engine and made the same files.

| Case | Runner | A, s | B, s | C, s | C against A, each round | C against B |
|---|---|---:|---:|---:|---|---|
| HomeSafe debug | Intel(R) Xeon(R) 6975P-C | 142.3 | 129.4 | 127.7 | -12.4%, -9.3%, -9.4% | -1.4%, -1.7%, -1.3% |
| HomeSafe debug | AMD EPYC 7763 64-Core | 214.1 | 200.2 | 198.4 | -6.9%, -7.9%, -6.5% | -0.2%, -1.3%, -1.3% |
| KotlinConf debug | Intel(R) Xeon(R) 6973P-C | 35.4 | 33.1 | 31.2 | -8.2%, -8.8%, -13.0% | -1.5%, -5.2%, -7.2% |
| KotlinConf debug | AMD EPYC 7763 64-Core | 49.4 | 44.8 | 44.2 | +2.7%, -10.5%, -17.5% | -2.0%, +0.0%, -8.5% |
| KotlinConf optimized | AMD EPYC 9V74 80-Core | 108.7 | 116.9 | 101.3 | -7.6%, -6.8%, -7.1% | -14.5%, -14.3%, -0.6% |
| KotlinConf optimized | AMD EPYC 9V45 96-Core | 82.5 | 78.3 | 76.9 | -6.8%, -5.1%, -7.5% | -1.8%, -3.2%, +1.4% |

C beat A in 17 of 18 rounds (median -7.7%) and B in 16 of 18 (median -1.6%).
What comes before the build took 21 to 26 s in HomeSafe's A and 5 to 8 s in C, and 8 to 15 s and 5 to 8 s in KotlinConf's.
On the EPYC 9V74, the build itself took 104 s instead of 94 s in two of B's rounds, with 10% more processor time. C runs the same build and did
not show it, so it is probably noise, but the cause was not found.

**Not worth it: downloading libraries faster, or compiling before all are there.** With an empty store, HomeSafe's 329 files (335 MB) arrive
and are checked in 0.7 to 0.8 s, and KotlinConf's 262 (178 MB) in 0.6 to 0.9 s ([run](https://github.com/aglose/tandoor/actions/runs/52931465478)).
Restoring them from GitHub's cache takes longer than that.
