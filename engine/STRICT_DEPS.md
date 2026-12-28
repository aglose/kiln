# Restrict a module’s compile classpath

Try `strictDeps true` in one module whose Kotlin or Java compiler sees many external libraries.

```
androidLibrary {
  namespace "example.feature"
  strictDeps true
  dependencies {
    implementation [:projects.shared, "example:Bridge:1"]
  }
}
```

Run `tandoor lock` for the target and review the two lists for the module in `tandoor.lock`. The normal `[compile]` list keeps Gradle’s resolved order and remains the basis for import comparison. The extra `[strictCompile]` list shows what Kotlin and javac will receive. Setting `strictDeps false`, the default, restores the ordinary classpath. Changing the setting requires a new lock and invalidates previous compilation results.

## Which dependencies stay visible

- Tandoor keeps direct dependencies, local files, and dependencies exported by project modules through `api` or `compileOnlyApi`. Project `implementation` entries are already private with the default setting.
- Tandoor also follows explicit `java-api` exports from Gradle Module Metadata and follows redirects to their selected artifacts.
- A Maven POM’s compile scope cannot distinguish public API from an implementation detail. Strict mode stops at a resolved POM artifact. A dependency of that artifact is visible only if a direct declaration or another exported path reaches it.

Resolution still considers the full graph for version selection, substitutions, excludes and conflict resolution. Runtime packaging, lint, KSP, kapt, processor discovery, unit tests, test fixtures and the module’s `src/androidTest` compilation keep their regular lists. The Kotlin compiler and its plugins, javac and its annotation processors see the reduced compile inputs. A separate `androidTest` module may opt in for its own main sources.

## Troubleshoot and verify

If `example:Bridge:1` depends on `example:Hidden:1` and the module uses `Hidden`, declare `"example:Hidden:1"` in the module’s `dependencies.implementation`. Re-export it with `api` when callers need its types. A compiler failure includes a sample of omitted dependencies and the file to edit. A missing dependency can also appear in a superclass, an annotation or generated code.

Build the same target before and after enabling the option. Compare outputs and test results. Compiler plugins that scan the classpath or source code that relies on overloads from transitive libraries can change behavior even when compilation succeeds. Keep the default for those modules until their dependencies are explicit.

The [Android fixture](tests/strict_deps.py) measures the classpath seen by the app’s Kotlin compiler. On the fixture, enabling strict mode reduced the seven local Maven JARs to five and the ordered classpath snapshots from eleven to nine. The APK stayed byte-identical. After adding a needed transitive dependency directly and editing a source, the incremental APK matched an offline clean build. This fixture measures classpath size. Timing and heap effects depend on the application.
