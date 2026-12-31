# Import a Bazel or Buck2 target

[README](../README.md) · [Gradle import](../README.md#from-gradle) · [Bazel](#from-bazel) · [Buck2](#from-buck2) · [Supported inputs](#supported-inputs) · [Real repositories](#tested-on-real-repositories) · [Verification](#verify-the-port)

Tandoor asks the original tool for a configured target graph. It follows the selected dependencies, copies declared sources and writes a standalone project with one XDL file per module and a shared `tandoor.lock`. The copy is a snapshot. Reimport to a new directory if the original build changes.

Build the engine and set `TD` as in the [quickstart](../README.md#quickstart). Install `bazel` or `buck2` on `PATH`. Use a **trusted checkout**. Even a dry run executes the original tool, which may evaluate repository code, start daemons, download inputs or update its own caches and lockfiles.

## From Bazel

At the workspace root, replace `//greeting:greeting` with the exact label of a Kotlin or Java library. Tandoor uses [Bazel `cquery`](https://bazel.build/query/cquery) to read the configured attributes, including selected sources.

```sh
"$TD" import --bazel //greeting:greeting --dry-run --json
```

Review the preview, build the reference JAR and choose a new destination outside the workspace.

```sh
bazel build //greeting:greeting &&
  "$TD" import --bazel //greeting:greeting --output ../greeting-tandoor
```

Inspect [Bazel actions](https://bazel.build/query/aquery) for compiler flags, processors and generated files before [comparing the results](#verify-the-port).

## From Buck2

At the root of the owning cell, use a local label. Tandoor runs `buck2 audit cell --json` to identify the cell and [Buck2 `cquery`](https://buck2.build/docs/users/commands/cquery/) to read the configured targets. Legacy Buck requires [manual mapping](#map-the-inputs).

```sh
"$TD" import --buck2 //greeting:greeting --dry-run --json
```

Review the preview and save the JAR path from the reference build.

```sh
buck2 build //greeting:greeting --show-output &&
  "$TD" import --buck2 //greeting:greeting --output ../greeting-tandoor
```

Inspect [Buck2 actions](https://buck2.build/docs/users/commands/aquery/) for code generation, toolchain behavior and configuration transitions before [comparing the results](#verify-the-port).

## Build the copy

In the same shell, use the module name printed by import. For example, `//greeting:greeting` becomes `:greeting` and `//greeting:util` becomes `:greeting:util`. The importer normalizes punctuation in names and refuses collisions.

```sh
cd ../greeting-tandoor &&
  "$TD" check &&
  "$TD" build :greeting --locked --json &&
  "$TD" why :greeting --json
```

**For automation**, check the exit status and `ok`. The JSON report includes `module`, a `modules` map from original labels to Tandoor paths, `sources` keyed by destination path, generated `xdl` and the `output` directory. A dry run validates XDL in memory and skips dependency resolution. A full import publishes the new directory only after generating its lock. `verified` remains `false` because a query alone cannot establish artifact or test parity.

## Supported inputs

| Input | Automatic conversion |
|:--|:--|
| JVM libraries | `java_library`, `kt_jvm_library` and `kotlin_library` with local Java and Kotlin files, aliases, Bazel file groups and `resources`. Hidden resource files and Buck2 file groups stop the import. |
| Java level | Read from Bazel’s compile actions, which include `.bazelrc` and the toolchain, and from Buck2’s `source`, `target` and `java_version`. Java 17 where nothing says it. `--java N` raises lower levels to N. |
| Kotlin version | 2.3.0 unless you pass `--kotlin`. Pass the version of the original toolchain to get the same class files. |
| Compiler flags | `-A` processor options, including those from `.bazelrc`. `-Xopt-in` and `-X` flags for Kotlin. Lint and Error Prone checks are left out and listed in `notes`. Other flags, such as `--add-exports`, stop the import. |
| External libraries | Mapped on their own from the `maven_coordinates` tags of `rules_jvm_external` and from Buck2’s `mvn:` downloads. The original graph decides what stands below each library, so overrides and exclusions are kept, and every version is pinned with `force`. The import stops if a file has another checksum than in the original. Where `rules_jvm_external` does not say which repository has a library, add your own with `--repository URL`. The report’s `libraries` compares the new lock with the original, and `notes` names each difference. |
| Annotation processors | `java_plugin` on Java sources, from Maven or built in the workspace. Each becomes a module that names its `processor_class`. Processors on Kotlin sources need [kapt or KSP](../engine/KAPT.md) by hand. |
| Dependencies | Buck2 `deps` → `implementation`. Bazel `deps` → `api`, because Bazel compiles against the whole graph below them. `exports` or `exported_deps` → `api`, `runtime_deps` → `runtimeOnly`, `provided_deps` → `compileOnly`, `neverlink` libraries → `compileOnlyApi`. Add `--maven LABEL=group:name:version` for a library that the graph does not identify. |
| Host tests | Add one `java_test`, `kt_jvm_test` or `kotlin_test` with `--test-target`. Its `deps` must include the requested target. For Bazel the copy runs the same one class: `test_class`, or the source with the name of the target. `jvm_flags` are kept, but not `--jvmopt` or `--test_env` from `.bazelrc`. Suites, unfamiliar JUnit runners and tests with `data` or `env` stop the import. Other test targets stay in the original build. |
| Android debug builds | `android_library`, `kt_android_library`, `android_binary` and `kt_android_binary` with a local manifest, namespace from `custom_package` or the manifest package, numeric `minSdkVersion` and explicit `--compile-sdk N`. Apps need a manifest package and numeric `targetSdkVersion`. Declared `resource_files` copy into `src/main/res`. |

When an import stops on an external label, map the exact label in the message to the reviewed artifact. Replace `--bazel` with `--buck2` for a Buck2 project.

```sh
"$TD" import --bazel //greeting:greeting \
  --test-target //greeting:greeting_test \
  --maven //third_party:junit=junit:junit:4.13.2 \
  --output ../greeting-with-tests &&
  (cd ../greeting-with-tests && "$TD" test :greeting --locked --again --json)
```

For Android, try `"$TD" import --buck2 //app:app --compile-sdk 36 --dry-run --json`. Tandoor uses its own debug signing and packaging. The importer leaves original keys behind. If absent, app versions default to code `1` and name `1.0`.

**Limits.** The importer accepts one explicit `//package:target` and rejects a target whose configurations differ. Repeat `--query-arg=FLAG` to pass flags to the original tool’s queries, such as `--query-arg=--config=ci` or `--query-arg=--target-platforms=//platforms:default`. It cannot translate arbitrary Starlark behavior, generated sources such as protobuf, prebuilt JARs without Maven coordinates, symlinks, separate resource rules, an Android `custom_package` that differs from the manifest, custom compiler plugins or remote execution. A copy has no record of the original’s later changes: reimport it or repeat the comparison. If you interrupt an import, delete the `.tandoor-import-*` folder beside the output. A target with a recognized rule name may still implement custom behavior. Check the original actions and compare outputs. An explicit Maven mapping substitutes a pinned artifact for that dependency’s entire target, so review its transitive graph.

To exercise both query paths locally, install the quickstart toolchain, Bazel 9.4 and Buck2. From the Tandoor repository root run `python3 engine/tests/starlark_import.py "$TD"`. The [fixture](../engine/tests/starlark_import.py) uses small Starlark rules to expose the graph and then builds the generated Kotlin libraries, tests and Android debug apps with Tandoor.

## Tested on real repositories

On 2026-12-31 we ran a dry-run import for 252 Java and Kotlin library targets in five public repositories. The first importer converted 3 targets. The revised importer converted 147. The [survey](../engine/benchmarks/starlark/survey.json) lists the three original successes under `convertedByFirstVersion` and the revised result for each target under `targets`.

| Repository | Commit | Converted | What stops the rest |
|:--|:--|--:|:--|
| [Copybara](https://github.com/google/copybara) (Bazel) | `1915ee6` | 67 of 69 | Runtime `data` files |
| [Dagger](https://github.com/google/dagger) (Bazel) | `5513545` | 23 of 51 | Annotation processors on Kotlin sources, `add_exports` |
| [Buildfarm](https://github.com/buildfarm/buildfarm) (Bazel) | `445bfb7` | 4 of 43 | Generated protobuf and gRPC code |
| [Flogger](https://github.com/google/flogger) (Bazel) | `dd07963` | 2 of 10 | JARs that a `genrule` builds |
| [Buck2’s Java and Kotlin toolchain](https://github.com/facebook/buck2) (Buck2) | prelude of release 2026-12-25 | 51 of 79 | `--add-exports`, generated protobuf code, JARs without coordinates |

For Copybara and Buck2 we sampled every second target. For Dagger we covered the compiler, runtime, producers, SPI and `third_party` packages.

To repeat the Buck2 survey, start with a disposable copy of [`examples/with_prelude`](https://github.com/facebook/buck2/tree/292537fd9e42461d32f833b8d76679002069b63d/examples/with_prelude). Run `buck2 expand-external-cell prelude` with the 2026-12-25 binary. Remove the `prelude = bundled` entry under `[external_cells]` in the copy’s `.buckconfig`. From the expanded `prelude/` directory, run `"$TD" import --buck2 LABEL --dry-run --json` for each label in the survey’s `buck2.targets` map. The example’s platform settings matter for these targets.

A converted dry run is not proof, so we built the following ports and compared the JAR of every imported module with the original one.

| Target | Modules | Source files | Classes | Same bytes | Same code | Different |
|:--|--:|--:|--:|--:|--:|--:|
| Copybara `copybara_main` | 113 | 723 | 1,330 | 149 | 1,173 | 8 |
| Copybara `kotlin` | 4 | 18 | 38 | 4 | 32 | 2 |
| Dagger `producers` | 4 | 102 | 188 | 69 | 119 | 0 |
| Dagger `spi` | 12 | 79 | 117 | 60 | 57 | 0 |
| Buck2 `android/resources` with `--kotlin 2.4.21` | 24 | 96 | 164 | 164 | 0 | 0 |
| Buck2 `android/apk` with `--kotlin 2.4.21` | 26 | 95 | 163 | 163 | 0 | 0 |
| Buck2 `resource_source_map` with `--kotlin 2.4.21` | 23 | 49 | 100 | 100 | 0 | 0 |
| Buck2 `android/bundle` with `--kotlin 2.4.21 --java 17` | 30 | 100 | 172 | 0 | 0 | 172 |

“Same code” means that instructions, constants, annotations, signatures, flags and the class file version are equal. What can differ is the order of the constant pool, debug data and parameter names. Bazel compiles with `-parameters`, which Tandoor does not, so a program that reads parameter names by reflection can behave differently.

The differences:

- **`copybara_main`:** two classes lack bridge methods that they inherit from their superclass. Five have another flag in the metadata of a nested class from another module, and one creates a lambda with another factory method.
- **`kotlin`:** its two Kotlin classes and the module metadata come from another Kotlin compiler version. The port also lists `kotlin-stdlib`, which Bazel’s toolchain supplies.
- **`android/bundle`:** a library in it needs Java 17, so the import asks for `--java 17` where the original writes Java 11 class files.

All external libraries that the originals pin had the same version and checksum. [Full reports](../engine/benchmarks/starlark/parity.json).

We ran 12 Copybara test targets without `data` in Bazel and tried to import each one. Seven ran in Tandoor and matched Bazel’s passing test counts, 52 in total. The importer refused the other five because they require environment variables. [Counts for each](../engine/benchmarks/starlark/copybara-tests.json).

These results need the right compilers: the JDK that the original uses in `JAVA_HOME`, and its Kotlin version in `--kotlin`. With another version, `javac` and `kotlinc` write different instructions for the same source. No Android app from these repositories converts yet: the Buck2 demo app uses a manifest skeleton, which the importer refuses. A small app with Buck2’s own `android_binary` rule and two libraries did import and build.

Compare your own target with [the same script](../engine/tests/starlark_parity.py), from the root of the original workspace. It is for JVM libraries, and passes your `--query-arg` flags to the original build too.

```sh
TANDOOR_JAVA_HOME=/path/to/original/jdk \
  python3 /path/to/tandoor/engine/tests/starlark_parity.py "$TD" --bazel //greeting:greeting ../greeting-parity
```

## Map the inputs

For a target outside the supported subset, use this table and the [manual example](#build-one-jvm-library) to describe it directly in XDL.

| Original input | Tandoor representation | What to check |
|:--|:--|:--|
| `//greeting:greeting` | `greeting/tandoor.xdl` defining `jvmLibrary {}`, addressed as `:greeting` | A label and a module path can differ. Preserve the Kotlin module name if it affects generated symbols. |
| Selected `srcs` and test sources | `greeting/src/main/kotlin` and `greeting/src/test/kotlin` | Copy just the selected files. A broader directory can silently include another target’s sources. |
| Dependency on another library | `dependencies { implementation [:projects.common] }` for `:common` | Port dependencies first. Use `api` when consumers need the dependency on their compile classpath. |
| External library | A pinned Maven coordinate such as `"junit:junit:4.13.2"` in the appropriate scope | Compare artifact hashes, versions and classpath order. A repository label alone cannot identify the exact bytes. |
| Android app or library | [`androidApplication`](../engine/example/app/tandoor.xdl) or [`androidLibrary`](../engine/example/greeting/tandoor.xdl) | Match SDKs, manifests, resources, assets, variants, native ABIs and packaging rules. |
| Generated code or custom actions | [Supported compiler plugins](../engine/COMPILER_PLUGINS.md) and [engine capabilities](../engine/GAPS.md) | Record producers and inputs. Treat any unrepresented behavior as a blocker. |

Tandoor supports a [shared HTTP cache](../engine/CACHE.md) with its own manifest format. It cannot execute actions on a remote build farm. Keep the existing system for workloads that require remote execution.

## Build one JVM library

This manual example uses the Kotlin code and two JUnit tests from the Android sample. It builds them as a standalone JVM library. For a real port, substitute your selected files and match the original toolchain, dependencies and test runner.

Run from the Tandoor repository root with JDK 17 and the engine path in `TD`. Use the same shell for the following steps.

```sh
pilot=$(mktemp -d)
mkdir -p "$pilot/greeting"
cp -R engine/example/greeting/src "$pilot/greeting/"
cd "$pilot"
```

Define the project and module in that new directory.

```sh
cat > tandoor.xdl <<'XDL'
project {
  name "pilot"
  tools { kotlin "2.3.0" }
}
XDL

cat > greeting/tandoor.xdl <<'XDL'
jvmLibrary {
  java 17
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
XDL
```

Validate the files and resolve dependencies. Run the first test **without `--locked`** so Tandoor can add any missing test libraries to the lockfile.

```sh
"$TD" check &&
  "$TD" lock &&
  "$TD" test :greeting --json
```

Review `tandoor.lock`. With the lock in place, use the following commands for repeatable builds.

```sh
"$TD" build :greeting --locked --json &&
  "$TD" why :greeting --json &&
  "$TD" test :greeting --locked --again --json
```

Expect `.tandoor/main/greeting/greeting.jar` and two passing tests. The sample’s original Kotlin package remains `tandoor.example.greeting`.

## Verify the port

1. **Compare outputs.** Run [`starlark_parity.py`](../engine/tests/starlark_parity.py) for a JVM library. By hand, list both JARs with `jar tf`, compare class names and resources, then inspect public signatures with `javap -public -s`. Compare class bytes where toolchains match. For Android, check the decoded manifest, resources, DEX contents, native libraries and signing status. Document every difference.
2. **Compare tests.** Match individual test names, outcomes and skips, including failures. Investigate an empty suite even if the command succeeds.
3. **Check incremental correctness.** Edit a method and build. Then build a fresh copy of the project without `.tandoor/`, as below, and compare the two JARs. Undo the edit and repeat.
4. **Measure separately.** Use the same machine, sources and edit for both tools. Warm each once, alternate order for at least three rounds and report medians for unchanged, edit and undo. Report cold builds separately.
5. **Decide per target.** Keep the original job until the outputs, tests and required integrations agree. For a port you adopt, commit the XDL files and lockfile, leave `.tandoor/` out of Git and use [locked CI builds](../engine/CI.md). To abandon the experiment, keep the original job and discard the disposable copy.

```sh
"$TD" build :greeting --locked &&
  fresh=$(mktemp -d) &&
  rsync -a --exclude .tandoor ./ "$fresh/" &&
  (cd "$fresh" && "$TD" build :greeting --locked) &&
  cmp .tandoor/main/greeting/greeting.jar "$fresh/.tandoor/main/greeting/greeting.jar"
```

[Explain a build](../engine/WHY.md) · [Four-tool comparison harness](../engine/tests/kotlinconf_jvm.py) · [Five-module Kotlin Multiplatform port](../engine/KOTLINCONF.md#build-the-application-with-tandoor)
