# Publishing a Maven library

`kiln publish` builds one JVM library (JAR) or Android library (AAR). Set the
coordinates in the library's `kiln.xdl` or pass `--group`, `--artifact` and
`--version`. Command-line values win. The artifact defaults to the module's
last name, or the project name for a root library.

```xdl
jvmLibrary {
  publishing {
    group "com.example"
    artifact "core"
    version "1.2.0"
  }
}
```

## Try it locally

```sh
kiln publish :core --repo ./out/maven
```

Omitting `--repo` writes to `~/.m2/repository`. A `file://` path also works.
With the needed dependencies cached, add `--offline` to keep the whole build
local. Use `--variant release` to select an Android variant explicitly.

## Upload to a remote repository

Use the repository's final HTTPS deployment URL. Configure **one** of these
options in the publishing process's environment through your CI secret store.

* For HTTP Basic, set `KILN_PUBLISH_USER` and `KILN_PUBLISH_PASSWORD`. The
  username cannot contain a colon. Some repositories accept an access token
  as the password.
* For Bearer, set `KILN_PUBLISH_TOKEN` to the token alone, without the
  `Bearer ` prefix or whitespace.

```sh
kiln publish :core --locked --repo https://maven.example.com/releases --json
```

Keep credentials out of command arguments, URLs and build files. Kiln rejects
URL credentials, queries and fragments. It sends the authorization header on
each PUT, uses platform certificate verification and refuses redirects.
Remote publishing runs outside Kiln's long-lived build server. Only expose
publishing secrets to trusted builds, since build tools can inherit the
environment. The credentials for fetching dependencies are configured
separately.

`--offline` rejects remote publication before building or contacting the
repository. For a local test server only, HTTP is allowed on IPv4 loopback,
`[::1]` and `localhost` (pinned to `127.0.0.1`). These HTTP requests bypass
proxies.

## Files and failures

For the example above, Kiln sends `com/example/core/1.2.0/core-1.2.0.jar`,
then its `.sha256` and `.md5` files, followed by the POM and its two checksums.
The bytes match local publication. The JSON fields `repo`, `file` and `pom`
contain the destination paths or URLs.

All six PUTs must return a 2xx response. Kiln stops at the first failure and
reports the affected file and HTTP status when available. A repository may
retain earlier uploads. Check its contents and overwrite policy before
retrying. Kiln does not update `maven-metadata.xml`, produce timestamped
snapshots, sign artifacts or run repository-specific staging and release
steps. Use a repository that accepts direct PUTs for fixed versions.

Run `python3 tests/library_publish.py` from `engine/` after building Kiln to
exercise local publication and the authenticated loopback server.
