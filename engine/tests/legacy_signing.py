"""Verify APK signature selection and replacement with the Android SDK."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")

tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"


def verify(apk, minimum):
    output = subprocess.check_output([tools / "apksigner", "verify", "--verbose", apk], text=True)
    for scheme, enabled in [(1, minimum < 24), (2, True), (3, False)]:
        line = next(s for s in output.splitlines() if s.startswith(f"Verified using v{scheme} scheme "))
        assert line.endswith(str(enabled).lower()), output
    subprocess.run([tools / "zipalign", "-c", "-P", "16", "4", apk], check=True)


def build(variant, *flags, success=True):
    result = subprocess.run(["tandoor", "build", "--variant", variant, "--once", "--json", *flags],
                            env=env, cwd=root, text=True, capture_output=True)
    for key in ("STORE_PASSWORD", "KEY_PASSWORD"):
        if env[key] in result.stdout + result.stderr:
            raise AssertionError("Signing credentials appeared in Tandoor output")
    data = json.loads(result.stdout)
    assert (result.returncode == 0) == data["ok"] == success, data
    return data


with tempfile.TemporaryDirectory() as folder:
    root = Path(folder)
    module = root / "app"
    source = module / "src/main"
    source.mkdir(parents=True)
    (source / "AndroidManifest.xml").write_text('<manifest><application/></manifest>')
    (source / "java").mkdir()
    (source / "java/Example.java").write_text("package test.app; public class Example {}")
    native = source / "jniLibs/arm64-v8a/library.so"
    native.parent.mkdir(parents=True)
    native.write_bytes(b"fixture")
    example = Path(__file__).resolve().parents[1] / "example"
    (root / "tandoor.xdl").write_text((example / "tandoor.xdl").read_text())
    shutil.copytree(example / "gradle", root / "gradle")
    env = dict(os.environ, STORE_PASSWORD=secrets.token_hex(12), KEY_PASSWORD=secrets.token_hex(12))
    def create_key(path, kind):
        subprocess.run([Path(os.environ["JAVA_HOME"]) / "bin/keytool", "-genkeypair", "-alias", "fixture",
                        "-keystore", path, "-storetype", kind, "-keyalg", "RSA",
                        "-storepass:env", "STORE_PASSWORD", "-keypass:env", "KEY_PASSWORD",
                        "-dname", "CN=Tandoor fixture", "-validity", "30"], env=env, check=True)

    create_key(module / "test key.jks", "JKS")
    config = module / "tandoor.xdl"
    original = """androidApplication {
  namespace "test.app"
  applicationId "test.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  signing [local: {
    storeFile "test key.jks", keyAlias "fixture",
    storePassword { env "STORE_PASSWORD" }, keyPassword { env "KEY_PASSWORD" }
  }]
  buildTypes [debug: {}, release: { signing :local }]
  packaging { nativeLibraries { compressed false } }
}
"""
    config.write_text(original)
    verify(Path(build("debug")["apk"]), 24)
    for minimum, variant in [(21, "debug"), (23, "release")]:
        config.write_text(original.replace("targetSdk", f"minSdk {minimum}\n  targetSdk"))
        first = build(variant)
        assert first["signed"]
        apk = Path(first["apk"])
        verify(apk, minimum)
        flags = ("--offline", "--locked")
        assert not build(variant, *flags)["steps"]
        saved = apk.read_bytes()
        shutil.rmtree(root / ".tandoor")
        build(variant, *flags)
        assert apk.read_bytes() == saved
    create_key(module / "release.store", "JCEKS")
    config.write_text(original.replace("test key.jks", "release.store"))
    result = build("release")
    apk = Path(result["apk"])
    verify(apk, 24)
    saved = apk.read_bytes()
    bundle = Path(build("release", "--bundle", *flags)["bundle"])
    check = subprocess.check_output([Path(os.environ["JAVA_HOME"]) / "bin/jarsigner",
                                     "-J-Duser.language=en", "-verify", bundle], text=True)
    assert "jar verified." in check and "unsigned entries" not in check, check
    bundle_saved = bundle.read_bytes()
    shutil.rmtree(root / ".tandoor")
    build("release", *flags)
    assert apk.read_bytes() == saved
    build("release", "--bundle", *flags)
    assert bundle.read_bytes() == bundle_saved
    env["KEY_PASSWORD"] = secrets.token_hex(12)
    assert "apksigner failed" in str(build("release", *flags, success=False))
    assert apk.read_bytes() == saved
    assert "JCEKS bundle signing failed" in str(build("release", "--bundle", *flags, success=False))
    assert bundle.read_bytes() == bundle_saved
    assert not list(apk.parent.glob(".sign-*"))
    config.write_text(original.replace("targetSdk", "minSdk 23\n  targetSdk").replace("signing :local", "unsigned true"))
    assert not build("release")["signed"]
    tests = module / "src/androidTest/java"
    tests.mkdir(parents=True)
    (tests / "Runner.java").write_text("package test.app; public class Runner extends android.app.Instrumentation {}")
    config.write_text(original.replace("targetSdk", 'minSdk 21\n  testing { device { runner "test.app.Runner" } }\n  targetSdk'))
    result = json.loads(subprocess.check_output(
        ["tandoor", "device-test", "--variant", "debug", "--assemble-only", "--json", "--once"],
        cwd=root, text=True, env=env))
    for field in ("apk", "testApk"):
        verify(Path(result[field]), 21)

    # A project debug key must sign with the same certificate after a clean
    # build. Missing stores must not be generated or fall back to ~/.android.
    store = module / "project debug.jks"
    keytool = Path(os.environ["JAVA_HOME"]) / "bin/keytool"
    key = ["-alias", "androiddebugkey", "-keystore", store, "-storepass", "android"]
    subprocess.run([keytool, "-genkeypair", *key, "-storetype", "JKS", "-keyalg", "RSA",
                    "-keypass", "android", "-dname", "CN=Team", "-validity", "30"], check=True)
    cert = hashlib.sha256(subprocess.check_output([keytool, "-exportcert", *key])).hexdigest()
    config.write_text(original.replace("targetSdk", '''debugKeystore "project debug.jks"
  buildConfig [REF: { git :branch }, SHA: { git :revision, short 8 }, FULL: { git :revision }]
  targetSdk'''))

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, text=True).strip()

    def commit():
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.org",
            "commit", "--no-gpg-sign", "--allow-empty", "-m", "build input")

    git("init", "-q", "-b", "fixture")
    assert "cannot read Git HEAD" in str(build("debug", success=False))
    commit()

    def check_git(*options):
        path = Path(build("debug", *options)["apk"])
        info = subprocess.check_output([tools / "apksigner", "verify", "--print-certs", path], text=True)
        assert f"certificate SHA-256 digest: {cert}" in info, info
        generated, = (path.parent / "generated").rglob("BuildConfig.java")
        text = generated.read_text()
        for field, args in [("REF", ["--abbrev-ref"]), ("SHA", ["--short=8"]), ("FULL", [])]:
            assert f'{field} = "{git("rev-parse", *args, "HEAD")}";' in text, text
        return path.read_bytes()

    first = check_git()
    assert not build("debug", *flags)["steps"]
    git("checkout", "-q", "-b", "topic/test")
    changed = check_git(*flags)
    assert first != changed
    commit()
    second = check_git(*flags)
    assert second != changed
    git("checkout", "-q", "--detach")
    detached = check_git(*flags)
    assert detached != second
    shutil.rmtree(root / ".tandoor")
    assert check_git(*flags) == detached
    store.unlink()
    assert store.name in str(build("debug", *flags, success=False)) and not store.exists()
