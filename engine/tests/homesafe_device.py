"""Private Android device qualification gate for matched Gradle and Tandoor APK pairs.

Run on a trusted checkout with the engine tandoor in PATH, JAVA_HOME, ANDROID_HOME,
and a headless apksim runner (either a local instrument.py script or a pinned
apksim Linux Docker image):

  python3 -B engine/tests/homesafe_device.py SOURCE --apksim-image IMAGE
  python3 -B engine/tests/homesafe_device.py SOURCE --instrument-script PATH
  python3 -B engine/tests/homesafe_device.py --pairs PAIRS.json --instrument-script PATH

Runs app, KMP and Android library device suites strictly headless on matched
Gradle and Tandoor APK pairs. Fails on missing tests, timeouts, skipped tests,
one-sided failures, or shared failures. Emits only fixed labels and counts to
stdout/stderr so private names and credentials never reach CI logs.
"""
import argparse
from collections import Counter
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

import homesafe
from homesafe import Blocked

GRANT_PERMISSIONS_MIN_VERSION = (0, 98, 0)
FORBIDDEN_FLAGS = frozenset({
    "--window",
    "--float-on-top",
    "--no-headless",
    "--engine",
    "--live-network",
    "--network",
})
TIMEOUT_PATTERN = re.compile(r"\btimed?\s*out\b|TimeoutException|TestTimedOutException", re.I)
PERMISSION_PATTERN = re.compile(r"ACCESS_LOCAL_NETWORK|RequestPermission|grantRuntimePermission", re.I)
EMPTY_REQUEST_LOG = re.compile(r"--- Last requests to the fake server ---\s*--- Unhandled ---")
SEMVER_TAG_PATTERN = re.compile(r":v?(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$")


@dataclass(frozen=True)
class SuiteSpec:
    index: int
    name: str
    kind: str  # "e2e" or "kmp"
    module: str | None = None
    project_dir: str | None = None
    orchestrator: bool = False
    target_sdk: int | None = None
    instrument_args: tuple[str, ...] = ()
    expected_tests: tuple[str, ...] = ()
    min_tests: int = 1
    android_library: bool = False

    @property
    def kmp_target(self):
        # Android libraries share the single-APK runner, but cannot account
        # for a KMP withDeviceTestBuilder declaration or its Gradle task.
        return self.kind == "kmp" and not self.android_library

    @property
    def redacted_id(self):
        return f"{self.kind}#{self.index}"


@dataclass(frozen=True)
class ApkPair:
    suite: SuiteSpec
    gradle_app: Path
    gradle_test: Path
    tandoor_app: Path
    tandoor_test: Path


@dataclass(frozen=True)
class TestCase:
    classname: str
    name: str
    status: str  # "passed" | "failed" | "skipped"
    timed_out: bool = False
    synthetic: bool = False
    permission_hint: bool = False
    empty_request_log: bool = False

    @property
    def test_id(self):
        return f"{self.classname}#{self.name}"


@dataclass(frozen=True)
class ToolRun:
    tool: str  # "gradle" | "tandoor"
    returncode: int
    wall_seconds: float
    process_timed_out: bool
    xml_valid: bool
    xml_error: str | None
    cases: tuple[TestCase, ...]
    header_tests: int | None = None
    header_failures: int = 0
    header_errors: int = 0
    header_skipped: int = 0


@dataclass(frozen=True)
class RunnerConfig:
    mode: str  # "script" | "docker"
    instrument_script: Path | None = None
    apksim_bin: Path | None = None
    docker_image: str | None = None
    docker_bin: str = "docker"
    grant_permissions: str = "auto"  # "auto" | "on" | "off"
    test_timeout: int = 90
    suite_timeout: int = 900
    e2e_mode: str = "auto"  # honor the imported orchestrator unless explicitly overridden
    kmp_shards: int = 1
    extra_args: tuple[str, ...] = ()


@dataclass(frozen=True)
class SuiteVerdict:
    suite: SuiteSpec
    passed: bool
    gradle: ToolRun
    tandoor: ToolRun
    counts: dict[str, int]
    reasons: tuple[str, ...]
    hints: tuple[str, ...]
    test_details: dict[str, list[str]]


def sanitized_env(work=None):
    keep = ("HOME", "PATH", "JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "LANG", "TMPDIR",
            "DOCKER_HOST", "DOCKER_CONFIG", "TANDOOR_CMDLINE_TOOLS")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    if "ANDROID_HOME" not in env and "ANDROID_SDK_ROOT" in env:
        env["ANDROID_HOME"] = env["ANDROID_SDK_ROOT"]
    if "JAVA_HOME" in env:
        java_bin = str(Path(env["JAVA_HOME"]) / "bin")
        path_entries = env.get("PATH", "").split(os.pathsep) if env.get("PATH") else []
        if path_entries[:1] != [java_bin]:
            env["PATH"] = os.pathsep.join([java_bin, *path_entries]) if path_entries else java_bin
    # Force headless simulator behavior and disable mutable local timing caches.
    env["APKSIM_CANVAS_PREVIEW"] = "0"
    env["APKSIM_TIMINGS"] = "off"
    env["TANDOOR_STRICT_IMPORT"] = "1"
    env["TANDOOR_CACHE"] = "off"
    if work is not None:
        homesafe.isolate_build_home(env, work)
        android_home = work / "android-home"
        android_home.mkdir(parents=True, exist_ok=True)
        env.update(
            TANDOOR_STORE=str(work / "store"),
            ANDROID_USER_HOME=str(android_home),
            GRADLE_USER_HOME=str(work / "gradle-home"),
            GRADLE_OPTS="-Dorg.gradle.daemon=false",
        )
    return env


def validate_extra_args(args):
    for token in args:
        if not isinstance(token, str) or not token:
            raise Blocked("runner: invalid argument")
        if token == "--":
            raise Blocked("runner: passthrough separator not allowed in extra arguments")
        flag = token.split("=", 1)[0]
        if flag in FORBIDDEN_FLAGS:
            raise Blocked(f"runner: forbidden non-headless flag {flag}")
        # instrument.py accepts long-option abbreviations. A caller must not
        # replace the launcher whose headless support we just verified.
        if flag.startswith("--a") and "--apksim".startswith(flag):
            raise Blocked("runner: launcher override requires --apksim-bin")


