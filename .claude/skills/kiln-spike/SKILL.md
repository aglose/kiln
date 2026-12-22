---
name: kiln-spike
description: Try Kiln on a Gradle or Android project for the first time and report whether it is worth porting. Use when someone asks to test, spike, evaluate or measure Kiln on a repository.
---
# Spike Kiln on a project

Goal: in one sitting, a measured answer to "is this worth porting, and what is in the way?" The project itself is not changed: everything runs on a copy.

You need: the project as a git checkout that builds on this machine, Python 3.9 or later (3.11 for version catalogues), about twice the project's size in free disk. `KILN` below is the folder this file's repository is in.

1. **Look.** `KILN/kiln doctor -p PROJECT`. It reads files only. If it prints STOP, report that and end here.
2. **Pick commands.** From the CI commands doctor lists, choose the pull-request job people wait for most, and one unit-test or lint job. Replace CI variables such as `${{ ... }}` with the values a pull request has. Leave out release, signing, publishing and device jobs.
3. **Baseline.** Run the first command once in the project with `--dry-run`. If plain Gradle fails, stop: fix that or choose another command. Kiln cannot help a build that does not work.
4. **Measure setup.** `KILN/kiln spike -p PROJECT --out NEW-FOLDER -- COMMAND`. Close other heavy programs first. Do it for each command, one after the other, never at the same time.
5. **Read `REPORT.md`** in the results folder:
   - "The saved setup was reused": the main thing works here.
   - "NOT reused: REASON": go to the kiln-config-cache skill with that reason, fix it on a branch, commit there, and run the spike again.
   - A failed run: open the named log and read from "What went wrong". `Configuration cache problems` also leads to the kiln-config-cache skill.
6. **Measure real work**, only if step 4 looks good and there is time: add `--real`. The first run fills the build cache and can take as long as a full build.

## Report to the person

Use the numbers from REPORT.md, never estimates. Say, in this order: time per new machine with and without Kiln; what share of past changes would have reused the setup, needed only part of the work, or started nothing; what blocks each remaining job; what to do first. Also say what was not tested. If Kiln was slower or not reused, say that first.

`share.json` holds numbers only. REPORT.md and the logs hold file and module names: ask before sending them anywhere.

## Stop and ask when

- a step needs credentials, a licence, or a change on a branch other people use;
- plain Gradle fails on the copy but works in the project (often an untracked file: name it);
- the same blocker is still there after two attempts.
