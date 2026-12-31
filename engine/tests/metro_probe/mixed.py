"""Standalone diagnostic for an opt-in mixed KMP producer trial. No result is trusted without a whole compile."""
import json
import os
from pathlib import Path
import struct
import subprocess

from duckduckgo_profile import sha256
import local_structure

records = {}
problems = []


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
    arm.env.update(TANDOOR_KMP_METRO_PROBE=str(folder), TANDOOR_OUT=str(arm.temp / "demo-out"))
    src = arm.root / "app/shared/src"
    common = {p:p.read_text() for p in src.glob("commonMain/kotlin/**/*.kt")}
    android = set(src.glob("androidMain/kotlin/**/*.kt"))
    models = {p for p,t in common.items() if "@Serializable" in t or "@kotlinx.serialization.Serializable" in t}
    # Include small producers for remembered values, nested composables, default
    # arguments and control flow. The compiler itself decides the dirty closure.
    compose = set()
    for pattern in ("remember(", "@Composable (", "rememberSaveable(", "if (", "when (", "Modifier =", "LaunchedEffect("):
        choices = sorted((len(t),p) for p,t in common.items() if "@Composable" in t and pattern in t and "actual " not in t and "expect " not in t)
        if choices:
            compose.add(choices[0][1])
    dense = [(t.count("@Composable"),p) for p,t in common.items() if "remember" in t and "actual " not in t and "expect " not in t]
    if dense:
        compose.add(max(dense)[1])
    witnesses = sorted(android | models | compose)
    print("Producers", len(android), len(models), len(compose), len(witnesses), sum(p.stat().st_size for p in witnesses),
          [p.name for p in witnesses], flush=True)
    (folder / "selected").write_text("".join(str(f)+"\n" for f in witnesses))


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
        return
    original = records[arm.expected if case=="fresh" else case]
    status = {k: checks[k] == v for k,v in original.items()}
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
    packed = "byte-verified trial" in step["why"]
    if not (proof / "before").exists():
        print("Trial bypassed",step["why"])
        problems.append((case,"no trial"))
        return
    trial = prefix if packed else proof
    if not (trial/"names").is_file():
        problems.append((case,"failed trial"))
        return
    baseline = names(proof/"before",out,root)
    partial = names(trial/"names",out,root)
    whole = names(proof/"whole-names" if packed else prefix/"names",out,root)
    changed = difference(partial,whole)
    classes = tree(trial/"kotlin")
    classdiff = difference(classes,tree(proof/"whole-kotlin" if packed else prefix/"kotlin"))
    tracked = (proof/"tracked").read_text().splitlines()
    reads = [set(line.split("\t")[1].split()) for line in (proof/"globals").read_text().splitlines()]
    log = (arm.temp/"observer/events").read_text().splitlines()
    rounds = log[arm.rounds:]
    arm.rounds = len(log)
    previous = set(log[-len(rounds)-1].split("\t")[1].split())
    print("All trial files",len(tracked),sum(Path(p).stat().st_size for p in tracked if Path(p).exists()),
          [Path(p).name for p in tracked],flush=True)
    print("Names",len(partial),"unknown",sum(c==-1 for c,v in partial.values()),"vs previous",len(difference(partial,baseline)),
          "vs whole",len(changed),changed[:12],"class count",len(classes),"mismatches",len(classdiff),classdiff[:12],flush=True)
    print("Observer rounds",[(len(line.split("\t")[0].split(",")),len(line.split("\t")[1].split())) for line in rounds])
    exact = False
    if len(rounds)==2:
        events,control = (set(line.split("\t")[1].split()) for line in rounds)
        exact = previous == events == control and bool(reads) and all(r==events for r in reads)
        print("Before/trial/whole",len(previous),len(events),len(control),"global missing",sorted(control-events),
              "extra",sorted(events-control),"Android callbacks",list(map(len,reads)),"exact",exact)
    row["proof"] = dict(verified=packed, origin=exact, tracked=len(tracked), changed=len(changed), classes=len(classes))
    if not packed or not exact or changed or classdiff:
        problems.append((case,"incomplete"))
    print("Packaged byte-verified trial",packed,flush=True)


def run(arms,temp):
    local_structure.CASES = local_structure.CASES[:6]
    gradle,main,shadow = (arms[k] for k in ("gradle-ic","main","candidate"))
    # Prime AGP's signing inputs before the first control APK.
    gradle.warm()
    main.warm()
    configure(shadow)
    shadow.warm()
    shadow.rounds = len((temp/"observer/events").read_text().splitlines())
    initial = main.edits.structure.files["middle",True].read_bytes()
    samples = {key:arms[key].session(1,structural=True) for key in ("gradle-ic","main","candidate")}
    assert main.hashes == shadow.hashes
    for i,case in enumerate(reversed(local_structure.CASES[-2:]),1):
        if i==2:
            main.edits.structure.files["middle",True].write_bytes(initial)
        main.expected = case
        main.build("fresh",i,clean=True,same=case)
    Path("metrics.json").write_text(json.dumps(samples,indent=2))
    print("Result", problems,flush=True)
    assert not problems, problems
