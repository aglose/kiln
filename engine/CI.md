# Build and test with the Tandoor engine on CI

Start with a project that already builds locally with the engine. For the Gradle companion and configuration cache, use the [Gradle CI recipe](../.claude/skills/tandoor-ci/SKILL.md).

## A required build job

1. Install the [engine binary](BINARIES.md) from a trusted commit, or build it with `cargo build --release --locked --manifest-path engine/Cargo.toml -p tandoor` in this repository. Put the directory containing the executable on `PATH`.
2. Pin the JDK and Android SDK packages used by the project. Set `JAVA_HOME` and `ANDROID_HOME`. The example uses JDK 17, platform 36 and build tools 36.0.0.
3. For a Gradle migration, run `tandoor import --variant debug` on a working checkout first. Resolve reported differences. Review the generated files and commit `tandoor.xdl` files and `tandoor.lock`. Keep the Gradle inputs available for comparison. A project written directly in XDL can start with `tandoor lock`.
4. In the project root, run each required check even if compilation had no work. Keep signing credentials and publishing in separate protected jobs.

```sh
set -eu
export CI=true
export TANDOOR_STRICT_IMPORT=1
tandoor check
tandoor build --variant debug --locked
tandoor test --variant debug --locked
tandoor lint --variant debug --locked
```

Replace `debug` with the variant used at import. `--locked` prevents automatic lock updates. Strict import mode rejects stale or unverifiable imports, previously accepted gaps and a different variant. It treats a lock with neither an import record nor gaps as handwritten. Keep import records under review. It cannot discover every input a Gradle script may read. Keep a Gradle comparison job for changes to build logic, plugins or environment.

With `CI` set to a nonempty value, separate build and test commands start fresh processes. When both can use the same environment, replace just those two lines with

```sh
tandoor build-test :app --variant debug --locked --again --once --json > host.json
```

This builds the named module, then runs **all** host tests, including tests in other modules. `--again` reruns previously passing tests. Both phases require the committed lock and share the project lock until teardown. Tandoor reloads the project for testing and reuses compatible compilers within this invocation only. It never starts or contacts a build server, even without `--once`. Keep separate commands if credentials, environment variables or other steps must change between phases.

With `--json`, build progress goes to stderr. Stdout contains the usual test report (including test-only timing), or a single error object if the build failed before tests began. Check the exit status before consuming artifacts. The [comparison fixture](tests/build_test.py) checks clean output parity, failures and worker shutdown.

