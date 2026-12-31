# Local Android editing race

Use **Local edit race** on GitHub Actions. The default candidate is the
[Metro experiment](https://github.com/aglose/tandoor/pull/122) at `6b3cd42`.
Use full commit IDs to repeat a comparison. The [first three-app
screen](benchmarks/local-edits.md) used the following revisions.

```sh
gh workflow run engine-local-race.yml --ref bench/local-edits \
  -f app=kotlinconf -f runners=2 \
  -f baseline=438a8a04d29d61833f8da212d80cd06910f5c8b5 \
  -f candidate=dab971e12811292658989ece3f38af9ff5445630
```

Choose `kotlinconf`, `duckduckgo`, `homesafe` or `all`. A single runner per
app screens a change. Use two for a claim and check them independently.
Use `-f reverse=true` to reverse the starting order on a repeat.
Use `-f structural=true` for [statements, functions and Compose calls](#structural-edits).
Use `-f stability=true` for a matched HomeSafe comparison. Both Tandoor
checkouts use the pinned project's analyzer and declare its report folders
as compiler outputs. The harness verifies the lock change with HomeSafe's
own check. After each measured APK build it compares the findings of all
modules across tools, including any additional Gradle configurations.
The clean control must reproduce the final APK and findings in a separate
output directory. Verification runs outside the timer. This option leaves
the other apps unchanged.
Use `-f app_only=true` for just the app body, undo and app signature.
This keeps startup, warm-up and unchanged checks, then changes the
signature immediately after undo. The final clean build checks that
signature. On DuckDuckGo the metrics also classify the app's Kotlin
and KSP decisions, including Metro retries and whole-module compiles.
With `-f small=true`, a systemd scope limits the race to two CPUs and
8 GiB without swap. Gradle gets two workers and Tandoor must detect
both limits. The available memory sample still covers the whole host.
Each job runs both release binaries and the project's own wrapper on the
same hosted Ubuntu machine with JDK 21. The job summary ranks cases by
candidate median seconds minus a quarter of the fastest Gradle median
for that edit. Positive values are time still to save. The pair count
shows how often the candidate took at most 25% of that Gradle configuration's
time in the same round. The percentage compares the candidate with the
baseline, using the median of changes within pairs. The second table
shows the execution order and every sample, including losses.

## What is timed

* Download dependencies and build each checkout before timing. Use the
  [DuckDuckGo profiler's strict migration](PROFILING.md), the
  [five-module KotlinConf migration](KOTLINCONF.md) with the clean race's
  Android preview dependency scopes, and the dual-build HomeSafe revision.
  By default HomeSafe enables Compose stability analysis only in Gradle. Use
  the [clean stability case](HOSTED-BENCHMARKS.md#what-is-not-equal)
  to compare builds with the analyzer enabled in both tools.
  DuckDuckGo can restore the public CI job's wrapper, module downloads
  and verified Maven Central descriptors. A rate-limited import retries
  at most twice in a fresh checkout before timing begins.
  Each engine has its own outputs and action store. All timed commands
  are offline. Editing, Git, checking outputs and stopping daemons are
  outside the timer.
* Give Gradle four workers, parallel projects, the daemon, configuration
  cache, build cache, incremental Kotlin and the project's normal Android
  dexing. Try the project's heap and Kotlin daemon and a 6 GiB heap with
  Kotlin in process, Parallel GC and 512 MiB of code cache. Both allow
  tiered compilation. Pick the faster median of three fresh app body
  changes after a warm-up edit. These tuning edits have different inputs
  from the measured edits. The winner is specific to that app and runner.
  Tandoor uses its server's normal settings with the local action cache on.
* Run five rounds in alternating order, reversing the starting order on
  the second runner. Only one tool's session runs at a time, so three
  compiler heaps need not fit together. Preserve the outputs on disk.
  Time the first unchanged build including process startup. Then make
  an untimed fresh app edit to warm the compiler before the unchanged
  build and the other measurements. This measures short sessions.
  A long-running development process may have more JIT-compiled code.
* Each round makes cumulative changes. A timed build never undoes the
  previous edit as a side effect. Undo returns to the warm-up edit.
  Branch switching times the build after checking out a previously built
  branch that differs in Kotlin and resources. Two local branches track
  just the fixture files, leaving the upstream repository alone.
* Use a typed private function and a public function in each module.
  A body edit changes a string literal. A signature edit changes the
  type of a defaulted parameter. The caller omits that argument, so
  it has to recompile. The app caller lives in another file, and each
  library has a caller in the next module. The fixtures exercise the
  real module graph without depending on the shape of an existing API.

| App | Application | Middle | Lower | Compose edit | Test |
|---|---|---|---|---|---|
| KotlinConf | androidApp | shared | core | UI components header preview | Android app |
| DuckDuckGo playDebug | app | duckchat-impl | common-utils | design system text preview | settings-api |
| HomeSafe | Android application | shared | core model | shared heading | core model |

Other edits change an existing Android string, add a new named string
and change application metadata in the manifest. The last command edits
one test method and runs only its class. Its JUnit XML must contain the
new name and one passing test. These are fixture edits, so their timings
do not predict every UI change, API migration or test suite.

### Structural edits

The original `app-body`, `middle-body`, `low-body` and `compose` keys in
the metrics and first report measure **only a string literal change**.
The job summary calls them `app-string`, `middle-string`, `low-string`
and `compose-string`. The undo and branch cases also use literal changes.
The signature cases change a parameter type and the test changes its
method name. A string edit says little about the cost of new calls,
statements or declarations.

Run the structural suite separately to keep each job within the hosted
runner time limit. It uses the same Gradle tuning, restart, warm-up and
unchanged checks. Leave `app_only` off. It measures fourteen cumulative
edits per round. For KotlinConf and HomeSafe, compare Gradle's project
settings with and without Kotlin 2.5's [incremental compilation of common JVM sources](https://zacsweers.github.io/metro/1.6.1/performance/#kotlin-multiplatform).
The `gradle-ic` column enables that option. The `gradle` column uses
the heap selected by tuning. If the larger heap won, `gradle-project`
shows the original project settings as well. Each uses an independent
checkout and build cache. The ranking uses the fastest Gradle median
for each case. The original literal suite keeps the project's choice
of common source compilation.

* In each of the app, middle and low modules, add a local variable and
  a statement that changes the result of a private function. Separately,
  add a new public function to the same source file.
* Repeat both edits beside an explicitly public, annotated declaration.
  The plain and annotated variants use separate files. This exercises
  the compiler's handling of surrounding declarations and new names.
* Add a `BasicText` call with a `Modifier.testTag` to a simple composable,
  then to the existing annotated preview or the HomeSafe heading.
  Each change adds a new node to the Compose tree. The modifier import
  is present before the first build.

Every edit adds a fresh marker that must reach DEX. Compare both engines'
signed APKs after every change and the accumulated result to a clean
build after every round. Cases grow by one addition each round.

## What is checked

Gradle must reuse its configuration during the measurements. The server
must remain available during a warm session. The runner looks for edited
strings in DEX, the resource table and binary manifest, and requires a
change in DEX after a signature edit. It checks signed Tandoor APK bytes
between engines after each build and against the earlier output on undo
and branch return. After each round a new baseline process builds the
cumulative edits offline with a fresh output tree and the action cache
disabled. That signed APK must equal both incremental APKs byte for byte.
Gradle and Tandoor partition DEX differently, so there is no cross-tool
APK byte comparison.

Each metrics artifact contains only fixed labels, revisions, timings
and memory readings. Kotlin, KSP, dex and other step seconds are sums,
so parallel work can exceed elapsed time. Memory is the sum of sampled
RSS for Java, Tandoor, kotlinc and aapt2 processes on the runner, plus a
separate minimum available memory reading. Sampling every 250 ms can
miss spikes and RSS can count shared pages twice. No app source, APK,
test report or raw build log goes into an artifact.
