# Download the Tandoor engine

In GitHub Actions, [`actions/engine`](CI.md#the-engine) does what the next section describes, without a checkout of Tandoor.

## Pinned Linux CI builds

For public Ubuntu 24.04 x64 jobs, check out `aglose/tandoor` at a reviewed full commit in
`tools/tandoor`. Set `TANDOOR_COMMIT` to that same 40-character lowercase SHA in the
consumer workflow. Use a fresh checkout with credentials persistence disabled. This
example needs Python 3, a recent GitHub CLI with [attestation verification](https://cli.github.com/manual/gh_attestation_verify),
and Cargo for the source fallback.

```yaml
- name: Install the pinned engine
  working-directory: tools/tandoor
  shell: bash
  env:
    GH_TOKEN: ${{ github.token }}
  run: |
    set -euo pipefail
    if python3 -I engine/install_prebuilt.py "$TANDOOR_COMMIT"; then
      echo "Verified prebuilt engine"
    else
      status=$?
      if [[ $status != 3 ]]; then exit "$status"; fi
      unset GH_TOKEN
      cargo build --locked --release --manifest-path engine/Cargo.toml --target-dir engine/target -p tandoor
    fi
    echo "$PWD/engine/target/release" >> "$GITHUB_PATH"
```

Only a 404 looking up the public release returns 3. Missing assets on a published
release, rate limits, network errors, wrong checkout, checksum mismatch or failed
attestation stop the job. Use a read-only token for `gh` with access to public
attestations. Release discovery uses the anonymous GitHub API quota of 60 requests an
hour, which hosted runners share by address, so it fails at random when several jobs
start together. For a known published build, add `--sha256 FULL_BINARY_SHA256` from the
reviewed build log. That skips the lookup, and a missing binary is then an error. `--to FILE` writes the program there and
needs no checkout. The installer checks the exact
checksum line and requires GitHub build provenance for the binary from this
repository's Linux workflow on a GitHub-hosted runner at the pinned main commit.
It replaces `engine/target/release/tandoor` only after verification. Keep signing
jobs building from trusted source. On other platforms, use the source command directly.

### Producing a build

Run [Linux engine prebuilt](../.github/workflows/engine-prebuilt.yml) on `main`.
By default it only builds, smoke-tests and stores a run artifact. Select **publish**
to attest the binary and create a public prerelease named `engine-<full commit>`
with `tandoor-linux-x64` and `tandoor-linux-x64.sha256`. This requires GitHub
artifact attestations and permission to create tags and releases. It uses the
dispatch commit, creates no latest release and does not update existing releases.
Choose the commit while it is the tip of main. Older or unpublished pins can still
build from source. This flow is separate from the versioned archives below.

## Private D8 for clean debug builds

A project can build its own D8 executable for one-shot builds. Tandoor never looks
for a program in a checkout or downloads one. The ordinary JVM is the default.
A private D8 has no effect on R8, L8, release builds, incremental class changes
or plugin transforms. A persistent compiler server also stays on the JVM.

Use a trusted Linux x86-64-v3 build machine with at least four CPUs and 16 GB
of RAM. Set `JAVA_HOME` to the project's JDK and `GRAALVM_HOME` to a GraalVM
with Native Image, G1 and profile-guided optimization. The build needs a debug
project with a lock file and the matching Tandoor checkout and executable.

```sh
export TANDOOR="$(command -v tandoor)"
(cd "$PROJECT" && "$TANDOOR" build :app --variant debug --once --locked)
python3 engine/native_program.py make "$PROJECT" "$HOME/private-d8" :app
```

Use a new directory outside the checkout. Training and compiling twice can take
many minutes, so do this once on a trusted build machine, outside timed CI jobs.
The script checks each input jar against the lock, traces a debug build, then
trains the instrumented program and builds the optimized one. It compares two
fresh builds in the same directory, including the signed APK, dex files,
dependency graphs and warnings. A failed native request fails the comparison
even if the JVM successfully took over.

Keep the printed `TANDOOR_NATIVE_SHA256` in trusted CI settings, independently
of the directory you saved. It pins the manifest, which records the program's
SHA-256, build inputs, toolchain release hashes, training metadata and profile
hash. Trust only a pin from your own build. Reading a replacement pin from a
restored cache or pull request would let its author run code on the runner.

```sh
export TANDOOR_NATIVE="$HOME/private-d8"
# TANDOOR_NATIVE_SHA256 is supplied separately by CI.
(cd "$PROJECT" && "$TANDOOR" build :app --variant debug --once --locked --json)
```

The `nativeD8` field reports completed requests, warning retries and whether
the native worker failed. D8 can include runtime-specific details when it
warns about Kotlin metadata. A request that warns is discarded and repeated
on the JVM so both its warnings and files come from the same invocation.
There is no field if the build never tried the program. A changed
D8 class path, worker source or recipe needs a new program and pin.
The 6 GiB JVM runs alongside a D8 heap of at most 3 GiB. Smaller settings,
custom Java options, unsupported machines, a missing pin or a failed check
leave the work to Java. Strict metadata checks stop a program on a missing
reflection registration. On failure Tandoor discards that step's partial
outputs and retries on the JVM. Unset both variables to switch off the feature.

See the [hosted comparisons](benchmarks/native-d8.md) for setup costs,
warning retries and the number of clean builds needed to recover the cost.
To exercise an earlier source pin and fresh warning retries from a trusted
engine checkout, run `python3 engine/tests/native_program.py --metadata` with
`tandoor` on PATH and the same toolchain. Set `PREVIOUS_WORKER_DIR` to a previous
`worker/src/tandoor` with different `Dex.java`, `Tools.java` and `D8Tool.java` to
check each source change independently.

## Experimental private R8 for optimized APKs

R8 stays on the JVM by default, including when you use a private D8.
To test R8 independently, use the same trusted build environment as for D8.
Build the locked optimized APK once, then use its exact variant and module.
The following example assumes a project that has a minified release variant.

```sh
export TANDOOR="$(command -v tandoor)"
(cd "$PROJECT" && "$TANDOOR" build :app --variant release --once --locked)
python3 engine/native_program.py make-r8 "$PROJECT" "$HOME/private-r8" release :app
```

Keep the printed `TANDOOR_NATIVE_R8_SHA256` separately in trusted CI settings.
Only use this with a private program you built and checked yourself. Scope these
variables to the optimized APK test. A bundle can request the same shrink step,
and bundle builds have not been validated. Keep the ordinary release and
signing pipeline on the JVM while evaluating the experiment.

The [hosted results](benchmarks/native-r8.md) include all rounds and the cost
of building and validating a private program. The shared builder source is
part of the pin for both tools. Updating to this builder invalidates older
D8 pins as well.

```sh
export TANDOOR_NATIVE_R8="$HOME/private-r8"
# Supply TANDOOR_NATIVE_R8_SHA256 from trusted CI settings.
(cd "$PROJECT" && "$TANDOOR" build :app --variant release --once --locked --json)
python3 engine/native_program.py check-r8 "$PROJECT" "$TANDOOR_NATIVE_R8" release :app
```

Use a fresh build directory to measure this. A build that can reuse an existing
shrink result may do no work. The private program handles only the
whole-application shrink step. Feature
splits, plugin transformations, L8 and persistent compilers use the JVM. The
same machine and heap limits as for D8 apply. The Kotlin JVM exits before R8
gets the six GiB heap. Unset both R8 variables to disable the experiment.

The pin covers the entire project lock, module, variant, exact tool jars and
worker sources. The builder traces the locked project and registers the XML
input factory lookup. It also scans the locked jars for metadata interfaces,
classes with annotated fields and implementations R8 may visit when writing
`r8.json`. Strict reachability checks remain enabled. After training, two clean
JVM builds and one native build must agree on every file and warning. Only the
content of the [resource shrinker log](CI.md) may differ, and only if it differs
between the two JVM controls too. All three builds must still produce the log
if any build does. No report is removed or rewritten.

Inspect `nativeR8.completed` and `nativeR8.fallback` in the JSON report. The
worker stages its outputs separately. If it fails, omits a required output
or produces different diagnostics from the checked build, Tandoor discards the
staged files and repeats the request on the JVM. This only checks the specific
inputs used for training. Recheck after changes to project code or keep rules.

## Release downloads

Choose a version on [Releases](https://github.com/aglose/tandoor/releases) that offers engine binaries. Download the `.tar.gz` archive for Linux x64 or macOS arm64 along with either its matching `.tar.gz.sha256` file or the multi-platform `SHA256SUMS.txt` bundle (plus `SHA256SUMS.txt.asc` or `SHA256SUMS.txt.sig` when signed) into an empty directory. Substitute the version and platform you chose below.

```sh
name=tandoor-v1.2.3-linux-x64  # or tandoor-v1.2.3-macos-arm64
shasum -a 256 -c "$name.tar.gz.sha256" &&
  tar -xzf "$name.tar.gz" &&
  cat "$name/VERSION" "$name/COMMIT" &&
  export PATH="$PWD/$name:$PATH"
```

When verifying all platform archives together with `SHA256SUMS.txt` and an optional detached signature:

```sh
# With a GPG signature (SHA256SUMS.txt.asc)
python3 engine/tests/verify_archive.py \
  --bundle SHA256SUMS.txt \
  --expect tandoor-v1.2.3-linux-x64.tar.gz \
  --expect tandoor-v1.2.3-macos-arm64.tar.gz \
  --sig SHA256SUMS.txt.asc \
  --sig-tool gpg \
  --public-key release-key.asc

# Or with a Cosign signature (SHA256SUMS.txt.sig)
python3 engine/tests/verify_archive.py \
  --bundle SHA256SUMS.txt \
  --expect tandoor-v1.2.3-linux-x64.tar.gz \
  --expect tandoor-v1.2.3-macos-arm64.tar.gz \
  --sig SHA256SUMS.txt.sig \
  --sig-tool cosign \
  --public-key cosign.pub
```

`verify_archive.py` also supports keyless Cosign verification (`--cert-identity` and `--cert-oidc-issuer`, with `--sig *.bundle` or `--cert`) and OpenSSL verification (`--sig-tool openssl --public-key <pem>`).

## CI downloads

Open [Engine binaries](https://github.com/aglose/tandoor/actions/workflows/engine-binaries.yml) and choose a successful run on `main` for a commit you trust. Download **tandoor-linux-x64** or **tandoor-macos-arm64** under **Artifacts**. Weekly, manual and tag runs also upload a **tandoor-\[vX.Y.Z-\]checksums** artifact containing the sorted `SHA256SUMS.txt` bundle (and any detached signatures produced when signing secrets are configured). The workflow requests 14 days of storage. `main` is packaged once a week. Use **Run workflow** with the version field empty to package a newer commit or rebuild an expired download. Pull request runs build Linux only and never require signing or Apple secrets. The Linux job signs a temporary checksum bundle with a disposable GPG key, verifies the download and checks that substituting both the archive and checksum fails signature verification. It discards this key and signature before upload.

Unzip the download into an empty folder. In that folder, set `name` to the artifact you chose and run these commands together.

```sh
name=tandoor-linux-x64  # or tandoor-macos-arm64
shasum -a 256 -c SHA256SUMS &&
  tar -xzf "$name.tar.gz" &&
  cat "$name/VERSION" "$name/COMMIT" &&
  export PATH="$PWD/$name:$PATH"
```

## Using the engine

Checksums detect damaged downloads. Compare the printed version (the Git tag or `snapshot`) and source commit with the release or workflow run, and verify `SHA256SUMS.txt.asc` / `SHA256SUMS.txt.sig` when published with a release. The archive also includes the license. The executable embeds the Java worker and Gradle import script. It shares the name `tandoor` with the Gradle companion, so the PATH change selects the engine for this shell.

In a project with `tandoor.xdl`, run `tandoor check`. Building the [example](example) also needs a JDK and Android SDK. Set `JAVA_HOME` to JDK 17 or 21 and `ANDROID_HOME` to an SDK with platform 36 and build tools 36.0.0. From the example directory run `tandoor build --locked`. The first build downloads tools and libraries.

## Release signing and macOS notarization hooks

The [Engine binaries](../.github/workflows/engine-binaries.yml) workflow supports optional, secret-gated signing and macOS notarization so pull requests and unconfigured forks stay green while tagged releases can publish signed, notarized binaries:

- **Detached signatures over `SHA256SUMS.txt`**: runs automatically on version tags and draft dispatches when secrets are configured (or fails fast if `sign_release` is checked on **Run workflow** without secrets).
  - GPG (`SHA256SUMS.txt.asc`): set `RELEASE_GPG_PRIVATE_KEY` (ASCII-armored private key) and optionally `RELEASE_GPG_PASSPHRASE`.
  - Cosign (`SHA256SUMS.txt.sig`): set `COSIGN_PRIVATE_KEY`, `COSIGN_PUBLIC_KEY`, and `COSIGN_PASSWORD` (requires `cosign` on the runner).
  - Every generated signature is immediately verified with `engine/tests/verify_archive.py --bundle ... --sig ...` before uploading.
- **macOS arm64 codesigning and notarization**: runs on `macos-15` before archiving on version tags and draft dispatches when all six Apple secrets are configured (or fails fast if `notarize_macos` is checked on **Run workflow** without them):
  - `APPLE_DEVELOPER_ID_CERT_P12` (base64-encoded Developer ID Application `.p12`)
  - `APPLE_DEVELOPER_ID_CERT_PASSWORD`
  - `APPLE_SIGNING_IDENTITY` (e.g. `Developer ID Application: ...`)
  - `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`, and `APPLE_NOTARY_API_KEY_P8` (base64-encoded App Store Connect API `.p8` key)
  - The step signs `tandoor` with hardened runtime and a secure timestamp, verifies `codesign --verify --strict`, submits a zip via `xcrun notarytool submit --wait`, requires `"status": "Accepted"`, and deletes the ephemeral keychain on exit. Standalone Mach-O CLI binaries cannot be stapled with `stapler`, so macOS checks the notarization ticket online on first run.

## Preparing a release

Pushing a stable version tag such as `v1.2.3` builds both versioned run artifacts and the `SHA256SUMS.txt` bundle (with optional signatures and macOS notarization when secrets are configured). Only a manual dispatch can attach them to a release.

1. Confirm the existing tag points to the current commit on `main` and a draft release exists for that tag.
2. Under **Engine binaries → Run workflow**, choose `main` and supply the exact tag in `draft_version`. Optionally enable `sign_release` and/or `notarize_macos` to require signing/notarization secrets rather than falling back to unsigned builds. Keep the tag and draft unchanged until the run finishes.
3. The workflow rebuilds and smoke-tests both archives, generates and verifies `SHA256SUMS.txt` (and any detached signatures), then verifies the tag, checksums, archive contents, and draft status. It refuses any matching asset name before uploading. Review all uploaded files (`.tar.gz`, `.tar.gz.sha256`, `SHA256SUMS.txt`, and any `.asc`/`.sig` signatures) on the draft before publishing separately.

The workflow never creates tags, creates releases, replaces assets or publishes drafts. Uploads are separate operations. If one fails, inspect the draft for partial uploads before retrying.
