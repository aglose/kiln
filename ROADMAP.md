# Kiln Unified Future Work Plan

This document unifies:
- The remaining standalone engine gaps in [engine/GAPS.md](engine/GAPS.md),
- The Gradle companion-mode gaps in [GAPS.md](GAPS.md), and
- Execution and extensibility lessons adapted from Buck2 and Bazel **without** sacrificing Kiln's core ethos: sub-second declarative configuration, low memory footprint (<5 GB on 200+ modules), warm single-JVM compilation, automatic `kiln import` parity checks, and byte-for-byte clean-build equivalence.

---

## Architectural Guardrails (What Kiln Will Not Copy)

1. **No Starlark or Turing-complete build configuration.** `kiln.xdl` stays pure typed data parsed in Rust in milliseconds. Shared logic belongs in XDL `defaults` and `presets` ([engine/DESIGN.md](engine/DESIGN.md)), not a scripting VM.
2. **No manual migration wall.** Keep `kiln import` and strict Gradle parity verification as the zero-friction on-ramp rather than requiring hand-authored `BUILD` files.
3. **No cold per-action JVM spawning.** Retain Kiln's warm single-JVM compiler worker pool (Kotlin, KSP, javac, D8, L8, R8, manifest merger, Hilt) to keep peak RAM far below Gradle's multi-daemon footprint.
4. **Byte-for-byte clean parity remains a hard merge gate.** Every caching, pipelining, or extensibility feature must produce outputs identical to a clean build after any edit; when in doubt, Kiln runs more, never less.

---

## T-Shirt Sizing & Approximate LLM Cost Rubric

Estimates assume frontier coding-agent execution (e.g., Claude Opus / GPT-Astra / Gemini Pro-class models with prompt caching enabled) covering design, Rust/Java implementation, real Gradle/Android integration fixtures, CI iteration, and review. Actual spend varies ~2x depending on prompt-cache hit rates, CI debugging loops, and model tiering (frontier models for architecture/graph changes, lighter models for mechanical fixtures/docs).

| T-Shirt | Typical Scope | Agent Sessions | Approx. LLM Cost |
|---|---|---:|---:|
| **XS** | Localized feature, CLI polish, or single CI check | 0.5–1 | $5–$15 |
| **S** | Self-contained feature + importer parity + fixture | 1–3 | $15–$80 |
| **M** | Multi-crate feature, new tool integration, or platform parity | 3–8 | $80–$300 |
| **L** | Core scheduler/cache/extensibility architecture + large-app verification | 8–20 | $200–$600 |
| **XL** | Ecosystem-spanning subsystem (IDE/BSP, KMP) with external unknowns | 20–45+ | $500–$1,600 |

---

## Executive Rollup

| Scope Tier | Included Workstreams | Combined T-Shirt | Approx. LLM Cost |
|---|---|---|---:|
| **80/20 High-ROI Cut** *(unblocks real-world apps + fixes large-app speed + hardens CI)* | A1, A2, A3, B1, B3, B4, C1 | **XL** | **$1,075–$2,540** |
| **Core Standalone Engine** *(full Gradle replacement in CI for Android apps)* | Pillars A + B + C | **XXL** | **$1,755–$4,200** |
| **Full Unified Plan** *(delete Gradle completely: IDE, Windows, KMP, companion polish)* | Pillars A + B + C + D | **XXXL** | **$3,055–$7,700** |

---

## Pillar A — Zero-Starlark Extensibility & Migration Unblockers

*Goal: Eliminate the "custom plugin / custom task / convention plugin" onboarding wall so large existing Android apps port cleanly without per-plugin hardcoding in Rust.*