def parse_image_version(image):
    match = SEMVER_TAG_PATTERN.search(image)
    if not match:
        return None
    return tuple(int(part) for part in match.groups())


def resolve_grant_permissions(runner):
    if runner.grant_permissions not in ("auto", "on", "off"):
        raise Blocked("runner: invalid grant-permissions mode")
    if runner.grant_permissions == "off":
        return False
    if runner.mode == "script":
        script = runner.instrument_script
        if script is None or not script.is_file():
            raise Blocked("runner: instrument script not found")
        try:
            text = script.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            raise Blocked("runner: unreadable instrument script") from None
        supported = "--grant-permissions" in text
        if runner.grant_permissions == "on" and not supported:
            raise Blocked("runner: instrument script does not support --grant-permissions")
        return supported
    if runner.mode == "docker":
        if runner.grant_permissions == "on":
            return True
        version = parse_image_version(runner.docker_image or "")
        return version is not None and version >= GRANT_PERMISSIONS_MIN_VERSION
    raise Blocked("runner: unsupported mode")


def verify_headless_runner(runner):
    validate_extra_args(runner.extra_args)
    if runner.test_timeout <= 0 or runner.suite_timeout <= 0:
        raise Blocked("runner: timeouts must be positive")
    if runner.e2e_mode not in ("auto", "one-process", "isolate"):
        raise Blocked("runner: invalid e2e mode")
    if runner.kmp_shards < 1:
        raise Blocked("runner: invalid kmp shard count")

    if runner.mode == "script":
        if runner.instrument_script is None or not runner.instrument_script.is_file():
            raise Blocked("runner: instrument script not found")
        apksim_bin = runner.apksim_bin
        if apksim_bin is None:
            candidate = runner.instrument_script.resolve().parent.parent / "apksim"
            apksim_bin = candidate
        if not apksim_bin.is_file():
            raise Blocked("runner: apksim executable not found")
        try:
            launcher = apksim_bin.read_bytes()
        except OSError:
            raise Blocked("runner: unreadable apksim executable") from None
        if b"--headless" not in launcher:
            raise Blocked("runner: apksim executable does not declare --headless support")
        if b"--no-network" not in launcher:
            raise Blocked("runner: apksim executable does not declare --no-network support")
        if sys.platform != "darwin":
            raise Blocked("runner: use --apksim-image for loopback-only networking outside macOS")
        return

    if runner.mode == "docker":
        image = runner.docker_image
        if not image or any(ch.isspace() for ch in image):
            raise Blocked("runner: invalid docker image")
        return

    raise Blocked("runner: unsupported mode")


def _module_has_with_device_test_builder(project, rel_dir):
    if not rel_dir:
        return False
    for name in ("build.gradle.kts", "build.gradle"):
        script = project / rel_dir / name
        if script.is_file():
            try:
                if "withDeviceTestBuilder" in script.read_text(encoding="utf-8", errors="ignore"):
                    return True
            except OSError:
                return False
    return False


def check_source_coverage(reference, suites):
    """Catch whole modules missing from the model before either tool assembles."""
    covered = {Path(s.project_dir) for s in suites if s.kmp_target and s.project_dir}
    missing = 0

    def unreadable(_):
        raise Blocked("discovery: cannot inspect reference build scripts") from None

    # The reference is a fresh clone. Only check explicit HomeSafe DSL calls,
    # independently of any module list or generated files from the import.
    for directory, dirs, files in os.walk(reference, onerror=unreadable):
        dirs[:] = [d for d in dirs if d != ".git"]
        base = Path(directory)
        if base.relative_to(reference) in covered:
            continue
        for name in ("build.gradle.kts", "build.gradle"):
            if name not in files:
                continue
            try:
                script = (base / name).read_text(encoding="utf-8")
            except (OSError, UnicodeError) as exc:
                unreadable(exc)
            if re.search(r"^\s*withDeviceTestBuilder\s*[(\{]", script, re.MULTILINE):
                missing += 1
                break
    if missing:
        raise Blocked(f"discovery: unrepresented device suite declarations ({missing})")


def _app_has_device_tests(module):
    android = module.get("android")
    if not isinstance(android, dict):
        return False
    tests = android.get("tests")
    if isinstance(tests, dict) and isinstance(tests.get("runner"), str) and tests["runner"].strip():
        return True
    return bool(module.get("deviceCompile") or module.get("deviceRuntime"))


