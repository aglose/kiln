# Explain a build

Ask about a module immediately after a build. This works for both applications and libraries.

```sh
tandoor build :app --variant playDebug
tandoor why :app
tandoor why :common-utils --variant playDebug --json
```

`tandoor why` reads the recorded decisions without starting Java, resolving libraries or evaluating build files. It describes the last `tandoor build` or `tandoor run` in this output directory. Edits since then do not change the explanation. Use `--variant` to check that the report is for the expected variant. A standalone JVM build uses `main`.

Each step that did work has the same reason as in `tandoor build --steps`. For a Kotlin dependency change, Tandoor can also show the before and after ABI snapshot IDs and a hash of one name that the module looked up. These IDs come from the compiler's comparison of the dependency classpath. The snapshot IDs refer to one changed input. The matched name can come from anywhere in that classpath. If the lookup history is incomplete, Tandoor reports that it recompiled conservatively.

A module can skip Kotlin compilation even when a dependency changed. Look for an unchanged ABI, no changed names, or changed names that the module never looked up. For Java, Tandoor reports changes to class signatures and whether the compiler could skip work. Skipped steps appear only when a comparison supplied evidence. An unchanged build can have an empty step list.

With `--json`, the result includes `module`, `targets`, `variant`, `finished` (Unix seconds), `status` and `steps`. Each step includes `step`, `ran` and `why`.

| Status | Meaning |
|---|---|
| `ran` | At least one step for this module reported work. |
| `skipped` | The module was in the build plan and no step for it reported work. |
| `not_planned` | The build knew this module but did not need it for the requested targets. |

An unknown module, a different variant, or a missing or unreadable report fails the command. Tandoor clears the old report when it starts the next build and writes a new one atomically after success. An interrupted or failed build leaves no report. A build whose input files changed while it ran also leaves no report. The report lives in `.tandoor/why.json`, or in the directory selected by `TANDOOR_OUT`. Keep that directory specific to one project.

## Inspect direct Kotlin readers

```sh
TANDOOR_LOOKUP_SHADOW=1 tandoor build :app
tandoor why :app --json
```

Use this after a dependency edit. When Kotlin compares classpaths for a module whose sources stayed the same, the Kotlin step can include a `lookup_prediction` object. The engine builds a reverse index from the previous compilation's per-file lookup records and keeps it with the module's lookup history. A new compilation invalidates both.

- `directReaders` lists sources that looked up at least one changed name. A lookup can include an unsuccessful search.
- `unknown` lists files without reliable tracking. A known empty set is distinct from an unknown set.
- `sources` counts all records. Missing or damaged history produces `{"unavailable":true}`.

Paths are project-relative. Generated paths use `@out/` and external paths get opaque labels. Predictions describe direct matches only. Kotlin still decides which files to compile. The index never enables a skip.

## Measure Kotlin recompilation fanout

Start a fresh server with `TANDOOR_KOTLIN_FANOUT=1` and run a build, edit and rebuild. Use `tandoor why :app --json` for the last build. Setting `TANDOOR_LOOKUP_SHADOW=1` as well shows direct reader predictions for eligible classpath changes. Both settings are diagnostic only.

A Kotlin compiler invocation can attach a `fanout` object. `sources` counts the module's Kotlin files. `requested` counts the distinct Kotlin files passed as modified, including the `added` files required for delegation or verification. A full compile has no modified list. `compiled` counts distinct files the compiler actually reported, `generated` counts those beneath the output directory, and `rounds` lists the file count per compilation round. A file in multiple rounds counts only once in `compiled`. For incremental builds, `additional` counts reported files outside the requested set. This can include direct readers, transitive readers and work scheduled by plugins.

Restores have no compiler measurement. A retry is flagged and omits the actual file counts because its discarded trial may already have done work. Missing, ambiguous or unsupported compiler reports leave counts absent. Never interpret missing data as zero. The engine does not record the compiler's raw debug log or absolute source paths in this object.

