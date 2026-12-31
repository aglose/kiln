# Kotlin compile JARs

An ordinary Kotlin JVM or Android library writes `abi.jar` beside its
`kotlin/` class directory. A Kotlin consumer can start once this JAR and its
Kotlin snapshot are ready. Both paths share a single Kotlin snapshot of the
original classes. Tandoor schedules the processor index separately, so it can
overlap the next compilation. Kotlin still finishes code generation
before publishing the JAR. There is no second compiler invocation or JVM.

Tandoor uses the metadata reader and ASM in the project's locked Kotlin compiler.
This needs no extra download, lock entry or XDL setting. The worker walks
the entire class output, including files untouched by incremental compilation,
in sorted order. It replaces ordinary method bodies with throwing stubs and
keeps declarations, annotations, constants and module metadata. Classes with
inline functions or accessors keep their complete bytecode, as do nested,
local, multifile and unrecognized classes. Edits in those classes can therefore
change the JAR even when the public API stays the same.

Only plain Kotlin compilation uses this shortcut. Mixed Java sources, tests,
fixtures, friend paths, extra compiler arguments, plugins such as Compose,
Parcelize and Metro, and processors such as KSP and kapt use full classes.
The full class index and Java compilation still precede runtime consumers,
including dexing, shrinking, tests and packaging. Compile JARs are never
published or packaged.

An unchanged JAR digest lets an otherwise unchanged caller skip even the
Kotlin name comparison. For a changed JAR Tandoor compares Kotlin snapshots and
recorded lookups as usual, including inline body changes. `tandoor why :lib`
reports an unchanged dependency JAR or the lookup evidence. A missing or
damaged JAR invalidates its producer.

With a release `tandoor` on PATH, run `python3 engine/tests/abi_pipelining.py`
to check edits and undos against clean builds. Add `--benchmark` to run
the same four-module workload on older and newer binaries. It times
`tandoor build --locked --offline --json`, discards one warmup edit and reports
the median of seven private body edits. Worker RSS samples are taken after
each build and can miss transient peaks.

## Declarations before classes

A module whose only Kotlin is the accessors that Tandoor generated for its
Compose resources also has an `abi.jar`. All Kotlin consumers use it, also those
with Compose, Metro or serialization. Its own tests use the classes.

In a first `--once` build with at least four threads this JAR comes before the
classes. Tandoor compiles a copy of the accessors in which the value of each
`by lazy` property is `null`, and makes the JAR from that. The consumers start,
and the real accessors compile beside them. The step `declarations check` then
makes the JAR again from the real classes. Both must have the same bytes.

If they differ, or if the copy does not compile, the real JAR takes its place
and all consumers that saw the other one are compiled again. If a consumer fails
before the check, Tandoor finishes the check first, so an error is only reported
if the declarations were right. Java, KSP, kapt, dexing, shrinking, tests and
packaging always wait for the real classes. A server, a tree that was built
before, fewer threads and assembling several device tests together use the usual
order, with the same JAR.

Other modules keep the usual order. Kotlin 2.5.0 has `-Xheader-mode`, but it
leaves out private members. That changes the metadata of a class with a private
constructor property, and what Compose thinks of its stability. The serialization
plugin fails with it. `python3 engine/tests/early_declarations.py` covers clean
builds in both orders, wrong and broken declarations, an error in a consumer, and
edits.
