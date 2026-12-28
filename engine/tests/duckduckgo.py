"""Compare a disposable checkout of the pinned DuckDuckGo revision with Gradle."""
import argparse
import json
from pathlib import Path

from import_ci import import_variant, refused


# Ordered application compile/runtime counts and instrumentation compile/runtime counts.
GRAPHS = {
    "playDebug": (343, 410, 372, 131),
    "playRelease": (329, 393, 0, 0),
    "fdroidRelease": (329, 373, 0, 0),
    "internalDebug": (361, 434, 390, 131),
}


def compare(root, variant, messages, advice):
    # The internal app reaches the task through its own dependency graph.
    owner = ":app" if variant == "internalDebug" else ":privacy-config-internal"
    expected = {
        f"- {owner}: Tandoor cannot verify Gradle's added actions on :privacy-config-internal:copyConfigPatches",
        f"- {owner}: Tandoor cannot verify Gradle's task :privacy-config-internal:copyConfigPatches wired to :privacy-config-internal:preBuild",
        "- :privacy-config-internal: Gradle adds a source or generated directory that Tandoor does not supply: privacy-config/privacy-config-internal/build/generated/assets/configPatches",
    }
    if (len(messages) != len(expected) + 2 or set(messages[1:-1]) != expected
            or messages[0] != "Tandoor would build something else than Gradle here:"
            or not messages[-1].startswith("Say it in the build files")):
        raise AssertionError("Unexpected import result\n" + "\n".join(messages[:12])[:2400])
    assert sorted(note.split()[0] for note in advice) == ["Fulladle", "androidTestUtil", "refreshVersions"], advice
    compile_count, runtime_count = compare_graph(root, variant)
    assert "last import did not pass" in refused(root, "build", "--offline", "--locked")[0]
    print(f"{variant} matched {compile_count} compile and {runtime_count} runtime entries in order. "
          f"{len(expected)} known asset diagnostics blocked the build.")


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
    advice = []
    messages = import_variant(root, variant, advice)
    compare(root, variant, messages, advice)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("--variant", choices=GRAPHS, default="playDebug")
    args = parser.parse_args()
    check(args.project.resolve(), args.variant)
