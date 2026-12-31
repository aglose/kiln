# Tandoor for Gradle CI

[Back to Tandoor](../README.md) · [Standalone engine CI](../engine/CI.md) · [Safety](#safety)

On the [projects measured here](#measured), fresh CI runners spent 17 to 58 seconds configuring Gradle. Tandoor saves that configuration on the main branch and restores it on other runners. Your Gradle wrapper, plugins and tasks still do the work. If you opt into task selection, a pull request that affects nothing can skip Gradle entirely.

## Try it on your project

You need Python 3.9 or later (3.11 to understand version catalogues), git, and a project on Gradle 8.6 or later. Your project is only read: measuring happens on a copy. The build runs as it does on your machine; set `CI=1` yourself to measure its CI settings, but then it may also fill a shared cache or publish scans, as CI does.

```sh
git clone https://github.com/aglose/tandoor
tandoor/tandoor doctor -p ~/work/my-app                                # what is in the way; takes a second, starts no Gradle
tandoor/tandoor spike  -p ~/work/my-app -- :app:assembleDebug          # setup time with and without Tandoor, on a copy
tandoor/tandoor spike  -p ~/work/my-app --real -- testDebugUnitTest    # the same with real work; as long as several full runs
```

The results folder has a `REPORT.md` for you and a `share.json` with numbers only.

For an agent-led evaluation, follow the [spike recipe](../.claude/skills/tandoor-spike/SKILL.md) in [AGENTS.md](../AGENTS.md).

## Use it in CI

Enable the [Gradle configuration cache](https://docs.gradle.org/current/userguide/configuration_cache.html) for this command first. Match the checkout path, Gradle user home and JDK across runners. Read [Safety](#safety) before sharing a cache. The examples pin the commit that introduced the Tandoor names. The older `v0.1.0` tag provides `kilnw`.

```yaml
- uses: aglose/tandoor@c13f2f5742acb86e7df0046f1ee3634c31a3370a  # after checkout
  with: { job: unit-tests, encryption-key: "${{ secrets.GRADLE_ENCRYPTION_KEY }}" }
- uses: gradle/actions/setup-gradle@v6
  with: { cache-cleanup: never }
- run: tandoorw testDebugUnitTest --continue   # was ./gradlew
```

`tandoorw` takes the place of `./gradlew`: same arguments, same result, every task runs. If anything is wrong with Tandoor, it runs plain Gradle. The main branch must run the same command, or [`tandoor prepare`](../.claude/skills/tandoor-tools/SKILL.md) it. Skipping is a separate step you turn on per job; the [CI recipe](../.claude/skills/tandoor-ci/SKILL.md) goes through it, also for CI systems other than GitHub.

### Faster still: a warm Gradle

With `warm: true` the main branch also starts a Gradle, lets it set the job up 16 times so that Java has compiled what it needs, and saves the running process. Other machines bring that process back instead of starting Gradle. Everything else stays the same: Gradle checks the saved setup, and runs the tasks.

```yaml
- uses: aglose/tandoor@c13f2f5742acb86e7df0046f1ee3634c31a3370a
  with: { job: unit-tests, warm: true, encryption-key: "${{ secrets.GRADLE_ENCRYPTION_KEY }}" }
- uses: actions/setup-java@v5
  with: { distribution: zulu, java-version: 21, java-package: jdk+crac }   # a JDK that can save a running process
```

The machines may have different processors, as GitHub's do: the saved process only uses what every x86-64 server with AVX2 has. Elsewhere, set `TANDOOR_WARM=true`. It needs Linux, Gradle 8.14 or later, `zstd` and `openssl`. It costs the main branch 20 to 100 seconds each time the setup changes, and 50 to 190 MB of cache per job. If the process does not fit (another Gradle version, JDK, `PATH`, Java options or language) or does not come back, Gradle starts the normal way. While the main branch warms up, no task runs, and no other Gradle command may work in that checkout. A build that does something whenever it ends, such as sending a build scan or a message, would do it 16 times more: Tandoor then saves no warm Gradle, unless the command has `--no-scan` or you set `TANDOOR_WARM_REPEAT=true`. The file holds **the whole environment of the run that saved it**, so the rule under [Safety](#safety) matters even more; Tandoor encrypts and signs it with the same key.

## With greenlight, axiom and apksim

They work unchanged. In their jobs Tandoor only carries the setup over and skips nothing.

| | What to change |
|---|---|
| [greenlight](https://github.com/aglose/greenlight) | nothing for `greenlight check`; `tandoorw` for the lint hand-off |
| [axiom](https://github.com/aglose/axiom), mode `pr` | `gradle-command: tandoorw`, and one `tandoor prepare` line on the main branch |
| [apksim](https://github.com/aglose/apksim) | `tandoorw` for the command that builds the APKs |

Details and traps, such as passwords that only the main branch has: [tandoor-tools](../.claude/skills/tandoor-tools/SKILL.md).

## Measured

Only getting Gradle ready (`--dry-run`), with and without Tandoor:

| Project and command | Gradle | Tandoor | Tandoor, nothing affected |
|---|---|---|---|
| DuckDuckGo `:app:assemblePlayDebug` | 57.9 s | 10.4 s | 0.4 s |
| Element X `:app:assembleFdroidDebug` | 38.1 s | 11.2 s | 0.8 s |
| Thunderbird `:app-thunderbird:assembleFossDebug` | 36.7 s | 10.5 s | 0.7 s |
| A Kotlin Multiplatform app, Gradle 9.9, isolated projects, `testAndroidHostTest` | 17.0 s | 6.1 s | 0.2 s |

The whole command, with a filled build cache (the second of two runs each): Element X 68.8 s and 38.8 s, Thunderbird 52.0 s and 31.4 s. So the gain is the setup, and the work takes as long as before.

One 4-core Linux machine, simulating a new CI machine: clean checkout, no running Gradle, downloads in place. Middle of three runs. Fetching the saved setup (5 to 48 MB before compression) is not included.

With a [warm Gradle](#faster-still-a-warm-gradle), measured the same way (average of two runs, including decrypting and unpacking, but not fetching):

| Project and job | Gradle | Tandoor | Tandoor, warm | To fetch |
|---|---|---|---|---|
| DuckDuckGo, unit tests | 109.9 s | 15.1 s | 4.0 s | 102 MB |
| DuckDuckGo, lint | 128.7 s | 17.8 s | 6.2 s | 179 MB |
| DuckDuckGo, Android tests | 75.9 s | 10.7 s | 2.2 s | 83 MB |
| The Kotlin Multiplatform app, five CI jobs | 19.6 to 21.7 s | 7.8 to 8.9 s | 1.1 to 1.6 s | about 53 MB |

On GitHub's own machines, DuckDuckGo's unit tests, from an empty machine to the first task, with installing Java. Six machines, each did all four ways in different orders; averages:

| | Tandoor's steps | Install Java | Restore Gradle's downloads (1 GB) | Set up | Together |
|---|---|---|---|---|---|
| Gradle, with setup-gradle | | 0.2 s | 11.3 s | 72.5 s | 84.1 s |
| Tandoor with a warm Gradle, actions/cache | 0.5 s | 7.1 s | 12.6 s | 3.0 s | 23.2 s |
| The same with [`aglose/tandoor/restore`](../.claude/skills/tandoor-ci/SKILL.md) | 0.5 s | 7.2 s | 5.7 s | 3.1 s | 16.4 s |
| The same, restored in the background | 1.6 s | 10.3 s | 0.1 s | 3.0 s | 14.9 s |

A warm Gradle needs a JDK that GitHub's machines do not have, so it is downloaded; the usual one is already there. In the background, the two downloads slow each other down. The machines differ (71 to 94 s for Gradle, 12.5 to 16.2 s for the last way). In an earlier measurement the restore was no faster on one machine out of six.

A full Android build of that app without a build cache took 280 and 282 s with Gradle, and 276 and 258 s with a warm Gradle, with the same 24,750 files as a result: where the work takes minutes, the setup hardly matters.

Tandoor does **not** make these faster: changes to build files (Gradle has to set up again), compiling, and running the tests that are needed.

## Commands

| | |
|---|---|
| `tandoor doctor` | lists what slows setup down or blocks Tandoor |
| `tandoor spike -- TASKS` | measures it on a copy |
| `tandoorw ARGS` | in place of `./gradlew ARGS`: reuse the setup, run everything |
| `tandoor run --save -- TASKS` | on the main branch: run, and save the setup |
| `tandoor prepare -- TASKS` | save the setup of a command only pull requests run, without doing its work |
| `tandoor run --base origin/main -- TASKS` | on a pull request: reuse the setup, skip what is not affected |
| `tandoor run --base origin/main --shadow -- TASKS` | run everything and report what skipping would have hidden |
| `tandoor affected --base origin/main -- TASKS` | is this job affected at all? Answers in milliseconds |
| `tandoor replay -- TASKS` | what Tandoor would have done for past changes |
| `tandoor deps`, `deps users X`, `deps why A B`, `deps unused` | dependency questions from a snapshot |
| `tandoor try PROJECT TASK` | an experiment for the edit loop: a build that stays open ([details](../hold/README.md)) |

`tandoor.json` in the project's root is optional. Every list also works per job:

```json
{ "ignore": ["pull.log"], "jobs": { "lint": { "keep": ["lintDebug"], "everything": ["config/greenlight/*"], "hide-env": ["GITHUB_*"] } } }
```

`ignore`: files no build reads. `everything`: files that make every task run. `always`: modules that always count as changed. `keep`: tasks that are never skipped. `hide-env`: variables the build does not get.

## How it stays right

- Gradle itself decides whether a saved setup still fits. If not, it sets up again, and Tandoor chooses from the new task graph before any task starts.
- What runs: every task of a changed module, everything that waits for those, and everything they need. A changed version in a catalogue counts for the modules that name that library.
- A file Tandoor cannot place, a changed Gradle plugin, build logic, a missing or damaged graph, an unknown base commit: everything runs.
- Root-project tasks and Konsist tests look at all modules without telling Gradle, so they run on every change.
- Tested with `tests/run.py`: after each of 18 kinds of edit, Tandoor runs its selection, and then a full Gradle build must find nothing left to do. All checks pass on Gradle 8.6, 8.7, 8.14.3, 9.0.0, 9.3.1, 9.7.0 and 9.9.4.

Known limits are in [GAPS.md](../GAPS.md). Please read them before planning around this.

## Safety

The saved setup can contain whatever build scripts read, including passwords. **Save only from a run that sees nothing your pull requests may not see**: `tandoor doctor` lists the secrets it recognises, but no finding is no proof: compare the `env` of both runs yourself. Gradle encrypts it with `GRADLE_ENCRYPTION_KEY`; Tandoor refuses to save it without that key. Keep the key in your CI's secrets, and do not give it to pull requests from forks. With `warm`, everything in the environment of the saving run and in its `~/.gradle/gradle.properties` is in the file as well, whether or not the build reads it. After a secret was in there by mistake: replace the secret, and delete the caches. Tandoor sends nothing anywhere.

## Upgrading from Kiln

Update Git remotes and GitHub Actions references to `aglose/tandoor`. Existing release
tags still contain their original commands. Use a revision that includes the rename
for `tandoor` and `tandoorw`. The old Gradle launcher names still forward to them.
Replace `KILN_` settings with `TANDOOR_`. The new names take precedence.

For native projects, stop the old server and start from a clean Git checkout. Run
`python3 /path/to/tandoor/scripts/migrate-kiln.py` at the project root to preview
tracked project file renames, then repeat with `--apply`. Review and stage the
renames before using `--reverse --apply` to undo them. Update script paths,
ignored files and explicit references separately. Keep the old cache for rollback.
Expect a cold first build in the new namespace. Run a locked build before switching CI.

## Licence

[Apache 2.0](../LICENSE)
