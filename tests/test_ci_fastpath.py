#!/usr/bin/env python3
"""Lightweight regression tests for CI restore eligibility probes and home.put directory merging."""
import json
import os
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tandoorlib import home as H
from tandoorlib import run as R


def _write(path, content):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        path.write_bytes(content)
    else:
        path.write_text(content, encoding="utf-8")


def _git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def _init_repo(repo):
    _git(repo, "init", "-q")
    _git(repo, "config", "user.name", "test")
    _git(repo, "config", "user.email", "test@example.com")


class BlankScriptProbeTests(unittest.TestCase):
    def test_empty_blank_list_skips_git_and_fs(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-blank-") as td:
            with mock.patch.object(R, "git", side_effect=AssertionError("git should not be called")):
                self.assertEqual(R._filled_blank_scripts(Path(td), []), [])

    def test_equivalence_for_filled_deleted_unindexed_and_ignored_scripts(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-blank-") as td:
            repo = Path(td)
            _init_repo(repo)
            _write(repo / "settings.gradle.kts", 'rootProject.name = "app"\n')
            _write(repo / "a/build.gradle.kts", "// still blank\n/* block */\n")
            _write(repo / "b/build.gradle", "   \n")
            _write(repo / "c/build.gradle.kts", "")
            _write(repo / "d/build.gradle", "// to be unindexed and ignored\n")
            _write(repo / "e/build.gradle", "// to be unindexed but not ignored\n")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-qm", "init")

            saved_blank = R._blank_scripts(repo)
            self.assertEqual(
                saved_blank,
                ["a/build.gradle.kts", "b/build.gradle", "c/build.gradle.kts", "d/build.gradle", "e/build.gradle"],
            )
            self.assertEqual(R._filled_blank_scripts(repo, saved_blank), [])

            # Fill b, delete c, remove d from git index + ignore it (still blank on disk),
            # remove e from git index without ignoring it (still blank on disk).
            _write(repo / "b/build.gradle", "plugins { id 'java' }\n")
            (repo / "c/build.gradle.kts").unlink()
            _git(repo, "rm", "--cached", "-q", "d/build.gradle", "e/build.gradle")
            _write(repo / ".gitignore", "d/build.gradle\n")

            expected = sorted(set(saved_blank) - set(R._blank_scripts(repo)))
            actual = R._filled_blank_scripts(repo, saved_blank)
            self.assertEqual(actual, expected)
            self.assertEqual(actual, ["b/build.gradle", "c/build.gradle.kts", "d/build.gradle"])

    def test_subdirectory_gradle_root_and_invalid_entries(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-blank-sub-") as td:
            top = Path(td)
            _init_repo(top)
            root = top / "android"
            _write(root / "settings.gradle.kts", 'rootProject.name = "sub"\n')
            _write(root / "empty/build.gradle.kts", "// comment only\n")
            _write(root / "filled/build.gradle.kts", "")
            _git(top, "add", "-A")
            _git(top, "commit", "-qm", "init")

            saved_blank = R._blank_scripts(root)
            self.assertEqual(saved_blank, ["empty/build.gradle.kts", "filled/build.gradle.kts"])
            _write(root / "filled/build.gradle.kts", "val x = 1\n")

            candidates = saved_blank + ["../escape.gradle", "/abs/build.gradle", "not-a-script.txt"]
            expected = sorted(set(candidates) - set(R._blank_scripts(root)))
            self.assertEqual(R._filled_blank_scripts(root, candidates), expected)


class HomePartsProbeTests(unittest.TestCase):
    def test_exact_equivalence_including_case_sensitivity_and_symlinks(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-needs-") as td:
            home = Path(td) / "home"
            mods = home / "caches/modules-2/files-2.1"
            (mods / "com.Example" / "LibA" / "1.0.0").mkdir(parents=True)
            (mods / "org.unrelated" / "other" / "2.0.0").mkdir(parents=True)
            (mods / "com.Example" / "not-a-dir").write_text("file")
            (mods / "com.Example" / "LibA" / "dangling").symlink_to("missing-target")
            target_dir = Path(td) / "linked_mod"
            (target_dir / "3.0.0").mkdir(parents=True)
            (mods / "com.Example" / "SymMod").symlink_to(target_dir)

            h_ok = "a" * 32
            h_upper = "B" * 32
            (home / "caches/8.14.3/transforms" / h_ok).mkdir(parents=True)
            (home / "caches/8.14.3/transforms" / h_upper).mkdir(parents=True)
            (home / "caches/8.14.3/transforms/short").mkdir(parents=True)
            (home / "caches/8.12.0/transforms" / ("c" * 32)).mkdir(parents=True)
            (home / "caches/notdigit/transforms" / ("d" * 32)).mkdir(parents=True)

            needs = [
                "m/com.Example/LibA/1.0.0",       # present
                "m/com.example/LibA/1.0.0",       # wrong group case -> must miss even on case-insensitive FS
                "m/com.Example/liba/1.0.0",       # wrong module case -> must miss even on case-insensitive FS
                "m/com.Example/LibA/1.0.0-rc1",   # missing version
                "m/com.Example/LibA/dangling",    # dangling symlink entry -> present in scandir
                "m/com.Example/SymMod/3.0.0",     # symlinked module dir -> present
                "m/com.Example/not-a-dir/1.0.0",  # file where module dir expected -> missing
                f"t/8.14.3/{h_ok}",               # present
                f"t/8.14.3/{h_upper}",            # present
                f"t/8.14.3/{h_upper.lower()}",    # wrong hash case -> must miss even on case-insensitive FS
                "t/8.14.3/short",                 # len != 32 -> missing
                f"t/notdigit/{'d' * 32}",         # non-digit version -> missing
                "m/../escape/1.0",                # malformed
                "x/unknown/1.0",                  # unknown prefix
            ]
            expected = set(needs) - R._home_parts(home)
            actual = R._missing_home_parts(home, needs)
            self.assertEqual(actual, expected)
            self.assertIn("m/com.example/LibA/1.0.0", actual)
            self.assertIn("m/com.Example/liba/1.0.0", actual)
            self.assertIn(f"t/8.14.3/{h_upper.lower()}", actual)
            self.assertNotIn("m/com.Example/LibA/1.0.0", actual)
            self.assertNotIn("m/com.Example/LibA/dangling", actual)
            self.assertNotIn("m/com.Example/SymMod/3.0.0", actual)

    def test_skips_unrelated_groups_and_gradle_versions(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-skip-scan-") as td:
            home = Path(td) / "home"
            (home / "caches/modules-2/files-2.1/com.used/mod1/1.0").mkdir(parents=True)
            (home / "caches/modules-2/files-2.1/com.used/unused-mod/1.0").mkdir(parents=True)
            (home / "caches/modules-2/files-2.1/com.unused/mod2/1.0").mkdir(parents=True)
            h1 = "0" * 32
            (home / "caches/8.14.3/transforms" / h1).mkdir(parents=True)
            (home / "caches/8.10.0/transforms" / ("1" * 32)).mkdir(parents=True)

            scanned = []
            real_scandir = os.scandir
            real_listdir = os.listdir

            def track_scandir(p):
                scanned.append(str(p))
                return real_scandir(p)

            def track_listdir(p):
                scanned.append(str(p))
                return real_listdir(p)

            with mock.patch.object(os, "scandir", side_effect=track_scandir), mock.patch.object(os, "listdir", side_effect=track_listdir):
                gone = R._missing_home_parts(home, ["m/com.used/mod1/1.0", f"t/8.14.3/{h1}"])
            self.assertEqual(gone, set())
            self.assertFalse(any("com.unused" in p for p in scanned), scanned)
            self.assertFalse(any("unused-mod" in p for p in scanned), scanned)
            self.assertFalse(any("8.10.0" in p for p in scanned), scanned)

    def test_restore_uses_eligibility_probes_end_to_end(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-restore-e2e-") as td:
            td = Path(td)
            repo = td / "repo"
            repo.mkdir()
            home = td / "home"
            store = td / "store"
            job = "unit-0123456789"
            _init_repo(repo)
            _write(repo / "settings.gradle.kts", 'rootProject.name = "app"\n')
            _write(repo / "app/build.gradle.kts", "// blank\n")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-qm", "init")

            h1 = "f" * 32
            (home / "caches/modules-2/files-2.1/com.ex/a/1.0").mkdir(parents=True)
            (home / "caches/8.14.3/transforms" / h1).mkdir(parents=True)

            # Build a minimal valid setup.tar + meta.json
            stage = td / "stage"
            _write(stage / ".gradle/configuration-cache/entry/entry.bin", b"cc")
            _write(stage / f".gradle/tandoor/{job}/graph.json", "{}")
            src = store / job
            src.mkdir(parents=True)
            tar_path = src / "setup.tar"
            with tarfile.open(tar_path, "w") as t:
                t.add(stage / ".gradle", arcname=".gradle")

            meta = dict(
                format=3,
                command="test",
                inits="0",
                start=None,
                made=1,
                size=tar_path.stat().st_size,
                root=str(repo),
                top=str(repo),
                home=str(home),
                setup="0",
                blank=["app/build.gradle.kts"],
                empty=[],
                needs=["m/com.ex/a/1.0", f"t/8.14.3/{h1}"],
            )
            _write(src / "meta.json", json.dumps(meta))

            with mock.patch.dict(os.environ, {"GRADLE_USER_HOME": str(home), "GRADLE_ENCRYPTION_KEY": os.urandom(32).hex()}):
                # Missing transform -> refused before extracting
                (home / "caches/8.14.3/transforms" / h1).rmdir()
                why = R.restore(repo, job, store)
                self.assertIn("not in the Gradle user home", why)
                self.assertFalse((repo / ".gradle/configuration-cache").exists())

                # Restore transform, then unindex+ignore formerly blank script -> refused
                (home / "caches/8.14.3/transforms" / h1).mkdir()
                _git(repo, "rm", "--cached", "-q", "app/build.gradle.kts")
                _write(repo / ".gitignore", "app/build.gradle.kts\n")
                why = R.restore(repo, job, store)
                self.assertIn("was empty before", why)
                self.assertFalse((repo / ".gradle/configuration-cache").exists())

                # Re-add blank script -> restore succeeds
                (repo / ".gitignore").unlink()
                _git(repo, "add", "app/build.gradle.kts")
                self.assertIsNone(R.restore(repo, job, store))
                self.assertTrue((repo / ".gradle/configuration-cache/entry/entry.bin").is_file())


class HomePutTests(unittest.TestCase):
    def test_merge_keep_replace_symlinks_and_readonly_dirs(self):
        with tempfile.TemporaryDirectory(prefix="tandoor-put-") as td:
            td = Path(td)
            src = td / "src"
            dst = td / "dst"
            src.mkdir()
            dst.mkdir()

            # Read-only directory in src, existing file in dst, symlink replacement, symlinked dir merge, skip entry
            _write(src / "ro/f", b"r")
            (src / "ro").chmod(0o555)
            _write(src / "shared/a", b"new-a")
            _write(src / "shared/b", b"new-b")
            _write(src / "v2/f", b"2")
            (src / "now").symlink_to("v2")
            _write(src / H.UP / "ignored", b"skip")
            _write(src / "linkdir/sub", b"inside")

            _write(dst / "shared/a", b"old-a")
            (dst / "v1").mkdir()
            (dst / "now").symlink_to("v1")
            real_target = td / "real_target"
            real_target.mkdir()
            (dst / "linkdir").symlink_to(real_target)

            try:
                H.put(str(src), str(dst), keep=True, skip=H.UP)
                self.assertEqual((dst / "shared/a").read_bytes(), b"old-a")
                self.assertEqual((dst / "shared/b").read_bytes(), b"new-b")
                self.assertEqual((dst / "ro/f").read_bytes(), b"r")
                self.assertEqual(stat.S_IMODE((dst / "ro").stat().st_mode), 0o555)
                self.assertEqual(os.readlink(dst / "now"), "v1")  # keep=True keeps existing symlink
                self.assertTrue((dst / "linkdir").is_symlink())
                self.assertEqual((real_target / "sub").read_bytes(), b"inside")
                self.assertFalse((dst / H.UP).exists())

                # Second put with keep=False replaces files and symlinks (without following target) and merges into readonly dst dir
                src2 = td / "src2"
                _write(src2 / "ro/f2", b"r2")
                (src2 / "now").symlink_to("v2")
                _write(src2 / "shared/a", b"replaced-a")
                H.put(str(src2), str(dst), keep=False)
                self.assertEqual((dst / "shared/a").read_bytes(), b"replaced-a")
                self.assertEqual(os.readlink(dst / "now"), "v2")
                self.assertEqual(list((dst / "v1").iterdir()), [])
                self.assertEqual((dst / "ro/f2").read_bytes(), b"r2")
                self.assertEqual(stat.S_IMODE((dst / "ro").stat().st_mode), 0o555)
            finally:
                for p in (src / "ro", dst / "ro"):
                    if p.exists():
                        p.chmod(0o700)


if __name__ == "__main__":
    unittest.main()
