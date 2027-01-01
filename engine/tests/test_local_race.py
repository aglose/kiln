"""Exercise the local race without an SDK, JVM, or network."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from local_edits import CASES, Edits, PREVIEWS, PROJECTS, write
from local_race import TOOLS, check_marker, check_test, command, order, profile, ranking, report


class LocalRace(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()

    def fixture(self, app):
        tree = self.folder / app
        write(tree / PROJECTS[app].app / "src/main/AndroidManifest.xml", "<application></application>")
        if app in PREVIEWS:
            path, label = PREVIEWS[app]
            write(tree / path, label)
        return Edits(tree, app)

    def test_bodies_preserve_signature_and_switch_replays_both_files(self):
        for name in PROJECTS:
            e = self.fixture(name)
            for revision in range(1, 6):
                for level, file in e.files.items():
                    old = file.read_text().splitlines()
                    e.change(level + "-body", revision)
                    body = file.read_text().splitlines()
                    self.assertNotEqual(old[2], body[2])
                    self.assertEqual(old[-1], body[-1])
                    e.change(level + "-signature", revision)
                    edited = file.read_text().splitlines()
                    self.assertEqual(body[2], edited[2])
                    self.assertNotEqual(body[-1], edited[-1])
                for case in ("test", "compose", "value", "new-resource", "manifest"):
                    e.change(case, revision)
                with self.assertRaises(ValueError):
                    e.change("new-resource", revision)
                with TemporaryDirectory(dir=self.folder) as tmp:
                    switch = e.branches(Path(tmp) / "git", revision + 50)
                    for branch, n, value in (("a", revision, revision), ("b", revision + 50, revision + 150)):
                        switch(branch)
                        self.assertIn(f"local_app_{n}_body", e.files["app"].read_text())
                        self.assertIn(f"value_{value}", (e.values / "local_race.xml").read_text())
                    self.assertFalse((e.root / ".git").exists())

    def test_gradle_keeps_caches_daemon_and_incremental_compilation(self):
        p = PROJECTS["duckduckgo"]
        args = command(p, "gradle", "project", False, True)
        for flag in ("--daemon", "--parallel", "--configuration-cache", "--build-cache", "-Pkotlin.incremental=true",
                     "--offline", ":app:assemblePlayDebug"):
            self.assertIn(flag, args)
        self.assertNotIn("--once", command(p, "main", "project", False, True))
        self.assertIn("-Pkotlin.jvm.enableIncrementalCompilationOfCommonSources=true",
                      command(PROJECTS["kotlinconf"], "gradle", "6g", False, True, common_ic=True))
        for tool in TOOLS:
            self.assertIn("localrace.MessageTest", command(p, tool, "project", True, True))

    def test_pair_order_and_ranking_preserve_losses(self):
        self.assertEqual(order(0, 0), order(1, 1))
        self.assertEqual(order(0, 0), order(1, 0)[::-1])
        samples = [{tool: {case: {"seconds": 10 if tool == "gradle" else 1} for case in CASES}
                    for tool in order(i, 0)} for i in range(5)]
        for i, sample in enumerate(samples):
            sample["candidate"]["test"]["seconds"] = (11, 12, 999, 14, 10)[i]
        table = ranking(samples)
        self.assertEqual(table[0][:2], (9.5, "test"))
        self.assertEqual(table[0][3]["candidate"], [11, 12, 999, 14, 10])
        self.assertEqual(table[-1][0], -1.5)

    def test_rank_against_the_fastest_gradle_median_per_edit(self):
        from local_race import columns
        samples = [{"gradle": {"edit": {"seconds": 10}}, "gradle-ic": {"edit": {"seconds": 4}},
                    "gradle-project": {"edit": {"seconds": 8}}, "candidate": {"edit": {"seconds": 3}},
                    "main": {"edit": {"seconds": 9}}}]
        tools = columns(samples)
        self.assertEqual(order(1, 0, tools), ("candidate", "main", "gradle-ic", "gradle", "gradle-project"))
        self.assertEqual(ranking(samples)[0][0], 2)

    def test_pairs_use_one_gradle_configuration_and_include_equality(self):
        samples = [{tool: {"edit": {"seconds": seconds, "peak_mib": 10}} for tool, seconds in
                    (("gradle", 8), ("gradle-ic", ic), ("main", 2), ("candidate", candidate))}
                   for ic, candidate in ((4, 1), (4, 1.001), (12, 3))]
        with redirect_stdout(StringIO()) as out:
            report(samples, "homesafe")
        self.assertIn("different workloads", out.getvalue())
        self.assertIn("| gradle-ic | 1.000 | +0.001 | 2/3 |", out.getvalue())
        del samples[-1]["gradle-ic"]
        with self.assertRaisesRegex(ValueError, "incomplete"):
            ranking(samples)

    def test_structural_edits_accumulate_one_change_and_markers_in_all_fixtures(self):
        import local_structure as edits
        from local_race import label
        self.assertEqual(label("compose"), "compose-string")
        self.assertEqual(label("middle-body"), "middle-string")
        for app in PROJECTS:
            base = self.fixture(app)
            if app in PREVIEWS:
                write(base.preview, "package test\n@Composable\n" + edits.PREVIEW_START[app] + "\n}\n")
            structure = edits.StructuralEdits(base)
            paths = [*structure.files.values(), base.preview]
            for revision in range(1, 6):
                for case in edits.CASES:
                    before = {p: p.read_text() for p in paths}
                    structure.change(case, revision)
                    changed, = [p for p in paths if p.read_text() != before[p]]
                    source = changed.read_text()
                    self.assertIn(edits.marker(case, revision), source)
                    if "statements" in case:
                        self.assertIn(f"val trimmed{revision} = value.trim()", source)
                        self.assertIn(f"value = trimmed{revision} +", source)
                    elif "function" in case:
                        self.assertEqual(source.count("fun added"), revision)
                    else:
                        self.assertEqual(source.count(".localRaceTag("), before[changed].count(".localRaceTag(") + 1)
                    if changed != base.preview:
                        self.assertEqual('@Suppress("unused")' in source, case.endswith("-annotated"))
                    with self.assertRaises(ValueError):
                        structure.change(case, revision)
            for case in edits.CASES:
                self.assertTrue(any(edits.marker(case, 1) in p.read_text() for p in paths))

    def test_reject_stale_apk_and_filtered_test(self):
        apk = self.folder / "app.apk"
        with ZipFile(apk, "w") as z:
            z.writestr("classes2.dex", b"local_app_3_body")
            z.writestr("assets/file", b"local_app_4_body")
        check_marker(apk, "local_app_3_body", r"classes\d*\.dex")
        with self.assertRaises(ValueError):
            check_marker(apk, "local_app_4_body", r"classes\d*\.dex")
        xml = self.folder / "TEST-localrace.MessageTest.xml"
        write(xml, '<testsuite><testcase classname="localrace.MessageTest" name="revision1"/></testsuite>')
        check_test(xml.parent, 1)
        with self.assertRaises(ValueError):
            check_test(xml.parent, 2)
        write(xml, '<testsuite><testcase classname="localrace.MessageTest" name="revision1"><skipped/></testcase></testsuite>')
        with self.assertRaises(AssertionError):
            check_test(xml.parent, 1)

    def test_keeps_only_fixed_step_labels_and_times(self):
        self.assertEqual(profile([{"step": ":private kotlin", "seconds": 3, "why": "private"},
                                  {"step": ":private private", "seconds": 1}]), {"kotlin": 3, "other": 1})

    def test_app_compiler_decisions_are_distinct_from_retries(self):
        from local_race import app_profile
        for reason, mode in (("full compilation after Metro lookup check", "retry"),
                             ("full compilation for module-wide Metro lookups", "full-metro"),
                             ("incremental Kotlin for Metro body edit", "incremental-body"),
                             ("restored previous Kotlin outputs", "restored")):
            rows = [{"step": ":app kotlin", "seconds": 3, "why": "a path, " + reason},
                    {"step": ":library kotlin", "seconds": 5, "why": "a path"}]
            self.assertEqual(app_profile(rows), {"kotlin": {"mode": mode, "seconds": 3}})

    def test_focused_session_changes_only_the_app_after_undo(self):
        from unittest.mock import patch
        from local_race import Arm, APP_CASES
        arm = Arm.__new__(Arm)
        arm.edits, arm.hashes = self.fixture("duckduckgo"), {}
        files = arm.edits.files
        middle = files["middle"].read_text()

        def build(case, revision, **flags):
            arm.hashes[case] = files["app"].read_text()
            return {"seconds": 1}

        with patch.object(arm, "build", build), patch.object(arm, "stop"):
            for revision in (1, 2):
                rows = arm.session(revision, app_only=True)
                self.assertEqual(tuple(rows), APP_CASES)
                self.assertEqual(len(ranking([{t: rows for t in TOOLS}])), 3)
                self.assertEqual(arm.hashes["undo"], arm.hashes["warm"])
                self.assertNotEqual(arm.hashes["undo"], arm.hashes["app-signature"])
                self.assertIn(f"local_app_{50 + revision}_body", arm.hashes["app-signature"])
                self.assertEqual(files["middle"].read_text(), middle)

    def test_session_has_one_measurement_per_case_and_resets_only_the_app(self):
        from unittest.mock import patch
        from local_race import Arm

        fixture = self.fixture("kotlinconf")
        arm = Arm.__new__(Arm)
        arm.edits, arm.hashes, arm.temp = fixture, {}, self.folder
        calls = []

        def build(case, revision, **flags):
            files = {path: path.read_bytes() for path in fixture.root.rglob("*") if path.is_file()}
            if flags.get("same"):
                self.assertEqual(files, arm.hashes[flags["same"]])
            arm.hashes[case] = files
            calls.append(case)
            return {"seconds": 1.0}

        with patch.object(arm, "build", build), patch.object(arm, "stop") as stop:
            for revision in (1, 2):
                calls.clear()
                rows = arm.session(revision)
                self.assertEqual(tuple(rows), CASES)
                self.assertEqual([case for case in calls if case in CASES], list(CASES))
                self.assertLess(calls.index("warm"), calls.index("unchanged"))
                self.assertEqual(stop.call_count, revision)
                previous = arm.hashes["branch"]
                for case in CASES[CASES.index("middle-body"):]:
                    files = arm.hashes[case]
                    changed = [name for name in files if files[name] != previous.get(name)]
                    self.assertEqual(len(changed), 1, case)
                    previous = files

    def test_bad_parity_stops_run_and_closes_server(self):
        from unittest.mock import patch
        from local_race import Arm

        arm = Arm.__new__(Arm)
        arm.edits, arm.hashes = self.fixture("homesafe"), {}
        with patch.object(arm, "build", side_effect=ValueError("broken")), patch.object(arm, "stop") as stop:
            with self.assertRaisesRegex(ValueError, "broken"):
                arm.session(1)
            stop.assert_called_once()

    def test_kotlinconf_lock_includes_test_and_is_shared(self):
        from unittest.mock import patch
        from local_race import prepare_projects
        import os
        import shutil

        def migrate(source, tree):
            shutil.copytree(source, tree)
            for name in ("shared", "ui-components"):
                write(tree / "app" / name / "tandoor.xdl", "runtimeOnly [:libs.compose.ui.tooling]")

        def lock(tree, env, command):
            self.assertTrue((tree / "app/androidApp/src/test/kotlin/localrace/MessageTest.kt").exists())
            write(tree / "tandoor.lock", "test dependencies")

        source = self.folder / "source"
        write(source / "app/androidApp/src/main/AndroidManifest.xml", "<application></application>")
        path, label = PREVIEWS["kotlinconf"]
        write(source / path, label)
        with patch.dict(os.environ), patch("local_race.migrate", migrate), patch("local_race.run", lock), \
                patch("local_race.Path.resolve", return_value=source):
            arms = prepare_projects("kotlinconf", self.folder)
        self.assertEqual(arms["main"].lock, b"test dependencies")
        self.assertEqual(arms["candidate"].lock, arms["main"].lock)

    def test_stability_reports_use_per_arm_outputs_and_compare_every_edit(self):
        from types import SimpleNamespace
        import local_stability as stability
        module = "features/atlas"
        native = SimpleNamespace(PLUGIN="analyzer", gate=SimpleNamespace(MODULES=[module], report=str.splitlines))
        gradle = self.folder / module / "build/stability/compileAndroidMain/stability-info.json"
        out = self.folder / "one"
        report = out / "debug/atlas/plugins/analyzer/stabilityOutputDir/stability-info.json"
        write(gradle, "a\nb\na")
        write(report, "b\na\na")
        reference = stability.findings(native, self.folder, None)
        actual = stability.findings(native, self.folder, out)
        self.assertEqual(actual, reference)
        for variant in ("benchmarkRelease", "release"):
            with self.assertRaises(FileNotFoundError):
                stability.findings(native, self.folder, out, variant)
            write(out / variant / report.relative_to(out / "debug"), "a\nb\na")
            self.assertEqual(stability.findings(native, self.folder, out, variant), reference)
        with self.assertRaises(FileNotFoundError):
            stability.findings(native, self.folder, self.folder / "clean")
        arms = {name: SimpleNamespace(reports={"edit": reference, "final": actual}) for name in (*TOOLS, "gradle-ic")}
        stability.compare(arms, "final")
        write(report, "b\na")
        arms["gradle-ic"].reports["edit"] = stability.findings(native, self.folder, out)
        self.assertEqual(stability.compare(arms, "final"), {"edit": [(3, 2)]})
        arms["candidate"].reports["edit"] = arms["gradle-ic"].reports["edit"]
        with self.assertRaisesRegex(ValueError, "candidate"):
            stability.compare(arms, "final")
        arms["candidate"].reports["edit"] = reference
        del arms["gradle-ic"].reports["edit"]
        with self.assertRaisesRegex(ValueError, "missing stability comparison"):
            stability.compare(arms, "final")
        with self.assertRaisesRegex(ValueError, "missing"):
            stability.compare(arms, "missing")

    def test_disputed_gradle_ic_outputs_have_no_target_score(self):
        values = {"gradle": 12, "gradle-ic": 8, "main": 4, "candidate": 1}
        sample = {k: {c: dict(seconds=v, peak_mib=15) for c in ("first", "second")} for k, v in values.items()}
        out = StringIO()
        with redirect_stdout(out):
            report([sample], "homesafe", True, [{"first": [(3, 2)]}])
        rows = {line.split("|")[1].strip(): line for line in out.getvalue().splitlines()
                if line.startswith(("| first |", "| second |"))}
        self.assertIn("unverified | — | — | —", rows["first"])
        self.assertIn("gradle-ic | 2.000 | -1.000 | 1/1", rows["second"])

    def test_stability_overlay_declares_report_directory_and_rejects_drift(self):
        import local_stability as stability
        reports = self.folder / "absolute path"
        model = self.folder / "shared/tandoor.xdl"
        write(model, 'compilerPlugins [{ id "analyzer", options ["enabled=true", '
              f'"stabilityOutputDir={reports}/shared", "strongSkipping=true"] }}]')
        stability.declare_outputs(self.folder, reports, ["shared"])
        self.assertEqual(model.read_text(), 'compilerPlugins [{ id "analyzer", options ["enabled=true", '
                         '"strongSkipping=true"], outputs ["stabilityOutputDir"] }]')
        with self.assertRaisesRegex(ValueError, "unexpected"):
            stability.declare_outputs(self.folder, reports, ["shared"])

    def test_startup_waits_for_the_previous_worker_with_a_deadline(self):
        from unittest.mock import patch
        from local_race import settle

        with patch("local_race.build_rss", side_effect=[4096, 0]), patch("local_race.time.sleep") as pause:
            settle()
            pause.assert_called_once()
        with patch("local_race.build_rss", return_value=4096), patch("local_race.time.monotonic", side_effect=[0, 95]):
            with self.assertRaisesRegex(RuntimeError, "worker still running"):
                settle()

    def test_retries_only_rate_limited_imports_with_a_new_checkout(self):
        from unittest.mock import patch
        from local_race import import_duckduckgo

        tree = self.folder / "project"

        def limited(source, destination, variant):
            destination.mkdir()
            raise RuntimeError("HTTP 429 retry budget exhausted")

        with patch("local_race.prepare", side_effect=limited), patch("local_race.time.sleep") as pause:
            with self.assertRaisesRegex(RuntimeError, "HTTP 429"):
                import_duckduckgo(None, tree)
            self.assertEqual(pause.call_count, 2)
        with patch("local_race.prepare", side_effect=RuntimeError("order")), patch("local_race.time.sleep") as pause:
            with self.assertRaisesRegex(RuntimeError, "order"):
                import_duckduckgo(None, tree)
            pause.assert_not_called()
