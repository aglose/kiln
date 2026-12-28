"""Paired hosted Android builds from fresh source trees and populated local caches."""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import tempfile
import time
from zipfile import ZipFile

import duckduckgo_build as ddg
import kotlinconf_android as conf
import kotlinconf_migrate
from ci_restore import sha
from duckduckgo_release import dump, resource_table, xml_tree


@dataclass(frozen=True)
class App:
    revision: str
    variant: str
    module: str
    activity: str
    package: str
    namespace: str


APPS = {
    "duckduckgo": App(ddg.REVISION, "playDebug", ":app",
                      "app/src/main/java/com/duckduckgo/app/browser/BrowserActivity.kt",
                      "com.duckduckgo.mobile.android.debug", "com/duckduckgo/"),
    "kotlinconf": App(conf.REVISION, "debug", ":app:androidApp",
                      "app/androidApp/src/main/kotlin/org/jetbrains/kotlinconf/android/MainActivity.kt",
                      "com.jetbrains.kotlinconf", "org/jetbrains/kotlinconf/"),
    "nowinandroid": App("2982e63cb691ad49cd009aab43dc206fee6699c2", "demoDebug", ":app",
                        "app/src/main/kotlin/com/google/samples/apps/nowinandroid/MainActivity.kt",
                        "com.google.samples.apps.nowinandroid.demo.debug", "com/google/samples/apps/nowinandroid/"),
}


def clone(source, dest, revision):
    subprocess.run(["git", "clone", "--quiet", "--depth=1", source.as_uri(), dest], check=True)
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=dest, text=True).strip() != revision:
        raise ValueError("Expected pinned revision " + revision)


def prepare(name, source, work, output, original):
    app = APPS[name]
    migrated = work / "migrated"
    if name == "kotlinconf":
        kotlinconf_migrate.migrate(original, migrated)
        subprocess.run(["tandoor", "lock", app.module, "--variant", app.variant], cwd=migrated, check=True)
    else:
        # Import only in a separate disposable clone. Never copy its build outputs.
        project = work / "import"
        extra = []
        if name == "duckduckgo":
            ddg.prepare(source, project, app.variant)
            extra = [ddg.MODULE / "build.gradle", Path("gradle/tandoor-inputs.txt")]
        else:
            if name != "nowinandroid" or app.revision != "2982e63cb691ad49cd009aab43dc206fee6699c2":
                raise ValueError("Unreviewed import")
            clone(source, project, app.revision)
            report = ddg.tandoor(project, app.variant, "import", "--accept-gaps")
            details = {k: report[k] for k in ("variant", "gaps", "order", "advice")}
            (output / "import.json").write_text(json.dumps(details, indent=2) + "\n")
            print(f"Now in Android exception: {len(report['gaps'])} gaps and {len(report['order'])} order differences")
            subprocess.run(["./gradlew", "--stop"], cwd=project, check=True)
        shutil.copytree(original, migrated, symlinks=True)
        files = [p.relative_to(project) for p in project.rglob("tandoor.xdl")]
        for path in files + [Path("tandoor.lock"), *extra]:
            shutil.copy2(project / path, migrated / path)
        shutil.rmtree(project)
    if (original / app.activity).read_bytes() != (migrated / app.activity).read_bytes():
        raise ValueError("Migration changed the benchmark source")
    return migrated


def edit(path, marker):
    text = path.read_text()
    anchor = "    override fun onCreate(savedInstanceState: Bundle?) {\n"
    if text.count(anchor) != 1 or "TandoorCiEdit" in text:
        raise ValueError("Unexpected activity source")
    path.write_text(text.replace(anchor, anchor + f'        android.util.Log.d("TandoorCI", "{marker}")\n'))


