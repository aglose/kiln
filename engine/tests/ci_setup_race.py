"""The same fresh CI job of Tandoor with the setup as it was and as it is now, on one runner. Only for bench/ci-setup.

    ci_setup_race.py begin SETUP PAIR CACHE | finish SETUP PAIR CACHE | report FOLDER
"""
import shutil, json, os, sys, time, hashlib
from pathlib import Path
from statistics import median
import clean_race as race

NEW = "new"

def begin(setup, pair, cache):
    race.begin("tandoor", pair, cache)
    with open(os.environ["GITHUB_ENV"], "a") as out:
        out.write("TANDOOR_SDK_ARRIVING=\n")

def finish(setup, pair, cache):
    start = json.loads((race.RACE / "begin.json").read_text())[3]
    marks = [("steps", time.time() - start)]
    def mark(name): marks.append((name, time.time() - start - sum(t for _, t in marks)))
    app, case, *_ = race.config()
    if setup != NEW:
        # What actions/engine did on main: the engine, then sdkmanager.
        commit, digest = (race.HERE / "ci_actions.pin").read_text().strip().split(":")
        race.run(race.HERE, dict(os.environ), [sys.executable, race.HERE.parent / "install_prebuilt.py", commit, "--sha256", digest, "--to", race.RACE / "tool/tandoor"], "engine")
        mark("engine")
        race.install_sdk([*race.SDK[app], *([race.LINT_SDK] if race.lints(app, case) else [])])
        mark("sdk")
    plain = race.environment
    late = os.environ.get("TANDOOR_SDK_ARRIVING")
    race.environment = lambda tool: dict(plain(tool), **({"TANDOOR_SDK_ARRIVING": late} if late else {}))
    output, stats = race.build("tandoor", False)
    mark("build")
    total = time.time() - start
    race.environment = plain
    race.stop_all()
    if late:
        race.run(race.HERE, dict(os.environ), [sys.executable, race.HERE.parent / "sdk_packages.py", "--finish"], "SDK packages")
    made = race.keep("tandoor", output)
    report = json.loads(output)
    warned = sum("kept native symbols" in json.dumps(w) for w in report.get("warnings", ()))
    stats.update(setup=setup, pair=int(pair), cache=cache, seconds=round(total, 2), parts={k: round(v, 1) for k, v in marks}, unstripped=warned, **made)
    file = Path("metrics.json")
    rows = json.loads(file.read_text()) if file.exists() else dict(app=app, case=case, runner=os.environ["RUNNER_INDEX"], cpu=race.cpu_model(), samples=[])
    rows["samples"].append(stats)
    print(stats, flush=True)
    file.write_text(json.dumps(rows))
    if len({r["result"] for r in rows["samples"]}) > 1:
        raise race.Failed("two builds differ")

# ---- a pull request: a small edit, and what main saved. Gradle has its build cache, Tandoor its compiled outputs and downloads.

EDIT = {race.HOMESAFE: "core-data/src/commonMain/kotlin/com/meticulouscreations/homesafe/AppVisibility.kt",
        race.KOTLINCONF: "core/src/commonMain/kotlin/org/jetbrains/kotlinconf/EventTimeZone.kt"}
BODY = {race.HOMESAFE: ("_inForeground.value = inForeground", "if (_inForeground.value != inForeground) _inForeground.value = inForeground"),
        race.KOTLINCONF: ('TimeZone.of("Europe/Berlin")', 'TimeZone.of("Europe/Berlin".trim())')}
SAVED = ("files", "actions")

def pr_settings():
    """Both tools with what CI recommends: Gradle's build cache on, Tandoor's action cache on, and lint offline, whose downloads are here."""
    command, environment = race.command, race.environment
    def with_cache(tool, offline, *a, **k):
        case = race.config()[1]
        if tool == "tandoor": k["engine"] = {"old": "tandoor", "new": "new"}[os.environ["ARM"]]
        got = command(tool, offline or tool == "tandoor" and case == "lint" and not SEEDING, *a, **k)
        return ["--build-cache" if c == "--no-build-cache" else c for c in got]
    late = os.environ.get("TANDOOR_SDK_ARRIVING")
    race.command = with_cache
    def settings(tool):
        env = environment(tool)
        if tool == "tandoor":
            env.update(TANDOOR_CACHE="on", **({"TANDOOR_SDK_ARRIVING": late} if late else {}))
            # With this, Tandoor keeps no result of lint (engine/CACHE.md). No project sets it on CI.
            del env["JAVA_TOOL_OPTIONS"]
        return env
    race.environment = settings

