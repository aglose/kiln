"""Compare device-specific delivery from two already qualified release AABs."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from homesafe import Blocked
from homesafe_release import normalize_expected_abis
from homesafe_split_compare import compare_archives

# bundletool-all 1.18.3, also pinned in .github/workflows/engine-full.yml.
BUNDLETOOL_SHA256 = "a099cfa1543f55593bc2ed16a70a7c67fe54b1747bb7301f37fdfd6d91028e29"
HOMESAFE_PACKAGE = "com.meticulouscreations.homesafe"
DEVICES = (("arm64-v8a", 36, ("en",)), ("x86_64", 34, ("en", "es")))


def _pin_tool(source, jar):
    # Execute exactly the bytes checked, even if the source is a shared cache.
    digest = hashlib.sha256()
    with Path(source).open("rb") as src, jar.open("xb") as dst:
        for chunk in iter(lambda: src.read(1024 * 1024), b""):
            digest.update(chunk)
            dst.write(chunk)
    if digest.hexdigest() != BUNDLETOOL_SHA256:
        raise Blocked("bundletool SHA-256 mismatch")


def _environment(work, source):
    sdk = source.get("ANDROID_HOME") or source.get("ANDROID_SDK_ROOT")
    if not source.get("JAVA_HOME") or not sdk:
        raise Blocked("missing JDK or Android SDK for split verification")
    jdk = Path(source["JAVA_HOME"]).absolute()
    home = work / "home"
    (home / ".android").mkdir(parents=True)
    return {
        "JAVA_HOME": str(jdk),
        "ANDROID_HOME": str(Path(sdk).absolute()),
        "PATH": os.pathsep.join((str(jdk / "bin"), os.defpath)),
        "HOME": str(home),
        "ANDROID_USER_HOME": str(home / ".android"),
        "TMPDIR": str(work),
    }


def _run(work, env, tool, args, stage):
    # Java's user.home can come from the passwd database even with HOME set.
    prefix = "-J" if tool == "keytool" else ""
    command = [str(Path(env["JAVA_HOME"]) / "bin" / tool),
               f"{prefix}-XX:ActiveProcessorCount=2", f"{prefix}-Xmx2g",
               f"{prefix}-Duser.home={env['HOME']}", f"{prefix}-Djava.io.tmpdir={work}", *args]
    try:
        result = subprocess.run(command, cwd=work, env=env, timeout=300, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        raise Blocked(f"{stage} timed out") from None
    except OSError:
        raise Blocked(f"{stage} unavailable") from None
    if result.returncode:
        raise Blocked(f"{stage} failed")


def compare_splits(reference, candidate, *, bundletool, expected_package, expected_version_code,
                   expected_abis, env):
    """Count matched APK pairs across both devices. No install or Play signing."""
    if (not isinstance(expected_package, str) or not expected_package
            or type(expected_version_code) is not int or expected_version_code < 1):
        raise Blocked("missing split package or version code")
    no_native = isinstance(expected_abis, (list, tuple, set, frozenset)) and not expected_abis
    if not no_native and expected_abis is not None:
        abis = normalize_expected_abis(expected_abis)
        if any(abi not in abis for abi, _, _ in DEVICES):
            raise Blocked("expected ABIs do not cover both split devices")
    try:
        with tempfile.TemporaryDirectory(prefix="homesafe-splits-", dir=env.get("TMPDIR")) as directory:
            work = Path(directory).absolute()
            clean = _environment(work, env)
            jar = work / "bundletool.jar"
            _pin_tool(bundletool, jar)

            # One disposable identity for both sides. The password is public.
            key = work / "test.p12"
            _run(work, clean, "keytool", [
                "-genkeypair", "-keystore", str(key), "-storetype", "PKCS12",
                "-alias", "test", "-keyalg", "RSA", "-keysize", "2048",
                "-storepass", "android", "-keypass", "android", "-dname", "CN=Test",
                "-validity", "30", "-noprompt",
            ], "split test key generation")

            count = 0
            for abi, sdk, locales in DEVICES:
                spec = work / f"{abi}.json"
                spec.write_text(json.dumps({
                    "supportedAbis": [abi], "sdkVersion": sdk,
                    "screenDensity": 480, "supportedLocales": locales,
                }))
                outputs = []
                for side, bundle in (("reference", reference), ("candidate", candidate)):
                    output = work / f"{side}-{abi}.apks"
                    _run(work, clean, "java", [
                        "-jar", str(jar), "build-apks", "--max-threads=2", f"--bundle={Path(bundle).absolute()}",
                        f"--output={output}", f"--device-spec={spec}", f"--ks={key}",
                        "--ks-key-alias=test", "--ks-pass=pass:android", "--key-pass=pass:android",
                    ], f"{side} split generation")
                    if not output.is_file() or not output.stat().st_size:
                        raise Blocked(f"{side} split archive missing or empty")
                    outputs.append(output)
                matched = compare_archives(*outputs, abi=None if no_native else abi,
                                           expected_package=expected_package,
                                           expected_version_code=expected_version_code, env=clean,
                                           required_locales=locales if expected_package == HOMESAFE_PACKAGE else ())
                if type(matched) is not int or matched < 1:
                    raise Blocked("no matched split APKs")
                count += matched
            return {"devices": len(DEVICES), "apks": count}
    except (OSError, ValueError, TypeError):
        raise Blocked("split verification input or workspace failure") from None
