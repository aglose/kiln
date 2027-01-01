# Four-way Android race: the fixture and how to add a tool

`race.py` times Tandoor, Gradle, Bazel and any other tool that has an adapter here, on the same generated Android app.

```sh
python3 fixture.py NEW_FOLDER                    # only the sources, resources and locked libraries
python3 race.py --tools tandoor,gradle,gradle:project,bazel --work FOLDER --out rounds.json
```

## Layout

45 modules in four layers, 406 Kotlin files, plain Android and Kotlin 2.5.0. `fixture.json` in the generated folder lists every module with its `kind`, `namespace`, direct `deps` and direct `libraries`. Nothing is `api`: a module sees only what it lists.

| Modules | Kind | Needs |
|---|---|---|
| `core0`–`core7` | `jvm` | coroutines |
| `core8`–`core11` | `android`, with resources | one JVM core |
| `data0`–`data7` | `android`, with resources | `core0` and two more cores |
| `data8`–`data11` | `jvm` | `core0` and two more cores |
| `feature0`–`feature7` | `compose` (Android with Compose and resources) | two or three data modules, `core0`, one Android core |
| `feature8`–`feature19` | `android`, with resources | the same |
| `app` | `app`, with Compose | all features, `data0`, `core0` |

Each module has `src/main/kotlin/race/MODULE/*.kt`. The Android ones also have `src/main/AndroidManifest.xml` and `src/main/res`. Their `R` is `race.MODULE.R`. Code uses only its own module's `R`. Application ID `race.app`, compileSdk and targetSdk 36, minSdk 24, Java 11 bytecode, build-tools 36.0.0.

Libraries are in `third_party/libs`, copied or downloaded by the SHA-256 in `tandoor.lock`. `third_party/libraries.json` lists each `id`, `file`, `sha256`, `url` and direct `deps` (an acyclic graph with one version per library). `fixture.LIBRARIES` maps the short names in `libraries` to Maven coordinates; those of Compose, core-ktx and coroutines redirect to `-android` or `-jvm` artifacts, so look them up with `fixture.library_ids(names, rows)`.

The adapter writes the build files. The fixture has none.

## Edit points

`fixture.Edits(root).change(job, revision)` makes the edit, `fixture.marker(job, revision)` is the text it leaves.

| Job | File | Found in |
|---|---|---|
| `app-string`, `app-signature` | `app/src/main/kotlin/race/app/Message.kt` | dex |
| `middle-string`, `middle-signature` | `data0/src/main/kotlin/race/data0/Message.kt`, called by `app`, `feature1`–`feature5` | dex |
| `low-string`, `low-signature` | `core0/src/main/kotlin/race/core0/Message.kt`, called by `data0`–`data3` | dex |
| `compose-string` | `feature0/src/main/kotlin/race/feature0/Screen.kt` | dex |
| `resource-value` | `app/src/main/res/values/race.xml` | `resources.arsc` |
| `new-resource` | a new `app/src/main/res/values/race_new_N.xml` | `resources.arsc` |
| `manifest` | `app/src/main/AndroidManifest.xml` | `AndroidManifest.xml` |
| `test` | `core1`'s `Checked.kt` and `src/test/kotlin/race/core1/CheckedTest.kt` | JUnit report |

A string edit changes a private function's literal. A signature edit changes the type of a public function's defaulted parameter, so its callers have to be compiled again although their text stays the same. `race.py` reads the method references from every dex file and refuses an APK that still calls the old signature.

## Adapter interface

A module `TOOL.py` with `prepare(root, env)`. `root` holds a fresh fixture and is the tool's alone. `env` has `JAVA_HOME` (JDK 21), `ANDROID_HOME`, `RACE_THREADS` and the tool's own variable (`TANDOOR`, `GRADLE`, `BAZEL`, `BUCK2`) with its executable. Write build files there, outside the timer, and return an object with

- `command(job)`: the argv to run in `root`. `job` is `test` for the host test and any other name for the signed debug APK.
- `apk()`: the path of the APK after a build.
- `stop()`: the argv that stops this project's daemons. It must not touch other projects.
- `clean()`: delete what was built from the project's own modules. Keep converted libraries, the tool's own binaries and the daemon. This is what the clean build starts from.
- `test_xml()`: a folder or file with the JUnit XML of the last `test`. Leave the method out if the tool writes none; then its output must name `CheckedTest` and the method `revisionN`.
- `unsupported`, optional: a dict from job to the reason and a documentation link.
- `config`, optional: a dict of settings to write to the report.

There is a pause of one second (`--pause`) between an edit and its build, the same for all tools and not timed. On a busy Mac file events can come seconds late: Gradle's file watching and Bazel's `--watchfs` both returned an old APK, so their adapters leave watching off. A tool that has to watch may need a longer pause for everybody. A stale APK ends the session as a failure.

The command may resolve dependencies only in the untimed warm-up. Turn off remote and shared caches. The list of tools is open: `--tools buck2` loads `buck2.py`, nothing else changes. `TOOL:SETTING` is another arm with the same adapter, which finds the setting in `env["RACE_SETTING"]`. Use it when it is not clear which configuration of a tool is fastest: `gradle` has one 6 GiB heap with the Kotlin compiler inside, `gradle:project` a 4 GiB heap and a Kotlin daemon. Tandoor is compared with the fastest arm of each job.

## Jobs

One session per tool and round, each round in another order of tools, with edits that no earlier round made: restart, unchanged, app string, undo, branch return, the edits above, test and clean build. Every build is checked outside the timer.
