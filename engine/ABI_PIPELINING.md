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
