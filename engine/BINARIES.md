# Download the Kiln engine

## Release downloads

Choose a version on [Releases](https://github.com/aglose/kiln/releases) that offers engine binaries. Download the `.tar.gz` and its matching `.tar.gz.sha256` file for Linux x64 or macOS arm64 into an empty directory. Substitute the version and platform you chose below.

```sh
name=kiln-v1.2.3-linux-x64  # or kiln-v1.2.3-macos-arm64
shasum -a 256 -c "$name.tar.gz.sha256" &&
  tar -xzf "$name.tar.gz" &&
  cat "$name/VERSION" "$name/COMMIT" &&
  export PATH="$PWD/$name:$PATH"
```

## CI downloads

Open [Engine binaries](https://github.com/aglose/kiln/actions/workflows/engine-binaries.yml) and choose a successful run on `main` for a commit you trust. Download **kiln-linux-x64** or **kiln-macos-arm64** under **Artifacts**. Tag builds include the version in the name. The workflow requests 14 days of storage. Use **Run workflow** with the version field empty to rebuild an expired download. Pull request runs build Linux only.

Unzip the download into an empty folder. In that folder, set `name` to the artifact you chose and run these commands together.

```sh
name=kiln-linux-x64  # or kiln-macos-arm64
shasum -a 256 -c SHA256SUMS &&
  tar -xzf "$name.tar.gz" &&
  cat "$name/VERSION" "$name/COMMIT" &&
  export PATH="$PWD/$name:$PATH"
```

## Using the engine

Checksums detect damaged downloads. The workflow provides no release signature or macOS notarization. Compare the printed version (the Git tag or `snapshot`) and source commit with the release or workflow run. The archive also includes the license. The executable embeds the Java worker and Gradle import script. It shares the name `kiln` with the Gradle companion, so the PATH change selects the engine for this shell.

In a project with `kiln.xdl`, run `kiln check`. Building the [example](example) also needs a JDK and Android SDK. Set `JAVA_HOME` to JDK 17 or 21 and `ANDROID_HOME` to an SDK with platform 36 and build tools 36.0.0. From the example directory run `kiln build --locked`. The first build downloads tools and libraries.

## Preparing a release

Pushing a stable version tag such as `v1.2.3` builds both versioned run artifacts. Only a manual dispatch can attach them to a release.

1. Confirm the existing tag points to the current commit on `main` and a draft release exists for that tag.
2. Under **Engine binaries → Run workflow**, choose `main` and supply the exact tag in `draft_version`. Keep the tag and draft unchanged until the run finishes.
3. The workflow rebuilds and smoke-tests both archives, then verifies the tag, checksums, archive contents and draft status. It refuses a matching asset name before uploading either archive or its checksum. Review all four files on the draft before publishing separately.

The workflow never creates tags, creates releases, replaces assets or publishes drafts. Uploads are separate operations. If one fails, inspect the draft for partial uploads before retrying.