SEEDING = False

def pr_seed():
    global SEEDING
    SEEDING = True
    pr_settings()
    kept = Path("/home/runner/seed-store")
    for case in os.environ["CASES"].split(","):
        os.environ["CASE"] = case
        race.prepare()
        for arm in ("gradle", "old", "new"):
            os.environ["ARM"] = arm
            tool = "gradle" if arm == "gradle" else "tandoor"
            for again in ([False, True] if tool == "tandoor" and case == "lint" else [False]):
                # Lint keeps results only offline, and then its downloads have to be here.
                SEEDING = not again
                race.fresh(tool)
                t = time.monotonic()
                race.build(tool, False)
                print("Seeded", arm, case, round(time.monotonic() - t), "s", flush=True)
                race.stop_all()
            if arm == "new":
                seeds = [p for p in (race.STORE / "actions/ac").glob("*/*") if p.read_bytes().splitlines()[1].startswith(b"worker ")]
                assert len(seeds) == 1
                print("Seeded worker", seeds[0].name, flush=True)
            for folder in SAVED if tool == "tandoor" else ():
                for file in (race.STORE / folder).rglob("*"):
                    to = kept / arm / file.relative_to(race.STORE)
                    if file.is_file() and not to.exists():
                        to.parent.mkdir(parents=True, exist_ok=True)
                        file.rename(to)
            # Libraries that the last arm converted would otherwise be missing from the actions of the next one.
            race.wipe(race.STORE)
        race.wipe(race.RACE)
    for folder in (*(kept / a / n for a in ("old", "new") for n in SAVED), *sorted((race.gradle_home() / "caches").iterdir())):
        print(folder, sum(p.stat().st_size for p in folder.rglob("*") if p.is_file() and not p.is_symlink()) // 2**20, "MiB", flush=True)

def pr_begin(tool, pair):
    begin(tool, pair, "usual") if tool == "tandoor" else race.begin(tool, pair, "usual")
    # Give all arms the same temporary signing identity on this runner.
    if os.environ["CASE"] != "lint":
        key = race.RACE / "debug.keystore"
        if not key.exists():
            env = race.environment(tool)
            keytool = Path(env["JAVA_HOME"]) / "bin/keytool"
            race.run(race.RACE, env, [keytool, "-genkeypair", "-keystore", key, "-storepass", "android",
                         "-keypass", "android", "-alias", "androiddebugkey", "-storetype", "JKS", "-keyalg", "RSA",
                         "-keysize", "2048", "-validity", "10000", "-dname", "CN=Android Debug,O=Android,C=US"], "keytool")
        target = race.HOME / ".android/debug.keystore"
        target.parent.mkdir(exist_ok=True)
        target.write_bytes(key.read_bytes())
    file = race.APP / EDIT[os.environ["APP"]]
    text = file.read_text()
    if os.environ["CHANGE"] == "body":
        old, new = BODY[os.environ["APP"]]
        assert text.count(old) == 1
        file.write_text(text.replace(old, new))
    else:
        file.write_text(text + "\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n")
    race.settle()
    (race.RACE / "begin.json").write_text(json.dumps([tool, pair, "usual", time.time()]))

def pr_finish(tool, pair):
    start = json.loads((race.RACE / "begin.json").read_text())[3]
    marks = [("restore" if tool == "gradle" else "engine, sdk, restore", time.time() - start)]
    app, case, *_ = race.config()
    if tool == "gradle":
        race.install_sdk(race.SDK[app])
        marks.append(("sdk", time.time() - start - marks[0][1]))
    pr_settings()
    before = time.time()
    output, stats = race.build(tool, False)
    marks.append(("build", time.time() - before))
    total = time.time() - start
    race.stop_all()
    if tool == "tandoor":
        race.run(race.HERE, dict(os.environ), [sys.executable, race.HERE.parent / "sdk_packages.py", "--finish"], "SDK packages")
        steps = json.loads(output).get("steps", ())
        hit = "restored from the action cache"
        stats["kotlin_steps"] = [(s["step"], s["why"] == hit, s["start"], s["seconds"]) for s in steps if s["step"].endswith(" kotlin")]
        stats["restored"] = sum(s["why"] == hit for s in steps)
        stats["kotlin"] = sum(s["step"].endswith(" kotlin") and s["why"] != hit for s in steps)
        dex = [s for s in steps if s["step"].endswith(" dex") and not s["step"].startswith(":")]
        stats["library_dex"] = len(dex)
        if case != "lint" and (not dex or any(s["why"] != hit for s in dex)):
            raise race.Failed("missing converted libraries")
    if tool == "tandoor":
        assert [name for name,hit,_,_ in stats["kotlin_steps"] if not hit] == [":core kotlin"]
        assert stats["library_dex"] == 212
        if os.environ["ARM"] == "new":
            manifests = [p for p in (race.STORE / "actions/ac").glob("*/*") if p.read_bytes().splitlines()[1].startswith(b"worker ")]
            assert len(manifests) == 1 and manifests[0].stat().st_mtime >= before, "worker cache entry unread"
            stats["worker_entry"] = manifests[0].name
        verify_engine(output, case)
        if os.environ["ARM"] == "new" and int(pair) == 2:
            shutil.copytree(race.STORE / "files", race.RACE / "downloads", copy_function=os.link)
    made = race.keep(tool, output)
    stats.update(setup=os.environ["ARM"], pair=int(pair), cache="pull request", seconds=round(total, 2), parts={k: round(v, 1) for k, v in marks}, **made)
    file = Path("metrics.json")
    rows = json.loads(file.read_text()) if file.exists() else dict(app=app, case=case + ", " + os.environ["CHANGE"], runner=os.environ["RUNNER_INDEX"], cpu=race.cpu_model(), samples=[], differences=[])
    rows["samples"].append(stats)
    print({k: v for k, v in stats.items() if k != "slow"}, flush=True)
    file.write_text(json.dumps(rows))
    mine = [r["result"] for r in rows["samples"] if r["setup"] != "gradle"]
    rows["same"] = len(set(mine)) <= 1
    if not rows["same"]:
        raise race.Failed("engine payload or lint findings differed")
    if len(rows["samples"]) % 3 == 0:
        rows["differences"] += race.check(race.environment("tandoor"))
        print("Differences", rows["differences"])
        file.write_text(json.dumps(rows))

def verify_engine(output, case):
    report = json.loads(output)
    digest = lambda data: hashlib.sha256(data).hexdigest()
    hashes = {"warnings": digest(json.dumps(report.get("warnings", []), sort_keys=True).encode())}
    root = race.APP / ".tandoor/debug"
    for path in sorted(root.rglob("*")):
        if path.is_file() and (path.suffix in (".class", ".dex", ".kotlin_module") or path.name in ("abi.jar", "stability-info.json")):
            hashes[path.relative_to(root).as_posix()] = digest(path.read_bytes())
    if case != "lint":
        hashes["apk"] = digest((race.APP / report["apk"]).read_bytes())
    worker, = [p for p in (race.STORE / "worker").iterdir() if p.is_dir()]
    classes = sorted(worker.rglob("*.class"))
    assert len(classes) >= 10
    for file in classes:
        hashes["worker/" + file.relative_to(worker).as_posix()] = digest(file.read_bytes())
    stamp = race.RACE / "engine-fingerprint"
    if stamp.exists():
        prior = json.loads(stamp.read_text())
        changed = sorted(k for k in hashes.keys() | prior.keys() if prior.get(k) != hashes.get(k))
        if changed:
            from collections import Counter
            print("Differences",Counter(k if k in ("warnings","apk") else Path(k).suffix for k in changed))
            raise race.Failed("engine output, report or diagnostics differed")
    stamp.write_text(json.dumps(hashes))
    print("Verified",len(hashes),"items, warnings",len(report.get("warnings", [])))

def clean_proof():
    app, case, *_ = race.config()
    rows = json.loads(Path("metrics.json").read_text())
    assert len(rows["samples"]) == 6 and rows["same"]
    race.install_sdk([*race.SDK[app], race.LINT_SDK])
    for binary in ("tandoor", "new"):
        print("Clean reference", binary)
        race.stop_all()
        race.fresh("tandoor")
        race.wipe(race.STORE,race.HOME,race.NOTHING)
        race.NOTHING.mkdir()
        race.HOME.mkdir()
        shutil.copytree(race.RACE / "downloads", race.STORE / "files")
        if case != "lint":
            target = race.HOME / ".android/debug.keystore"
            target.parent.mkdir()
            target.write_bytes((race.RACE / "debug.keystore").read_bytes())
        file = race.APP / EDIT[app]
        assert os.environ["CHANGE"] == "private"
        file.write_text(file.read_text() + "\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n")
        env = race.environment("tandoor")
        del env["JAVA_TOOL_OPTIONS"]
        assert env["TANDOOR_CACHE"] == "off"
        output, _ = race.measured(race.APP, env, race.command("tandoor", True, engine=binary), "clean reference")
        verify_engine(output,case)
        made = race.keep("tandoor",output)
        if any(r["result"] != made["result"] for r in rows["samples"] if r["setup"] != "gradle"):
            raise race.Failed("clean payload or lint findings differed")
    rows["clean"] = True
    Path("metrics.json").write_text(json.dumps(rows))
    print("Both clean results verified")

def small():
    app, case, *_ = race.config()
    assert case == "debug"
    rows = json.loads(Path("metrics.json").read_text())
    assert rows["clean"] and rows["same"]
    order = ["old", "new"] if int(os.environ["RUNNER_INDEX"]) == 0 else ["new", "old"]
    rows["small"] = []
    for i,arm in enumerate(order+order[::-1]):
        race.stop_all()
        race.fresh("tandoor")
        race.wipe(race.STORE, race.HOME, race.NOTHING)
        race.NOTHING.mkdir()
        shutil.copytree(Path("/home/runner/seed-store") / arm, race.STORE)
        target = race.HOME / ".android/debug.keystore"
        target.parent.mkdir(parents=True)
        target.write_bytes((race.RACE / "debug.keystore").read_bytes())
        file = race.APP / EDIT[app]
        file.write_text(file.read_text() + "\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n")
        env = race.environment("tandoor")
        env["TANDOOR_CACHE"] = "on"
        del env["JAVA_TOOL_OPTIONS"]
        race.settle()
        command = race.command("tandoor", False, engine={"old":"tandoor","new":"new"}[arm])
        output, stats = race.measured(race.APP,env,command,"constrained build")
        report = json.loads(output)
        settings = report["settings"]
        print("Constrained",arm,stats,settings)
        assert settings["cpus"] == 2 and settings["memoryMiB"] == 8192
        dex = [s for s in report["steps"] if s["step"].endswith(" dex") and not s["step"].startswith(":")]
        assert len(dex) == 212 and all(s["why"] == "restored from the action cache" for s in dex)
        verify_engine(output, case)
        rows["small"].append(dict(stats,setup=arm,pair=i//2+1))
    Path("metrics.json").write_text(json.dumps(rows))

def report(folder):
    print("|App|Case|Runner|Pair|Gradle s|Old s|New s|Old to new|Gradle to new|Gradle|Old|New|MiB|CPU s|Alike|Differences|\n|---|---|---|---|---:|---:|---:|---:|---:|---|---|---|---|---|---|---:|")
    for m in sorted((json.loads(p.read_text()) for p in Path(folder).rglob("metrics.json")), key=lambda m: (m["app"], m["case"], m["runner"])):
        found = {}
        for r in m["samples"]: found.setdefault(r["pair"], {})[r["setup"]] = r
        for pair, p in sorted(found.items()):
            if len(p) < 3: continue
            g, a, b = (p[k] for k in ("gradle", "old", "new"))
            text = lambda r: ", ".join(f"{k} {v}" for k, v in r["parts"].items())
            change = lambda x, y: f"{100 * (y['seconds'] / x['seconds'] - 1):+.1f}%"
            print(f"|{m['app']}|{m['case']}|{m['runner']} {m['cpu']}|{pair}|{g['seconds']:.1f}|{a['seconds']:.1f}|{b['seconds']:.1f}|{change(a, b)}|{change(g, b)}|{text(g)}|{text(a)}|{text(b)}|"
                  + " / ".join(str(r["used_mib"]) for r in (g, a, b)) + "|" + " / ".join(str(r["cpu_seconds"]) for r in (g, a, b)) + f"|{m.get('same')}|{len(m['differences'])}|")

if __name__ == "__main__":
    try:
        {"small": small, "clean-proof": clean_proof, "begin": begin, "finish": finish, "report": report, "pr-seed": pr_seed, "pr-begin": pr_begin, "pr-finish": pr_finish}[sys.argv[1]](*sys.argv[2:])
    except race.Failed as error:
        sys.exit(f"Failed: {error}")