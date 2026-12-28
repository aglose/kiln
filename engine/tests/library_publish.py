#!/usr/bin/env python3
"""End-to-end verification of library-only projects, root-module projects, and deterministic `tandoor publish`."""
import argparse
import base64
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
import xml.etree.ElementTree as ET
from zipfile import ZipFile


def default_tandoor_bin():
    engine_dir = Path(__file__).resolve().parents[1]
    for profile in ("debug", "release"):
        candidate = engine_dir / "target" / profile / "tandoor"
        if candidate.is_file():
            return str(candidate)
    return "tandoor"


# When everything here is published, so that two publications can be compared byte for byte: 2026-12-25 13:37:00 UTC.
EPOCH = 1798205820


def make_env(extra=None):
    env = dict(os.environ, SOURCE_DATE_EPOCH=str(EPOCH))
    for key in ("TANDOOR_PUBLISH_USER", "TANDOOR_PUBLISH_PASSWORD", "TANDOOR_PUBLISH_TOKEN"):
        env.pop(key, None)
    if not env.get("ANDROID_HOME") and not env.get("ANDROID_SDK_ROOT"):
        for candidate in (Path.home() / "Library/Android/sdk", Path.home() / "Android/Sdk"):
            if candidate.is_dir():
                env["ANDROID_HOME"] = str(candidate)
                break
    if extra:
        env.update(extra)
    return env


def tandoor(bin_path, root, *args, env=None, ok=True, want_json=True):
    cmd = [bin_path, *args]
    if want_json:
        cmd.append("--json")
    result = subprocess.run(cmd, cwd=root, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env=make_env(env))
    if want_json:
        report = json.loads(result.stdout)
        assert (result.returncode == 0) == report["ok"] == ok, (cmd, result.returncode, report, result.stderr)
        return report
    assert (result.returncode == 0) == ok, (cmd, result.returncode, result.stdout, result.stderr)
    return result.stdout + result.stderr


def write(root, rel, content):
    p = root / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        p.write_bytes(content)
    else:
        p.write_text(content, encoding="utf-8")
    return p


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def md5(path):
    return hashlib.md5(Path(path).read_bytes()).hexdigest()


def verify_maven_sidecars(*paths):
    for p in map(Path, paths):
        assert p.is_file(), f"missing {p}"
        sha_file = Path(f"{p}.sha256")
        md5_file = Path(f"{p}.md5")
        assert sha_file.read_text(encoding="utf-8").strip() == sha256(p), p
        assert md5_file.read_text(encoding="utf-8").strip() == md5(p), p


def files_of(repo):
    return {str(f.relative_to(repo)): f.read_bytes() for f in sorted(Path(repo).rglob("*")) if f.is_file()}


def versions_of(path):
    """What an artifact's `maven-metadata.xml` says: latest, release, the versions and the time."""
    v = ET.parse(path).getroot().find("versioning")
    return v.findtext("latest"), v.findtext("release"), [x.text for x in v.findall("versions/version")], v.findtext("lastUpdated")


