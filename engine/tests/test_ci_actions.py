"""The actions `engine` and `compiled-outputs` and the workflow release-app.yml: who may save, restore and delete, what a difference does, and what a release never takes.

A small program stands in for Tandoor. It keeps results in a store the way engine/CACHE.md describes, so the scripts run as in a job.
"""
import hashlib
import itertools
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import textwrap
import unittest
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[2]
ACTIONS = ROOT / "actions"
WORKFLOW = re.sub(r"(?m)^ *#.*\n", "", (ROOT / ".github/workflows/release-app.yml").read_text(encoding="utf-8"))
EVENTS = ["push", "schedule", "workflow_dispatch", "pull_request", "pull_request_target", "workflow_run", "issue_comment", "merge_group",
          "release", "repository_dispatch", "create", "deployment", "workflow_call", ""]
REFS = ["refs/heads/main", "refs/heads/feature", "refs/heads/release/1.2", "refs/pull/7/merge", "refs/tags/main", "refs/tags/v1", ""]
COMMIT, DIGEST = "a" * 40, "b" * 64

FAKE = r'''#!{python}
import hashlib, json, os, pathlib, sys
root = pathlib.Path.cwd()
sha = lambda data: hashlib.sha256(data).hexdigest()
if sys.argv[1] == "help":
    sys.exit("tandoor build " + os.environ.get("FAKE_HELP", ""))  # on stderr and with status 1, as the real one
if sys.argv[1] == "show":
    values = [dict(path=f'signing["up"].{{k}}.env', value=v) for k, v in json.loads(os.environ.get("FAKE_SIGNING", "{{}}")).items()]
    sys.exit(print(json.dumps(dict(values=values))))
if sys.argv[1] != "build":
    (root / "also").write_text(" ".join(sys.argv[1:]))
elif os.environ.get("FAKE_FAIL"):
    print(json.dumps(dict(ok=False, failed=[dict(step=":low kotlin", errors=[dict(file="Low.kt", line=3, message="no such name")])])))
    sys.exit(1)
store, steps, app = pathlib.Path(os.environ["TANDOOR_STORE"]) / "actions", [], []
for module in ("low", "app"):
    source = b"".join(p.read_bytes() for p in sorted((root / module).rglob("*.kt")))
    key = sha(module.encode() + source)
    entry, why = store / "ac" / key[:2] / key, "first time"
    if os.environ["TANDOOR_CACHE"] == "on" and entry.is_file():
        blob = entry.read_text().split("\n")[1].split()[1]
        out, why = (store / "cas" / blob[:2] / blob).read_bytes(), "restored from the action cache"
    else:
        out = b"compiled " + source + os.environ.get("FAKE_NOISE", "").encode()
        if os.environ["TANDOOR_CACHE"] == "on":
            blob = sha(out)
            text = json.dumps(dict(key=key, files=[["A.class", len(out), blob]], dirs=[], notes=[]))
            for path, data in ((entry, f"{{'1' * 64}}\nkotlin {{blob}} {{len(out)}}\n{{text}}".encode()), (store / "cas" / blob[:2] / blob, out)):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
    steps.append(dict(step=f":{{module}} kotlin", why=why, start=0, seconds=1.0))
    app.append(out)
place = root / ".tandoor/app"
place.mkdir(parents=True, exist_ok=True)
if "--bundle" in sys.argv:
    import zipfile
    (place / "mapping.txt").write_text("a -> b")
    with zipfile.ZipFile(place / "app.aab", "w") as z:
        z.writestr(zipfile.ZipInfo("base/dex/classes.dex"), b"".join(app))  # without the time, as the real one
    if "--unsigned" not in sys.argv and os.environ.get("KEY_FILE"):
        import subprocess
        java = pathlib.Path(os.environ["JAVA_HOME"]) / "bin/jarsigner"
        subprocess.run([java, "-keystore", os.environ["KEY_FILE"], "-storepass:env", "KEY_STORE_PASSWORD", "-keypass:env", "KEY_PASSWORD",
                        place / "app.aab", os.environ["KEY_ALIAS"]], check=True, stdout=2)
    (root / "asked").write_text(" ".join(sys.argv[1:]))
    print(json.dumps(dict(ok=True, bundle=".tandoor/app/app.aab", steps=steps)))
else:
    (place / "app.apk").write_bytes(b"".join(app))
    if sys.argv[1] == "build":
        print(json.dumps(dict(ok=True, apk=".tandoor/app/app.apk", steps=steps)))
'''


def text(name):
    return (ACTIONS / name).read_text(encoding="utf-8")


def steps(name):
    """Every step of an action as the text of its lines, without comments."""
    body = re.sub(r"(?m)^ *#.*\n", "", text(name + "/action.yml").split("  steps:\n", 1)[1])
    return re.split(r"\n    - ", "\n" + body.rstrip())[1:]


def condition(step):
    m = re.search(r"^\s*if: (.+)$", step, re.M)
    return m[1] if m else "true"


def evaluate(expression, values):
    """An expression of a workflow, in as far as these files use them. An unknown name is an error, not false."""
    words = re.findall(r"'(?:[^']|'')*'|&&|\|\||[!=]=|[(),]|[\w.-]+", expression)
    assert "".join(words) == re.sub(r"\s+(?=(?:[^']*'[^']*')*[^']*$)", "", expression), expression
    # GitHub compares texts without regard to upper and lower case.
    calls = {"contains": lambda l, x: x.lower() in [y.lower() for y in l], "fromJSON": json.loads, "format": lambda t, *a: t.format(*a),
             "always": lambda: True}
    out = []
    for w in words:
        if w.startswith("'"):
            out.append(repr(w[1:-1].replace("''", "'")))
        elif w in ("&&", "||"):
            out.append({"&&": " and ", "||": " or "}[w])
        elif w in ("==", "!=", "(", ")", ",") or w in calls:
            out.append(w)
        else:
            out.append(repr(values[w]) if w != "true" else "True")
    return eval("".join(out), {"__builtins__": {}}, calls)  # The text is a file of this repository.


