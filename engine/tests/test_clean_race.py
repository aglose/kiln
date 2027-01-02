from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import clean_race as race

ROOT = Path(__file__).resolve().parents[2]


def sample(tool, seconds, pair=1, place=1, **more):
    return dict(tool=tool, seconds=seconds, pair=pair, place=place, used_mib=100, cpu_seconds=5, **more)


def metrics(**more):
    return dict(app="kotlinconf", case="debug", kind="offline", runner=0, engine="e", cpu="c", differences=[], **more)


class CleanRace(unittest.TestCase):
    def test_never_builds_off_a_hosted_runner(self):
        with patch.dict("os.environ", {}, clear=True):
            for command in ("prepare", "offline", "tune", "seed", "begin", "finish"):
                with self.assertRaises(race.Failed):
                    race.main([command])

    def test_order_alternates_and_the_runners_start_differently(self):
        g, t = race.TOOLS
        self.assertEqual([tool for _, tool in race.schedule(3, 0)], [g, t, t, g, g, t])
        self.assertEqual([tool for _, tool in race.schedule(3, 1)], [t, g, g, t, t, g])
        self.assertEqual([pair for pair, _ in race.schedule(3, 1)], [1, 1, 2, 2, 3, 3])

    def test_plan_lists_every_case_once_for_each_runner_and_says_no_to_others(self):
        env = dict(APPS="all", CASES="all", KIND="both", RUNNERS="2")
        with patch.dict("os.environ", env):
            jobs = race.plan()
            self.assertEqual(len(jobs), 9 * 2 * 2)
            self.assertNotIn(("kotlinconf", "stability"), {(j["app"], j["case"]) for j in jobs})
        with patch.dict("os.environ", dict(env, APPS="kotlinconf", CASES="stability")), self.assertRaises(race.Failed):
            race.plan()

    def test_both_tools_are_locked_to_clean_inputs(self):
        for app, cases in race.CASES.items():
            for case in cases:
                with patch.dict("os.environ", dict(APP=app, CASE=case, RUNNER_TEMP="/t")):
                    gradle, tandoor = (race.command(tool, True) for tool in race.TOOLS)
                    self.assertTrue({"--no-build-cache", "--max-workers=4", "--offline"} <= set(gradle))
                    self.assertTrue({"--once", "--locked", "--offline"} <= set(tandoor))
                    self.assertNotIn("--offline", race.command("gradle", False) + race.command("tandoor", False))

    def test_tandoor_does_not_see_the_downloads_of_gradle(self):
        with patch.dict("os.environ", dict(APP="homesafe", CASE="debug", JAVA_HOME="/j", ANDROID_HOME="/a", GRADLE_USER_HOME="/g", SECRET="x")):
            gradle, tandoor = (race.environment(tool) for tool in race.TOOLS)
        self.assertEqual((gradle["GRADLE_USER_HOME"], tandoor["GRADLE_USER_HOME"], tandoor["TANDOOR_CACHE"]), ("/g", str(race.NOTHING), "off"))
        self.assertNotIn("SECRET", gradle.keys() | tandoor.keys())

    def test_kotlinconf_lint_matches_the_same_nested_source_and_all_locations(self):
        with TemporaryDirectory() as folder, patch.object(race, "APP", Path(folder)):
            module = race.APP / "app/androidApp"
            gradle = module / "build/reports/lint-results-debug.xml"
            gradle.parent.mkdir(parents=True)
            sdk = race.APP / "results.xml"
            report = {"reports": [{"files": [str(sdk)]}]}
            issue = ('<issue id="UnusedResources" severity="Warning" message="unused">'
                     '<location file="src/main/res/values/strings.xml" line="2" column="5"/>'
                     '<location file="src/main/res/values-fr/strings.xml" line="3"/></issue>')
            gradle.write_text(f"<issues>{issue}{issue}</issues>")
            expected = race.lint_findings(race.KOTLINCONF, "gradle", {})
            self.assertEqual(list(expected.values()), [2])

            def findings(text):
                sdk.write_text(f"<issues>{text}</issues>")
                return race.lint_findings(race.KOTLINCONF, "tandoor", report)

            relative = issue.replace('file="src/', 'file="app/androidApp/src/')
            absolute = issue.replace('file="src/', f'file="{module}/src/')
            self.assertEqual(findings(relative + absolute), expected)
            for change in (relative.replace('column="5"', 'column="6"'), relative.replace("values-fr", "values-es"),
                           relative.replace("unused", "different"), relative.replace("Warning", "Information"), ""):
                self.assertNotEqual(findings(relative + change), expected)
            # An actual finding in a different file must stay different.
            self.assertNotEqual(findings(issue * 2), expected)
            self.assertEqual(sum(findings('<issue id="X" severity="Warning" message="unlocated"/>').values()), 1)
            sdk.write_text('<issues type="baseline"/>')
            with self.assertRaises(race.Failed):
                race.lint_findings(race.KOTLINCONF, "tandoor", report)

    def test_longest_chain_uses_edges_and_adds_graphs(self):
        rows = [[0, 0, 0, 2, [], ":a kotlin"], [0, 1, 0, 5, [], ":b dex"], [0, 2, 2, 6, [0], ":c shrink"], [9, 0, 9, 1, [], ":c apk"]]
        found = race.analyse(rows, 12)
        self.assertEqual(found["path"], [[":a kotlin", 2], [":c shrink", 6], [":c apk", 1]])
        self.assertEqual((found["graph_seconds"], found["path_seconds"], found["outside_seconds"]), (9, 9, 3))
        self.assertEqual(found["on_path"], {"R8": 6, "Kotlin": 2, "Tandoor": 1})

    def test_gradle_profile_skips_totals(self):
        tasks = race.Tasks()
        tasks.feed("<tr><td>:app</td><td>9s</td><td>(total)</td></tr><tr><td>:app:minifyReleaseWithR8</td><td>1m2.5s</td><td></td></tr>")
        self.assertEqual(tasks.rows, [[":app:minifyReleaseWithR8", 62.5]])
        self.assertEqual(tasks.sums(), {"R8": 62.5})

    def test_changes_are_of_pairs_and_no_pair_is_left_out(self):
        rows = [sample("gradle", 100), sample("tandoor", 50, place=2), sample("tandoor", 220, pair=2, place=3), sample("gradle", 200, pair=2, place=4)]
        text = "\n".join(race.summary([metrics(samples=rows)]) + race.details([metrics(samples=rows)]))
        self.assertIn("|kotlinconf|debug|2|150.0 (100–200)|135.0 (50–220)|-20.0%|-50.0 to +10.0%|100|100|", text)
        self.assertIn("|0|1|gradle|100.0|50.0|-50.0%|", text)
        self.assertIn("|0|2|tandoor|200.0|220.0|+10.0%|", text)

    def test_fresh_jobs_keep_the_two_caches_apart(self):
        parts = dict(restore=1.0, build=2.0)
        rows = [sample(tool, s, cache=cache, parts=parts) for cache, s in (("none", 10), ("usual", 5)) for tool in race.TOOLS]
        self.assertEqual({k[2] for k in race.group([dict(metrics(samples=rows), kind="job")])}, {"none", "usual"})

    def test_target_gap_pairs_on_the_same_runner_and_flags_different_work(self):
        first = metrics(samples=[sample("gradle", 100), sample("tandoor", 25),
                                 sample("gradle", 200, pair=2), sample("tandoor", 45, pair=2)])
        second = dict(metrics(samples=[sample("gradle", 40), sample("tandoor", 12)]), runner=1, differences=["lint"])
        text = "\n".join(race.summary([second, first]))
        # Median of paired gaps (0, -5, 2), including equality as a hit.
        self.assertIn("|25.00|+0.00|R0 2/2, R1 0/1|output differences reported|", text)
        other = dict(first, app="homesafe")
        self.assertIn("Gradle alone runs stability analysis", "\n".join(race.summary([other])))
        self.assertNotIn("Gradle alone", "\n".join(race.summary([dict(other, case="stability")])))

    def test_report_retains_missing_runner_cache_and_incomplete_pair(self):
        job = dict(metrics(samples=[sample("gradle", 12, cache="usual")]), kind="job")
        jobs = [dict(app="kotlinconf", case="debug", kind="job", runner=i) for i in range(2)]
        with TemporaryDirectory() as folder, patch.dict("os.environ", {"PLANNED_JOBS": json.dumps(jobs), "JOB_CACHES": "usual"}):
            Path(folder, "metrics.json").write_text(json.dumps(job))
            with redirect_stdout(StringIO()) as out:
                race.report(folder)
        self.assertIn("runner 1 has no results", out.getvalue())
        self.assertIn("usual, runner 0, pair 1 lacks tandoor", out.getvalue())
        self.assertIn("usual, runner 0, pair 2 lacks gradle and tandoor", out.getvalue())
        self.assertIn("No complete pairs", out.getvalue())
        self.assertNotIn("none, runner", out.getvalue())
        self.assertIn("none, runner 0", "\n".join(race.missing([job], jobs, race.CACHES)))
        with self.assertRaisesRegex(race.Failed, "duplicate"):
            race.summary([job, job])

    def test_deletes_only_caches_of_its_own_run(self):
        rows = [("1", "clean-race-homesafe-77", "2026-02", "1"), ("2", "clean-race-homesafe-76", "2026-02", "1"), ("3", "gradle-deps", "2026-02", "1"),
                ("4", "gradle-deps", "2026-01", "1"), ("5", "tandoor-store", "2026-02", "1")]
        with patch("sys.stderr"):
            self.assertEqual(race.own_caches(rows, "2026-02", "77", True, "2026-03"), ["1"])
            self.assertEqual(race.own_caches(rows, "2026-02", "77", False, "2026-03"), ["1", "3"])
            # Another race on this branch filled its caches while this one was still at work.
            later = [*rows, ("6", "gradle-home", "2026-04", "1"), ("7", "clean-race-app-78", "2026-04", "1")]
            self.assertEqual(race.own_caches(later, "2026-02", "77", False, "2026-03"), ["1", "3"])

    def test_engine_verification_stays_inside_the_timer_and_gates_the_build(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            events = []

            def install(step):
                self.assertEqual(json.loads((root / "begin.json").read_text())[:3], ["tandoor", "1", "usual"])
                events.append(step)
                if step == "fetched":
                    raise race.Failed("verification failed")

            def sdk(*args):
                self.assertEqual(json.loads((root / "begin.json").read_text())[:3], ["tandoor", "1", "usual"])
                events.append(("sdk", *args))

            with patch.dict("os.environ", APP="kotlinconf", CASE="debug", GITHUB_ENV=str(root / "env")), patch.multiple(
                race, RACE=root, HOME=root / "home", STORE=root / "store", NOTHING=root / "nothing",
                gradle_home=lambda: root / "gradle", stop_all=lambda: None, fresh=lambda tool: None,
                reset_sdk=lambda: None, settle=lambda: None, engine_install=install, sdk_install=sdk,
                install_sdk=lambda packages: self.fail("Tandoor arm should use sdk_packages.py"),
                build=lambda *args, **kwargs: self.fail("unverified build")
            ):
                race.begin("tandoor", "1", "usual")
                (root / "store/files").mkdir(parents=True)
                events.append("restore")
                with self.assertRaisesRegex(race.Failed, "verification failed"):
                    race.finish("tandoor", "1", "usual")
                race.begin("gradle", "1", "usual")
            self.assertEqual(events, [
                ("sdk", "--start", *race.SDK["kotlinconf"]),
                "fetch",
                "restore",
                ("sdk", "--finish"),
                "fetched",
            ])

    def test_tandoor_overlaps_sdk_and_ndk_while_gradle_stays_serial(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            events = []
            build_envs = []

            def fake_build(tool, offline, settings=None, extra_env=None, **options):
                events.append(("build", tool, offline))
                build_envs.append((tool, extra_env))
                return "{}", dict(seconds=1.0, used_mib=100, cpu_seconds=1.0)

            with patch.dict("os.environ", APP="homesafe", CASE="lint", GITHUB_ENV=str(root / "env"),
                            RUNNER_INDEX="0", ENGINE_COMMIT="e", GITHUB_SHA="s", GITHUB_RUN_ID="1"), patch.multiple(
                race, RACE=root, HOME=root / "home", STORE=root / "store", NOTHING=root / "nothing",
                gradle_home=lambda: root / "gradle", stop_all=lambda: None, fresh=lambda tool: None,
                reset_sdk=lambda: None, settle=lambda: None,
                engine_install=lambda step: events.append(("engine", step)),
                sdk_install=lambda *args: events.append(("sdk", *args)),
                install_sdk=lambda packages: events.append(("gradle_sdk", list(packages))),
                build=fake_build, keep=lambda tool, output: dict(result="abc"),
                check=lambda env: [], write=lambda rows, kind: None,
                environment=lambda tool: {}
            ):
                race.begin("tandoor", "1", "usual")
                (root / "store/files").mkdir(parents=True)
                events.append("restore")
                race.finish("tandoor", "1", "usual")

                race.begin("gradle", "1", "usual")
                (root / "gradle/caches/modules-2").mkdir(parents=True)
                events.append("gradle_restore")
                race.finish("gradle", "1", "usual")

            self.assertEqual(events, [
                ("sdk", "--start", *race.SDK["homesafe"], race.LINT_SDK),
                ("engine", "fetch"),
                "restore",
                ("sdk", "--finish", "--later", "ndk;"),
                ("engine", "fetched"),
                ("build", "tandoor", False),
                ("sdk", "--finish"),
                "gradle_restore",
                ("gradle_sdk", list(race.SDK["homesafe"])),
                ("build", "gradle", False),
            ])
            self.assertEqual(build_envs, [
                ("tandoor", {"TANDOOR_SDK_ARRIVING": str(root / "sdk-arriving/packages")}),
                ("gradle", None),
            ])

    def test_a_filled_store_has_the_layout_of_a_store(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            for case in ("a", "b"):
                for entry in (f"files/{case}", "files/both", f"dex/{case}", f"actions/{case}", f"seeds/{case}"):
                    (root / case / entry).mkdir(parents=True)
                    (root / case / entry / "it").write_text(entry)
                race.gather(root / case, root / "kept")
            found = {p.relative_to(root / "kept").as_posix() for p in (root / "kept").rglob("it")}
            self.assertEqual(found, {"files/a/it", "files/b/it", "files/both/it", "dex/a/it", "dex/b/it"})
            self.assertEqual(race.from_libraries("tandoor", None, root / "kept"), {"files": {"a", "b", "both"}, "dex": {"a", "b"}})

    def test_workflow_runs_two_pairs_of_each_cache_and_has_no_secrets(self):
        text = (ROOT / ".github/workflows/engine-clean-race.yml").read_text()
        arms = re.findall(r'tool: "\$\{\{ matrix\.(\w+) \}\}", pair: (\d), cache: (\w+)', text)
        self.assertEqual(arms, [(tool, str(pair), cache) for pair, tools in ((1, ("first", "second")), (2, ("second", "first")))
                                for cache in race.CACHES for tool in tools])
        self.assertNotIn("secrets.", text)
        self.assertEqual(race.PAIRS["job"], 2)


if __name__ == "__main__":
    unittest.main()