def discover_suites(project, model, *, suite_kind="all", modules=None):
    if suite_kind not in ("all", "e2e", "kmp"):
        raise Blocked("discovery: invalid suite kind")
    raw_modules = model.get("modules") if isinstance(model, dict) else None
    if not isinstance(raw_modules, list):
        raise Blocked("discovery: invalid Gradle model")

    e2e_candidates = []
    kmp_candidates = []
    missing_kmp_device = 0
    for item in raw_modules:
        if not isinstance(item, dict):
            continue
        path = item.get("path")
        kind = item.get("kind")
        rel_dir = item.get("dir")
        if not isinstance(path, str) or not isinstance(kind, str):
            continue
        if kind == "androidApplication":
            if _app_has_device_tests(item):
                android = item.get("android") or {}
                tests = android.get("tests") if isinstance(android.get("tests"), dict) else {}
                orchestrator = tests.get("execution") == "ANDROIDX_TEST_ORCHESTRATOR"
                target_sdk = android.get("targetSdk")
                if not isinstance(target_sdk, int):
                    target_sdk = android.get("compileSdk") if isinstance(android.get("compileSdk"), int) else None
                e2e_candidates.append((path, rel_dir, orchestrator, target_sdk))
        elif kind == "kmpLibrary":
            kmp = item.get("kmp") if isinstance(item.get("kmp"), dict) else {}
            targets = kmp.get("targets") if isinstance(kmp.get("targets"), dict) else {}
            android_target = targets.get("android") if isinstance(targets.get("android"), dict) else None
            if android_target is None:
                continue
            declared = android_target.get("deviceTest") is True
            if not declared and _module_has_with_device_test_builder(project, rel_dir):
                missing_kmp_device += 1
                continue
            if declared:
                compile_sdk = android_target.get("compileSdk")
                target_sdk = compile_sdk if isinstance(compile_sdk, int) else None
                kmp_candidates.append((path, rel_dir, target_sdk, False))
        elif kind == "androidLibrary":
            if _app_has_device_tests(item):
                android = item.get("android") or {}
                target_sdk = android.get("compileSdk") if isinstance(android.get("compileSdk"), int) else None
                kmp_candidates.append((path, rel_dir, target_sdk, True))

    if missing_kmp_device:
        raise Blocked(f"discovery: missing KMP device test targets in model ({missing_kmp_device})")

    e2e_candidates.sort(key=lambda row: row[0])
    kmp_candidates.sort(key=lambda row: row[0])

    all_suites = []
    for idx, (path, rel_dir, orchestrator, target_sdk) in enumerate(e2e_candidates, start=1):
        all_suites.append(SuiteSpec(
            index=idx,
            name=path.lstrip(":"),
            kind="e2e",
            module=path,
            project_dir=rel_dir,
            orchestrator=orchestrator,
            target_sdk=target_sdk,
        ))
    for idx, (path, rel_dir, target_sdk, android_library) in enumerate(kmp_candidates, start=1):
        all_suites.append(SuiteSpec(
            index=idx,
            name=path.lstrip(":"),
            kind="kmp",
            module=path,
            project_dir=rel_dir,
            orchestrator=False,
            target_sdk=target_sdk,
            android_library=android_library,
        ))

    if suite_kind != "all":
        selected = [s for s in all_suites if s.kind == suite_kind]
    else:
        selected = list(all_suites)

    if modules:
        wanted = set(modules)
        known = {s.module for s in selected if s.module is not None}
        if not wanted.issubset(known):
            raise Blocked(f"discovery: unknown requested module ({len(wanted - known)})")
        selected = [s for s in selected if s.module in wanted]
    else:
        if suite_kind in ("all", "e2e") and not any(s.kind == "e2e" for s in selected):
            raise Blocked("discovery: no E2E device suite found")
        if suite_kind in ("all", "kmp") and not any(s.kmp_target for s in selected):
            raise Blocked("discovery: no KMP device suites found")

    if not selected:
        raise Blocked("discovery: no device suites selected")
    return selected


def _single_apk(directory, label):
    if not directory.is_dir():
        raise Blocked(f"{label}: APK output directory missing")
    apks = sorted(p for p in directory.glob("*.apk") if p.is_file())
    if len(apks) != 1:
        raise Blocked(f"{label}: expected 1 APK (found {len(apks)})")
    return apks[0].resolve()


def _resolve_tandoor_apk(project, rel_value, label):
    if not isinstance(rel_value, str) or not rel_value:
        raise Blocked(f"{label}: missing Tandoor APK path")
    try:
        resolved = (project / rel_value).resolve(strict=True)
    except OSError:
        raise Blocked(f"{label}: Tandoor APK not found") from None
    if not resolved.is_file() or not resolved.is_relative_to(project.resolve()):
        raise Blocked(f"{label}: Tandoor APK outside workspace")
    return resolved


def validate_apk_pair(pair):
    for label, path in (
        ("gradle app", pair.gradle_app),
        ("gradle test", pair.gradle_test),
        ("tandoor app", pair.tandoor_app),
        ("tandoor test", pair.tandoor_test),
    ):
        if not path.is_file():
            raise Blocked(f"{pair.suite.redacted_id}: missing {label} APK")
    try:
        same_app = pair.gradle_app.samefile(pair.tandoor_app)
        same_test = pair.gradle_test.samefile(pair.tandoor_test)
    except OSError:
        raise Blocked(f"{pair.suite.redacted_id}: unreadable APK pair") from None
    if same_app or same_test:
        raise Blocked(f"{pair.suite.redacted_id}: Gradle and Tandoor APKs must be distinct files")


def assemble_pairs(project, reference, suites, env, *, lock_bytes, verify_app_apk=False):
    lock_file = project / "tandoor.lock"
    gradle_tasks = []
    if any(s.kmp_target for s in suites):
        gradle_tasks.append("assembleAndroidDeviceTest")
    for suite in suites:
        if suite.kind == "e2e":
            gradle_tasks.append(f"{suite.module}:assembleDebug")
            gradle_tasks.append(f"{suite.module}:assembleDebugAndroidTest")
        elif suite.kind == "kmp" and suite.android_library:
            gradle_tasks.append(f"{suite.module}:assembleDebugAndroidTest")
    if not gradle_tasks:
        raise Blocked("assembly: no Gradle device test tasks")

    homesafe.run(reference, env, ["./gradlew", "--no-daemon", "--no-scan", "--no-build-cache", *gradle_tasks],
                 "Gradle device assembly")

    pairs = []
    for suite in suites:
        if not suite.project_dir or not suite.module:
            raise Blocked(f"{suite.redacted_id}: incomplete suite metadata")
        ref_dir = reference / suite.project_dir
        if suite.kind == "e2e":
            gradle_app = _single_apk(ref_dir / "build/outputs/apk/debug", f"{suite.redacted_id} gradle app")
            gradle_test = _single_apk(ref_dir / "build/outputs/apk/androidTest/debug",
                                      f"{suite.redacted_id} gradle test")
        elif suite.android_library:
            gradle_test = _single_apk(ref_dir / "build/outputs/apk/androidTest/debug",
                                      f"{suite.redacted_id} gradle test")
            gradle_app = gradle_test
        else:
            gradle_test = _single_apk(ref_dir / "build/outputs/apk/androidTest", f"{suite.redacted_id} gradle test")
            gradle_app = gradle_test

        tandoor_args = [suite.module, "--assemble-only", "--once", "--locked"]
        if suite.orchestrator:
            tandoor_args.append("--orchestrator")
        report = homesafe.tandoor(project, env, "device-test", "debug", *tandoor_args)
        if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
            raise Blocked(f"{suite.redacted_id}: tandoor.lock changed during device-test assembly")

        tandoor_test = _resolve_tandoor_apk(project, report.get("testApk"), f"{suite.redacted_id} test")
        if suite.kind == "e2e":
            tandoor_app = _resolve_tandoor_apk(project, report.get("apk"), f"{suite.redacted_id} app")
        else:
            tandoor_app = tandoor_test

        pair = ApkPair(
            suite=suite,
            gradle_app=gradle_app,
            gradle_test=gradle_test,
            tandoor_app=tandoor_app,
            tandoor_test=tandoor_test,
        )
        validate_apk_pair(pair)
        if verify_app_apk and suite.kind == "e2e":
            homesafe.compare(gradle_app, tandoor_app, env)
        pairs.append(pair)
    return pairs