def default(event, ref, branch="main"):
    return event == "schedule" or event in ("push", "workflow_dispatch") and bool(branch) and ref == f"refs/heads/{branch}"


class Runner(unittest.TestCase):
    """A folder with a project, the files of a runner, and programs that stand in for others."""

    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.project, self.bin = self.home / "project", self.home / "bin"
        for folder in ("project/low/src", "project/app/src", "bin", "temp", "jdk/lib"):
            (self.home / folder).mkdir(parents=True)
        for name in ("tandoor.xdl", "low/tandoor.xdl", "app/tandoor.xdl"):
            (self.project / name).write_text("")
        (self.project / "low/src/Low.kt").write_text("package low\n")
        (self.project / "app/src/App.kt").write_text("package app\n")
        (self.home / "jdk/release").write_text("21")
        (self.home / "jdk/lib/modules").write_text("modules")
        self.program("tandoor", FAKE.format(python=sys.executable))
        self.git("init", "-q")
        self.git("add", ".")
        self.git("commit", "-qm", "one")
        self.sha = self.git("rev-parse", "HEAD")
        self.base = dict(PATH=f"{self.bin}{os.pathsep}{os.environ['PATH']}", HOME=str(self.home), RUNNER_TEMP=str(self.home / "temp"),
                         JAVA_HOME=str(self.home / "jdk"), GITHUB_REPOSITORY="owner/app", GITHUB_RUN_ID="5", GITHUB_RUN_ATTEMPT="1",
                         TANDOOR="tandoor", DEFAULT_BRANCH="main", EVENT="push", REF="refs/heads/main", SHA=self.sha)

    def git(self, *args):
        return subprocess.check_output(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
                                       cwd=self.project, text=True).strip()

    def program(self, name, content):
        (self.bin / name).write_text(content)
        (self.bin / name).chmod(0o755)

    def run_script(self, script, *args, ok=True, **env):
        out = self.home / "output"
        out.write_text("")
        env = {**self.base, "GITHUB_OUTPUT": str(out), "GITHUB_PATH": str(self.home / "path"), **env}
        r = subprocess.run([sys.executable, "-I", "-B", str(ROOT / script), *args], cwd=self.project, env=env, capture_output=True, text=True)
        self.said = r.stdout + r.stderr
        self.assertEqual(r.returncode == 0, ok, self.said)
        return dict(line.split("=", 1) for line in out.read_text().splitlines())


class Steps(unittest.TestCase):
    def test_actions_of_others_are_pinned_and_scripts_have_no_expressions(self):
        for name in ("engine", "compiled-outputs"):
            for step in steps(name):
                if uses := re.search(r"uses: (\S+)", step):
                    self.assertRegex(uses[1], r"^actions/(cache/restore|cache/save)@[0-9a-f]{40}$")
                else:
                    self.assertNotIn("${{", step.split("run:", 1)[1], "an expression in a script runs whatever is in it")
        for uses in re.findall(r"uses: (\S+)", text("compiled-outputs/example.yml") + WORKFLOW):
            self.assertRegex(uses, r"@[0-9a-f]{40}$|^aglose/tandoor/actions/(engine|compiled-outputs)@TANDOOR_COMMIT$|^\./tandoor/actions/engine$")
        for script in re.findall(r"run: (.+|\|\n(?: {10}.*\n)+)", WORKFLOW):
            self.assertNotIn("${{", script)

    def test_a_token_goes_only_where_it_is_used(self):
        self.assertEqual([re.search(r'install_prebuilt.py|engine.py" \w+', s)[0] for s in steps("engine") if "inputs.token" in s],
                         ["install_prebuilt.py", 'engine.py" fetch'])
        self.assertEqual([('compiled_outputs.py" delete' in s) for s in steps("compiled-outputs") if "inputs.token" in s], [True])


