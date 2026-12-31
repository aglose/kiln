# KotlinConf middle statement edits with Metro

## Decision

Keep whole compilation. On both hosted runners, a partial compile produced
all 794 files of the shared Kotlin output tree byte for byte and emitted
no diagnostics. It nevertheless lost 77 lookup records in two unchanged
Android sources on **each** edit. The trial was always discarded before
indexing, caching, dexing or packaging. No partial result is usable as
a speed measurement for an APK build.

## Reproduction

Use KotlinConf `2e543d696f2916d1de652fd6df1772d370f7c65d` and Tandoor
`3daadb3ff3635cf7efaf1d7529b1311a713ca357` (combined KMP fragment and D8
warning changes). [First probe](https://github.com/aglose/tandoor/actions/runs/53026720195)
built the control and [instrumented engine](https://github.com/aglose/tandoor/commit/0df1ba8ef77b8355a5a60d9e8ac3cfe5219ae099).
The [second probe](https://github.com/aglose/tandoor/actions/runs/53031102282)
reused the same binaries and added intermediate controls.

Each runner exercised the first six structural changes of the local race.
Warm the app with a fresh edit after restarting, then insert statements in
two app files, add two app functions, and insert statements in the plain and
annotated common files of `:app:shared`. In both arms use
`tandoor build :app:androidApp --variant debug --locked --json --offline`.
Gradle uses the project's heap with common-source IC enabled, the fastest
previously measured Gradle setting for these edits. These are individual
diagnostic sessions in fixed order. The second runner interleaved clean
controls after changes four, five and six. Do not combine these into a
performance claim.

| Probe | Common edit | Gradle IC s | 25% budget s | Control s | Kotlin in control s | Trial alone s | Trial plus whole retry, wall s | Peak MiB, Gradle / control / probe |
|---|---|---:|---:|---:|---:|---:|---:|---|
| First | Plain | 8.06 | 2.01 | 14.34 | 13.86 | 4.84 | 17.45 | 2407 / 1601 / 1874 |
| First | Annotated | 5.74 | 1.44 | 7.38 | 6.94 | 1.80 | 8.53 | 2609 / 2095 / 2201 |
| Second | Plain | 10.11 | 2.53 | 17.77 | 17.05 | 5.99 | 22.07 | 2369 / 1606 / 1907 |
| Second | Annotated | 6.97 | 1.74 | 10.33 | 9.72 | 2.77 | 11.10 | 2612 / 2045 / 2205 |

## Why two unchanged files were insufficient

Both probes added the two smallest unchanged common sources without
annotations or paired declarations to the compiler's changed set. Kotlin
reported reads for 27 sources on the trial and 119 on the whole retry.
Even with those extra sources, the trial omitted 38 reads from
`AndroidLocalNotificationService.kt` and 39 from `AndroidBindings.kt`.
These included Compose tracing, composable lambda helpers and serialization
encoders and decoders. Neither Android row gained a read. Comparing the two
whole compilations before and after the edit showed just five new reads in
the edited file, for `CharSequence`, string addition and three scopes for
`trim`.

Of the 121 source rows, two had no hashes (`PushNotificationConstants.kt`
and `URLs.kt`). The 97 nonempty common rows shared zero hashes. The eleven
nonempty Android rows shared 89. Kotlin 2.5.0's
`Fir2IrPluginContext.recordLookupsWithoutSpecificFile` visits the files of
the IR fragment. The Build Tools API tracker reports the file, scope, kind
and name without a marker for the origin of each read. The common witnesses
could not establish which Android reads the full compiler would retain.
Restoring every previously shared Android read could also preserve ordinary
reads after they cease to be used. There is no proof for generated binding
changes or their undo from this experiment.

The second probe compared the forced whole retry with the original whole
control across independent trees. Equal-length roots kept generated sources
in the same sort order relative to project sources. After substituting the
roots, both binary lookup indexes matched in full, as did the class trees,
warning records and signed APKs. The first comparison used roots with
opposite sort orders, so its binary index comparison was inconclusive.

## Clean checks

On the second runner the control's signed APK matched an empty-output
`--once` build with the action cache off immediately after edits four,
five and six. Production Kotlin classes and DEX files matched. The warm
tree additionally held host test outputs. Both probes failed their final
signed check after the first Gradle build on that runner. All 1,024 ZIP
entries and their order still matched in the second probe.

The [signing check](https://github.com/aglose/tandoor/actions/runs/53034673189/job/164219292173)
reused the original control binary and matched source and output path
lengths. It kept the signing environment fixed, including
`XDG_CONFIG_HOME=$HOME/.config`. Initially neither debug keystore existed
and there were no regular files under the XDG AVD directory. Tandoor
created `$HOME/.android/debug.keystore`. The warm and fresh APKs after
the six edits both had SHA-256
`723be5e8eb54f4efb5ae43809e348d3e50d8d8a18cafc7eb8cce84011552ff56`.

Gradle created `$HOME/.config/.android/debug.keystore` and left the first
file unchanged. Tandoor prefers an existing XDG keystore. Two subsequent
clean Tandoor builds used a different verified signing certificate and
both had SHA-256
`34d26d1f3f33e90c29057adac89277e696454457289ca3e864b0811963dee86c`.
All bytes outside the APK signing block matched after correcting the ZIP
directory offset for the removed block. Every production class tree, DEX
file and binary lookup index matched. For the actual race keep the stock
order that warms Gradle before Tandoor, then compare the full signed APKs.

Five of 1,033 ordered warnings differed between the pinned warm and fresh
builds. The first difference was a D8 Kotlin metadata warning with different
stack frames for worker execution. This revision predates the follow-up to
#142. The probes did not validate that follow-up.
