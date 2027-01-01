"""Standalone diagnostic for an opt-in mixed KMP producer trial. No result is trusted without a whole compile."""
from copy import deepcopy
import json
import os
from pathlib import Path
import struct
import subprocess

from duckduckgo_profile import sha256
import local_structure

records = {}
problems = []
ordered_warnings = {}


def singleton_sources(classes, common):
    # Prior bytecode only suggests sources to recompile. The observer still
    # checks actual reads against both whole compilations.
    found = set()
    for artifact in classes.rglob("ComposableSingletons$*Kt.class"):
        data = artifact.read_bytes()
        if b"composableLambdaInstance" not in data:
            continue
        name = artifact.stem.split("$", 1)[1].removesuffix("Kt") + ".kt"
        for src in common:
            if src.name == name and name.encode() in data:
                found.add(src)
    return found


def configure(arm):
    folder = arm.temp / "observer"
    classes = folder / "classes"
    service = classes / "META-INF/services/org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar"
    service.parent.mkdir(parents=True)
    service.write_text("probe.Observer\n")
    jars = []
    for name in ("kotlin-compiler-embeddable", "kotlin-stdlib"):
        artifact = name + "-2.5.0.jar"
        jar = next(p for base in [arm.temp/"main-store/files", Path(os.environ["GRADLE_USER_HOME"])/"caches/modules-2/files-2.1"]
                   for p in base.rglob(artifact))
        jars.append(str(jar))
    subprocess.run(["javac", "-proc:none", "-cp", os.pathsep.join(jars), "-d", str(classes),
                    str(Path(__file__).with_name("Observer.java"))], check=True)
    subprocess.run(["jar", "cf", str(folder/"observer.jar"), "-C", str(classes), "."], check=True)
    arm.env.update(TANDOOR_KMP_METRO_PROBE=str(folder))


def select(arm):
    folder = arm.temp / "observer"
    src = arm.root / "app/shared/src"
    common = {p:p.read_text() for p in src.glob("commonMain/kotlin/**/*.kt")}
    android = set(src.glob("androidMain/kotlin/**/*.kt"))
    models = {p for p,t in common.items() if "@Serializable" in t or "@kotlinx.serialization.Serializable" in t}
    # The platform source receives location-free callbacks. Small common
    # sources induce serialization and Compose reads. Never manufacture reads.
    platform = {min(android, key=lambda p: (p.stat().st_size, p))}
    def compose(patterns):
        found = set()
        for pattern in patterns:
            choices = sorted((len(t), p) for p, t in common.items()
                             if "@Composable" in t and pattern in t and "actual " not in t and "expect " not in t)
            if choices:
                found.add(choices[0][1])
        return found

    small = ("remember(", "@Composable (", "Modifier =", "if (")
    dense = [(t.count("@Composable"), p) for p,t in common.items()
             if "remember" in t and "actual " not in t and "expect " not in t]
    singletons = singleton_sources(Path(arm.env["TANDOOR_OUT"]) / "debug/app/shared/kotlin", common)
    print("Compose lambda sources", sorted((p.stat().st_size,p.name) for p in singletons), flush=True)
    if not singletons:
        print("No singleton producer found. Retaining the medium control and testing automatic propagation.")
    # The first trial relies on the platform files dirtied by Metro. Missing
    # platform callbacks or even a single changed lookup row reject the trial.
    lean = models | set(sorted(singletons, key=lambda p: (p.stat().st_size,p))[:1])
    producers = {
        "lean": lean,
        "targeted": lean | platform | compose(small),
        "medium": platform | models | compose(small + ("rememberSaveable(", "when (", "LaunchedEffect("))
                  | {max(dense)[1]},
    }
    for name, selected in producers.items():
        witnesses = sorted(selected)
        print("Producers", name, len(witnesses), sum(p.stat().st_size for p in witnesses),
              [p.name for p in witnesses], flush=True)
        (folder / name).write_text("".join(str(f)+"\n" for f in witnesses))