class Outputs(Runner):
    def entry(self, **env):
        return self.run_script("actions/compiled-outputs/compiled_outputs.py", "entry", **{"MODE": "save", "FAMILY": "debug", **env})

    def check(self, ok=True, **env):
        entry = self.entry()
        self.folder = self.home / entry["path"].removeprefix("~/")
        if (self.home / "cache").is_dir():
            shutil.copytree(self.home / "cache", self.folder)
        return self.run_script("actions/compiled-outputs/check.py", ok=ok, **{"ENTRY": entry["path"], "FAMILY": "debug", "PROJECT": ".", "MODULE": ":app",
                               "VARIANT": "debug", "EDIT": "low/src/Low.kt", "FULL": "auto", "MAX_MB": "10", **env})

    def keep(self):
        shutil.rmtree(self.home / "cache", ignore_errors=True)
        shutil.copytree(self.folder, self.home / "cache")

    def spoil(self):
        """Another result under a good key, with everything around it as it should be: what a checksum cannot find."""
        manifest = next(p for p in (self.home / "cache/ac").rglob("*") if p.is_file())
        _, head, body = manifest.read_text().split("\n")
        blob = head.split()[1]
        data = (self.home / "cache/cas" / blob[:2] / blob).read_bytes().replace(b"compiled", b"poisoned")
        new = hashlib.sha256(data).hexdigest()
        (self.home / "cache/cas" / new[:2]).mkdir(exist_ok=True)
        (self.home / "cache/cas" / new[:2] / new).write_bytes(data)
        manifest.write_text(f"{'1' * 64}\n{head.replace(blob, new)}\n{body.replace(blob, new)}")

    def test_only_the_default_branch_saves_and_no_pull_request_does(self):
        save, = [s for s in steps("compiled-outputs") if "actions/cache/save@" in s]
        self.assertFalse([s for s in steps("compiled-outputs") if re.search("uses: actions/cache@", s)], "that one saves by itself")
        for event, ref in itertools.product(EVENTS, REFS):
            values = {"inputs.mode": "save", "steps.check.outputs.saving": "true", "github.event_name": event, "github.ref": ref,
                      "github.event.repository.default_branch": "main"}
            self.assertEqual(evaluate(condition(save), values), default(event, ref), (event, ref))
            for change in ({"inputs.mode": "restore"}, {"inputs.mode": "delete"}, {"steps.check.outputs.saving": ""}):
                self.assertFalse(evaluate(condition(save), {**values, **change}))
        # The script asks again, so an edit of one of both is not enough.
        for event, ref in (("push", "refs/heads/main"), ("schedule", "refs/heads/main"), ("workflow_dispatch", "refs/heads/main"), ("pull_request", "refs/pull/7/merge"),
                           ("pull_request_target", "refs/heads/main"), ("workflow_run", "refs/heads/main"), ("push", "refs/heads/feature"),
                           ("push", "refs/tags/main"), ("workflow_dispatch", "refs/heads/feature")):
            got = self.check(EVENT=event, REF=ref, FULL="false")
            self.assertEqual(got["saving"], "true" if default(event, ref) else "false", (event, ref))
        self.assertEqual(self.check(SHA="c" * 40, FULL="false")["saving"], "false", "a run on main can still have the code of a pull request")

    def test_only_a_check_of_a_pull_request_restores_and_no_release_does(self):
        restore, = [s for s in steps("compiled-outputs") if "actions/cache/restore@" in s]
        self.assertIn("continue-on-error: true", restore)
        self.check(FULL="false")
        self.keep()
        for event in EVENTS:
            allowed = event in ("pull_request", "merge_group")
            values = {"inputs.mode": "restore", "github.event_name": event}
            self.assertEqual(evaluate(condition(restore), values), allowed, event)
            entry = self.entry(MODE="restore")
            folder, store = self.home / entry["path"].removeprefix("~/"), self.home / "store"
            shutil.copytree(self.home / "cache", folder)
            got = self.run_script("actions/compiled-outputs/compiled_outputs.py", "place", ENTRY=entry["path"], MATCHED="tandoor-outputs-v1-x", STORE=str(store), SHADOW="false", EVENT=event)
            self.assertEqual((got["restored"], store.exists(), folder.exists()), ("true" if allowed else "false", allowed, False), event)
            shutil.rmtree(store, ignore_errors=True)
        self.assertFalse(evaluate(condition(restore), {"inputs.mode": "delete", "github.event_name": "pull_request"}))

    def test_a_restored_entry_is_moved_into_the_store_and_a_shadow_is_not(self):
        self.check(FULL="false")
        self.keep()
        (self.home / "cache/ac/aa").mkdir(exist_ok=True)
        (self.home / "cache/ac/aa/name").write_text("no digest")
        (self.home / "cache/lock").write_text("")
        entry = self.entry(MODE="restore")
        place = dict(ENTRY=entry["path"], MATCHED="tandoor-outputs-v1-x", EVENT="pull_request")
        folder, store = self.home / entry["path"].removeprefix("~/"), self.home / ".cache/tandoor/actions"
        shutil.copytree(self.home / "cache", folder)
        self.assertEqual(self.run_script("actions/compiled-outputs/compiled_outputs.py", "place", SHADOW="true", **place)["restored"], "false")
        self.assertIn("4 files", self.said)
        self.assertFalse(store.exists())
        shutil.copytree(self.home / "cache", folder)
        self.assertEqual(self.run_script("actions/compiled-outputs/compiled_outputs.py", "place", SHADOW="false", **place)["restored"], "true")
        self.assertEqual({p.relative_to(store) for p in store.rglob("*") if p.is_file()},
                         {p.relative_to(self.home / "cache") for p in (self.home / "cache").rglob("*") if len(p.name) == 64})
        self.assertEqual(self.run_script("actions/compiled-outputs/compiled_outputs.py", "place", SHADOW="false", **{**place, "MATCHED": ""})["restored"], "false")

    def test_the_name_has_the_program_the_jdk_and_the_family(self):
        first = self.entry()["prefix"]
        self.assertRegex(first, r"^tandoor-outputs-v1-debug-\w+-\w+-[0-9a-f]{16}-[0-9a-f]{16}-$")
        names = {first, self.entry(FAMILY="release")["prefix"]}
        for file in (self.bin / "tandoor", self.home / "jdk/release", self.home / "jdk/lib/modules"):
            with file.open("a") as f:
                f.write("\n# another\n")
            names.add(self.entry()["prefix"])
        self.assertEqual(len(names), 5)
        self.assertEqual(self.entry()["key"], self.entry()["prefix"] + f"{self.sha}-5-1")
        for bad in (dict(FAMILY="a-b"), dict(FAMILY=""), dict(MODE="other"), dict(KEEP="2"), dict(TANDOOR="nothing"), dict(JAVA_HOME="")):
            self.entry_fails(**bad)

    def test_only_a_pending_prebuilt_can_supply_its_pin_for_restore(self):
        first = self.entry()
        program = self.home / "temp/tandoor-engine" / COMMIT / "tandoor"
        program.parent.mkdir(parents=True)
        started = program.parents[1] / "started.json"
        digest = hashlib.sha256((self.bin / "tandoor").read_bytes()).hexdigest()
        pin = {"from": "prebuilt", "commit": COMMIT, "sha256": digest, "path": str(program)}
        started.write_text(json.dumps(pin))
        restore = dict(MODE="restore", EVENT="pull_request", TANDOOR=str(program))
        entry = self.entry(**restore)
        self.assertEqual(entry, {**first, "pending": digest})
        self.entry_fails(TANDOOR=str(program))
        self.entry_fails(**{**restore, "TANDOOR": str(program.with_name("other"))})
        for change in ({"from": "source"}, {"sha256": digest[:16]}, {"commit": "0" * 40}):
            started.write_text(json.dumps({**pin, **change}))
            self.entry_fails(**restore)

    def test_pending_restores_wait_for_success_and_require_the_entire_pinned_digest(self):
        self.check(FULL="false")
        self.keep()
        program = self.home / "temp/tandoor-engine" / COMMIT / "tandoor"
        program.parent.mkdir(parents=True)
        started = program.parents[1] / "started.json"
        state = program.with_name("state")
        digest = hashlib.sha256((self.bin / "tandoor").read_bytes()).hexdigest()
        pin = {"from": "prebuilt", "commit": COMMIT, "sha256": digest, "path": str(program)}
        started.write_text(json.dumps(pin))
        entry = self.entry(MODE="restore", EVENT="merge_group", TANDOOR=str(program))
        store = self.home / "store"
        place = dict(ENTRY=entry["path"], MATCHED=entry["key"], SHADOW="false", EVENT="merge_group",
                     STORE=str(store), TANDOOR=str(program), PENDING=entry["pending"])
        script = "actions/compiled-outputs/compiled_outputs.py"
        shutil.copytree(self.home / "cache", self.folder)
        shutil.copy(self.bin / "tandoor", program)
        for status in ("", "failed"):
            state.write_text(status)
            self.run_script(script, "place", ok=False, **place)
            self.assertFalse(store.exists())
        state.write_text("installed")
        wrong = digest[:16] + ("f" if digest[16] == "0" else "0") + digest[17:]
        started.write_text(json.dumps({**pin, "sha256": wrong}))
        self.run_script(script, "place", ok=False, **{**place, "PENDING": wrong})
        self.assertFalse(store.exists())
        started.write_text(json.dumps(pin))
        self.assertEqual(self.run_script(script, "place", **place)["restored"], "true")
        self.assertEqual(state.read_text(), "installed")
        self.assertEqual(json.loads(started.read_text()), pin)

    def entry_fails(self, **env):
        self.run_script("actions/compiled-outputs/compiled_outputs.py", "entry", ok=False, **{"MODE": "save", "FAMILY": "debug", **env})

    def test_a_push_builds_once_and_other_runs_also_from_the_outputs(self):
        self.check(ALSO="prepare-axiom --variant debug\n\n")
        self.assertIn("| Clean | 0 | 0 of 2 |", self.said)
        self.assertNotIn("edit", self.said)
        self.keep()
        got = self.check(EVENT="schedule")
        self.assertIn("2 of 2 results were saved before", self.said)
        self.assertIn("| From the entry before | 0 | 2 of 2 |", self.said)
        self.assertIn("| An edit in :low, clean | 0 | 0 of 2 |", self.said)
        self.assertIn("| The same edit, from those outputs | 0 | 1 of 2 |", self.said)
        self.assertEqual(got["saving"], "true")
        self.assertTrue(Path(got["apk"]).is_file())
        self.assertEqual(self.git("status", "--porcelain"), "", "the project itself is left alone")
        shutil.rmtree(self.home / "cache")
        self.check(EVENT="workflow_dispatch")
        self.assertIn("| From the outputs of the clean build | 0 | 2 of 2 |", self.said)

    def test_a_difference_is_named_and_nothing_is_saved(self):
        self.check()
        self.keep()
        self.spoil()
        for event in ("push", "schedule"):
            got = self.check(ok=False, EVENT=event)
            self.assertNotIn("saving", got)
            self.assertIn("saved outputs differ from those of a clean build: 1 kotlin", self.said)
            self.assertIn("kotlin A.class: 21 bytes here, 21 saved, 1 lines only here and 1 only saved", self.said)
            self.assertIn("::error::", self.said)

    def test_an_apk_that_differs_is_found_too(self):
        # A result that this build has under another key, so that only the APK shows the difference.
        self.check(ok=False, FULL="true", PREPARE='if [ -d "$TMPDIR/../store" ]; then echo "// restored" >> app/src/App.kt; fi; [ ! -e "$RUNNER_TEMP/seen" ] || echo x >> app/src/App.kt; touch "$RUNNER_TEMP/seen"')
        self.assertIn("nothing changed: the APK that was built from saved outputs is not the one of a clean build", self.said)

    def test_what_proves_nothing_fails(self):
        for env, why in ((dict(EDIT="low/src/None.kt"), "edit names"), (dict(EDIT=""), "edit names"), (dict(EDIT="low/tandoor.xdl"), "edit names"),
                         (dict(FAKE_FAIL="1"), "no such name"), (dict(MAX_MB="0.0001"), "more than max-mb"), (dict(FULL="maybe"), "full is")):
            with self.subTest(env=env):
                self.assertNotIn("saving", self.check(ok=False, **env))
                self.assertIn(why, self.said)

    def test_files_that_are_not_tracked_come_from_prepare(self):
        (self.project / "app/services.json").write_text("{}")
        self.check(PREPARE='cp "$TANDOOR_SOURCE/app/services.json" app/ && test -z "${GH_TOKEN:-}"', GH_TOKEN="secret")
        self.assertNotIn("saving", self.check(ok=False, PREPARE="false\ntrue"))

    def test_only_the_log_that_varies_between_clean_builds_may_differ(self):
        sys.path.insert(0, str(ACTIONS / "compiled-outputs"))
        try:
            import check
        finally:
            sys.path.pop(0)

        def differs(kind, **saved):
            def facts(files):
                return check.facts((kind, "blob", [[f"r8/{n}.txt", len(t), t] for n, t in files.items()], []))
            return facts(dict(resources="a", mapping="b")) != facts(saved)
        self.assertFalse(differs("shrink", resources="other", mapping="b"))
        self.assertTrue(differs("shrink", resources="a", mapping="c"))
        self.assertTrue(differs("shrink", mapping="b"), "it must still be there")
        self.assertTrue(differs("kotlin", resources="other", mapping="b"))
        self.assertEqual(list(check.describe({"a": b"x\ny\n"}, {"a": b"y\nx\n"})), ["a: 4 bytes here, 4 saved, the same lines in another order"])
        self.assertEqual(list(check.describe({"a": b""}, {"b": b""})), ["a: only in this build", "b: only in the saved outputs"])