| ID | Workstream | What It Covers | Acceptance / Verification | T-Shirt | Approx. LLM Cost |
|---|---|---|---|---|---:|
| **A1** | **Generic `compilerPlugins` block** | Declare arbitrary Kotlin compiler plugins (`dep`/`jar`, `id`, `options`) in `kiln.xdl` and pin them in `kiln.lock`. Unlocks AllOpen, NoArg, Poko, Molecule, and internal FIR/IR plugins with zero config overhead. | Import compares plugin JAR digests & options against Gradle; fixture verifies clean-vs-incremental APK parity with a non-built-in plugin. | **S** | **$25–$60** |
| **A2** | **Declared hermetic custom steps** *(bounded `genrule`)* | Implement the declared step model sketched in [engine/DESIGN.md](engine/DESIGN.md): explicit `inputs`, `outputs`, pinned `tool`, `args`, and a closed list of attachment points (`generatedSources`, `generatedResources`, `generatedAssets`, `classes`, `apkCheck`). Provides a clean migration target for imperative tasks like DuckDuckGo's unmodified `copyConfigPatches`. | Hermetic input-tree hashing, strict output digest checks, failure on undeclared writes, clean-vs-incremental byte-for-byte parity, and zero config-time JVM cost. | **L** | **$200–$450** |
| **A3** | **Convention-plugin folding + Element X (final 7) + Thunderbird** | Teach `kiln import` to fold purely declarative `build-logic` convention plugins into XDL `defaults`/`presets`; resolve Element X's remaining 7 blockers (`PaparazziPlugin` unit-test integration + 6 convention plugins); validate Thunderbird multi-build composite import. | Element X imports with 0 blocking gaps and builds a Gradle-parity APK; Thunderbird composite import verified; non-declarative convention side effects remain strictly blocked. | **L** | **$220–$500** |
| **A4** | **Broadened AGP/Kotlin support & silent-gap closure** | Support a wider window of AGP (8.x/9.x) and Kotlin versions; close silent import gaps listed in [engine/GAPS.md](engine/GAPS.md) (arbitrary script input tracking, custom configurations, custom task actions/hidden bytecode transforms, remaining Ivy layouts and repository filters). | Multi-version AGP/Kotlin matrix passes in CI; negative fixtures prove hidden task actions and custom transforms are caught rather than silently skipped. | **M** | **$100–$250** |

**Pillar A Subtotal:** **XL** (1 S, 1 M, 2 L) — **$545–$1,260**

---

## Pillar B — Large-App Speed & Low-Memory Execution (Buck2 / Bazel Tricks)

*Goal: Close the measured large-app edit gap (DuckDuckGo `:app` 174 s clean / 45 s edit) by borrowing Buck2/Bazel's execution-layer optimizations while keeping Kiln's low RAM ceiling.*

| ID | Workstream | What It Covers | Acceptance / Verification | T-Shirt | Approx. LLM Cost |
|---|---|---|---|---|---:|
| **B1** | **Kotlin/Java ABI JARs (`jvm-abi-gen` / `ijar`) + Compilation Pipelining** | Emit minimal ABI JARs immediately after Kotlin frontend analysis so downstream modules start compiling in parallel before upstream backend codegen/dexing finishes, and read smaller JARs on their compile classpaths. | Byte-for-byte clean parity across Kotlin/KSP/Metro/Compose fixtures; measured wall-clock & critical-path reduction on a 200+ module graph and DuckDuckGo. | **L** | **$250–$600** |
| **B2** | **Strict compile classpaths (`strict_deps`) & unused-dep pruning** | Allow opt-in (or post-import) strict compile classpaths restricted to direct + `api` dependencies, reducing the JAR count scanned by `kotlinc` and Metro and lowering JVM worker heap pressure. | Default mode retains exact Gradle classpath parity; strict mode emits actionable missing-dep diagnostics and demonstrates measured heap/compile reductions. | **M** | **$80–$200** |
| **B3** | **Universal Content-Addressed Action Cache (Local + Remote REAPI)** | Extend content-addressed reuse beyond external library dex/L8/synthetics to every build step (module compiles, KSP/kapt, AAPT2, lint, unit tests) with deterministic path normalization, local GC, and optional Remote Execution API (REAPI) cache support for CI-to-laptop and branch-switch reuse. | Restored artifacts match cold clean builds byte for byte; warm cross-workspace and CI runner cache hit rates verified at scale. | **L** | **$250–$600** |
| **B4** | **DuckDuckGo real-world incremental profiling & Metro graph reuse** | Benchmark existing KSP/Metro incremental reuse on DuckDuckGo itself (not just synthetic fixtures), investigate partial Metro graph/IR reuse across single-file edits, and replace the 200-module / 6 GB heap heuristic with measured memory telemetry. | Before/after DuckDuckGo `:app`, `duckchat-impl`, and `common-utils` edit timings and peak RSS documented in [engine/GAPS.md](engine/GAPS.md); every edit matches clean APK byte for byte. | **M** | **$100–$250** |

