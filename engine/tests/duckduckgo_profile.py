"""Profile real DuckDuckGo playDebug edits and compare each APK to an offline clean build."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import hashlib
import json
import mmap
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
from threading import Event
import time
from zipfile import ZipFile

from duckduckgo_build import REVISION, tandoor, prepare

VARIANT = "playDebug"
EDITS = {
    "app": ("app/src/main/java/com/duckduckgo/app/global/view/DividerAdapter.kt",
            "fun getItemCount(): Int = 1", "fun getItemCount(): Int = 2"),
    "duckchat-impl": ("duckchat/duckchat-impl/src/main/java/com/duckduckgo/duckchat/impl/contextual/"
                      "PdfPageContextResolver.kt",
                      'fun toString(): String = "PdfPageContextResolver.Result.Pdf"',
                      'fun toString(): String = "PdfPageContextResolver.Result.Edited"'),
    "common-utils": ("common/common-utils/src/main/java/com/duckduckgo/common/utils/plugins/"
                     "ActivePluginPoint.kt",
                     "fun isActive(): Boolean = true", "fun isActive(): Boolean = false"),
}


# Additional warm edits for --metro. An alias or wildcard may leave the
# APK identical even though Kotlin has to check the changed source.
EXTRA = {
    "app again": ("app", [(EDITS["app"][0], EDITS["app"][1], "fun getItemCount(): Int = 3")]),
    "warning": ("app", [("app/src/main/java/com/duckduckgo/app/autocomplete/api/AutoCompleteScorer.kt",
                         "title?.lowercase()", "title?.toString()")]),
    "alias": ("app", [(EDITS["app"][0], "import com.duckduckgo.common.ui.view.divider.HorizontalDivider",
                        "import com.duckduckgo.common.ui.view.divider.HorizontalDivider as RowDivider"),
                       (EDITS["app"][0], "HorizontalDivider(parent.context)", "RowDivider(parent.context)")]),
    "wildcard": ("duckchat-impl", [("duckchat/duckchat-impl/src/main/java/com/duckduckgo/duckchat/impl/ui/"
                                    "nativeinput/views/PastedTextSheet.kt",
                                    "import com.duckduckgo.common.ui.setRoundCorners",
                                    "import com.duckduckgo.common.ui.*")]),
}
METRO_EDITS = ["app", "app again", "duckchat-impl", "common-utils", "warning", "alias", "wildcard", "combined"]

# Reviewed for the pinned fixture only. Never infer this contract during import.
DECLARATION_PROVIDERS = [
    "com.duckduckgo.codegen.ksp.ContributeToActivityStarterProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesActivePluginPointProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesPluginPointProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesRemoteFeatureProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesServiceApiProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesSubComponentProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesViewModelProcessorProvider",
    "com.duckduckgo.codegen.ksp.ContributesWorkerProcessorProvider",
    "com.duckduckgo.contentscopeprivacyfeatures.ksp.ContentScopePrivacyFeatureProcessorProvider",
    "com.bumptech.glide.annotation.ksp.GlideSymbolProcessorProvider",
    "androidx.room.RoomKspProcessor$Provider",
]


def declare_ksp_providers(root):
    config = root / "tandoor.xdl"
    text = config.read_text()
    if text.count("Module {") != 1 or "kspDeclarationProviders" in text:
        raise RuntimeError("Expected one unconfigured Module default in the pinned import")
    declaration = "kspDeclarationProviders " + json.dumps(DECLARATION_PROVIDERS)
    config.write_text(text.replace("Module {", "Module { " + declaration + ","))


@contextmanager
def edited(root, case):
    with ExitStack() as changes:
        required = set()
        cases = [*EDITS, "warning", "alias", "wildcard"] if case == "combined" else [case]
        for key in cases:
            module, edits = EXTRA[key] if key in EXTRA else (key, [EDITS[key]])
            required.add(f":{module} kotlin")
            for name, old, new in edits:
                changes.enter_context(replace_once(root, name, old, new))
        yield required


@contextmanager
def replace_once(root, name, old, new):
    path = root / name
    before = path.read_bytes()
    if before.count(old.encode()) != 1:
        raise ValueError(f"Review the pinned edit in {name}")
    try:
        path.write_bytes(before.replace(old.encode(), new.encode()))
        yield
    finally:
        path.write_bytes(before)


def tree_rss(pid, rows):
    """Sum KiB for this Tandoor server and descendants, independent of ps ordering."""
    children = {}
    rss = {}
    for row in rows.splitlines():
        child, parent, size = map(int, row.split())
        children.setdefault(parent, []).append(child)
        rss[child] = size
    pending = [pid]
    total = 0
    while pending:
        current = pending.pop()
        total += rss[current]
        pending.extend(children.get(current, []))
    return total


def peak_rss(pid, done):
    peak = 0
    while True:
        rows = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss="], text=True)
        peak = max(peak, tree_rss(pid, rows))
        if done.wait(0.25):
            return peak


@contextmanager
def server(root, out):
    # Own the long-lived process so measurements include its compiler JVM, even
    # between builds. The "tandoor build" client alone has almost no resident heap.
    with tempfile.TemporaryDirectory(dir="/tmp") as runtime:
        env = dict(os.environ, XDG_RUNTIME_DIR=runtime, TANDOOR_OUT=str(out))
        env.pop("CI", None)
        with subprocess.Popen(["tandoor", "serve"], cwd=root, env=env) as proc:
            try:
                deadline = time.monotonic() + 10
                while not any((Path(runtime) / "tandoor").glob("*.sock")):
                    if proc.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("Tandoor profiling server did not start")
                    time.sleep(0.01)
                yield proc, env
            finally:
                # The server owns only this temporary project's compilers.
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        proc.kill()


def sha256(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def apk_layout(path):
    """Keep fingerprints across in-place rebuilds, without retaining APK bytes."""
    with ZipFile(path) as archive, path.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as apk:
        end = archive.start_dir
        signature = None
        if end >= 32 and apk[end - 16:end] == b"APK Sig Block 42":
            size = int.from_bytes(apk[end - 24:end - 16], "little")
            start = end - 8 - size
            if start < 0 or size < 24 or apk[start:start + 8] != apk[end - 24:end - 16]:
                raise ValueError("Invalid APK signing block length")
            signature = hashlib.sha256(apk[start:end]).digest()
            end = start
        # Include the local header, alignment padding and compressed bytes.
        # Offsets alone would mark every entry after a resized file as changed.
        entries = {}
        counts = Counter()
        ordered = sorted(archive.infolist(), key=lambda info: info.header_offset)
        for i, info in enumerate(ordered):
            stop = ordered[i + 1].header_offset if i + 1 < len(ordered) else end
            packed = hashlib.sha256(memoryview(apk)[info.header_offset:stop]).digest()
            counts[info.filename] += 1
            entries[info.filename, counts[info.filename]] = (info.CRC, info.file_size, packed)
        return entries, signature


def require_same_apk(expected, actual):
    if expected["sha256"] == actual["sha256"]:
        return
    before, old_signature = expected["_layout"]
    after, new_signature = actual["_layout"]
    lines = [f"APK mismatch: {expected['label']} {expected['sha256']} vs {actual['label']} {actual['sha256']}"]
    for row in (expected, actual):
        steps = row["_steps"]
        shown = steps if len(steps) <= 30 else steps[:20] + ["..."] + steps[-10:]
        lines.append(f"{row['label']} steps ({len(steps)}): {shown!r}")
    shared = before.keys() & after.keys()
    for label, keys in (("missing", before.keys() - after.keys()), ("added", after.keys() - before.keys())):
        if keys:
            lines.append(f"{label} ({len(keys)}): {sorted(keys)[:20]!r}")
    order = [key for key in before if key in shared]
    for i, (left, right) in enumerate(zip(order, (key for key in after if key in shared))):
        if left != right:
            lines.append(f"entry order at {i}: {left!r} vs {right!r}")
            break
    changed = sorted(key for key in shared if before[key][:2] != after[key][:2])
    if changed:
        lines.append(f"content CRC/size ({len(changed)}):")
        for key in changed[:20]:
            a, b = before[key], after[key]
            lines.append(f"{key!r} {a[0]:08x}/{a[1]} vs {b[0]:08x}/{b[1]}")
    repacked = sorted(key for key in shared if before[key][:2] == after[key][:2] and before[key][2] != after[key][2])
    if repacked:
        lines.append(f"packing or local header ({len(repacked)}): {repacked[:20]!r}")
    if old_signature != new_signature:
        lines.append("APK signing block differs")
    if before == after and order == list(after) and old_signature == new_signature:
        lines.append("ZIP central directory, trailer or prefix differs")
    raise AssertionError("\n".join(lines))


def measure(root, session, label, *, offline=True, variant=VARIANT, targets=()):
    proc, env = session
    done = Event()
    print(f"Building {label}", flush=True)
    with ThreadPoolExecutor(max_workers=1) as sampler:
        rss = sampler.submit(peak_rss, proc.pid, done)
        start = time.monotonic()
        try:
            flags = ["--locked"] + (["--offline"] if offline else [])
            data = tandoor(root, variant, "build", *targets, *flags, env=env)
        finally:
            elapsed = time.monotonic() - start
            done.set()
    if proc.poll() is not None or not data["signed"]:
        raise RuntimeError(f"{label} lost its warm server or returned an unsigned APK")
    apk = root / data["apk"]
    if not apk.resolve().is_relative_to(Path(env["TANDOOR_OUT"]).resolve()):
        raise RuntimeError(f"{label} built outside the expected output directory")
    steps = {s["step"]: {"seconds": s["seconds"], "why": s["why"], "restored": s["why"].startswith("restored previous "),
                         "delegation_fallback": "full compilation for generated Kotlin delegation" in s["why"]}
             for s in data["steps"] if s["step"].endswith((" kotlin", " ksp"))}
    row = dict(label=label, seconds=round(elapsed, 3), peak_rss_kib=rss.result(),
               sha256=sha256(apk), ran=len(data["steps"]), compilers=steps,
               slowest=sorted(data["steps"], key=lambda s: -s["seconds"])[:8],
               _seconds={s["step"]: s["seconds"] for s in data["steps"]},
               _steps=[s["step"] for s in data["steps"]], _layout=apk_layout(apk))
    print(f"{label}: {elapsed:.3f}s, {row['peak_rss_kib'] / 1024:.1f} MiB peak RSS, "
          f"{row['ran']} steps, {row['sha256']}", flush=True)
    return row


def profile(root, modules, *, metro=False):
    lock = (root / "tandoor.lock").read_bytes()
    samples = []
    expected = {}
    with tempfile.TemporaryDirectory(dir=root.parent) as out, server(root, out) as warm:
        initial = measure(root, warm, "initial", offline=False)
        for module in modules:
            if f":{module} kotlin" not in initial["compilers"]:
                raise AssertionError(f"Initial build did not compile {module}")
        noop = measure(root, warm, "unchanged")
        require_same_apk(initial, noop)
        if noop["ran"]:
            raise AssertionError(f"Unchanged build ran steps: {noop['_steps'][:30]!r}")
        samples.extend((initial, noop))
        for case in METRO_EDITS if metro else modules:
            with edited(root, case) as required:
                change = measure(root, warm, f"edit {case}")
                if not required.issubset(change["compilers"]):
                    raise AssertionError(f"{case} did not compile {required}: {change['_steps'][:30]!r}")
                if case not in ("alias", "wildcard") and change["sha256"] == initial["sha256"]:
                    raise AssertionError(f"{case} edit did not change the APK")
                if case == "app" and change["compilers"][":app kotlin"].get("delegation_fallback"):
                    raise AssertionError("The app's external delegates triggered a full Kotlin compilation")
                expected[case] = change
            undo = measure(root, warm, f"undo {case}")
            require_same_apk(initial, undo)
            samples.extend((change, undo))

    # End the warm process before launching any reference build. Reuse only
    # the shared store and the signing identity, never project outputs or IC.
    for case in ["combined"] if metro else modules:
        with edited(root, case) as required, tempfile.TemporaryDirectory(dir=root.parent) as out:
            with server(root, out) as clean:
                reference = measure(root, clean, f"clean {case}")
            require_same_apk(expected[case], reference)
            if not required.issubset(reference["compilers"]):
                raise AssertionError(f"Clean build skipped a compiler for {case}: {reference['_steps'][:30]!r}")
            samples.append(reference)
    if (root / "tandoor.lock").read_bytes() != lock:
        raise AssertionError("Profiling changed tandoor.lock")
    return [{k: v for k, v in row.items() if not k.startswith("_")} for row in samples]


def summary(samples, output):
    print("### DuckDuckGo playDebug\n", file=output)
    print("| Build | Wall (s) | Peak RSS (MiB) | Steps | App Kotlin (s) | App KSP (s) | KSP steps | Metro retries |", file=output)
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |", file=output)
    for row in samples:
        def step(kind):
            timing = row["compilers"].get(f":app {kind}")
            if timing is None:
                return "skipped"
            return f"{timing['seconds']:.3f}" + (" restored" if timing["restored"] else "")

        ksp = sum(name.endswith(" ksp") for name in row["compilers"])
        retries = sum("full compilation after Metro lookup check" in item.get("why", "")
                      for item in row["compilers"].values())
        print(f"| {row['label']} | {row['seconds']:.3f} | {row['peak_rss_kib'] / 1024:.1f} | "
              f"{row['ran']} | {step('kotlin')} | {step('ksp')} | {ksp} | {retries} |", file=output)
    checked = ", ".join(s["label"][6:] for s in samples if s["label"].startswith("clean "))
    if checked:
        print(f"\nClean APK comparison passed for {checked}. Every undo restored the initial APK.", file=output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--ksp-declarations", action="store_true",
                        help="Declare the reviewed KSP providers in this temporary import")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--metro", action="store_true", help="Profile Metro imports and warnings and verify the combined edit")
    mode.add_argument("--modules", nargs="+", choices=list(EDITS), default=list(EDITS))
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as workspace:
        root = Path(workspace).resolve() / "project"
        os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
        prepare(args.source.resolve(), root, VARIANT)
        if args.ksp_declarations:
            declare_ksp_providers(root)
        samples = profile(root, args.modules, metro=args.metro)
        report = dict(revision=REVISION, variant=VARIANT, machine=platform.machine(),
                      system=platform.system(), cpu_count=os.cpu_count(),
                      tandoor_sha256=sha256(Path(shutil.which("tandoor"))),
                      threads=os.getenv("TANDOOR_THREADS"), heap=os.getenv("TANDOOR_HEAP"),
                      ksp_declarations=args.ksp_declarations, samples=samples)
        args.report.write_text(json.dumps(report, indent=2) + "\n")
        if path := os.getenv("GITHUB_STEP_SUMMARY"):
            with open(path, "a") as output:
                summary(samples, output)
        print(f"Verified {sum(s['label'].startswith('clean ') for s in samples)} clean APK comparisons. Wrote {args.report}")


if __name__ == "__main__":
    main()
