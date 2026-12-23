# Kiln engine: a build system for Android and Kotlin that does not run Gradle

Draft, 23 December 2026. Nothing here is proven until the first milestone passes.

## What it is

- **One Rust program**, `kiln`. It keeps the build graph in memory, finds what changed, and runs only that.
- **Compilers stay loaded** in one JVM it drives: Kotlin, KSP, javac, D8, manifest merging, signing.
- **The build file says what a module is**, not how to build it. It is data: no functions, no conditions.
- **Gradle is used once, to move over**, and never for a build.

## The build file

The language is [XDL](https://github.com/gradle/xdl), the open data language that replaced Declarative Gradle's own on 17 December 2026. Kiln has its own parser in Rust and its own schema. Files are named `kiln.xdl`, so a project can keep its Gradle files while it tries Kiln.

A feature module of Now in Android, complete:

```
androidLibrary {
  namespace "com.google.samples.apps.nowinandroid.feature.topic.impl"
  uses [:feature]
  dependencies {
    implementation [
      :projects.core.data,
      :projects.feature.topic.api,
      :libs.androidx.compose.material3.adaptive.navigation3,
    ]
  }
}
```

`:libs.…` reads the project's existing `gradle/libs.versions.toml`. `:projects.core.data` is the module in `core/data`.

What modules share is in the root file, by name. This is what convention plugins do in `build-logic`:

```
project {
  name "nowinandroid"
  repositories [:google, :mavenCentral]
  defaults [
    android { compileSdk 37 minSdk 24 java 11 desugar true },
    kotlin { optIn ["kotlinx.coroutines.ExperimentalCoroutinesApi"] },
  ]
  flavors [ contentType: [:demo, :prod] ]
  presets [
    feature: androidLibrary {
      compose {}
      hilt {}
      dependencies { implementation [:projects.core.ui, :projects.core.designsystem] }
    },
  ]
}
```

`kiln.lock` lists every resolved library with its checksum. It is written by Kiln, one library per line, so a review shows exactly what an update changed.

## For agents, and for people in a hurry

Every command has `--json`, and the same facts in both forms.

| Command | Answers |
|---|---|
| `kiln build :app` | Builds. An error names the file, the line and, where known, the edit that fixes it |
| `kiln why :core:data` | Why it was rebuilt: the file and the declaration that changed, and who used it |
| `kiln show :app` | Every value in effect and the line it comes from |
| `kiln edit` | Structured edits (add a dependency, set a value). All or nothing, refuses to add an error, `--dry-run` shows the diff |
| `kiln schema` | Everything a build file may say, with an explanation of each |

A build step Kiln does not know is a small declared program: inputs, outputs, command. An agent can write one and Kiln checks it: it runs in an empty folder with only its declared inputs, twice, and must give the same result.

## Where the speed comes from

1. **No configuration.** Reading a few hundred small data files takes milliseconds.
2. **A file watcher and saved state**, so "nothing changed" is an answer, not a search.
3. **Stop early.** A module that changed inside but not in what it offers others stops there.
4. **Fewer steps.** Gradle ran 551 tasks for this app. Most copy, merge or bundle files for the next task. Kiln has about ten kinds of step and passes folders and lists of files.
5. **No dex merging in debug builds.** Android 7 and later load many dex files, so libraries are converted once, kept, and put in the app as they are.
6. **Compilers that are already warm.** The same Kotlin project compiled in 45 s in a new JVM and in 10 s in one that had done it four times. A JVM that stays, or on Linux a saved one (Kiln already does this for Gradle), gives a first build the speed of a later one.
7. **Memory is planned**: one JVM for all compilers, not one for Gradle, one for Kotlin and workers.

What it cannot remove is the Kotlin compiler's own work.

## Steps of an Android debug build

| Step | Done by |
|---|---|
| Resources: compile, link, R classes | aapt2 kept running; R classes written by Kiln |
| Manifest | Google's manifest merger, in the JVM |
| KSP | KSP 2, in the JVM, incremental |
| Kotlin | Kotlin's Build Tools API, in the JVM, incremental by class |
| Java | javac, in the JVM |
| Hilt | Hilt's own aggregation, and its class change |
| Protobuf | protoc |
| Dex | D8, per class for modules, once per library |
| Package | Written and signed by Kiln in Rust; only changed entries are rewritten |

## Moving over

`kiln import` runs the project's Gradle once, reads what each module ends up with (not the scripts), and writes the `kiln.xdl` files and `kiln.lock`. What it could not carry over is a list with a reason for each, never silent. `kiln check` builds with both and compares the two apps: classes, resources, manifest, native code.

## First milestone

Now in Android's demo debug app, without Gradle: at least 70% of the time on the longest chain of steps, and an app whose contents match Gradle's. If that fails, a full replacement is not realistic, and we say so.

After it: small edits, then unit tests, then a large app (DuckDuckGo, 363 modules), then release builds with R8.

## Known hard parts

- Plugins that change classes or resources (Firebase Performance, Crashlytics, JaCoCo, licences). Each needs a step.
- Resolving libraries without Gradle: rules for versions, platforms, variants. Until that works, `kiln import` writes the lock file.
- Android Studio only knows Gradle.
- Edits inside inline functions, constants, generated code: a stale app is worse than a slow one.