**Pillar B Subtotal:** **XL** (2 M, 2 L) — **$680–$1,650**

---

## Pillar C — Remaining Android & Build Feature Parity (`engine/GAPS.md`)

*Goal: Close the remaining day-to-day Android build, testing, lint, packaging, and CI distribution gaps.*

| ID | Workstream | What It Covers | Acceptance / Verification | T-Shirt | Approx. LLM Cost |
|---|---|---|---|---|---:|
| **C1** | **CI reliability, hosted scale telemetry & signed binary releases** | Verify `engine-device.yml --suite all` live on hosted emulators; count hosted external dex cache reuse on fresh runners; refresh DuckDuckGo release parity against newer revisions; publish signed/notarized release archives (`engine-binaries.yml`) with live secrets. | All workflows green on fresh runners; verified downloadable macOS arm64 & Linux x64 release binaries with `SHA256SUMS.txt` and signatures. | **S** | **$30–$80** |
| **C2** | **Device testing completeness** | Android Test Orchestrator (`androidx.test:orchestrator`), Gradle Managed Device provisioning, dynamic feature `src/androidTest`, larger-app and physical-device test runs, and real-device verification of API 21–23 signing / Android 9–11 `.dm` selection. | Emulator/device fixtures pass for Orchestrator, dynamic feature tests, and DuckDuckGo instrumentation; clean APK parity maintained. | **M** | **$100–$250** |
| **C3** | **Lint & static analysis completeness** | Inspect dynamic feature modules in `kiln lint`; broaden cross-project lint rule parity; add Spotless, `detekt` type-resolution (`classpath`) / `autoCorrect`, and custom ktlint/detekt task extension handling. | Fixtures verify dynamic feature `UnusedResources` parity and locked offline `detekt` type-resolution & Spotless runs. | **M** | **$80–$200** |
| **C4** | **Remote publishing, Play/Crashlytics distribution, Baseline Profiles & `prefabPublishing`** | Authenticated remote Maven publishing (`kiln publish`), Google Play & Crashlytics mapping/native-symbol upload hooks, Baseline Profile generation command, and publishing C++ AARs (`prefabPublishing`). | End-to-end tests against local HTTP Maven/mock endpoints, generated baseline profiles verified via Profgen, and `prefabPublishing` AAR consumed by CMake & `ndk-build`. | **M** | **$120–$280** |
| **C5** | **Remaining build, packaging & CLI diagnostics** | `dataBinding` + `kapt` interop (and remaining `dataBinding` combinations); unsupported `kapt` options (`javacOptions`, `includeCompileClasspath`); density APK splits, per-ABI `versionName`/variant `versionCode`, `pseudoLocalesEnabled`; feature-to-feature deps, instant delivery, and bundle targeting splits; ZIP64 (>65,534 entries / >4 GB); SQLDelight flavors/multi-DB/custom options; remaining `metadataRules` (attributes/files/status); `kiln why` and full Gradle-vs-Kiln `kiln check`. *(RenderScript & ML Model Binding remain explicitly low-priority/out-of-scope unless demanded.)* | Targeted parity fixtures for each added feature; `kiln why` accurately explains rebuild causes from lookup/ABI hashes. | **L** | **$200–$480** |

**Pillar C Subtotal:** **XL** (1 S, 3 M, 1 L) — **$530–$1,290**

---

