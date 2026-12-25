"""Compare a fresh detached Element X checkout with Kiln without accepting gaps."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess

from import_ci import import_variant, refused


REVISION = "608f229d28723c9d22af28c4be198c80e0c5e534"
VARIANT = "fdroidDebug"


def diagnostics(messages):
    # Long plugin messages list every module that applied the same plugin.
    plugins = """Io_element_androidCommonPlugin Io_element_androidComposeApplicationPlugin
        Io_element_androidComposeLibraryPlugin Io_element_androidLibraryPlugin
        Io_element_androidRootPlugin Io_element_jvmLibraryPlugin
        LicenseePlugin PaparazziPlugin"""
    expected = set(plugins.split())
    expected.update({
        "- :app: Kiln cannot verify Gradle's task :app:copyFdroidDebugLicenseeReportToAssets wired to :app:mergeFdroidDebugAssets",
        "- :app: Kiln cannot verify Gradle's task :app:licenseeAndroidFdroidDebug wired to :app:copyFdroidDebugLicenseeReportToAssets",
    })
    if not messages or messages[0] != "Kiln would build something else than Gradle here:":
        raise AssertionError("Comparison did not run\n" + "\n".join(messages[:12])[:2400])
    if not messages[-1].startswith("Say it in the build files"):
        raise AssertionError("Incomplete comparison result")
    actual = []
    for message in messages[1:-1]:
        match = re.fullmatch(r"- the plugin (\w+) \(.+\): Kiln does not know what it does", message)
        actual.append(match[1] if match else message)
    if Counter(actual) != Counter(expected):
        added = list((Counter(actual) - Counter(expected)).elements())
        missing = sorted(expected - set(actual))
        raise AssertionError(f"Unexpected diagnostics: {added}\nMissing diagnostics: {missing}"[:2400])


def compare(root, messages):
    diagnostics(messages)
    model = json.loads((root / ".kiln/gradle.json").read_text())
    modules = model["modules"]
    expected = {"androidApplication": 1, "androidLibrary": 264, "jvmLibrary": 5, "none": 92}
    if model["variant"] != VARIANT or Counter(m["kind"] for m in modules) != expected:
        raise AssertionError("Element X variant or module graph changed")
    app = next(m for m in modules if m["path"] == ":app")
    login = next(m for m in modules if m["path"] == ":features:login:impl")
    matrix = next(m for m in modules if m["path"] == ":libraries:matrix:api")
    assert app["effective"]["resourceValues"]["string/app_name"]["value"] == '"Element X dbg"'
    assert app["effective"]["resourceValues"]["string/login_redirect_scheme"]["value"] == '"io.element.android.debug"'
    assert app["effective"]["placeholderValues"]["elementMobileLinkPath"]["value"] == '"/element/"'
    assert login["effective"]["placeholderValues"]["elementClassicPackage"]["value"] == '"im.vector.app.debug"'
    assert login["android"]["constantsInEffect"]["elementMobileLinkPath"]["value"] == '"/element/"'
    assert matrix["android"]["constantsInEffect"]["OAUTH_CLIENT_URI_PATH"]["value"] == '"apps/android"'
    app_xdl = (root / "app/kiln.xdl").read_text()
    abi = app["android"]["splits"]["abi"]
    assert abi["enable"] and abi["universalApk"]
    assert abi["include"] == ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"]
    assert app["effective"]["abiSplitUnsupported"] == ["per-ABI versionCode"]
    assert app["android"]["declaredVersionCode"] == 20261203
    assert app["effective"]["versionCode"] == app["android"]["versionCode"] == 202612030
    assert "versionCode 202612030" in app_xdl
    offsets = {"arm64-v8a": 2, "armeabi-v7a": 1, "x86": 3, "x86_64": 4}
    assert app["android"]["splits"]["abi"] == {
        "enable": True, "include": sorted(offsets), "universalApk": True, "versionCodeOffsets": offsets,
    }
    assert "abiSplitUnsupported" not in app["effective"]
    assert sorted(app["effective"]["abiFilters"]) == sorted(offsets)
    assert 'versionCodeOffsets ["arm64-v8a": 2, "armeabi-v7a": 1, "x86": 3, "x86_64": 4]' in app_xdl
    assert '"string/app_name": "Element X dbg"' in app_xdl
    assert '"string/login_redirect_scheme": "io.element.android.debug"' in app_xdl
    assert 'OAUTH_CLIENT_URI_PATH: "apps/android"' in (root / "libraries/matrix/api/kiln.xdl").read_text()
    assert app["android"]["standardDebugCredentials"] is True
    assert app["effective"]["signing"]["file"] == str(root / "app/signature/debug.keystore")
    assert app["effective"]["signing"]["alias"] == "androiddebugkey"
    assert 'debugKeystore "signature/debug.keystore"' in app_xdl
    revision = subprocess.check_output(["git", "rev-parse", "--short=8", "HEAD"], cwd=root, text=True).strip()
    for field, kind, value in [("GIT_REVISION", "revision", revision), ("GIT_BRANCH_NAME", "branch", "HEAD")]:
        provider = app["android"]["constantsInEffect"][field]
        assert provider["value"] is None and provider["git"] == kind
        assert app["effective"]["buildConfigFields"][field] == ["String", f'"{value}"']
    assert app["android"]["constantsInEffect"]["GIT_REVISION"]["short"] == 8
    assert "GIT_REVISION: { git :revision, short 8 }" in app_xdl
    assert "GIT_BRANCH_NAME: { git :branch }" in app_xdl
    lock = (root / "kiln.lock").read_text()
    if app["agp"] != "9.5.3" or 'androidPlugin "9.5.3"' not in (root / "kiln.xdl").read_text():
        raise AssertionError("Element X did not import the 9.5.3 Android plugin profile")
    assert "[tool sqldelight]\n" in lock and "app.cash.sqldelight:compiler-env:2.4.1" in lock
    for module, database in [("cachestore", "Cache"), ("push", "Push"), ("session-storage", "Session")]:
        path = f":libraries:{module}:impl"
        library = next(m for m in modules if m["path"] == path)
        sql = library["sqlDelight"]
        assert sql["database"] == f"{database}Database" and sql["verifyMigrations"] is True
        assert sql["packageName"] == library["android"]["namespace"]
        assert f"task {path}:generateDebug{database}DatabaseInterface wired to {path}:compileDebugKotlin" in app["extraWork"]
        folder = root / "libraries" / module / "impl"
        assert str(folder / f"build/generated/sqldelight/code/{database}Database/debug") in library["variantSources"]["kotlin"]
        xdl = (folder / "kiln.xdl").read_text()
        assert f'database "{database}Database"' in xdl and "verifyMigrations true" in xdl
    # The Matrix SDK comes from an Ivy release folder without a Maven POM.
    # Check the actual Gradle AAR and the locked file against the pinned bytes.
    sdk = "org.matrix.rustcomponents:sdk-android:26.12.20-nightly"
    checksum = "eaa33833f9f14b57da01ecd3a9d3041b13020bc9596755bd290f7142ea7ff27b"
    archive, = next(entry["files"] for entry in app["runtime"] if entry.get("lib") == sdk)
    digest = hashlib.sha256()
    with open(archive, "rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    if digest.hexdigest() != checksum or f"library {sdk} {Path(archive).name} {checksum} " not in lock:
        raise AssertionError("Matrix SDK artifact changed or is missing from the lock")

    for field, section, count in [
        ("compile", "compile :app", 298), ("runtime", "runtime :app", 465),
        ("testCompile", "compile :app@test", 354), ("testRuntime", "runtime :app@test", 517),
    ]:
        entries = sorted(app[field], key=lambda e: e["rank"])
        gradle = [e.get("module") or e["lib"] for e in entries]
        body = lock.split(f"[{section} {VARIANT}]\n")[1].split("\n[")[0]
        kiln = [line.split("#")[0] for line in body.strip().splitlines()]
        if field.startswith("test"):
            kiln.remove(":app")  # Gradle supplies the tested app separately.
        if len(gradle) != count or Counter(gradle) != Counter(kiln):
            raise AssertionError(f"{field} changed: expected {count}, Gradle {len(gradle)}, Kiln {len(kiln)}")
        # The unit test runtime order already differs at this revision.
        if field != "testRuntime" and kiln != gradle:
            raise AssertionError(f"{field} order differs from Gradle")
    if "last import did not pass" not in refused(root, "build", "--locked", "--offline")[0]:
        raise AssertionError("The import refusal did not block the build")
    print("270 modules, 465 ordered runtime entries, 10 known diagnostics, build blocked")


def check(root):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    branch = subprocess.check_output(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=root, text=True).strip()
    if revision != REVISION or branch != "HEAD":
        raise ValueError(f"Use a detached checkout of Element X at {REVISION}")
    if ((root / ".kiln").exists() or (root / "kiln.xdl").exists() or (root / "kiln.lock").exists()
            or subprocess.check_output(["git", "status", "--porcelain"], cwd=root)):
        raise ValueError("Use a fresh disposable checkout")
    advice = []
    compare(root, import_variant(root, VARIANT, advice))
    assert sorted(note.split()[0] for note in advice) == [
        "Dependency-Check", "Detekt", "Firebase", "Gradle", "Kover", "Module", "ktlint-gradle",
    ], advice


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    check(parser.parse_args().project.resolve())
