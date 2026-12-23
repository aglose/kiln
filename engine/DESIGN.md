# Kiln engine: a build system for Android and Kotlin that does not run Gradle

Status, 23 December 2026: every compile step of Now in Android runs without Gradle and gives the same files. There is no installable app yet, so whether a full replacement is realistic is still open. See [The test that decides](#the-test-that-decides).

## What it is

- **One Rust program**, `kiln`. It knows the build graph, finds what a change can reach, and runs only that.
- **Compilers stay loaded** in one JVM it drives: Kotlin, KSP, javac, D8, L8, the manifest merger, Hilt, class changes.
- **The build file says what a module is**, not how to build it. It is data: no functions, no conditions.
- **Gradle is used to move over, and to check** that both give the same app. Never for a build.
- Kiln writes to `.kiln/`, never to `build/`, so it does not disturb Gradle.

## The build file

The language is [XDL](https://github.com/gradle/xdl), the open data language that replaced Declarative Gradle's own on 17 December 2026. Kiln has its own parser in Rust and its own schema, published as a real `kiln.xdls`. Files are named `kiln.xdl`, so a project can keep its Gradle files while it tries Kiln.

What modules share is in the root file. This is what convention plugins do in `build-logic`:

```
project {
  name "nowinandroid"
  repositories [:google, :mavenCentral]
  defaults [
    Android {
      compileSdk 37
      minSdk 24
      java 11
    },
  ]
  presets [
    featureImpl: androidLibrary {
      compose {}
      hilt {}
      dependencies {
        implementation { append [:projects.core.ui, :projects.core.designsystem] }
      }
    },
  ]
}
```

A module writes the preset's name where it would write the kind of module:

```
featureImpl {
  namespace "com.google.samples.apps.nowinandroid.feature.topic.impl"
  dependencies {
    implementation [
      :projects.core.data,
      :projects.feature.topic.api,
      :libs.androidx.compose.material3.adaptive.navigation3,
    ]
  }
}
```

- **Shared lists must say `append`.** In XDL a plain list replaces the one below it, so the module above would silently lose the preset's libraries. Kiln refuses a plain list of dependencies in defaults and presets.
- `:libs.…` reads the project's `gradle/libs.versions.toml`. `:projects.core.data` is the module in the folder `core/data`; a map in the root file covers names that differ from folders.
- Values from outside have a short, closed list of sources: `{ localProperty "BACKEND_URL", otherwise "http://example.com" }`, also `property`, `env` and `gitRevision`. They are read when a step runs and count as its input.
- Kiln supports a stated part of XDL (one root file, one file per module; defaults, presets, `append`, `prepend`, `remove`, `reset`). Anything else is an error that says so.

`kiln.lock` lists every resolved library with its checksum, one per line, so a review shows exactly what an update changed.

## For agents, and for people in a hurry

Every command has `--json`, with the same facts in both forms.

| Command | Does |
|---|---|
| `kiln build :app` | Builds, and says which variant. An error names the file, the line and, where known, the edit that fixes it |
| `kiln test :core:data --only Class.method` | Runs tests |
| `kiln run :app` | Installs and starts the app |
| `kiln why :core:data` | Why it was rebuilt, or why it was not: the changed name and who uses it |
| `kiln show :app` | Every value in effect and the line it comes from |
| `kiln edit` | Structured edits (add a dependency, set a value). All or nothing, refuses to add an error, lists the modules whose values change; `--dry-run` shows the diff |
| `kiln check` | Builds with Gradle and Kiln and compares the two apps |

A step Kiln does not know is a small declared program: inputs, outputs, command, and one of a closed list of places where it attaches (generated sources, resources, manifest, classes, assets, a check of the APK).

## Where the speed comes from

1. **No configuration.** Reading a few hundred small data files takes milliseconds.
2. **Fewer steps.** Gradle ran 551 tasks for this app. Most copy, merge or bundle files for the next one.
3. **Compilers that are warm**, and one JVM for all of them instead of one for Gradle, one for Kotlin and workers.
4. **Run only what a change can reach** (next section).
5. **No dex merging in debug builds.** Android 7 and later load many dex files, so a library is converted once and put in the app as it is.
6. **Longest chain first**, with a limit on memory as well as on cores.

A cache of finished work comes last, and only for what can never change for a given input: the dex of a library, L8, global synthetics.

What Kiln cannot remove is the Kotlin compiler's own work.

## What a change can reach

"Something below changed" is the usual reason to rebuild a module, and it is usually wrong. Kiln asks two sharper questions. Both answer "yes" when in doubt.

**Kotlin and Java modules.** While it compiles, the Kotlin compiler reports every name it looks up, found or not. Kiln keeps them, as hashes. When a module's classes change, Kotlin's own comparison says which names changed, including members of subclasses. A module above runs only if it looked up one of them. This is the test Kotlin's incremental compiler makes after it has been started for a module; Kiln makes it before.

**Code generators** (KSP, Dagger, Hilt's component). They also see things nobody looks up by name: annotations, constructors, the types of members, one class after another. So Kiln hashes what is visible of each class, annotations included, and walks from the classes a module uses along their declarations. The generator runs if the walk meets a changed class, or a name made from one (`Repo_Factory`). For generators that Kiln does not know, any change below is reason enough.

A snapshot file is named after its content, because Kotlin remembers such files by name.

## Measured so far

Now in Android, demo debug, 4 cores. **Gradle's numbers are whole builds; Kiln's are only the compile steps**, using a few files that Gradle generated (R classes, BuildConfig, protobuf, Hilt's list of entry points). They cannot be divided by each other yet.

| | Gradle 9.7.1 | Kiln, compile steps |
|---|---|---|
| Clean, warm | 50–51 s | 16–20 s |
| Clean, new JVM | not measured | 65–68 s |
| Peak memory | 10.0 GB (first build) | 3.4 GB |

All 1,057 class files, generated sources and generated resources equal Gradle's, byte for byte.

Nine edits in a row, each followed by a comparison with a clean build: every file equal, every time. Steps that ran, of 63:

| Edit | Steps |
|---|---|
| Inside a function of `core:model` | 1 |
| New public function that nobody uses | 1 (45 without the test above) |
| Body of an inline function that one module uses | 3 |
| New function that takes over a call in another module | 3 |
| `@Inject` constructor changed | 4 |
| Only an annotation on a member changed | 4 |
| Hilt module added, then deleted | 4 each |
| New property on a class that many modules use | 31 |

These edits were not timed: other work was using the machine.

## Steps of an Android debug build

| Step | Done by |
|---|---|
| Resources: compile, link | aapt2, kept running |
| R classes, BuildConfig, small generated resources | Rust |
| Manifest | Google's manifest merger, in the JVM |
| Protobuf | protoc |
| KSP | KSP 2, in the JVM |
| Kotlin | Kotlin's Build Tools API, in the JVM, incremental |
| Java | javac, in the JVM |
| Hilt | Aggregation, then a second javac for the component |
| Class changes | Hilt entry points (own classes), then Firebase Performance and JaCoCo (**all** classes, libraries too) |
| Dex | D8: per class for modules, once per library |
| Desugared Java library, global synthetics | L8 and D8, once per machine and version |
| Java resources, native libraries, assets | Rust |
| Duplicate classes | Rust, from sorted lists; without merging, Android would silently take the first |
| Package and sign | Rust; unchanged entries keep their compressed bytes |

A library's dex depends on more than its jar: the class changes, the libraries it is desugared against, `minSdk`, the desugaring settings and D8's version are all part of its key.

## Moving over

`kiln import` runs the project's Gradle once and reads what each module ends up with, not the scripts. Values that are equal in all modules of a kind become defaults, what modules with the same convention plugin share becomes a preset, and the rest stays in the module. The files are then evaluated and must give each module exactly what Gradle gave it. What could not be carried over is a list with a reason for each.

During a trial, one side is the truth:

- **Follow**: Gradle is. `kiln.xdl` and `kiln.lock` are generated and carry a hash of Gradle's files. If those change, Kiln imports again or stops; it never builds from an old copy. `kiln edit` refuses and names the Gradle file.
- **Lead**: `kiln.xdl` is. For Android Studio, `kiln studio` writes a small Gradle project with only modules, source folders and libraries. Untested; Compose Preview is the doubtful part.

## The test that decides

Now in Android's demo debug app without Gradle: at least 70% of the time on the longest chain of steps without Gradle, and an app whose contents match. If that fails, a full replacement is not realistic, and we say so.

Then, as wall time and peak memory, against Gradle in the same state: nothing cached; libraries cached and all project code built; one-line edits. The second is the honest one: with a cold library cache, dexing about 200 libraries is most of a build, and leaving that out would make any tool look good.

After it: unit tests, a large app (DuckDuckGo), release builds with R8.

## Known hard parts

- **Changes that many modules really use.** Skipping does not help there; the steps themselves have to be faster.
- **The first build in a new JVM** is about four times slower than a warm one. On Linux a saved JVM may fix that (Kiln does it for Gradle); not tried for the compilers yet.
- **Plugins that change classes or resources.** Each needs a step, or blocks the modules that apply it.
- **Resolving libraries without Gradle**: rules for versions, platforms, variants. Until that works, `kiln import` writes the lock file.
- **Android Studio only knows Gradle.**
