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

## D8 and R8 without warming up

A new JVM spends most of a clean build on compiling D8 and R8 to machine code. For known versions Tandoor therefore runs them
as a program that was compiled ahead of time from the same jar. The build asks for nothing and says nothing: it downloads the
program in the background (about 140 MB) and keeps it in the store. Until it is there, the JVM does the work.

The program is used only if all of this is true:

- [`released.txt`](worker/native/released.txt) lists it. Its key stands for the bytes of the builder jar in `tandoor.lock` and of the
  Java sources in Tandoor that call it, so another version of R8 or of Tandoor's steps never gets a wrong program.
- The download has the SHA-256 in that list, which is part of the reviewed source.
- The machine is Linux x64 with AVX2 (x86-64-v3) and 16 GB of memory, and the build is one-shot. In a server that stays, the JVM is warm.
- The step changes no classes with Hilt, Firebase or JaCoCo, `TANDOOR_JAVA_OPTIONS` is not set, and nobody set `TANDOOR_NATIVE=off`.

Code compiled ahead of time finds classes, fields and resources by name only if they were listed when it was made. The programs are
strict about that: a lookup of anything else ends the process instead of finding less than a JVM would.

If the program does not start, dies or answers with an error, the JVM does the step again. So errors and warnings are always
those of the jar, and a program can cost time but not a build. `TANDOOR_NATIVE=/path/to/program` uses a program that is not in the list.

### Producing one

Run [D8 and R8 as a program](../.github/workflows/engine-native.yml) on `main` with the versions of
`com.android.tools.build:builder`. It compiles the program with Oracle GraalVM, lets a debug and a release build of a public app
show it what is hot, and compares every file of both builds with those of the ordinary jar. With **publish** it attests the program
and creates a prerelease `native-<key>`, whose text has the line for `released.txt`. Add that line in a pull request after
`gh attestation verify`. **After a change to one of the Java files that `native.rs` lists, no released program fits any more** until
this is done again. Builds stay correct in the meantime and take as long as without programs.

GraalVM's Free Terms and Conditions cover the programs, and their text is part of each release. They allow passing such a program on only
without a fee.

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
