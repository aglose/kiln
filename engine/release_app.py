"""The steps of .github/workflows/release-app.yml: a clean unsigned bundle, its way to the signing job, and what signing may change.

No step here gets the upload key. Signing is a step of the workflow.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from zipfile import ZipFile

# What jarsigner adds. An app bundle has nothing else at this place: META-INF of the app is in base/root.
SIGNATURE = re.compile(r"META-INF/(MANIFEST\.MF|[^/]+\.(SF|RSA|DSA|EC))", re.I)


def env(name):
    return os.environ.get(name, "").strip()


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
        for name, value in values.items():
            f.write(f"{name.replace('_', '-')}={value}\n")


def sha256(path):
    if path.is_symlink() or not path.is_file() or not path.stat().st_size:
        sys.exit(f"{path.name} is not an ordinary file with something in it")
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def tandoor(project, variables, *args):
    r = subprocess.run([env("TANDOOR") or "tandoor", *args], cwd=project, env=variables, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    try:
        report = json.loads(r.stdout)
    except ValueError:
        report = {}
    if r.returncode or report.get("ok") is False:
        sys.exit(f"tandoor {args[0]} failed\n{r.stdout[-4000:]}")
    return report


def signing_variables(project, variables, module):
    """The names of the variables that the build file takes a key from, by what each is for."""
    values = tandoor(project, variables, "show", module, "--json")["values"]
    found = (re.fullmatch(r'signing\[".+"\]\.(storeFile|storePassword|keyAlias|keyPassword)\.env', item["path"]) for item in values)
    return {item["value"]: m[1] for item, m in zip(values, found) if m}


def throwaway(folder):
    """A key that exists for this build alone, for a model that asks for one."""
    password, store = os.urandom(16).hex(), folder / "throwaway.p12"
    subprocess.run([str(Path(env("JAVA_HOME")) / "bin/keytool"), "-genkeypair", "-keystore", str(store), "-storetype", "PKCS12",
                    "-storepass:env", "THROWAWAY", "-alias", "throwaway", "-keyalg", "RSA", "-keysize", "2048", "-validity", "2",
                    "-dname", "CN=Throwaway"], check=True, env=dict(os.environ, THROWAWAY=password), stderr=subprocess.DEVNULL)
    return dict(storeFile=str(store), storePassword=password, keyAlias="throwaway", keyPassword=password)


def unsigned(source, target):
    shutil.copyfile(source, target)
    with ZipFile(target) as z:
        names = [name for name in z.namelist() if SIGNATURE.fullmatch(name)]
    if names:
        # zip leaves the bytes of all other entries as they are.
        subprocess.run(["zip", "-qd", str(target), *names], check=True)
    payload(target, signed=False)


def payload(bundle, signed):
    """The digest of every entry that is not a signature. An entry that is there twice could hide another one."""
    with ZipFile(bundle) as z:
        names, found = z.namelist(), {}
        if len(names) != len(set(names)):
            sys.exit(f"{Path(bundle).name} has two entries with one name")
        for name in names:
            if SIGNATURE.fullmatch(name):
                if not signed:
                    sys.exit(f"{Path(bundle).name} has a signature")
                continue
            with z.open(name) as f:
                found[name] = hashlib.file_digest(f, "sha256").hexdigest()
    if not found:
        sys.exit(f"{Path(bundle).name} is empty")
    return found


def build():
    project, module = Path(env("PROJECT")).resolve(strict=True), env("MODULE")
    if not module.startswith(":"):
        sys.exit("module names the application, such as :app")
    if os.path.lexists(project / ".tandoor"):
        sys.exit("there are outputs of an earlier build. A release starts from a fresh checkout")
    scratch = Path(tempfile.mkdtemp(prefix="tandoor-release-", dir=env("RUNNER_TEMP")))
    # Whatever an earlier step put into a store, this build does not see it: it compiles everything.
    variables = {k: v for k, v in os.environ.items() if not k.startswith("TANDOOR_REMOTE_CACHE_") and k != "TANDOOR_OUT"}
    variables.update(TANDOOR_STORE=str(scratch / "store"), TANDOOR_CACHE="off", ANDROID_USER_HOME=str(scratch / "android"))
    (scratch / "android").mkdir()
    names = signing_variables(project, variables, module)
    if held := sorted(name for name in names if name in os.environ):
        sys.exit(f"this job has {', '.join(held)}. The job that builds must not have the upload key: give it to the signing job alone")
    options = ["--bundle", "--locked", "--once", "--json"]
    commands = subprocess.run([env("TANDOOR") or "tandoor", "help"], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if "[--unsigned]" in commands.stdout:
        options.append("--unsigned")
    elif names:
        # An engine without that option wants the key that the build file names. So it gets one, whose signature is then removed.
        key = throwaway(scratch)
        variables.update({name: key[part] for name, part in names.items()})
    report = tandoor(project, variables, "build", module, "--variant", env("VARIANT"), *options)
    if any(step["why"].startswith("restored") for step in report["steps"]):
        sys.exit("a step was restored and not run. A release compiles everything")
    made = project / report["bundle"]
    folder = scratch / "handoff"
    folder.mkdir()
    unsigned(made, folder / "unsigned.aab")
    mapping = made.parent / "mapping.txt"
    if mapping.is_file():
        shutil.copyfile(mapping, folder / "mapping.txt")
    shutil.rmtree(scratch / "store", ignore_errors=True)
    (scratch / "throwaway.p12").unlink(missing_ok=True)
    digest = sha256(folder / "unsigned.aab")
    print(f"Unsigned bundle, SHA-256 {digest}. {len(report['steps'])} steps ran, none was restored.")
    output(folder=folder, bundle=folder / "unsigned.aab", sha256=digest, name=re.sub("[^A-Za-z0-9]+", "-", module + "-" + env("VARIANT")).strip("-"),
           mapping=folder / "mapping.txt" if mapping.is_file() else "", mapping_sha256=sha256(folder / "mapping.txt") if mapping.is_file() else "")


def expect():
    if not re.fullmatch("[1-9][0-9]*", env("ARTIFACT_ID")):
        sys.exit("artifact-id is an output of the build job. Without it, any bundle could be taken")
    shutil.rmtree(Path(env("RUNNER_TEMP")) / "tandoor-release", ignore_errors=True)


def receive():
    folder = Path(env("RUNNER_TEMP")) / "tandoor-release"
    wanted = {"unsigned.aab": env("SHA256"), **({"mapping.txt": env("MAPPING_SHA256")} if env("MAPPING_SHA256") else {})}
    if any(not re.fullmatch("[0-9a-f]{64}", digest) for digest in wanted.values()):
        sys.exit("sha256 and mapping-sha256 are outputs of the build job")
    got = {path.name for path in folder.iterdir()}
    if got != wanted.keys():
        sys.exit(f"expected {sorted(wanted)}, but the build job handed over {sorted(got)}")
    for name, digest in wanted.items():
        if sha256(folder / name) != digest:
            sys.exit(f"{name} is not the file that the build job made")
    payload(folder / "unsigned.aab", signed=False)
    print("The bundle is the one that the build job made.")
    output(bundle=folder / "unsigned.aab", mapping=folder / "mapping.txt" if "mapping.txt" in wanted else "")


def check():
    pin = re.sub("[: ]", "", env("CERTIFICATE")).lower()
    if not re.fullmatch("[0-9a-f]{64}", pin):
        sys.exit("certificate-sha256 is the SHA-256 of the upload certificate")
    signed = Path(env("SIGNED"))
    if payload(env("BUNDLE"), signed=False) != payload(signed, signed=True):
        sys.exit("signing changed more than the signature")

    def java(name, *args):
        return subprocess.run([shutil.which(name, path=os.path.join(env("JAVA_HOME"), "bin")) or name, "-J-Duser.language=en", *args, str(signed)],
                              check=True, stdout=subprocess.PIPE, text=True).stdout
    # jarsigner is content with a file that has no signature, so its answer counts and not its status.
    if not re.search(r"^jar verified\.", java("jarsigner", "-verify"), re.M):
        sys.exit("the signature is not valid")
    # Several certificates of one signer are its chain. A bundle for Play has one signer with one certificate.
    found = re.findall(r"SHA-?256: ((?:[0-9A-F]{2}:){31}[0-9A-F]{2})", java("keytool", "-printcert", "-jarfile"))
    if [f.replace(":", "").lower() for f in found] != [pin]:
        sys.exit("the bundle is not signed with the upload certificate, and with nothing else")
    digest = sha256(signed)
    print(f"Signed with the upload certificate, and nothing else changed. SHA-256 {digest}")
    output(sha256=digest)


if __name__ == "__main__":
    modes = {"build": build, "expect": expect, "receive": receive, "check": check}
    if len(sys.argv) != 2 or sys.argv[1] not in modes:
        sys.exit("mode is build, receive or check")
    modes[sys.argv[1]]()