def load_pairs_manifest(manifest_path, *, suite_kind="all"):
    if suite_kind not in ("all", "e2e", "kmp"):
        raise Blocked("pairs: invalid suite kind")
    if not manifest_path.is_file():
        raise Blocked("pairs: manifest not found")
    try:
        raw = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise Blocked("pairs: invalid manifest JSON") from None
    items = raw.get("suites") if isinstance(raw, dict) else None
    if not isinstance(items, list) or not items:
        raise Blocked("pairs: manifest has no suites")

    base = manifest_path.resolve().parent
    counters = Counter()
    pairs = []
    for entry in items:
        if not isinstance(entry, dict):
            raise Blocked("pairs: invalid suite entry")
        kind = entry.get("kind")
        if kind not in ("e2e", "kmp"):
            raise Blocked("pairs: suite kind must be e2e or kmp")
        if suite_kind != "all" and kind != suite_kind:
            continue
        counters[kind] += 1
        name = str(entry.get("name") or f"{kind}-{counters[kind]}")
        if not isinstance(entry.get("instrument_args", []), list):
            raise Blocked("pairs: instrument_args must be a list")
        instrument_args = tuple(entry.get("instrument_args", []))
        validate_extra_args(instrument_args)
        expected_tests = tuple(entry.get("expected_tests") or ())
        if any(not isinstance(t, str) or "#" not in t for t in expected_tests):
            raise Blocked("pairs: expected_tests entries must be Class#method")
        min_tests = entry.get("min_tests", 1)
        if not isinstance(min_tests, int) or min_tests < 1:
            raise Blocked("pairs: min_tests must be a positive integer")
        target_sdk = entry.get("target_sdk")
        if target_sdk is not None and not isinstance(target_sdk, int):
            raise Blocked("pairs: target_sdk must be an integer")

        def resolve_tool_apks(side):
            block = entry.get(side)
            if not isinstance(block, dict):
                raise Blocked(f"pairs: missing {side} block")
            test_val = block.get("test")
            if not isinstance(test_val, str) or not test_val:
                raise Blocked(f"pairs: missing {side} test APK")
            test_path = (base / test_val).resolve()
            app_val = block.get("app")
            if kind == "e2e":
                if not isinstance(app_val, str) or not app_val:
                    raise Blocked(f"pairs: missing {side} app APK for e2e suite")
                app_path = (base / app_val).resolve()
            else:
                app_path = (base / app_val).resolve() if isinstance(app_val, str) and app_val else test_path
            return app_path, test_path

        gradle_app, gradle_test = resolve_tool_apks("gradle")
        tandoor_app, tandoor_test = resolve_tool_apks("tandoor")
        suite = SuiteSpec(
            index=counters[kind],
            name=name,
            kind=kind,
            module=entry.get("module") if isinstance(entry.get("module"), str) else None,
            orchestrator=bool(entry.get("orchestrator", False)),
            target_sdk=target_sdk,
            instrument_args=instrument_args,
            expected_tests=expected_tests,
            min_tests=min_tests,
        )
        pair = ApkPair(
            suite=suite,
            gradle_app=gradle_app,
            gradle_test=gradle_test,
            tandoor_app=tandoor_app,
            tandoor_test=tandoor_test,
        )
        validate_apk_pair(pair)
        pairs.append(pair)

    if suite_kind in ("all", "e2e") and not any(p.suite.kind == "e2e" for p in pairs):
        raise Blocked("pairs: missing e2e suite in manifest")
    if suite_kind in ("all", "kmp") and not any(p.suite.kind == "kmp" for p in pairs):
        raise Blocked("pairs: missing kmp suite in manifest")
    if not pairs:
        raise Blocked("pairs: no suites selected")
    return pairs


def _int_attr(element, name, default=0):
    raw = element.get(name)
    if raw is None or raw == "":
        return default
    try:
        return int(raw)
    except ValueError:
        return None


def parse_junit_xml(xml_path):
    if not xml_path.is_file():
        return False, "missing-xml", (), None, 0, 0, 0
    try:
        raw = xml_path.read_bytes()
    except OSError:
        return False, "unreadable-xml", (), None, 0, 0, 0
    if not raw.strip():
        return False, "empty-xml", (), None, 0, 0, 0
    try:
        root = ET.fromstring(raw)
    except ET.ParseError:
        return False, "corrupt-xml", (), None, 0, 0, 0

    if root.tag == "testsuite":
        suites = [root]
    elif root.tag == "testsuites":
        suites = list(root.findall("testsuite"))
    else:
        return False, "unexpected-xml-root", (), None, 0, 0, 0

    header_tests = 0
    has_header_tests = False
    header_failures = 0
    header_errors = 0
    header_skipped = 0
    cases = []

    for suite_el in suites:
        t_val = _int_attr(suite_el, "tests", None)
        f_val = _int_attr(suite_el, "failures", 0)
        e_val = _int_attr(suite_el, "errors", 0)
        s_val = _int_attr(suite_el, "skipped", 0)
        if None in (f_val, e_val, s_val):
            return False, "invalid-xml-counts", (), None, 0, 0, 0
        if t_val is not None:
            has_header_tests = True
            header_tests += t_val
        elif suite_el.get("tests") is not None:
            return False, "invalid-xml-counts", (), None, 0, 0, 0
        header_failures += f_val
        header_errors += e_val
        header_skipped += s_val

        for case_el in suite_el.findall("testcase"):
            classname = case_el.get("classname")
            name = case_el.get("name")
            if classname is None or name is None:
                return False, "invalid-testcase-attributes", (), None, 0, 0, 0
            synthetic = classname.startswith("(") or name in ("", "null")
            failure = case_el.find("failure")
            error = case_el.find("error")
            skipped = case_el.find("skipped")
            if failure is not None or error is not None:
                detail = "\n".join(
                    part for node in (failure, error) if node is not None
                    for part in (node.get("type") or "", node.get("message") or "", node.text or "")
                    if part
                )
                cases.append(TestCase(
                    classname=classname,
                    name=name,
                    status="failed",
                    timed_out=bool(TIMEOUT_PATTERN.search(detail)),
                    synthetic=synthetic,
                    permission_hint=bool(PERMISSION_PATTERN.search(detail)),
                    empty_request_log=bool(EMPTY_REQUEST_LOG.search(detail)),
                ))
            elif skipped is not None:
                cases.append(TestCase(classname=classname, name=name, status="skipped", synthetic=synthetic))
            else:
                cases.append(TestCase(classname=classname, name=name, status="passed", synthetic=synthetic))

    return True, None, tuple(cases), (header_tests if has_header_tests else None), header_failures, header_errors, header_skipped


