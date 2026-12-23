---
name: kiln-ci
description: Add Kiln to a project's CI, one job at a time, starting in shadow mode. Use after a spike shows the setup is reused, or when someone asks to port CI jobs to Kiln.
---
# Port CI to Kiln

Order matters: first carry the setup over, then watch in shadow mode, only then skip work. Open a pull request per step, never push to the main branch.

## Before the first job

- A secret `GRADLE_ENCRYPTION_KEY` in the CI system, made with `openssl rand -base64 16`. Ask the person to create it; do not print it or put it in a file. The saved setup can contain passwords that build scripts read, so it must be encrypted and must not be shared with pull requests from forks.
- Every machine for one job has the same checkout path, Gradle user home path and JDK.
- The Gradle user home is already cached (setup-gradle does this). Kiln does not carry downloads; it checks that they are there and otherwise lets Gradle work normally.
- The configuration cache is on in `gradle.properties`, or `--configuration-cache` is part of the command. Kiln does not turn it on.
- The kind of job: build, unit tests, lint, static analysis. Leave out release, signing and publishing jobs.

- No later step reads what this command makes, or skipping stays off for it. With greenlight, axiom or apksim in the job, use the kiln-tools skill.
- Secrets: the run that saves must see only what pull requests see. `kiln doctor` lists the ones it recognises; compare the `env` of both runs yourself as well. The kiln-tools skill has the way around it.

## GitHub Actions

```yaml
- uses: actions/checkout@v6
- uses: aglose/kiln@COMMIT          # here, because it fetches the saved setup while the next steps run
  with: { job: unit-tests, encryption-key: "${{ secrets.GRADLE_ENCRYPTION_KEY }}" }
- uses: actions/setup-java@v5
  with: { distribution: temurin, java-version: 21 }
- uses: gradle/actions/setup-gradle@v6
  with: { cache-cleanup: never }    # its cleanup removes files the saved setup expects
- run: kilnw testDebugUnitTest --continue        # was ./gradlew
```

If your organisation only allows listed actions, allow `actions/cache` and `actions/github-script` too: Kiln uses both.

While the Kiln repository is private, only repositories of the same owner can use it as an action, and only after its Settings > Actions > General > Access allows them. Elsewhere, make it public, keep a copy under that owner, or check it into the project and write `uses: ./path/to/kiln`.

### Gradle's downloads, faster

With Kiln, bringing back Gradle's downloads is what a job waits for longest. `aglose/kiln/restore` reads the entries of `actions/cache`, several times as fast. It takes the place of setup-gradle, so the main branch has to save the entry itself:

```yaml
- uses: actions/checkout@v6
- uses: aglose/kiln@COMMIT
  with: { job: unit-tests, encryption-key: "${{ secrets.GRADLE_ENCRYPTION_KEY }}" }
- id: downloads
  uses: aglose/kiln/restore@COMMIT
  with:
    path: ~/.gradle
    key: gradle-unit-tests-${{ hashFiles('**/gradle-wrapper.properties', '**/*.versions.toml', '**/*.gradle', '**/*.gradle.kts') }}
    restore-keys: ${{ github.ref_name != 'main' && 'gradle-unit-tests-' || '' }}   # main starts empty when a version changes, so the entry does not grow for ever
    background: true                # setup-java runs meanwhile. Only when every Gradle command of the job is kilnw
- uses: actions/setup-java@v5
  with: { distribution: temurin, java-version: 21 }
- run: kilnw testDebugUnitTest --continue
- if: github.ref_name == 'main' && steps.downloads.outputs.cache-hit != 'true'
  run: |                            # nothing may write there while it is packed
    ./gradlew --stop; for i in $(seq 50); do pgrep -f GradleDaemon > /dev/null || break; sleep 0.2; done
    rm -rf ~/.gradle/daemon ~/.gradle/caches/build-cache-*
- if: github.ref_name == 'main' && steps.downloads.outputs.cache-hit != 'true'
  uses: actions/cache/save@v5
  with: { path: ~/.gradle, key: "${{ steps.downloads.outputs.cache-primary-key }}" }
```

`path` must be the same text in both steps. If the project uses Gradle's own build cache in `~/.gradle`, and not a remote one, keep setup-gradle or leave `build-cache-*` in the entry. GitHub keeps 10 GB per repository unless you pay for more: one entry for several jobs is fine if one job on the main branch downloads what all of them need. Compare the times of a few real runs before and after.

Give `job` another value in every matrix entry, and use one such step per job. To watch or skip, hand the command to the action instead. That step then runs Gradle itself, so it takes the place of the `kilnw` line, **after** setup-java and setup-gradle. It also needs `fetch-depth: 2` on the checkout (`HEAD^1` is what a pull request is compared with):

```yaml
# checkout, setup-java and setup-gradle come first
- id: kiln
  uses: aglose/kiln@COMMIT
  with:
    job: unit-tests
    tasks: testDebugUnitTest --continue
    encryption-key: ${{ secrets.GRADLE_ENCRYPTION_KEY }}
    shadow: true                    # step 2 below; in step 3 it becomes skip: true
```

Outputs: `affected`, `skipped`, `reused`. The workflow must also run on pushes to the main branch: that run saves the setup. It is the default branch unless you set `main:`. Do not give the checkout step a `ref`: Kiln compares with the first parent of the pull request's merge commit. Never use the action on pull-request code under `pull_request_target`, `issue_comment` or `workflow_run`. A reusable workflow gets no secret by itself: declare `GRADLE_ENCRYPTION_KEY` there and pass it on.

## Any other CI

1. Put this repository on the machine at a fixed path and version.
2. Restore a folder, `KILN_STORE`, from the CI system's cache (newest from the main branch).
3. Pull requests: `kiln run --job NAME -- COMMAND`, or set `KILN_JOB` and call `kilnw`. Add `--base origin/main` only to skip; the checkout must then reach the commit where the branch started.
4. Main branch: `kiln run --job NAME --save -- COMMAND`, then put `KILN_STORE` back in the cache.
5. Set `CI=1`, `GRADLE_ENCRYPTION_KEY`, and the same command text in both: another command is another job.

To avoid even starting a machine: a small first job runs `kiln affected --job NAME --base ... --github OUTPUT -- COMMAND` with the same store, and the real job depends on its answer.

## Steps

1. **Setup only.** `kilnw`, or the action without `skip`. Check in the log of a pull request: `Gradle's setup was reused`. If not, the reason is printed; use the kiln-config-cache skill.
2. **Shadow.** `shadow: true`. Everything still runs. Collect at least 50 pull requests. Any line `SHADOW: ... failed tasks would have been skipped` means Kiln would have hidden a failure: use the kiln-affected skill before going on.
3. **Skip.** Only if no later step reads the files: `skip: true` instead of `shadow`. Keep the full job on the main branch and every night, so anything missed is found within a day.

4. **A warm Gradle**, optional, when reuse has worked for a while. Change the JDK step of the jobs to `distribution: zulu, java-package: jdk+crac` (main branch and pull requests alike) and set `warm: true`. First check which secrets the main branch's job has in its environment: all of them end up in the encrypted file. If a pull request may not have them, use `save: prepare` with a `kiln prepare` step that does not get them. The log then says `a warm Gradle was saved as well`, and on a pull request the report has `"warm": true`.

Report the times before and after from real runs, with the number of runs.
