"""The action `actions/saved-apk`: who may save, what counts as a hit, and what it says otherwise. Needs no Tandoor and no cache."""
import itertools
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

HERE = Path(__file__).resolve().parents[2] / "actions/saved-apk"
ACTION = (HERE / "action.yml").read_text(encoding="utf-8")
EVENTS = ["push", "schedule", "workflow_dispatch", "pull_request", "pull_request_target", "workflow_run", "issue_comment", "merge_group", "release",
          "repository_dispatch", "create", "check_run", "pull_request_review", "deployment", "registry_package", ""]
REFS = ["refs/heads/main", "refs/heads/feature", "refs/pull/7/merge", "refs/tags/main", "refs/heads/", ""]
KEY = "a" * 64


def allowed(event, ref, branch="main"):
    return event == "schedule" or event in ("push", "workflow_dispatch") and bool(branch) and ref == f"refs/heads/{branch}"


def steps():
    """Every step as the text of its lines. The file keeps each value on a line of its own."""
    return re.split(r"\n    - ", "\n" + ACTION.split("  steps:\n", 1)[1].rstrip())[1:]


def field(step, name):
    m = re.search(rf"^\s*{name}: (.+?)(?: #.*)?$", step, re.M)
    return m and m[1]


def evaluate(expression, values):
    """An expression of a workflow, in as far as this action uses them. An unknown name is an error, not false."""
    words = re.findall(r"'(?:[^']|'')*'|&&|\|\||[!=]=|[(),]|[\w.-]+", expression)
    assert "".join(words) == re.sub(r"\s+(?=(?:[^']*'[^']*')*[^']*$)", "", expression), expression
    # GitHub compares texts without regard to upper and lower case.
    calls = {"contains": lambda l, x: x.lower() in [y.lower() for y in l], "fromJSON": json.loads, "format": lambda t, *a: t.format(*a)}
    out = []
    for w in words:
        if w.startswith("'"):
            out.append(repr(w[1:-1].replace("''", "'")))
        elif w in ("&&", "||"):
            out.append({"&&": " and ", "||": " or "}[w])
        elif w in ("==", "!=", "(", ")", ","):
            out.append(w)
        elif w in calls:
            out.append(w)
        else:
            out.append(repr(values[w]))
    return bool(eval("".join(out), {"__builtins__": {}}, calls))  # The text is a file of this repository.


class Script:
    """A folder with a project, a tandoor that says what it is told, and the files of a runner."""

    def __init__(self, folder):
        self.home = Path(folder).resolve()
        self.project = self.home / "project"
        (self.project / "out").mkdir(parents=True)
        (self.home / "temp").mkdir()
        (self.project / "out/app.apk").write_bytes(b"the apk")
        self.git("init", "-q")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "one", "--allow-empty")
        self.sha = self.git("rev-parse", "HEAD")
        self.tandoor = self.home / "tandoor"
        self.tandoor.write_text(f'#!/bin/bash\necho "$@" > "{self.home}/asked"\ncat "{self.home}/said.json"\n! grep -q \'"ok": false\' "{self.home}/said.json"\n')
        self.tandoor.chmod(0o755)
        self.says()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.project, text=True).strip()

    def says(self, key=KEY, parts=(("JDK", "1"), (":app settings", "1")), **more):
        said = dict(ok=key is not None, key=key, module=":app", variant="release", artifact="apk", signed="debug", unknown=[], ignored=[],
                    parts=[dict(name=n, hash=h) for n, h in parts])
        (self.home / "said.json").write_text(json.dumps({**said, **more}))

    def run(self, mode, ok=True, **env):
        out = self.home / "output"
        out.write_text("")
        env = dict(dict(PATH=os.environ["PATH"], HOME=str(self.home), RUNNER_TEMP=str(self.home / "temp"), GITHUB_OUTPUT=str(out), TANDOOR=str(self.tandoor), FILE="out/app.apk",
                        MODULE=":app", VARIANT="release", EVENT="push", REF="refs/heads/main", SHA=self.sha, DEFAULT_BRANCH="main"), **env)
        r = subprocess.run([sys.executable, "-I", "-B", str(HERE / "saved_apk.py"), mode], cwd=self.project, env=env, capture_output=True, text=True)
        assert (r.returncode == 0) == ok, (r.returncode, r.stdout, r.stderr)
        self.said = r.stdout + r.stderr
        return dict(line.split("=", 1) for line in out.read_text().splitlines())

    def check(self, restored, **env):
        return self.run("check", ENTRY=restored.get("path", ""), PARTS=restored.get("parts-path", ""), KEY=restored["key"], REASON=restored["reason"], SAID=restored.get("said", ""), **env)

    def folder(self, output, name="path"):
        return Path(output[name].replace("~", str(self.home), 1))


