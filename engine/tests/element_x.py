"""Compare a fresh detached Element X checkout with Tandoor without accepting gaps."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from xml.etree import ElementTree
from zipfile import ZipFile

from import_ci import tandoor


REVISION = "608f229d28723c9d22af28c4be198c80e0c5e534"
VARIANT = "fdroidDebug"


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def compare(root, report):
    if report.get("variant") != VARIANT or report.get("gaps") != [] or (root / ".tandoor/import-pending").exists():
        raise AssertionError("Expected a resolved, gap-free Element X import")
    if report.get("order") != []:
        raise AssertionError(f"Expected Gradle classpath order in every module, got {report.get('order')}")
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    modules = model["modules"]
    expected = {"androidApplication": 1, "androidLibrary": 264, "jvmLibrary": 5, "none": 92}
    if model["variant"] != VARIANT or Counter(m["kind"] for m in modules) != expected:
        raise AssertionError("Element X variant or module graph changed")
    evidence = Counter(name for m in [model, *modules] for name in m.get("elementConventions", {}))
    assert evidence == {
        "Io_element_androidCommonPlugin": 273, "Io_element_androidRootPlugin": 1,
        "Io_element_androidLibraryPlugin": 125, "Io_element_androidComposeLibraryPlugin": 139,
        "Io_element_androidComposeApplicationPlugin": 1, "Io_element_jvmLibraryPlugin": 3,
    }, evidence
    for path in (":libraries:compound", ":tests:uitests"):
        module = next(m for m in modules if m["path"] == path)
        assert module["paparazziResources"] == "preparePaparazziDebugResources"
        assert "**/screenshot/**" in module["testRun"]["excludeClasses"]
        assert module["paparazzi"]["packages"] and module["paparazzi"]["test"]["reportType"] == "legacy"
        assert "paparazzi" in (root / path[1:].replace(":", "/") / "tandoor.xdl").read_text()
    app = next(m for m in modules if m["path"] == ":app")
    login = next(m for m in modules if m["path"] == ":features:login:impl")
    matrix = next(m for m in modules if m["path"] == ":libraries:matrix:api")
    assert app["effective"]["resourceValues"]["string/app_name"]["value"] == '"Element X dbg"'
    assert app["effective"]["resourceValues"]["string/login_redirect_scheme"]["value"] == '"io.element.android.debug"'
    assert app["effective"]["placeholderValues"]["elementMobileLinkPath"]["value"] == '"/element/"'
    assert login["effective"]["placeholderValues"]["elementClassicPackage"]["value"] == '"im.vector.app.debug"'
    assert login["android"]["constantsInEffect"]["elementMobileLinkPath"]["value"] == '"/element/"'
    assert matrix["android"]["constantsInEffect"]["OAUTH_CLIENT_URI_PATH"]["value"] == '"apps/android"'
    app_xdl = (root / "app/tandoor.xdl").read_text()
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
    assert 'OAUTH_CLIENT_URI_PATH: "apps/android"' in (root / "libraries/matrix/api/tandoor.xdl").read_text()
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
    lock = (root / "tandoor.lock").read_text()
    assert 'licenseeAsset "licensee-artifacts.json"' in app_xdl
    rows = lock.split("[licensee :app fdroidDebug]\n")[1].split("\n[")[0].strip().splitlines()
    assert len(rows) == 371 and rows[1] == app["licensee"]["sha256"]
    assert [json.loads(row) for row in rows[2:]] == app["licensee"]["artifacts"]
    # POM-only components must survive even though no runtime file bears their coordinates.
    ids = {f"{x['groupId']}:{x['artifactId']}:{x['version']}" for x in app["licensee"]["artifacts"]}
    assert len(ids - {e.get("lib") for e in app["runtime"]}) == 106
    assert not (root / "app/build/reports/licensee").exists()
    if app["agp"] != "9.5.3" or 'androidPlugin "9.5.3"' not in (root / "tandoor.xdl").read_text():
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
        xdl = (folder / "tandoor.xdl").read_text()
        assert f'database "{database}Database"' in xdl and "verifyMigrations true" in xdl
    # The Matrix SDK comes from an Ivy release folder without a Maven POM.
    # Check the actual Gradle AAR and the locked file against the pinned bytes.
    sdk = "org.matrix.rustcomponents:sdk-android:26.12.20-nightly"
    checksum = "eaa33833f9f14b57da01ecd3a9d3041b13020bc9596755bd290f7142ea7ff27b"
    archive, = next(entry["files"] for entry in app["runtime"] if entry.get("lib") == sdk)
    if file_sha256(archive) != checksum or f"library {sdk} {Path(archive).name} {checksum} " not in lock:
        raise AssertionError("Matrix SDK artifact changed or is missing from the lock")

    for field, section, count in [
        ("compile", "compile :app", 298), ("runtime", "runtime :app", 465),
        ("testCompile", "compile :app@test", 354), ("testRuntime", "runtime :app@test", 517),
    ]:
        entries = sorted(app[field], key=lambda e: e["rank"])
        gradle = [e.get("module") or e["lib"] for e in entries]
        body = lock.split(f"[{section} {VARIANT}]\n")[1].split("\n[")[0]
        tandoor = [line.split("#")[0] for line in body.strip().splitlines()]
        if field.startswith("test"):
            tandoor.remove(":app")  # Gradle supplies the tested app separately.
        if len(gradle) != count or Counter(gradle) != Counter(tandoor):
            raise AssertionError(f"{field} changed: expected {count}, Gradle {len(gradle)}, Tandoor {len(tandoor)}")
        if tandoor != gradle:
            raise AssertionError(f"{field} order differs from Gradle")
    print("270 modules, 465 ordered runtime entries, 6 reviewed conventions, 2 Paparazzi libraries imported")


def reference_apks(root):
    """Compare the Gradle deliverables with the imported split and license model."""
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    app = next(m for m in model["modules"] if m["path"] == ":app")
    android = app["android"]
    offsets = android["splits"]["abi"]["versionCodeOffsets"]
    expected = {**offsets, "universal": 0}
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    folder = root / "app/build/outputs/apk/fdroid/debug"
    packages = set()
    for apk in sorted(folder.glob("*.apk")):
        subprocess.run([tools / "apksigner", "verify", apk], check=True)
        subprocess.run([tools / "zipalign", "-c", "4", apk], check=True)
        badging = subprocess.check_output([tools / "aapt2", "dump", "badging", apk], text=True)
        package = re.search(r"^package: name='([^']+)' versionCode='(\d+)'", badging)
        if not package:
            raise ValueError(f"Missing package identity in {apk.name}")
        packages.add(package[1])
        with ZipFile(apk) as archive:
            abi_set = {n.split("/")[1] for n in archive.namelist() if n.startswith("lib/") and n.endswith(".so")}
            if abi_set == set(offsets):
                abi = "universal"
            elif len(abi_set) == 1:
                abi, = abi_set
            else:
                raise ValueError(f"Unexpected native libraries in {apk.name}: {abi_set}")
            if abi not in expected or int(package[2]) != android["versionCode"] + expected.pop(abi):
                raise ValueError(f"Duplicate or invalid split {abi} in {apk.name}")
            data = archive.read("assets/licensee-artifacts.json")
            if hashlib.sha256(data).hexdigest() != app["licensee"]["sha256"]:
                raise ValueError(f"Licensee payload changed in {apk.name}")
            if "classes.dex" not in archive.namelist():
                raise ValueError(f"Missing bytecode in {apk.name}")
        print(f"Verified signed Gradle APK {apk.name} ({abi}, {package[2]})")
    if expected or packages != {app["effective"]["applicationId"]}:
        raise ValueError(f"Missing splits {sorted(expected)} or unexpected app IDs {sorted(packages)}")


def verify_paparazzi_order(module, modules, lock, aars, config):
    """Reconstruct the three ordered inputs from the locked Android dependencies."""
    section = f"[paparazzi {module['path']} debug]\n"
    order = lock.split(section)[1].split("\n[")[0].strip().splitlines()
    archives = {coord: (filename, digest) for coord, filename, digest in
                re.findall(r"^library (\S+) (\S+\.aar) (\S+) ", lock, re.MULTILINE)}
    spec = module["paparazzi"]
    packages = [module["android"]["namespace"]]
    expected = {"packages": [], "resources": [], "assets": []}
    projects = []
    external = {"resources": [], "assets": []}
    for coord in order:
        if coord.startswith(":"):
            dep = modules[coord]
            if dep["kind"] == "jvmLibrary":
                continue
            if coord not in spec["withoutSymbols"]:
                expected["packages"].append(coord)
                packages.append(dep["android"]["namespace"])
            projects.append(os.path.relpath(dep["dir"], module["dir"]))
            expected["resources"].append(coord)
            expected["assets"].append(coord)
        elif coord in archives:
            filename, digest = archives[coord]
            aar = Path(aars[coord])
            if aar.name != filename or file_sha256(aar) != digest:
                raise AssertionError(f"Gradle AAR differs from lock for {coord}")
            with ZipFile(aar) as archive:
                expected["packages"].append(coord)
                packages.append(ElementTree.fromstring(archive.read("AndroidManifest.xml")).attrib["package"])
                for key, directory in [("resources", "res"), ("assets", "assets")]:
                    if any(name.startswith(directory + "/") for name in archive.namelist()):
                        expected[key].append(coord)
                        external[key].append(f"{aar.stem}/{directory}")

    for key, entries in expected.items():
        assert entries == spec[key], (module["path"], "lock", key)
    assert packages == config["resourcePackageNames"], (module["path"], "resourcePackageNames")
    assert config["projectResourceDirs"] == ["src/main/res", "src/debug/res"]
    assert config["projectAssetDirs"][:2] == ["src/main/assets", "src/debug/assets"]
    # AGP can use a different producer for a module with no resources.
    for field, prefix, start in [("moduleResourceDirs", "packaged_res", 0), ("projectAssetDirs", "assets", 2)]:
        dirs = [d.split(f"/build/intermediates/{prefix}/debug/")[0] for d in config[field][start:]]
        assert dirs == projects, (module["path"], field)
    # Compare the exploded archive name and directory, independent of the cache root and transform hash.
    for field, key in [("aarExplodedDirs", "resources"), ("aarAssetDirs", "assets")]:
        dirs = ["/".join(Path(d).parts[-2:]) for d in config[field]]
        assert dirs == external[key], (module["path"], field)


def verify_test_resources(root):
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    by_path = {m["path"]: m for m in model["modules"]}
    lock = (root / "tandoor.lock").read_text()
    aars = json.loads((root / ".tandoor/audit-aars.json").read_text())
    for module, package, counts in [
        ("libraries/compound", "io.element.android.compound", (58, 2, 0, 34, 2, 0)),
        ("tests/uitests", "ui", (292, 2, 189, 93, 191, 5)),
    ]:
        config = json.loads((root / module / "build/intermediates/paparazzi/debug/resources.json").read_bytes())
        fields = ("resourcePackageNames", "projectResourceDirs", "moduleResourceDirs",
                  "aarExplodedDirs", "projectAssetDirs", "aarAssetDirs")
        assert config["mainPackage"] == config["resourcePackageNames"][0] == package
        assert str(config["targetSdkVersion"]) == "37"
        assert tuple(len(config[key]) for key in fields) == counts, module
        verify_paparazzi_order(by_path[":" + module.replace("/", ":")], by_path, lock, aars, config)
        print(f"{module}: verified ordered Paparazzi resource inputs for {package}")


def verify_tasks(root, build_apks=False):
    # Optional live reference run on the pinned checkout, separate from import.
    # Screenshot classes are excluded, but ordinary test tasks still use Paparazzi.
    probe = root / ".tandoor/audit.gradle"
    probe.write_text("""\
