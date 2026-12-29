"""Verify APK signing with the Android SDK and bundle signing with the JDK."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile

from homesafe import Blocked, classify_message
from homesafe_release import verify_aab_signing

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")

tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
jdk = Path(os.environ["JAVA_HOME"]) / "bin"

# keytool's PKCS12 generator uses the store password for both protections.
# The public KeyStore API can write a separate key password, which exercises
# the case that a reader accepting only a store password cannot handle.
FIXTURE = r"""
import java.io.*;
import java.security.KeyStore;
import java.util.jar.JarFile;

class BundleFixture {
    static final char[] storePass = System.getenv("STORE_PASSWORD").toCharArray();
    static final char[] keyPass = System.getenv("KEY_PASSWORD").toCharArray();
    static final String alias = "fixture";

    static KeyStore load(String file) throws Exception {
        String type = file.endsWith(".store") ? "JCEKS" : file.endsWith(".p12") ? "PKCS12" : "JKS";
        var store = KeyStore.getInstance(type);
        try (var input = new FileInputStream(file)) { store.load(input, storePass); }
        return store;
    }

    public static void main(String[] args) throws Exception {
        if (args[0].equals("create")) {
            var source = load(args[1]);
            for (String type : new String[]{"PKCS12", "JKS"}) {
                var out = KeyStore.getInstance(type);
                out.load(null, null);
                // The negative JKS pairs a valid RSA key with a different certificate.
                var chain = type.equals("PKCS12") ? source : load(args[2]);
                out.setKeyEntry(alias, source.getKey(alias, keyPass), keyPass, chain.getCertificateChain(alias));
                try (var stream = new FileOutputStream(type.equals("PKCS12") ? args[3] : args[4])) {
                    out.store(stream, storePass);
                }
            }
            return;
        }
        var expected = load(args[1]).getCertificate(alias);
        try (var jar = new JarFile(args[2], true)) {
            if (jar.getEntry("BundleConfig.pb") == null || jar.getEntry("base/manifest/AndroidManifest.xml") == null)
                throw new AssertionError("missing bundle payload");
            for (var it = jar.entries(); it.hasMoreElements();) {
                var entry = it.nextElement();
                if (entry.isDirectory() || entry.getName().matches("META-INF/(MANIFEST[.]MF|[^/]+[.](SF|RSA))")) continue;
                // JDK verification runs while the entire entry is consumed.
                try (var stream = jar.getInputStream(entry)) { stream.transferTo(OutputStream.nullOutputStream()); }
                var signers = entry.getCodeSigners();
                if (signers == null || signers.length != 1 ||
                    !expected.equals(signers[0].getSignerCertPath().getCertificates().get(0)))
                    throw new AssertionError("unsigned entry or unexpected signer");
            }
        }
    }
}
"""


def verify(apk, minimum):
    output = subprocess.check_output([tools / "apksigner", "verify", "--verbose", apk], text=True)
    for scheme, enabled in [(1, minimum < 24), (2, True), (3, False)]:
        line = next(s for s in output.splitlines() if s.startswith(f"Verified using v{scheme} scheme "))
        assert line.endswith(str(enabled).lower()), output
    subprocess.run([tools / "zipalign", "-c", "-P", "16", "4", apk], check=True)


def build(variant, *flags, success=True):
    result = subprocess.run(["tandoor", "build", "--variant", variant, "--once", "--json", *flags],
                            env=env, cwd=root, text=True, capture_output=True)
    for key in ("STORE_PASSWORD", "KEY_PASSWORD", "KEY_ALIAS"):
        if env[key] in result.stdout + result.stderr:
            raise AssertionError("Signing credentials appeared in Tandoor output")
    data = json.loads(result.stdout)
    assert (result.returncode == 0) == data["ok"] == success, data
    return data


def signing_failure(report, stage):
    steps = report["failed"]
    assert len(steps) == 1 and steps[0]["step"] == ":app bundle"
    messages = [error["message"] for error in steps[0]["errors"]]
    assert [classify_message(message) for message in messages] == ["signing-" + stage]
    assert messages == [f"JDK bundle signing failed ({stage})"]


def verify_upload_pin(bundle, store, kind):
    # Derive the expected pin independently of the bundle and its signer output.
    cert = subprocess.check_output([
        jdk / "keytool", "-exportcert", "-keystore", store, "-storetype", kind,
        "-alias", env["KEY_ALIAS"], "-storepass:env", "STORE_PASSWORD",
    ], env=env)
    pin = hashlib.sha256(cert).digest()
    verified = verify_aab_signing(bundle, os.environ, pin.hex(), "candidate")
    assert verified == pin.hex()
    wrong = bytes([pin[0] ^ 1]) + pin[1:]
    try:
        verify_aab_signing(bundle, os.environ, wrong.hex(), "candidate")
    except Blocked as error:
        assert str(error) == "candidate AAB signing certificate fingerprint does not match expected"
    else:
        raise AssertionError("Accepted an incorrect upload certificate pin")


def verify_bundles():
    java = root / "BundleFixture.java"
    java.write_text(FIXTURE)
    subprocess.run([jdk / "javac", "-d", root, java], check=True)
    fixture = [jdk / "java", "-cp", root, "BundleFixture"]
    jks, jceks = module / "test key.jks", module / "release.store"
    p12, wrong = module / "split.p12", module / "mismatched.jks"
    subprocess.run([*fixture, "create", jks, jceks, p12, wrong], env=env, check=True)
    flags = ("--bundle", "--offline", "--locked")
    for store, kind in ((jks, "JKS"), (p12, "PKCS12"), (jceks, "JCEKS")):
        config.write_text(original.replace("test key.jks", store.name).replace(
            'keyAlias "fixture"', 'keyAlias { env "KEY_ALIAS" }'))
        report = build("release", *flags)
        assert report["signed"]
        bundle = Path(report["bundle"])
        saved = bundle.read_bytes()
        subprocess.run([*fixture, "verify", store, bundle], env=env, check=True)
        verify_upload_pin(bundle, store, kind)
        assert not build("release", *flags)["steps"]
        shutil.rmtree(root / ".tandoor")
        build("release", *flags)
        assert bundle.read_bytes() == saved
        for key in ("KEY_PASSWORD", "STORE_PASSWORD", "KEY_ALIAS"):
            old = env[key]
            env[key] = secrets.token_hex(12)
            try:
                stage = "store" if key == "STORE_PASSWORD" else "entry"
                signing_failure(build("release", *flags, success=False), stage)
                assert bundle.read_bytes() == saved
            finally:
                env[key] = old
        if store == jks:
            config.write_text(original.replace("test key.jks", wrong.name))
            signing_failure(build("release", *flags, success=False), "certificate")
            assert bundle.read_bytes() == saved
        assert not list(bundle.parent.glob(".sign-*"))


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
    env = dict(os.environ, STORE_PASSWORD=secrets.token_hex(12), KEY_PASSWORD=secrets.token_hex(12),
               KEY_ALIAS="FiXtUrE", TANDOOR_CACHE="off")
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
    create_key(module / "release.store", "JCEKS")
    if sys.argv[1:] == ["--bundles-only"]:
        build("release", "--bundle")
        verify_bundles()
        sys.exit(0)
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
    verify_bundles()
    config.write_text(original.replace("test key.jks", "release.store"))
    result = build("release")
    apk = Path(result["apk"])
    verify(apk, 24)
    saved = apk.read_bytes()
    shutil.rmtree(root / ".tandoor")
    build("release", *flags)
    assert apk.read_bytes() == saved
    correct = env["KEY_PASSWORD"]
    env["KEY_PASSWORD"] = secrets.token_hex(12)
    assert "apksigner failed" in str(build("release", *flags, success=False))
    assert apk.read_bytes() == saved
    env["KEY_PASSWORD"] = correct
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