class SavedApk(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.s = Script(temp.name)

    def round(self, **says):
        """Save, and then what a later job on another machine finds, with everything that a cache would have brought."""
        saved = self.s.run("save", KEY=KEY)
        self.assertEqual(saved["ready"], "true", saved)
        kept = {n: {f.name: f.read_bytes() for f in self.s.folder(saved, n).iterdir()} for n in ("path", "parts-path")}
        self.s.says(**says)
        restored = self.s.run("restore")
        self.assertEqual({n: restored.get(n) for n in ("parts-prefix", "parts-path")}, {n: saved[n] for n in ("parts-prefix", "parts-path")})

        def bring(name):
            self.s.folder(restored, name).mkdir(parents=True)
            for f, data in kept[name].items():
                (self.s.folder(restored, name) / f).write_bytes(data)
        return saved, restored, bring

    def test_nothing_but_the_default_branch_saves(self):
        saves = [x for x in steps() if "actions/cache/save@" in x]
        self.assertEqual(len(saves), 2)
        self.assertEqual([x for x in steps() if re.search(r"uses: actions/cache@", x)], [], "that one saves by itself")
        refused = 0
        for event, ref, branch in itertools.product(EVENTS, REFS, ["main", "trunk", ""]):
            for step in saves:
                values = {"inputs.mode": "save", "steps.entry.outputs.ready": "true", "github.event_name": event, "github.ref": ref, "github.event.repository.default_branch": branch}
                self.assertEqual(evaluate(field(step, "if"), values), allowed(event, ref, branch) or (branch == "" and ref == "refs/heads/" and event in ("push", "workflow_dispatch")), (event, ref, branch))
                for change in ({"inputs.mode": "restore"}, {"steps.entry.outputs.ready": "false"}, {"steps.entry.outputs.ready": ""}):
                    self.assertFalse(evaluate(field(step, "if"), {**values, **change}))
        # The script asks again, so an edit of one of both is not enough.
        for event, ref in itertools.product(EVENTS, REFS):
            got = self.s.run("save", KEY=KEY, EVENT=event, REF=ref)
            self.assertEqual(got["ready"], "true" if allowed(event, ref) else "false", (event, ref, got))
            refused += got["ready"] == "false"
        self.assertGreater(refused, 80)
        self.assertEqual(self.s.run("save", KEY=KEY, REF="refs/heads/", DEFAULT_BRANCH="")["ready"], "false")

    def test_steps_are_pinned_and_take_no_text_of_others(self):
        uses = re.findall(r"uses: (\S+)", ACTION)
        self.assertEqual(len(uses), 4)
        for u in uses:
            self.assertRegex(u, r"^actions/cache/(restore|save)@[0-9a-f]{40}$")
        for step in steps():
            if "run:" in step:
                self.assertNotIn("${{", step.split("run:", 1)[1], "an expression in a script runs whatever is in it")
                self.assertIn("python3 -I ", step)

    def test_restore_skips_the_cache_without_a_key(self):
        for step in (x for x in steps() if "actions/cache/restore@" in x):
            values = {"inputs.mode": "restore", "steps.entry.outputs.key": KEY, "steps.apk.outputs.cache-hit": ""}
            self.assertTrue(evaluate(field(step, "if"), values))
            self.assertFalse(evaluate(field(step, "if"), {**values, "steps.entry.outputs.key": ""}))
            self.assertFalse(evaluate(field(step, "if"), {**values, "inputs.mode": "save"}))
            self.assertIn("continue-on-error: true", step)

    def test_a_hit(self):
        saved, restored, bring = self.round()
        self.assertEqual(restored["cache-key"], saved["cache-key"])
        bring("path")
        got = self.s.check(restored)
        self.assertEqual((got["hit"], got["sha256"], got["built-from"], got["reason"]), ("true", saved["sha256"], self.s.sha, ""))
        self.assertEqual(Path(got["file"]).read_bytes(), b"the apk")

    def test_a_damaged_entry_is_a_miss(self):
        for name, damage in {
            "other bytes": lambda d: (d / "file").write_bytes(b"the apK"),
            "cut off": lambda d: (d / "file").write_bytes(b"the"),
            "no file": lambda d: (d / "file").unlink(),
            "a link": lambda d: ((d / "file").rename(d / "x"), (d / "file").symlink_to("x")),
            "no list": lambda d: (d / "entry.json").unlink(),
            "not a list": lambda d: (d / "entry.json").write_text("[]"),
            "another key": lambda d: (d / "entry.json").write_text((d / "entry.json").read_text().replace(KEY, "b" * 64)),
        }.items():
            with self.subTest(name):
                self.s.says()
                _, restored, bring = self.round()
                bring("path")
                damage(self.s.folder(restored))
                got = self.s.check(restored)
                self.assertEqual((got["hit"], got["file"]), ("false", ""))
                self.assertIn("damaged", got["reason"])
                self.assertFalse(self.s.folder(restored).exists())

    def test_a_miss_says_what_changed(self):
        saved, restored, bring = self.round(key="b" * 64, parts=(("JDK", "2"), (":app settings", "1"), (":new src/main/kotlin", "1")))
        self.assertNotEqual(restored["cache-key"], saved["cache-key"])
        self.assertTrue(saved["parts-key"].startswith(restored["parts-prefix"]))
        got = self.s.check(restored)
        self.assertIn("nothing has been saved yet", got["reason"])
        bring("parts-path")
        got = self.s.check(restored)
        self.assertEqual(got["hit"], "false")
        self.assertEqual(got["reason"], f"since the newest saved one of commit {self.s.sha[:12]} these have changed: :new src/main/kotlin, JDK")
        self.s.says()
        _, restored, bring = self.round()
        bring("parts-path")
        self.assertIn("gone from the cache", self.s.check(restored)["reason"])

    def test_no_key_and_own_signatures_always_build(self):
        for says, why in ((dict(key=None, unknown=[":app: BuildConfig.X comes from git\n::error::x"]), "cannot tell"), (dict(signed="own"), "key of its own")):
            self.s.says(**says)
            restored = self.s.run("restore")
            self.assertEqual(restored["key"], "")
            got = self.s.check(restored)
            self.assertEqual(got["hit"], "false")
            self.assertIn(why, got["reason"])
            self.assertFalse(any(line.startswith("::") for line in self.s.said.splitlines()))
            got = self.s.run("save", KEY=KEY)
            self.assertEqual(got["ready"], "false")
            self.assertIn(why, got["reason"])

    def test_what_is_saved_is_what_the_restore_step_asked_for(self):
        self.assertIn("changed since", self.s.run("save", KEY="b" * 64)["reason"])
        self.assertIn("no key", self.s.run("save", KEY="")["reason"])
        self.assertIn("not a checkout of the commit", self.s.run("save", KEY=KEY, SHA="c" * 40)["reason"])
        self.s.run("save", ok=False, KEY=KEY, COMMIT="HEAD^")
        self.s.run("save", ok=False, KEY=KEY, FILE="out/none.apk")
        self.s.run("restore", ok=False, KEY=KEY)
        self.s.run("check", ok=False, MODE="check")
        self.s.run("restore", ok=False, IGNORE_COMMIT="yes")

    def test_names_of_entries(self):
        def key(**env):
            return self.s.run("restore", **env)["cache-key"]
        first = key()
        self.assertEqual(first, key())
        self.assertNotEqual(first, key(FILE="out/app-x86_64.apk"))
        self.s.says(ignored=["the commit"])
        self.assertNotEqual(first, key(IGNORE_COMMIT="true", COMMIT="HEAD^"))
        self.assertEqual((self.s.home / "asked").read_text().split(), ["key", "--json", "--module", ":app", "--variant", "release", "--commit", "HEAD^", "--ignore-commit"])


if __name__ == "__main__":
    unittest.main()
