# Tandoor test kit

Find out in one command whether Tandoor makes your project's rebuilds faster.

Tandoor is a prototype. It keeps one build of your project open between edits and re-runs only what an edit affects. It runs on top of your project's own Gradle and plugins. It does not replace Gradle, and it is for measuring only: don't ship anything built with it.

## Run it

You need Python 3.9 or newer, a project that already builds with `./gradlew`, and macOS or Linux (on Windows, use WSL).

First, see whether Tandoor can hold your project open. This edits nothing:

    python3 tandoor-try.py ~/work/my-app :app:assembleDebug --check

Then time it:

    python3 tandoor-try.py ~/work/my-app :app:assembleDebug

It picks two source files that are committed often, in different modules. To choose your own, name them after the task:

    cd ~/work/my-app
    python3 ~/tandoor-try/tandoor-try.py . :app:assembleDebug feature/a/src/main/kotlin/A.kt core/src/main/kotlin/B.kt

Put a file that few modules depend on first and one that many depend on second. File paths are relative to the folder you run the command from. Anything after `--` goes to Gradle, for example `-- -Pflavor=internal`.

It tells you roughly how long the rest will take after the first few builds. Close other heavy programs, and don't edit the project while it runs.

## What you get

A table comparing `./gradlew`, `./gradlew -t` and Tandoor, from saving the file to a finished build. Tandoor's times include finding the changed files itself. There are three kinds of edit:

- **File A** and **file B**: a function returns a different value. Modules that depend on the file don't need rebuilding.
- **Signature**: a public function in the last file gets a new name. Gradle then also looks at every module that uses that one.

Nothing in your project calls the added function, so an edit that breaks its callers takes longer than any of these, with or without Tandoor.

After the affected-only builds, plain Gradle checks whether any work was missed and names it if so. It checks after the last edit of each kind, not after every edit.

Results go to `tandoor-results` in your home folder. `share.json` holds only numbers and versions, so that is the one to share. Everything else there contains names and paths from your project.

## What it does to your project

- It adds one small function to each of the two files, changes it for every build, and puts the files back exactly as they were. Ctrl-C puts them back too. If the run is killed outright, use `python3 tandoor-try.py --undo RESULTS-FOLDER`.
- It builds into your normal build folders, as `./gradlew` does.
- It turns the build cache and build scans off for its own builds, for every method, so the comparison is fair and nothing goes to a shared cache.
- The kit itself sends nothing anywhere. Your build still does whatever it normally does, such as downloading dependencies or company reporting, and it does so for every timed build, usually several dozen.
- It only ends the Gradle commands it started. Those can use a Gradle background process you already had running, as any `./gradlew` command does.

If this is a work project, check that you may run outside code on it. The kit is small enough to read: `tandoor-try.py`, `tandoor.init.gradle` and `src/tandoor/Walk.java`. `build-jar.sh` rebuilds the jar from that source.

## What it has been tried on

- Gradle 8.5, 8.6, 8.7, 8.9, 8.11.1, 8.14.3, 9.0.0, 9.3.1, 9.7.0 and 9.9.4: the same 29 checks on a small test project pass on each.
- This kit, start to finish, on two versions of Thunderbird for Android: one on Gradle 8.14.3 and one on 9.7.0.
- Earlier versions of the same prototype on Element X, DuckDuckGo and a fourth Android app, on Gradle 9.8 and 9.9.
- Small builds that join repositories sitting side by side.

What to expect: Tandoor saves the time Gradle spends around the compiling, not the compiling itself. The more of your wait is compiling, the less it saves.

Not tried: macOS, Windows, and company plugins such as Develocity. Memory use is not measured.

## If it stops

It says why. The usual reasons:

- **The project setup changed.** Something rewrites a build file during the build, or you edited one. Tandoor has to start again after that.
- **Tandoor can't see the file.** It sits behind a linked folder or outside every module. Name another one.
- **A plugin uses a part of Gradle the prototype can't re-run.** The task is named in the message.
- **The file you named isn't compiled by that task.** Name another one.