def _stage_file(src, dst):
    if dst.exists():
        dst.unlink()
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def isolated_run(runner, suite):
    if "--isolate" in suite.instrument_args or "--isolate" in runner.extra_args:
        return True
    return suite.kind == "e2e" and (
        runner.e2e_mode == "isolate" or (runner.e2e_mode == "auto" and suite.orchestrator)
    )


def build_instrument_command(runner, app_apk, test_apk, xml_path, suite, *, stage_dir=None, grant_permissions=False):
    flags = ["--xml", str(xml_path), "--test-timeout", str(runner.test_timeout)]
    if grant_permissions:
        flags.append("--grant-permissions")
    if isolated_run(runner, suite):
        # A one-process runner resets app data but retains process statics.
        # Match the orchestrator, with one JVM at a time and no standby pool.
        # apksim otherwise silently drops initializationError during listing.
        if "--isolate" not in suite.instrument_args and "--isolate" not in runner.extra_args:
            flags.append("--isolate")
        flags.extend(["-j", "1", "--prewarm", "off", "--keep-class-errors"])
    if suite.kind == "kmp" and runner.kmp_shards > 1 and "--shards" not in suite.instrument_args:
        flags.extend(["--shards", str(runner.kmp_shards)])
    flags.extend(suite.instrument_args)
    flags.extend(runner.extra_args)
    flags.extend(["--", "--headless"])

    if runner.mode == "script":
        flags.append("--no-network")
        cmd = [sys.executable, str(runner.instrument_script), str(app_apk), str(test_apk), *flags]
        if runner.apksim_bin is not None:
            idx = cmd.index("--")
            # instrument.py shlex-splits the launcher command itself.
            cmd[idx:idx] = ["--apksim", shlex.quote(str(runner.apksim_bin))]
        return cmd

    if runner.mode == "docker":
        if stage_dir is None:
            raise Blocked("runner: missing staging directory for docker mode")
        stage_dir.mkdir(parents=True, exist_ok=True)
        test_name = "test.apk"
        _stage_file(test_apk, stage_dir / test_name)
        if app_apk == test_apk or app_apk.samefile(test_apk):
            app_name = test_name
        else:
            app_name = "app.apk"
            _stage_file(app_apk, stage_dir / app_name)
        xml_rel = xml_path.relative_to(stage_dir).as_posix()
        docker_flags = list(flags)
        docker_flags[1] = xml_rel
        # The Linux launcher warns and ignores --no-network. Isolate the
        # container itself so only loopback can reach the in-process server.
        return [
            runner.docker_bin, "run", "--rm", "--network", "none",
            "-v", f"{stage_dir}:/work",
            "--entrypoint", "instrument.py",
            runner.docker_image,
            app_name, test_name,
            *docker_flags,
        ]

    raise Blocked("runner: unsupported mode")


def run_suite_tool(runner, suite, tool, app_apk, test_apk, out_dir, env, *, grant_permissions):
    stage_dir = out_dir / f"{suite.kind}_{suite.index}_{tool}"
    stage_dir.mkdir(parents=True, exist_ok=True)
    xml_path = stage_dir / "results.xml"
    if xml_path.exists():
        xml_path.unlink()

    cmd = build_instrument_command(
        runner,
        app_apk,
        test_apk,
        xml_path,
        suite,
        stage_dir=stage_dir,
        grant_permissions=grant_permissions,
    )
    start = time.monotonic()
    process_timed_out = False
    try:
        proc = subprocess.run(
            cmd,
            cwd=stage_dir,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=runner.suite_timeout,
        )
        returncode = proc.returncode
    except FileNotFoundError:
        raise Blocked(f"{suite.redacted_id}: runner executable not found") from None
    except subprocess.TimeoutExpired:
        process_timed_out = True
        returncode = -1
    wall = time.monotonic() - start

    xml_valid, xml_error, cases, h_tests, h_fail, h_err, h_skip = parse_junit_xml(xml_path)
    return ToolRun(
        tool=tool,
        returncode=returncode,
        wall_seconds=round(wall, 3),
        process_timed_out=process_timed_out,
        xml_valid=xml_valid,
        xml_error=xml_error,
        cases=cases,
        header_tests=h_tests,
        header_failures=h_fail,
        header_errors=h_err,
        header_skipped=h_skip,
    )