With Kotlin 2.4.21 and Metro 1.6.0, `reused unchanged contributions` means Tandoor kept the previous Metro outputs while Kotlin compiled a smaller set of files. Kotlin normally adds sources referenced by plugins to every round. For this trial Tandoor sets the plugin file table aside and restores it after compilation. It checks the incremental cache, lookup rows and actual rounds even when diagnostics are off.

- A body edit with unchanged references must compile just the edited, unannotated file. A same-target import alias or a single explicit import replaced by its package wildcard can add one unchanged file as independent evidence for omitted plugin reads. These edits require unchanged dependencies, a single round and an unchanged Kotlin ABI. An unchanged file with class delegation cannot serve as a witness because compiling it against binary interfaces can reorder its methods.
- A local edit to ordinary top-level functions can change their signatures. Kotlin may add callers in later rounds. Every previously recorded reader of a changed name must be compiled, and every compiled file must have a fresh lookup row. Affected callers must also contain only ordinary top-level functions. Tandoor can leave delegated wrappers and their interfaces alone when the last compiled classpath is unchanged. A generated caller or an incomplete check discards the trial and triggers a full compile.
- If only a dependency changes, the comparison must identify a single package member outside Metro's shared reads. The previous lookup rows must account for every source, and the affected files must contain only ordinary top-level functions. Kotlin must independently compile exactly those readers and the requested witnesses in one round, preserving the downstream ABI. For a consumer with delegation, the provider must also have completed a verified top-level signature edit matching the exact old and new classpath entries. This extra check rules out an interface reorder hidden by the ABI comparison.

An annotated source can qualify for `mode: isolated` in two cases. Tandoor uses a temporary classpath with the old owner and siblings hidden. It requires the compiler to re-emit them, verifies the previous source digest, and checks that exactly one class changed with the same shape and Kotlin ABI.

- For a plain string returned by a zero-argument function with an explicit `String` return type, only one string constant may change. The named method must be its sole consumer. This standalone invocation leaves the lookup rows in place and has no incremental compilation rounds.
- For a single no-argument safe call such as `title?.lowercase()` changing to `title?.toString()`, Tandoor compiles the source and a witness in a disposable cache. It verifies the String lookups against a copy of the complete module ledger. Only one ordinary method body may differ. Declaration order and all other methods must match.

Both paths retain module metadata and delegated wrappers. The next ordinary incremental build includes the edited source to refresh Kotlin's caches.

Tandoor keeps source warnings in the checked local incremental cache. It replays them only for current sources skipped by the compiler that have no fresh diagnostic. A full compile replaces the saved warnings.

## Verify a build against a clean build

```sh
TANDOOR_VERIFY_INCREMENTAL=1 tandoor build :app --variant debug --json
```

Verification also enables lookup predictions. After a successful single-target JVM or Android build, Tandoor repeats the same request in a fresh process with an empty temporary output directory, the same lockfile and downloaded dependencies, `--once --locked --offline` and the action cache disabled. Allow time and disk space for another build. The checkout and dependency store are shared. Use a stable checkout and deterministic signing and generation settings.

The verifier compares the final artifacts byte for byte along with Kotlin and Java output trees, KSP and kapt outputs, generated assets and resources, and DEX directories for planned modules. It compares lookup hashes per source after normalizing the output directory. Missing, unknown and empty lookup records differ. A mismatch fails the command even if the APK matches, leaves the warm outputs available for investigation and withholds the successful build report. Success adds `incrementalVerified: true` to the JSON result. Kotlin/Native and multi-target requests are unsupported.

Run `python3 tests/verify_incremental.py` from `engine/` with the built engine on `PATH` to exercise a dependency edit, server restart, second checkout with action-cache reuse, undo, compile failure and recovery, redo and a deliberately stale class.

For a stricter Android check with JDK 21 and Android SDK 36, run the following from `engine/`. The fixture also compares the raw lookup file with a clean build after each edit.

