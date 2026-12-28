"""Build a pinned WebAssembly generator and verify its output in a real signed APK."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from zipfile import ZipFile

from aidl_apt import tandoor, sha256
from kapt import write

# Restoring generated files is part of what this checks.
os.environ["TANDOOR_CACHE"] = "on"


def tool(root):
    src = write(root, "tool.c", r"""
#define HOST(name) __attribute__((import_module("tandoor"), import_name(#name)))
HOST(count) int count(int kind);
HOST(read) int read(int kind, int i, int offset, char *dst, int capacity);
HOST(emit) void emit(int i, char *data, int size);
char buffer[32768];
int run(void) {
    char mode;
    if (read(2, 0, 0, &mode, 1) != 1) return 1;
    if (mode == 'x') emit(9, buffer, 1);
    if (mode == 'l') { for (;;) __asm__ volatile(""); }
    if (mode == 'f') return 23;
    if (mode == 'm') return 0;
    if (mode == 'd') { emit(0, buffer, 1); emit(0, buffer, 1); }
    if (mode == 'p') {
        int len = read(1, 0, 0, buffer, 2);
        return len < 1000 || buffer[0] != 'P' || buffer[1] != 'K';
    }
    if (count(1) != count(3)) return 2;
    for (int i = 0; i < count(1); ++i) {
        int len = read(1, i, 0, buffer, sizeof(buffer));
        if (len > sizeof(buffer)) return 3;
        emit(i, buffer, len);
    }
    return 0;
}
""")
    rust = Path(subprocess.check_output(["rustc", "--print", "target-libdir"], text=True).strip())
    clang = os.getenv("CLANG") or next((p for p in ["/opt/homebrew/opt/llvm/bin/clang", shutil.which("clang")]
                                       if p and Path(p).is_file()), "clang")
    subprocess.run([clang, "--target=wasm32", "-Oz", "-c", src, "-o", "step.o"], cwd=root, check=True)
    wasm = root / "app/tool.wasm"
    wasm.parent.mkdir()
    subprocess.run([rust.parent / "bin/rust-lld", "-flavor", "wasm", "--no-entry", "--export=run",
                    "--allow-undefined", "step.o", "-o", wasm], cwd=root, check=True)
    return wasm


def check(root):
    wasm = tool(root)
    write(root, "tandoor.xdl", '''project {
  name "steps"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaultVariant "debug"
}''')
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/input/source", "package demo; public class FromStep { public static int n() { return Other.n(); } }")
    write(root, "app/input/res", '<resources><string name="title">Tandoor</string></resources>')
    source = write(root, "Other.java", "package demo; public class Other { public static int n() { return 7; } }")
    subprocess.run(["javac", "--release", "11", "-d", root / "app/input/bin", source], check=True)
    asset = write(root, "app/input/assets/config", "one")
    pin = sha256(wasm)

    def step(name, attach, path, output, mode="c"):
        cache = "cache true, " if name == "assets" else ""
        return f'{name}: {{ tool "tool.wasm", sha256 "{pin}", attach "{attach}", {cache}args ["{mode}"], inputs [{path}], outputs [{output}] }}'

    config = write(root, "app/tandoor.xdl", '''androidApplication {
  namespace "demo.steps"
  applicationId "demo.steps"
  compileSdk 36
  minSdk 24
  targetSdk 36
  versionCode 1
  versionName "1"
  steps [
''' + ",\n".join([
        step("src", "generatedSources", '"input/source"', '"demo/FromStep.java"'),
        step("strings", "generatedResources", '"input/res"', '"values/strings.xml"'),
        step("assets", "generatedAssets", '"input/assets"', '"config"'),
        step("binary", "classes", '"input/bin"', '"demo/Other.class"'),
        step("verify", "apkCheck", "", "", "p"),
    ]) + "\n  ]\n}\n")
    text = config.read_text()
    write(root, "app/src/main/kotlin/Use.kt", "package demo; fun n() = FromStep.n() + Other.n() + demo.steps.R.string.title")
    cold = tandoor(root, "build", "--once")
    apk = root / cold["apk"]
    original = sha256(apk)
    assert cold["signed"] and ZipFile(apk).read("assets/config") == b"one"
    flags = ("build", "--locked", "--offline", "--once")
    assert not tandoor(root, *flags)["steps"]
    # The input paths are relative. A different checkout must be able to
    # restore just the opted-in generator, keeping all other outputs fresh.
    with tempfile.TemporaryDirectory() as tmp:
        other = Path(tmp).resolve() / "project"
        shutil.copytree(root, other, ignore=shutil.ignore_patterns(".tandoor"))
        restored = tandoor(other, *flags)
        hits = [s["step"] for s in restored["steps"] if s["why"] == "restored verified generator outputs"]
        assert hits == [":app step assets"], restored
        assert sha256(other / restored["apk"]) == original
    cache = Path(os.environ["TANDOOR_STORE"]) / "actions"
    # The entry says what kind of action it is, and names its bytes.
    entry = next(p for p in cache.glob("ac/*/*") if p.read_text().splitlines()[1].startswith("wasm "))
    blob = entry.read_text().splitlines()[1].split()[1]
    (cache / "cas" / blob[:2] / blob).write_bytes(b"corrupt")
    (root / ".tandoor/debug/app/steps/assets/config").unlink()
    recovered = tandoor(root, *flags)
    assert sha256(apk) == original
    assert any(s["step"] == ":app step assets" and "restored" not in s["why"] for s in recovered["steps"])
    asset.write_text("two")
    edited = tandoor(root, *flags)
    assert {s["step"] for s in edited["steps"] if " step " in s["step"]} == {":app step assets", ":app step verify"}
    digest = sha256(apk)
    assert digest != original and ZipFile(apk).read("assets/config") == b"two"
    out = root / ".tandoor/debug/app/steps/assets"
    (out / "config").write_text("bad")
    (out / "extra").touch()
    tandoor(root, *flags)
    assert (out / "config").read_text() == "two" and not (out / "extra").exists() and sha256(apk) == digest
    shutil.rmtree(root / ".tandoor/debug")
    shutil.rmtree(cache)
    tandoor(root, *flags)
    assert sha256(apk) == digest
    asset.write_text("one")
    tandoor(root, *flags)
    assert sha256(apk) == original
    for mode, reason in [("x", "undeclared output"), ("m", "missing output"),
                         ("l", "fuel"), ("d", "duplicate output"), ("f", "tool returned 23")]:
        config.write_text(text.replace('args ["c"]', f'args ["{mode}"]', 1))
        failure = tandoor(root, *flags, ok=False)
        assert reason in str(failure), failure
    config.write_text(text.replace('args ["p"]', 'args ["f"]'))
    assert "tool returned 23" in str(tandoor(root, *flags, ok=False))
    config.write_text(text.replace('outputs ["config"]', 'outputs ["../config"]'))
    assert "relative output" in str(tandoor(root, *flags, ok=False))
    config.write_text(text)
    link = asset.parent / "leak"
    link.symlink_to(source)
    assert "regular file" in str(tandoor(root, *flags, ok=False))
    link.unlink()
    outputs = out.parent
    shutil.rmtree(outputs)
    external = root / "external"
    external.mkdir()
    outputs.symlink_to(external, target_is_directory=True)
    assert "symbolic link in step output" in str(tandoor(root, *flags, ok=False))
    assert not list(external.iterdir())
    outputs.unlink()
    wasm.write_bytes(wasm.read_bytes() + b"x")
    assert "SHA-256 mismatch" in str(tandoor(root, *flags, ok=False))
    print("All five attachments, cold, offline, edit, clean, undo, tamper and refusal checks passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder).resolve()
        # Keep corruption tests away from the user's store. Reuse only the
        # downloaded files, which the fixture never modifies.
        store = work / "store"
        store.mkdir()
        downloads = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor")) / "files"
        if downloads.is_dir():
            (store / "files").symlink_to(downloads.resolve(), target_is_directory=True)
        os.environ["TANDOOR_STORE"] = str(store)
        os.environ.pop("TANDOOR_OUT", None)
        project = work / "project"
        project.mkdir()
        check(project)