In the comparison job, run `tandoor check --gradle --variant debug --json` on a trusted checkout. It executes the project’s Gradle scripts and checks the current XDL and existing lock against the selected model. Class path order differences also fail this check. Use `tandoor check --model .tandoor/gradle.json --variant debug` to reuse an import snapshot while its tracked Gradle inputs match. A saved model cannot detect untracked environment changes. Neither command updates XDL, the lock, the saved model or the import approval. Keep clean artifact comparisons as a separate test. If only Tandoor builds the application, name the modules that left Gradle with [`--tandoor-only`](DESIGN.md#when-the-application-leaves-gradle); all others must still match.

If a Gradle script reads other tracked project files, list them in `gradle/tandoor-inputs.txt` before importing. Use one root-relative file per line, for example `app/version/version.properties`. Blank lines and lines starting with `#` are ignored. The comparison digest includes the list and file contents. A missing file, a path outside the checkout, a directory or `local.properties` fails the check. Keep secrets out of this list. Tandoor cannot discover arbitrary script reads or service calls.

The [compiler plugin fixture](tests/compiler_plugins.py) compares AllOpen and NoArg against Gradle. For [custom compiler plugins](COMPILER_PLUGINS.md), strict import checks the ordered options and locked JAR bytes again after relocking. For [Maven publication](PUBLISHING.md), CI compares local output with authenticated uploads to a loopback server. Keep actual publication credentials in a separate trusted job.

For instrumentation, lock the test dependencies locally first by running `tandoor device-test :app --assemble-only`. Commit the updated lock. Follow the [headless emulator job](../.github/workflows/engine-device.yml) (which runs `device.py --suite all` on Android 14 and 16 to cover both core and extended helper/library/standalone suites) for Android setup, then run `tandoor device-test :app --device emulator-5554 --locked`. For test helpers, declare local APKs (`androidTestUtil(files(...))`), Maven APK coordinates, or project applications (`androidTestUtil(project(":helper"))`) before import, or repeat `--helper-apk fixtures/helper.apk` on the command line. For application tests with the pinned AndroidX pairs in [the orchestrator guide](ORCHESTRATOR.md), import [AndroidX Test Orchestrator](ORCHESTRATOR.md) from Gradle or pass `--orchestrator` at assembly and execution. Library `src/androidTest` and standalone `com.android.test` modules are also supported. The [device test guide](DESIGN.md) explains install order, package conflicts and cleanup. Use a fresh emulator because helpers remain installed. Preserve the exit status when collecting JUnit XML. The repository's own fixture deliberately runs a failing test to check error reporting. Run `tandoor check-style --locked` for projects with `ktlint` or `detekt` blocks, and keep [Gradle static checks](STATIC_CHECKS.md) for Spotless or custom Gradle checks.

To assemble several locked test targets without starting a device, use `tandoor device-test :app :library --variant debug --assemble-only --locked --json`. Independent steps run side by side under the usual thread and memory limits. The APKs share a compiler JVM and build common dependencies once when their settings agree. With two or more modules, success returns an array of the usual reports in argument order. A failure stops the batch and returns one error object. Check the exit status before using any files. A single module still returns one object.

For projects with `lint.checkDependencies`, collect the app report alongside any isolated module reports produced for libraries with separate baselines, `lint.xml`, custom rule JARs, or differing policies/formats. [The comparison fixture](tests/lint_compare.py) runs Gradle lint and SDK lint on an app, a dynamic feature, compatible libraries and an isolated library. Run `python3 engine/tests/lint_compare.py /path/to/gradle-9.9.4` with JDK 21, Android platform 36 and the SDK command-line tools installed. It compares detector, severity, file and line. Gradle build-script diagnostics are logged separately.

The [signing fixture](tests/legacy_signing.py) verifies v1 and v2 on API 21 and 23 APKs, v2 on API 24 and the signatures of both the test and target APKs. It verifies a JCEKS-signed app bundle with `jarsigner` and checks that incorrect passwords leave the previous APK and bundle intact. The [device job](../.github/workflows/engine-device.yml) checks that Android 16 compiled a release fixture using the supplied dex metadata. No signing keys or APKs are uploaded by these checks.

The [unsigned fixture](tests/unsigned.py) builds a bundle and APKs with `--unsigned` in an environment without a key and compares every compressed entry with a signed build. It signs the bundle with `jarsigner`, passes it to bundletool, and checks that a missing key is an error without the option, also in a warm server. Suite `unsigned` of the [migration gate](../.github/workflows/engine-homesafe.yml) does the same with HomeSafe's optimized release bundle. In the [first complete run](https://github.com/aglose/tandoor/actions/runs/52836682129), all 873 entries had the same compressed bytes, bundletool validated the bundle signed with `jarsigner`, and the release qualification matched it with the bundle that Tandoor signed.

## Launch an imported JVM helper

An Android-only import keeps ordinary JVM modules. For a standalone Gradle
`application` whose runtime dependencies are external JARs, import with the
current engine and commit the updated lock. Run the helper with its main
class and the ordered paths returned by the build. For example, in Python
from the project root, replace `:helper` and `sample.MainKt` with the module
and main class used by your job.

```python
import json, os, subprocess

result = json.loads(subprocess.check_output(
    ["tandoor", "build", ":helper", "--runtime-classpath", "--locked", "--json"],
    env=dict(os.environ, TANDOOR_STRICT_IMPORT="1")))
subprocess.run([os.path.join(os.environ["JAVA_HOME"], "bin", "java"),
                "-cp", os.pathsep.join(result["runtimeClasspath"]), "sample.MainKt"],
               check=True)
```

`runtimeClasspath` starts with the built JAR, followed by the runtime JARs
in Gradle order. These absolute paths are local to the runner. Reimport
after relocking.

A project written in XDL, whose lock has no import record, needs no
comparison. The order is then the one in `tandoor.lock`, and `--locked`
refuses a lock that does not fit the build files. Any import record, recorded
gap or application record left in the lock keeps the rule for imports.

In both cases keep Gradle for project or local file runtime dependencies
and check any custom `run` task behavior, JVM arguments and environment
separately. The [mixed Android and JVM fixture](tests/android_only.py)
compares the ordered dependency hashes against Gradle’s `run` task, launches
the helper and checks an offline resource edit against a clean JAR.

## Compare AndroidX profile merges

Use a fresh headless emulator and a self-instrumenting generator. Set
`PRIVATE_RESULTS` to an existing private scratch directory. The destination
under it must be new.

```sh
tandoor device-test :baselineprofile --device emulator-5554 --locked \
  --only 'example.baselineprofile.BaselineProfileGenerator#generate' \
  --profile-output "$PRIVATE_RESULTS/capture" --keep-profile-inputs --json
```

By default `--profile-output` writes `baseline-prof.txt` and, when generated,
`startup-prof.txt`. Adding `--keep-profile-inputs` preserves the original dated
files in `capture/inputs/` with their exact names and bytes. Stable aliases are
excluded. The JSON `profiles` array still describes only merged files by path
and rule count. A rejected capture leaves the destination absent and an
existing destination is never overwritten.

Give only those dated files to the pinned AndroidX Gradle plugin's merge
task in a separate output directory. Compare the merged filenames and bytes.
Using one capture isolates merge behavior from variation between device runs.
It does not establish that two builds exercise identical code paths.
Raw files identify tests, app classes and methods. Keep them out of logs,
shared caches and uploaded artifacts, and discard the private scratch
directory after comparison.

## Select device tests with Axiomatic 0.17.0

For `axiom snapshot` and `axiom select` with `--repo . --target android` and no manifest, assemble all relevant modules in a clean checkout with the same output layout on both jobs.

```sh
export TANDOOR_OUT="$PWD/build/native-device"
tandoor device-test :app --assemble-only --locked
```

Axiom scans compiled classes under `build/`. The default `.tandoor/debug/` layout can leave Axiom with zero classes and an empty selection even after a method changes. Keep unrelated builds out of the checkout and point any APK and test discovery scripts at the new output directory. Run the full suite if the expected classes are missing.

The [device selection fixture](tests/axiom_device.py) records two pure Java tests on the host using the classes from APK assembly. It checks that an unchanged tree selects neither test and that editing one application method selects only its caller after both incremental and clean builds. It does not exercise Android runtime behavior.

## Faster CI, one job at a time

Two actions and a reusable workflow of this repository spare a job what another one has done: compiling the engine, compiling the app, and building the release after the tests. They come from the CI of HomeSafe, an app with 21 modules, and hold nothing of that app. Use one after another, and measure a few real runs before and after each. What they save depends on the project: see [the measurements](#what-was-measured).

| Step | What to do | Go on when |
|---|---|---|
| 1 | One job gets the engine from [`actions/engine`](#the-engine) | It builds the same as before |
| 2 | Shadow: [the workflow that fills the cache](#compiled-outputs) runs, and no other job reads it | It has passed every night for two weeks |
| 3 | One check that no release depends on restores with `shadow: true`, which only fetches the outputs | The log shows an entry, and fetching it takes less time than it can save |
| 4 | The same check without `shadow`. Then the next ones, one per pull request | The check is faster, and still fails for a change that breaks it |
| 5 | [The release in two jobs](#a-release-in-two-jobs), at first beside the one you have and without an upload | Both bundles have the same contents |

Every line `uses: aglose/tandoor/actions/NAME@TANDOOR_COMMIT` below needs a full commit of this repository, because a tag can move. That commit is the version of the action. The engine has a pin of its own.

### The engine

[`actions/engine`](../actions/engine/action.yml) downloads the [published binary](BINARIES.md#producing-a-build) of one commit and checks its SHA-256 and GitHub's build attestation, in every job again. It needs no checkout of Tandoor and never asks GitHub's anonymous API, whose limit hosted runners share. Downloads and the attestation are tried three times.

```yaml
- uses: actions/setup-java@v6
  with: { distribution: temurin, java-version: 21 }
- uses: aglose/tandoor/actions/engine@TANDOOR_COMMIT
  with:
    pin-file: tandoor.pin          # one line, COMMIT:SHA256
    sdk-packages: |                # optional
      platforms;android-36
      build-tools;36.0.0
```

The packages of `sdk-packages` come while the engine is fetched and its attestation is checked. On Linux x64 [a script](sdk_packages.py) installs them instead of `sdkmanager`: it gets the parts of an archive over four connections, unpacks files as their bytes arrive, and puts the package in its place only after size and checksum of the whole archive are those of Google's list. Files, links and permissions are the same as from `sdkmanager`. What the script does not know, such as emulators or a license that nobody accepted on this machine, it leaves to `sdkmanager`. A package that the runner image already has costs 0.1 s. Run `setup-java` before this action: meanwhile the script also reads the JDK into memory, where the build then finds it.

`ndk-later: true` does not wait for the NDK, usually the largest package. The build starts and waits for the NDK where it needs it: with C or C++ code at once, otherwise only to strip the libraries of an APK or bundle at the end. If the NDK does not come, the build fails. Set it only if nothing else in the job uses the NDK. With an engine that does not know this, the step waits as before.

Most of the step's 3 to 5 s is waiting for the attestation. To use that time, give `step: start` first and `step: finish` right before the build, with what else the job has to fetch between them:

```yaml
- uses: actions/setup-java@v6
  with: { distribution: temurin, java-version: 21 }
- uses: aglose/tandoor/actions/engine@TANDOOR_COMMIT
  with: { step: start, pin-file: tandoor.pin, sdk-packages: "platforms;android-36" }
- uses: actions/cache/restore@v5     # and other steps that only fetch
  with: { path: ~/.cache/tandoor, key: "..." }
- uses: aglose/tandoor/actions/engine@TANDOOR_COMMIT
  with: { step: finish }
```

`finish` fails if a check failed, and only then is the program on `PATH`. Run no code of the project between the two, and put `compiled-outputs` after `finish`, since it needs the program.

One pin file for all workflows matters: outputs of another engine are never found. `source: true` compiles the commit if the pin has no SHA-256 or the machine is not Linux x64, and keeps the program in the cache. Use it to try a commit that is not published yet. Never set it in a release job. If a published binary fails its checks, the job stops, whatever `source` says.

### Compiled outputs

[`actions/compiled-outputs`](../actions/compiled-outputs/action.yml) carries the [action cache](CACHE.md) from the default branch to the checks of pull requests, which then compile only what they change. Copy [`example.yml`](../actions/compiled-outputs/example.yml) into your workflows. It is the only place that saves:

- A push builds the app with an empty store, compares every result with the entry before, and saves its own. So nothing passes from entry to entry.
- Every night it also builds from the entry before, unchanged and with an edit in the file that you name as `edit`. Each APK must be the one of a clean build. Name a file in a module that many others need.
- If anything fails, the job `tidy` deletes all entries. The log names the files that differ. A failed build or download has the same effect, which costs time and nothing else.
- A pull request that changes this workflow or `tandoor.pin` checks and measures the same, and saves nothing. So the one that adds the workflow already shows what it can save.

A check then needs one step after the engine and the JDK, and before the build:

```yaml
- uses: aglose/tandoor/actions/compiled-outputs@TANDOOR_COMMIT
  with: { mode: restore, family: debug }        # shadow: true at first
```

A family is one set of compiler options, such as a variant. Builds of another variant find nothing. `also` lists what else the checks compile, such as host tests with `prepare-axiom` or device tests with `device-test --assemble-only`. `prepare` is a script for files that are not in Git.

What holds, whatever a workflow says:

| Rule | Why |
|---|---|
| Only the default branch saves, on `push`, `schedule` and `workflow_dispatch`, and only the commit of the run | `pull_request_target` and `workflow_run` run there too, but can have the code of a stranger |
| Only `pull_request` and `merge_group` restore. On any other event the step does nothing | A release can be a push, a tag, a dispatch or a schedule. **Release jobs must not restore**, on a pull request either |
| The name of an entry has the checksums of the engine and the JDK | Others could not be used |
| More than `max-mb`, 2,000 before compression, fails | GitHub keeps 10 GB per repository, and an entry that grows pushes others out |

One file may differ between clean builds: `r8/resources.txt` in the result of `shrink`. It is R8's log of why it kept each resource, and its threads decide which of several references it names. Nothing reads it. The check ignores its content and still requires that it exists. Making it stable would mean that Tandoor rewrites a log of R8.

What remains: whoever can run code in a job of the default branch can write its cache directly. The next run on the default branch finds a result that was changed, unless its key is one that no clean build has. A release is not affected, because it compiles everything. Files of submodules and Git LFS are not in the clones that are compared, so fetch them in `prepare`.

### A release in two jobs

The reusable workflow [`release-app.yml`](../.github/workflows/release-app.yml) builds the bundle beside the tests and signs it after them. Call it twice, because only your workflow knows the tests that signing has to wait for. It uses no cache, neither `compiled-outputs` nor `saved-apk`.

```yaml
name: Release
on:
  push: { branches: [main] }
permissions: { contents: read }
concurrency: { group: release, cancel-in-progress: false }
jobs:
  test:                                   # your own tests, in as many jobs as you like
    runs-on: ubuntu-24.04
    steps: [{ run: ./test.sh }]

  bundle:
    uses: aglose/tandoor/.github/workflows/release-app.yml@TANDOOR_COMMIT
    with:
      mode: build
      tandoor-commit: TANDOOR_COMMIT      # the same one again
      module: ':app'
      sdk-packages: "platforms;android-36\nbuild-tools;36.0.0"

  sign:
    needs: [bundle, test]                 # list every test
    uses: aglose/tandoor/.github/workflows/release-app.yml@TANDOOR_COMMIT
    with:
      mode: sign
      tandoor-commit: TANDOOR_COMMIT
      environment: play                   # holds the four UPLOAD_ secrets, and allows only main
      artifact-id: ${{ needs.bundle.outputs.artifact-id }}
      sha256: ${{ needs.bundle.outputs.sha256 }}
      mapping-sha256: ${{ needs.bundle.outputs.mapping-sha256 }}
      certificate-sha256: UPLOAD_CERTIFICATE_SHA256
    secrets: inherit
```

- `build` checks out the commit of the run and starts with an empty store and the action cache off. It gets no upload key: it names none of the four secrets. It stops if a variable that the build file takes its key from is set, or if there are outputs of an earlier build. It hands over the unsigned bundle and R8's mapping, for one day, with their SHA-256 as outputs.
- `sign` is a new machine without the code of the app. It compares the digests, signs with `jarsigner`, and checks that the signature is that of the upload certificate and that nothing else changed. Its artifact has `release.aab` and `mapping.txt`, for your own upload job. If only this job fails, rerun it alone within the day.
- `prepare` is a script for what Git does not have. It alone gets the secret `BUILD_SECRET`, for example the text of `google-services.json`, and it can set variables such as the version in `$GITHUB_ENV`.

An engine with `tandoor build --unsigned` needs no key. For an older one the build makes a key for itself, passes it to the variables that the build file names, and removes the signature again. The entries of the bundle are the same either way. Leave `TANDOOR_THREADS` and `TANDOOR_HEAP` unset once your engine chooses them from the machine. On older ones, 4 and `6g` suited runners with four processors and 16 GB in HomeSafe's builds.

**Whose file gets the key.** A workflow of another repository is given your upload key, so read it at the commit that you pin. GitHub also passes `secrets: inherit` only within one organization or enterprise. In both cases copy the file into your own `.github/workflows` and call it as `./.github/workflows/release-app.yml`. It works there unchanged, because it takes its scripts from `tandoor-commit`. That copy is the safer choice for any app that is not in the same organization.

The workflow checks how the bundle was made and signed. It does not know what your app must contain, so keep your own checks of the version, the manifest and the services before you upload.

### What was measured

These are the numbers of three apps, not a promise for yours. Each is one run on a hosted `ubuntu-24.04` runner. Run the check on your own app in shadow mode first, and leave the action out if the time after an edit does not fall by more than the fetch costs.

KotlinConf and the example of this repository, in [one run of the workflow for these actions](https://github.com/aglose/tandoor/actions/runs/52834684126), with 4 threads, a heap of 6 GB and downloads included:

| Build, seconds | Clean | Nothing changed, from outputs | After an edit, clean | After the same edit, from outputs | Outputs |
|---|---:|---:|---:|---:|---:|
| KotlinConf debug, 5 modules, edit in `:core` | 71 | 42 | 70 | 60 | 23 MB |
| KotlinConf release with R8, edit in `:core` | 160 | 2 | 156 | 143 | 147 MB |
| Example release with R8, 2 modules, edit in `:greeting` | 40 | 1 | 39 | 39 | 37 MB |

Every APK from saved outputs was the same as the clean one. The sizes are before compression. In the cache they were about 5, 15 and 4 MB, and fetching the two of KotlinConf on another machine took 3 and 5 s.

HomeSafe has 21 modules. It ran its own version of this check, which these actions are made from:

| Build, seconds | Clean | Nothing changed, from outputs | After an edit, clean | After the same edit, from outputs | Outputs |
|---|---:|---:|---:|---:|---:|
| HomeSafe debug | 128 | 29 | 126 | 80 | 69 MB |
| HomeSafe optimized build with R8 | 319 | 3 | 318 | 264 | 54 MB |

A pull request usually has an edit, so the last two columns of seconds are the ones to compare. After an edit KotlinConf gained 10 s in debug and 13 s in release, and the example nothing. HomeSafe gained 46 and 54 s. Two things limit the gain:

- **Debug:** the DEX files of libraries are not in the action cache, so each new machine makes them again. In KotlinConf these were the slowest steps of the 42 s that remain with nothing changed.
- **Release:** R8 runs again after any edit of the code. Only the compilation of modules that the edit does not reach is saved.

So the gain grows with the time that your own modules take to compile, and it is small for an app with few modules or an edit in a module that all others use.

The published engine starts in under 10 s in HomeSafe's jobs, where compiling it took 126 to 183 s. The release in two jobs was not timed against one job. Expect it to save about the shorter of the tests and the build, if you ran them one after the other before.

## Reuse across machines

Set `TANDOOR_STORE` to a dedicated absolute path on the runner. The [Linux binary job](../.github/workflows/engine-binaries.yml) saves the public example's store only after a successful weekly or manual build of `main`. Exact cache hits must build offline. On a partial hit for the same platform, architecture and JDK, the job discards derived outputs and verifies the SHA-256 of each download against its directory name. The locked build selects files by checksum and downloads missing dependencies. A cold run downloads all required files. If an exact entry is incomplete, remove it or bump the key prefix and repopulate it from a trusted run.

- Separate stores by platform, architecture, JDK, toolchain and lockfile. Preserve the same SDK and CLI inputs for reproducible results.
- Only share stores produced by trusted jobs. A store can contain executable code, proprietary dependencies or derived files. Use an isolated private cache when these cannot be read by everyone with access to the workflow. Do not share credentials, signing keys, Gradle state, the entire home directory or project-local `.tandoor` outputs.
- The nightly [scale workflow](../.github/workflows/engine-scale.yml) checks a cold build independently. It transfers an allowlist of files from the same workflow run, verifies the archive digest, then regenerates sources in a new workspace. It compares unsigned APKs to avoid depending on machine-specific signing keys.

The store also holds the [action cache](CACHE.md), which can be [carried between jobs by itself](CACHE.md#share-it-between-ci-jobs-without-a-server). Set `TANDOOR_CACHE_MAX_BYTES` so that a saved store does not grow with every run. Jobs can share single steps through `TANDOOR_REMOTE_CACHE_URL` instead of a whole store. Set `TANDOOR_REMOTE_CACHE_WRITE=1` only in trusted jobs, never for pull requests from forks.

## Reuse a finished APK

A check that needs an APK but does not judge how it is built, such as a cold launch comparison, can take one that `main` already built from the same inputs. `tandoor key` prints a hash of everything the APK or bundle is made from. It builds nothing and needs no outputs: on [HomeSafe](https://github.com/codeAbode87/HomeSafe), with 21 modules, a hosted runner needs 0.07 s. The first one of a job took 3.5 and 5.4 s in two measurements, because the JDK and the SDK are not in memory yet.

```sh
tandoor key :app --variant release                  # the files that are here
tandoor key :app --variant release --commit HEAD^1  # a commit, as a new checkout would have it
tandoor key :app --variant release --json           # its parts, each with a hash
```

The same key means the same bytes. The key may change for nothing, for example after an edit of a file that a pattern in `generatedAssets` leaves out, but not the other way round.

| In the key | Not in the key |
|---|---|
| Source sets of the application and the modules it depends on for this variant, with resources, assets, manifests, native code, profiles and Room schemas. Every file in them counts | Other modules, other variants, tests, files that nothing names |
| What the build files say about these modules and this variant | Comments and formatting of build files, settings for tests, lint, checks and publishing |
| Values of the properties and variables that the build files name | Other properties and variables |
| Libraries, compilers and plugins, by the checksums in `tandoor.lock` | Libraries that only tests use |
| Keep rules of a variant that R8 shrinks | Keep rules of one that it does not |
| The keystore file and the alias | Passwords |
| The `tandoor` program, the JDK, platform, build tools, NDK and CMake, the operating system and processor, and Java's option variables | Where any of them, or the project, is installed, unless a module has native code: the build ID of a library depends on the folders of its sources |

Hashes of values are never listed one by one, since a short value could be guessed from its hash. `--json` names the values, and has one hash for all of them. No absolute path is in the output.

**There is no key when Tandoor cannot tell.** The command then fails, prints nothing to stdout and says why. Build in that case. This happens for

- `BuildConfig` fields from `git`
- links that lead out of the project, and, with `--commit`, submodules among the inputs
- a missing or outdated `tandoor.lock`, or an import that `TANDOOR_STRICT_IMPORT` rejects
- keep rules that name other files, such as `-include`
- CMake files and makefiles that run programs, download, read the environment or leave their folder in a way that cannot be followed
- a debug signature without a keystore: each new runner would make its own. Check one in and name it with `debugKeystore`
- libraries on their own: only applications have a key

**A build that is not for debugging notes its commit in the APK**, like Android's plugin. So a release has another key for every commit. `--ignore-commit` leaves the commit out. The APK can then name another commit than the one it stands for, which is fine for a measurement and wrong for a release.

The key says nothing about checks. `tandoor build` also runs lint before a release and compares an import with Gradle. Whoever takes a finished APK has skipped both, so keep the jobs that run them. `--commit` uses the SDK, the JDK, the environment and, if the commit has none, the `local.properties` that are here.

### In GitHub Actions

[`actions/saved-apk`](../actions/saved-apk/action.yml) keeps APKs in the cache of GitHub Actions by this key. Run it after Tandoor, the JDK and the SDK are installed. The example compares the start of an application before and after a pull request. `main` builds and saves, and pull requests find the APK of their base there:

```yaml
on:
  pull_request:
  push: { branches: [main] }
permissions: { contents: read }
jobs:
  startup:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v6
        with: { fetch-depth: 2, persist-credentials: false }    # HEAD^1 is what a pull request is compared with
      # ... setup-java, SDK packages, tandoor on PATH ...

      # The change itself, or on main the commit that was pushed
      - id: head
        uses: aglose/tandoor/actions/saved-apk@COMMIT
        with: { mode: restore, module: ':app', variant: benchmark, ignore-commit: true, file: .tandoor/benchmark/app/app-benchmark.apk }
      - if: steps.head.outputs.hit != 'true'
        run: tandoor build :app --variant benchmark --locked --once
      - if: steps.head.outputs.hit != 'true'                    # does nothing in a pull request
        uses: aglose/tandoor/actions/saved-apk@COMMIT
        with: { mode: save, module: ':app', variant: benchmark, ignore-commit: true, file: .tandoor/benchmark/app/app-benchmark.apk, key: "${{ steps.head.outputs.key }}" }

      # What it is compared with
      - id: base
        if: github.event_name == 'pull_request'
        uses: aglose/tandoor/actions/saved-apk@COMMIT
        with: { mode: restore, commit: HEAD^1, module: ':app', variant: benchmark, ignore-commit: true, file: .tandoor/benchmark/app/app-benchmark.apk }
      - if: github.event_name == 'pull_request' && steps.base.outputs.hit != 'true'
        run: |
          git worktree add --detach "$RUNNER_TEMP/base" HEAD^1
          cd "$RUNNER_TEMP/base" && tandoor build :app --variant benchmark --locked --once

      - if: github.event_name == 'pull_request'
        env:
          HEAD_APK: ${{ steps.head.outputs.file || '.tandoor/benchmark/app/app-benchmark.apk' }}
          BASE_APK: ${{ steps.base.outputs.file || format('{0}/base/.tandoor/benchmark/app/app-benchmark.apk', runner.temp) }}
        run: ./scripts/compare-startup.sh "$BASE_APK" "$HEAD_APK"
```

If `steps.base.outputs.key` and `steps.head.outputs.key` are equal and not empty, both APKs are the same and there is nothing to measure.

- **Only the default branch saves**, on `push`, `schedule` and `workflow_dispatch`. The action checks the event twice, in the condition of the step and in its script. `pull_request_target` and `workflow_run` also run on the default branch, but can work with the files of a stranger, so they never save. A dispatched run that has checked out another commit does not save either.
- **Do not use it in a job that signs for users or publishes.** Such a job builds from source. An APK signed with anything but Android's debug key is neither saved nor restored: every pull request can read the cache of the default branch.
- `hit` is `true` only if the file has the SHA-256 that was noted when it was saved. That finds damage. It does not prove who made the file: whoever can run code in a job of the default branch could save another one.
- `reason` says why there is no hit: which parts of the key changed since the newest saved APK, that the entry is gone or damaged, or why there is no key.
- The key contains the `tandoor` program. All jobs need the same binary, as from a [pinned release](BINARIES.md). One that each job compiles for itself may differ.
- Saving needs the key of the restore step and computes it once more. A build that changes its own inputs, such as a new Room schema, is not saved.
- `file` tells ABI splits apart, so use the same text in both modes.

The [key fixture](tests/build_key.py) checks all this with builds: it edits each kind of input and compares key and APK, builds from a copy that has only the files of the key, and with `strace` looks at every path that a build asks for. Where the build looked in vain, it puts a file and expects another key. [Its workflow](../.github/workflows/engine-key.yml) does the same with HomeSafe every night. [The tests of the action](tests/test_saved_apk.py) evaluate its conditions for every event.

## What runs when in this repository

| Change | Runs |
|---|---|
| A pull request or merge that touches the engine | [Engine](../.github/workflows/engine.yml): the Rust and Python tests, then debug, release, incremental and test builds of the example without Gradle. One job. |
| A pull request that touches the Gradle plugin | [Test](../.github/workflows/test.yml) on Gradle 8.6 and 9.9.4. A merge runs all four versions. |
| A pull request or merge that touches `actions/engine`, `actions/compiled-outputs` or `release-app.yml`, and every week | [Engine, CI actions](../.github/workflows/engine-actions.yml): [who may save and restore](tests/test_ci_actions.py), then KotlinConf and the example clean and from outputs, and a release in two jobs. |
| Every night, and a pull request that touches the key or its action | [Engine, key of an APK](../.github/workflows/engine-key.yml): [the key](#reuse-a-finished-apk) against real builds of a sample and of HomeSafe, and a round trip through the action. |
| Every night, if `main` changed since the last night that passed | [Engine, full suite](../.github/workflows/engine-full.yml): comparisons with Gradle, Kotlin Multiplatform, Compose, signing, lint, emulators, 201 modules and DuckDuckGo. |
| Every week | Binaries, Element X, KotlinConf, DuckDuckGo releases, incremental profile and clean rebuild. |

A pull request therefore does not show regressions that only the full suite covers. Before merging a risky change, run the suite that covers it on the branch, and always run it after changing one of its scripts in `engine/tests`:

```sh
gh workflow run engine-full.yml --ref BRANCH -f suite=compose
```

The suites are `integration`, `roadmap`, `compose`, `native`, `example`, `lint`, `device`, `scale`, `duckduckgo` and `all`.

## Reproduce the regression checks

From this repository, with the engine on `PATH` and a JDK and Android SDK installed, run the following. The scale test creates a temporary project for each invocation. Choose an empty transfer directory.

```sh
transfer=$(mktemp -d)
python3 engine/tests/scale.py seed "$transfer"
python3 engine/tests/scale.py verify "$transfer"
```

For the production import check, use JDK 21 and a fresh disposable checkout of [DuckDuckGo Android at the tested revision](https://github.com/duckduckgo/Android/tree/ab60c8c98e1cb9a130389416463ecaf555cec655). Run `python3 engine/tests/duckduckgo.py /path/to/checkout`. This invokes that revision's Gradle wrapper and writes import files in the checkout. It requires zero import gaps and checks the ordered application graphs, device class path sizes, and the live property and BuildConfig bindings for the original `copyConfigPatches` task. The separate [generated assets fixture](tests/generated_assets.py) checks that changes to the action still block import.

To reduce Maven Central requests, the DuckDuckGo job reuses the pinned revision's Gradle distribution, public dependencies and repository metadata from a successful main build. Each run generates a fresh model and lockfile. For Maven Central artifacts of at least 8 MiB without a checksum in the dependency metadata, Tandoor checks Gradle's cached copy against the repository's SHA-256 before reusing it. A missing or mismatched checksum falls back to the normal download.

The DuckDuckGo job also restores Tandoor's Maven Central POMs and Gradle module descriptors before the first import. Only a successful nightly, weekly or manual run on `main` seeds this separate cache. The key requires an exact match on the pinned app revision, runner, JDK and resolver inputs. CI checks the relative paths and contents against a SHA-256 digest saved with the cache before exposing them to the resolver. It logs the descriptor count and uncompressed bytes. Empty descriptors and `.none` markers would preserve failed lookups, so CI omits them. It also excludes artifact files, checksum pointers, models and locks. Uncached dependencies still use normal repository resolution.

Both production import checks retry HTTP 429 responses after 60 seconds and again after 120 seconds. A failure during Gradle setup restarts the import. If Gradle completed and Tandoor was still resolving dependencies, the retry uses the same checkout's pending model. Comparison failures stop the job immediately.

The DuckDuckGo job repeats the comparison for `playDebug`, `playRelease`, `fdroidRelease` and `internalDebug`. Pass `--variant` with one of those names to reproduce a single comparison. Use a fresh checkout per variant. DuckDuckGo disables `fdroidDebug` in Gradle.

### Compare three Android build jobs

Run [Three-app CI comparison](../.github/workflows/engine-ci-apps.yml) manually. Each app gets a separate Ubuntu runner. [The driver](tests/ci_apps.py) pins DuckDuckGo Play debug, KotlinConf debug and Now in Android demo debug. It prepares the original and migrated sources in disposable directories. Only this pinned Now in Android experiment accepts import gaps. Its artifact includes the differences and class path order warnings in `import.json`. That result cannot establish strict migration support.

On each runner the wrapper primes dependencies and both tools populate their local caches. Two distinct log messages added to the activity's Kotlin body simulate consecutive pull requests. Gradle goes first for the first edit and Tandoor first for the second. Each timed job starts by copying a fresh local source tree to the same path. It applies the edit, builds offline, verifies the signature, alignment, package and edit in DEX, then stages and hashes the APK. Gradle gets its build and configuration caches, including DuckDuckGo's project-local build cache. Tandoor gets its action cache. Neither gets a previous APK, compiler process or working tree.

The step summary and `result.json` give the timings. For each app, divide median Tandoor elapsed time by median Gradle elapsed time. The target requires a ratio of 0.25 or below **on every app**. Two pairs are a screening measurement. Repeat on independent runners before treating a small difference as reliable. Passing the job means the comparisons succeeded. The summary reports a missed speed target separately.

After each pair the driver compares APK identities, decoded manifests, resources and app class names, then checks Tandoor's APK byte for byte against a fresh build with its action cache off. The class comparison excludes D8 external synthetic helpers. The report records reordered manifest siblings in Now in Android and a trailing space in DuckDuckGo's LeakCanary about string if present. KotlinConf also checks the non-DEX payloads. These checks do not prove equivalent method bodies or runtime behavior.

This measures the signed APK job on a provisioned runner with warm local caches. Checkout over the network, provisioning, one-time migration, cache seeding, cross-tool comparisons, independent rebuilds, test suites and artifact upload are outside the timed interval. The workflow publishes only JSON reports.

### Compare DuckDuckGo clean builds and fresh CI jobs

The same workflow can isolate the signed `playDebug` build. Start with the downloads-only comparison.

```sh
gh workflow run engine-ci-apps.yml --ref BRANCH -f clean_duckduckgo=true
```

The runner primes the downloads, times Gradle with tiered compilation and with C1, then uses the quicker setting in two alternating pairs. Both tools start each measurement with fresh project and compiler state. The engine is built from the selected branch. The `ddg-clean` artifact records the winning Gradle setting in `ddg-clean.json` under `chosen`.

Pass that value as `SETTING` (`tiered` or `C1`) for the online comparison.

```sh
gh workflow run engine-ci-apps.yml --ref BRANCH -f fresh_duckduckgo=SETTING -f restore_duckduckgo=true
```

The online pairs deploy the [pinned release](tests/duckduckgo_fresh.py) on every Tandoor turn. The main clock includes SDK setup, installation and verification of that release, downloads and building. It excludes the shared checkout, JDK, one-time migration and post-build checks. The report also gives build time alone and elapsed time through verification and staging.

The first two pairs use empty homes. The second pair supplies dependency archives for the next two pairs unless you omit `restore_duckduckgo`. The restored turns include transfer time from Actions cache. Gradle keeps its wrapper, downloaded modules and selected derived files. Tandoor keeps downloaded and processed libraries including external DEX. Neither tool restores project outputs. The workflow removes its two temporary archives after the job.

Read `ddg-fresh.json` and `ddg-restored.json` separately. Each Tandoor APK and its diagnostic messages must match an independent offline build. A resource difference between tools also disqualifies the timing from the 75% target. Two pairs on one host are a screen. Repeat on independent runners before drawing conclusions.

### Build and test DuckDuckGo

The [DuckDuckGo builds](../.github/workflows/engine-duckduckgo.yml) workflow runs every night that `main` changed, weekly with an extra clean rebuild, and on pull requests that change the check itself. To check another engine change before merging, run `gh workflow run engine-duckduckgo.yml --ref BRANCH`. It builds two disposable clones of the pinned checkout. The following commands clone the local revision into temporary directories, download its pinned submodules and run Gradle on the original code. The source checkout is untouched. Install Android platform 36, Build Tools 36.0.0, CMake 3.22.1 and NDKs 30.0.16248370 and 28.2.13676358.

```sh
python3 engine/tests/duckduckgo_build.py /path/to/checkout --variant playDebug
python3 engine/tests/duckduckgo_build.py /path/to/checkout --variant internalDebug
```

The [fixture](tests/duckduckgo_build.py) selects the public fallback fonts and checks the pinned generator script and Gradle’s output bytes. The two commands exercise different paths.

- `internalDebug` keeps the original `copyConfigPatches` action. The Gradle reference run passes both synthetic paths with `-Pconfig_patches`. For import and offline builds the module’s `local.properties` selects the same files in order, `second.json` then `first.json`. Leave `config_patches` unset in your environment and Gradle properties because project properties override this file. The fixture removes Gradle’s generated copies before import. Tandoor must package both inputs in the APK used for the launch test.
- `playDebug` selects no patches and replaces the action with a declarative copy in the clone. Both variants use this replacement when you pass `--migrate-to`.

To keep a migrated checkout, choose a new destination outside the pinned source checkout. Supply `--patch` once per JSON file in the desired order for internal debug. Omitting it selects no patches. The clone contains the patch bytes under `privacy-config/privacy-config-internal/config-patches` and stores the selected names in `local.properties`. Use public inputs appropriate for packaging in the APK. Repeat the migration to change the selection.

```sh
python3 engine/tests/duckduckgo_build.py /path/to/checkout --variant internalDebug \
  --migrate-to /tmp/ddg-imported --patch first.json --patch second.json
(cd /tmp/ddg-imported && TANDOOR_STRICT_IMPORT=1 tandoor build :app --variant internalDebug --locked)
```

Each fresh import must match Gradle’s ordered app class paths with no accepted gaps. The locked build must produce a signed, aligned APK with four native architectures and the expected assets. A second locked build runs offline and must preserve the checksum with zero executed steps. The internal build must preserve the config patch order in Gradle’s and Tandoor’s generated `BuildConfig`. Only asset staging and APK packaging may run when the fixture edits a patch and again when it reverts the edit. The revert must restore the original APK checksum.

The offline `:settings-api` run must pass the same 14 test methods as Gradle’s `:settings-api:testDebugUnitTest`. The internal variant also compares `:privacy-config-internal` (16 tests), and both variants now compare 4 additional store modules (both Android and pure JVM, with warm reuse). The script compares JUnit XML by class and method and verifies the lock is unchanged.

The job saves the verified internal APK to runner-local storage and starts a fresh headless Android 16 emulator. The [launch test](tests/duckduckgo_launch.py) verifies the app's dex files before launch and requires the onboarding activity to resume. It then restarts with DuckDuckGo's benchmark flags to skip onboarding and checks that the browser renders a visible new tab. It refuses to replace an existing installation. To repeat this on a disposable Android 16 AVD, add `--save-apk internal.apk` to the internal build command and run `python3 engine/tests/duckduckgo_launch.py internal.apk --device emulator-5554` with the actual serial and `adb` on `PATH`.

Every run records external dex reuse for `internalDebug` in the job summary. `tandoor build --steps --json` reports the distinct `libraryDexKeys` requested during the build. The job compares them with the restored store and a second snapshot after `playDebug`. Conversions from those two sources and new work must add up to the requested total. An exact Actions cache hit must supply every required key. A miss can populate the cache on a successful push to main. No project outputs are shared across runs.

Weekly and manual runs also rebuild the edited internal APK offline in an empty output directory and store, sharing only downloads. The APK must match byte for byte and the cold store must contain exactly the reported keys. The separate [DuckDuckGo profile](PROFILING.md) measures Kotlin edits, compiler steps and peak resident memory.

### Compare DuckDuckGo releases

The [release workflow](../.github/workflows/engine-release.yml) runs each variant on a separate runner. Each job builds Gradle’s original unsigned app before building the temporary migration with Tandoor. Use a separate checkout of the [5.308.0 release merge](https://github.com/duckduckgo/Android/tree/ac02b6ba945cd6f6c316b70dd765725767cfd960) at `ac02b6ba945cd6f6c316b70dd765725767cfd960`. Debug comparisons stay on 5.307.0. The preinstalled lint on some runners expects Kotlin 1.9 metadata. DuckDuckGo uses Kotlin 2.4.21, so the release jobs install and select Android Command-line Tools 24.0. The commands below use that same package. The default for other builds remains `latest`.

```sh
export TANDOOR_CMDLINE_TOOLS=24.0
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" "cmdline-tools;$TANDOOR_CMDLINE_TOOLS"
"$ANDROID_HOME/cmdline-tools/$TANDOOR_CMDLINE_TOOLS/bin/lint" --version
TANDOOR_HEAP=9g TANDOOR_THREADS=3 python3 -u engine/tests/duckduckgo_release.py /path/to/checkout --variant fdroidRelease
TANDOOR_HEAP=9g TANDOOR_THREADS=3 python3 -u engine/tests/duckduckgo_release.py /path/to/checkout --variant playRelease
```

The test uses an empty home directory for DuckDuckGo's optional CI signing and version files. It compares the decoded manifests, versions, SDK levels, 16 KiB native alignment, unsigned status, native library hashes, non-dex entry names and compression, normalized Baksmali dex instructions, `resources.arsc` values and binary XML, structural Profgen baseline profiles and `.dm` sidecars, R8 class names, normalized configuration rules and seeds, and Compose stack trace entries including duplicates. It also checks that a locked offline rebuild preserves both the APK and lockfile.

### Compare Element X

The [Element X job](../.github/workflows/engine-element.yml) runs weekly, on manual dispatch and on pull requests that change its workflow or comparison scripts. Other pull requests do not depend on the availability of its pinned nightly Matrix SDK. With JDK 21, Android platform 37.1 and Build Tools 36.0.0 installed, run the following in a fresh workspace.

```sh
git clone https://github.com/element-hq/element-x-android.git element-x
git -C element-x checkout --detach 608f229d28723c9d22af28c4be198c80e0c5e534
python3 engine/tests/element_x.py element-x --reference-apks
```

The reference run asks Gradle to build the universal and four ABI-specific APKs. It checks signatures, alignment, package IDs, native architectures, version codes and the packaged Licensee report against the import model. The neutral `tandoorAuditResources` task requests both Paparazzi resource files without switching the build to screenshot mode. For both Paparazzi libraries, the fixture checks the target SDK, ordinary unit test dependencies and the order of package names, resource directories and asset directories. It verifies the AARs against the lockfile before comparing their contents with the generated JSON.

The fixture checks the Matrix SDK archive checksum and six convention plugins across the root and subprojects. It compares the app and unit test compile and runtime class paths in order. Any import gap or class path order difference in any module fails the check.

The [Paparazzi fixture](tests/paparazzi.py) compares a small library's host tests, resource inputs and rendered screenshots with Gradle. It checks incremental edits against clean builds. The full app job checks Gradle's reference APKs and Tandoor's import. Building and comparing the full Element X APKs with Tandoor is still open.

## HomeSafe Android migration check

Run on a trusted runner with the private checkout, its JDK and Android SDK,
Build Tools 36.0.0 and the Tandoor engine on PATH. Use a temporary runner with
network access for the empty Gradle and Tandoor caches.

```sh
python3 -B engine/tests/homesafe.py "$HOMESAFE" --import-only
python3 -B engine/tests/homesafe.py "$HOMESAFE" --variant release --import-only
python3 -B engine/tests/homesafe.py "$HOMESAFE"
```

The gate clones committed HEAD locally. Uncommitted work and ignored files
stay out of the clone. Where required, add `--services "$SERVICES_JSON"`
with a trusted local file. Keep it and the build outputs off public runners.
Under `TANDOOR_STRICT_IMPORT=1`, it runs `tandoor import --android-only` and
`tandoor check --android-only --offline --model .tandoor/gradle.json` so the
migration comparison is scoped to the Android build without non-Android KMP
targets. Both checks must pass with zero gaps, zero class path order
differences, and an unchanged `tandoor.lock` before comparing the Gradle and
Tandoor debug APKs.

Both builds use the project’s debug signing configuration and an isolated
`ANDROID_USER_HOME` in the temporary workspace. The
comparison verifies 16 KiB `zipalign`, `apksigner` signers, debug package
identity and launchable activity, decoded `AndroidManifest.xml`, normalized
`resources.arsc`, DEX class names (excluding only D8 `$$ExternalSynthetic` helpers
with the synthetic access flag), non-DEX entry inventory and compression, and payloads (falling back
to decoded binary XML under `res/`). Failures report only fixed labels and
counts so private paths, module names, and credentials never reach logs.
The comparison checks structure. Device behavior and release signing still
need separate verification.

The public Android migration workflow runs synthetic tests of the gate.
It never checks out HomeSafe. A green workflow alone does not qualify the app
for migration.

### Local HomeSafe benchmark APKs

Run `python3 -B engine/tests/homesafe_benchmark.py "$HOMESAFE"` with the
same prerequisites in an environment without signing or Gradle property
overrides. Two disposable clones at the same commit use HomeSafe’s public
debug key and the fake login from its startup script. Only the benchmark
clone gets the local property mappings, after Gradle model extraction.
Ordinary release login fields must remain empty. The check requires strict
Android import, an offline model comparison with an unchanged lock, a locked
native build and Gradle assembly. It checks package and manifest parity,
shell profiling, signing, R8 class inventories and baseline profiles against
each APK’s DEX files.

For a local startup comparison, add `--startup-output NEW_DIRECTORY` outside
the checkout. Pass `gradle.apk` first and `tandoor.apk` second to HomeSafe’s
headless `scripts/ci/startup-perf.py` with its usual test services running.
Both APKs use the release package name and a debug certificate. Keep them
private and off devices with the production app. The harness does not
measure startup time, verify runtime equivalence or publish either APK.

### Private Linux runner

Install this workflow in the **private application repository**. Replace
`REVIEWED_TANDOOR_SHA` with a reviewed 40-character Tandoor commit. Dispatch it on
a trusted revision of the app. The action checks that the workspace HEAD
matches the dispatch SHA before it provisions the SDK or builds the pinned
engine. Each job gets a separate runner. The private comparison uses fresh
`HOME` and `TMPDIR` directories, Gradle home, Android user home and Tandoor store.
The action removes its temporary directories on exit. It does not upload
reports, use production signing credentials or publish an app.

```yaml
name: Android migration comparison
on: workflow_dispatch
permissions: { contents: read }
jobs:
  compare:
    runs-on: ubuntu-24.04
    timeout-minutes: 120
    strategy:
      fail-fast: false
      matrix:
        check: [debug-lint, device, release-import]
    steps:
      - uses: actions/checkout@v6
        with: { persist-credentials: false }
      - uses: actions/setup-java@v5
        with: { distribution: zulu, java-version: '21' }
      - uses: aglose/tandoor/homesafe@REVIEWED_TANDOOR_SHA
        with:
          check: ${{ matrix.check }}
```

The default comparison excludes untracked files. If the reference job
uses Firebase, prepare its test client configuration in a trusted preceding
step and pass `services-file: ${{ runner.temp }}/google-services.json` under
`with` alongside `check`. Supply the absolute path only. The driver copies
that file into the disposable checkout before making the Gradle reference
copy. The caller owns the original file and should remove it in an
`if: always()` step. A run without the file cannot qualify Firebase behavior.

A clean HomeSafe clone normally omits `androidApp/google-services.json`,
so HomeSafe leaves the plugin off. With the file present, strict import
supports the standard enabled Google Services 4.6.0 task for `debug` or
`release`. The module-root file must be the only input for that variant.
Resource generation selects the first client matching the effective
application ID, including the `.debug` suffix for HomeSafe debug builds.
Strict import rejects disabled or guarded tasks, including HomeSafe's
missing-client workaround. Debug also requires no App Check configuration
or explicit configuration path.

A project that owns its `tandoor.xdl` files can say which build types may go
without the file or a matching client, with `googleServices { optionalIn
[:debug] }`. Release then still fails without them. See
[Builds without Firebase](DESIGN.md#builds-without-firebase).

With `TANDOOR_STRICT_IMPORT=1`, rerun `tandoor import` for existing imports
that included the file and whenever you add or remove it. The lock tracks
file presence. The [synthetic fixture](tests/google_services.py) compares
generated resources with Gradle for both variants. Credential-free checks
cannot verify production client settings, push delivery or release signing.

The default `debug` check also runs Gradle's Android host tests and JVM
server tests and forces a fresh Tandoor test run. Each test must match by
module, class, method and multiplicity. Failed or skipped cases, missing
reports and changes to the lock block migration. For `debug-lint`, add
`--lint` to the local debug command above. This compares both full lint
runs before Greenlight filters the checks. It checks detector, severity,
message, ordered source locations including columns, and filtered baseline
totals across module reports. When an app checks dependencies, Tandoor
projects a baseline entry into a library only if its locations identify one
module. It blocks combinations of app and library policies that it knows
SDK lint cannot express. Review warnings about isolated libraries separately.
Those runs cannot check resource usage across the whole app.
The SDK may report a baseline entry as fixed in one module because another
module owns it. The comparison omits those informational hints. Keep the
existing Greenlight job until the private comparison and handoff both pass.

The `release-import` job verifies the release dependency model only. A
successful import says nothing about the signing identity or runtime.

### Headless device tests

The private `device` job runs the app end-to-end tests and Android device
suites declared by KMP and Android libraries. It pairs each app APK with
its own test APK. Library suites use their test APK for both roles. The
driver selects `assembleAndroidDeviceTest` for KMP and the module’s
`assembleDebugAndroidTest` for Android libraries. A full run requires both
app and KMP suites. The debug import checks direct KMP device dependencies
in both directions before assembly. Full suite discovery checks the fresh
reference checkout for explicit `withDeviceTestBuilder` calls, so a missing
module cannot silently drop its declared suite from both builds. This check
does not cover suites registered only through convention plugins.
For a local run with a trusted apksim
installation, use the instrument driver that ships with it.

```sh
python3 -B engine/tests/homesafe_device.py "$HOMESAFE" --verify-app-apk \
  --instrument-script "$APKSIM_HOME/scripts/instrument.py" --report "$PRIVATE_RESULTS/device.json"
```

Both runners use `--headless`. The macOS launcher uses `--no-network` and
Linux uses Docker's `--network none` to allow only loopback traffic.
For app suites that declare AndroidX Test Orchestrator, each test runs in
isolation. Use `--e2e-mode one-process` to reproduce the older shared process.
The Linux job pins the same apksim 0.104.0 image as the reference workflow. A timeout or shared failure
blocks qualification even if both tools report the same failing test.
The simulator check does not establish parity on a physical device.

### Release review

Import the release variant separately. When the Android baseline profile
plugin is applied, Tandoor reads the selected R8 task's startup profile input
to determine whether to optimize DEX layout.

On a private runner, use `diagnose` for existing bundles or `diagnose-source`
to build both from committed HEAD. The private action offers the latter as
`check: release-diagnose`. Both compare bundle contents, startup optimization,
kept classes and profile binding. The reports give counts without naming
application classes. For existing bundles, supply both R8 directories to
compare the external mappings, rules and seeds, or omit both to inspect only
the embedded evidence. Source diagnostics always require both directories.

```sh
python3 -B engine/tests/homesafe_release.py diagnose \
  --reference "$GRADLE_AAB" --candidate "$TANDOOR_AAB" \
  --reference-r8 "$GRADLE_MAPPING_DIR" --candidate-r8 "$TANDOOR_RELEASE_MODULE_DIR" --json
python3 -B engine/tests/homesafe_release.py diagnose-source "$HOMESAFE" --json
```

Diagnostics inspect signing structure only. Source diagnostics can compare two
unsigned bundles and flag that in the output. A one-sided signature or a
difference in the evidence fails the check. Even a clean diagnostic result
cannot qualify a release. The following comparison verifies both signatures,
the pinned signer and the R8 reports.

Use the private runner's prebuilt bundles and R8 evidence. Supply the independently
trusted upload certificate fingerprint (SHA-256), never a private key or password.

```sh
python3 -B engine/tests/homesafe_release.py compare \
  --reference "$GRADLE_AAB" --candidate "$TANDOOR_AAB" \
  --reference-r8 "$GRADLE_MAPPING_DIR" --candidate-r8 "$TANDOOR_RELEASE_MODULE_DIR" \
  --expected-cert-sha256-file "$UPLOAD_CERT_FINGERPRINT"
```

The Gradle directory is normally `androidApp/build/outputs/mapping/release`
and the Tandoor directory is `.tandoor/release/androidApp`. Keep both with the
matching build outputs. Debug fallback signing cannot qualify a release.
Investigate differences in kept classes even when the R8 configurations
agree. Static bundle checks cannot establish runtime behavior. Keep the
current release job until a signed build has also passed installation,
launch, push delivery and the app's release journeys on trusted devices.

### Optional local APK split comparison

Add `--bundletool "$BUNDLETOOL_JAR"` to the prebuilt `compare` command above.
Use the bundletool-all 1.18.3 JAR pinned by SHA-256 in `.github/workflows/engine-full.yml`,
set `JAVA_HOME` and `ANDROID_HOME`, and install Android Build Tools 36.0.0.
After all static checks pass, the probe builds APKs with one disposable signing
key for arm64-v8a (API 36, English) and x86_64 (API 34, English and Spanish),
both at 480 dpi. It checks base and configuration split inventories, package
and version code, launchers, APK signatures and selected native library bytes.
For each split it compares asset names, compression methods and contents.
It also compares the names, configurations and values of strings and plurals
reported by AAPT2 in each resource table. For `com.meticulouscreations.homesafe`,
both devices must receive localized text in `config.en` (including regional
English such as `en-rGB`), and x86_64 must also receive it in `config.es`.
Other packages can omit language splits.
For the ART profile files `assets/dexopt/baseline.prof` and
`assets/dexopt/baseline.profm`, the split check compares only presence and
compression because the files depend on each build’s DEX.
The probe expects a single base module with configuration splits and, for
native apps, both target ABIs. A failed probe blocks qualification.

In JSON, `checks.bundletool.devices` counts device specs and
`checks.bundletool.apks` counts matched APK pairs across those specs.
This local sample cannot establish Play delivery, Play App Signing,
installation, runtime behavior or equivalence of all APK contents.

Run the same regression as CI with Android SDK platform 36 installed.

```sh
python3 -B engine/tests/bundletool_splits.py "$BUNDLETOOL_JAR"
```

The fixture builds independent unsigned bundles in temporary storage and
expects seven APK pairs. Each device gets the master, English and ABI splits,
and x86_64 also gets Spanish. Separate checks reject a changed asset on
arm64-v8a, a changed native library on x86_64 and a changed Spanish title.
It exercises split comparison directly, outside release signing qualification.
