# Shared source edits in Kotlin Multiplatform

[Hosted race results, ranges and every pair](kotlinconf/fragments.md)

## What blocks an incremental compile

A JVM class file does not say whether it came from `commonMain` or
`androidMain`. Giving a common source all the previous classes can make
an Android-only declaration resolve on an edit even though a clean
compile rejects it. Kotlin normally rebuilds the target if a non-leaf
source is dirty ([KT-62686](https://youtrack.jetbrains.com/issue/KT-62686)).
Tandoor also needs complete lookups and a snapshot for dependents.
The old one-string fast path requires a proof that every instruction
and reference is unchanged. Adding a composable call invalidates it.

For Kotlin 2.5.0, [the same-module work](https://youtrack.jetbrains.com/issue/KT-87490)
and [KT-86703](https://youtrack.jetbrains.com/issue/KT-86703) pair
incremental compilation with serialized fragment metadata. Gradle exposes
both as `kotlin.jvm.enableIncrementalCompilationOfCommonSources=true`.
See the [Gradle property](https://github.com/JetBrains/kotlin/blob/v2.5.0/libraries/tools/kotlin-gradle-plugin/src/common/kotlin/org/jetbrains/kotlin/gradle/plugin/PropertiesProvider.kt)
and [Kotlin task](https://github.com/JetBrains/kotlin/blob/v2.5.0/libraries/tools/kotlin-gradle-plugin/src/common/kotlin/org/jetbrains/kotlin/gradle/tasks/KotlinCompile.kt).
Shared sources get a view of declarations from their own fragments.
This does not solve cross-module invalidation or prove that arbitrary
compiler plugins produce the same classes on a partial compile.

After merging the Metro verification work, libraries applying Metro are
excluded. The fragment tests use Compose and serialization without Metro.
The [original restart check](../tests/kmp_restart.py) keeps Metro enabled
and still requires the checked string path across server restarts.

## Open issues checked on 31 December 2026

| Issue | Failure mode | Check |
|---|---|---|
| [KT-62686](https://youtrack.jetbrains.com/issue/KT-62686) | A shared file sees a platform declaration | Both builds must reject a new platform-only call. |
| [KT-93225](https://youtrack.jetbrains.com/issue/KT-93225) | False accidental override with an unchanged intermediate base | Change an inferred type used by a parent and child in different files. |
| [KT-93122](https://youtrack.jetbrains.com/issue/KT-93122) | False constructor mismatch on the outer class | Edit only the user of a nested class. |
| [KT-93466](https://youtrack.jetbrains.com/issue/KT-93466) | False constructor mismatch through another overload | Edit a caller of the string overload. |
| [KT-93467](https://youtrack.jetbrains.com/issue/KT-93467) | Moving an unchanged file loses its class or reports a redeclaration | Move a file in both directions and verify the class inventory. |
| [KT-89479](https://youtrack.jetbrains.com/issue/KT-89479) | Kotlin compares a common declaration twice | Exercise ABI invalidation and compare callers. Duplicate compiler work can remain. |
| [KT-89707](https://youtrack.jetbrains.com/issue/KT-89707) | Gradle repeats paths in change reports | Supply changes from a unique file map and check a single compiler step. Tandoor does not consume Gradle reports. |

The issue list is a snapshot of reported hazards, including reports
against later compiler builds. The 2.5.0 JVM worker reproduced the
accidental override and both constructor errors in a small mixed target
with Compose, serialization and Metro. Discarding the trial, removing its
compiler state and retrying with unknown changes matched a fresh full
compile in each case. The [test cases](../tests/kmp_fragments.py) compare the signed
APK and class tree with a fresh build after every successful edit.
An independent server compiles each control from an empty output tree
with the action cache disabled. Its JVM stays warm. The test checks
that each control reports a first compile for the shared module.

The same source sequence checks the complete ordered warning records,
including file, line, column, message, fix and duplicates. A new warning
forces a retry. A second edit in another file checks the pre-existing
warning, then a second warning is introduced and each is removed in
turn. Successful builds compare every warning, including D8 metadata
messages, after normalizing the two absolute output directories. A failed
platform access must give identical failures. If one build stopped before
dexing the independent leaf, only the leaf's exact metadata warning group
from the preceding clean build may differ.

The [first run with the combined cache tests](https://github.com/aglose/tandoor/actions/runs/53020866428)
matched clean classes and lookup bytes after an exact restore and a
subsequent statement. A Compose literal beside a callable delegate
matched the clean APK but fell back to whole compilation. The test
requires that this case leave no incremental graph. It checks the isolated
compiler separately with a method that directly returns a literal, then
removes the delegate and requires a fresh graph before a partial edit.

## How often are the source sets mixed?

On 31 December 2026 the GitHub repository search query
`topic:kotlin-multiplatform topic:android language:Kotlin archived:false fork:false`
returned the following first 20 repositories in descending star order.
For each pinned commit, count tracked Kotlin files matching
`[prefix/]src/{commonMain,androidMain,jvmMain}/**/*.kt` in the complete
Git tree. Group by the prefix before `src`. Only roots with common files
count. A mixed root contains at least one Android or JVM file alongside
common files. The Android column is the subset with Android files.
No projects were built for this survey.

Nineteen repositories had at least one mixed root and eighteen had an
Android one. Half of the common roots were mixed. They held 6,105 of
7,338 common files (83%). Android mixed roots held 5,581 (76%). These
counts describe potential exposure. They include libraries, examples
and fixtures, miss custom source layouts and do not establish compiler
versions, active targets, edit frequency or plugin eligibility. This is
a sample of popular KMP repositories, not an estimate for Android apps
in general.

| Repository at surveyed revision | Common roots | Mixed | Android | Common files | In mixed roots | In Android roots |
|---|---:|---:|---:|---:|---:|---:|
| [gkd-kit/gkd](https://github.com/gkd-kit/gkd/tree/301e7e0a2aeb6ede954dcb93dbf53e56ae45a57d) | 3 | 3 | 2 | 553 | 553 | 515 |
| [komi-store/komi-store](https://github.com/komi-store/komi-store/tree/4f690640804ba5520a8d646acb3d8deba3ff6b2a) | 34 | 6 | 5 | 1084 | 724 | 694 |
| [open-ani/animeko](https://github.com/open-ani/animeko/tree/097f6906a8abe377df79cca57d2f62bc3ee9edb5) | 56 | 34 | 22 | 1678 | 1288 | 1155 |
| [MetrolistGroup/Metrolist](https://github.com/MetrolistGroup/Metrolist/tree/2bf2b45d8fba9e1a4e6e7288dce3b2e0a4dee9d9) | 1 | 1 | 1 | 963 | 963 | 963 |
| [InsertKoinIO/koin](https://github.com/InsertKoinIO/koin/tree/992804d6198c38d23115a558eb062ec73b66a948) | 12 | 8 | 3 | 151 | 120 | 20 |
| [kizitonwose/Calendar](https://github.com/kizitonwose/Calendar/tree/c2711b3c7fdf027e9a6bad55be9a7d979a288699) | 2 | 2 | 2 | 67 | 67 | 67 |
| [mikepenz/AboutLibraries](https://github.com/mikepenz/AboutLibraries/tree/c9de97db8f9cde66fb951c5c59e884fa49f47837) | 6 | 4 | 4 | 59 | 41 | 41 |
| [Verlintas/NOIR](https://github.com/Verlintas/NOIR/tree/0651a5408fe23f4920b58927ef7e7bcc75ab68ca) | 1 | 1 | 0 | 13 | 13 | 0 |
| [apollographql/apollo-kotlin](https://github.com/apollographql/apollo-kotlin/tree/ce7030fd385fda06d9f74d9f914ffbc728d89668) | 19 | 10 | 3 | 239 | 205 | 61 |
| [Tencent-TDS/KuiklyUI](https://github.com/Tencent-TDS/KuiklyUI/tree/f8203316063bb4279fedaba0a13e7dbdc230f8f1) | 6 | 3 | 3 | 1374 | 1343 | 1343 |
| [JetBrains/kotlinconf-app](https://github.com/JetBrains/kotlinconf-app/tree/2e543d696f2916d1de652fd6df1772d370f7c65d) | 3 | 2 | 2 | 151 | 147 | 147 |
| [joreilly/PeopleInSpace](https://github.com/joreilly/PeopleInSpace/tree/cf43e8f5d972aabcf13f3853834ce4a5b568f52d) | 2 | 1 | 1 | 9 | 8 | 8 |
| [kosi-libs/Kodein](https://github.com/kosi-libs/Kodein/tree/8ef0da2757a8cbfb4ac0a83af501d80854eb4b89) | 7 | 4 | 2 | 55 | 50 | 6 |
| [oshai/kotlin-logging](https://github.com/oshai/kotlin-logging/tree/2bd9d45360addff6b753a4124b3c51e672f25f2e) | 1 | 1 | 1 | 18 | 18 | 18 |
| [arkivanov/Decompose](https://github.com/arkivanov/Decompose/tree/83babf42ef0e51cc4305f0ce92b9dab06e7ffb95) | 12 | 7 | 7 | 252 | 226 | 226 |
| [LouisCAD/Splitties](https://github.com/LouisCAD/Splitties/tree/1ed56ba2779f31dbf909509c955fce7b9768e208) | 7 | 4 | 3 | 17 | 14 | 10 |
| [Kotlin/kmp-production-sample](https://github.com/Kotlin/kmp-production-sample/tree/b0bed628366c46838bb40fb5107af3f987041162) | 1 | 0 | 0 | 17 | 0 | 0 |
| [mhss1/MyBrain](https://github.com/mhss1/MyBrain/tree/36b27267989aedaaf9826b37215c0520adb8d76a) | 32 | 14 | 14 | 468 | 234 | 234 |
| [SimonSchubert/LinuxCommandLibrary](https://github.com/SimonSchubert/LinuxCommandLibrary/tree/e59785817e5523c81497b24892a8a2d06e56b553) | 4 | 2 | 2 | 100 | 70 | 70 |
| [Foso/Ktorfit](https://github.com/Foso/Ktorfit/tree/effac779aafaa92bf9ac597ce289920f4338611e) | 9 | 2 | 1 | 70 | 21 | 3 |
| Total | 218 | 109 | 78 | 7338 | 6105 | 5581 |
