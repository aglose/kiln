"""Build APKs and a bundle with --unsigned and without any key, compare them with signed builds and sign them afterwards.

Usage: unsigned.py [BUNDLETOOL_JAR]
"""
import json
import os
from pathlib import Path
import secrets
import shutil
import struct
import subprocess
import sys
import tempfile
from zipfile import ZipFile

JDK = Path(os.environ["JAVA_HOME"]) / "bin"
KEY = ("STORE_FILE", "STORE_PASSWORD", "KEY_ALIAS", "KEY_PASSWORD")
APP = """androidApplication {
  namespace "test.app"
  applicationId "test.app"
  versionCode 1
  versionName "1"
  minSdk MINIMUM
  targetSdk 36
  signing [upload: {
    storeFile { env "STORE_FILE" }, storePassword { env "STORE_PASSWORD" }
    keyAlias { env "KEY_ALIAS" }, keyPassword { env "KEY_PASSWORD" }
  }]
  buildTypes [debug: {}, release: { signing :upload }]
}
"""


def is_signature(name):
    folder, _, file = name.rpartition("/")
    return folder == "META-INF" and (file == "MANIFEST.MF" or file.endswith((".SF", ".RSA")))


def stored(path):
    """Every entry in its order with its bytes as they are in the file, still compressed, but without the signature."""
    data, rows = path.read_bytes(), []
    with ZipFile(path) as archive:
        for i in archive.infolist():
            names = struct.unpack_from("<HH", data, i.header_offset + 26)
            start = i.header_offset + 30 + sum(names)
            rows.append((i.filename, i.compress_type, i.CRC, i.date_time, i.external_attr, data[start:start + i.compress_size]))
    return [r for r in rows if not is_signature(r[0])], [r[0] for r in rows if is_signature(r[0])]


def contents(path):
    with ZipFile(path) as archive:
        return {n: archive.read(n) for n in archive.namelist() if not is_signature(n)}


def sign(unsigned, out, env):
    """What the job that holds the upload key does."""
    subprocess.run([JDK / "jarsigner", "-keystore", env["STORE_FILE"], "-storepass:env", "STORE_PASSWORD", "-keypass:env", "KEY_PASSWORD",
                    "-signedjar", out, unsigned, env["KEY_ALIAS"]], env=env, check=True, stdout=subprocess.DEVNULL)
    checked = subprocess.check_output([JDK / "jarsigner", "-verify", out], text=True)
    assert "jar verified." in checked, checked