def evaluate_suite(suite, gradle_run, tandoor_run, *, grant_permissions):
    reasons = []
    hints = []
    details = {
        "shared_failures": [],
        "tandoor_only_failures": [],
        "gradle_only_failures": [],
        "shared_timeouts": [],
        "timeouts_gradle": [],
        "timeouts_tandoor": [],
        "skipped_gradle": [],
        "skipped_tandoor": [],
        "missing_in_tandoor": [],
        "missing_in_gradle": [],
        "missing_expected": [],
    }

    runner_errors = 0
    for label, run_result in (("gradle", gradle_run), ("tandoor", tandoor_run)):
        if run_result.process_timed_out:
            runner_errors += 1
            reasons.append(f"{label}-process-timeout")
        elif run_result.returncode != 0:
            runner_errors += 1
            reasons.append(f"{label}-nonzero-exit")
        if not run_result.xml_valid:
            runner_errors += 1
            reasons.append(f"{label}-{run_result.xml_error or 'invalid-xml'}")
        elif run_result.header_tests is not None and run_result.header_tests != len(run_result.cases):
            runner_errors += 1
            reasons.append(f"{label}-xml-count-mismatch")

    g_real = [c for c in gradle_run.cases if not c.synthetic]
    k_real = [c for c in tandoor_run.cases if not c.synthetic]
    synthetic_gradle = sum(1 for c in gradle_run.cases if c.synthetic)
    synthetic_tandoor = sum(1 for c in tandoor_run.cases if c.synthetic)
    if synthetic_gradle:
        reasons.append("gradle-synthetic-crash")
    if synthetic_tandoor:
        reasons.append("tandoor-synthetic-crash")

    if len(g_real) < suite.min_tests:
        reasons.append("gradle-missing-tests")
    if len(k_real) < suite.min_tests:
        reasons.append("tandoor-missing-tests")

    g_multiset = Counter(c.test_id for c in g_real)
    k_multiset = Counter(c.test_id for c in k_real)
    missing_in_tandoor = 0
    missing_in_gradle = 0
    for tid in sorted(g_multiset.keys() | k_multiset.keys()):
        g_count = g_multiset[tid]
        k_count = k_multiset[tid]
        if g_count > k_count:
            diff = g_count - k_count
            missing_in_tandoor += diff
            details["missing_in_tandoor"].extend([tid] * diff)
        elif k_count > g_count:
            diff = k_count - g_count
            missing_in_gradle += diff
            details["missing_in_gradle"].extend([tid] * diff)
    if missing_in_tandoor:
        reasons.append("missing-in-tandoor")
    if missing_in_gradle:
        reasons.append("missing-in-gradle")

    g_by_id = {}
    for c in g_real:
        g_by_id.setdefault(c.test_id, []).append(c)
    k_by_id = {}
    for c in k_real:
        k_by_id.setdefault(c.test_id, []).append(c)

    shared_failures = 0
    tandoor_only_failures = 0
    gradle_only_failures = 0
    shared_timeouts = 0
    shared_empty_logs = 0
    timeouts_gradle = 0
    timeouts_tandoor = 0
    skipped_gradle = 0
    skipped_tandoor = 0
    shared_skipped = 0
    passed_both = 0
    any_perm_hint = False

    for tid in sorted(g_by_id.keys() | k_by_id.keys()):
        g_cases = g_by_id.get(tid, ())
        k_cases = k_by_id.get(tid, ())
        g_failed = any(c.status == "failed" for c in g_cases)
        k_failed = any(c.status == "failed" for c in k_cases)
        g_to = any(c.timed_out for c in g_cases)
        k_to = any(c.timed_out for c in k_cases)
        g_skip = any(c.status == "skipped" for c in g_cases)
        k_skip = any(c.status == "skipped" for c in k_cases)
        if any(c.permission_hint for c in (*g_cases, *k_cases)):
            any_perm_hint = True

        if g_to:
            timeouts_gradle += 1
            details["timeouts_gradle"].append(tid)
        if k_to:
            timeouts_tandoor += 1
            details["timeouts_tandoor"].append(tid)
        if g_to and k_to:
            shared_timeouts += 1
            if all(c.empty_request_log for c in (*g_cases, *k_cases) if c.timed_out):
                shared_empty_logs += 1
            details["shared_timeouts"].append(tid)

        if g_skip:
            skipped_gradle += 1
            details["skipped_gradle"].append(tid)
        if k_skip:
            skipped_tandoor += 1
            details["skipped_tandoor"].append(tid)
        if g_skip and k_skip:
            shared_skipped += 1

        if g_failed and k_failed:
            shared_failures += 1
            details["shared_failures"].append(tid)
        elif k_failed:
            tandoor_only_failures += 1
            details["tandoor_only_failures"].append(tid)
        elif g_failed:
            gradle_only_failures += 1
            details["gradle_only_failures"].append(tid)
        elif g_cases and k_cases and not g_skip and not k_skip and len(g_cases) == len(k_cases):
            passed_both += len(g_cases)

    # Catch testsuite header failures/errors/skips even if testcase children omitted them.
    if gradle_run.header_skipped > skipped_gradle:
        skipped_gradle = gradle_run.header_skipped
    if tandoor_run.header_skipped > skipped_tandoor:
        skipped_tandoor = tandoor_run.header_skipped
    g_failed_cases = sum(1 for c in gradle_run.cases if c.status == "failed")
    k_failed_cases = sum(1 for c in tandoor_run.cases if c.status == "failed")
    if gradle_run.header_failures + gradle_run.header_errors > g_failed_cases:
        reasons.append("gradle-header-failures")
    if tandoor_run.header_failures + tandoor_run.header_errors > k_failed_cases:
        reasons.append("tandoor-header-failures")

    missing_expected = 0
    for expected in suite.expected_tests:
        g_ok = bool(g_by_id.get(expected)) and all(c.status == "passed" for c in g_by_id[expected])
        k_ok = bool(k_by_id.get(expected)) and all(c.status == "passed" for c in k_by_id[expected])
        if not (g_ok and k_ok):
            missing_expected += 1
            details["missing_expected"].append(expected)
    if missing_expected:
        reasons.append("missing-expected-tests")

    if skipped_gradle or skipped_tandoor:
        reasons.append("skipped-tests")
    if timeouts_gradle or timeouts_tandoor:
        reasons.append("test-timeouts")
    if shared_failures:
        reasons.append("shared-failures")
    if tandoor_only_failures:
        reasons.append("tandoor-only-failures")
    if gradle_only_failures:
        reasons.append("gradle-only-failures")

    # Classify local diagnostic hints without exposing private names or messages.
    if gradle_run.process_timed_out or tandoor_run.process_timed_out:
        hints.append("runner-inactivity-timeout")
    if shared_timeouts > 0:
        hints.append("test-assertion-timeout")
    # A target SDK and a timeout do not establish the runtime API,
    # permission state or the cause of a missing request.
    if shared_empty_logs:
        hints.append("shared-timeout-empty-fake-server-log")
    if any_perm_hint:
        hints.append("permission-reference-with-pregrant" if grant_permissions else "permission-reference")
    if shared_failures > 0 and shared_timeouts == 0:
        hints.append("shared-suite-failure")
    if tandoor_only_failures > 0:
        hints.append("tandoor-regression")
    if gradle_only_failures > 0:
        hints.append("gradle-only-failure")

    counts = {
        "gradle_tests": len(g_real),
        "tandoor_tests": len(k_real),
        "passed_both": passed_both,
        "shared_failures": shared_failures,
        "tandoor_only_failures": tandoor_only_failures,
        "gradle_only_failures": gradle_only_failures,
        "timeouts_gradle": timeouts_gradle,
        "timeouts_tandoor": timeouts_tandoor,
        "shared_timeouts": shared_timeouts,
        "shared_empty_request_logs": shared_empty_logs,
        "skipped_gradle": skipped_gradle,
        "skipped_tandoor": skipped_tandoor,
        "shared_skipped": shared_skipped,
        "missing_in_tandoor": missing_in_tandoor,
        "missing_in_gradle": missing_in_gradle,
        "missing_expected": missing_expected,
        "synthetic_gradle": synthetic_gradle,
        "synthetic_tandoor": synthetic_tandoor,
        "runner_errors": runner_errors,
    }
    return SuiteVerdict(
        suite=suite,
        passed=not reasons,
        gradle=gradle_run,
        tandoor=tandoor_run,
        counts=counts,
        reasons=tuple(dict.fromkeys(reasons)),
        hints=tuple(dict.fromkeys(hints)),
        test_details=details,
    )