@contextmanager
def maven_server(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


def check_remote_publish(bin_path, proj, m2_repo):
    """Only loopback receives PUTs. Compare all nine files for each packaging with local publication."""
    basic = {"TANDOOR_PUBLISH_USER": "mock-user", "TANDOOR_PUBLISH_PASSWORD": "mock:password"}
    token = {"TANDOOR_PUBLISH_TOKEN": "mock-bearer-token"}
    encoded = base64.b64encode(b"mock-user:mock:password").decode()
    requests, kept = [], {}

    class Maven(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_PUT(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append((self.path, self.headers.get("Authorization"), body))
            if self.path.startswith("/repo/"):
                kept[self.path] = body
            # Make accidental forwarding or reflection visible even on the same origin.
            if self.path.startswith("/redirect/"):
                self.send_response(307)
                self.send_header("Location", "/other/mock-bearer-token")
            elif self.path.startswith("/deny/"):
                self.send_response(401, "mock:password")
            elif self.path.startswith("/conflict/") and self.path.endswith(".sha256"):
                self.send_response(409)
            else:
                self.send_response(201 if self.path.endswith((".aar", ".jar")) else 204)
            self.end_headers()
            if self.path.startswith("/deny/"):
                self.wfile.write(b"mock:password")

        def do_GET(self):
            requests.append((self.path, self.headers.get("Authorization"), None))
            if self.path.startswith("/redirect/"):
                self.send_response(307)
                self.send_header("Location", "/other/mock-bearer-token")
                self.end_headers()
            elif self.path.startswith("/deny/"):
                self.send_error(401, "mock:password", "mock:password")
            elif self.path.startswith("/broken/"):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"<html>mock:password</html>")
            elif self.path in kept:
                self.send_response(200)
                self.send_header("Content-Length", str(len(kept[self.path])))
                self.end_headers()
                self.wfile.write(kept[self.path])
            else:
                self.send_error(404)

    def publish(path, credentials, *args, error=None, module=":core"):
        requests.clear()
        cmd = [bin_path, "publish", module, "--repo", origin + path, "--locked", "--json", *args]
        # Even a configured HTTP proxy must not receive the local test credentials.
        env = make_env(dict(credentials, CI="", TANDOOR_LOG_REQUESTS="1", HTTP_PROXY=origin + "/proxy",
                            http_proxy=origin + "/proxy", NO_PROXY="", no_proxy=""))
        result = subprocess.run(cmd, cwd=proj, env=env, capture_output=True, text=True, timeout=90)
        for secret in (*basic.values(), *token.values(), encoded):
            assert secret not in result.stdout + result.stderr, "publishing credentials in output"
        report = json.loads(result.stdout)
        assert (result.returncode == 0) == report["ok"] == (error is None), report
        if error is not None:
            assert error in result.stdout, report
        return report

    with maven_server(Maven) as origin:
        for credentials, extra, reason in [
            (token, ["--offline"], "--offline"),
            ({}, [], "TANDOOR_PUBLISH_TOKEN"),
            ({"TANDOOR_PUBLISH_USER": "mock-user"}, [], "TANDOOR_PUBLISH_PASSWORD"),
            ({**basic, **token}, [], "TANDOOR_PUBLISH_TOKEN"),
            ({"TANDOOR_PUBLISH_TOKEN": "mock-bearer-token\ninjected"}, [], "single-line"),
        ]:
            publish("/repo", credentials, *extra, error=reason)
            assert not requests

        for module, artifact, packaging, credentials, expected, flags in [
            (":core", "core-jvm", "jar", basic, "Basic " + encoded, []),
            (":ui", "ui-android", "aar", token, "Bearer mock-bearer-token",
             ["--group", "com.example.tandoorpub", "--artifact", "ui-android", "--version", "1.0.0"]),
        ]:
            report = publish("/repo/releases/", credentials, *flags, module=module)
            folder = f"/repo/releases/com/example/tandoorpub/{artifact}"
            base = f"{folder}/1.0.0/{artifact}-1.0.0"
            assert report["repo"] == origin + "/repo/releases"
            assert report["file"] == origin + base + "." + packaging
            assert report["pom"] == origin + base + ".pom"
            assert report["metadata"] == [f"{origin}{folder}/maven-metadata.xml"]
            assert all(auth == expected for _, auth, _ in requests)
            # The metadata is asked for before anything is changed, and makes the files known at the end.
            assert [p for p, _, body in requests] == [f"{folder}/maven-metadata.xml"] + [
                f + suffix for f in (f"{base}.{packaging}", f"{base}.pom", f"{folder}/maven-metadata.xml")
                for suffix in ("", ".sha256", ".md5")], requests
            for path, _, body in requests[1:]:
                assert body == (m2_repo / path[len("/repo/releases/"):]).read_bytes(), path

        # Nothing is written where the metadata cannot be read or is none.
        publish("/redirect", token, error="Maven GET com/example/tandoorpub/core-jvm/maven-metadata.xml: HTTP 307")
        assert len(requests) == 1
        publish("/deny", basic, error="HTTP 401")
        assert len(requests) == 1
        publish("/broken", basic, error="Tandoor does not replace it")
        assert len(requests) == 1
        publish("/conflict", token, error="HTTP 409")
        assert len(requests) == 3 and requests[-1][0].endswith(".jar.sha256")
    print("  [ok] loopback Maven PUT: Basic, Bearer, JAR/AAR parity, offline, redaction, redirects and errors")


def check_library_only_and_publish(bin_path, m2_repo, tmp_dir):
    """Multi-module library-only project (JVM + Android): check, lock, build, test, run refusal, publish + determinism."""
    proj = tmp_dir / "lib-only"
    write(proj, "tandoor.xdl", """\
project {
  name "lib-only"
  tools { kotlin "2.3.0" }
  defaults [
    Module { java 17 },
    Android { compileSdk 36, minSdk 24 },
  ]
}
""")
    write(proj, "core/tandoor.xdl", """\
jvmLibrary {
  publishing {
    group "com.example.tandoorpub"
    artifact "core-jvm"
    version "1.0.0"
  }
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
""")
    write(proj, "core/src/main/kotlin/com/example/core/CoreGreeting.kt", """\
package com.example.core

object CoreGreeting {
    fun format(name: String): String = "Hello, $name!"
}
""")
    write(proj, "core/src/main/resources/core-meta.txt", "core-v1\n")
    write(proj, "core/src/test/kotlin/com/example/core/CoreGreetingTest.kt", """\
package com.example.core

import org.junit.Assert.assertEquals
import org.junit.Test

class CoreGreetingTest {
    @Test fun formatsGreeting() {
        assertEquals("Hello, Tandoor!", CoreGreeting.format("Tandoor"))
    }
}
""")

    write(proj, "ui/tandoor.xdl", """\
androidLibrary {
  namespace "com.example.ui"
  consumerKeepRules ["consumer-rules.pro"]
  dependencies {
    api [:projects.core]
  }
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
""")
    write(proj, "ui/consumer-rules.pro", "-keep class com.example.ui.UiBanner { *; }\n")
    write(proj, "ui/src/main/res/values/strings.xml", """\
<resources>
  <string name="ui_greeting">Welcome from published AAR</string>
</resources>
""")
    write(proj, "ui/src/main/assets/ui-info.txt", "published-ui-asset\n")
    write(proj, "ui/src/main/aidl/com/example/ui/IGreeting.aidl", "package com.example.ui;\ninterface IGreeting { String hello(); }\n")
    write(proj, "ui/src/main/kotlin/com/example/ui/UiBanner.kt", """\
package com.example.ui

import com.example.core.CoreGreeting

object UiBanner {
    fun banner(who: String): String = "[UI] " + CoreGreeting.format(who)
    fun greetingResId(): Int = R.string.ui_greeting
}
""")
    write(proj, "ui/src/test/kotlin/com/example/ui/UiBannerTest.kt", """\
package com.example.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class UiBannerTest {
    @Test fun buildsBanner() {
        assertEquals("[UI] Hello, World!", UiBanner.banner("World"))
    }
}
""")

    # 1. check & lock
    chk = tandoor(bin_path, proj, "check")
    assert chk["modules"] == 2, chk
    tandoor(bin_path, proj, "lock", want_json=False)
    assert (proj / "tandoor.lock").is_file()

    # 2. APK-only commands preserve exact error on library-only projects
    run_err = tandoor(bin_path, proj, "run", "--once", ok=False)
    assert "this project has no application" in json.dumps(run_err), run_err
    bundle_err = tandoor(bin_path, proj, "build", "--bundle", "--once", ok=False)
    assert "this project has no application" in json.dumps(bundle_err), bundle_err

    # 3. `tandoor build` with no module builds ALL library modules
    built_all = tandoor(bin_path, proj, "build", "--once", "--locked")
    arts = {a["module"]: a for a in built_all["artifacts"]}
    assert set(arts.keys()) == {":core", ":ui"}, arts
    assert arts[":core"]["kind"] == "jar" and Path(arts[":core"]["file"]).is_file()
    assert arts[":ui"]["kind"] == "aar" and Path(arts[":ui"]["file"]).is_file()

    # 4. Warm rebuild of all libraries runs zero steps; `--module :core` builds the exact same JAR bytes and caches cleanly
    warm_all = tandoor(bin_path, proj, "build", "--once", "--locked", "--offline")
    assert not warm_all["steps"], warm_all["steps"]
    core_only = tandoor(bin_path, proj, "build", "--module", ":core", "--once", "--locked", "--offline")
    assert sha256(core_only["jar"]) == sha256(arts[":core"]["file"])
    warm_core = tandoor(bin_path, proj, "build", "--module", ":core", "--once", "--locked", "--offline")
    assert not warm_core["steps"], warm_core["steps"]

    # 5. `tandoor test` runs unit tests across both JVM and Android libraries
    tested = tandoor(bin_path, proj, "test", "--once")
    assert tested["passed"] == 2 and tested["failed"] == 0, tested

    # 6. Publish JVM library (via XDL `publishing` block) and Android library (via CLI flags)
    pub_core = tandoor(bin_path, proj, "publish", ":core", "--repo", str(m2_repo), "--once", "--locked", "--offline")
    assert pub_core["packaging"] == "jar"
    assert (pub_core["group"], pub_core["artifact"], pub_core["version"]) == ("com.example.tandoorpub", "core-jvm", "1.0.0")
    core_jar = Path(pub_core["file"])
    core_pom = Path(pub_core["pom"])
    core_metadata, = pub_core["metadata"]
    assert Path(core_metadata) == m2_repo / "com/example/tandoorpub/core-jvm/maven-metadata.xml"
    assert versions_of(core_metadata) == ("1.0.0", "1.0.0", ["1.0.0"], "20261225133700")
    verify_maven_sidecars(core_jar, core_pom, core_metadata)
    with ZipFile(core_jar) as zf:
        names = set(zf.namelist())
        assert "META-INF/MANIFEST.MF" in names
        assert "com/example/core/CoreGreeting.class" in names
        assert "core-meta.txt" in names
        assert zf.read("core-meta.txt") == b"core-v1\n"

    pub_ui = tandoor(bin_path, proj, "publish", ":ui",
                  "--group", "com.example.tandoorpub",
                  "--artifact", "ui-android",
                  "--version", "1.0.0",
                  "--repo", str(m2_repo),
                  "--once", "--locked", "--offline")
    assert pub_ui["packaging"] == "aar"
    ui_aar = Path(pub_ui["file"])
    ui_pom = Path(pub_ui["pom"])
    verify_maven_sidecars(ui_aar, ui_pom)
    with ZipFile(ui_aar) as zf:
        names = set(zf.namelist())
        for req in (
            "AndroidManifest.xml",
            "classes.jar",
            "R.txt",
            "res/values/strings.xml",
            "assets/ui-info.txt",
            "proguard.txt",
            "aidl/com/example/ui/IGreeting.aidl",
            "META-INF/com/android/build/gradle/aar-metadata.properties",
        ):
            assert req in names, (req, sorted(names))
        assert b"com.example.ui" in zf.read("AndroidManifest.xml")
        assert b"ui_greeting" in zf.read("R.txt")
        assert b"-keep class com.example.ui.UiBanner" in zf.read("proguard.txt")

    # Verify POM XML structure & transitive api -> compile dependency
    ns = {"m": "http://maven.apache.org/POM/4.0.0"}
    ui_tree = ET.fromstring(ui_pom.read_text(encoding="utf-8"))
    assert ui_tree.findtext("m:packaging", namespaces=ns) == "aar"
    deps = {
        (d.findtext("m:groupId", namespaces=ns), d.findtext("m:artifactId", namespaces=ns)): (
            d.findtext("m:version", namespaces=ns),
            d.findtext("m:scope", namespaces=ns),
        )
        for d in ui_tree.findall("m:dependencies/m:dependency", namespaces=ns)
    }
    assert deps[("com.example.tandoorpub", "core-jvm")] == ("1.0.0", "compile"), deps

    # 7. Upload to a private loopback endpoint and compare with the local publication.
    check_remote_publish(bin_path, proj, m2_repo)

    # 8. Byte-for-byte reproducibility from a clean TANDOOR_OUT into a second repo
    m2_repo_2 = tmp_dir / "m2-clean"
    clean_out = tmp_dir / "clean-out-lib-only"
    tandoor(bin_path, proj, "publish", ":core", "--repo", str(m2_repo_2), "--once", "--locked", "--offline",
         env={"TANDOOR_OUT": str(clean_out)})
    tandoor(bin_path, proj, "publish", ":ui",
         "--group", "com.example.tandoorpub", "--artifact", "ui-android", "--version", "1.0.0",
         "--repo", str(m2_repo_2), "--once", "--locked", "--offline",
         env={"TANDOOR_OUT": str(clean_out)})
    for rel in (
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.jar",
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.jar.sha256",
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.jar.md5",
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.pom",
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.pom.sha256",
        "com/example/tandoorpub/core-jvm/1.0.0/core-jvm-1.0.0.pom.md5",
        "com/example/tandoorpub/core-jvm/maven-metadata.xml",
        "com/example/tandoorpub/core-jvm/maven-metadata.xml.sha256",
        "com/example/tandoorpub/core-jvm/maven-metadata.xml.md5",
        "com/example/tandoorpub/ui-android/maven-metadata.xml",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.aar",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.aar.sha256",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.aar.md5",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.pom",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.pom.sha256",
        "com/example/tandoorpub/ui-android/1.0.0/ui-android-1.0.0.pom.md5",
    ):
        assert (m2_repo / rel).read_bytes() == (m2_repo_2 / rel).read_bytes(), f"non-deterministic: {rel}"
    print("  [ok] library-only project: check, lock, build, test, run refusal, deterministic JAR/AAR publish")


def check_root_projects(bin_path, m2_repo, tmp_dir):
    """Root-module `:` JVM library, Android library, and Android application."""
    # 1. Pure-JVM root-module library (no :google repo, no Android SDK tools!)
    root_jvm = tmp_dir / "root-jvm"
    write(root_jvm, "tandoor.xdl", """\
project {
  name "root-jvm"
  repositories [:mavenCentral]
  tools { kotlin "2.3.0" }
}

jvmLibrary {
  java 17
  publishing {
    group "com.example.root"
    version "0.1.0"
  }
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
""")
    write(root_jvm, "src/main/kotlin/com/example/root/RootMath.kt", """\
package com.example.root

object RootMath {
    fun answer(): Int = 42
}
""")
    write(root_jvm, "src/test/kotlin/com/example/root/RootMathTest.kt", """\
package com.example.root

import org.junit.Assert.assertEquals
import org.junit.Test

class RootMathTest {
    @Test fun computesAnswer() {
        assertEquals(42, RootMath.answer())
    }
}
""")
    assert tandoor(bin_path, root_jvm, "check")["modules"] == 1
    tandoor(bin_path, root_jvm, "lock", want_json=False)
    lock_text = (root_jvm / "tandoor.lock").read_text(encoding="utf-8")
    assert "[tool aapt2]" not in lock_text and "[tool d8]" not in lock_text and "[tool manifest]" not in lock_text
    built_jvm = tandoor(bin_path, root_jvm, "build", "--once", "--locked")
    assert Path(built_jvm["jar"]).is_file()
    tested_jvm = tandoor(bin_path, root_jvm, "test", "--once")
    assert tested_jvm["passed"] == 1 and tested_jvm["failed"] == 0
    assert "this project has no application" in json.dumps(tandoor(bin_path, root_jvm, "run", "--once", ok=False))
    pub_root_jvm = tandoor(bin_path, root_jvm, "publish", ":", "--repo", str(m2_repo), "--once", "--locked", "--offline")
    assert (pub_root_jvm["group"], pub_root_jvm["artifact"], pub_root_jvm["version"]) == ("com.example.root", "root-jvm", "0.1.0")
    verify_maven_sidecars(Path(pub_root_jvm["file"]), Path(pub_root_jvm["pom"]))

    # Verify default --repo falls back to ~/.m2/repository (using an isolated HOME and existing TANDOOR_STORE)
    fake_home = tmp_dir / "fake-home"
    fake_home.mkdir()
    real_store = os.environ.get("TANDOOR_STORE") or str(Path.home() / ".cache/tandoor")
    real_gradle = os.environ.get("GRADLE_USER_HOME") or str(Path.home() / ".gradle")
    pub_default_repo = tandoor(
        bin_path, root_jvm, "publish", ":", "--once", "--locked", "--offline",
        env={"HOME": str(fake_home), "TANDOOR_STORE": real_store, "GRADLE_USER_HOME": real_gradle},
    )
    expected_default = fake_home / ".m2/repository/com/example/root/root-jvm/0.1.0/root-jvm-0.1.0.jar"
    assert Path(pub_default_repo["file"]).resolve() == expected_default.resolve(), pub_default_repo
    assert expected_default.read_bytes() == Path(pub_root_jvm["file"]).read_bytes()

    # Verify `tandoor import --model` works on a library-only root-module Gradle model
    imp_dir = tmp_dir / "import-root-jvm"
    imp_dir.mkdir()
    write(imp_dir, "settings.gradle.kts", 'rootProject.name = "imported-root"\n')
    write(imp_dir, "src/main/kotlin/com/example/imp/Imported.kt", """\
package com.example.imp
object Imported { fun value(): Int = 7 }
""")
    model_path = imp_dir / "gradle.json"
    model_path.write_text(json.dumps({
        "root": str(imp_dir),
        "name": "imported-root",
        "gradle": "9.0.0",
        "plugins": [],
        "rootTools": {},
        "variant": "",
        "repositories": [{"url": "https://repo.maven.apache.org/maven2", "login": False}],
        "unverifiedIvy": [],
        "unverifiedFilters": [],
        "rules": {},
        "modules": [{
            "path": ":",
            "dir": "",
            "kind": "jvmLibrary",
            "plugins": [],
            "declared": {
                "api": [{"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0"}],
            },
            "compile": [
                {"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0", "files": ["kotlin-stdlib-2.3.0.jar"], "rank": 0},
                {"lib": "org.jetbrains:annotations:13.0", "files": ["annotations-13.0.jar"], "rank": 1},
            ],
            "runtime": [
                {"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0", "files": ["kotlin-stdlib-2.3.0.jar"], "rank": 0},
                {"lib": "org.jetbrains:annotations:13.0", "files": ["annotations-13.0.jar"], "rank": 1},
            ],
            "desugar": False,
            "sourceSets": {"main": {"java": [], "kotlin": [], "resources": []}},
            "tasks": {
                "java": {"source": "17", "target": "17", "args": []},
                "kotlin": {"free": [], "jvmTarget": "17", "moduleName": "imported-root", "optIn": [], "pluginOptions": []},
            },
            "extraWork": [],
            "versions": {"kotlin": "2.3.0"},
        }],
    }), encoding="utf-8")
    imported = tandoor(bin_path, imp_dir, "import", "--model", str(model_path), "--offline")
    assert (imp_dir / "tandoor.xdl").is_file() and (imp_dir / "tandoor.lock").is_file(), imported
    assert tandoor(bin_path, imp_dir, "check")["modules"] == 1
    imp_built = tandoor(bin_path, imp_dir, "build", "--once", "--locked", "--offline")
    assert Path(imp_built["jar"]).is_file(), imp_built

    # 2. Root-module Android library
    root_alib = tmp_dir / "root-alib"
    write(root_alib, "tandoor.xdl", """\
project {
  name "root-alib"
  tools { kotlin "2.3.0" }
}

androidLibrary {
  namespace "com.example.rootalib"
  compileSdk 36
  minSdk 24
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
""")
    write(root_alib, "src/main/res/values/strings.xml", "<resources><string name=\"root_label\">RootLib</string></resources>\n")
    write(root_alib, "src/main/kotlin/com/example/rootalib/RootLib.kt", """\
package com.example.rootalib

object RootLib {
    fun tag(): String = "rootalib"
    fun labelId(): Int = R.string.root_label
}
""")
    write(root_alib, "src/test/kotlin/com/example/rootalib/RootLibTest.kt", """\
package com.example.rootalib

import org.junit.Assert.assertEquals
import org.junit.Test

class RootLibTest {
    @Test fun checksTag() { assertEquals("rootalib", RootLib.tag()) }
}
""")
    assert tandoor(bin_path, root_alib, "check")["modules"] == 1
    tandoor(bin_path, root_alib, "lock", want_json=False)
    built_alib = tandoor(bin_path, root_alib, "build", "--once", "--locked")
    assert Path(built_alib["aar"]).is_file()
    tested_alib = tandoor(bin_path, root_alib, "test", "--once")
    assert tested_alib["passed"] == 1 and tested_alib["failed"] == 0
    assert "this project has no application" in json.dumps(tandoor(bin_path, root_alib, "run", "--once", ok=False))

    # 3. Root-module Android application (`:` is `androidApplication`)
    root_app = tmp_dir / "root-app"
    write(root_app, "tandoor.xdl", """\
project {
  name "solo-app"
  tools { kotlin "2.3.0" }
}

androidApplication {
  namespace "com.example.solo"
  applicationId "com.example.solo"
  versionCode 1
  versionName "1.0"
  compileSdk 36
  minSdk 24
  targetSdk 36
}
""")
    write(root_app, "src/main/AndroidManifest.xml", """\
<manifest xmlns:android="http://schemas.android.com/apk/res/android">
  <application android:label="Solo"/>
</manifest>
""")
    write(root_app, "src/main/kotlin/com/example/solo/Solo.kt", """\
package com.example.solo

class Solo {
    fun ok(): Boolean = true
}
""")
    assert tandoor(bin_path, root_app, "check")["modules"] == 1
    tandoor(bin_path, root_app, "lock", want_json=False)
    built_app = tandoor(bin_path, root_app, "build", "--once", "--locked")
    apk = Path(built_app["apk"])
    assert apk.is_file() and apk.name == "solo-app-debug.apk", apk
    # Publishing an androidApplication is refused cleanly
    pub_app_err = tandoor(bin_path, root_app, "publish", ":", "--group", "com.example", "--version", "1.0",
                       "--repo", str(m2_repo), "--once", ok=False)
    assert "not a library" in json.dumps(pub_app_err), pub_app_err
    # Clean rebuild matches byte for byte
    clean_app = tandoor(bin_path, root_app, "build", "--once", "--locked", "--offline",
                     env={"TANDOOR_OUT": str(tmp_dir / "clean-out-root-app")})
    assert sha256(apk) == sha256(clean_app["apk"])
    print("  [ok] root-module `:` projects: JVM library, Android library, Android application (byte-for-byte)")


def check_consumer_project(bin_path, m2_repo, tmp_dir):
    """Second Tandoor project consuming published local Maven JAR & AAR via file:// repository."""
    consumer = tmp_dir / "consumer-app"
    repo_url = f"file://{m2_repo.resolve()}"
    write(consumer, "tandoor.xdl", f"""\
project {{
  name "consumer"
  repositories ["{repo_url}", :google, :mavenCentral]
  tools {{ kotlin "2.3.0" }}
  defaults [
    Module {{ java 17 }},
    Android {{ compileSdk 36, minSdk 24 }},
  ]
}}
""")
    write(consumer, "app/tandoor.xdl", """\
androidApplication {
  namespace "com.example.consumer"
  applicationId "com.example.consumer"
  versionCode 1
  versionName "1.0"
  targetSdk 36

  dependencies {
    implementation [
      "com.example.tandoorpub:ui-android:1.0.0",
      "com.example.root:root-jvm:0.1.0",
    ]
  }
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
  }
}
""")
    write(consumer, "app/src/main/AndroidManifest.xml", """\
<manifest xmlns:android="http://schemas.android.com/apk/res/android">
  <application android:label="@string/ui_greeting"/>
</manifest>
""")
    write(consumer, "app/src/main/kotlin/com/example/consumer/Consumer.kt", """\
package com.example.consumer

import com.example.core.CoreGreeting
import com.example.root.RootMath
import com.example.ui.UiBanner

object Consumer {
    fun message(): String = UiBanner.banner("Consumer") + " / " + CoreGreeting.format("Transitive") + " / " + RootMath.answer()
    fun uiStringId(): Int = com.example.ui.R.string.ui_greeting
}
""")
    write(consumer, "app/src/test/kotlin/com/example/consumer/ConsumerTest.kt", """\
package com.example.consumer

import org.junit.Assert.assertEquals
import org.junit.Test

class ConsumerTest {
    @Test fun usesPublishedLibraries() {
        assertEquals("[UI] Hello, Consumer! / Hello, Transitive! / 42", Consumer.message())
    }
}
""")

    tandoor(bin_path, consumer, "lock", want_json=False)
    built = tandoor(bin_path, consumer, "build", "--once", "--locked")
    apk = Path(built["apk"])
    assert apk.is_file(), apk
    with ZipFile(apk) as zf:
        assert zf.read("assets/ui-info.txt") == b"published-ui-asset\n"

    # Unit test executes classes from published JAR, AAR, and transitive JAR dependency
    tested = tandoor(bin_path, consumer, "test", "--once")
    assert tested["passed"] == 1 and tested["failed"] == 0, tested

    # Clean rebuild in a fresh output directory matches byte for byte
    clean = tandoor(bin_path, consumer, "build", "--once", "--locked", "--offline",
                 env={"TANDOOR_OUT": str(tmp_dir / "clean-out-consumer")})
    assert sha256(apk) == sha256(clean["apk"]), (sha256(apk), sha256(clean["apk"]))
    print("  [ok] consumer project: resolves published local Maven JAR & AAR, passes tests, byte-for-byte APK")


def check_versions_and_snapshots(bin_path, tmp_dir):
    """Metadata of several versions, and timestamped snapshots, in a folder and over HTTP, up to an app that uses them."""
    proj, local, served = tmp_dir / "snap", tmp_dir / "snap-local", tmp_dir / "snap-served"
    write(proj, "tandoor.xdl", """\
project {
  name "snap"
  tools { kotlin "2.3.0" }
  defaults [Module { java 17 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    for module, block in (("core", "jvmLibrary {"), ("ui", """androidLibrary {
  namespace "com.example.snap.ui"
  dependencies { api [:projects.core] }""")):
        write(proj, f"{module}/tandoor.xdl", block + """
  publishing { group "com.example.snap", version "1.2-SNAPSHOT" }
}
""")
    core = write(proj, "core/src/main/kotlin/com/example/snap/Core.kt",
                 'package com.example.snap\n\nobject Core { fun text(): String = "core-1" }\n')
    write(proj, "ui/src/main/kotlin/com/example/snap/ui/Ui.kt",
          'package com.example.snap.ui\n\nimport com.example.snap.Core\n\nobject Ui { fun text(): String = "ui " + Core.text() }\n')
    asset = write(proj, "ui/src/main/assets/snap.txt", "asset-1\n")
    tandoor(bin_path, proj, "lock", want_json=False)

    class Maven(BaseHTTPRequestHandler):
        """A repository that keeps what it gets."""
        def log_message(self, *args):
            pass

        def do_PUT(self):
            write(served, self.path.lstrip("/"), self.rfile.read(int(self.headers["Content-Length"])))
            self.send_response(201)
            self.end_headers()

        def do_GET(self):
            file = served / self.path.lstrip("/")
            self.send_response(200 if file.is_file() else 404)
            self.end_headers()
            if file.is_file():
                self.wfile.write(file.read_bytes())

    folder = "com/example/snap"
    with maven_server(Maven) as origin:
        def publish(module, epoch, *flags):
            """To both places, which must then have the same files."""
            env = {"SOURCE_DATE_EPOCH": str(epoch), "TANDOOR_PUBLISH_TOKEN": "mock-bearer-token", "NO_PROXY": "*"}
            args = [bin_path, proj, "publish", module, "--once", "--locked", *flags, "--repo"]
            report = tandoor(*args, str(local), "--offline", env=env)
            remote = tandoor(*args, origin, env=env)
            assert remote["snapshot"] == report["snapshot"], (report, remote)
            assert files_of(local) == files_of(served), sorted(files_of(local).keys() ^ files_of(served).keys())
            verify_maven_sidecars(report["file"], report["pom"], *report["metadata"])
            return report

        def files_in(artifact, version="1.2-SNAPSHOT"):
            """The metadata in the folder of a snapshot: its time, its number, and the version in the name of each file."""
            root = ET.parse(local / folder / artifact / version / "maven-metadata.xml").getroot()
            assert [root.findtext(k) for k in ("groupId", "artifactId", "version")] == ["com.example.snap", artifact, version]
            v = root.find("versioning")
            return (v.findtext("snapshot/timestamp"), v.findtext("snapshot/buildNumber"), v.findtext("lastUpdated"),
                    {e.findtext("extension"): (e.findtext("value"), e.findtext("updated")) for e in v.findall("snapshotVersions/snapshotVersion")})

        first = {m: publish(f":{m}", EPOCH) for m in ("core", "ui")}
        for module, extension in (("core", "jar"), ("ui", "aar")):
            report, value = first[module], "1.2-20261225.133700-1"
            assert (report["version"], report["snapshot"]) == ("1.2-SNAPSHOT", value), report
            assert Path(report["file"]) == local / folder / module / f"1.2-SNAPSHOT/{module}-{value}.{extension}", report
            assert files_in(module) == ("20261225.133700", "1", "20261225133700",
                                        {e: (value, "20261225133700") for e in (extension, "pom")})
            assert versions_of(local / folder / module / "maven-metadata.xml") == ("1.2-SNAPSHOT", None, ["1.2-SNAPSHOT"], "20261225133700")
        assert "<version>1.2-SNAPSHOT</version>" in Path(first["ui"]["pom"]).read_text(encoding="utf-8")

        app = tmp_dir / "snap-app"
        write(app, "tandoor.xdl", f"""\
project {{
  name "snap-app"
  repositories ["{served.resolve().as_uri()}", :google, :mavenCentral]
  tools {{ kotlin "2.3.0" }}
  defaults [Module {{ java 17 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""")
        write(app, "app/tandoor.xdl", """\
androidApplication {
  namespace "com.example.snapapp"
  applicationId "com.example.snapapp"
  versionCode 1
  versionName "1.0"
  targetSdk 36
  dependencies { implementation ["com.example.snap:ui:1.2-SNAPSHOT"] }
}
""")
        write(app, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write(app, "app/src/main/kotlin/com/example/snapapp/App.kt",
              'package com.example.snapapp\n\nobject App { fun text(): String = com.example.snap.ui.Ui.text() + com.example.snap.Core.text() }\n')

        def built(what):
            """The APK, the same as that of a clean build."""
            apk, clean = (Path(tandoor(bin_path, app, "build", "--once", "--locked", "--offline", env=e)["apk"]).read_bytes()
                          for e in ({}, {"TANDOOR_OUT": str(tmp_dir / f"snap-clean-{what}")}))
            assert apk == clean, what
            return apk

        def asset_in(apk):
            with ZipFile(io.BytesIO(apk)) as z:
                return z.read("assets/snap.txt"), b"core-1" in b"".join(z.read(n) for n in z.namelist() if n.endswith(".dex"))

        def pinned():
            text = (app / "tandoor.lock").read_text(encoding="utf-8")
            for module, extension in (("core", "jar"), ("ui", "aar")):
                file, = [f for f in served.glob(f"{folder}/{module}/1.2-SNAPSHOT/*.{extension}") if f.name in text]
                assert f"com.example.snap:{module}:1.2-SNAPSHOT {module}-1.2-SNAPSHOT.{extension} {sha256(file)}" in text, text
                yield file.name

        tandoor(bin_path, app, "lock", want_json=False)
        assert list(pinned()) == ["core-1.2-20261225.133700-1.jar", "ui-1.2-20261225.133700-1.aar"]
        old_lock, old = (app / "tandoor.lock").read_text(encoding="utf-8"), built("first")
        assert asset_in(old) == (b"asset-1\n", True)

        # The next publication of the same version stands beside the first one.
        core.write_text(core.read_text(encoding="utf-8").replace("core-1", "core-2"), encoding="utf-8")
        asset.write_text("asset-2\n", encoding="utf-8")
        later = {m: publish(f":{m}", EPOCH + 3600) for m in ("core", "ui")}
        assert later["core"]["snapshot"] == "1.2-20261225.143700-2" and Path(first["core"]["file"]).is_file(), later
        assert files_in("ui")[:3] == ("20261225.143700", "2", "20261225143700")
        assert versions_of(local / folder / "ui/maven-metadata.xml") == ("1.2-SNAPSHOT", None, ["1.2-SNAPSHOT"], "20261225143700")
        assert built("still") == old and (app / "tandoor.lock").read_text(encoding="utf-8") == old_lock
        tandoor(bin_path, app, "lock", want_json=False)
        assert list(pinned()) == ["core-1.2-20261225.143700-2.jar", "ui-1.2-20261225.143700-2.aar"]
        assert asset_in(built("second")) == (b"asset-2\n", False)

        # Releases, the second one of an older line.
        for version, versions in (("1.2", ["1.2-SNAPSHOT", "1.2"]), ("1.1.1", ["1.2-SNAPSHOT", "1.2", "1.1.1"]), ("1.2", ["1.2-SNAPSHOT", "1.2", "1.1.1"])):
            report = publish(":core", EPOCH + 7200, "--version", version)
            assert report["snapshot"] is None and Path(report["file"]).name == f"core-{version}.jar", report
            assert versions_of(report["metadata"][0]) == (version, version, versions, "20261225153700")
        report = publish(":core", EPOCH + 7201, "--version", "1.3-SNAPSHOT")
        assert versions_of(report["metadata"][1]) == ("1.3-SNAPSHOT", "1.2", ["1.2-SNAPSHOT", "1.2", "1.1.1", "1.3-SNAPSHOT"], "20261225153701")

    # Metadata that is about something else, or is none, is not replaced, and nothing beside it is written.
    for file, text in ((f"{folder}/core/maven-metadata.xml", "<metadata><artifactId>other</artifactId></metadata>"), (f"{folder}/core/1.2-SNAPSHOT/maven-metadata.xml", "<metadata>")):
        good = (local / file).read_bytes()
        write(local, file, text)
        before = files_of(local)
        refused = tandoor(bin_path, proj, "publish", ":core", "--repo", str(local), "--once", "--locked", "--offline", ok=False)
        assert f"{file}: " in json.dumps(refused) and files_of(local) == before, refused
        write(local, file, good)
    print("  [ok] maven-metadata.xml and timestamped snapshots: local and loopback HTTP, pinned in a consumer, byte-for-byte APK")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tandoor", default=default_tandoor_bin())
    args = parser.parse_args()
    with TemporaryDirectory(prefix="tandoor-lib-pub-") as d:
        tmp = Path(d)
        m2 = tmp / "m2"
        check_library_only_and_publish(args.tandoor, m2, tmp)
        check_root_projects(args.tandoor, m2, tmp)
        check_consumer_project(args.tandoor, m2, tmp)
        check_versions_and_snapshots(args.tandoor, tmp)
    print("All library-only, root-module, and Maven publishing checks passed.")


if __name__ == "__main__":
    main()
