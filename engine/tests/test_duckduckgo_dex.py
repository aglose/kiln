"""Keep the production dex counts independent from the incremental step log."""
import io
import unittest
from contextlib import redirect_stdout

from duckduckgo_build import compare_dex, conversions


class LibraryDex(unittest.TestCase):
    def test_only_external_steps_count(self):
        steps = [":app dex", ":app R dex", ":app fixed dex", ":shared dex", "group:jar:1 dex", ":app apk"]
        self.assertEqual(conversions({"steps": [{"step": name} for name in steps]}), 1)

    def test_separate_restored_and_same_run_keys(self):
        log = io.StringIO()
        with redirect_stdout(log):
            compare_dex({"unused", "shared"}, {"unused", "shared", "play"},
                        {"unused", "shared", "play", "new"}, {"shared", "play", "new"}, 1)
        self.assertIn("3 required, 1 reused from the restored CI cache, 1 reused from playDebug, 1 executed",
                      log.getvalue())

    def test_exact_hit_cannot_be_empty_or_partial(self):
        for restored in (set(), {"a"}):
            with self.subTest(restored=restored), redirect_stdout(io.StringIO()), self.assertRaisesRegex(
                    AssertionError, "Exact CI cache hit"):
                compare_dex(restored, {"a"}, {"a", "b"}, {"a", "b"}, 1, cache_hit=True)
        with redirect_stdout(io.StringIO()):
            compare_dex({"a"}, {"a"}, {"a"}, {"a"}, 0, cache_hit=True)
            compare_dex(set(), {"a"}, {"a", "b"}, {"a", "b"}, 1)

    def test_changed_or_missing_conversions_fail(self):
        for args in [
            ({"a"}, set(), {"a"}, {"a"}, 1),
            ({"a"}, {"a"}, {"a", "b"}, {"b"}, 1),
            (set(), set(), {"a"}, {"b"}, 1),
            (set(), set(), {"a"}, {"a"}, 0),
            (set(), set(), {"a"}, set(), 1),
        ]:
            with self.subTest(args=args), redirect_stdout(io.StringIO()), self.assertRaises(AssertionError):
                compare_dex(*args)
