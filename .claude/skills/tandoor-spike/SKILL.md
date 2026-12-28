---
name: tandoor-spike
description: Try Tandoor on a Gradle or Android project for the first time and report whether it is worth porting. Use when someone asks to test, spike, evaluate or measure Tandoor on a repository.
---
# Spike Tandoor on a project

Goal: in one sitting, a measured answer to "is this worth porting, and what is in the way?" The project itself is not changed: everything runs on a copy.

You need: the project as a git checkout that builds on this machine, Python 3.9 or later (3.11 for version catalogues), about twice the project's size in free disk, and about 5 minutes per command (longer with `--real`). `TANDOOR` below is the folder this file's repository is in.

1. **Look.** `TANDOOR/tandoor doctor -p PROJECT`. It reads files only. If it prints STOP, report that and end here.
2. **Pick commands.** Doctor lists the Gradle commands in the CI files and what starts them. Choose the pull-request job people wait for most, and one unit-test or lint job. Several steps of one job are separate commands: spike the slowest. COMMAND below is what comes after `./gradlew`, without `./gradlew`. Extra arguments (`-I`, `--no-scan`) go there too; environment variables are set as usual before `tandoor`. Check that a unit-test command covers the app: with flavours, `testDebugUnitTest` leaves out modules that only have tasks like `testFossDebugUnitTest`. Look at what the CI job sets up first (JDK, a copied `gradle.properties`) and use the same. Replace CI variables such as `${{ ... }}` with the values a pull request has. Leave out release, signing, publishing and device jobs.
3. **Measure setup.** `TANDOOR/tandoor spike -p PROJECT --out NEW-FOLDER -- COMMAND`. Close other heavy programs first. Do it for each command, one after the other, never at the same time. It first runs plain Gradle on the copy; if that fails, it says why and stops. Past changes are read from the main branch; `--ref BRANCH` picks another.
4. **Read `REPORT.md`** in the results folder:
   - "The saved setup was reused": the main thing works here.
   - "NOT reused: REASON": go to the tandoor-config-cache skill with that reason, fix it on a branch, commit there, and run the spike again.
   - A failed run: open the named log and read from "What went wrong". `Configuration cache problems` also leads to the tandoor-config-cache skill.
5. **Measure real work**, only if step 3 looks good and there is time: add `--real`. The first run fills the build cache and can take as long as a full build.

6. **Other tools.** If the project uses greenlight, axiom or apksim, or a later CI step reads files the Gradle command made, read the tandoor-tools skill before proposing to skip anything.

## Is it worth porting?

A rule of thumb, not a law. Yes, when the setup was reused and the time saved is at least a tenth of the job, in at least half of the past changes. Not yet, when it was not reused: the work is then the configuration cache, and that is worth estimating separately. No, when most changes touch build files.

## Report to the person

Use the numbers from REPORT.md, never estimates. Say, in this order: time per new machine with and without Tandoor; what share of past changes would have reused the setup, needed only part of the work, or started nothing; what is known to block the other jobs (doctor's findings; say which jobs were not tried); what to do first. Also say what was not tested. If Tandoor was slower or not reused, say that first.

`share.json` holds numbers only. REPORT.md and the logs hold file and module names: ask before sending them anywhere.

## Stop and ask when

- a step needs credentials, a licence, or a change on a branch other people use;
- plain Gradle fails on the copy but works in the project (often an untracked file: name it);
- the same blocker is still there after two attempts.