def main(bundletool):
    with tempfile.TemporaryDirectory() as folder:
        top = Path(folder)
        root, module = top / "project", top / "project/app"
        source = module / "src/main"
        source.mkdir(parents=True)
        (source / "AndroidManifest.xml").write_text("<manifest><application/></manifest>")
        (source / "java").mkdir()
        (source / "java/Example.java").write_text("package test.app; public class Example {}")
        native = source / "jniLibs/arm64-v8a/library.so"
        native.parent.mkdir(parents=True)
        native.write_bytes(b"fixture")
        (source / "assets").mkdir()
        (source / "assets/text.txt").write_text("text " * 500)
        example = Path(__file__).resolve().parents[1] / "example"
        shutil.copyfile(example / "tandoor.xdl", root / "tandoor.xdl")
        shutil.copytree(example / "gradle", root / "gradle")
        config, out = module / "tandoor.xdl", root / ".tandoor"

        # A home without a debug key: making one would show that --unsigned looked for it.
        bare = {k: v for k, v in os.environ.items() if k not in KEY}
        bare.update(TANDOOR_CACHE="off", ANDROID_USER_HOME=str(top / "android-home"))
        bare.setdefault("TANDOOR_STORE", str(top / "store"))
        password = secrets.token_hex(12)
        keyed = dict(bare, STORE_FILE=str(top / "upload.jks"), STORE_PASSWORD=password, KEY_ALIAS="upload", KEY_PASSWORD=password)
        subprocess.run([JDK / "keytool", "-genkeypair", "-alias", "upload", "-keystore", keyed["STORE_FILE"], "-storetype", "PKCS12",
                        "-keyalg", "RSA", "-keysize", "2048", "-storepass:env", "STORE_PASSWORD", "-dname", "CN=Fixture", "-validity", "10000"],
                       env=keyed, check=True, stderr=subprocess.DEVNULL)

        def build(env, *flags, command="build", ok=True, once=("--once",)):
            if command == "key": flags = (*flags, "--ignore-commit")
            r = subprocess.run(["tandoor", command, "--variant", "release", "--json", *once, *flags], env=env, cwd=root, text=True, capture_output=True)
            assert password not in r.stdout + r.stderr, "a password in the output"
            report = json.loads(r.stdout)
            assert (r.returncode == 0) == report["ok"] == ok, report
            return report

        def packages():
            return sorted(p.name for p in (out / "release/app").glob("app-*.a[ap][bk]"))

        for minimum, kind, flags in ((24, "aab", ("--bundle",)), (24, "apk", ()), (23, "apk", ())):
            config.write_text(APP.replace("MINIMUM", str(minimum)))
            field = "bundle" if kind == "aab" else "apk"
            shutil.rmtree(out, ignore_errors=True)
            report = build(keyed, *flags)
            assert report["signed"] is True and Path(report[field]).name == f"app-release.{kind}", report
            signed = top / f"signed.{kind}"
            shutil.copyfile(report[field], signed)

            # A clean build that sees neither the key nor its settings.
            shutil.rmtree(out)
            report = build(bare, "--unsigned", *flags)
            assert report["signed"] is False and Path(report[field]).name == f"app-release-unsigned.{kind}", report
            unsigned = Path(report[field])
            (left, signature), (right, none) = stored(signed), stored(unsigned)
            assert left == right and left and not none, f"{kind} differs: {[a[0] for a, b in zip(left, right) if a != b]}"
            assert bool(signature) == (kind == "aab" or minimum < 24), signature
            assert not (top / "android-home/debug.keystore").exists(), "looked for a debug key"
            assert not build(bare, "--unsigned", "--offline", "--locked", *flags)["steps"]
            first = unsigned.read_bytes()
            # A finished file is found again by its key, so the two must not share one.
            keys = [build(env, *flags, *more, command="key") for env, more in ((bare, ("--unsigned",)), (keyed, ("--unsigned",)), (keyed, ()))]
            assert [k["signed"] for k in keys] == ["unsigned", "unsigned", "own"], keys
            assert keys[0]["key"] == keys[1]["key"] != keys[2]["key"], keys

            # Without the flag there is an error, not an unsigned file under the signed name.
            failed = json.dumps(build(bare, *flags, "--offline", "--locked", ok=False)["failed"])
            assert "STORE_FILE" in failed, failed
            assert packages() == [unsigned.name] and unsigned.read_bytes() == first, packages()
            # Either one replaces the other, so that nobody picks up an old file.
            again = build(keyed, *flags, "--offline", "--locked")
            assert again["signed"] is True and packages() == [f"app-release.{kind}"], packages()
            assert Path(again[field]).read_bytes() == signed.read_bytes()
            build(bare, "--unsigned", *flags, "--offline", "--locked")
            assert packages() == [unsigned.name] and unsigned.read_bytes() == first, packages()

            if kind == "aab":
                delivered = top / "delivered.aab"
                sign(unsigned, delivered, keyed)
                assert contents(delivered) == contents(signed), "signing changed the contents"
                if bundletool:
                    tool = [JDK / "java", "-Xmx1g", "-jar", bundletool]
                    subprocess.run([*tool, "validate", f"--bundle={delivered}"], check=True, stdout=subprocess.DEVNULL)
                    subprocess.run([*tool, "build-apks", "--mode=universal", f"--bundle={delivered}", f"--output={top / 'app.apks'}"],
                                   check=True, stdout=subprocess.DEVNULL)
                    print("bundletool accepts the bundle that jarsigner signed")
            print(f"{kind} from minSdk {minimum}: {len(left)} equal entries without the signature")

        # One server answers several builds: the flag must not outlive the build that had it.
        config.write_text(APP.replace("MINIMUM", "24"))
        desk = {k: v for k, v in keyed.items() if k != "CI"}
        try:
            for flags, signed in ((("--unsigned",), False), ((), True), (("--unsigned",), False), ((), True)):
                assert build(desk, "--bundle", *flags, once=())["signed"] is signed, flags
        finally:
            subprocess.run(["tandoor", "stop"], cwd=root, env=desk, check=True)

        for command in ("run", "test", "device-test", "lint", "publish"):
            r = subprocess.run(["tandoor", command, "--unsigned", "--once"], env=bare, cwd=root, text=True, capture_output=True)
            assert r.returncode and "--unsigned is for tandoor build" in r.stderr, (command, r.stderr)
    print("--unsigned needs no key, and nothing else leaves a signature out")


if __name__ == "__main__":
    main(*(sys.argv[1:] or [None]))