class Deleting(Runner):
    CACHES = [dict(id=i, key=f"tandoor-outputs-v{v}-{family}-Linux-x86_64-{'e' * 16}-{i}", created_at=f"2026-12-{day:02}T00:00:00Z", size_in_bytes=10**6)
              for i, (v, family, day) in enumerate([(1, "debug", 3), (1, "debug", 1), (1, "release", 1), (0, "debug", 4), (1, "debug", 2)], 1)]

    def delete(self, keep, ok=True, failing="none", **env):
        listed = "".join(json.dumps(c) + "\n" for c in [*self.CACHES, dict(self.CACHES[0], id=9, key="another-cache")])
        (self.home / "listed").write_text(listed)
        (self.home / "calls").write_text("")
        self.program("gh", f'#!/bin/bash\necho "$*" >> "{self.home}/calls"\ncase "$*" in *--paginate*) cat "{self.home}/listed";; */{failing}) exit 1;; esac\n')
        self.run_script("actions/compiled-outputs/compiled_outputs.py", "delete", ok=ok, KEEP=keep, **env)
        calls = (self.home / "calls").read_text().splitlines()
        return calls, sorted(int(c.rsplit("/", 1)[1]) for c in calls if "--method DELETE" in c)

    def test_a_mismatch_deletes_every_entry(self):
        """The job after the check, as the template has it: which results start it, and what it then does."""
        tidy = text("compiled-outputs/example.yml").split("\n  tidy:\n", 1)[1]
        when, keep = re.search(r"if: (.+)", tidy)[1], re.search(r"keep: \"\$\{\{ (.+) \}\}\"", tidy)[1]
        self.assertIn("needs: outputs\n", tidy)
        for result, wanted in (("failure", [1, 2, 3, 4, 5]), ("cancelled", [1, 2, 3, 4, 5]), ("success", [2, 5])):
            values = {"needs.outputs.result": result, "github.ref_name": "main", "github.event.repository.default_branch": "main"}
            self.assertTrue(evaluate(when, values))
            self.assertEqual(self.delete(evaluate(keep, values))[1], wanted, result)
        for ref in ("feature", "7/merge"):
            self.assertFalse(evaluate(when, {**values, "github.ref_name": ref}))
        self.assertFalse(evaluate(when, {**values, "needs.outputs.result": "skipped"}))

    def test_only_entries_of_the_default_branch_and_only_from_there(self):
        calls, _ = self.delete("0")
        self.assertIn("ref=refs/heads/main", calls[0])
        for event, ref in (("pull_request", "refs/pull/7/merge"), ("workflow_run", "refs/heads/main"), ("push", "refs/heads/feature")):
            self.assertEqual(self.delete("0", EVENT=event, REF=ref), ([], []))
        for keep in ("", "all", "-1"):
            self.assertEqual(self.delete(keep, ok=False)[0], [])

    def test_an_entry_that_nobody_trusts_must_not_stay_unnoticed(self):
        self.assertEqual(self.delete("0", ok=False, failing="3")[1], [1, 2, 3, 4, 5])
        self.delete("2", failing="2")

    def test_the_job_that_runs_code_of_the_project_cannot_delete(self):
        example = text("compiled-outputs/example.yml")
        self.assertEqual(example.count(": write"), 1)
        self.assertIn("permissions: { actions: write }", example.split("\n  tidy:\n", 1)[1])
        self.assertNotIn("secrets.", example)
        for event in ("pull_request_target", "workflow_run", "issue_comment"):
            self.assertNotIn(event, example)


