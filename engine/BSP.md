# Connect an editor

`tandoor bsp` is a [Build Server Protocol](https://build-server-protocol.github.io/) 2.1 server. An editor that speaks the protocol gets the modules, their sources and class paths from Tandoor, compiles and tests with it and shows its errors. Gradle is not involved.

## Set it up

You need `tandoor`, a JDK, the Android SDK for Android modules, and a project with `tandoor.xdl` files. In the project's root:

```sh
tandoor bsp install         # writes .bsp/tandoor.json
```

The file holds the absolute path of the `tandoor` that wrote it, so each person writes their own. Add `.bsp/` to `.gitignore`, and install again after moving the binary. `--output FILE` writes elsewhere. `--variant NAME`, `--offline` and `--locked` are kept in the file for each start:

```sh
tandoor bsp install --variant demoDebug
```

Leave out `--locked` and `--offline` for the first connection. It resolves the libraries that `tandoor.lock` does not have yet, also those of the tests, and writes them there. Commit that file.

Then connect:

| Editor | How |
|---|---|
| IntelliJ IDEA | Install JetBrains' plugin for the Build Server Protocol and open the folder as a BSP project |
| Android Studio | The same, if the plugin supports your Studio version. Check this first |
| Metals (VS Code, Vim, Emacs and others) | Open the folder, run "Switch build server" and choose `tandoor`. Metals itself is made for Scala and Java; Kotlin files need another extension |
| Any other client | Start the `argv` in `.bsp/tandoor.json` in the project's root and talk to its standard input and output |

Only the protocol is tested, by [a client of our own](tests/bsp.py). No editor is part of the tests, so expect differences between them.

An editor started from the dock often does not see your shell's `JAVA_HOME` and `ANDROID_HOME`. `sdk.dir` in `local.properties` gives Tandoor the SDK in any case.

## What is supported

| Request | Answer |
|---|---|
| `build/initialize`, `build/initialized`, `build/shutdown`, `build/exit` | The usual start and end |
| `workspace/buildTargets` | One target for each module, `:m@test` for its tests on this computer and `:m@testFixtures` for its fixtures |
| `workspace/reload` | Reads the build files again. `buildTarget/didChange` says what is different |
| `buildTarget/sources` | The source folders of the variant. Generated ones, such as BuildConfig, view and data binding, KSP, kapt and AIDL, are marked `generated` |
| `buildTarget/resources` | Android resources, assets and Java resources |
| `buildTarget/inverseSources` | The targets that a file belongs to |
| `buildTarget/dependencyModules` | The locked libraries with their JAR or AAR |
| `buildTarget/dependencySources` | The `-sources.jar` if Gradle's cache on this machine has one, else the library itself |
| `buildTarget/javacOptions` | Options, class path and class folder |
| `buildTarget/compile` | Compiles the targets and what they use. Errors and warnings come as `build/publishDiagnostics` |
| `buildTarget/test` | Runs `:m@test` targets as `tandoor test` does. `arguments` takes `--only NAME`, `--again` and `--define NAME=VALUE` |

Compile and test use the same steps and the same `.tandoor` folder as `tandoor build` and `tandoor test`. Work done in the editor is not done again in the terminal. If both run at once, one waits for the other.

## Current limits

- One variant at a time. To see another, install with `--variant` and connect again.
- Generated sources and the `R` classes are there after the first compile. `R` is a JAR on the class path, not a source folder.
- Compile makes class files, not APKs. Use `tandoor build` or `tandoor run` for those. There is no run, debug or clean request.
- On-device tests (`src/androidTest`) and asset packs are no targets.
- Requests are answered one after the other. An editor can cancel one that waits, not one that has begun.
- Connecting writes `tandoor.lock` if the build files ask for other libraries, and adds those for the tests. With `--locked` it never does: an outdated lock is an error, and without test libraries in it the test targets are left out.
- Tandoor does not download source JARs.
- Compose Previews and the Android views of an editor, such as the layout editor, build variants and device manager integration, need more than this protocol has. They are not supported.
