# KotlinConf UI library comparison

[The check](tests/kotlinconf_ui.py) builds [JetBrains' KotlinConf UI components](https://github.com/JetBrains/kotlinconf-app/tree/2e543d696f2916d1de652fd6df1772d370f7c65d/app/ui-components)
on JVM, Android and the arm64 iOS Simulator. It compares library outputs and
resource accessors. It does not time builds, link an iOS app or run a simulator.

## Reproduce on Apple silicon

Use JDK 21, Xcode, Android SDK platform 37.2 and Kotlin/Native 2.5.0.
Set `JAVA_HOME` and `ANDROID_HOME`. Install the stock Native compiler in
`~/.konan/kotlin-native-prebuilt-macos-aarch64-2.5.0` or set
`TANDOOR_KONAN_HOME` to its root. The compiler distribution must include
`bin/klib`. Reuse the clone from the [shared library comparison](KOTLINCONF.md).

```sh
cargo build --release --locked --manifest-path engine/Cargo.toml -p tandoor
python3 -u engine/tests/kotlinconf_ui.py /tmp/kotlinconf-app \
  --tandoor engine/target/release/tandoor --out /tmp/kotlinconf-ui.json
```

The runner extracts the pinned revision with `git archive`. Gradle uses
the original project and wrapper in a temporary directory. A separate
Tandoor project uses the same source tree and version catalog, plus a
handwritten declaration for the selected targets. It preserves
`nonAndroidMain`, the public `UiRes` package, and the Kotlin module name
that determines the names of Compose methods. Neither generated code nor
processed resources are copied from Gradle.

The first build may download dependencies. Use `--offline` to require
cached dependencies from the start. Both tools run offline after setup.
The JVM probe loads the two pinned, checksum-verified runtime JARs from
Gradle's local cache. The comparison disables Gradle's build cache and
Tandoor's shared action cache.

## What must agree

- Each Gradle and Tandoor JVM JAR and Android AAR contains the same 118
  resource files, byte for byte. Tandoor stages those same files beside the
  iOS simulator KLIB for a consumer to copy into its app bundle.
- A Java probe calls all five JVM resource collectors and compares 176
  entries including the language and theme qualifiers, paths, offsets
  and lengths.
- Each target's JVM or Android library has 139 class files, with major
  version 65 or 55 respectively. The runner compares their names, public
  signatures and descriptors with `javap`. It also compares the bytes of
  all 127 classes outside the generated resource package. Generated code
  can differ in formatting and line numbers.
- Kotlin/Native must report the correct target and compiler. The runner
  compares the output of `klib dump-abi` for the two libraries.

The runner lengthens the German translation of `lightning_talk`, checks
that only the German values file changed in the resource payload, and
rechecks every product. A clean offline Tandoor build of the edit must
reproduce its incremental JAR, AAR and KLIB byte for byte. Restoring the
source must restore the initial Tandoor checksums. The optional JSON report
records the product and comparison digests for each phase.

## Local result

On 26 December 2026 the offline comparison passed on Apple silicon with
JBR 21.0.6, Gradle 9.9.1 and Kotlin 2.5.0. The full class-file hashes
across the two engines differed inside the generated resource package.
All 127 other classes on each managed target matched byte for byte.
The [manual macOS workflow](../.github/workflows/engine-kmp-profile.yml)
stores the comparison report alongside the shared library timings.

See [the application comparison](KOTLINCONF.md#build-the-application-with-tandoor)
for the shared module, desktop JAR, APK and iOS Simulator framework.
JS and Wasm remain outside this comparison.
