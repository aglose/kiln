# What is missing for an easy port

In the order they are likely to matter on a large Android monorepo.

1. **A changed build file still means a full Gradle setup.** In the last 300 changes of Element X, 38% touched one, and Kiln does not make those faster. Loading only the needed modules was tried and removed: in all three test apps the root project names every module, so nothing could be left out. Getting past this needs setup results that can be reused per module, which Gradle does not offer for running tasks.
2. **The configuration cache has to work first.** Kiln carries that cache; it cannot create one for a project whose plugins do not support it. This is where most of the porting work is. There is a recipe, but no automatic fixer.
3. **Company plugins and secrets.** What build scripts read lands in the saved setup, so the run that saves must see only what pull requests see. `kiln doctor` recognises common cases, not all. **Company plugins are untested.** Internal convention plugins, Develocity, internal mirrors, code owners and signing plugins can each read something that differs per machine. With `warm`, the file also holds the whole environment of the saving run, and what is in its `~/.gradle/gradle.properties`, whether or not the build reads it.
4. **It has hardly run on a real CI service.** One job of one large project was measured on GitHub, setup only. For the rest, new machines were simulated: clean checkout, no running Gradle, downloads in place. `action.yml` runs on GitHub only for the small project in `example/`, in this repository's own workflow. The time to fetch the saved setup (5 to 48 MB here, before compression) is only in the numbers from GitHub.
5. **Gradle does not support moving its configuration cache between machines.** It works on the versions tested, needs the same paths and JDK everywhere, and a Gradle release could break it. Kiln then falls back to a normal setup.
   The warm Gradle goes further: it uses internals of Gradle (tested on 8.14 to 9.9) and the CRaC feature of Azul's JDK. A release of either can end it, and then Gradle starts the normal way.
6. **Reads that Gradle does not know about.** If a test reads another module's files without declaring it, Kiln cannot know. Tasks of the root project and Konsist tests always run for this reason; anything else has to be found in shadow mode.
7. **Size.** The largest build tried has 363 modules, and the only build made of several builds is the small test project.
8. **Downloads are not carried.** Keep using what you have for the Gradle user home and the build cache.
9. **Dependency analysis is only partly covered.** `kiln deps` answers who uses what, and why, from a snapshot. Its list of unused dependencies is a hint from reading the sources; it does not replace `buildHealth`.
10. **macOS and Windows are untested.**
11. **It is not a replacement for Gradle.** The plugins, tasks and compilers are still Gradle's. That is also why nothing has to be converted.
