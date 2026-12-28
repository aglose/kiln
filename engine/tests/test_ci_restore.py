import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import ci_restore


class RestoreChecks(unittest.TestCase):
    def test_compare_uses_distinct_outputs_and_rejects_stale_results(self):
        with TemporaryDirectory() as tmp:
            project = Path(tmp).resolve()
            binaries = {label: project / label for label in ("before", "after")}
            for name, path in binaries.items():
                path.write_text(name)
            roots = set()
            calls = []
            bad = None

            def build(args, cwd, env, **kwargs):
                out = Path(env["TANDOOR_OUT"])
                self.assertEqual(cwd, project)
                self.assertNotIn(out, roots)
                self.assertEqual(env["CI"], "true")
                self.assertNotIn("TANDOOR_REMOTE_CACHE_URL", env)
                roots.add(out)
                calls.append((args[0].name, env["TANDOOR_CACHE"]))
                hit = len(calls) > 3
                jar = out / "core.jar"
                jar.write_bytes(b"bad" if hit and bad == "contents" else b"good")
                if hit and bad == "path":
                    jar = args[0]
                step = ":app resources" if bad == "resources" else ":core kotlin"
                why = "restored from the action cache" if hit else "first build"
                data = dict(ok=True, jar=str(jar), steps=[dict(step=step, why=why)])
                return SimpleNamespace(returncode=0, stdout=json.dumps(data))

            with patch.object(ci_restore.subprocess, "run", build), patch("builtins.print"):
                result = ci_restore.compare(project, binaries, ["build", ":core"], 2)
                self.assertEqual(calls, [("before", "off"), ("before", "on"), ("after", "on"),
                                         ("before", "on"), ("after", "on"), ("after", "on"), ("before", "on")])
                self.assertEqual(len(result["runs"]), 7)
                for bad, reason in [("contents", "mismatch"), ("path", "outside"), ("resources", "compiler")]:
                    calls.clear()
                    with self.assertRaisesRegex(ValueError, reason):
                        ci_restore.compare(project, binaries, ["build", ":core"], 2)
            self.assertTrue(all(not root.exists() for root in roots))
