# Share Kotlin sources across a subset of targets

A [KMP library](KMP.md) can have multiple intermediate source sets. For example, the KotlinConf app shares one set across its non-web targets and a second across non-Android targets. This example models the Android, JVM and iOS part of that graph.

```xdl
kmpLibrary {
  android { namespace "sample.shared", compileSdk 36, minSdk 24 }
  jvm { java 17 }
  iosSimulatorArm64 {}
  iosArm64 {}

  customSourceSets [
    nonAndroidMain: { dependsOn ["commonMain"] },
    nonWebMain: {
      dependsOn ["commonMain"]
      implementation ["org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2"]
    },
  ]
  jvmMain { dependsOn ["commonMain", "nonWebMain", "nonAndroidMain"] }
  iosMain { dependsOn ["appleMain", "nonWebMain", "nonAndroidMain"] }
  androidMain { dependsOn ["commonMain", "nonWebMain"] }
}
```

Put sources in `src/nonWebMain/kotlin` and `src/nonAndroidMain/kotlin`. Each target gets the source directories and dependencies reachable from its own leaf. Tandoor visits shared ancestors once. In this example an edit to `nonAndroidMain` affects JVM and iOS. Android can reuse its previous result. A shared set can introduce an `expect` that its children implement or supply an `actual` for a parent declaration.

## Rules

- `dependsOn` specifies **all direct parents**. Omit the property on a built-in set to keep its default parents. Keep `appleMain` in the list for `iosMain` to preserve the Apple and native sources.
- Give custom sets a new identifier ending in `Main` or `Test`. Each must be reachable from a declared target. All paths must lead to `commonMain` or `commonTest` respectively. Cycles, duplicate edges, unknown parents and cross-platform edges such as `jvmMain` depending on `iosMain` fail validation.
- Use `api`, `implementation`, `compileOnly` and `runtimeOnly` directly on a set or under `dependencies`. Test-only sets follow the same rules. For example, add `sharedTest: { dependsOn ["commonTest"] }` to the map and declare `jvmTest { dependsOn ["sharedTest"] }`.
- A custom source set does not introduce a new compilation target. Web targets and custom platform names remain outside the supported target list.

## Migration and verification

`tandoor import` reads the direct parents reported by Gradle. `tandoor check --gradle` compares the effective source graph for every target, including test sources. An earlier comparison becomes stale if that graph changes.

Run `python3 -u engine/tests/kmp_hierarchy.py` from the repository root with Tandoor on PATH, JDK 21, Android SDK 36 and `GRADLE` set to Gradle 9.9.4's executable. The fixture compiles a JVM JAR with Gradle, imports the graph, checks which classes land in Tandoor's JAR and AAR, compares incremental and clean outputs, and checks that an altered model fails. With Kotlin/Native 2.4.21 on Apple silicon it also checks the iOS simulator KLIB.
