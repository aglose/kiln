"""Run 'seed DIR' and then 'verify DIR' on separate machines with the same SDK and JDK."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(data, encoding="utf-8")


def project(root):
    """Twenty features, each using nine independent Android libraries."""
    example = Path(__file__).resolve().parents[1] / "example"
    shutil.copyfile(example / "tandoor.xdl", root / "tandoor.xdl")
    shutil.copytree(example / "gradle", root / "gradle")
    for n in range(200):
        module = root / f"lib{n}"
        name = f"scale.lib{n}"
        source = module / "src/main"
        write(source / "res/values/labels.xml",
              f'<resources><string name="label_{n}">Item {n}</string></resources>')
        deps = ""
        if n % 10:
            write(source / f"java/Item{n}.java", f"""package {name};
public class Item{n} {{
    public static int value() {{ return {n}; }}
}}
""")
        else:
            leaves = range(n + 1, n + 10)
            refs = ", ".join(f":projects.lib{i}" for i in leaves)
            deps = f"dependencies {{ implementation [{refs}] }}"
            total = " + ".join(f"scale.lib{i}.Item{i}.value()" for i in leaves)
            write(source / f"kotlin/Feature{n}.kt",
                  f"package {name}\nobject Feature{n} {{ fun value(): Int = {total} }}\n")
        write(module / "tandoor.xdl", f'androidLibrary {{ namespace "{name}"\n  {deps}\n}}\n')
    features = range(0, 200, 10)
    refs = ", ".join(f":projects.lib{i}" for i in features)
    total = " + ".join(f"scale.lib{i}.Feature{i}.value()" for i in features)
    write(root / "app/tandoor.xdl", f"""androidApplication {{
  namespace "scale.app"
  applicationId "scale.app"
  versionName "1"
  versionCode 1
  targetSdk 36
  buildTypes [debug: {{ unsigned true }}]
  dependencies {{ implementation [{refs}] }}
}}
""")
    write(root / "app/src/main/AndroidManifest.xml",
          '<manifest xmlns:android="http://schemas.android.com/apk/res/android">'
          '<application android:name=".App"/></manifest>')
    write(root / "app/src/main/kotlin/App.kt",
          f"package scale.app\nclass App : android.app.Application() {{ fun sum(): Int = {total} }}\n")


def build(root, label, *flags):
    start = time.monotonic()
    result = subprocess.run(["tandoor", "build", "--once", "--steps", "--json", *flags],
                            cwd=root, stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise RuntimeError(result.stdout[:4000])
    report = json.loads(result.stdout)
    steps = [s["step"] for s in report["steps"]]
    assert report["ok"] and not report["signed"]
    # The seed starts empty and the transfer contains only this project's
    # conversions. Even a no-op build should see the same library keys.
    store = Path(os.environ["TANDOOR_STORE"]) / "dex"
    keys = sorted(p.name for p in store.iterdir() if p.is_dir())
    assert keys and report["libraryDexKeys"] == keys
    misses = sum(name.endswith(" dex") and not name.startswith(":") for name in steps)
    print(f"{label} reused {len(keys) - misses}/{len(keys)} external dex conversions")
    apk = Path(report["apk"])
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()
    print(f"{label}  {len(steps)} steps  {time.monotonic()-start:.1f}s  {digest}", flush=True)
    return digest, steps


def run(root, transfer, seed):
    project(root)
    store = transfer / "store"
    lock = transfer / "tandoor.lock"
    checksum = transfer / "apk.sha256"
    os.environ.update(TANDOOR_STORE=str(store), GRADLE_USER_HOME=str(root / "empty-gradle"),
                      TANDOOR_OUT=str(root / ".tandoor"))
    if seed:
        assert not store.exists(), "seed must start with an empty store"
        digest, steps = build(root, "cold")
        assert any(s.endswith(" dex") and not s.startswith(":") for s in steps), steps[:20]
        assert len([s for s in steps if s.endswith(" kotlin")]) == 21
        shutil.copyfile(root / "tandoor.lock", lock)
        checksum.write_text(digest)
        return

    shutil.copyfile(lock, root / "tandoor.lock")
    flags = ["--locked", "--offline"]
    digest, steps = build(root, "restored", *flags)
    assert digest == checksum.read_text(), "APK differs between machines"
    misses = [s for s in steps if s.endswith(" dex") and not s.startswith(":")]
    assert not misses, misses
    assert build(root, "unchanged", *flags) == (digest, [])
    leaf = root / "lib1/src/main/java/Item1.java"
    write(leaf, leaf.read_text().replace("return 1;", "return 500;"))
    edited, steps = build(root, "edited", *flags)
    assert edited != digest and ":lib1 javac" in steps, steps
    assert not any(s.endswith(" kotlin") for s in steps), steps
    shutil.rmtree(root / ".tandoor")
    clean, _ = build(root, "clean after edit", *flags)
    assert clean == edited, "incremental APK differs from clean rebuild"
    assert (root / "tandoor.lock").read_bytes() == lock.read_bytes()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=["seed", "verify"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as workspace:
        run(Path(workspace), args.directory.resolve(), args.phase == "seed")
