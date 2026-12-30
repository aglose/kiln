"""Build HomeSafe's release bundle with a throwaway key and with --unsigned and no key, on one hosted runner.

Both must hold the same bytes apart from the signature. jarsigner then signs the unsigned one, and bundletool and the
release qualification judge it. The Firebase client is synthetic. Only counts, sizes, durations and hashes leave the runner.
"""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

import homesafe_release as release
from homesafe import run
from homesafe_bench import invoke
from unsigned import contents, sign, stored

PACKAGE = "com.meticulouscreations.homesafe"
ABIS = ("arm64-v8a", "armeabi-v7a", "x86", "x86_64")
KEY = ("ANDROID_KEYSTORE_FILE", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD")


def services():
    return json.dumps({"project_info": {"project_number": "123456789", "project_id": "synthetic"}, "client": [
        {"client_info": {"mobilesdk_app_id": f"1:123456789:android:{name}", "android_client_info": {"package_name": package}},
         "api_key": [{"current_key": f"synthetic-{name}"}]}
        for name, package in (("debug", PACKAGE + ".debug"), ("release", PACKAGE))]})


def measure(work, bundletool):
    if any(k in os.environ for k in KEY):
        raise ValueError("a key came from outside")
    bare = release.sanitized_env(work)
    bare["TANDOOR_STORE"] = os.environ["TANDOOR_STORE"]
    source, root, archive = Path("source").resolve(), work / "app", work / "source.tar"
    run(source, bare, ["git", "archive", "-o", archive, "HEAD"], "archive")
    password, store = secrets.token_hex(16), work / "throwaway.p12"
    keyed = dict(bare, **dict(zip(KEY, (str(store), password, "temp", password))))
    run(work, keyed, ["keytool", "-genkeypair", "-keystore", store, "-storepass:env", KEY[1], "-alias", "temp", "-storetype", "PKCS12",
                      "-keyalg", "RSA", "-keysize", "2048", "-dname", "CN=Release check", "-validity", "10000"], "throwaway key")
    command = [Path(os.environ["RUNNER_TEMP"]) / "harness", "build", ":androidApp", "--variant", "release", "--bundle", "--once", "--locked", "--json"]
    at, result = root / ".tandoor/release/androidApp", {}

    def clean(name, env, flags, signed):
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir()
        run(root, bare, ["tar", "-xf", archive], "unpack")
        (root / "androidApp/google-services.json").write_text(services())
        print("Building", name, flush=True)
        output, stats = invoke(root, env, [*command, *flags], name)
        report = json.loads(output)
        bundle = at / f"androidApp-release{'' if signed else '-unsigned'}.aab"
        if report.get("ok") is not True or report.get("signed") is not signed or Path(report["bundle"]) != bundle or list(at.glob("*.aab")) != [bundle]:
            raise ValueError(f"{name}: unexpected report or files")
        kept = work / name
        kept.mkdir()
        mapping, rules, seeds = release._locate_r8_reports(at, name)
        for path in filter(None, (bundle, mapping, rules, seeds)):
            shutil.copyfile(path, kept / path.name)
        result[name] = dict(**stats, bytes=bundle.stat().st_size, sha256=hashlib.sha256(bundle.read_bytes()).hexdigest(), settings=report["settings"])
        print(name, result[name], flush=True)
        return kept / bundle.name

    signed = clean("signed", keyed, [], True)
    unsigned = clean("unsigned", bare, ["--unsigned", "--offline"], False)
    (left, signature), (right, none) = stored(signed), stored(unsigned)
    if left != right or not left or none or len(signature) != 3:
        raise ValueError("the bundles differ apart from the signature")
    result["equal_entries"] = len(left)
    print(len(left), "equal entries; only the signed bundle has", len(signature), "signature files", flush=True)

    # The same tree without the flag and without a key: an error, and no new bundle.
    failed = subprocess.run([*command, "--offline"], cwd=root, env=bare, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if failed.returncode == 0 or json.loads(failed.stdout)["ok"] or [p.name for p in at.glob("*.aab")] != [unsigned.name]:
        raise ValueError("a build without a key passed")

    delivered = work / "unsigned/delivered.aab"
    sign(unsigned, delivered, dict(keyed, STORE_FILE=str(store), STORE_PASSWORD=password, KEY_ALIAS="temp", KEY_PASSWORD=password))
    if contents(delivered) != contents(signed):
        raise ValueError("signing changed the contents")
    java = str(Path(bare["JAVA_HOME"]) / "bin/java")
    run(work, bare, [java, "-Xmx2g", "-jar", bundletool, "validate", f"--bundle={delivered}"], "bundletool validate")
    cert = run(work, keyed, ["keytool", "-exportcert", "-keystore", store, "-storepass:env", KEY[1], "-alias", "temp"], "certificate")
    report = release.qualify(signed, delivered, reference_r8=signed.parent, candidate_r8=delivered.parent, expected_abis=ABIS, bundletool=bundletool,
                             expected_cert_sha256=hashlib.sha256(cert).hexdigest(), expected_package=PACKAGE, expected_version_code=1,
                             expected_version_name="1.0", env=bare)
    if report["ok"] is not True:
        raise ValueError("the release qualification refused the bundle")
    result.update(bundletool_validate=True, qualified=True, splits=report["checks"]["bundletool"])
    return result


def main(bundletool):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError("only on a hosted runner")
    with TemporaryDirectory() as temp:
        result = measure(Path(temp).resolve(), Path(bundletool).resolve())
    result.update(source=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="source", text=True).strip(), harness=os.environ["GITHUB_SHA"])
    Path("metrics.json").write_text(json.dumps(result, indent=2))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Unsigned release bundle\n{result['equal_entries']} entries have the same compressed bytes as in the signed bundle. "
              f"After jarsigner, bundletool and the release qualification accept it.", file=out)


if __name__ == "__main__":
    try:
        main(sys.argv[1])
    except Exception as error:
        # Blocked and ValueError hold only the fixed texts above and in the qualification. Never tool output.
        sys.exit(f"Failed: {type(error).__name__}: {error if type(error) is ValueError or type(error).__name__ == 'Blocked' else ''}")
