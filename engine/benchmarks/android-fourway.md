# Android app against Gradle and Bazel, first local screen

1 January 2027, Tandoor at `d5344ca`, [the shared 45-module app](../tests/android_fourway/README.md), five rounds, medians in seconds. Apple silicon Mac with 12 cores, JDK 21, four threads or jobs for every tool. Buck2 has its own adapter and is not in this table.

| Job | Tandoor | Gradle, 6 GiB heap | Gradle, Kotlin daemon | Bazel | Tandoor / fastest other |
|---|---:|---:|---:|---:|---:|
| Clean build | 14.094 | 17.053 | 19.685 | 29.826 | 0.83 |
| Test | 0.769 | 1.140 | 1.157 | 1.557 | 0.67 |
| Middle signature | 0.926 | 1.536 | 1.714 | 10.809 | 0.60 |
| Compose string | 0.831 | 1.477 | 1.550 | 3.982 | 0.56 |
| App signature | 0.509 | 0.974 | 0.968 | 5.119 | 0.53 |
| Low signature | 0.577 | 1.251 | 1.477 | 17.245 | 0.46 |
| App string | 0.379 | 0.854 | 0.976 | 7.184 | 0.44 |
| Undo | 0.319 | 0.819 | 0.851 | 6.238 | 0.39 |
| Middle string | 0.280 | 0.757 | 0.863 | 6.152 | 0.37 |
| Manifest | 0.310 | 0.869 | 0.860 | 1.806 | 0.36 |
| Low string | 0.283 | 0.854 | 0.930 | 5.590 | 0.33 |
| Branch return | 0.290 | 0.910 | 0.989 | 5.536 | 0.32 |
| New resource | 0.273 | 0.955 | 0.971 | 7.659 | 0.29 |
| Resource value | 0.179 | 0.813 | 0.920 | 1.376 | 0.22 |
| Unchanged | 0.044 | 0.657 | 0.683 | 0.261 | 0.17 |
| Restart | 0.387 | 4.376 | 4.183 | 7.357 | 0.09 |

**No median is a loss. Two single rounds are:** in round 3 Gradle won the clean build (16.012 s against 17.202 s) and the Compose string (1.469 s against 1.564 s).

**This is a screen, not a claim.** Other work ran on the Mac during the race: the one-minute load was 13 to 54 on 12 cores, and round 3 had the highest. The clean build's lead is smaller than the spread of its rounds (11.6 to 17.2 s). Repeat it on a quiet hosted runner with the workflow *Android four-way race*.

## Configurations

* **All:** Kotlin 2.5.0 with the Compose plugin, the same 74 libraries by SHA-256 (Gradle resolves them itself, to the same 72 runtime versions), debug APK with v2 signature, daemons and workers warm, no remote, disk or build cache. Incremental outputs stay.
* **Tandoor:** `build :app --locked --offline`, `TANDOOR_CACHE=off`, D8 of Android Gradle plugin 9.5.3.
* **Gradle 9.9.4, Android plugin 9.5.3:** daemon, parallel projects, configuration cache, incremental Kotlin, `--offline`. File watching is off: with it, edits were missed on this Mac and the old APK came back, and builds took as long.
* **Bazel 9.4.0, rules_android 0.8.3, rules_kotlin 2.5.0**, official rules only: ABI jars without private classes and debug information, pruned transitive dependencies, multiplex workers for Kotlin, resources, desugaring and dexing, incremental dexing, no sandbox, only `//app:app.apk` as the target. `--watchfs` missed edits. The Build Tools API compilation and C1-only tools were no faster.

## Where Bazel's time goes

In a profile of an app string (4.9 s, tuning run), Kotlin took 0.9 s, sorting all dex files into shards 1.0 s and merging the changed shard 2.5 s. These two start a new JVM each time: in rules_android 0.8.3 `DexFileSplitter` and `DexFileMerger` are no persistent workers. rules_kotlin always compiles a whole module, and a changed signature recompiles every module that lists the changed one.

## Not equal, not proven

* Bazel's APK has the native library of one processor, the others have all four, so Bazel does a little less.
* `clean` for Bazel deletes the outputs of the 45 modules but keeps converted libraries and the Android tools, as the other tools do. `bazel clean` would delete those too.
* [`bazel mobile-install`](https://bazel.build/docs/mobile-install) is Bazel's documented fast path for edits. It deploys to a device and does not make a complete APK, so it is not measured.
* Modules have nine files each. Larger modules favour tools that compile part of a module, smaller ones those that do not.