## Pillar D — IDE, Platform, KMP & Companion-Mode Gaps (Deferred / Horizon)

*Goal: Remove the last reasons a team keeps Gradle files around (Android Studio, Windows, KMP) and harden the companion Gradle accelerator where still used.*

| ID | Workstream | What It Covers | Acceptance / Verification | T-Shirt | Approx. LLM Cost |
|---|---|---|---|---|---:|
| **D1** | **Android Studio / IntelliJ integration via Build Server Protocol (`kiln studio`)** | **Phase 1 (L, ~$250–$600):** Emit BSP directly from Kiln's Rust model for sub-second IDE sync (modules, source roots, generated sources, locked classpaths, test runs) without Gradle. **Phase 2 (M–L, ~$350–$1,000):** Compose Previews, Layout Inspector, and AGP-specific Android Studio facet shims. | IntelliJ / Android Studio opens, indexes, navigates, and runs tests on a multi-module Android app with no Gradle files present. | **XL** | **$600–$1,600** |
| **D2** | **Windows support** | Cross-platform path/quoting/pipe/symlink handling across Rust engine and Java worker, Windows SDK/NDK discovery, and Windows CI runners + release archives. | Full Rust test suite + key Android build/test fixtures pass on GitHub `windows-latest`. | **M** | **$120–$300** |
| **D3** | **Kotlin Multiplatform (KMP) engine support** | Multi-target XDL schema (JVM, Android, iOS/Native, JS/Wasm), KMP metadata/cinterop/konan compilation, `.klib` ABI caching, and Gradle KMP importer parity. | Multi-target KMP app imports with 0 gaps and builds deterministic outputs matching Gradle. | **XL** | **$500–$1,400** |
| **D4** | **Gradle companion-mode hardening ([GAPS.md](GAPS.md))** | Real-world CI validation on macOS runners and corporate setups (internal convention plugins, mirrors, Develocity, secret hygiene in `kiln doctor`), improved `kiln deps unused` bytecode/symbol accuracy, and defensive fallbacks for Gradle CC / CRaC / GitHub cache API drift. *(Note: companion mode's fundamental ceiling — ~38% of commits touching build files triggering full Gradle setup — is solved by the standalone engine, not by patching Gradle.)* | macOS CI coverage green; expanded `kiln doctor` checks; companion `tests/run.py` passes across Gradle 8.6, 8.14, 9.0, and latest. | **M** | **$80–$200** |

**Pillar D Subtotal:** **XXL** (2 M, 2 XL) — **$1,300–$3,500**

---

## Recommended Execution Order

1. **Wave 5 — CI Sign-off & Low-Hanging Unblockers** (`C1`, `A1`, `B4`): Lock in live CI verification & signed releases, ship generic `compilerPlugins`, and capture real DuckDuckGo incremental measurements before designing deeper speedups. *(~M, **$155–$390**)*
2. **Wave 6 — Hermetic Extensibility & Element X 0-Gap** (`A2`, `A3`): Ship declared custom steps and convention-plugin folding to unblock arbitrary large Android repos (DuckDuckGo unmodified + Element X full build + Thunderbird). *(~XL, **$420–$950**)*
3. **Wave 7 — Large-App Speed Breakthrough** (`B1`, `B2`, `B3`): Ship Kotlin ABI JAR pipelining, strict compile classpaths, and universal content-addressed action caching (local + REAPI). *(~XL, **$580–$1,400**)*
4. **Wave 8 — Feature Parity Long Tail** (`A4`, `C2`, `C3`, `C4`, `C5`): Broaden AGP/Kotlin versions, Orchestrator/Managed Devices, Spotless/detekt type-resolution, remote publishing/Play/Baseline Profiles, and remaining packaging/CLI diagnostics. *(~XL, **$600–$1,460**)*
5. **Wave 9+ — Deleting Gradle Completely** (`D1`, `D2`, `D3`, `D4`): BSP-based Android Studio integration (`kiln studio`), Windows support, KMP, and companion-mode hardening. *(~XXL, **$1,300–$3,500**)*