def names(path, out, root):
    rows = {}
    with path.open("rb") as f:
        while raw := f.read(2):
            width, = struct.unpack(">H", raw)
            key = f.read(width).replace(os.fsencode(out),b"#OUT#").replace(os.fsencode(root),b"#ROOT#")
            count, = struct.unpack(">i", f.read(4))
            assert count >= -1 and key not in rows
            values = f.read(max(count,0)*8)
            assert len(values) == 8*max(count,0)
            rows[key] = (count, values)
    assert rows
    return rows


def tree(path):
    return {str(p.relative_to(path)):sha256(p) for p in path.rglob("*") if p.is_file()}


def difference(a,b):
    return [str(k) for k in a.keys() | b.keys() if a.get(k) != b.get(k)]


def capture(arm, case, out, data, row):
    prefix = out/"debug/app/shared"
    root = arm.root
    def standard(b):
        return b.replace(os.fsencode(out),b"#OUT#").replace(os.fsencode(root),b"#ROOT#")
    checks = {"apk":sha256(root/data["apk"]),
              "warnings":standard(json.dumps(data["warnings"],sort_keys=True).encode()),
              "names":{}, "classes":{}}
    for path in (out/"debug").rglob("names"):
        if path.is_file() and not any("@" in p or p=="proof" for p in path.parts):
            module = str(path.parent.relative_to(out))
            checks["names"][module] = standard(path.read_bytes())
            checks["classes"][module] = tree(path.parent / "kotlin")
    assert "debug/app/shared" in checks["names"] and checks["classes"]["debug/app/shared"]
    step, = [s for s in data["steps"] if s["step"] == ":app:shared kotlin"]
    print("Record",arm.tool,case,step,len(data["warnings"]),checks["apk"],flush=True)
    if arm.tool == "main" and case != "fresh":
        records[case] = checks
        ordered_warnings[case] = data["warnings"]
        return
    original = records[arm.expected if case=="fresh" else case]
    status = {k: checks[k] == v for k,v in original.items()}
    if case != "fresh":
        # Timed arms have matching absolute paths. Compare raw ordered
        # diagnostics too, before any root substitution used for --once.
        status["raw_warnings"] = data["warnings"] == ordered_warnings[case]
        if not status["raw_warnings"]:
            left, right = data["warnings"], ordered_warnings[case]
            for index, (actual, expected) in enumerate(zip(left, right)):
                if actual != expected:
                    print("First raw warning mismatch", index, str(actual)[:600], str(expected)[:600])
                    break
    print("Parity",status,flush=True)
    if not all(status.values()):
        problems.append((case,status))
        for k in ("classes","names"):
            print(k,difference(checks[k],original[k])[:8])
        if not status["warnings"]:
            a,b = (json.loads(x["warnings"]) for x in [checks,original])
            print("Warning delta", len(a),len(b),sum(i!=j for i,j in zip(a,b)))
    if case == "fresh":
        return
    proof = prefix / "proof"
    if not (proof / "before/names").exists():
        problems.append((case, "no trial"))
        print("Trial bypassed", step["why"])
        return
    packed = step["why"].partition(", byte-verified trial ")[2].split(",")[0]
    baseline = names(proof/"before/names", out, root)
    old_classes = tree(proof/"before/kotlin")
    whole = names(proof/"whole-names" if packed else prefix/"names", out, root)
    control_classes = tree(proof/"whole-kotlin" if packed else prefix/"kotlin")
    observe = arm.temp / "observer"
    log = (observe / "events").read_text().splitlines()
    def keys(line):
        return set(line.split("\t")[1].split())
    previous = keys(log[arm.rounds - 1])
    control = keys(log[-1])
    observed = len(log) - arm.rounds
    arm.rounds = len(log)
    (observe / "reverse").touch()
    edited = arm.edits.structure.files["middle", case.endswith("-annotated")]
    path = standard(os.fsencode(edited))
    facade = edited.read_text().splitlines()[0].split()[1].replace(".", "/") + "/" + edited.stem + "Kt.class"
    row["proof"] = {}
    for name in ("lean", "targeted", "medium"):
        folder = proof / name
        events = (folder / "events").read_text().splitlines()
        observed -= len(events)
        trial = prefix if packed == name else folder
        if not (trial / "names").is_file():
            print("Failed trial", name)
            continue
        partial = names(trial/"names", out, root)
        classes = tree(trial/"kotlin")
        changed = difference(partial, whole)
        classdiff = difference(classes, control_classes)
        previous_rows = difference(partial, baseline)
        previous_classes = difference(classes, old_classes)
        unknown = sum(c == -1 for c,v in partial.values())
        tracked = (folder/"tracked").read_text().splitlines()
        reads = {line.split("\t")[0]: keys(line) for line in (folder/"globals").read_text().splitlines()}
        android = {f for f in tracked if "/androidMain/" in f}
        actual = keys(events[0]) if len(events) == 1 else set()
        origin = (bool(previous) and previous == actual == control and bool(android)
                  and reads.keys() == android and all(r == actual for r in reads.values()))
        eligible = (origin and not unknown and partial.keys() == baseline.keys()
                    and classes.keys() == old_classes.keys() and previous_rows == [str(path)]
                    and previous_classes == [facade] and not changed and not classdiff)
        print("Trial", name, "sources", len(tracked), sum(Path(p).stat().st_size for p in tracked),
              [Path(p).name for p in tracked], flush=True)
        print("Names", len(partial), "unknown", unknown, "vs previous", previous_rows[:5],
              "vs whole", len(changed), changed[:5], "classes", len(classes), "vs previous", previous_classes[:5],
              "vs whole", len(classdiff), classdiff[:5], flush=True)
        print("Before/trial/whole", len(previous), len(actual), len(control), "global missing", sorted(control-actual),
              "extra", sorted(actual-control), "Android callbacks", list(map(len, reads.values())),
              "exact", origin, "eligible", eligible, "IR files", [len(line.split("\t")[0].split(",")) for line in events])
        row["proof"][name] = dict(verified=packed == name, origin=origin, eligible=eligible, tracked=len(tracked),
                                  changed=len(changed), classes=len(classes), different=len(classdiff))
    print("Packaged byte-verified trial", packed, "whole rounds", observed, flush=True)
    if observed != 1 or not row["proof"].get(packed, {}).get("eligible"):
        problems.append((case, "incomplete producer evidence"))


