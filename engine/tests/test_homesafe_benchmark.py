"""Offline benchmark gate tests. No Android build, simulator or real key."""
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import homesafe_benchmark as b
from test_homesafe_release import make_baseline_profile, make_baseline_profile_meta, make_dex


def digest(data):
    return hashlib.sha256(data).hexdigest()


APP = "org.example.benchmark"
BADGE = f"package: name='{APP}'"
TREE = """E: manifest (line=1)
    E: application (line=2)
        E: profileable (line=4)
          A: http://schemas.android.com/apk/res/android:shell(0x01010594)=true
          A: http://schemas.android.com/apk/res/android:enabled(0x0101000e)=true
        E: activity-alias (line=12)
          A: name="android.intent.action.MAIN"
          A: name="android.intent.category.LAUNCHER"
"""
LOGIN = {"TEST_PASSWORD": "stub", "TEST_SERVER_URL": "http://localhost:1", "TEST_USERNAME": "test"}
LOCK = b"[import]\nbenchmarkRelease\nstamp\n\n[import scope]\nandroid\n"
ENV = {"JAVA_HOME": "/jdk", "ANDROID_HOME": "/sdk", "PATH": "/bin"}
SHA = b"a" * 40


def xdl():
    release = ", ".join(f'{name}: ""' for name in LOGIN)
    fields = "\n".join(f'          {name}: {{ localProperty "{name}" }},' for name in LOGIN)
    return f'''androidApplication {{
  debugKeystore "debug-signing.ks"
  buildTypes {{
    put [
      benchmarkRelease: {{
        buildConfig [
{fields}
        ]
      }},
      release: {{
        buildConfig [{release}]
      }},
    ]
  }}
  sources [
    benchmarkRelease: {{
      kotlin ["src/release/kotlin"]
    }},
  ]
}}
'''


