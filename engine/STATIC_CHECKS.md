# Run format and static checks

There are two ways. Kiln runs plain ktlint and detekt by itself. Everything else, such as Spotless, detekt with types and tasks of the project's own, runs in a Gradle job beside it.

## ktlint and detekt without Gradle

Give a module the tools in its `kiln.xdl`, or let `kiln import` do it:

```
ktlint { version "1.7.1" }
detekt { version "1.23.8", config ["config/detekt.yml"], baseline "detekt-baseline.xml", buildUponDefaultConfig true }
```

Run `kiln lock` once and commit `kiln.lock`. Then:

```sh
kiln check-style --locked           # fails on every finding; add --json for a machine
kiln check-style :app --fix         # ktlint corrects first, then both check
kiln format                         # only ktlint
```

`--offline` works once the machine has the files. In CI, keep Kiln's store and `.kiln/check-style` between runs, and modules without changes are not checked again.

Before you drop the Gradle job, run both on the same commit and compare the findings, then try a deliberate violation. If `kiln import` says "keep Gradle's ktlint" or "keep Gradle's detekt", it found something Kiln does not do: use the job below for it. [DESIGN.md](DESIGN.md#ktlint-and-detekt) has the details.

## Everything else, beside Kiln

Keep a separate required CI job for the project's Spotless, detekt and ktlint checks. It uses the app's Gradle wrapper, plugin versions, baselines, custom rule sets and source sets. It can run alongside the engine build, including when Kiln has no compilation work. Keep Gradle files and any prerequisite code generation available to that job.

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

Tool configuration still determines which findings fail the build. Check for `ignoreFailures`, excludes and baselines. Try a deliberate violation in a temporary checkout and confirm the job fails. This job does not change Kiln's import diagnostics or grant permission to accept gaps.
