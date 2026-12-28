# Publishing a Maven library

`tandoor publish` builds one JVM library (JAR) or Android library (AAR). Set the
coordinates in the library's `tandoor.xdl` or pass `--group`, `--artifact` and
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
tandoor publish :core --repo ./out/maven
```

Omitting `--repo` writes to `~/.m2/repository`. A `file://` path also works.
With the needed dependencies cached, add `--offline` to keep the whole build
local. Use `--variant release` to select an Android variant explicitly.

## Upload to a remote repository

Use the repository's final HTTPS deployment URL. Configure **one** of these
options in the publishing process's environment through your CI secret store.

* For HTTP Basic, set `TANDOOR_PUBLISH_USER` and `TANDOOR_PUBLISH_PASSWORD`. The
  username cannot contain a colon. Some repositories accept an access token
  as the password.
* For Bearer, set `TANDOOR_PUBLISH_TOKEN` to the token alone, without the
  `Bearer ` prefix or whitespace.

```sh
tandoor publish :core --locked --repo https://maven.example.com/releases --json
```

Keep credentials out of command arguments, URLs and build files. Tandoor rejects
URL credentials, queries and fragments. It sends the authorization header on
each request, uses platform certificate verification and refuses redirects.
Remote publishing runs outside Tandoor's long-lived build server. Only expose
publishing secrets to trusted builds, since build tools can inherit the
environment. The credentials for fetching dependencies are configured
separately.

`--offline` rejects remote publication before building or contacting the
repository. For a local test server only, HTTP is allowed on IPv4 loopback,
`[::1]` and `localhost` (pinned to `127.0.0.1`). These HTTP requests bypass
proxies.

## Files and failures

For the example above, Tandoor first reads `com/example/core/maven-metadata.xml`
with a GET, where 404 and 410 mean that there is none yet. Then it sends
`com/example/core/1.2.0/core-1.2.0.jar`, the POM and the merged
`maven-metadata.xml`, each followed by its `.sha256` and `.md5` files. The
bytes match local publication. The JSON fields `repo`, `file`, `pom` and
`metadata` contain the destination paths or URLs.

The metadata keeps every version it already lists. `latest` is the version
published last, `release` the last one that is no snapshot. Tandoor refuses to
replace metadata that it cannot read or that names another library.

All nine PUTs (twelve for a snapshot) must return a 2xx response. Tandoor stops at
the first failure and reports the affected file and HTTP status when
available. A repository may retain earlier uploads. Check its contents and
overwrite policy before retrying. Publish one version of a library at a time:
Maven repositories have no lock, so of two merges at once one can be lost.
Tandoor does not sign artifacts or run repository-specific staging and release
steps.

## Snapshots

A version that ends in `-SNAPSHOT` gets a new file with each publication, such
as `1.3-SNAPSHOT/core-1.3-20261225.133700-2.jar`. The number at the end is one
more than that in `1.3-SNAPSHOT/maven-metadata.xml`, which Tandoor updates
too. The JSON field `snapshot` has the version with its
time. Earlier files stay.

A project that uses `com.example:core:1.3-SNAPSHOT` pins one of these files by
its SHA-256 in `tandoor.lock`, and takes a newer one when you run `tandoor lock`.

Set `SOURCE_DATE_EPOCH` to a number of seconds since 1970 to use that time
instead of now, for a publication that can be repeated byte for byte.

## C and C++ libraries

An Android library with `nativeCode` can offer its libraries and headers to the
native code of others, as a Prefab package in its AAR:

```xdl
androidLibrary {
  nativeCode { cmake "src/main/cpp/CMakeLists.txt" }
  prefabPublishing [
    greet: { headers "src/main/cpp/include", exportLibraries ["-llog", ":greet_types"] },
    greet_types: { headers "src/main/cpp/types", headerOnly true },
  ]
}
```

Each entry has the name of the target that builds it. If `nativeCode` has
`targets`, those must include it. Say `libraryName` when the file has another
name than `lib<target>`. The package has the name of the module and the
version that is published, of which Prefab takes only the leading numbers.
The [schema](crates/xdl/src/tandoor.xdls) explains every field.

Users say `prefab {}`, then `find_package(<module> CONFIG)` in CMake or
`$(call import-module,prefab/<module>)` in `Android.mk`. Modules of the same
project can do so without publishing. As with Android's plugin, a
`//package:module` in `exportLibraries` is not declared as a dependency of the
package, so its users must add that library themselves.

Run `python3 tests/library_publish.py` from `engine/` after building Tandoor to
exercise local publication and the authenticated loopback server, and
`python3 tests/prefab_publishing.py` for C and C++ libraries.