class Engine(Runner):
    LINUX = "import platform; platform.system = lambda: 'Linux'; platform.machine = lambda: {!r}; import runpy, sys; sys.argv = ['engine.py', 'pin']; runpy.run_path({!r}, run_name='__main__')"

    def pin(self, ok=True, machine="x86_64", **env):
        out = self.home / "output"
        out.write_text("")
        r = subprocess.run([sys.executable, "-I", "-B", "-c", self.LINUX.format(machine, str(ACTIONS / "engine/engine.py"))], capture_output=True, text=True,
                           env={**self.base, "GITHUB_OUTPUT": str(out), "GITHUB_WORKSPACE": str(self.project), "SOURCE": "false", **env})
        self.said = r.stdout + r.stderr
        self.assertEqual(r.returncode == 0, ok, self.said)
        return dict(line.split("=", 1) for line in out.read_text().splitlines())

    def test_a_pin_is_exact(self):
        self.assertEqual(self.pin(COMMIT=COMMIT, SHA256=DIGEST)["from"], "prebuilt")
        (self.project / "tandoor.pin").write_text(f"{COMMIT}:{DIGEST}\n")
        got = self.pin(PIN_FILE="tandoor.pin")
        self.assertEqual((got["commit"], got["sha256"], got["from"]), (COMMIT, DIGEST, "prebuilt"))
        for bad in (dict(COMMIT="main", SHA256=DIGEST), dict(COMMIT=COMMIT[:12], SHA256=DIGEST), dict(COMMIT=COMMIT, SHA256="1"), dict(),
                    dict(COMMIT=COMMIT, SHA256=DIGEST, SOURCE="yes"), dict(COMMIT=COMMIT, PIN_FILE="tandoor.pin")):
            self.pin(ok=False, **bad)

    def test_it_compiles_only_if_that_is_allowed(self):
        self.pin(ok=False, COMMIT=COMMIT)
        self.assertIn("source: true", self.said)
        self.pin(ok=False, COMMIT=COMMIT, SHA256=DIGEST, machine="aarch64")
        self.assertEqual(self.pin(COMMIT=COMMIT, SOURCE="true")["from"], "source")
        self.assertEqual(self.pin(COMMIT=COMMIT, SHA256=DIGEST, SOURCE="true", machine="aarch64")["from"], "source")
        self.assertEqual(self.pin(COMMIT=COMMIT, SHA256=DIGEST, SOURCE="true")["from"], "prebuilt", "a published binary comes first")
        # Nothing takes the place of a published binary that fails its checks: the steps that compile do not look at that one's result.
        installs = [s for s in steps("engine") if "install_prebuilt.py" in s]
        self.assertEqual([condition(s) for s in installs], ["steps.pin.outputs.from == 'prebuilt' && inputs.step == ''"])
        self.assertNotIn("continue-on-error", installs[0])
        for step in steps("engine"):
            if "actions/cache" in step or '" compile' in step:
                self.assertFalse(evaluate(condition(step), {"steps.pin.outputs.from": "prebuilt", "inputs.step": "", "steps.saved.outputs.cache-hit": "", "github.ref": "refs/heads/main",
                                          "github.event_name": "push", "github.event.repository.default_branch": "main"}))

    def test_strangers_cannot_save_a_program_for_the_default_branch(self):
        save, = [s for s in steps("engine") if "actions/cache/save@" in s]
        for event, ref in itertools.product([e for e in EVENTS if e != "schedule"], REFS):
            values = {"steps.pin.outputs.from": "source", "inputs.step": "", "steps.saved.outputs.cache-hit": "", "github.ref": ref, "github.event_name": event,
                      "github.event.repository.default_branch": "main"}
            self.assertEqual(evaluate(condition(save), values), ref != "refs/heads/main" or event in ("push", "workflow_dispatch"), (event, ref))

    def test_start_and_finish_do_together_what_one_step_does(self):
        def runs(step, source, sdk=True):
            values = {"inputs.step": step, "inputs.sdk-packages": "a" if sdk and step != "finish" else "", "steps.pin.outputs.from": source,
                      "steps.pin.outputs.arriving": "folder" if sdk else "", "steps.saved.outputs.cache-hit": "", "github.ref": "refs/heads/x",
                      "github.event_name": "push", "github.event.repository.default_branch": "main"}
            return [m[1] if (m := re.search(r'(?:engine|sdk_packages|install_prebuilt)\.py" (?:--)?([\w$"]+)', s)) else re.search(r"cache/\w+", s)[0]
                    for s in steps("engine") if evaluate(condition(s), values)]
        self.assertEqual(runs("", "prebuilt"), ["start", "pin", '"$COMMIT"', "ready", "packages"])
        self.assertEqual(runs("start", "prebuilt"), ["start", "pin", "fetch"])
        self.assertEqual(runs("finish", "prebuilt"), ["pin", "fetched", "ready", "packages"])
        self.assertEqual(runs("start", "source") + runs("finish", "source")[1:], runs("", "source"))
        self.assertEqual(runs("finish", "prebuilt", sdk=False), ["pin", "fetched", "ready"])

    def test_finish_takes_what_start_began(self):
        began = self.pin(COMMIT=COMMIT, SHA256=DIGEST, STEP="start", ARRIVING="/sdk")
        self.pin(ok=False, COMMIT=COMMIT, SHA256=DIGEST, STEP="finish")
        self.assertEqual(self.pin(STEP="finish"), began)
        self.pin(ok=False, STEP="finish")
        self.pin(ok=False, COMMIT=COMMIT, SHA256=DIGEST, STEP="end")

    def test_a_program_that_fails_its_checks_beside_other_steps_is_an_error(self):
        root = self.home / "tandoor"
        (root / "actions/engine").mkdir(parents=True)
        (root / "engine").mkdir()
        shutil.copy(ACTIONS / "engine/engine.py", root / "actions/engine")
        program = self.home / "made/tandoor"
        program.parent.mkdir()
        for status, code in (("0", "open(sys.argv[-1], 'w').write(sys.argv[1])"), ("1", "sys.exit('mismatch')"), ("1", "import os, signal; os.kill(os.getppid(), signal.SIGKILL)")):
            with self.subTest(code):
                program.write_text("from an earlier step")
                (root / "engine/install_prebuilt.py").write_text("import sys\n" + code + "\n")
                env = {**self.base, "PROGRAM": str(program), "COMMIT": COMMIT, "SHA256": DIGEST}
                r = [subprocess.run([sys.executable, root / "actions/engine/engine.py", name], env=env, capture_output=True, text=True, timeout=30) for name in ("fetch", "fetched")]
                self.assertEqual([str(x.returncode) for x in r], ["0", status], r[1].stderr)
                self.assertEqual(program.exists(), status == "0")
                if status == "0":
                    self.assertEqual(program.read_text(), COMMIT)

    def test_only_an_engine_that_knows_of_late_packages_gets_the_ndk_later(self):
        folder = self.home / "sdk/packages"
        folder.mkdir(parents=True)
        folder.with_name("packages.log").write_text("the log\n")
        (folder / "platforms;android-1").write_text("installed")
        (folder / "ndk;1").write_text("no space")
        old, new = self.home / "old", self.home / "new"
        old.write_text("an engine")
        new.write_text("an engine with TANDOOR_SDK_ARRIVING")

        def packages(program, later, ok):
            (self.home / "env").write_text("")
            self.run_script("actions/engine/engine.py", "packages", ok=ok, PROGRAM=str(program), NDK_LATER=later, TANDOOR_SDK_ARRIVING=str(folder), GITHUB_ENV=str(self.home / "env"))
            return (self.home / "env").read_text()
        self.assertEqual(packages(new, "true", True), f"TANDOOR_SDK_ARRIVING={folder}\n")
        self.assertIn("the log", self.said)
        for program, later in ((old, "true"), (new, "false"), (new, "yes")):
            self.assertEqual(packages(program, later, False), "")
        (folder / "ndk;1").write_text("installed")
        for program, later in ((old, "true"), (new, "false")):
            self.assertEqual(packages(program, later, True), "")

    def test_the_program_must_start(self):
        self.run_script("actions/engine/engine.py", "ready", PROGRAM=str(self.bin / "tandoor"))
        self.assertEqual((self.home / "path").read_text().strip(), str(self.bin))
        self.program("old", "#!/bin/bash\necho GLIBC_2.39 not found; exit 1\n")
        self.run_script("actions/engine/engine.py", "ready", ok=False, PROGRAM=str(self.bin / "old"))