```sh
TANDOOR_VERIFY_INCREMENTAL=1 python3 tests/ksp_edits.py --files 6 --rounds 1 --check-steps
```

### Metro edits

Kotlin assigns a plugin lookup with no source location to every file in that compilation. Compiling only `Data.kt` in the Room fixture omitted nine reads triggered by an unchanged Metro graph. The APK still matched.

The Kotlin step in `tandoor why` explains which path Tandoor took.

- `incremental Kotlin for Metro body edit` means Kotlin picked which files to compile. The worker checked the new observations and left the existing lookup file untouched.
- `incremental Kotlin for Metro reference change` means the worker checked the new names and scopes for all edited sources before updating the affected lookup records.
- `full compilation for module-wide Metro lookups` means the edit or previous state was ineligible. Graph declarations, signatures, generated sources, ambiguous imports and missing compiler state need a complete result.
- `full compilation after Metro lookup check` means Tandoor discarded the partial attempt and repeated the compilation from scratch. This happens if the compiler fails, a lookup is unexplained or an import changes the Kotlin API snapshot. Warnings alone do not trigger a retry. Tandoor reports warnings from the accepted compilation and restores them on exact undo.

A composable can change `Label("Hi $name")` to `Label("Welcome $name")` in a block body. Other eligible edits include plain strings and booleans inside calls, lambdas and multi-statement blocks. A typed `Int` return can change from `x * 2 + 1` to `(x + 3) * 4` when `x` is the only parameter and has type `Int`. Changing the set of operators or an integer argument to an overloaded call needs a full compile.

You can change several names together, including across files. For example, switch `Label(...)` to `Heading(...)`, change `x.trim()` to `x.uppercase()` and return `person.last` instead of `person.first`. If another call still uses the old name, the worker keeps that read.

Simple explicit imports can change when the imported name is used only in direct calls in eligible bodies. Changing `import one.decorate` to `import two.decorate` can qualify even if `decorate(text)` stays the same. Adding or removing an import to switch between an imported function and a same-package function can also qualify. You can also introduce, rename or redirect an alias such as `import one.decorate as style` when `style` appears only in eligible direct calls.

A file of functions can add, remove or switch wildcard imports such as `import one.*`. Tandoor checks up to eight distinct application wildcard imports per file. Kotlin must account for the changes in name resolution, and the module's Kotlin API snapshot must stay identical. For example, if both packages declare `Token`, switching imports can change the type in `fun keep(x: Token)`. Tandoor then compiles the full module. Graph declarations, plugin imports, ambiguous aliases and implicit operator imports still have conservative checks.

Other edits of ordinary functions also compile incrementally: a function without an annotation and with a body can be added, removed or get another signature, also in a dependency. Tandoor accepts such an edit only when nothing else in the edited files changed, and when none of the changed names is one that all sources of the module looked up. Metro reads names without saying for which source, and Kotlin then records them for every source. One or two unchanged sources act as witnesses. A source that previously recorded only shared reads can suffice on its own. Eligible interfaces already needed for delegation can serve when their rows expose any new nonshared read. If anything new shows up in their lookups, a plugin has read it and Tandoor compiles the whole module. The `why` field says `incremental Kotlin for an edit outside Metro`. Edits of constructors, properties, annotations, supertypes and functions without a body still need a full compile.

These incremental compiles require an intact local compiler cache, recognized Kotlin and Metro tools, ordinary JVM or Android sources and default Metro options. The Kotlin 2.4.21 and Metro 1.6.0 combination also supports DuckDuckGo’s `interop-include-javax-annotations=true` setting. Compose is supported with the recognized compiler plugin and without reports, metrics or stability files. KMP, other compiler plugins, custom arguments, inline functions, edits to escaped strings or complex templates, and ambiguous generated delegation remain outside this path. Exact restores and unchanged-module skips remain available.