def format_report(verdicts, *, grant_permissions, runner, include_test_names=False):
    suites_out = []
    totals = Counter()
    all_hints = []
    for v in verdicts:
        for key, value in v.counts.items():
            totals[key] += value
        all_hints.extend(v.hints)
        entry = {
            "id": v.suite.redacted_id,
            "kind": v.suite.kind,
            "android_library": v.suite.android_library,
            "isolated": isolated_run(runner, v.suite),
            "passed": v.passed,
            "counts": v.counts,
            "reasons": list(v.reasons),
            "hints": list(v.hints),
            "gradle_seconds": v.gradle.wall_seconds,
            "tandoor_seconds": v.tandoor.wall_seconds,
        }
        if include_test_names:
            entry["name"] = v.suite.name
            entry["module"] = v.suite.module
            entry["tests"] = {k: vals for k, vals in v.test_details.items() if vals}
        suites_out.append(entry)
    return {
        "ok": all(v.passed for v in verdicts),
        "headless": True,
        "no_network": True,
        "runner_mode": runner.mode,
        "grant_permissions": grant_permissions,
        "suites_total": len(verdicts),
        "suites_passed": sum(1 for v in verdicts if v.passed),
        "suites_failed": sum(1 for v in verdicts if not v.passed),
        "totals": dict(totals),
        "hints": list(dict.fromkeys(all_hints)),
        "suites": suites_out,
    }


def qualify_pairs(pairs, runner, work, env, *, report_path=None, include_test_names=False):
    if not pairs:
        raise Blocked("qualification: no APK pairs to run")
    verify_headless_runner(runner)
    grant_permissions = resolve_grant_permissions(runner)
    run_dir = work / "device-runs"
    run_dir.mkdir(parents=True, exist_ok=True)

    verdicts = []
    for pair in pairs:
        validate_apk_pair(pair)
        gradle_run = run_suite_tool(
            runner, pair.suite, "gradle", pair.gradle_app, pair.gradle_test,
            run_dir, env, grant_permissions=grant_permissions,
        )
        tandoor_run = run_suite_tool(
            runner, pair.suite, "tandoor", pair.tandoor_app, pair.tandoor_test,
            run_dir, env, grant_permissions=grant_permissions,
        )
        verdicts.append(evaluate_suite(pair.suite, gradle_run, tandoor_run, grant_permissions=grant_permissions))

    report = format_report(verdicts, grant_permissions=grant_permissions, runner=runner,
                           include_test_names=include_test_names)
    if report_path is not None:
        report_path.parent.mkdir(parents=True, exist_ok=True)
        report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    failed = [v for v in verdicts if not v.passed]
    if failed:
        totals = report["totals"]
        parts = [
            f"failed_suites={len(failed)}/{len(verdicts)}",
            f"shared_failures={totals['shared_failures']}",
            f"empty_request_logs_both={totals['shared_empty_request_logs']}",
            f"tandoor_only={totals['tandoor_only_failures']}",
            f"gradle_only={totals['gradle_only_failures']}",
            f"timeouts={totals['timeouts_gradle']}/{totals['timeouts_tandoor']}",
            f"skipped={totals['skipped_gradle']}/{totals['skipped_tandoor']}",
            f"missing={totals['missing_in_tandoor']}/{totals['missing_in_gradle']}/{totals['missing_expected']}",
        ]
        failed_ids = ",".join(f"{v.suite.redacted_id}({';'.join(v.reasons)})" for v in failed)
        detail = f"device qualification failed: {' '.join(parts)} suites=[{failed_ids}]"
        if report["hints"]:
            detail += f" hints={report['hints']}"
        raise Blocked(detail)
    return verdicts


