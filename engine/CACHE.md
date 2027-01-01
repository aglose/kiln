# The action cache

Tandoor keeps the results of complete steps under what went into them. A clean checkout, another worktree or a second machine with the same inputs gets the files back instead of running the compiler again. The cache is on by default and local. A server is optional.

An action is one execution of one step. Its key is the SHA-256 of everything that decides the output:

- the kind of action, the version of the cache format, the operating system and the processor
- the `tandoor` program itself and the checksums of the tools it runs
- for compilers in the JVM, the JDK (its `release` file and `lib/modules`) and `TANDOOR_JAVA_OPTIONS`
- options, target SDK, `minSdk` and the `android.jar` classes where the step sees them
- the path and SHA-256 of every input file, relative to the project
- for classes below a module, what a compiler can see of them, which is also the test that decides whether a step has to run

No absolute path is part of a key or of a stored result, except for [lint](#lint). A path that lies in none of the project, the build folder, the store, the Gradle cache or the JDK turns the cache off for that step.

## What it covers

| Step | Kept | Runs without the cache |
|---|---|---|
| Resources | aapt2's compiled files of a module | When the build only compiles the few files of an edit |
| Manifest | Merged `AndroidManifest.xml` (and feature manifest for base) | Test manifests or non-portable placeholders |
| Link | `linked.ap_`, `R-all.txt`, `R-all.jar` (and `aapt-rules.txt`) | Non-portable inputs |
| Proto | Generated `proto-java` and `proto-kotlin` sources | Non-portable roots |
| KSP | Generated `ksp` outputs (and Room `schemas`), plus declaration-keyed entries for verified Room/Dagger/Hilt processors | Non-portable options or roots |
| Hilt | Aggregated `hilt`, `hilt-source`, and `hilt-generated` outputs keyed on marker bytes and declaration shapes | Project-local processors or non-portable args |
| Kotlin | Classes, names the compiler looked up, the classpath snapshot, the class index, `abi.jar` where modules above compile against it, Compose reports and metrics, and [declared outputs of compiler plugins](COMPILER_PLUGINS.md#declare-what-a-plugin-writes) | Incremental compilation, active compiler plugins that do not declare their outputs or whose options or results name a place Tandoor cannot check, extra arguments that could read or write a file |
| `R.jar` snapshot | Kotlin's snapshot of a generated `R.jar` and its class index | Never |
| Java | Classes, the classpath snapshot, and the class index | Annotation processors, data binding |
| Java worker | Tandoor's own bridge classes for a one-shot, unminified, debuggable debug build | Other variants, persistent server, active HTTP cache or inherited Java compiler options |
| Dex / R dex | The dex files of a module (per class and joined) and `dex-R` | Incremental dexing |
| Converted libraries | The dex files of each external library, the classes D8 needs once per app, and L8's dex files for a debuggable app | A library file of the project that changes during the build |
| Shrink | Everything R8 leaves: dex files, `mapping.txt` and its other reports, small resources, Java resources, dynamic features | Keep rules that name another file, such as `-include`, `-applymapping` or `-printusage` |
| One dex | The joined dex files of an application for users without R8 | Non-portable inputs |
| Library dex | L8's dex files, and the mapping with their names | Non-portable inputs |
| Compose mapping | `mapping.txt` with Compose stack traces | Non-portable inputs |
| Profile rules / profile | The baseline profile for R8, and the compiled one | Non-portable inputs |
| [Lint](#lint) | The reports of a module, with their text and whether they fail | Whatever [cannot be listed](DESIGN.md#android-lint), such as rule jars that read files |
| [Declared generators](STEPS.md) | Their declared outputs | Steps without `cache true`, APK checks |

R8 sees the whole application, so an edit to any class, resource, keep rule or profile runs it again. What the cache saves is the release build that some trusted job already made from the same inputs, such as the base of a pull request. R8's thread count is not in the key: the release check compares a restored build with one on a single thread. A report that contains a folder of this machine is not kept.

Kapt and packaging run every time they are needed. Converted external libraries and `R.jar` snapshots have their own folders in the store, which are looked at first and stay when the action cache is trimmed; large modules also keep a local incremental seed under `$TANDOOR_STORE/seeds` when the cache is enabled so a small edit on a fresh checkout can run incremental Kotlin compilation and per-class dexing. Seed restoration verifies the record checksum, file paths, contents and empty directories. Missing files, symlinks and damaged records force a full build. Kotlin seeding requires a compiler request without plugins or plugin options, including built-in integrations such as Compose and Metro. Those modules can still use eligible exact action hits and per-class dex seeds. A changed Kotlin input on a fresh checkout triggers whole-module compilation for them. This cache neither evicts nor uploads store-only artifacts.

KSP exact hits alone provide no evidence that a processor ignores method bodies. The Hilt 2.59 declaration cache requires the reviewed provider set, matching Hilt and Dagger compiler checksums and the complete classpath key. A changed dependency still invalidates the entry.

Only complete, successful steps are kept. If an input changes while a step runs, its result is not kept. If two executions with the same key give different files, Tandoor removes the entry and says so. Compiler warnings are stored with a result and shown again when it is restored. For shared D8 and L8 conversions, the store and the action cache keep a warning record beside the dex output, including an empty record when there were no warnings. Older store entries lack this record, so these conversions run again once. Moving the store or checkout updates the paths shown in the warnings.

Kotlin takes a snapshot of each compiled class tree to track what downstream
code can see. Both compiler actions include the Kotlin toolchain in their
keys. A cache hit restores the snapshot under its content hash in the new
workspace, so a library can avoid starting the JVM entirely. If the snapshot
is absent, Tandoor asks Kotlin to compute it from the restored classes.

In an unminified, debuggable `debug` build, a Kotlin module can also reuse
a result after another module changes. A `latest` entry records the ordered
snapshot names for a previous compile with the same sources, module order,
libraries, compiler and options. Tandoor rebuilds the exact key from these
names and compares the old and current snapshots with Kotlin. It restores
the result only if the module looked up none of the changed names. This
can skip callers after adding an unused function while still recompiling
callers of a changed inline function or constant.

The old snapshots have their own cache entries. Missing or damaged entries,
incomplete lookup records and comparison failures cause a normal compile.
Modules with custom compiler plugins and release builds still require an
exact action key.

`tandoor build --steps` shows `restored from the action cache` for a restored step, and `restored verified generator outputs` for a declared generator. Restored Kotlin classes come without the compiler's own incremental state, so the first edit in such a module compiles the whole module.

### Lint

Reports name files with their full path, and `lint.xml` counts in every folder above the project. Tandoor does not rewrite either. The key of a lint result therefore has the folders of the project, the SDK, the JDK, the home folder and the store in it, and the result is found only where all of them are the same. Jobs on GitHub's runners are like that if they use the same image and the same folder. Two worktrees on one machine are not. The date is part of the key only where a `pin-set` may expire.

So that a CI job finds what a job on `main` saved with the store's `actions/` folder, both need

- the same runner image, or at least the same JDK, Android platforms and `platform-tools/api`, and the same `ANDROID_HOME`, `JAVA_HOME`, `HOME`, user, language and time zone
- the project, `TANDOOR_STORE` and `GRADLE_USER_HOME` in the same folders. A temporary folder with a random name never matches
- `TANDOOR_CMDLINE_TOOLS=24.0`, the same Tandoor and the same variant and module, and `TANDOOR_CACHE` not `off`
- the same `JAVA_TOOL_OPTIONS`, `JAVA_OPTS` and `LINT_OPTS`. With `-Duser.home` or another option that Tandoor does not know nothing is kept
- `tandoor lint --offline`. Otherwise a fresh runner asks for the newest Gradle, and what the reports of that moment say is not kept. `--offline` is also part of the key

With `--offline` Tandoor does not download libraries either, and lint reads some that no test needs, such as those of `debugImplementation`. It then fails before it compiles anything and names them. Restore the store's `files/` folder from a job that ran lint, or run lint again without `--offline` if the message says that a file is not on this machine. That run analyses everything. [Measured](HOSTED-BENCHMARKS.md#lint-results-from-another-runner) on two of GitHub's runners.

### Measuring CI restores

Use a locked project with dependencies already available offline. The
[restore benchmark](tests/ci_restore.py) makes one uncached reference build,
primes each binary separately, then alternates the binaries in fresh output
directories. Each measured run must restore a compiler action. The script
checks all artifact hashes against the reference, including the priming runs.

```sh
python3 -Bu engine/tests/ci_restore.py BEFORE AFTER PROJECT :core --target jvm --out results.json
```

On a shared M4 Pro with JBR 21, four pairs of [KotlinConf core JVM builds](benchmarks/kotlinconf-core/ci-restore.json)
had median wall times of 269.8 ms on `7597560` and 72.4 ms with snapshot
reuse. All four measured restores avoided starting the compiler JVM.
This measures a local cache hit. Downloads, remote transfer, Android
packaging and test execution are outside this measurement.

### Release restores

One observation, not a benchmark: the [example](example) as a release (R8, small resources, Compose mapping), built once
with an empty action cache and once more in another folder, with a debug build of Tandoor on a 12-core Mac that was busy with other
work. The first build took 226 s, 118 s of them in R8, and the second 28 s. Both APKs had the same SHA-256. A comparison with the
version before, on a quiet machine, is still to be made.

## Commands

```sh
tandoor cache status
tandoor cache status --json
tandoor cache gc --max-mb 2000
tandoor cache gc --max-bytes 2000000000 --json
```

`status` reports the entries and bytes for each kind of action, the limit and the server's host. It never contacts the server. `gc` removes leftovers of interrupted writes and files that no entry needs. It then removes the least recently used entries until the rest fits. `--max-mb` counts units of 1,048,576 bytes. Without a limit from a flag or from `TANDOOR_CACHE_MAX_BYTES`, `gc` removes only leftovers. Both commands work outside a project.

| Variable | Meaning |
|---|---|
| `TANDOOR_CACHE` | `off` neither reads nor writes any action, here or on a server. Default `on` |
| `TANDOOR_CACHE_MAX_BYTES` | Trims the cache to this size after every build, and is the default limit of `gc`. No limit if unset |
| `TANDOOR_STORE` | The folder of the whole store. Default `~/.cache/tandoor` |

Without `TANDOOR_CACHE_MAX_BYTES` the cache grows until somebody runs `gc`.

## Layout

```
$TANDOOR_STORE/actions/
  ac/<2 digits>/<key>       a manifest: its own checksum, then kind, size, files with their SHA-256, warnings
  cas/<2 digits>/<sha256>   the bytes of all files of a result, one after another
  tmp/                      files being written
  lock                      shared by builds, exclusive for gc
```

Files are written to `tmp/` and renamed, bytes before manifest. The modification time of both files is the time of the last use. It is safe to delete `actions/` while no build runs.

Before a restore, Tandoor checks the manifest's checksum and key, the checksum of the bytes, and size and SHA-256 of every file. Paths that leave the step's folder are refused. If anything does not match, Tandoor removes the entry, says so and runs the step.

## Share it through a server

```sh
export TANDOOR_REMOTE_CACHE_URL=https://cache.example.com/tandoor
export TANDOOR_REMOTE_CACHE_TOKEN=...
export TANDOOR_REMOTE_CACHE_WRITE=1   # only on trusted machines
```

| Variable | Meaning |
|---|---|
| `TANDOOR_REMOTE_CACHE_URL` | `https` address. `http` is accepted only for `localhost`, `127.0.0.1` and `[::1]`. A login, query or fragment in it is an error |
| `TANDOOR_REMOTE_CACHE_TOKEN` | Sent as `Authorization: Bearer` |
| `TANDOOR_REMOTE_CACHE_USER`, `TANDOOR_REMOTE_CACHE_PASSWORD` | Sent as basic authentication, instead of a token |
| `TANDOOR_REMOTE_CACHE_WRITE` | `1` also uploads. Default: read only |

The server needs `GET` and `PUT` for `ac/<key>` and `cas/<sha256>` below the address and answers 404 for what it does not have. These are the simple HTTP paths of Bazel's remote cache. The manifest is Tandoor's own, not an REAPI `ActionResult`, so a server that validates `ac/` must have that turned off. The REAPI gRPC protocol and remote execution are not supported.

Tandoor looks here first, then on the server, and keeps what it downloads. Uploads happen after the steps and contain only what this build executed itself. Existing local entries are not uploaded later. Eviction on the server is the server's job.

**A server problem does not fail a build.** A timeout, a refused login, a redirect or an unexpected status gives one warning, and the rest of the build works without the server. Damaged data is refused and the step runs. Tandoor waits up to 5 seconds for a connection, 10 for an answer and 120 for the content. A setting that is wrong, such as an address without `https`, is an error, so that nobody works without the cache unknowingly.

**`--offline` never contacts the server**, neither to read nor to write. The local cache still works.

## Share it between CI jobs without a server

A new CI machine starts with an empty store, so it misses everything even if the same commit was built a minute ago. Carry `$TANDOOR_STORE/actions` from trusted builds of the main branch to later jobs. Only that folder: Tandoor checks every entry in it before use, and a release build that finds all its steps there starts no JVM. The rest of the store is used without such a check.

```yaml
steps:
  - run: |
      echo "TANDOOR_STORE=$RUNNER_TEMP/tandoor-store" >> "$GITHUB_ENV"
      echo "TANDOOR_CACHE_MAX_BYTES=2000000000" >> "$GITHUB_ENV"
  - uses: actions/cache/restore@v5
    with:
      path: ${{ runner.temp }}/tandoor-store/actions
      key: tandoor-actions-${{ runner.os }}-${{ runner.arch }}-${{ github.sha }}
      restore-keys: tandoor-actions-${{ runner.os }}-${{ runner.arch }}-
  # ... tandoor build ...
  - uses: actions/cache/save@v5
    if: github.event_name == 'push' && github.ref == 'refs/heads/main'
    with:
      path: ${{ runner.temp }}/tandoor-store/actions
      key: tandoor-actions-${{ runner.os }}-${{ runner.arch }}-${{ github.sha }}
```

For GitHub Actions, [`actions/compiled-outputs`](CI.md#compiled-outputs) does all of this, compares each entry with a clean build and refuses to save or restore where that is not safe.

- **Save only from pushes to the main branch**, never from a pull request, and not from `pull_request_target` or `workflow_run` with the code of one. On a machine that stays, give jobs with untrusted code another `TANDOOR_STORE`: whoever can write to the folder can write valid checksums.
- **Use one `tandoor` binary for all jobs**, downloaded and not built in each. Another binary, JDK, operating system or processor finds nothing.
- **Build the same variant.** A debug build shares no compiled Kotlin with a release if an option differs, and Compose reports are such an option.
- External libraries converted to dex are among the actions. Only a new version of a library, D8, the JDK, `minSdk` or Tandoor converts them again, so a job gains from them even if all of its own code changed. A clean debug build of HomeSafe took [13% to 20% less time](HOSTED-BENCHMARKS.md#clean-debug-builds) with them alone, and one with all actions about 1 second instead of 36 to 42. They added 22 MB to its compressed cache entry of 45 MB. Each is kept twice on a machine that builds, here and in the store's `dex` folder.

## A whole APK

The action cache shares single steps, and a build that finds all of them still packs and signs the APK. A job that only needs the finished file can take one from the default branch instead: `tandoor key` says without a build whether the inputs are the same. See [Reuse a finished APK](CI.md#reuse-a-finished-apk).

## Security

- **Only let trusted machines write.** The checksums find damage. They do not prove who made a result: whoever can write to the store or the server can put code into an app. Give pull requests from others read access at most.
- **The local action cache can contain executable worker classes.** A fresh debug job can use the worker compiled by a trusted seed job. Tandoor checks the engine, JDK, javac, release symbols, tool selection and ordered classpath bytes, then verifies the class files before restoring them. The HTTP cache never supplies or receives this entry. Release and cache-off builds use a separate worker directory.
- **A result can contain private code.** Class files, resources and compiler warnings are stored and uploaded in plain form. Protect the server like the source code. Signing keys, APKs and finished packages are never stored.
- **Credentials** are read from the environment only. Tandoor removes them from it before it starts anything, so compilers, tools and build files do not get them. Only Tandoor's own server process does. Messages contain neither credentials nor the address, and never quote the remote server's answer.
- **Redirects are never followed**, with or without a login. Loopback addresses are used without a proxy.

## Limits

- Another version of Tandoor, another JDK, operating system or processor finds nothing. Machines that share a server need the same `tandoor` binary.
- A result larger than 512 MiB is not kept.
- What a build finds in the rest of the store, such as a converted library or an `R.jar` snapshot from a build with the cache off, does not become an action. Build with an empty store to fill the cache completely.
- An entry evicted by one build is simply made again by the next.
- What the cache saves depends on the project and the network. See [the release restore below](#release-restores).

## Tests

From the repository, with `tandoor`, a JDK, the Android SDK, Clang with wasm32 support and Rust on hand:

```sh
python3 engine/tests/action_cache.py
python3 engine/tests/action_cache.py remote damage
```

[The fixture](tests/action_cache.py) builds in two checkouts and compares every output and the signed APK with a build without the cache. It damages entries, evicts them, edits and undoes sources, and runs against a local server that demands a login, redirects, fails or sends damaged data. Other fixtures that compare with a clean build set `TANDOOR_CACHE=off`, so that the clean build is one. Set `TANDOOR_CACHE=on` to run them with the cache.
