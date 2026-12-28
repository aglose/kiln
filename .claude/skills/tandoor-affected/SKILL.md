---
name: tandoor-affected
description: Check and tune which tasks Tandoor skips. Use when Tandoor ran too much ("everything can be affected"), when shadow mode reported a failure it would have skipped, or before turning skipping on.
---
# Tune what gets skipped

Tandoor takes the task graph Gradle itself worked out. Changed files belong to modules; every task of a changed module, everything that waits for those, and everything they need will run. A file it cannot place means everything runs.

## It runs too much

1. `TANDOOR/tandoor replay -- COMMAND` shows the most common reasons over past changes. `replay` and `affected` need the same `--job` and `--store` as the run that saved the graph. If there is none: `tandoor run --save -- COMMAND` once.
2. Work from the top of the list. For each reason, find out who reads the file: search the build scripts, build logic and CI commands for its name.
   - Nobody in this job reads it (scripts for other jobs, store texts, screenshots): add it to `ignore` in `tandoor.json` in the project's root.
   - One module reads it: move it into that module.
   - Everything reads it: leave it.
3. The Gradle project is a folder of a larger repository: add what lies beside it to `ignore`, such as `"../backend/*"`.
4. "a build script that configures other modules": move that setup into a convention plugin.

```json
{ "ignore": ["fastlane/*", "scripts/release/*"], "everything": ["config/*"], "always": [":quality:repo-checks"] }
```

`always` names modules that count as changed on every change. `*` also matches `/`. `everything` wins over `ignore`. Never ignore a file you have not searched for, nor the workflow and action files this job itself uses.

## It would have skipped something it should not

A task depends on something Gradle does not know about. Typical: a test that reads another module's files, a screenshot test reading shared images, a lint rule file outside the modules, a task that looks through the whole repository (Konsist, licence checks).

1. Confirm: `TANDOOR/tandoor affected --base BASE --json -- COMMAND` lists the chosen tasks. Is the failed one missing?
2. Best fix: declare the input in the task (`inputs.dir(...)`) **and** list the folder under `everything` in `tandoor.json`, because Tandoor places files by module, not by declared input.
3. Tasks that look through the whole repository: Tandoor already runs root-project tasks and Konsist tests on every change. Name any other such module under `always`.

## Prove it

Pick five past pull requests that touch different things. For each, on a machine with a filled build cache: check out the version before it and run the full command; check out the version after it, run it with `tandoor run --base BEFORE`, then run the full command once more without Tandoor. That last run should have nothing left to do, apart from tasks that always run. Compare with the same last run on an unchanged checkout.
