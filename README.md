# Kiln

Less waiting for Gradle on CI, without changing your build.

A new CI machine spends 40 to 110 seconds only setting Gradle up before it does any work on the Android apps tested here. Kiln does that once on the main branch, carries the result to the other machines, and skips the tasks a pull request cannot affect. When nothing is affected, Gradle does not start. The work itself is still done by your own Gradle, plugins and tasks.

## Try it on your project

Python 3.9 or later (3.11 to understand version catalogues), git, and a project on Gradle 8.6 or later. Your project is only read: measuring happens on a copy.

```sh
git clone THIS-REPOSITORY kiln
kiln/kiln doctor -p ~/work/my-app                                # what is in the way; takes a second, starts no Gradle
kiln/kiln spike  -p ~/work/my-app -- :app:assembleDebug          # setup time with and without Kiln, on a copy
kiln/kiln spike  -p ~/work/my-app --real -- testDebugUnitTest    # the same with real work; as long as several full runs
```

The results folder has a `REPORT.md` for you and a `share.json` with numbers only.

With an AI agent, open this repository next to yours and say: *"Follow the kiln-spike recipe on ~/work/my-app."* The recipes are in [AGENTS.md](AGENTS.md).

## Measured

@@TABLE@@

One 4-core Linux machine, simulating a new CI machine: clean checkout, no running Gradle, downloads and build cache in place. Fetching the saved setup (12 to 54 MB) is not included. The build cache was full, so Gradle was not redoing unchanged work either.

Kiln does **not** make these faster: changes to build files (Gradle has to set up again), compiling, and running the tests that are needed.

## Commands

| | |
|---|---|
| `kiln doctor` | lists what slows setup down or blocks Kiln |
| `kiln spike -- TASKS` | measures it on a copy |
| `kiln run --save -- TASKS` | on the main branch: run, and save the setup |
| `kiln run --base origin/main -- TASKS` | on a pull request: reuse the setup, skip what is not affected |
| `kiln run --base origin/main --shadow -- TASKS` | run everything and report what skipping would have hidden |
| `kiln affected --base origin/main -- TASKS` | is this job affected at all? Answers in milliseconds |
| `kiln replay -- TASKS` | what Kiln would have done for past changes |
| `kiln deps`, `deps users X`, `deps why A B`, `deps unused` | dependency questions from a snapshot |
| `kiln try PROJECT TASK` | an experiment for the edit loop: a build that stays open ([details](hold/README.md)) |

For CI, `action.yml` makes this repository a GitHub Action; the [CI recipe](.claude/skills/kiln-ci/SKILL.md) also covers other systems.

## How it stays right

- Gradle itself decides whether a saved setup still fits. If not, it sets up again, and Kiln chooses from the new task graph before any task starts.
- What runs: every task of a changed module, everything that waits for those, and everything they need. A changed version in a catalogue counts for the modules that name that library.
- A file Kiln cannot place, a changed Gradle plugin, build logic, a missing or damaged graph, an unknown base commit: everything runs.
- Root-project tasks and Konsist tests look at all modules without telling Gradle, so they run on every change.
- Tested with `tests/run.py`: after each of 12 kinds of edit, Kiln runs its selection, and then a full Gradle build must find nothing left to do. @@TESTS@@

Known limits are in [GAPS.md](GAPS.md). Please read them before planning around this.

## Safety

The saved setup can contain whatever build scripts read, including passwords. Gradle encrypts it with `GRADLE_ENCRYPTION_KEY`; Kiln refuses to save it without that key. Keep the key in your CI's secrets, and do not give it to pull requests from forks. Kiln sends nothing anywhere.
