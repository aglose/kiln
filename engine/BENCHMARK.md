# Benchmark your Android app

From a trusted Android Git project with a working Gradle wrapper, run the installed engine.

```sh
tandoor benchmark
```

From a Tandoor source checkout, use `./tandoor benchmark -p ../my-app`. This builds the release engine with Cargo. Pass `--engine /path/to/tandoor` to reuse an existing engine. Both entry points need Python 3.9+, Git, the project's JDK (17 or newer), and the Android SDK with Build Tools. Use the same JDK, SDK, and dependency access you use for Gradle. The importer targets Kotlin 2.3+. Allow space for three temporary checkouts, their build outputs, and dependencies.

The command prints a private results directory under `~/tandoor-results`. Open `index.html` locally. Reload while it runs to see completed pairs. The page works offline and links to `results.json`. Nothing is submitted to Tandoor. Your own Gradle scripts and plugins run normally, including any configured network access, remote caches and build scans. Only benchmark code you trust. Disposable copies do not sandbox build scripts.

## Choose a workload

```sh
tandoor benchmark --quick --rounds 1
tandoor benchmark --module :mobile --variant demoDebug --rounds 5 --out ../demo-results
tandoor benchmark --project-gradle-only
```

- The benchmark uses committed HEAD, including the wrapper, plus local `local.properties`. Uncommitted edits and other untracked files stay behind. Submodules and external symlinks are unsupported. Existing imports must match the selected variant. A failed import or an unresolved compatibility gap stops the comparison.
- Tandoor selects the imported default variant and prefers `:app` or a sole application. Use `--module` for ambiguous choices and `--variant` for flavors. Each invocation measures one application and variant. Start with an unminified debug variant. Minification may remove the edit marker. Split APKs are unsupported.
- The default runs three rounds of clean APK, unchanged rebuild, Kotlin body edit, function addition, undo, unit tests, lint, and bundle. Quick mode omits tests, lint and bundle. A single round is a smoke test. Run three or more on an idle host for a comparison. Instrumentation, device setup, and publishing are outside this benchmark.
- The three copies use project Gradle, Tandoor, and Gradle with parallel execution and configuration caching. The tuned arm enables the build cache for warm jobs. Use `--project-gradle-only` to omit it. Repeat `--gradle-arg=FLAG` to add flags to timed Gradle tasks. Avoid changing which outputs they produce.
- Each round rotates the starting tool. Wall time covers the command, excluding cloning, import, cleanup, and output inspection. Clean jobs run Gradle clean or use fresh Tandoor outputs and disable build caches. Gradle can reuse its daemon. The Tandoor clean build uses a separate process. Dependency downloads can affect early rounds.
- Edits modify a synthetic Kotlin class in the application's main source set. The sequence warms with a seed, changes its method body, adds a method and removes the file. It measures this specific app-level edit, not downstream changes to a shared library.

## Read the result

The percentage is `100 × (1 − median Tandoor seconds / fastest complete Gradle median seconds)`. Negative values mean Tandoor took longer. The dashed bar marks a 75% reduction. Expand each row for individual rounds, hashes, sizes, host CPU busy percentage and change in host free memory on macOS or available memory on Linux. Negative memory changes mean more memory became available. These host measurements include unrelated activity and cannot show process peak RSS.

The benchmark checks APK identity and version, manifest and DEX presence, and edit markers. Tandoor incremental edits must match an independent cache-disabled clean APK byte for byte. Undo and unchanged builds must restore the initial APK. Bundles get structural checks only. Tests compare class, name, and outcome. Lint compares issue ID, severity, filename and line. A timing win does not establish runtime equivalence or guarantee that a production job can migrate.

Exit zero means the requested checks completed. A nonzero exit preserves partial results and identifies blocked jobs. Failed comparisons are excluded from speed totals. When tuned Gradle alone fails, the report identifies the fallback to project Gradle. Keep using Gradle for any unverified task. Review the report before sharing it because it can identify the project, revision, package and test classes.
