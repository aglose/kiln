---
name: tandoor-rollback
description: Turn Tandoor off quickly, for one job or completely. Use when a build that uses Tandoor fails, behaves oddly, or someone wants to go back to plain Gradle.
---
# Go back to plain Gradle

Tandoor changes no build files, so there is nothing to convert back.

- **One run:** take the Gradle command after `--` and run it with `./gradlew`.
- **One job:** write `./gradlew` where it says `tandoorw`, or replace the Tandoor step with `./gradlew COMMAND`.
- **Only the skipping:** remove `skip: true` (or `--base`), or set `shadow: true`.
- **Only the warm Gradle:** remove `warm: true` (or `TANDOOR_WARM`). The next save on the main branch leaves it out; older caches still have it until you delete them.
- **Only the carried setup:** remove `GRADLE_ENCRYPTION_KEY` from the step, or delete the saved folder.
- **Everything:** remove the steps, `tandoor.json`, and the `.gradle/tandoor` folder in the project.

First find out whether Tandoor is the cause: run the same command at the same commit with plain Gradle on a clean checkout. If that fails too, it is not Tandoor. If it does not, keep the log of the failing run and its `--report` file before removing anything.
