# Run format and static checks

Tandoor runs ktlint and detekt by itself. detekt can resolve types against the class path that the module compiles with. Keep a Gradle job for Spotless, custom tasks and checks whose inputs Tandoor cannot reproduce.

## ktlint and detekt without Gradle

Give a module the tools in its `tandoor.xdl`, or let `tandoor import` do it:

```
ktlint { version "1.7.1" }
detekt { version "1.23.8", config ["config/detekt.yml"], baseline "detekt-baseline.xml", buildUponDefaultConfig true }
```

Run `tandoor lock` once and commit `tandoor.lock`. Then:

```sh
tandoor check-style --locked           # fails on every finding; add --json for a machine
tandoor check-style :app --fix         # correct first, then check
tandoor format                         # only the tools that correct
```

ktlint always corrects with `--fix` and `format`. detekt does so in modules with `autoCorrect true`, which hands it `--auto-correct`; most rules that can correct come from the `detekt-formatting` plugin. A plain `check-style` never changes a file. After a correction Tandoor checks the new sources, and only a check without findings is remembered.

`--offline` works once the machine has the files. In CI, keep Tandoor's store and `.tandoor/check-style` between runs, and modules without changes are not checked again.

Before you drop the Gradle job, run both on the same commit and compare the findings, then try a deliberate violation. If `tandoor import` says "keep Gradle's ktlint" or "keep Gradle's detekt", it found something Tandoor does not do: use the job below for it. [DESIGN.md](DESIGN.md#ktlint-and-detekt) has the details.

## Opt in to detekt type resolution

Plain detekt runs without types. Rules such as `ForbiddenMethodCall` need them:

```
detekt { version "1.23.8", config ["config/detekt.yml"], typeResolution true }
```

detekt then gets the class path of the module's main sources in the current variant: the locked JARs, the `classes.jar` of each AAR, the classes of the modules it uses, its own classes including generated ones such as BuildConfig, and `android.jar`. `--variant NAME` selects another variant. In `Detekt { ... }` of the project's `defaults` the field counts for all modules with a `detekt` block.

- Run `tandoor lock` after turning it on, and commit the result if it changed.
- Tandoor compiles what is not up to date first. If that fails, the check of the modules that need it fails, too.
- The first run may need the network for tools that make the classes. After that, `--locked --offline` works.
- A missing or damaged library fails the check. A module is checked again when a class or library on its path changes.

detekt can miss findings where it does not resolve a type, and still exit successfully. Two cases to know:

- detekt 1.23.8 contains Kotlin 2.0. In libraries and modules compiled by a newer Kotlin it sees classes and their members, but not top-level functions and properties. For the standard library, add an older one as shown below. For your own modules, expect to miss findings that depend on those.
- Libraries that only tests use are not on this path. If `sources` includes tests, add those libraries by hand.

`classpath` adds versioned JVM libraries with their dependencies. They come before the module's own path. Without `typeResolution` they are the whole path, and nothing is compiled.

```
detekt {
  version "1.23.8"
  typeResolution true
  classpath ["org.jetbrains.kotlin:kotlin-stdlib:2.0.21"]
}
```

Tandoor resolves this list apart from the app, detekt and its plugins, and records it with checksums in `tandoor.lock`.

`tandoor import` turns on neither `typeResolution` nor `autoCorrect`, and does not compare a typed class path with Gradle's. Before you drop a typed Gradle task such as `detektMain`, enable a rule that needs types, call a forbidden method on a value whose type comes from a dependency, and compare the file, line, rule and message. [The fixture](tests/detekt_types.py) does this for an AAR, another module, `android.jar` and a generated class.

## Everything else, beside Tandoor

Keep a separate required CI job for the project's Spotless, detekt and ktlint checks. It uses the app's Gradle wrapper, plugin versions, baselines, custom rule sets and source sets. It can run alongside the engine build, including when Tandoor has no compilation work. Keep Gradle files and any prerequisite code generation available to that job.

1. Run the project's existing quality command with `--console=plain`. Look for `> Task` lines with fully qualified paths. Choose checks that process real sources in each required module. A root aggregate alone can succeed when a child check disappears.
2. Copy [static_checks.py](tests/static_checks.py) into the app repository as `ci/static_checks.py`. It uses Python 3 and the project's executable `./gradlew`. Run it from the wrapper directory.
3. Add the job below to the app's workflow. Use the same JDK, SDK, environment and Gradle properties as the existing quality job. Replace the sample task names with those you just verified. Remove both the selector and its required paths for tools the project does not use.

```yaml
jobs:
  static-checks:
    runs-on: ubuntu-24.04
    permissions: { contents: read }
    steps:
      - uses: actions/checkout@v6
      - uses: actions/setup-java@v5
        with: { distribution: temurin, java-version: 21 }
      - name: Verify formatting and static analysis
        run: |
          python3 ci/static_checks.py \
            :app:spotlessTextCheck :app:detekt :app:ktlintMainSourceSetCheck \
            -- spotlessCheck detekt ktlintCheck
```

Before `--`, list the exact tasks you require. After it, pass the project's usual check selectors and options. For example, a project with a custom `detektFull` selector should keep it and require the concrete tasks it runs. Omit `--` and everything after it to run just the required paths. Use verification tasks. Leave formatting, baseline updates and automatic fixes out of this job.

The helper adds `--console=plain --continue`, streams Gradle output and propagates failures. It also fails on a missing task, `SKIPPED`, `NO-SOURCE` or an unrecognized outcome for a required path. If the same path appears more than once, every reported outcome must pass. It accepts executed, `UP-TO-DATE` and `FROM-CACHE` tasks. Keep Gradle lifecycle logging enabled. A quiet or rewritten log can hide required tasks and fail the job.

Tool configuration still determines which findings fail the build. Check for `ignoreFailures`, excludes and baselines. Try a deliberate violation in a temporary checkout and confirm the job fails. This job does not change Tandoor's import diagnostics or grant permission to accept gaps.
