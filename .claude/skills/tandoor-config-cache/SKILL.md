---
name: tandoor-config-cache
description: Find and fix what stops Gradle's configuration cache from being stored or reused, one problem at a time. Use when a Tandoor spike says the setup was not reused, when Gradle prints "configuration cache cannot be reused because", or when a project has the configuration cache off.
---
# Make the setup reusable

Tandoor carries Gradle's configuration cache from the main branch to other machines. Two things stop it: Gradle cannot **store** it (configuration cache problems), or something it read has **another value** next time.

Work on a branch. One problem, one commit.

## The loop

1. `./gradlew COMMAND --dry-run --configuration-cache` twice. The second run should print `Reusing configuration cache`.
2. If the first run lists problems, open the report it links to and take the problem with the most occurrences.
3. If the second run says `cannot be reused because REASON`, take that reason.
4. Find the cause (table below), make the smallest fix, and run step 1 again.
5. When it is reused, run the command for real twice, the first time with `--rerun-tasks` on a small part of the build. A dry run does not execute task actions, where some problems only show up.
6. `TANDOOR/tandoor spike -- COMMAND` confirms it on a clean checkout, which is stricter than running twice in one folder.

## What the message means

| Message | Usual cause | Fix |
|---|---|---|
| `file X has changed`, X is a build file | A real change to the build | Nothing to fix |
| `an input to task ':build-logic:...' has changed` on a clean checkout | Outputs of the build logic were not there | Tandoor saves them. If it still happens, that build's `build` folder is somewhere unusual: report it |
| `environment variable X has changed` | A build script reads a CI variable | Read it in a task, with `providers.environmentVariable("X")` connected to a task property |
| `system property X has changed` | The same with `-D` | The same with `providers.systemProperty` |
| `the set of Gradle properties has changed` | A `-P` value differs per run, before Gradle 9.1 | Pass it only to release jobs, or upgrade to 9.1 |
| `a build logic input of type 'X' has changed` | A value source returns something new each run: git commit, time, version code | Let only the task that writes it into the app read it, or return a fixed value outside release builds |
| `init script ... has changed` | A CI tool adds an init script | Make it the same on every run, and use it on main too |
| `Gradle user home directory has changed` / `JVM has changed` | Machines differ | Same paths and the same JDK build on every machine |
| `invocation of 'Task.project' at execution time` | A task reads the project while it runs | Take the value into a `val` or a task property before `doLast`; `project.exec` becomes an injected `ExecOperations` |
| `registration of listener on 'Gradle.buildFinished'` | A build listener | A build service, or a Flow action |
| `external process started` | git or a script during configuration | `providers.exec { }` |

## When the cause is a plugin

1. Find the plugin: the report names the class or the task.
2. Look at its release notes for configuration cache support and upgrade, one minor version at a time.
3. If there is none, mark only its tasks: `tasks.withType(X).configureEach { notCompatibleWithConfigurationCache("reason") }`. Jobs that do not run them keep the benefit.
4. If it is applied everywhere but needed by one job, apply it only when a property asks for it.
5. If it is your company's plugin, fix it there: the table above covers most cases.

Never set `org.gradle.configuration-cache.problems=warn` in CI: a reused setup can then be silently wrong.

Stop and ask before removing a plugin, changing what a release build contains, or upgrading the Android Gradle plugin or Kotlin.