class Benchmark(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.project = self.root / "project"
        self.project.mkdir()
        self.enterContext(patch.object(b, "PACKAGE_SHA", digest(APP.encode())))

    def put(self, name, data=b"fixture"):
        path = self.project / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_environment_does_not_reuse_caches_or_signing_settings(self):
        for name in ("ANDROID_KEYSTORE_FILE", "ANDROID_KEY_ALIAS", "TEST_PASSWORD",
                     "ORG_GRADLE_PROJECT_sign", "TANDOOR_PUBLISH_TOKEN", "GRADLE_ENCRYPTION_KEY"):
            with self.subTest(name=name), self.assertRaises(b.Blocked):
                b.environment(self.root, dict(ENV, **{name: "untrusted-value"}))
        env = b.environment(self.root, dict(ENV, HOME="/untrusted-value", GITHUB_TOKEN="untrusted-value",
                                             TANDOOR_THREADS="32", TANDOOR_HEAP="12g",
                                             JAVA_TOOL_OPTIONS="untrusted-value", GRADLE_USER_HOME="/untrusted-value"))
        self.assertNotIn("untrusted-value", str(env))
        self.assertEqual(env["TANDOOR_STRICT_IMPORT"], "1")
        self.assertEqual((env["TANDOOR_THREADS"], env["TANDOOR_HEAP"]), ("2", "3g"))

    def test_startup_fixture_and_key_pins(self):
        raw = "test.serverUrl=http://localhost:1\ntest.username=test\ntest.password=stub\n"
        script = "printf '" + raw.replace("\n", "\\n") + "' > \"$checkout/local.credentials.properties\"\n"
        self.put("scripts/ci/startup-build.sh", script.encode())
        self.put(b.KEY)
        with self.assertRaisesRegex(b.Blocked, "debug key"):
            b.prepare(self.project)
        with patch.object(b, "KEY_SHA", digest(b"fixture")):
            with self.assertRaisesRegex(b.Blocked, "startup fixture"):
                b.prepare(self.project)
            with patch.object(b, "FIXTURE_SHA", digest(raw.encode())):
                self.assertEqual(b.prepare(self.project), LOGIN)
                self.assertFalse((self.project / "local.properties").exists())
                self.assertEqual((self.project / "local.credentials.properties").read_text(), raw)
                self.put("androidApp/other.jks")
                with self.assertRaisesRegex(b.Blocked, "additional keystore"):
                    b.prepare(self.project)

    def test_release_never_receives_test_overrides(self):
        for invalid in (xdl().replace('TEST_PASSWORD: ""', 'TEST_PASSWORD: { localProperty "TEST_PASSWORD", otherwise "" }'),
                        xdl().replace('TEST_USERNAME: { localProperty "TEST_USERNAME" },', ''),
                        xdl().replace('TEST_PASSWORD: ""', 'TEST_PASSWORD: "stub"')):
            self.put("androidApp/tandoor.xdl", invalid.encode())
            with self.assertRaises(b.Blocked):
                b.local_fields(self.project, LOGIN)

    def test_model_and_offline_lock(self):
        directory = "androidApp/src/release/generated/baselineProfiles"
        for file in ("baseline-prof.txt", "startup-prof.txt"):
            self.put(f"{directory}/{file}")
        build = dict(name=b.VARIANT, signing="debug", debuggable=False, minify=True,
                     profileable=True, shrink=True, fallbacks=["release"])
        effective = dict(buildType=b.VARIANT, applicationId=APP, profileable=True, minify=True, testOnly=False,
                         signing=dict(alias="AndroidDebugKey", file=str(self.project / b.KEY)),
                         profileDirectories=[str(self.project / directory)])
        model = dict(modules=[dict(path=":androidApp", variant=b.VARIANT, android=dict(buildTypes=[build]),
                                   effective=effective)])
        for changes in (dict(debuggable=True), dict(profileable=False), dict(minify=False),
                        dict(shrink=False), dict(signing="release")):
            with patch.dict(build, changes), self.assertRaises(b.Blocked):
                b.verify_model(self.project, model)

        def driver(root, env, stage, variant, *args):
            self.assertIn("--android-only", args)
            self.assertNotIn("--accept-gaps", args)
            self.assertEqual(variant, b.VARIANT)
            if "--model" not in args:
                self.assertFalse((root / "local.properties").exists())
                self.put("tandoor.xdl")
                self.put("androidApp/tandoor.xdl", xdl().encode())
                self.put(".tandoor/gradle.json", json.dumps(model).encode())
                self.put(".tandoor/import-pending")
                raise b.Blocked("missing fields")
            props = (root / "local.properties").read_text()
            self.assertEqual(dict(line.split("=", 1) for line in props.splitlines()), LOGIN)
            if stage == "import":
                (root / ".tandoor/import-pending").unlink()
                self.put("tandoor.lock", LOCK)
            else:
                self.assertEqual(stage, "check")
                self.assertIn("--offline", args)
                if mutate:
                    self.put("tandoor.lock", b"changed")

        with patch.object(b, "tandoor", side_effect=driver):
            mutate = False
            self.assertEqual(b.import_check(self.project, ENV, LOGIN), LOCK)
            (self.project / "local.properties").unlink()
            mutate = True
            with self.assertRaisesRegex(b.Blocked, "changed lock"):
                b.import_check(self.project, ENV, LOGIN)

    def test_alias_launcher_and_shell_profile(self):
        self.assertNotIn("line=", b.manifest_identity(BADGE, TREE))
        lines = TREE.splitlines()
        lines[3], lines[4] = lines[4], lines[3]
        b.manifest_identity(BADGE, "\n".join(lines))
        for badge, tree in ((BADGE.replace(APP, APP + ".debug"), TREE),
                            (BADGE, TREE.replace("=true", "=false")),
                            (BADGE, TREE.replace("profileable", "activity")),
                            (BADGE, TREE.replace("enabled(0x0101000e)=true", "enabled(0x0101000e)=false")),
                            (BADGE, TREE.replace(lines[3] + "\n", "") + lines[3] + "\n"),
                            (BADGE, TREE + "    A: android:debuggable(0x0101000f)=true\n"),
                            (BADGE, TREE.replace("LAUNCHER", "OTHER"))):
            with self.assertRaises(b.Blocked):
                b.manifest_identity(badge, tree)

    def test_apk_binds_signer_profiles_login_and_obfuscated_names(self):
        apk = self.project / "test.apk"
        self.put("mapping.txt", b"org.example.benchmark.Foo -> a.b:\n")
        config = self.put("configuration.txt", b"-keep class X\n")
        dex = make_dex(extra_bytes=b"\0".join(v.encode() for v in LOGIN.values()) + b"\0")
        profile = make_baseline_profile({"base/dex/classes.dex": dex})

        def pack(data=dex, prof=profile, meta=make_baseline_profile_meta(1)):
            with ZipFile(apk, "w") as archive:
                archive.writestr("classes.dex", data)
                archive.writestr("assets/dexopt/baseline.prof", prof)
                archive.writestr("assets/dexopt/baseline.profm", meta)
                archive.writestr("AndroidManifest.xml", "manifest")
                archive.writestr("resources.arsc", "resources")

        pack()
        cert = f"Signer #1 certificate SHA-256 digest: {b.CERT_SHA}\n".encode()
        def inspect(signature=cert):
            with patch.object(b, "run", side_effect=[b"", signature, BADGE.encode(), TREE.encode()]):
                return b.inspect(apk, self.project, ENV, LOGIN)

        self.assertIn(APP + ".Foo", inspect()[1]["r8_classes"])
        for signature in (b"", cert + cert, cert.replace(b.CERT_SHA.encode(), b"0" * 64)):
            with self.assertRaisesRegex(b.Blocked, "signer"):
                inspect(signature)
        config.write_text("-dontoptimize\n")
        with self.assertRaisesRegex(b.Blocked, "optimization"):
            inspect()
        for changes in (dict(data=make_dex()), dict(meta=make_baseline_profile_meta(2)),
                        dict(prof=make_baseline_profile({"base/dex/classes.dex": make_dex()})),
                        dict(meta=b"broken"), dict(prof=profile.replace(b"010", b"999"))):
            pack(**changes)
            with self.assertRaises(b.Blocked):
                b.payload(apk, LOGIN)

    def test_synthetic_drift_is_reported_without_class_names(self):
        left = dict(r8_classes={"Private"}, r8_synth_classes={"Private"}, r8_inlined_classes=set())
        right = dict(left, r8_classes=set(), r8_synth_classes=set())
        b.compare((TREE, left), (TREE, left))
        with self.assertRaisesRegex(b.Blocked, "synth=1/0") as error:
            b.compare((TREE, left), (TREE, right))
        self.assertNotIn("Private", str(error.exception))
        with self.assertRaisesRegex(b.Blocked, "manifests differ"):
            b.compare((TREE, left), ("changed", left))

    def test_different_checkout_heads_block_before_build(self):
        with patch.object(b, "checkout"), patch.dict(b.os.environ, ENV, clear=True), \
                patch.object(b, "run", side_effect=[SHA, SHA, b"b" * 40]), patch.object(b, "tandoor") as driver:
            with self.assertRaisesRegex(b.Blocked, "revision"):
                b.gate(self.project, self.root)
            driver.assert_not_called()
