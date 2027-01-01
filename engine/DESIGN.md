# Tandoor engine: a build system for Android and Kotlin that does not run Gradle

Status, 24 December 2026: debug builds need no Gradle at all, on a machine that never had it: Tandoor finds and downloads the libraries, compiles, packages and signs. Now in Android built this way starts and shows its first screen. `tandoor test` runs the tests in `src/test`. Release builds work too, with R8 and small resources, as an APK or as an app bundle for Google Play. SDK lint works without Gradle. `tandoor device-test` runs application tests on a connected device. See [The test that decided](#the-test-that-decided).

## What it is

- **One Rust program**, `tandoor`. It knows the build graph, finds what a change can reach, and runs only that.
- **The program is one file.** Its part in Java travels as source and is compiled once per machine, against the very versions of Kotlin, KSP and Hilt that the project uses.
- **Compilers stay loaded** in one JVM it drives: Kotlin, KSP, javac, D8, L8, the manifest merger, Hilt, class changes.
- **The build file says what a module is**, not how to build it. It is data: no functions, no conditions.
- **Gradle is used to move over, and to check** that both give the same app. Never for a build.
- Tandoor writes to `.tandoor/`, never to `build/`, so it does not disturb Gradle.

## Android-only Gradle comparison

In a fresh checkout use `tandoor import --android-only --variant debug` to
migrate Android independently of desktop and native targets. This keeps
ordinary JVM modules such as test servers, Android applications and libraries,
and the common and intermediate source sets inherited by Android main,
host tests and device tests. It excludes verified desktop applications and
non-Android KMP targets. An Android dependency on an excluded module blocks
import. Gradle must still be able to configure the original project.

Use `tandoor check --android-only --model .tandoor/gradle.json --offline` to verify
the lock or `tandoor check --android-only --gradle --variant debug` to query
Gradle again. The saved model remains complete. The lock records the scope
and tracks excluded modules’ Gradle scripts because they can affect Android.
The scoped import rejects classpath order differences and cannot be combined
with `--accept-gaps`. Build and test the resulting XDL normally. To change
scope use a fresh checkout, since import preserves existing XDL.

### When the application leaves Gradle

A project can build its application with Tandoor alone and keep the shared
Kotlin Multiplatform modules in both builds, because Gradle still builds iOS
and desktop. Name every module that Gradle no longer has:

```
tandoor check --gradle --android-only --variant debug \
  --tandoor-only :androidApp --tandoor-only :baselineprofile
```

The named modules are not compared, and the output lists them (`tandoorOnly`
with `--json`). Everything else is compared as before. The list must be exact:
a module that is missing from Gradle without being named fails the check, and so
does a named module that Gradle has or that the build files do not. Modules that
only Gradle has are treated as without the option. `--tandoor-only` also works
with `--model`, and `import` does not take it.

The variant is the application's, from `--variant` or `defaultVariant`. KMP
Android targets have no variants of their own, so any variant of the application
works, `benchmarkRelease` too. If Gradle still has ordinary Android libraries or
`com.android.test` modules, one of them must have a variant of that name, and
each library must end up with the variant that the application takes in Tandoor.
Otherwise the check fails.

## The build file

The language is [XDL](https://github.com/gradle/xdl), the open data language that replaced Declarative Gradle's own on 17 December 2026. Tandoor has its own parser in Rust and its own schema, published as a real `tandoor.xdls`. Files are named `tandoor.xdl`, so a project can keep its Gradle files while it tries Tandoor.

What modules share is in the root file. This is what convention plugins do in `build-logic`:

```
project {
  name "nowinandroid"
  repositories [:google, :mavenCentral]
  defaults [
    Module { java 11 },
    Android {
      compileSdk 37
      minSdk 24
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

- **Shared lists must say `append`.** In XDL a plain list replaces the one below it, so the module above would silently lose the preset's libraries. Tandoor refuses a plain list of dependencies in defaults and presets.
- `:libs.…` reads the project's `gradle/libs.versions.toml`. `:projects.core.data` is the module in the folder `core/data`; a map in the root file covers names that differ from folders.
- Values from outside have a short, closed list of sources: `{ localProperty "BACKEND_URL", otherwise "http://example.com" }`, also `property`, `env` and `gitRevision`. They are read when a step runs and count as its input.
- Tandoor supports a stated part of XDL (one root file, one file per module; defaults, presets, `append`, `prepend`, `remove`, `reset`). Anything else is an error that says so.

- **Order means something**: libraries count from top to bottom, and what a feature brings stands where its block does, unless the module names the same library itself. Of two libraries with the same class or resource the first wins, as in Gradle.

### Ordered generated assets

An Android module can select files from one source directory and publish the same ordered names as a Java string.

```
generatedAssets [
  patches: { sourceDir "patches", fromList { localProperty "selected", otherwise "" } }
]
buildConfig [PATCHES: { assetNames "patches" }]
```

With `selected=b.json, a.json` in the project's root `local.properties`, Tandoor copies the two files from the module's `patches/` into `assets/` and sets `BuildConfig.PATCHES` to `"b.json,a.json"`. Use `property` for a Gradle property. An empty selection removes previous copies and gives an empty string. An optional `into` changes the destination folder while the field still contains basenames.

`sourceDir` requires a list of regular filenames. Tandoor rejects missing files, links, subpaths, duplicates, empty items, Android-ignored names and `.gz` files that Android would rename. Use ordinary `from` or `fromList` without `sourceDir` for directory copies and filters.

Gradle import sees the current inputs of a verified declarative `Copy` or `Sync`. To use a property, edit the generated XDL and repeat the comparison. The ordered paths and any `BuildConfig` field must match Gradle. Changing the selection makes the comparison stale under strict import. Editing only the file bytes requires a rebuild. An XDL rule cannot authorize a Gradle `doLast` action, even if it declares the same inputs and outputs.

One imperative form is imported directly. A module's Groovy `build.gradle` can read a comma-separated list of paths from a Gradle property, or else from the module's own `local.properties`, and copy those files by name into a generated `main` assets folder in a single `doLast`. The importer never runs that action. It matches the complete source of the task and of the function that reads the property, then checks that the live action was compiled from those very lines and captured the expected folder and list. Any other statement, action, dependency or condition stays a named gap. The result is

```
generatedAssets [patches: { fromProperty "config_patches" }]
```

`fromProperty` follows Gradle's precedence: `-P`, `ORG_GRADLE_PROJECT_config_patches`, then `gradle.properties`. An empty project property still wins over `local.properties`. Paths must be absolute and ASCII, since a script resolves relative ones in the working directory of the Gradle daemon. A listed file that is missing is an error, where the Gradle action only prints a warning.

### Builds without Firebase

`googleServices {}` needs a `google-services.json` with a client for the application ID, in every build type. Often the file is kept out of the repository, or Firebase knows only the ID of the store's app. Name the build types that may go without:

```
googleServices { optionalIn [:debug, :preview] }
```

Without the file, or without a client for their application ID, these are built without Firebase's resources, and each build says so in a warning. With both they get the resources like any other. A build type that is not in the list fails, so a new one starts out strict. `like` does not pass the permission on. A file that is not valid fails everywhere.

`tandoor.lock` is the same with and without the file. In `tandoor check --gradle`, a listed build type without the file equals a Gradle project that does not apply the plugin, as scripts do that test whether the file exists. If Gradle does apply it, that is a difference. Import writes `googleServices {}` as before.

### Libraries

Repositories are asked in the order of the file. One may have a login and rules:

```
repositories [
  :google,
  :mavenCentral,
  {
    url "https://maven.company.com/m2"
    only ["com.company.*"]
    exclusive true
    user { env "MAVEN_USER" }
    password { env "MAVEN_PASSWORD" }
  },
]
```

`exclusive` means that nobody else is asked for these libraries, so nobody can slip in one of the same name elsewhere. A login is sent to its repository only, never over plain http, never along to where the repository redirects, and stands in no file that Tandoor writes.

When a library publishes several files, `{ library "sample:bridge:1", artifactType "aar", transitive false }` asks for the AAR alone. Use `artifactType "jar", classifier "tests"` for the tests JAR. Tandoor keeps the file choice in the dependency graph, so an ordinary dependency on the same version can still request the default artifact.

Both `only` and `except` accept a group, `group:name` or `group:name:version`. A star matches any text in its part. Import translates simple filters and common Gradle regular expressions for prefixes, subgroups and suffixes. Gradle's `includeGroupAndSubgroups("org.example")` becomes `only ["org.example", "org.example.*"]`. Exclusions use the same pair in `except`. For an expression it cannot translate, Tandoor reports the gap and limits the repository to the coordinates observed there.

Some Ivy repositories publish Gradle metadata in release folders. For example, `moduleDirectory "[module]-[revision]"` selects `sdk-2/sdk-2.module` and its files for `test:sdk:2`. The folder must contain `[revision]` and may use `[module]` for the module name. For group `org.example`, `[organisation]` gives `org.example` and `[organisationPath]` gives `org/example` for Maven-compatible layouts. This requires `exclusive true` and exact versions in `only`. Reimport and review the coordinates when upgrading. Tandoor checks the component identity and published checksums. It does not interpret Ivy XML or arbitrary layout patterns.

Tandoor resolves the way Gradle does, on purpose: the same libraries, versions, files and order for the same declarations. It reads POM files and Gradle's `.module` files, and follows platforms, constraints, strict versions, exclusions, relocations and variants. Rules that a Gradle script would write by hand are two lists in the root file:

```
force ["org.objenesis:objenesis:2.6"]
replace [
  "com.google.guava:listenablefuture": "com.google.guava:guava:33.4.0-android",
  "com.company:common": :projects.common,
]
```

A module can also declare `replace`. Its entries override the root rules when resolving that module and its tests. They do not follow the module into another module’s graph. Import uses module rules when another graph still resolves the original library or selects a different replacement library. Different resolved versions alone can arise from version conflicts. Import reports conflicting replacement libraries within one module.

Gradle composite substitutions become project replacements. For example, an included build named `widgets` can supply `:projects.widgets.core` from its `:core` library. Import uses Gradle’s build tree paths for both automatic and explicit substitutions. Keep the included source trees at the same relative locations. Their module files, root Gradle settings and build logic participate in the import freshness check.

A library whose own metadata is wrong is corrected with `metadataRules` in the root file. They do what Gradle's `dependencies.components.withModule(...)` and `all(...)` do in the common cases:

```
metadataRules [
  { module "com.company:bridge", addDependency ["com.company:core:2.1"], removeDependency ["com.company:junk"] },
  { module "com.company:legacy", variants ["runtime"], removeDependency ["com.google.guava"] },
  { module "org.old:logging", addCapability ["org.new:logging"] },
  { module "com.fasterxml.jackson.*", alignGroup "jackson" },
]
```

`module` is a group, a group with everything below it, one library, one version of it, or `*`. `variants` names the variants a rule is for: `compile` and `runtime` for a library with only a POM, otherwise those of its Gradle metadata. Libraries of rules with the same `alignGroup` get one version, the highest that one of them has, where they have it. `addCapability` says that a library contains another one, so having both is an error that `replace` can solve. The rules count wherever the library is used, also in tests and in the tools below, and a change to them makes a new `tandoor.lock`. Import does not read these rules from Gradle's scripts: it names the class path that differs, and you write the rule. Rules that change attributes, files or the status of a version have no word.

An exact Maven version such as `1.2-SNAPSHOT` needs a repository that publishes timestamped files and version-level `maven-metadata.xml`. Tandoor records each concrete filename, repository and SHA-256 in `tandoor.lock`. An existing lock continues to select those bytes, even when the repository advertises a newer snapshot. Run `tandoor lock` to select the latest publication, or repeat `tandoor import` to compare it with Gradle. Offline builds need the pinned files in the local cache. Unversioned local snapshots without a timestamp and build number cannot be pinned.

`tandoor.lock` lists every file from outside with its checksum and its repository, and the class paths, one thing per line, so a review shows exactly what an update changed. Tandoor writes it when the dependencies in the build files change, and only then. A new machine reads it and downloads all files at once without asking any repository what a library consists of. `tandoor build --locked`, for CI, refuses to change it.

### What large apps need

The features come from building DuckDuckGo, an app with 214 modules. Each is one block in the module that uses it:

```
androidLibrary {
  viewBinding { version "9.5.3" }
  parcelize {}
  metro { version "1.6.0", options ["interop-include-javax-annotations": "true"] }
  nativeCode { ndk "30.0.16248370", abis ["arm64-v8a"] }
  resValues ["string/app_label": "Example", "integer/count": "17"]
  manifestPlaceholders [deepLinkHost: "example.com", mapsKey: { localProperty "MAPS_KEY" }]
  sources [main: { assets ["../node_modules/rules/dist"] }]
  dependencies { ksp [:projects.codegen] }
}
```

- `viewBinding` writes the same classes as Android's plugin; the version is that of the small library they need.
- `dataBinding` uses the library and the annotation processor of Android's plugin, and brings the dependencies that the plugin adds. `addKtx false` and `addDefaultAdapters false` leave out the optional ones. As in Gradle without kapt, only Java can hold `@BindingAdapter` and `@Bindable`, and Kotlin does not see the class `BR`.
- `nativeCode` runs the SDK's CMake on the module's `CMakeLists.txt`, or the file named in `cmake`, once for each kind of processor. With `ndkBuild "src/main/jni/Android.mk"` it runs the NDK's `ndk-build` instead. A module uses one of the two. The module keeps the libraries as they were made; the app strips them when it knows the NDK.
- `prefab {}` offers the C++ libraries in the module's AARs to `nativeCode`: to CMake for `find_package`, to `ndk-build` for `$(call import-module,prefab/<name>)`. Tandoor picks the library that fits the processor, the lowest Android version, the NDK and the C++ library, and says why when none does.
- `prefabPublishing` puts a module's own C++ libraries and headers into its AAR as such a package, for [others](PUBLISHING.md#c-and-c-libraries) and for the modules of the same project. What Android's plugin would leave out in silence, such as a target that builds no library, is an error.
- `resValues` declares generated Android resources by type and name. A build type wins over a flavor, and the highest-priority flavor wins over the module default. Only the winning values are read. The importer checks them against Gradle's generation task. It reports unverified keys without printing their values.
- `sources` adds folders to those that Android knows, for `main`, a build type or a flavor. It does not replace them.
- A code generator may be a module of the same project. It is compiled first, and a change in it runs again in every module that uses it.
- [Compiler plugins](COMPILER_PLUGINS.md) take an ID, a Maven dependency or local JAR and ordered options. Tandoor locks their JARs separately from the application class path.
- The importer preserves non-default Kotlin module names with `kotlin { moduleName "root:name" }`. Kotlin and KSP both receive that name.
- `buildConfig [BRANCH: { git :branch }, COMMIT: { git :revision, short 8 }]` reads Git at the project root on each build. Detached checkouts report `HEAD` for the branch. The revision uses Git's unique abbreviation with a minimum length of 4 to 40 characters. Omit `short` for the full commit ID. Missing Git or an unreadable HEAD stops generation. The importer recognizes direct Kotlin string mappings from simple Git value sources in the included `plugins` build and compares each value with Gradle.

## For agents, and for people in a hurry

Every command has `--json`, with the same facts in both forms. `build`, `lock`, `check`, `show`, `edit`, `fmt`, `import`, `lint`, `check-style`, `format`, `test`, `device-test`, `run`, `publish`, `why` and `stop` exist. `tandoor bsp` speaks the Build Server Protocol instead. `check` so far only checks the build files.

| Command | Does |
|---|---|
| `tandoor build :app` | Builds, and says which variant. An error names the file, the line and, where known, the edit that fixes it |
| `tandoor lint :app --variant demoRelease --vital` | Checks fatal lint issues. Leave out `--vital` for the full lint report. |
| `tandoor check-style --locked --offline` | Checks the Kotlin sources of every module that has a `ktlint` or `detekt` block. With `--fix`, or as `tandoor format`, ktlint first corrects what it can, and so does detekt with `autoCorrect true` |
| `tandoor test :core:data --only Class.method` | Runs the tests on this computer. A failure names the test, its file and line. Modules whose tests passed and see nothing new are not run again |
| `tandoor device-test :app --device SERIAL` | Builds and installs both APKs, runs instrumentation and writes JUnit XML. Use `--assemble-only` instead of `--device SERIAL` to build without adb |
| `tandoor run :app --device SERIAL` | Builds the APK, installs it with adb and starts the first launcher activity. Omit `--device` to use adb’s default |
| [`tandoor bsp install`](BSP.md) | Writes `.bsp/tandoor.json`, by which editors find `tandoor bsp`, a Build Server Protocol server |
| [`tandoor publish :core:data`](PUBLISHING.md) | Publish a JAR or AAR, POM and checksums to a local directory or an authenticated Maven repository |
| [`tandoor why :core:data`](WHY.md) | Explain which steps ran or were skipped in the last build and show Kotlin lookup evidence when available |
| [`tandoor cache status`, `tandoor cache gc`](CACHE.md) | Show and trim the results of earlier steps. An HTTP server can share them |
| [`tandoor key [:app]`](CI.md#reuse-a-finished-apk) | One hash for everything an APK or bundle is made from, without building it. CI can then reuse one that exists |
| `tandoor show :app` | Every value in effect and the line it comes from |
| `tandoor edit` | Structured edits (add a dependency, set a value). All or nothing, refuses to add an error, lists the modules whose values change; `--dry-run` shows the diff |
| `tandoor check` | Check build files. A full comparison of Gradle and Tandoor outputs remains planned. |

[Declared build steps](STEPS.md) run a pinned WebAssembly tool on explicitly named inputs. They generate sources, resources, classes or assets, or check APKs after packaging. [Strict compile classpaths](STRICT_DEPS.md) are optional per module.

## Where the speed comes from

1. **No configuration.** Reading a few hundred small data files takes milliseconds.
2. **Fewer steps.** Gradle ran 551 tasks for this app. Most copy, merge or bundle files for the next one.
3. **Compilers that are warm**, and one JVM for all of them instead of one for Gradle, one for Kotlin and workers.
4. **Run only what a change can reach** (next section).
5. **No dex merging in debug builds.** Android 7 and later load many dex files, so a library is converted once and put in the app as it is.
6. **Longest chain first**, with a limit on memory as well as on cores. The limit on memory grows with the compilers' heap.

A cache of finished work comes last: the dex of a library, L8, global synthetics, and the [results of complete steps](CACHE.md), which another checkout or machine can restore.

What Tandoor cannot remove is the Kotlin compiler's own work.

## What a change can reach

"Something below changed" is the usual reason to rebuild a module, and it is usually wrong. Tandoor asks two sharper questions. Both answer "yes" when in doubt.

**Kotlin and Java modules.** While it compiles, the Kotlin compiler reports every name it looks up, found or not. Tandoor keeps them, as hashes. When a module's classes change, Kotlin's own comparison says which names changed, including members of subclasses. A module above runs only if it looked up one of them. This is the test Kotlin's incremental compiler makes after it has been started for a module; Tandoor makes it before.

**Metro lookup records.** Kotlin assigns plugin reads without a source location to every file in the current invocation. A partial compile can lose reads triggered by unchanged graph declarations. Always merging old reads would keep retired references.

Tandoor saves a second fingerprint per source for [eligible method-body edits](WHY.md#metro-edits). It preserves declarations, calls and names, including simple string template references. For a small grammar of integer returns it records the operators and operands used, allowing regrouping. Full file hashes still drive scheduling and cache keys.

Incremental compilation requires matching source structure, file membership, compiler settings, dependency versions, ordered snapshots, previous classes, lookup records and Kotlin cache. Every source must still have a known row after compilation. For edits that keep all names, Tandoor rejects new reads and requires any missing reads to have appeared in every previous row, with at least one complete row still intact.

For reference changes the fingerprint stores the ordered call and final property names separately. Explicit imports used exclusively by direct calls contribute their qualified targets and any local aliases. Kotlin looks up the original declaration at the import and can probe the package, enclosing class and inherited members under the local spelling. When only the alias changes, the worker checks that the declaration remains present and pairs each new probe with the old spelling in the same scope.

The worker checks the whole batch against the original rows, including unsuccessful probes. Switching between String members and Kotlin text extensions can change package and implicit receiver probes and the `CharSequence` read. An unrelated call that already used the new name on another receiver can stay unchanged.

After accounting for substitutions, the worker restores a missing read only if it occurred in every previous row and at least one source stayed outside the compilation. For a reference change the read must also be a recognized graph read or have disappeared independently from an unchanged source that Kotlin recompiled in this batch. A second edited file cannot supply that evidence. Ordinary reads covered by a substitution follow the fresh compiler observations even if every source originally used them.

Wildcard imports contribute a separate list of scopes. The worker permits a changed package to gain or lose probes for names observed outside the new wildcard scopes, plus verified substitutions. A name like `String` can gain a failed package probe even though it still resolves to the same type. The worker retains those probes. For wildcard and alias changes, the engine compares Kotlin's member snapshot with the previous one and reuses the checked snapshot for indexing. This catches changes to declaration types even when the declaration text stays identical.

The worker validates the rows it already loaded for Kotlin's incremental merge. When all rows are identical, including after a pure alias rename, it leaves the lookup file intact. Otherwise it publishes the changed rows together in one atomic replacement. A failed check or compiler error causes a full retry. Only an accepted result publishes its warnings. Exact undo restores them along with classes, lookup rows and compiler caches.

**Code generators** (KSP, Dagger, Hilt's component). They also see things nobody looks up by name: annotations, constructors, the types of members, one class after another. So Tandoor hashes what is visible of each class, annotations included, and walks from the classes a module uses along their declarations. The generator runs if the walk meets a changed class, or a name made from one (`Repo_Factory`). For generators that Tandoor does not know, any change below is reason enough.

### Local KSP edits

Kotlin and Metro always receive the complete source change. KSP can keep intact outputs for a block body edit or a simple single-line expression with an explicit return type. The existing Room and Dagger rules also cover some dependency changes.

For other processors, including project code generators, [the worker](worker/src/tandoor/KspReads.java) checks every provider and reachable helper after a successful KSP run. Local reuse requires a warning-free invocation and a supported subset of the KSP API. For example, reading a file’s top-level declarations qualifies, while walking declarations inside a function or explicitly requesting local annotations keeps full invalidation.

The [source hash](crates/tandoor/src/shape.rs) keeps the line count of each eligible body because processors can report the locations of later symbols. A single alias can change when the imported target stays fixed, both names start with capital letters, and the only use is a call inside an eligible body. Both spellings must be absent from declarations. Other import changes, signatures, inferred expression bodies, annotations, Java, schemas and unsupported syntax still run KSP. Dependencies must be unchanged. This evidence stays with the local result and its exact undo entry. It never authorizes a shared declaration cache entry or a dependency reachability shortcut.

### KSP dependency edits

Tandoor automatically checks whether KSP can reuse generated files after a method body changes in a Kotlin dependency. After a successful run, [the worker](worker/src/tandoor/KspReads.java) inspects the bytecode of every provider loaded by KSP, including transitive providers. It follows class references through helpers, lambdas and branches the run did not take. Every provider must qualify. An action cache hit alone supplies no evidence.

The check recognizes KSP symbols, common Kotlin and JDK operations and output writers. It checks KotlinPoet and Room against the resolved processor artifacts. File input, reflective invocation, native methods, missing classes, unsupported operations or more than 128 inspected classes keep the usual invalidation rules. This check assumes trusted processors and libraries. Local edits require the additional checks above.

A processor that reads local source text directly may still use only declarations from binary dependencies. If you have reviewed all providers in a module, you can override detection in its `tandoor.xdl`.

```xdl
kspDeclarationProviders [
  "example.codegen.Provider",
  "androidx.room.RoomKspProcessor$Provider"
]
```

Use the binary names registered in `META-INF/services/com.google.devtools.ksp.processing.SymbolProcessorProvider`, including the `$` for nested classes. The setting can also go in a `Module` default. It is a promise that these providers use only externally visible declarations from dependencies. Leave out processors that inspect bytecode, private implementation details or resources. Review the promise again after upgrades because a provider can change behavior without changing its name.

A nonempty list replaces automatic detection. It must cover every provider loaded by the worker, including transitive ones. Changing the list, processor code, processor classpath, worker or options invalidates the previous result.

Reuse requires identical local sources and schemas, intact outputs and unchanged dependency order. Only Kotlin output directories may differ. Their Kotlin member snapshots and class declarations must match. Local and anonymous classes without an exported shape must have identical class index rows. A changed row for such a class still runs KSP. If a class index changes, Tandoor compares the classes, member shapes, declaration types and supertypes, ignoring strings and references found only in method bodies. An explicit binary override never authorizes skipping local edits.

Tandoor keeps one previous set of KSP outputs per module for undo. It checks the files against their saved hashes and only restores them when the full source and schema inputs, ordered class path, processors, tools and options match. This includes undoing a dependency edit. Each entry records the full content of every dependency by hash and retains its own evidence about which processors ran. A miss runs all processors in a fresh output directory. Partial results from a failed or interrupted run are discarded.

To measure this on a generated Room and Metro app, put the release `tandoor` on `PATH` and run these commands from `engine/` with JDK 21 and Android SDK 36. Use the first command on both binaries. The other two check the new step decisions, damaged outputs and a custom processor that reads source text. Each run compares generated sources, classes and the unsigned APK with clean builds.

```sh
python3 tests/ksp_edits.py --files 300 --rounds 3
python3 tests/ksp_edits.py --files 6 --rounds 1 --check-steps
python3 tests/ksp_edits.py --files 6 --custom
```

### Kotlin compiler reuse

For KMP compilation, Tandoor records which source paths came from the common Kotlin roots during the normal source scan. It passes those Kotlin files to the compiler in root order. This avoids a second directory walk and preserves repeated paths when declared roots overlap.

For Kotlin, Tandoor builds the ordered list of snapshots only after deciding to compile. It indexes project snapshots by path once per compilation. The warm server budgets 16 MiB for class descriptions, including an allowance per entry. The application takes priority. The most recent KMP library can use up to 2 MiB within that budget. A class can reuse its description only when its complete content hash matches. Kotlin still computes its own ABI snapshot.

The server can undo Kotlin compilations for Metro applications, Metro Android libraries with generated delegation and eligible KMP libraries on JVM and Android. It keeps up to eight recent results across modules, evicting the least recently used first. The budget is 64 MiB per result and 128 MiB in total, including an allowance for file names and bookkeeping. Each result includes classes, the names looked up by the compiler and any incremental caches that the compilation used. Tandoor checks each file against the most recent result for the same output directory. Matching paths and full BLAKE3 hashes let it reuse buffers and skip recompression. Incremental results over 16 MiB and up to 192 MiB before compression use fast per-file zlib compression. Eviction uses the actual size of the complete result. Each entry must fit its limit independently. The total budget counts a shared allocation once, charging it to the most recent entry that holds it. The [edit checks](KMP.md#jvm-and-android-edits) cover incremental compilation of platform files and libraries with only shared sources on JVM and Android. A restore requires the same source paths and bytes, ordered class path and dependency contents, tools and options. Active custom plugins, unrecognized compiler arguments and Compose reports or metrics disable this optimization. A clean build, a changed lock or a source that moved during the build clears the history.

For [shared string edits](KMP.md#repeated-edits-to-a-shared-string), a successful whole compilation without warnings can also retain one changed source within the same budget. Tandoor compares that file directly and checks every other input against the whole compilation. It restores the saved classes and name lookups under the compilation marker. The edited source has no `expect` or `actual` declarations. Kotlin compiles it as a JVM file in a temporary directory, with the same plugins and the original linked classes on the class path.

Those classes can make a platform declaration visible to the isolated compiler. Tandoor requires exactly one changed class with the same declarations and a single runtime string change. All other bytes, including the instructions, constant pool indices and any other emitted classes, must match the whole build. The partial module metadata is discarded. Only a full compilation can serve as the reference for another edit. A verified edit can be restored on an exact undo.

The worker retains at most one Kotlin build session for those edits. Access is exclusive and keyed by the whole compilation and toolchain. A different key, a failed operation or an ordinary compilation or snapshot closes the session. Concurrent ordinary operations still use separate sessions. Kotlin computes the new output snapshot for every changed class tree.

<a id="sharing-the-kotlin-compiler"></a>

For verified Kotlin 2.4.21 and 2.5.0 tool sets, the worker can share one compiler class loader across modules with different combinations of Compose, serialization and Parcelize. Only plugins enabled by a module get compiler arguments. Metro normally has a separate compiler because its jar bundles other libraries. Unrecognized tool fingerprints and kapt keep their own class paths. Custom plugins stay isolated except for the verified analyzer described below. The [plugin test](tests/plugin_scope.py) counts actual compiler loads and checks output in both build orders.

Clean one-shot builds with both Metro and non-Metro modules can also share the compiler between those groups. Kotlin loads Metro in a plugin loader for each compilation. The parent loader contains the compiler and the approved bundled plugins. Plugin arguments keep their original order. The action key inputs and R8 rules stay the same.

Sharing between the groups requires no previous Kotlin steps in the variant, at least four available and configured threads and a step budget of at least 5,200 MiB (a 6 GiB compiler heap). Source sizes count handwritten Kotlin files in the plan. The cutoffs are heuristics.

- **Large minified APKs, bundles and standalone non-vital lint** can share the compiler with at least 4 MiB of eligible source and the verified Kotlin 2.5.0 and Metro 1.6.1 tool set. The first compiler JVM uses tiered compilation with `-XX:FreqInlineSize=40`. Lint keeps its scheduling limit of 2,600 MiB. This policy does not apply during fatal release checks. See the [minified build measurements](HOSTED-BENCHMARKS.md#clean-optimized-apks-and-play-bundles).
- **Minified APKs and bundles from 256 KiB up to 4 MiB** can use one C1 compiler, including when fatal release checks compile the modules before packaging. Standalone `lint --vital` keeps its previous behavior. R8 runs in a fresh JVM with an independent policy. See the [paired release measurements](HOSTED-BENCHMARKS.md#two-jvm-changes-for-minified-builds).
- **Debuggable APKs of build type `debug`** use the same size range for C1. From 4 MiB they use the 40-byte limit and raise the tier 4 thresholds fourfold to reduce competition with D8. See the [paired debug measurements](HOSTED-BENCHMARKS.md#one-cold-kotlin-compiler-for-debug-apks).

The last two policies also require at least 15 GiB of machine or container memory. Every planned Kotlin module must qualify. The verified pairs are Kotlin 2.4.21 with Metro 1.6.0 and Kotlin 2.5.0 with Metro 1.6.1. Only the verified local Compose Stability Analyzer 0.15.0 JAR with Kotlin 2.5.0 can join these policies. Its bundled Kotlin libraries must stay out of the parent loader. The worker passes it to Kotlin alongside the module’s own plugins. A different checksum, another active custom plugin or an unrecognized compiler argument disables these policies for the whole plan. The resident server keeps its usual policy.

On a warm request the server compares the parsed lock files directly. It writes changed build state through a 64 KiB buffer into a temporary sibling of `state.json` and publishes the file by rename. A request can skip this write only if the saved record was untouched, its file stamp still matches and no interrupted step needs recovery. A skipped compile that advances dependency information still updates the record.

To time a six-module Metro app, use the same JDK, SDK and release binary setup as above. The first command works on both binaries. The second checks undo, redo, missing cache files and a changed dependency with an unchanged ABI. Both compare classes, class descriptions, ABI snapshots and the unsigned APK with a clean build after every edit.

```sh
python3 tests/metro_edits.py --files 120 --rounds 3
python3 tests/metro_edits.py --files 8 --rounds 1 --check-steps
```

Run `python3 tests/metro_bodies.py --check-steps` to compare classes, lookup records and unsigned APKs for Metro edits with and without Compose. The test checks name substitutions and explicit import changes across files, the timestamp of the unchanged graph class and lookup file reuse on neutral edits. Use `python3 tests/metro_bodies.py --files 24` on both binaries for a timing comparison with 24 extra injected services.

Kotlin remembers snapshot files by name. The worker saves Kotlin's classpath
snapshot to a temporary file, streams its bytes through SHA-256 and uses the
first 16 digest bytes as the filename before publishing it atomically.
This avoids loading a second copy or sorting a separate class map. The
[Compose edit check](tests/kmp_shared.py) verifies each filename and compares
the full digest across edited, serial and clean builds.

#### Saved classes of the compiler

A Kotlin compilation loads some ten thousand classes of the compiler. A new JVM reads, checks and links all of them. Tandoor saves them once in a Java class data archive (CDS), and every later JVM with the same JDK, compiler tools and options maps that file. A second thread loads the classes on its list ahead of the compiler.

A build never waits for the archive. After ten quiet seconds a server without one starts another JVM with the lowest priority. It repeats a whole compilation of one module with all results in a temporary folder, and writes the archive when it ends. The next command, or `tandoor stop`, ends it at once. Tandoor repeats only compilations that write nowhere else: no custom compiler plugins, no reports and no dumps. On Linux it also needs 2 GiB of free memory.

The archives are in `cds` in the store, about 100 MB each. The five used last stay. Java compares an archive with the JDK and the worker's jars, and starts without it if it is missing, damaged or from something else. `TANDOOR_JAVA_OPTIONS=-Xshare:off` turns all of this off.

The saved time comes before the first answer. In sessions on a small module the next dozen edits took about a tenth longer than without an archive, some 10 to 20 ms each.

One-shot builds use an archive that is there but never make one. [`class_archive.py`](tests/class_archive.py) checks that making one leaves the project alone and that classes are the same with, without and with a damaged archive.

## Measured

Whole builds from the command to the signed APK, as a person types it. The same edits for both tools, one tool at a time on a quiet machine with 4 cores and 16 GB, five rounds, the middle value. Gradle 9.7.1 with its configuration cache and its daemon, build cache off; the libraries were already downloaded and converted for both. `tandoor.lock` was there.

| | Small app, Gradle | Tandoor | Now in Android, Gradle | Tandoor |
|---|---|---|---|---|
| Clean, nothing running (3 and 4 rounds) | 25.6 s | 9.4 s | 105.5 s | 75.3 s |
| The same with `--once`, or on CI: Tandoor's process ends with the build (3 rounds) | 25.6 s | 6.9 s | 105.5 s | 50.1 s |
| Clean, warm | 7.4 s | 1.4 s | 44.7 s | 28.1 s |
| No change | 1.09 s | 0.02 s | 1.78 s | 0.08 s |
| Inside a function of a screen | 2.18 s | 0.95 s | 4.11 s | 1.30 s |
| Inside a function of a core module | | | 2.45 s | 0.57 s |
| New function | 1.93 s | 0.79 s | 10.94 s | 0.80 s |
| New property on a class that many modules use | | | 15.66 s | **12.50 s** |
| Changed text | 1.47 s | 0.18 s | 2.37 s | 0.45 s |
| New string | 1.53 s | 0.26 s | 4.51 s | 0.67 s |
| Most memory | 3.7 GB | 1.5 GB | 10.6 GB | 4.0 GB |

The project's own settings let Gradle and the Kotlin daemon take 4 GB each; Tandoor's one JVM may take 3 GB.

**Weak spots**: a change that many modules really use is only a fifth faster, and in a JVM that is not warm yet it can take longer than a clean build. A clean build with nothing running is 1.4 times as fast for the larger app, and 2.1 times with `--once`.

**With `--once`**, which is also what it does when `CI` is set, Tandoor tells Java to leave its thorough compiler off. For one build that compiler costs more than it gives back: a clean Now in Android took 46 to 52 s without it and 66 s with it. In a process that stays it is on, because every later build profits.

**Release builds** of Now in Android and the small app with R8, all libraries on the machine. Clean: nothing running, three rounds for Tandoor with `--once`, two for Gradle. Gradle's check `lintVital`, which Tandoor does not have, is left out here; with it Gradle took 228 and 270 s.

| | Small app, Gradle | Tandoor | Now in Android, Gradle | Tandoor |
|---|---|---|---|---|
| Clean, nothing running | 68 and 69 s | 33 s | 220 and 221 s | 157 s |
| Change inside a function, processes warm: five edits | | | 142, 91, 86, 70, 66 s | 73, 58, 55, 53, 52 s |
| No change | | | 1.89 s | 0.13 s |
| Most memory, clean | 2.4 GB | 1.9 GB | 8.1 GB | 4.4 GB |

R8 is the same program in both and takes most of the time, 51 s even in a warm process. So the lead is smaller than in debug builds.

**Tests**, Now in Android, 173 of them, Robolectric and screenshots included. Two or three rounds, the middle value or both. Everything was compiled before unless an edit is named; Gradle ran with a warm daemon and without its build cache.

| | Gradle | Tandoor |
|---|---|---|
| Run all tests | 92 s | 39 to 42 s |
| Change inside a function of a core module, then all tests | 78 and 83 s | 37 and 42 s |
| The same change, then only the 34 tests of that module | 7.1 s | 5.1 s, after a few more edits 3.2 s |
| No change, one module | 1.55 s | 0.08 s |
| Most memory while all tests run | 6.0 GB | 2.9 GB |

Three tests fail with both tools on this machine, so their module runs every time.

### Is it the same app?

Against Gradle's clean build: the same 629 entries (108 for the small app), no class of a library or of the app missing, nothing referred to that is not there. What differs:

- 177 compiled XML files and the resource table: the same trees and the same resources, stored in another order.
- Helper classes that D8 makes for old Android versions. Tandoor converts each library alone, so they have other names and there are about 150 more of them. 118 library classes differ through that.
- One class of the app: two compiler plugins ran in another order, so two fields are set in another order.

Against Tandoor's own clean build: 27 edits, one after the other, each compared with a clean build in another folder. Every output file and the APK were equal byte for byte. In the small app the same holds after builds that were killed at 15 different moments, two builds at once, a changed signing key, a changed environment value and a removed feature.

**Release builds** against Gradle's, with R8: Now in Android has the same 6,201 classes with the same fields, methods and code sizes, the same 248 keep rules, and a baseline profile with the same 11,272 lines. The small app was also built with desugaring, `shrinkResources`, `tools:keep`, services, reflection and a build type that is debuggable and minified: every entry the same, the packing aside. The packages are 2 % smaller. Without `minify`, some helper classes of D8 have other names and the classes are split over the dex files in another way. Ten edits, each in a release and in one without R8, gave byte for byte what a clean build gives.

Both apps, debug and release, were started on an emulator (Android 11, without hardware acceleration) and keep running. Its image is one for tests that draws no pictures, so what was checked are the texts on the first screens.

### Finding the libraries

| | Small app | Now in Android |
|---|---|---|
| Libraries | 87 | 386 |
| Class paths that are exactly Gradle's, order included | all | all, for each module of the app |
| `tandoor.lock` from scratch, nothing on the machine (downloads included) | 6 s, 141 MB | 11 to 14 s, 421 MB |
| `tandoor.lock` again, everything on the machine | 0.05 s | 0.19 s |
| The first build ever, downloads included | 51 s | 173 s |

The first build ever is long because every library is converted to dex once. That app is byte for byte the one that was built with Gradle's class paths.

## Steps of an Android debug build

| Step | Done by |
|---|---|
| Resources: compile, link | aapt2, kept running |
| R classes, BuildConfig, small generated resources | Rust |
| Manifest | Google's manifest merger, in the JVM |
| Protobuf | protoc |
| SQLDelight interfaces | SQLDelight 2.4.1 in an isolated JVM before KSP and Kotlin |
| KSP | KSP 2, in the JVM |
| Kotlin | Kotlin's Build Tools API, in the JVM, incremental |
| Java | javac, in the JVM |
| Hilt | Aggregation, then a second javac for the component |
| Class changes | Hilt entry points (own classes), then Firebase Performance and JaCoCo (**all** classes, libraries too) |
| Dex | D8: per class for modules, once per library |
| Desugared Java library, global synthetics | L8 and D8, once per machine and version |
| Java resources, native libraries, assets | Rust, with the selected NDK for native symbols |
| Duplicate classes | Rust, from sorted lists; without merging, Android would silently take the first |
| Package and sign | Rust; unchanged entries keep their compressed bytes |

A library's dex depends on more than its jar: the class changes, the libraries it is desugared against, `minSdk`, the desugaring settings and D8's version are all part of its key.

### SQLDelight interfaces

An Android module can declare `sqlDelight { database "Catalog", packageName "ex.db", verifyMigrations true }`. Tandoor pins the compiler and SQLite 3.18 dialect in the lock. It reads `.sq` and `.sqm` files from `src/<set>/sqldelight` and regenerates the Kotlin sources when the inputs change or an output goes missing. Keep the runtime dependency in the module. The separate Gradle tasks for schema snapshots and migration tests remain outside the build.

Import checks one database with the standard Android source folders, output directory, generator action, options and compiler JARs. It reports custom generators, database dependencies, flavored modules and other dialects as gaps.

### Licensee assets

For Licensee 1.14.1, `tandoor import` can write `licenseeAsset "app/cash/licensee/artifacts.json"` on an Android application. It checks the plugin JAR, the report and copy actions, the destination and the connection to the selected variant's asset merger. It recognizes Licensee's own copy task and the reviewed single-file copy implementation in Element X.

Licensee resolves and validates the POM metadata during import. This includes modules without a runtime file and respects the project's exclusions. Tandoor keeps the normalized records in `tandoor.lock` with the runtime graph fingerprint and report checksum. Rust regenerates the JSON from those records and verifies the bytes before packaging. Import runs neither Gradle task. A new variant, changed Gradle inputs or a lock refresh requires another import. Tandoor does not run license policy checks independently.

### AboutLibraries resources

For AboutLibraries 15.3.0, `tandoor import` can write `aboutLibrariesResource "raw/aboutlibraries.json"` on an Android application, an Android library, or the `android` block of a KMP library. It checks the plugin JAR, the task's type, actions, conditions and dependencies, the destination, and that the selected variant's resource tasks consume it. The plugin's own collector then builds the index in memory. Import does not run the Gradle task or read its output folder.

`tandoor.lock` keeps each library and license record with the class path fingerprint and the index checksum. Rust regenerates the JSON from those records and verifies the bytes before packaging. The `collect.configPath` folder must be inside the project and contain no symbolic links. Its files are recorded by checksum, so adding, removing or editing a definition requires another import. So does a new variant, a changed Gradle input or a lock refresh.

A library may also use Paparazzi. Import accepts the verified index task as a dependency of `preparePaparazziDebugResources`, and [the combined fixture](tests/combined_import.py) checks that its tests see the same index as with Gradle. Any other added dependency still blocks the import.

An Android library with `androidResources false` can supply assets without generating an R class. Import checks the order of all Android modules in Paparazzi's resource and asset lists, then checks the package list separately against the modules with resource generation enabled. The combined fixture changes a generated asset in such a library and compares the rendered result with a clean build.

Kover 0.9.11 still deletes its previous coverage report before unit tests when instrumentation is disabled. Paparazzi import accepts that leading cleanup action only with the reviewed class and JAR and evidence that the plugin is inactive. Keep Gradle for coverage.

Unless `offlineMode` is on, the plugin downloads SPDX license texts from the network, and it ignores a failed download. Tandoor pins the texts that import received and refuses an index with a missing one. A later Gradle build can receive a text that has changed since. Import also refuses an index if a POM or parent POM is missing. `includeMetaData`, `fetchRemoteLicense`, `fetchRemoteFunding`, a custom output outside `res/raw`, and an index that `StrictMode.FAIL` rejects remain gaps.

### ABI split versions

With `versionCode 100`, the following configuration gives the universal APK code 100, the arm64 APK code 102 and the x86_64 APK code 104.

```
splits {
  abi {
    enable true
    include ["arm64-v8a", "x86_64"]
    universalApk true
    versionCodeOffsets ["arm64-v8a": 2, "x86_64": 4]
  }
}
```

The base code stays in BuildConfig and the app bundle. Tandoor applies positive offsets to the linked APK manifest before signing. Unlisted splits use the base code. Import checks that all enabled variants use the same offsets. With a universal APK, `abiFilters` may select exactly the split ABIs. Other combinations remain blocked.

## Release builds

Use `tools { kotlin "2.4.21", androidPlugin "9.5.3" }` to select Android tools together. The default is 9.3.2. The selection controls AAPT2, manifest merging, the Android Builder, release rules, baseline profile compilation, the default view binding version and APK and bundle metadata. Changing it requires a new lock. Fresh imports select the application's version when supported. For other versions Tandoor selects the Builder and reports the remaining difference.

The separate `androidBuilder` setting overrides only D8, L8 and R8. In an existing import that selected only `androidBuilder "9.5.3"`, replace it with `androidPlugin "9.5.3"` and repeat the import to compare the updated settings.

Application `keepRules` and library `consumerKeepRules` are collected from the module, the selected flavors and the build type. Manifest placeholders use the build type first, then the highest-priority selected flavor, then the module default. JNI excludes, first matches and ABI filters go in `packaging.nativeLibraries`. The APK and bundle include the union of those ABI filters and the `abiFilters` lists of the selected flavors and build type. With no filters, they include all ABIs. Use `packaging { noCompress [".dat"], locales ["fr"] }` for the app's compression and resource filters. A flavor can override the application ID, version and target SDK before suffixes are added. For dependencies specific to one combination, use `variants [demoRelease: { dependencies { implementation [":extra"] } }]`.

`tandoor build --variant release` makes an app for users. What it needs stands in the build type:

```
buildTypes [
  debug: {}
  release: {
    minify true
    shrinkResources true
    keepRules [:androidOptimize, "keep.pro"]
    signing :upload
  }
]
```

An explicit build type key takes precedence over a flavor key. If neither supplies one, `unsigned true` on the build type leaves the APK or bundle unsigned for external signing. Imports preserve this setting when Gradle has no key. Older files without a signing choice still use the debug key. Installation and device tests require signed APKs.

`tandoor build --unsigned`, with or without `--bundle`, leaves the signature out whatever the build file says. It reads neither the keystore nor its settings, so the job that builds a release never has to hold the upload key, or a throwaway one:

```sh
tandoor build :app --variant release --bundle --unsigned --once --locked --json
jarsigner -keystore upload.jks -signedjar app-release.aab app-release-unsigned.aab upload
```

The file ends in `-unsigned.aab` or `-unsigned.apk`, and `signed` is false in the JSON report. Apart from the signature, its entries have the same order and the same compressed bytes as in a signed build of the same tree. Building one removes the other, so no old file stays beside it. Only this option and `unsigned true` leave a signature out. If a key is named and cannot be read, the build fails. `tandoor key --unsigned` gives such a file its own key. Sign APKs with `apksigner`, because `jarsigner` only makes the old v1 signature, which Android 11 and later refuse in apps that target them.

For an active non-debug signing configuration, import can write `storeFile { env "RELEASE_STORE_FILE" }` for a configuration named `release`. The absolute path outside the project must belong to just that configuration and match both Gradle's active store and the environment variable exactly. An unmatched external path stays literal. Project-local paths and debug stores keep their existing behavior. The uppercased configuration name also prefixes `_KEY_ALIAS`, `_STORE_PASSWORD` and `_KEY_PASSWORD`.

A locked build reads the variable again, so the store can move. A fresh `tandoor check --gradle` still requires the resolved path to match Gradle's. Verify the public signing certificate fingerprint independently.

Use `debugKeystore "signature/debug.keystore"` in the application to choose an existing store relative to the module for every variant that uses `:debug`. It must use Android's standard debug alias and passwords. Tandoor stops if the file is missing. The importer preserves project-local debug stores after checking the credentials in Gradle. For other credentials, supply the full `debug` entry in `signing` with environment or property references.

For an APK with `minSdk` 21 through 23, Tandoor signs with v1 and v2 using the SDK's [apksigner](https://developer.android.com/tools/apksigner). APKs with JCEKS keys also use this tool. Choose `androidBuildTools "36.0.0"` in `tools` to match the tested version. Tandoor passes the two single-line passwords on standard input. Signing takes place in a temporary folder beside the APK. A failed signing step leaves the previous APK in place. For app bundles signed with an RSA key in JCEKS, a separate JDK process signs the JAR signature file. It receives passwords through a private pipe and returns the signature and certificate chain. Tandoor packages these with the same reproducible ZIP metadata it uses for JKS and PKCS12.

For non-debuggable APKs with a baseline profile, Tandoor writes dex metadata beside the APK under `profile/28/` and `profile/31/`. Each file has the APK's basename and the extension `.dm`. On `tandoor run`, Tandoor uses `adb install-multiple` to install the matching pair on Android API 28–30 or 31 and above. Older devices install just the APK.

| Step | Done by |
|---|---|
| Keep rules of the app, its modules, its libraries, Hilt and the resources | Rust, with the same rules about versions of R8 and about options a library must not set as in Gradle |
| Baseline profile: patterns written out before R8 renames classes, then in Android's own format | Google's profgen, in the JVM |
| Shrink, optimize, rename, and leave out unused resources | R8, in the JVM. It gets the classes themselves; no class is converted to dex before |
| Desugared Java library, only what the app uses | L8 |
| Short names for resource files | aapt2 |
| Package | Rust, with libdeflate at its highest level |

- **Without `minify`** each class and each library is converted as in a debug build and all are merged into few dex files.
- **What R8 did** is in `.tandoor/<variant>/app/`: `mapping.txt` with the old names, and in `r8/` the rules in effect, what was removed and what was kept.
- **R8's JVM** uses a 100-byte hot inlining limit for a single build. On Linux with at least four CPUs, 15 GiB of memory, four configured threads and a 5,200 MiB step budget (6 GiB heap), it also raises HotSpot's four tier 4 thresholds to [16 times the JDK 21 defaults](HOSTED-BENCHMARKS.md#delaying-tier-4-in-the-one-shot-r8-jvm). This gives C2 fewer methods to compile before the JVM exits. With exactly four CPUs and four configured threads inside those limits, a [small program](HOSTED-BENCHMARKS.md#where-c1-applies) uses C1 alone. The estimate counts up to 96 MiB of uncompressed program classes from directory metadata and JAR entries. Resource shrinking, dynamic features, Hilt, Firebase Performance, coverage or unavailable size information keep the tiered setting. The resident server keeps its usual settings. Explicit JVM options still come last.
- **R8 always looks at the whole app**, so any change in the code runs it again. A build without a change does not.

### App bundles

`tandoor build --variant release --bundle` writes the `.aab` that Google Play takes, instead of the APK. All steps up to R8 are the same, so whoever has built one of the two gets the other in about a second. Tandoor writes the bundle and its signature itself, in Rust, without bundletool.

- **Compared with Gradle's**: bundletool made the APKs for all devices from both bundles. For the shrunk test app all 237 APKs had the same contents, byte for byte. For Now in Android the classes were the same; what differed were line numbers inside XML files, the mark of the mapping in the dex files, and the note about git.
- **Time**, for a clean Now in Android with nothing running, without `lintVital` (2 rounds): Gradle 193 and 189 s with 8 GB, Tandoor with `--once` 144 and 141 s with 4.1 to 4.6 GB. Most of it is R8, which both use.
- **How the store splits it** stands in the block `bundle`, for example `bundle { splitLanguage false }`; `tandoor import` takes it over. Folders for some devices only are not supported, and Tandoor says so.
- **The list of libraries** that Google Play uses for its warnings is in the bundle, with checksums and dependency edges from the lock. Older locks need `tandoor lock` to record these edges. `bundle { libraries false }` leaves the list out.
- Names of source files are not in it, not even where Gradle leaves them.

### Dynamic features and asset packs

A module can be a part of an app that the store delivers by itself. The app names both kinds, and only `tandoor build --bundle` can build an app with dynamic features:

```
androidApplication {
  dynamicFeatures [:projects.maps]
  assetPacks [:projects.levels]
}
dynamicFeature {                  // maps/tandoor.xdl; src/main/AndroidManifest.xml says when it is delivered
  namespace "org.example.maps"
  dependencies { implementation [:projects.app] }
}
assetPack {                       // levels/tandoor.xdl; the files are in src/main/assets
  packName "levels"
  deliveryType "on-demand"        // or "install-time", "fast-follow"
}
```

- **A feature** is compiled against its app and linked against the app's resources. It brings the classes, resources and files that its app does not have, by the name of a library and not by its version, as in Gradle. ID, version, target and signature are the app's. The app's manifest lists the components of all features.
- **Numbers for resources** follow the order of `dynamicFeatures`: down from `0x7e`, or up from `0x80` when the app has `minSdk` 26 or more. Changing the order changes them.
- **`minify`** stands in the app and shrinks the features with it, with their `keepRules`; R8 gives each feature its own dex files.
- **An APK** cannot have dynamic features, so `tandoor build` without `--bundle` stops and says so. Packs with `install-time` are put into an APK, which Gradle does not do; for the others there is a note.
- **Compared with Gradle's** by `tests/features_assetpacks.py`: the same files, manifests and classes, and with R8 the same dex files, byte for byte.
- **Not supported**, and refused with a message: a feature that depends on another feature, Hilt in a feature, and `shrinkResources` or `firebasePerformance` in an app with features. `tandoor import` reports instant delivery of a pack and device tests of a feature.
- **The baseline profile** covers only the dex files of the app itself.
- **`tandoor lint` does not look into features.** It can call a resource of the app unused that only a feature uses.

### Native symbols

The app's `packaging.nativeLibraries.ndk` selects an installed SDK NDK, falling back to the app's `nativeCode.ndk`. Tandoor runs `llvm-strip --strip-unneeded` on copies of libraries with symbol tables. For libraries that should retain them, write `keepDebugSymbols ["**/libkeep.so"]` in `packaging.nativeLibraries`. The tool binaries and symbol settings participate in the packaging key. If the NDK is unavailable, Tandoor warns and leaves the libraries intact.

The build type's `debugSymbolLevel` accepts `"NONE"`, `"SYMBOL_TABLE"` and `"FULL"`. The defaults are none for debuggable builds and symbol tables for other builds. For APKs, the separate symbols are in `native-debug-symbols.zip` beside the APK. The JSON result includes its path as `nativeSymbols`. Bundles carry these files under `BUNDLE-METADATA/com.android.tools.build.debugsymbols/`.

For minified applications with the Compose plugin and Kotlin 2.4.21, the lock includes Kotlin's group mapping generator. Tandoor reads the application's classes, its modules and its runtime libraries, adds Compose stack trace entries to the combined R8 and L8 mapping, and recomputes the mapping hash. A separate input file keeps a retry from appending entries twice. The bundle contains the same final mapping. Other compiler versions still get a warning for missing Compose metadata. Tandoor warns about missing Crashlytics uploads. It does not upload symbols or mappings.

## Android lint

`tandoor lint` builds the selected application's classes and merged manifest, then runs `cmdline-tools/latest/bin/lint` from the Android SDK by default. Set `TANDOOR_CMDLINE_TOOLS` to an installed package version such as `24.0` to select the same lint executable for explicit checks and fatal release checks. A missing pinned version stops the check. The project descriptor in `.tandoor/<variant>/<module>/lint/project.xml` lists the variant's Java, Kotlin, resources, manifests, class folders, compile class path and rule jars. It marks generated Java and Kotlin files, including KSP output, and test sources for the selected variant. The descriptor uses the production class path. Checks that require libraries available only to tests can differ from Gradle. It never needs a signing key. `--offline` applies to both dependency resolution and lint. With `checkDependencies`, Tandoor gives SDK lint the app and its module dependencies together when they share the same lint settings, have no baseline and declare no separate checks. The combined report uses full source paths and appears under the app. Modules with different policies, custom check declarations or baselines retain separate reports. Unit and instrumentation tests with their own class paths still run separately.

Google Services generates strings that libraries such as Firebase read by name. In an isolated app report, Tandoor gives SDK lint the original AAR `res/raw` XML declaring those lookups if it survives resource overlays. Only literal `tools:keep` string lists that name generated values and no app-authored values qualify. Gradle still reports unused app strings even if an AAR names them. The descriptor and the XML are part of the input check for reuse.

Separate reports do not mean separate processes. Tandoor writes one command line per report and runs all of them in one Java process, which calls lint's `Main` once for each, as the Android Gradle plugin does. So lint, its Kotlin compiler and the rule jars are loaded once, and what Java has compiled for one module serves the next. The modules with the most source start first. `TANDOOR_THREADS` limits how many run side by side, with at least 4 GB of the machine's memory for each and never more than four. The heap is 1 GB for each and 1 GB more. A single report goes the same way. For each call in a Kotlin file, lint 24.0 compares the Kotlin function with every method of that name in the jars to find the one it stands for, also if it has just done so. The shared process puts a [small class](crates/tandoor/src/LintMemo.java) before that, which asks once per function and report and gives the same answer again. It is left out for versions of lint that Tandoor does not know. The descriptor names the client, `cli`: without a name lint calls itself "" for the whole process, and a SARIF report written beside that one says so. Before it analyses anything, Tandoor compiles the modules, but it leaves out native code, Prefab packages and generated assets, which no check can see.

A command line gets a process of its own, through the SDK's script, if the shared process ends early or runs out of memory, if lint gives an exit code other than 0 or 1, or if any check broke down while it ran. Lint counts those errors itself, so this also works where `LintError` is turned off or, as with `--vital`, not shown. A warning then says how many modules that were, and `.tandoor/<variant>/lint-jobs.log` holds what the process printed. The same happens for all of them, without a warning, if `JAVA_OPTS` or `LINT_OPTS` contain quotes, `$` or backslashes, which only the script can take apart. The arguments of each report are in `lint/arguments` beside its descriptor.

**What has not changed is not analysed again.** Before lint starts, Tandoor writes down everything that lint can see for a report, with the hash of its content, and looks for a result with exactly that list. If there is one and its report files still have their hashes, the report counts again, with the same text, the same files and the same failure. An error stays an error. Without a change lint does not start at all. The list is in `lint/inputs`, so `diff` tells why a report was made again, and the result in `lint/kept.json`, which is removed before lint starts and written last. The JSON output counts such reports in `reused`. The list has

- the arguments and the descriptor, so all settings of the `lint` block, and the hash of every file or folder that they name: sources, resources, manifests, class folders, the class path, rule jars, the baseline and the configuration
- all other files of the module, because lint takes source folders from what it finds and looks into them itself
- every Java and Kotlin file below a folder that lint takes for the root of a package. For a module without sources that is the whole module, with what other builds left there. Lint also gets the app beside each separate library of the project's top folder, for its permissions, and does the same there, so an edit to a source of the app module runs those libraries again
- every `lint.xml` in a folder above any of these or above a Gradle file, such as `gradle/wrapper/lint.xml`, and whether Gradle files lie there
- the Gradle files, version catalogs and properties of the project, and what lint last heard about new versions of Gradle, with its age in days. Lint ignores the folder of a module that the descriptor gives and looks for one with the module's name. If there is none, as for `:atlas` in `features/atlas`, it takes the project's folder and warns there about an old Gradle wrapper. It also asks whether a value in a property file is the path of something, so the list says that too
- lint's own jars, its database of APIs, the SDK platforms with their revisions, the JDK and the Java options
- the environment variables that lint reads
- today's date, but only for a report whose XML files have a `pin-set`, which may expire. The other checks of lint 24.0 with a date only ask whether August 2023 is over
- the folder of the project, because reports name it

A module that uses another one runs again when the classes of that one change, also inside of a method: lint can read them. If libraries share the report of the app, lint analyses them together, and an edit in one makes that report again. The app's merged manifest reaches every library, so a new permission runs all of them.

Some results are never kept. A note then says `lint runs each time, because …`, except where the reason lies in the run itself:

- Other versions of the command line tools than 24.0. Somebody has to read first what the checks of a version look at. `latest` may be another one, so set `TANDOOR_CMDLINE_TOOLS=24.0`.
- Rule jars whose code asks for the time, chance, the environment, files, the network or another process. That does not concern the rules in the AndroidX libraries that were looked at.
- A `lint.xml` that names rule jars or a baseline, a property file with the password of a proxy, because lint then reads every `.gitignore` above it, variables such as `LINT_OPTS` or `ANDROID_LINT_JARS` that make lint read something else, and Java options that Tandoor does not know.
- A run in which a check broke down or connected to an address, in which an input changed, that was stopped, or that needed a process of its own.

Without `--offline`, lint asks for the newest Gradle when a module gets the project's folder and the last answer is a week old or missing. That run is not kept, the next one is. On a fresh CI runner this happens every time, so use `--offline` there if these modules shall be [restored](CACHE.md#lint). [One test](tests/lint_keep.py) compares each report after an edit with a clean run, [another](tests/lint_reads.py) watches lint with strace and fails if it asks for a path that is neither in the list nor explained.

Measured on HomeSafe, 17 reports, after a build, with `TANDOOR_THREADS=2` and each Java process limited to four cores, on a shared 12-core Mac (two runs each): 287 and 274 s with a process for each, 67 and 67 s with one for all, with the same bytes in every report. Processor time fell from 834 and 782 s to 273 and 267 s. In single runs one process with one thread took 116 s, a third thread saved 4 s more and needed 1.5 GB more memory.

The shared process uses Java's parallel garbage collector, unless the Java options name another, and hands a method to Java's thorough compiler only after four times the usual number of calls. Java also stops collecting the whole heap each time it has compiled a certain amount of code, unless room for code gets scarce. [Hosted runs](HOSTED-BENCHMARKS.md#clean-lint) show what that and the memory of methods save. On the same 17 reports, two at a time and with four cores, single runs executed 2.57 trillion instructions with Java's defaults, 2.23 with the parallel collector and 1.95 with both, 24 % less, with the same bytes in every report. That Mac was overloaded and swapping, so its elapsed times say little. The parallel collector let the process grow by up to 1.4 GB, within the same heap limit. Leaving out the thorough compiler altogether halves the work for two small reports but was stopped on HomeSafe, where it was far slower.

```
lint {
  baseline "lint-baseline.xml"
  xmlReport true
  sarifReport true
  checkReleaseBuilds true
  checks [:projects.lint-rules]
}
```

`baseline` names an existing file relative to the module. A missing file stops the check. `disable`, `warningsAsErrors` and `allowErrors` control reporting and exit status. Tandoor includes checks from AARs, JARs and local JVM rule modules with an IssueRegistry service. Reports go beside the descriptor. `--json` gives their paths and the lint output.

Standalone lint checks the source manifest for version fields. Tandoor supplies them during merging. For an application, Tandoor reads the merged manifest and disables the SDK's `MissingVersion` check only when both `android:versionCode` and `android:versionName` are present and nonempty. Other manifest checks still read the source files.

`checkReleaseBuilds` follows Gradle on import. For hand-written projects it defaults to false. When enabled, non-debuggable APK and bundle builds run fatal checks before packaging. `tandoor lint --vital` runs them separately. These reports use the `lint-vital` folder. The SDK's lint version and model can differ from Gradle's. Compare findings before switching CI.

## ktlint and detekt

```
ktlint { version "1.7.1", ruleSets ["io.nlopez.compose.rules:ktlint:0.4.27"], baseline "ktlint-baseline.xml" }
detekt { version "1.23.8", config ["config/detekt.yml"], baseline "detekt-baseline.xml", buildUponDefaultConfig true }
```

`tandoor check-style` runs the command line programs that the two projects publish. `tandoor.lock` holds each with its rule sets and the checksum of every file, resolved the way Gradle does it, so a run needs neither Gradle nor a network. A build does not download them and does not depend on them. Values that all modules share go into `Ktlint { ... }` and `Detekt { ... }` in the `defaults`; a module turns a tool on with `ktlint {}` or `detekt {}`.

Each module has one step per tool. Its inputs are the sources, the settings, the baseline, every `.editorconfig` beside or above the sources and the tool itself. A step without findings is not run again until one of them changes. One with findings runs each time and fails the command. A tool that breaks, a missing settings file and a module without the tool that was asked for are failures as well. ktlint checks modules with equal settings in one process, since its start costs more than most modules.

ktlint reads the `kotlin` and `java` folders of all source sets and the module's own `*.kts` files, detekt the four folders that its Gradle plugin reads. `sources`, `include` and `exclude` change that. Files in `build` folders are never read. By default detekt runs without types. [`typeResolution true`](STATIC_CHECKS.md#opt-in-to-detekt-type-resolution) gives it the class path of the module's variant, which Tandoor compiles first; `classpath` adds locked JVM libraries.

Import takes over both plugins only if their tasks are as the plugins made them: it compares versions, rule sets, settings and the list of files. Tasks of the project's own, added actions, conditions, `ignoreFailures`, `autoCorrect`, filters in code and other differences are named, and the plugin stays an open difference. [STATIC_CHECKS.md](STATIC_CHECKS.md) tells how to run what Tandoor has no word for beside it.

## Tests

`tandoor test` runs what stands in `src/test` and in the folders of the variant, such as `src/testDebug`, with JUnit 4, JUnit Platform, Robolectric, Compose, Hilt and Roborazzi if the module uses them. The tests of a module are a module of their own to Tandoor, so they take the same steps, and compile only when what they use changed.

- **What a module says**: libraries in `testDependencies { unit { … } }`, and in `testing { unit { … } }` whether tests see resources (`includeAndroidResources`), `returnDefaultValues`, `heap`, `jvmArguments`, `systemProperties`. `--define roborazzi.test.record=true` sets a property for one run.
- **Test processes** run side by side as far as cores and a third of the machine's memory allow. Each module gets its own JVM by default. `testing { unit { forkEvery 100 } }` starts another after every 100 test classes. JUnit Platform first discovers top-level classes so nested and dynamic tests stay with their parent. A runner with non-class containers cannot use this batching mode.
- **One module's classes side by side**: `parallelForks 4` lets four processes work on them. Each takes the next class when it is done with one, the slowest of the last run first. Gradle's `maxParallelForks` deals the classes out beforehand, so one process can be left with most of the work. The processes must not share files, databases or ports. In a system property `{tmp}` is a process's own empty temporary folder and `{fork}` its number, for example `systemProperties ["app.data": "{tmp}/data"]`. Tests can also read the number as `org.gradle.test.worker`, as with Gradle. A process that dies fails the run and names the class; the others go on with the rest, and a class that nobody ran is a failure. Threads (`TANDOOR_THREADS`) and memory still limit how many run at once. Paparazzi modules and Axiom captures keep one process.
- **Only Java's fast compiler** runs in these processes. They live for seconds, and the thorough one took a third of the processor time and gave nothing back. `jvmArguments ["-XX:TieredStopAtLevel=4"]` brings it back for a module that computes a lot.
- **Not run again**: a module whose tests passed, if its classes, libraries, resources, options and the files beside its tests are the same. Tests that failed always run again. A test that reads anything else, such as the clock, the network or a file elsewhere, needs `--again`.
- Each process gets an empty folder for temporary files, and Tandoor removes it. The results are also written as JUnit XML, in `.tandoor/<variant>/<module>@test/results`.

### Run host tests with Axiomatic

`tandoor prepare-axiom` compiles host tests and writes a local classpath manifest for Axiomatic 0.17.0. It runs no tests and records no passing results. A compile failure leaves the requested output absent. Older manifests point to build directories whose contents can change even during a failed build. Never reuse a manifest after an edit, clean or failure. Create a new temporary directory for each preparation and use `&&` to run Axiom only on success. For example, to run one method in a JVM library with JDK 21, use

```sh
work=$(mktemp -d) &&
tandoor prepare-axiom :core --output "$work/classpaths.tsv" &&
  axiom run --manifest "$work/classpaths.tsv" --tests 'example.ExampleTest#first' \
    --strict-reconcile --reconcile-out "$work/requests.tsv" --junit-xml "$work/xml"
```

To require a full passing suite before exporting, use `tandoor test :core --export-axiom NEW_FILE`. A cached pass counts. Skipped or empty suites and failures prevent this export. Both commands require the same checkout and JDK when running Axiom. Run it before editing or cleaning the build.

Each row describes one module and its test task. JVM libraries use `test`, Android modules use `test<Variant>UnitTest`, KMP Android host tests use `testAndroidHostTest`, and KMP JVM targets use `<target>Test`. Select a KMP target with `--target` and an Android variant with `--variant`. Native and device tests are outside this format. Both commands reject filters, `--only`, `--define` and unsupported launch settings.

The manifest contains absolute paths and encoded JVM settings, including system properties that may be sensitive. Keep it private and local. Tandoor creates it with mode `0600` and refuses an existing destination or `NEW_FILE.env` sidecar. Delete the temporary directory after use.

Supply test IDs separately. Neither preparation nor export records witnesses for test selection. Axiom's reconciliation report and JUnit XML account for **requested** IDs. A class fallback can execute additional methods. To check **executed** identities, observe the methods themselves, as [the integration test](tests/axiom.py) does.

### Record a JVM test baseline with Axiomatic

For a JVM library with JUnit 4, use JDK 21 and set `AXIOM_HOME` to a trusted Axiomatic 0.17.0 installation. Capture runs the installation's Java agent in each test JVM. Use a fresh checkout and keep the same output location for capture and selection. Capture requires an absolute `TANDOOR_OUT` under this project’s `build/classes` as shown. Keep that exact value for `prepare-axiom` after the edit. Axiom 0.14.0 hashed zero class files in the default `.tandoor` directory in the sample project. Check the class count in the snapshot log before using the baseline.

```sh
export PATH="$AXIOM_HOME/bin:$PATH"
export TANDOOR_OUT="$PWD/build/classes/tandoor"
work=$(mktemp -d) &&
  tandoor test :core --capture-axiom "$work/base" --axiom-home "$AXIOM_HOME" &&
  axiom snapshot --repo . --manifest "$work/base/classpaths.tsv" \
    --witness-dir "$work/base/witnesses" --out "$work/golden.axg" &&
  axiom pack --golden "$work/golden.axg" --out "$work/golden.axb"
```

Capture runs the entire requested suite even after a cached pass, with one test class per JVM. It leaves ordinary test results separate. Use a new destination each time. A failing suite leaves the destination absent. After an interruption, discard any partial destination and its sibling `.axiom-*` staging directory, then retry with a fresh name. Keep the witnesses and manifest private. Finish the snapshot before editing the project.

After editing production code, compile again and ask Axiom which tests to run.

```sh
tandoor prepare-axiom :core --output "$work/current.tsv" &&
  axiom select --repo . --golden "$work/golden.axb" \
    --manifest "$work/current.tsv" --out "$work/selected.txt"
```

In the [capture test](tests/axiom_capture.py), Axiom selected neither of two tests on unchanged code, then selected only `PriceTest#fee` after an edit to `Price.fee()` in the same module. It does not establish coverage for Android resources, other test engines or cross-module edits. Keep running the full suite for changes outside the cases you have verified.

### Host test settings

Checked with Now in Android: the same 173 tests as Gradle, by name, with the same result for each, including three comparisons of screenshots that fail on this machine with both. Class paths, their order and the manifests of the tests are Gradle's.

Gradle's test class file patterns go in `testing.unit.includeClasses` and `excludeClasses`. They match paths such as `example/LoginTest.class` before classes are split into JVMs. A single star stays within a folder and a whole `**` segment covers any number of folders. Exclusions win. Method filters and categories still need separate handling.

A `testImplementation` constraint on the target JVM environment can select a library variant for local tests. For example, `testing { unit { jvmEnvironments ["com.google.guava:guava": "standard-jvm"] } }` selects the JVM artifact only if Guava is already in the graph. It leaves the application and processor paths alone.

With `testing { unit { separateKsp true } }`, only `testDependencies.unit.ksp` supplies processors for unit tests. Import reads the test processor configuration's parents to determine whether it inherits the main `ksp` dependencies.

`testing { unit { junitPlatform true } }` uses the project's JUnit Platform launcher and engines. Tandoor imports Gradle's choice and also detects Jupiter dependencies. Put `junit-platform-launcher` and `junit-jupiter-engine` on the test runtime class path, plus `junit-vintage-engine` when JUnit 4 is present. Missing required engines stop the run. The mixed suite in CI exercises a failing nested Jupiter test alongside passing JUnit 4 tests, XML output and method selection.

Not there yet: tests in `src/testFixtures`, a report as a page, projects without an application. Robolectric still downloads its Android files by itself.

### Tests on a connected device

For an application, put tests in `src/androidTest`, with optional flavor and variant folders such as `src/androidTestDemo` and `src/androidTestDemoDebug`. Configure the runner and its libraries in the application module.

```
testing { device { runner "androidx.test.runner.AndroidJUnitRunner", animationsDisabled true } }
testDependencies {
  device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] }
}
```

For variants with Android test configurations, `tandoor import` compares and locks the test compile and runtime class paths. With older imports or hand-written files, run `tandoor device-test :app --variant demoDebug --assemble-only` once to add them to `tandoor.lock`. Subsequent builds can use `--locked`. The test compiler resolves the app and runner dependencies together. The test runtime uses versions pinned by the target and omits libraries the app already packages.

The test APK defaults to the application ID plus `.test`. Override `applicationId`, `namespace` or `runnerArguments` in `testing.device`. Flavors can set `testApplicationId`, `testRunner` and `runnerArguments`. Each argument overrides the corresponding default by name. For example, `runnerArguments [size: "small"]` selects small tests with AndroidJUnitRunner. An explicit `--only` replaces the configured `class` argument.

Instrumentation sources inherit the target's Metro compiler settings. If the target enables `BuildConfig`, the test module generates its own class in the test namespace with the test application ID and the configured fields.

`tandoor device-test :app --variant demoDebug --device SERIAL` installs both APKs and runs instrumentation every time. Omit the serial for adb's default device. Use `--only 'demo.sample.VariantTest#target'` to select one method or repeat `--only` with class names. The raw transcript and JUnit XML go in `.tandoor/<variant>/app@androidTest/results/`. A failed test, an empty suite or an incomplete run returns a nonzero exit status. Use `--json` for counts, failures and paths.

To collect profiles from a self-instrumenting `androidTest` module with AndroidX Benchmark, select each generator method explicitly. Use a dedicated test installation on a device where both the test package and adb can access its external media directory. AndroidX can clear files directly in its own staging directory at startup. Do not keep other data there.

```sh
tandoor device-test :profiles --variant nonMinifiedRelease --device SERIAL \
  --only 'demo.ProfileGenerator#collect' --profile-output fresh-profiles --json
```

The destination must be new and its parent must exist. Repeat `--only Class#method` for multiple generators with distinct simple class and method prefixes. Leave `class` and `additionalTestOutputDir` out of the runner arguments. Tandoor supplies them for this run. This mode excludes Orchestrator and `--assemble-only`.

Tandoor checks the AndroidX Benchmark 1.6.0-alpha03 status format. Each selected method must pass and report a dated profile under the fresh subdirectory Tandoor creates in `/sdcard/Android/media/<test-package>/`. Tandoor pulls only those files and removes that subdirectory. Custom file prefixes and parameterized names are unsupported. With the default consumer settings, `baseline-prof.txt` combines baseline and startup rules. Startup rules also produce `startup-prof.txt`. A startup-only generator therefore produces both files. The JSON `profiles` array lists each output’s `path` and rule count (`rules`). Review the files before copying them into the application's profile source set. Tandoor does not apply custom Gradle profile filters or edit source files.

For a suite that needs other apps on the same device, provide signed, standalone APKs. Repeat `--helper-apk` for files supplied by CI. Relative command-line paths start in the working directory.

```sh
tandoor device-test :app --device emulator-5554 --locked \
  --helper-apk fixtures/accounts.apk --helper-apk "fixtures/test data.apk"
```

Tandoor imports prebuilt APKs declared with Gradle's `androidTestUtil(files("fixtures/accounts.apk"))` when the files are in the project. In the application module the equivalent is `testing { device { helpers [{ files ["fixtures/accounts.apk"] }] } }`. These paths start in the module directory. Tandoor installs declared helpers first, then command-line helpers in order. It checks that each package ID is distinct from the app, the runner APK and every other helper. An installation failure stops the run. Tandoor leaves installed packages on the device, including helpers installed before a failure. Use a disposable emulator for a clean device on each run.

File helpers are separate inputs. Supply them on each CI machine and omit `--helper-apk` with `--assemble-only`. Tandoor also supports Maven and project helpers. [Android Test Orchestrator](ORCHESTRATOR.md) requires pinned Maven helpers and either `testing.device.orchestrator` or `--orchestrator`. Tandoor imports Gradle’s `ANDROIDX_TEST_ORCHESTRATOR` execution mode for application tests.

Use a debuggable, unminified application with minSdk 21 or newer and a runner that emits Android instrumentation status records. Tandoor does not provision devices, run test annotation processors or support standalone test modules.

## Moving over

`tandoor import` runs the project's Gradle once and reads what each module ends up with, not the scripts. Values that are equal in all modules of a kind become defaults, what modules with the same convention plugin share becomes a preset, and the rest stays in the module. What could not be carried over is a list with a reason for each. Then Tandoor evaluates the files and compares every class path of the imported variant with Gradle's, and a part of the settings; [GAPS.md](GAPS.md) says which it does not compare.

Import follows the selected build tasks' prerequisites and finalizers. It inspects added actions without running them, including named `doFirst` and `doLast` actions from Kotlin scripts. It checks the implementation class and plugin origin of actions added by AGP and Metro. An unrecognized action, a removed compiler action, a custom execution condition on a compiler or packaging task, or an ASM instrumentation task blocks strict import. Diagnostics give the task path and omit user-supplied labels. A convention plugin can still change behavior inside a standard task, so grouping its settings into a preset does not clear its plugin diagnostic.

Run [the task inspection fixture](tests/import_work.py) with `python3 engine/tests/import_work.py /path/to/gradle-9.9.4` from the repository root. It uses an Android project with Groovy and Kotlin scripts. The added actions, predicates and bytecode visitor fail if Gradle tries to execute them during import.

Keep Gradle for [static checks](STATIC_CHECKS.md), coverage, dependency audits, graph reports and Firebase App Distribution. Import gives an advisory for reviewed versions of these tools and Gradle's Kotlin DSL accessors report when their tasks are outside the inspected build graph. It checks the plugin class and JAR checksum in each project. Kover also needs instrumentation explicitly disabled. Missing evidence, a changed JAR or a task wired into the inspected graph keeps the plugin diagnostic blocking.

It is one command, and Gradle has nothing to do afterwards. The small app took 12 s, Now in Android with its 36 build files 31 s, almost all of it Gradle. No file was touched by hand; the app built from these files is byte for byte the one built from the files that were moved with care before. A constant whose value stands in no build file may be a secret, so only its name is written.

An incomplete comparison blocks building, testing, installing and relocking until the import succeeds or the differences are explicitly accepted. Subsequent builds and tests warn when the selected variant differs or common Gradle inputs change. They do not start Gradle. Two more complete modes are still planned.

- **Follow**: Gradle is. `tandoor.xdl` and `tandoor.lock` would be generated and carry a hash of Gradle's files. If those change, Tandoor would import again or stop, and never build from an old copy. `tandoor edit` would refuse and name the Gradle file.
- **Lead**: `tandoor.xdl` is. For Android Studio, a command `tandoor studio` could write a small Gradle project with only modules, source folders and libraries. It does not exist yet; Compose Preview is the doubtful part.

## The test that decided

Now in Android's demo debug app without Gradle: at least 70% of the time on the longest chain of steps without Gradle, and an app whose contents match. If that had failed, a full replacement would not have been realistic.

It passed for debug builds: every step from the sources to the signed APK runs without Gradle, and the contents match as described above. Since then Tandoor also finds the libraries itself.

DuckDuckGo's `playDebug` variant built after accepting the reported differences in a temporary copy. Both Tandoor's and Gradle's APKs reached onboarding on Android 14. [GAPS.md](GAPS.md) describes the differences, the untested variants and where Tandoor is slower.

## Known hard parts

- **Changes that many modules really use.** Skipping does not help there; the steps themselves have to be faster.
- **The first build in a new JVM** is still several times slower than a warm one, even with the [saved classes](#saved-classes-of-the-compiler). What is left is mostly code that Java has not compiled yet.
- **Plugins that change classes or resources.** Each needs a step, or blocks the modules that apply it.
- **The first build on a machine** converts every library to dex. CI should keep Tandoor's [action cache](CACHE.md) or store between runs. Where threads share cores, as on hosted runners, conversions leave one core to the other steps and start only when none of those could, because the first Kotlin modules hold up all others.
- **Android Studio only knows Gradle.**
