# Download the Kiln engine

Open [Engine binaries](https://github.com/aglose/kiln/actions/workflows/engine-binaries.yml) and choose a successful run on `main` for a commit you trust. Download **kiln-linux-x64** or **kiln-macos-arm64** under **Artifacts**. The workflow requests 14 days of storage. Use **Run workflow** to rebuild an expired download. Pull request runs build Linux only.

Unzip the download into an empty folder. In that folder, set `name` to the artifact you chose and run these commands together.

```sh
name=kiln-linux-x64  # or kiln-macos-arm64
shasum -a 256 -c SHA256SUMS &&
  tar -xzf "$name.tar.gz" &&
  cat "$name/COMMIT" &&
  export PATH="$PWD/$name:$PATH"
```

The checksum detects a damaged archive. Compare the printed commit with the workflow run. These are unsigned CI builds. The archive contains the engine executable, its source commit and the license. The executable includes the Java worker and Gradle import script. It shares the name `kiln` with the Gradle companion, so the PATH change selects the engine for this shell.

In a project with `kiln.xdl`, run `kiln check`. Building the [example](example) also needs a JDK and Android SDK. Set `JAVA_HOME` to JDK 17 or 21 and `ANDROID_HOME` to an SDK with platform 36 and build tools 36.0.0. From the example directory run `kiln build --locked`. The first build downloads tools and libraries.