JAVA = next((Path(p).resolve().parents[1] for p in (os.path.join(os.environ.get("JAVA_HOME", ""), "bin/jarsigner"), shutil.which("jarsigner") or "") if p and os.path.isfile(p)), None)


@unittest.skipUnless(JAVA and shutil.which("zip"), "needs a JDK and zip")
class Release(Runner):
    SIGNING = json.dumps(dict(storeFile="KEY_FILE", storePassword="KEY_STORE_PASSWORD", keyAlias="KEY_ALIAS", keyPassword="KEY_PASSWORD"))

    def setUp(self):
        super().setUp()
        self.base["JAVA_HOME"] = str(JAVA)

    def build(self, ok=True, **env):
        shutil.rmtree(self.project / ".tandoor", ignore_errors=True)
        return self.run_script("engine/release_app.py", "build", ok=ok, **{"PROJECT": ".", "MODULE": ":app", "VARIANT": "release", **env})

    def receive(self, built, ok=True, change=lambda folder: None, **env):
        self.run_script("engine/release_app.py", "expect", ARTIFACT_ID="12")
        folder = self.home / "temp/tandoor-release"
        shutil.copytree(built["folder"], folder)
        change(folder)
        return self.run_script("engine/release_app.py", "receive", ok=ok, **{"SHA256": built["sha256"], "MAPPING_SHA256": built["mapping-sha256"], **env})

    def sign(self, bundle, name="upload"):
        store, out = self.home / f"{name}.p12", self.home / f"{name}.aab"
        subprocess.run([JAVA / "bin/keytool", "-genkeypair", "-keystore", store, "-storetype", "PKCS12", "-storepass", "secret", "-alias", "a", "-keyalg", "RSA",
                        "-dname", f"CN={name}"], check=True, stderr=subprocess.DEVNULL)
        subprocess.run([JAVA / "bin/jarsigner", "-keystore", store, "-storepass", "secret", "-signedjar", out, bundle, "a"], check=True, stdout=subprocess.DEVNULL)
        der = subprocess.check_output([JAVA / "bin/keytool", "-exportcert", "-keystore", store, "-storepass", "secret", "-alias", "a"], stderr=subprocess.DEVNULL)
        return out, hashlib.sha256(der).hexdigest().upper()

    def test_a_release_uses_nothing_that_was_restored(self):
        clean = self.build()
        # A store as a check of a pull request has it, and with a result that nobody compiled from these sources.
        store = self.home / "store"
        subprocess.run([self.bin / "tandoor", "build"], cwd=self.project, check=True, stdout=subprocess.DEVNULL,
                       env={**self.base, "TANDOOR_STORE": str(store), "TANDOOR_CACHE": "on", "FAKE_NOISE": "poisoned"})
        self.assertTrue(any((store / "actions/ac").rglob("*")))
        got = self.build(TANDOOR_STORE=str(store), TANDOOR_CACHE="on", TANDOOR_REMOTE_CACHE_URL="https://example.com")
        self.assertEqual(got["sha256"], clean["sha256"])
        self.assertIn("none was restored", self.said)
        # And a folder with outputs of an earlier build is refused.
        self.run_script("engine/release_app.py", "build", ok=False, PROJECT=".", MODULE=":app", VARIANT="release")
        self.assertIn("fresh checkout", self.said)

    def test_the_workflow_keeps_caches_and_keys_apart(self):
        inputs, jobs = WORKFLOW.split("\njobs:\n", 1)
        rules, rest = jobs.split("\n  build:\n", 1)
        build, sign = rest.split("\n  sign:\n", 1)
        self.assertNotRegex(jobs, r"actions/cache|compiled-outputs|saved-apk|cache:|source:")
        self.assertNotRegex(WORKFLOW, r": write|secrets: inherit")
        self.assertEqual(re.findall(r"secrets\.(\w+)", build), ["BUILD_SECRET"])
        self.assertNotIn("environment:", build)
        self.assertIn("environment: ${{ inputs.environment }}", sign)
        for job in (build, sign):
            self.assertIn("needs: rules\n", job)
        self.assertNotRegex(sign, r"path: app|actions/engine|release_app\.py build")
        # The key is in one step, and no action of anybody gets it.
        with_secrets = [s for s in re.split(r"\n      - ", sign) if "secrets." in s]
        self.assertEqual(len(with_secrets), 1)
        self.assertNotIn("uses:", with_secrets[0])
        self.assertEqual(inputs.count("UPLOAD_"), 4)

    def test_the_workflow_refuses_a_call_that_is_not_safe(self):
        script = textwrap.dedent(re.search(r"  rules:\n.*?run: \|\n((?: {10}[^\n]*\n)+)", WORKFLOW, re.S)[1])
        for event, mode, commit, ok in (("push", "build", COMMIT, True), ("workflow_dispatch", "sign", COMMIT, True), ("push", "check", COMMIT, False),
                                        ("push", "build", "main", False), ("pull_request_target", "build", COMMIT, False), ("workflow_run", "sign", COMMIT, False)):
            r = subprocess.run(["bash", "-e", "-c", script], env=dict(PATH=os.environ["PATH"], MODE=mode, COMMIT=commit, GITHUB_EVENT_NAME=event), capture_output=True)
            self.assertEqual(r.returncode == 0, ok, (event, mode, commit))

    def test_the_builder_refuses_the_upload_key(self):
        self.build(ok=False, FAKE_SIGNING=self.SIGNING, KEY_STORE_PASSWORD="secret")
        self.assertIn("this job has KEY_STORE_PASSWORD", self.said)
        self.assertNotIn("secret", self.said)

    def test_a_model_that_wants_a_key_gets_one_that_is_thrown_away(self):
        plain = self.build()
        got = self.build(FAKE_SIGNING=self.SIGNING)
        with ZipFile(got["bundle"]) as a, ZipFile(plain["bundle"]) as b:
            self.assertEqual({n: a.read(n) for n in a.namelist()}, {n: b.read(n) for n in b.namelist()})
        self.assertEqual({p.name for p in Path(got["folder"]).iterdir()}, {"unsigned.aab", "mapping.txt"})
        self.assertFalse(list((self.home / "temp").rglob("*.p12")))
        # An engine that can leave the signature out is asked to.
        self.build(FAKE_SIGNING=self.SIGNING, FAKE_HELP="[--unsigned]")
        self.assertIn("--unsigned", (self.project / "asked").read_text())

    def test_the_signer_takes_only_what_the_builder_made(self):
        built = self.build()
        got = self.receive(built)
        self.assertEqual(Path(got["bundle"]).read_bytes(), Path(built["bundle"]).read_bytes())
        self.receive(built, ok=False, SHA256=DIGEST)
        self.receive(built, ok=False, SHA256="")
        self.receive(built, ok=False, change=lambda f: (f / "more").write_text("x"))
        self.receive(built, ok=False, change=lambda f: (f / "mapping.txt").write_text("x"))
        self.receive(built, ok=False, MAPPING_SHA256="")
        self.run_script("engine/release_app.py", "expect", ok=False, ARTIFACT_ID="")

    def test_signing_changes_nothing_else_and_only_one_certificate_counts(self):
        bundle = self.build()["bundle"]
        signed, certificate = self.sign(bundle)
        other, _ = self.sign(bundle, "other")
        check = dict(BUNDLE=bundle, SIGNED=str(signed), CERTIFICATE=":".join(certificate[i:i + 2] for i in range(0, 64, 2)))
        self.run_script("engine/release_app.py", "check", **check)
        for change in (dict(CERTIFICATE=""), dict(CERTIFICATE=DIGEST), dict(SIGNED=str(other)), dict(SIGNED=bundle), dict(BUNDLE=str(signed))):
            with self.subTest(change=change):
                self.run_script("engine/release_app.py", "check", ok=False, **{**check, **change})
        with ZipFile(signed, "a") as z:
            z.writestr("base/dex/classes2.dex", "more")
        self.run_script("engine/release_app.py", "check", ok=False, **check)
        self.assertIn("more than the signature", self.said)


if __name__ == "__main__":
    unittest.main()