def run(arms,temp):
    local_structure.CASES = local_structure.CASES[:6]
    gradle,main,shadow = (arms[k] for k in ("gradle-ic","main","candidate"))
    # Prime AGP's signing inputs before the first control APK.
    main.mixed = shadow.mixed = True
    gradle.warm()
    main.warm()
    # D8 diagnostics include input paths and sort by those paths. Run both
    # tools at the very same locations, with separate fixtures and stores.
    # Only the ephemeral hosted race directories are moved, after stop().
    pristine = shadow.root
    shadow.root, shadow.edits = main.root, deepcopy(main.edits)
    for key in ("TANDOOR_STORE", "TANDOOR_OUT"):
        shadow.env[key] = main.env[key]
    configure(shadow)
    initial = main.edits.structure.files["middle",True].read_bytes()
    samples = {key:arms[key].session(1,structural=True) for key in ("gradle-ic","main")}
    for path in (main.root, Path(main.env["TANDOOR_STORE"]), Path(main.env["TANDOOR_OUT"])):
        assert path.parent == temp
        path.rename(temp / ("control-" + path.name))
    pristine.rename(shadow.root)
    shadow.warm()
    select(shadow)
    shadow.rounds = len((temp/"observer/events").read_text().splitlines())
    samples["candidate"] = shadow.session(1,structural=True)
    assert main.hashes == shadow.hashes
    # The same cumulative edits are still present in the second fixture.
    # Restore the control tree and store for the independent cold main arm.
    for path in (main.root, Path(main.env["TANDOOR_STORE"]), Path(main.env["TANDOOR_OUT"])):
        path.rename(temp / ("observed-" + path.name))
        (temp / ("control-" + path.name)).rename(path)
    for i,case in enumerate(reversed(local_structure.CASES[-2:]),1):
        if i==2:
            main.edits.structure.files["middle",True].write_bytes(initial)
        main.expected = case
        main.build("fresh",i,clean=True,same=case)
    Path("metrics.json").write_text(json.dumps(samples,indent=2))
    print("Result", problems,flush=True)
    assert not problems, problems
