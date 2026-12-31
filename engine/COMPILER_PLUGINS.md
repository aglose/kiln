# Kotlin compiler plugins

Use `compilerPlugins` in a module's `tandoor.xdl` for a plugin that runs inside the Kotlin compiler. For example, with Kotlin 2.3.0 this opens classes annotated with either of two annotations.

```
jvmLibrary {
  compilerPlugins [
    {
      id "org.jetbrains.kotlin.allopen"
      dep "org.jetbrains.kotlin:kotlin-allopen-compiler-plugin-embeddable:2.3.0"
      options ["annotation=sample.Open", "annotation=sample.Service"]
    },
  ]
}
```

Use the compiler's plugin ID and the artifact built for the embeddable compiler. Gradle's wrapper plugin has separate coordinates. Choose exactly one source for each ID.

- `dep` takes Maven coordinates with a version or a versioned catalog entry such as `:libs.compiler.plugin`. Tandoor resolves each plugin's runtime dependencies separately from application dependencies.
- `jar` takes the module-relative path to a self-contained JAR. For example, `{ id "com.example.check", jar "tools/check.jar" }`.

Use `options` for the part after `-P plugin:<id>:`. Tandoor keeps their order, including repeated names. Use the existing dedicated settings for Compose, serialization, Parcelize, Metro and kapt. Additional plugins follow the built-in compiler plugins in declaration order.

Set `testsOnly true` on a plugin to load it only during unit and native
test compilation. The default is false. For example, the
[KotlinConf test fixture](tests/kotlinconf_tests.py) uses the Power-Assert
compiler plugin with six assertion functions. Declare the plugin's runtime
support library in test dependencies. Gradle import reports a gap if it
cannot verify this scope.

## Lock and verify

Only use trusted plugins. They execute with the build's permissions. Run `tandoor lock` and review the JAR checksums in `tandoor.lock`. Commit the lock and any local JARs. In CI, run `tandoor build --locked`. A changed local JAR requires a new lock. Changing an option invalidates compilation without requiring dependency resolution.

Tandoor uses these plugins for the module's Kotlin sources, tests and kapt stubs. A plugin may inspect classes or other source files without telling Kotlin which symbols it used. Tandoor therefore recompiles the module's Kotlin sources together on source or classpath changes. An unchanged compile can still be skipped. Use plugins whose outputs depend only on the compilation inputs and the supplied option values. A changed file that an option names, alone or in a list, runs the plugin again. Tandoor does not track environment variables read by a plugin or files it writes anywhere but in the compiler output and in the folders below.

## Declare what a plugin writes

Some plugins write more than classes, such as a report for each module. Name the options that take a folder in `outputs`, and leave them out of `options`:

```
compilerPlugins [{
  id "com.example.report"
  jar "tools/report.jar"
  options ["enabled=true"]
  outputs ["reportDir"]
}]
```

Tandoor adds `reportDir=<folder>` after the options. The folder is `.tandoor/<variant>/<module>/plugins/<plugin ID>/reportDir`. It is empty before every compile that runs, exists even if the plugin writes nothing, and is made again if somebody deletes it. Stubs for kapt have theirs in `plugins-kapt`, and Kotlin/Native has them next to its library.

`outputs` is also a promise: the plugin writes only classes and into these folders, and reads only the compiler's inputs and files that its options name. Say `outputs []` for a plugin that writes only classes. With this promise the [action cache](CACHE.md) may keep the module's Kotlin compilation and restore classes and folders byte for byte. The key has the plugin's JARs, its options and the content of the files that they name.

Tandoor never keeps the compilation if

- any active plugin of the module has no `outputs`,
- an option names a folder, a file that does not exist or an address, because the plugin could read something there that the key does not have, or
- a class or a file that the plugin wrote contains the path of the project, its output, the store, Gradle's home or the JDK.

## Import from Gradle

`tandoor import` recognizes standard AllOpen and NoArg wrappers. It checks the selected compiler JARs against the locked bytes, including support libraries, and compares plugin IDs and ordered options. Gradle has its own folder for an option in `outputs`, so only its name has to be there. An unknown Gradle wrapper can do more than configure the compiler and may still cause an import gap. Check those extra tasks or transformations separately. With `TANDOOR_STRICT_IMPORT=1`, changing options or relocking different plugin bytes requires a new successful import.