def gradle_build(app, project, offline):
    task = app.module + ":assemble" + app.variant[0].upper() + app.variant[1:]
    args = ["./gradlew", task, "--build-cache", "--configuration-cache", "--no-daemon",
            "--max-workers=3", "--console=plain", "--no-scan", "-Dpts.enabled=false",
            "-Pkotlin.compiler.execution.strategy=in-process", "--project-cache-dir", str(project.parent / "gradle-cache")]
    # DuckDuckGo puts the local build cache inside the checkout. Preserve it
    # across fresh trees, just as we preserve Gradle user home and Tandoor store.
    cache = project.parent / "ddg-cache"
    if app == APPS["duckduckgo"] and cache.exists():
        cache.rename(project / "build-cache")
    if offline:
        args.append("--offline")
    # Only the untimed online warmup downloads dependencies. Never retry a sample.
    for delay in (60, 120, None):
        result = subprocess.run(args, cwd=project, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if not result.returncode:
            break
        if offline or delay is None or "Received status code 429 from server" not in result.stdout:
            print(result.stdout[-3000:])
            result.check_returncode()
        print(f"Gradle warmup rate limited. Retrying in {delay}s.", flush=True)
        time.sleep(delay)
    if app == APPS["duckduckgo"]:
        (project / "build-cache").rename(cache)
    folder = project.joinpath(*app.module.split(":")[1:]) / "build/outputs/apk"
    apk, = folder.rglob("*.apk")
    return apk, dict(restored=result.stdout.count(" FROM-CACHE"),
                     configuration_reused="Configuration cache entry reused" in result.stdout)


def tandoor_build(app, project, offline, clean):
    env = dict(os.environ, TANDOOR_CACHE="off" if clean else "on")
    flags = ["--once", "--locked"] + (["--offline"] if offline else [])
    report = ddg.tandoor(project, app.variant, "build", app.module, *flags, env=env)
    apk = (project / report["apk"]).resolve(strict=True)
    if not report["signed"] or not apk.is_relative_to(project):
        raise ValueError("Expected a new signed APK inside the work tree")
    steps = report["steps"]
    restored = sum(s["why"] == "restored from the action cache" for s in steps)
    slowest = sorted(steps, key=lambda s: s["seconds"], reverse=True)[:5]
    return apk, dict(restored=restored,
                     seeded=[(s["step"], s["why"]) for s in steps if "from local seed" in s["why"]],
                     app_ksp=[(s["why"], s["seconds"]) for s in steps if s["step"] == ":app ksp"],
                     slowest=[(s["step"], s["seconds"]) for s in slowest])


def verify(apk, app, marker):
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    subprocess.run([tools / "zipalign", "-c", "4", apk], check=True)
    subprocess.run([tools / "apksigner", "verify", apk], stdout=subprocess.DEVNULL, check=True)
    identity = dump(apk, "badging").splitlines()[0]
    if not identity.startswith(f"package: name='{app.package}' "):
        raise ValueError(identity)
    with ZipFile(apk) as z:
        found = {m for n in z.namelist() if re.fullmatch(r"classes\d*\.dex", n)
                 for m in re.findall(rb"TandoorCiEdit[0-9]+", z.read(n))}
        if found != ({marker.encode()} if marker else set()):
            raise ValueError(f"Wrong edit in DEX: {found}")
    return identity


def run(app, template, tool, project, phase, marker):
    # The same absolute path matters for native debug information and Gradle's project cache.
    print(f"{phase} {tool} {marker or 'base'}", flush=True)
    start = time.monotonic()
    shutil.copytree(template, project, symlinks=True)
    if marker:
        edit(project / app.activity, marker)
    ready = time.monotonic()
    if tool == "gradle":
        apk, stats = gradle_build(app, project, phase != "prime")
    else:
        apk, stats = tandoor_build(app, project, bool(marker), phase == "clean")
    built = time.monotonic()
    identity = verify(apk, app, marker)
    staged = project.parent / ("clean.apk" if phase == "clean" else tool + ".apk")
    shutil.copyfile(apk, staged)
    digest = sha(staged)
    end = time.monotonic()
    row = dict(phase=phase, tool=tool, marker=marker, identity=identity, sha256=digest,
               seconds=end-start, checkout=ready-start, build=built-ready, verify_stage=end-built, **stats)
    print(json.dumps(row), flush=True)
    # Keep diagnostics outside the measured interval and the next checkout.
    if tool == "tandoor" and marker:
        state, = (project / ".tandoor").glob("*/state.json")
        dex = {str(p.relative_to(state.parent)): sha(p)
               for p in state.parent.glob("**/dex/classes*.dex")}
        (project.parent / f"{phase}-dex.json").write_text(json.dumps(dex))
        state.replace(project.parent / f"{phase}-state.json")
    shutil.rmtree(project)
    return row


def clean_differences(work):
    """Localize a byte mismatch without uploading APKs or raw compiler state."""
    def entries(path):
        with ZipFile(path) as archive:
            result = {}
            for info in archive.infolist():
                with archive.open(info) as stream:
                    digest = hashlib.sha256()
                    for block in iter(lambda: stream.read(1 << 20), b""):
                        digest.update(block)
                result.setdefault(info.filename, []).append(digest.hexdigest())
            return result, archive.namelist()

    def inputs(phase):
        state = json.loads((work / f"{phase}-state.json").read_text())
        classes = {f"{step}/{name}": value for step, rec in state["steps"].items()
                   if step.endswith(" dex") for name, value in rec.get("files", {}).items()}
        dex = json.loads((work / f"{phase}-dex.json").read_text())
        return classes, dex

    def changes(left, right):
        names = sorted(k for k in left.keys() | right.keys() if left.get(k) != right.get(k))
        return {"count": len(names), "examples": names[:30]}

    measured, order = entries(work / "tandoor.apk")
    clean, clean_order = entries(work / "clean.apk")
    before, dex = inputs("measure")
    after, clean_dex = inputs("clean")
    return dict(entries=changes(measured, clean), order_changed=order != clean_order,
                dex_inputs=changes(before, after), module_dex=changes(dex, clean_dex))


def check_hilt_invalidation(template, project):
    """Untimed negative control after the paired Now in Android jobs."""
    app = APPS["nowinandroid"]
    digests = []
    for clean in (False, True):
        shutil.copytree(template, project, symlinks=True)
        with (project / app.activity).open("a") as source:
            source.write("\nclass TandoorInjectionProbe @javax.inject.Inject constructor()\n")
        apk, stats = tandoor_build(app, project, offline=True, clean=clean)
        verify(apk, app, "")
        steps = stats["app_ksp"]
        if len(steps) != 1 or "restored" in steps[0][0]:
            raise ValueError(f"Expected KSP to run after adding an injected class: {steps}")
        if not any((project / ".tandoor").rglob("TandoorInjectionProbe_Factory.java")):
            raise ValueError("Missing generated Dagger factory")
        digests.append(sha(apk))
        shutil.rmtree(project)
    if digests[0] != digests[1]:
        raise ValueError("Injected declaration differs from independent clean build")
    print("Verified Hilt invalidation and clean APK", digests[0], flush=True)


def manifest_elements(text):
    # aapt2 indents attributes under their element. Keep whole subtrees together
    # when comparing NIA's reordered sibling activities.
    root = []
    stack = [(-1, root)]
    for line in text.splitlines():
        depth = len(line) - len(line.lstrip())
        while depth <= stack[-1][0]:
            stack.pop()
        children = []
        stack[-1][1].append((line.strip(), children))
        stack.append((depth, children))

    def ordered(nodes):
        return sorted((label, ordered(children)) for label, children in nodes)

    return ordered(root)


def compare_resources(name, left, right):
    if left == right:
        return []
    a, b = left.splitlines(), right.splitlines()
    if name == "duckduckgo" and len(a) == len(b):
        changes = [i for i, (x, y) in enumerate(zip(a, b)) if x != y]
        if len(changes) == 1:
            i = changes[0]
            if (i and a[i-1].endswith(" string/leak_canary_about_message")
                    and a[i].endswith('<br><br> "') and a[i][:-2] + '"' == b[i]):
                return ["LeakCanary about message ends with one extra space in Gradle"]
    raise ValueError("Decoded resource values differ")


def compare(name, gradle, tandoor):
    if name == "kotlinconf":
        return {"inventory": conf.compare(gradle, tandoor)}
    notes = []
    left, right = (xml_tree(p, "AndroidManifest.xml") for p in (gradle, tandoor))
    if left != right:
        if name != "nowinandroid" or manifest_elements(left) != manifest_elements(right):
            raise ValueError("Decoded manifests differ")
        notes.append("Manifest sibling order differs")
    notes.extend(compare_resources(name, resource_table(gradle), resource_table(tandoor)))
    app = APPS[name]
    required = b"L" + app.activity.split("/main/")[1].split("/", 1)[1][:-3].encode() + b";"

    def classes(path):
        with ZipFile(path) as archive:
            _, names = conf.dex_classes(archive, version=b"037" if name == "nowinandroid" else b"039",
                                        required=required)
            return {n for n in names if n.startswith(b"L" + app.namespace.encode())
                    and b"$$ExternalSynthetic" not in n}

    a, b = classes(gradle), classes(tandoor)
    if a != b:
        raise ValueError(f"Application class differences: {len(a-b)} missing, {len(b-a)} extra, {sorted(a^b)[:5]}")
    return {"application_classes": len(a), "differences": notes}


def summarize(rows):
    samples = [r for r in rows if r["phase"] == "measure"]
    tools = ("gradle", "tandoor")
    times = {tool: median(r["seconds"] for r in samples if r["tool"] == tool) for tool in tools}
    ratio = times["tandoor"] / times["gradle"]
    return dict(median_seconds=times, saved_percent=100*(1-ratio), throughput=1/ratio,
                target_met=ratio <= 0.25)


def benchmark(name, source, work, output):
    app = APPS[name]
    started = time.monotonic()
    original = work / "original"
    clone(source, original, app.revision)
    if name == "duckduckgo":
        subprocess.run(["git", "submodule", "update", "--init", "--depth", "1"], cwd=original, check=True)
    templates = {"gradle": original}
    report = dict(app=name, revision=app.revision, source_seconds=time.monotonic()-started,
                  tandoor_sha256=sha(Path(shutil.which("tandoor"))), runner=os.getenv("ImageVersion"),
                  tandoor_commit=os.getenv("GITHUB_SHA"),
                  runs=[], comparisons=[])
    project = work / "checkout"

    def build(tool, phase, marker):
        row = run(app, templates[tool], tool, project, phase, marker)
        report["runs"].append(row)
        return row

    # Populate dependencies with the stock wrapper before the one-time migration.
    build("gradle", "prime", "")
    started = time.monotonic()
    templates["tandoor"] = prepare(name, source, work, output, original)
    report["migration_seconds"] = time.monotonic() - started
    for number, order in enumerate([("gradle", "tandoor"), ("gradle", "tandoor"), ("tandoor", "gradle")]):
        marker = f"TandoorCiEdit{number}" if number else ""
        results = {t: build(t, "measure" if number else ("offline-prime" if t == "gradle" else "prime"), marker)
                   for t in order}
        if number:
            for tool in order:
                if not results[tool]["restored"]:
                    raise ValueError(f"No {tool} build cache hits in a measured job")
        if results["gradle"]["identity"] != results["tandoor"]["identity"]:
            raise ValueError("APK identities differ")
        comparison = compare(name, work / "gradle.apk", work / "tandoor.apk")
        print("APK comparison", json.dumps(comparison)[:500], flush=True)
        report["comparisons"].append(comparison)
        if number:
            clean = build("tandoor", "clean", marker)
            if clean["restored"]:
                raise ValueError(f"Unexpected cache hits in independent clean build for {marker}")
            if clean["sha256"] != results["tandoor"]["sha256"]:
                diff = clean_differences(work)
                (output / "mismatch.json").write_text(json.dumps(dict(marker=marker, **diff), indent=2) + "\n")
                raise ValueError(f"Failed independent clean build comparison for {marker}: {diff}")
    if name == "nowinandroid":
        check_hilt_invalidation(templates["tandoor"], project)
    report.update(summarize(report["runs"]))
    (output / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"CI_RESULT {name}", json.dumps(summarize(report["runs"])), flush=True)
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print(f"### {name} — {app.variant} · {app.revision[:9]}", file=summary)
            print("Fresh source to verified, staged APK on a provisioned runner. Seconds, local caches warm.\n", file=summary)
            print("| Edit | Tool | Checkout | Build | Verify and stage | Total |\n|---|---|---:|---:|---:|---:|", file=summary)
            for r in report["runs"]:
                if r["phase"] == "measure":
                    print("| {marker} | {tool} | {checkout:.2f} | {build:.2f} | {verify_stage:.2f} | {seconds:.2f} |".format(**r), file=summary)
            print("\nMedian time saved {saved_percent:.1f}% · {throughput:.2f}× throughput · 75% target met **{target_met}**".format(**report), file=summary)
            if name == "nowinandroid":
                print("\nExperimental migration with accepted import gaps. See import.json.", file=summary)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=APPS)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir()
    with tempfile.TemporaryDirectory(prefix="ci-app-") as tmp:
        root = Path(tmp).resolve()
        home = os.environ.get("CI_APPS_GRADLE_HOME", str(root / "gradle-home"))
        os.environ.update(CI="true", TANDOOR_STORE=str(root / "store"), GRADLE_USER_HOME=home)
        for key in ("TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
            os.environ.pop(key, None)
        benchmark(args.name, args.source.resolve(), root, args.output.resolve())
