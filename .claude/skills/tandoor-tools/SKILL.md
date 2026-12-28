---
name: tandoor-tools
description: Use Tandoor next to greenlight, axiom or apksim, or next to any CI step that reads files Gradle made (APKs, classes, reports). Use when a project has a greenlight.toml, an axiom or apksim step in CI, or before turning on skipping in a job.
---
# Tandoor next to other tools

One rule covers all of them: **these tools decide what to check or test. Next to them Tandoor only carries Gradle's setup over, and skips nothing.** That is the default of the action, of `tandoorw` and of `tandoor run` without `--base`. A skipped task leaves no APK, no classes and no report, and the next tool then fails or, worse, reads "deleted".

`tandoorw` takes the place of `./gradlew`, with the same arguments. One setup step per job, then change that word:

```yaml
- uses: aglose/tandoor@COMMIT
  with: { job: device-tests, encryption-key: "${{ secrets.GRADLE_ENCRYPTION_KEY }}" }
- uses: gradle/actions/setup-gradle@v6
  with: { cache-cleanup: never }            # keep the project's other inputs
- run: tandoorw :app:assembleDebug :app:assembleDebugAndroidTest --stacktrace      # was ./gradlew
```

## Before anything: which secrets does the saving run see?

The saved setup holds what the build scripts read, and pull requests can open it. **The run that saves must see only what pull requests see.** Typical trap: a build cache password that may write on main and only read on pull requests. It also stops reuse, because Gradle sees another value. `tandoor doctor` lists the ones it recognises; no finding is no proof, so compare the `env` of both runs yourself. With `warm: true` this goes for every variable of the job, whether or not the build reads it, and for `~/.gradle/gradle.properties`. For those jobs put `save: prepare` on the setup step, so that only `tandoor prepare` saves, and make this the last step, with the values a pull request has:

```yaml
- if: github.ref == 'refs/heads/main'
  env: { BUILD_CACHE_PUSH: false, BUILD_CACHE_PASSWORD: "${{ secrets.BUILD_CACHE_READER }}" }
  run: tandoor prepare --job NAME -- THE SAME COMMAND
```

`tandoor prepare` saves the setup of a command without doing its work. It costs one Gradle setup when the build files changed, and a few seconds otherwise. No other Gradle may run in that checkout meanwhile.

## greenlight

- `greenlight check`, `fix`, `baseline`: no Gradle, nothing to do. Do not wrap them.
- Lint hand-off (`greenlight rules --lint-handoff . --output FILE`, then `lintDebug -I FILE`): use `tandoorw`. FILE must have the same path on every machine; `$RUNNER_TEMP/...` is fine with `tandoorw`, because the shell fills it in. In the action's `tasks` input shell variables are not filled in; write `${{ runner.temp }}`.
- Pin an exact greenlight release: another version writes another file, and the setup is made again.
- To skip on that job, hand the command to the action (`id: tandoor`, `tasks: ...`, `skip: true`; see tandoor-ci). Then `lintDebug` may not run and there is no report. Then guard the gate: `if: ${{ !contains(fromJSON(steps.tandoor.outputs.skipped), ':app:lintDebug') }}`, and leave `--strict` off. Not skipping is simpler.
- `greenlight model` stays on plain Gradle. Its own cache already covers it.

## axiom

- Mode `pr`: add `gradle-command: tandoorw`. Nothing else changes. Tandoor never skips a command that has axiom's export task in it, even when told to.
- The main branch usually runs another command (the recording one), so the setup pull requests need is never saved. Put `save: prepare` on the setup step and add this after the recording, with the same `env` and the same three values as the `pr` step:

  ```yaml
  - run: tandoor prepare --job NAME --axiom-compile="$AXIOM_COMPILE" --axiom-export="$AXIOM_EXPORT" --axiom-gradle-args="--stacktrace"
  ```

  The axiom release must be the same on both sides. When it does not fit, Tandoor prints both command lines.
- **axiom 0.6 to 0.11 reads the whole environment while Gradle sets up**, so every new run number discards the setup. Until axiom changes that, hide what differs per run, on both sides: `hide-env: GITHUB_* ACTIONS_* RUNNER_* !RUNNER_OS INVOCATION_ID JOURNAL_STREAM SYSTEMD_EXEC_PID MEMORY_PRESSURE_* ImageVersion SGX_AESM_ADDR HCA_*`. First check that no build script reads one of these. If the log then says `environment variable 'X' has changed`, add X. Version 0.4.3 is not affected.
- Modes `promote` and `apksim-promote`: leave on `./gradlew`. Their paths differ on every run.
- `scoped-prep`: leave it off, because it changes the command line per pull request.
- Do not put `tandoor affected` in front of an axiom job: axiom also reruns tests that failed before.
- If the project follows axiom's own guide for caching the configuration, take that step out. Only one of them may own `.gradle/configuration-cache`.

## apksim

- It needs the APKs of every module, also of those the change does not touch: use `tandoorw` for the `assemble...` command, no skipping.
- apksim's workflow is often a reusable one: `GRADLE_ENCRYPTION_KEY` must be declared under its `secrets:` and passed by the caller. Without it the job is green but nothing is reused, and Tandoor says so.
- Scripts that build two commits, such as a launch comparison or a before-and-after preview, stay on `./gradlew`.
- Not using axiom, and want to skip the whole device job when nothing is affected? After the setup step (checkout with `fetch-depth: 2`):

  ```yaml
  - id: gate
    if: github.event_name == 'pull_request'
    run: tandoor affected --job device-tests --base HEAD^1 --github affected -- THE SAME COMMAND
  ```

  Put `if: steps.gate.outputs.affected != 'false'` on the `tandoorw` step and on the steps after it. All APKs are then built, or none.

## Check it

1. Main branch run: `tandoor: setup saved for other machines`.
2. Pull request that changes one source file: `Gradle's setup was reused`, and the tool after it does the same as before. Compare the number of tests selected and run with a run without Tandoor.
3. Pull request that breaks a test: it must fail.
