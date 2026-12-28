"""Compare a disposable checkout of the pinned DuckDuckGo revision with Gradle."""
import argparse
import json
import subprocess
from pathlib import Path

from import_ci import retry_import


# Ordered application compile/runtime counts and instrumentation compile/runtime counts.
GRAPHS = {
    "playDebug": (343, 410, 372, 131),
    "playRelease": (329, 393, 0, 0),
    "fdroidRelease": (329, 373, 0, 0),
    "internalDebug": (361, 434, 390, 131),
}


def tandoor(root, variant, *command, env=None):
    args = (*command, "--variant", variant)
    for delay in (60, 120, None):
        result = subprocess.run(["tandoor", *args, "--json"],
                                cwd=root, text=True, stdout=subprocess.PIPE, env=env)
        data = json.loads(result.stdout)
        if command not in (("import",), ("import", "--accept-gaps")) or result.returncode != 1 or data["ok"]:
            break
        errors = [error["message"] for error in data.get("errors", [])]
        args = retry_import(root, variant, errors, delay, command[1:])
        if args is None:
            break
    if result.returncode or not data["ok"]:
        # Repeated per-module diagnostics can hide lint's final error.
        detail = result.stdout
        if len(detail) > 6000:
            detail = detail[:3000] + "\n...\n" + detail[-3000:]
        raise RuntimeError(f"{command[0]} failed\n{detail}")
    return data


def compare_graph(root, variant):
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    assert model["variant"] == variant and len(model["modules"]) == 206
    app = next(m for m in model["modules"] if m["path"] == ":app")
    assert app["variant"] == variant and app["agp"] == "9.5.3"
    lock = (root / "tandoor.lock").read_text()
    assert "com.android.tools.build:aapt2:9.5.3-16666295:" in lock
    assert "com.android.tools.build:manifest-merger:32.5.3 " in lock
    compile_count, runtime_count, device_compile, device_runtime = GRAPHS[variant]
    for kind, count in [("compile", compile_count), ("runtime", runtime_count)]:
        ranked = sorted(app[kind], key=lambda entry: entry["rank"])
        gradle = [entry.get("module") or entry["lib"] for entry in ranked]
        section = lock.split(f"[{kind} :app {variant}]\n")[1].split("\n[")[0]
        tandoor = [line.split("#")[0] for line in section.strip().splitlines()]
        assert len(gradle) == count and tandoor == gradle, f"{variant} {kind} graph changed"
    assert len(app.get("deviceCompile") or []) == device_compile
    assert len(app.get("deviceRuntime") or []) == device_runtime
    return compile_count, runtime_count


def check(root, variant):
    if (root / "tandoor.xdl").exists() or (root / ".tandoor").exists():
        raise ValueError("Use a fresh disposable checkout")
    report = tandoor(root, variant, "import")
    assert report["variant"] == variant and not report["gaps"], report
    advice = report["advice"]
    assert sorted(note.split()[0] for note in advice) == ["Fulladle", "androidTestUtil", "refreshVersions"], advice
    compile_count, runtime_count = compare_graph(root, variant)
    # An empty list at import must still follow later property changes.
    module = root / "privacy-config/privacy-config-internal"
    xdl = (module / "tandoor.xdl").read_text()
    assert 'copyConfigPatches: { fromProperty "config_patches" }' in xdl, xdl
    assert 'CONFIG_PATCHES: { assetNames "copyConfigPatches" }' in xdl, xdl
    assert not (module / "build/generated/assets/configPatches").exists()
    print(f"{variant} imported the original generator and matched {compile_count} compile "
          f"and {runtime_count} runtime entries in order.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("--variant", choices=GRAPHS, default="playDebug")
    args = parser.parse_args()
    check(args.project.resolve(), args.variant)