// A requested task containing "paparazzi" changes test selection in Element X.
gradle.projectsEvaluated {
    if (gradle.parent == null) gradle.rootProject.tasks.register("tandoorAuditResources") {
        dependsOn(":libraries:compound:preparePaparazziDebugResources", ":tests:uitests:preparePaparazziDebugResources")
    }
}
gradle.taskGraph.whenReady {
    if (gradle.parent != null) return
    def root = gradle.rootProject
    def archives = [:]
    [":libraries:compound", ":tests:uitests"].each { path ->
        def p = root.project(path)
        def test = p.tasks.getByName("testDebugUnitTest")
        assert "**/screenshot/**" in test.excludes
        assert "preparePaparazziDebugResources" in test.taskDependencies.getDependencies(test)*.name
        assert p.tasks.names.containsAll(["removeOldSnapshots", "pruneObsoleteSnapshots"])
        def external = p.configurations.debugRuntimeClasspath.incoming.artifactView {
            componentFilter { it instanceof org.gradle.api.artifacts.component.ModuleComponentIdentifier }
        }
        external.artifacts.artifacts.each { artifact ->
            if (artifact.file.name.endsWith(".aar")) {
                archives[artifact.id.componentIdentifier.displayName] = artifact.file.absolutePath
            }
        }
    }
    root.file(".tandoor/audit-aars.json").text = groovy.json.JsonOutput.toJson(archives)
    assert root.tasks.names.contains("koverVerifyAll")
    root.allprojects.each { p ->
        if (p.plugins.hasPlugin("io.element.android-common")) assert p.tasks.names.contains("detektFull")
    }
}
""")
    # AGP schedules one packaging worker per ABI plus the universal APK.
    # Avoid packaging several copies of the native SDK at once. A fresh
    # reference job has no subsequent build to consume local cache entries.
    assembly = [
        "--max-workers=1", "--no-build-cache", "-Pkotlin.compiler.execution.strategy=in-process",
        ":app:assembleFdroidDebug",
    ] if build_apks else []
    subprocess.run(["./gradlew", "-q", "--stacktrace", "--no-configuration-cache", "--no-configure-on-demand",
                    "-Dorg.gradle.unsafe.isolated-projects=false", "-I", str(probe),
                    ":app:copyFdroidDebugLicenseeReportToAssets", ":tandoorAuditResources",
                    *assembly], cwd=root, check=True)
    verify_test_resources(root)
    if build_apks:
        reference_apks(root)
    build = root / "app/build"
    report = (build / "reports/licensee/androidFdroidDebug/artifacts.json").read_bytes()
    assert report == (build / "generated/assets/copyFdroidDebugLicenseeReportToAssets/licensee-artifacts.json").read_bytes()
    lock = (root / "tandoor.lock").read_text()
    assert hashlib.sha256(report).hexdigest() == lock.split("[licensee :app fdroidDebug]\n")[1].splitlines()[1]
    print("369 Licensee artifacts match Gradle byte for byte, both unit test tasks depend on Paparazzi")


def check(root):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    branch = subprocess.check_output(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=root, text=True).strip()
    if revision != REVISION or branch != "HEAD":
        raise ValueError(f"Use a detached checkout of Element X at {REVISION}")
    if ((root / ".tandoor").exists() or (root / "tandoor.xdl").exists() or (root / "tandoor.lock").exists()
            or subprocess.check_output(["git", "status", "--porcelain"], cwd=root)):
        raise ValueError("Use a fresh disposable checkout")
    report = tandoor(root, VARIANT, "import")
    compare(root, report)
    advice = report["advice"]
    assert sorted(note.split()[0] for note in advice) == [
        "Dependency-Check", "Detekt", "Element", "Firebase", "Gradle", "Kover", "Licensee", "Module", "Paparazzi", "ktlint-gradle",
    ], advice


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("--verify-tasks", action="store_true", help="also run the pinned Licensee task and inspect unit test wiring")
    parser.add_argument("--reference-apks", action="store_true", help="also check Gradle APKs against the imported model")
    args = parser.parse_args()
    check(args.project.resolve())
    if args.verify_tasks or args.reference_apks:
        verify_tasks(args.project.resolve(), args.reference_apks)