def qualify_source(source, work, runner, *, services=None, suite_kind="all", modules=None,
                   verify_app_apk=False, report_path=None, include_test_names=False):
    verify_headless_runner(runner)
    resolve_grant_permissions(runner)
    env = sanitized_env(work)
    project, reference = work / "project", work / "reference"
    homesafe.checkout(source, project, env, services)
    shutil.copytree(project, reference, symlinks=True)

    homesafe.tandoor(project, env, "import", "debug", "--android-only")
    lock_file = project / "tandoor.lock"
    model_file = project / ".tandoor/gradle.json"
    if (not (project / "tandoor.xdl").is_file() or not lock_file.is_file()
            or not model_file.is_file() or (project / ".tandoor/import-pending").exists()):
        raise Blocked("import: missing generated files or pending import marker")
    lock_bytes = lock_file.read_bytes()
    if b"[import scope]\nandroid\n" not in lock_bytes:
        raise Blocked("import: missing android-only scope in tandoor.lock")

    homesafe.tandoor(project, env, "check", "debug", "--android-only", "--offline", "--model", ".tandoor/gradle.json")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("check: tandoor.lock changed")

    try:
        model = json.loads(model_file.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise Blocked("import: unreadable gradle.json") from None

    suites = discover_suites(project, model, suite_kind=suite_kind, modules=modules)
    if not modules and suite_kind in ("all", "kmp"):
        check_source_coverage(reference, suites)
    pairs = assemble_pairs(project, reference, suites, env, lock_bytes=lock_bytes, verify_app_apk=verify_app_apk)
    return qualify_pairs(pairs, runner, work, env, report_path=report_path, include_test_names=include_test_names)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("source", nargs="?", type=Path, help="Trusted local Git checkout to clone and qualify")
    parser.add_argument("--pairs", type=Path, help="JSON manifest of prebuilt matched Gradle/Tandoor APK pairs")
    parser.add_argument("--services", type=Path, help="Optional local google-services.json for source mode")
    parser.add_argument("--suite-kind", choices=("all", "e2e", "kmp"), default="all",
                        help="Suites to qualify (default: all, requiring both E2E and KMP)")
    parser.add_argument("--module", action="append", default=[],
                        help="Restrict source-mode qualification to specific Gradle module paths (repeatable)")
    parser.add_argument("--verify-app-apk", action="store_true",
                        help="Also run structural APK parity on E2E app APKs before device execution")

    runner_group = parser.add_mutually_exclusive_group(required=True)
    runner_group.add_argument("--instrument-script", type=Path,
                              help="Path to headless apksim scripts/instrument.py on macOS")
    runner_group.add_argument("--apksim-image",
                              help="Pinned headless apksim Linux Docker image (e.g. ghcr.io/aglose/apksim:0.104.0)")

    parser.add_argument("--apksim-bin", type=Path,
                        help="Optional apksim launcher binary for --instrument-script (verified headless)")
    parser.add_argument("--docker-bin", default="docker", help="Container runtime for --apksim-image (default: docker)")
    parser.add_argument("--grant-permissions", choices=("auto", "on", "off"), default="auto",
                        help="Pass --grant-permissions to instrument.py (default: auto)")
    parser.add_argument("--test-timeout", type=int, default=90,
                        help="Per-test inactivity timeout in seconds passed to instrument.py (default: 90)")
    parser.add_argument("--suite-timeout", type=int, default=900,
                        help="Per-suite subprocess wall timeout in seconds (default: 900)")
    parser.add_argument("--e2e-mode", choices=("auto", "one-process", "isolate"), default="auto",
                        help="By default isolate E2E tests declaring AndroidX Test Orchestrator. "
                             "Use one-process to reproduce a shared JVM run.")
    parser.add_argument("--kmp-shards", type=int, default=1,
                        help="Shard count for KMP device suites on apksim (default: 1)")
    parser.add_argument("--extra-arg", action="append", default=[],
                        help="Additional headless instrument.py argument (repeatable; GUI flags refused)")
    parser.add_argument("--report", type=Path, help="Write JSON qualification report to PATH")
    parser.add_argument("--include-test-names", action="store_true",
                        help="Include unredacted local suite/test identifiers inside --report JSON only")

    args = parser.parse_args(argv)
    if bool(args.source) == bool(args.pairs):
        parser.error("provide either SOURCE or --pairs PAIRS.json (not both)")
    if args.pairs and (args.services or args.module or args.verify_app_apk):
        parser.error("--services, --module, and --verify-app-apk require SOURCE mode")
    if args.apksim_image and args.apksim_bin:
        parser.error("--apksim-bin is only valid with --instrument-script")
    return args


def build_runner_config(args):
    if args.instrument_script is not None:
        return RunnerConfig(
            mode="script",
            instrument_script=args.instrument_script.resolve(),
            apksim_bin=args.apksim_bin.resolve() if args.apksim_bin else None,
            grant_permissions=args.grant_permissions,
            test_timeout=args.test_timeout,
            suite_timeout=args.suite_timeout,
            e2e_mode=args.e2e_mode,
            kmp_shards=args.kmp_shards,
            extra_args=tuple(args.extra_arg),
        )
    return RunnerConfig(
        mode="docker",
        docker_image=args.apksim_image,
        docker_bin=args.docker_bin,
        grant_permissions=args.grant_permissions,
        test_timeout=args.test_timeout,
        suite_timeout=args.suite_timeout,
        e2e_mode=args.e2e_mode,
        kmp_shards=args.kmp_shards,
        extra_args=tuple(args.extra_arg),
    )


def main(argv=None):
    args = parse_args(argv)
    runner = build_runner_config(args)
    report_path = args.report.resolve() if args.report else None
    try:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp).resolve()
            if args.pairs is not None:
                pairs = load_pairs_manifest(args.pairs.resolve(), suite_kind=args.suite_kind)
                verdicts = qualify_pairs(
                    pairs, runner, work, sanitized_env(None),
                    report_path=report_path, include_test_names=args.include_test_names,
                )
            else:
                services = args.services.resolve() if args.services else None
                verdicts = qualify_source(
                    args.source.resolve(), work, runner,
                    services=services,
                    suite_kind=args.suite_kind,
                    modules=args.module or None,
                    verify_app_apk=args.verify_app_apk,
                    report_path=report_path,
                    include_test_names=args.include_test_names,
                )
    except Blocked as e:
        sys.exit(f"Blocked: {e}")
    except Exception as e:
        sys.exit(f"Device qualification failed ({type(e).__name__})")
    total_passed = sum(v.counts["passed_both"] for v in verdicts)
    e2e_count = sum(1 for v in verdicts if v.suite.kind == "e2e")
    kmp_count = sum(v.suite.kmp_target for v in verdicts)
    library_count = sum(v.suite.android_library for v in verdicts)
    print(f"Headless Android device qualification passed (suites={len(verdicts)} e2e={e2e_count} "
          f"kmp={kmp_count} android_library={library_count} passed={total_passed})")


if __name__ == "__main__":
    main()
