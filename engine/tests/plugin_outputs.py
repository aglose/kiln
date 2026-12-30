"""Third-party compiler plugins and the action cache: only one that declares its outputs is restored, with those outputs."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import sha256, tandoor_bin, tandoor_env
from kapt import write

KOTLIN = "2.5.0"
RESTORED = "restored from the action cache"
ID = "sample.report"
# Writes a report that depends on its options and on a file that one of them names, and nothing else.
PLUGIN = """package sample.report;
import java.nio.file.*;
import java.util.*;
import org.jetbrains.kotlin.compiler.plugin.*;
import org.jetbrains.kotlin.config.*;
public final class Report {
    static final CompilerConfigurationKey<Map<String, String>> KEY = new CompilerConfigurationKey<>("report");
    public static final class Options implements CommandLineProcessor {
        public String getPluginId() { return "sample.report"; }
        // The compiler asks twice and compares the options themselves.
        private final List<AbstractCliOption> all = new ArrayList<>();
        public Options() { for (var name : List.of("label", "conf", "reportDir", "tell")) all.add(new CliOption(name, "<text>", name, false, false)); }
        public Collection<AbstractCliOption> getPluginOptions() { return all; }
        public void processOption(AbstractCliOption option, String value, CompilerConfiguration to) {
            to.put(KEY, option.getOptionName(), value);
        }
    }
    public static final class Registrar extends CompilerPluginRegistrar {
        public String getPluginId() { return "sample.report"; }
        public boolean getSupportsK2() { return true; }
        public void registerExtensions(ExtensionStorage storage, CompilerConfiguration from) {
            try {
                var map = from.getMap(KEY); var dir = Path.of(map.get("reportDir")); Files.createDirectories(dir.resolve("deep"));
                Files.writeString(dir.resolve("deep/report.txt"), "VERSION " + map.get("label") + " " + (map.containsKey("conf") ? Files.readString(Path.of(map.get("conf"))) : ""));
                if (map.containsKey("tell")) Files.writeString(dir.resolve("where.txt"), dir.toString());
                Files.write(dir.resolve("bytes"), new byte[] { 0, -1, 13, 10 });
            } catch (java.io.IOException e) { throw new java.io.UncheckedIOException(e); }
        }
    }
}
"""


def plugin(folder, compiler, version):
    """A plugin jar with the same bytes for the same version."""
    source = write(folder, "Report.java", PLUGIN.replace("VERSION", version))
    classes = folder / f"classes-{version}"
    javac = Path(os.environ["JAVA_HOME"]) / "bin/javac"
    subprocess.run([str(javac), "--release", "17", "-nowarn", "-cp", os.pathsep.join(map(str, compiler)), "-d", str(classes), str(source)], check=True)
    jar = folder / f"{version}.jar"
    with ZipFile(jar, "w") as out:
        for f in sorted(classes.rglob("*.class")):
            out.write(f, f.relative_to(classes))
        for service, name in (("CommandLineProcessor", "Options"), ("CompilerPluginRegistrar", "Registrar")):
            out.writestr(f"META-INF/services/org.jetbrains.kotlin.compiler.plugin.{service}", f"sample.report.Report${name}")
    return jar


class Work:
    def __init__(self, folder):
        self.folder, self.count = folder, 0
        shared = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor")) / "files"
        self.store = folder / "store"
        self.store.mkdir()
        if shared.is_dir():
            (self.store / "files").symlink_to(shared.resolve(), target_is_directory=True)
        self.source = folder / "source"
        write(self.source, "tandoor.xdl", f'project {{ name "plugged", tools {{ kotlin "{KOTLIN}" }} }}')
        write(self.source, "core/src/main/kotlin/Core.kt", "package sample\nclass Core { fun number() = 7 }\n")
        write(self.source, "core/conf.txt", "one")
        write(self.source, "core/tandoor.xdl", "jvmLibrary { java 17 }")

    def run(self, root, *args, ok=True, **env):
        done = subprocess.run([tandoor_bin(), *args, "--json"], cwd=root, text=True, capture_output=True,
                              env=tandoor_env({"TANDOOR_STORE": str(self.store), **env}))
        assert (done.returncode == 0) == ok, (args, done.stdout, done.stderr)
        # `lock` has nothing to report.
        return json.loads(done.stdout) if args[0] == "build" else None

    def declare(self, options, outputs, jar):
        shutil.copyfile(jar, self.source / "core/report.jar")
        given = "" if outputs is None else f", outputs {json.dumps(outputs)}"
        write(self.source, "core/tandoor.xdl", f'jvmLibrary {{ java 17, compilerPlugins [{{ id "{ID}", jar "report.jar", options {json.dumps(options)}{given} }}] }}')
        self.run(self.source, "lock")

    def build(self, root, **env):
        report = self.run(root, "build", ":core", "--once", "--locked", "--offline", **env)
        why = {s["step"]: s["why"] for s in report["steps"]}.get(":core kotlin")
        return why, sha256(root / report["jar"])

    def fresh(self, **env):
        """A new checkout elsewhere on a new machine: of the store only the downloads, the worker and the actions are left."""
        self.count += 1
        root = self.folder / ("x" * self.count) / "checkout"
        shutil.copytree(self.source, root, ignore=shutil.ignore_patterns(".tandoor"))
        for part in self.store.iterdir():
            if part.name not in ("files", "actions", "worker", "metadata"):
                shutil.rmtree(part)
        why, jar = self.build(root, **env)
        return root, why, jar

    def kotlin(self):
        """How many results of Kotlin the action cache has."""
        return sum(p.read_bytes().split(b"\n", 2)[1].startswith(b"kotlin ") for p in (self.store / "actions/ac").glob("*/*"))


def made(root):
    """Classes and what the plugin wrote."""
    at = root / ".tandoor/main/core"
    return {str(p.relative_to(at)): p.read_bytes() for part in ("kotlin", "plugins") for p in sorted((at / part).rglob("*")) if p.is_file()}


def check(folder):
    w = Work(folder)
    w.run(w.source, "lock")
    w.run(w.source, "build", ":core", "--once")
    compiler = sorted(p for p in (w.store / "files").glob(f"*/kotlin-*-{KOTLIN}.jar"))
    assert compiler
    one, two = plugin(folder, compiler, "one"), plugin(folder, compiler, "two")
    report = f"plugins/{ID}/reportDir/deep/report.txt"
    options = ["label=a", "conf=core/conf.txt"]

    def new(expected):
        """A build that nothing may be restored for, another that restores it, and one without the cache agree."""
        first, why, jar = w.fresh()
        assert why != RESTORED, why
        second, why, again = w.fresh()
        assert why == RESTORED, why
        plain, why, wanted = w.fresh(TANDOOR_CACHE="off")
        assert why != RESTORED and jar == again == wanted
        assert made(first) == made(second) == made(plain) and made(second)[report] == expected.encode()
        assert made(second)[f"plugins/{ID}/reportDir/bytes"] == b"\0\xff\r\n"
        return second

    w.declare(options, ["reportDir"], one)
    root = new("one a one")
    assert w.build(root)[0] is None, "an unchanged build ran Kotlin"
    # What a plugin wrote comes back if somebody removes it.
    shutil.rmtree(root / ".tandoor/main/core/plugins")
    assert w.build(root)[0] == RESTORED and made(root)[report] == b"one a one"
    # The file that an option names, also without any other change, in the same tree and in a new one.
    write(root, "core/conf.txt", "two")
    assert w.build(root)[0] not in (None, RESTORED) and made(root)[report] == b"one a two"
    write(w.source, "core/conf.txt", "two")
    assert w.fresh()[1] == RESTORED
    write(w.source, "core/conf.txt", "three")
    new("one a three")
    # An option, and the plugin itself.
    w.declare(["label=b", "conf=core/conf.txt"], ["reportDir"], one)
    new("one b three")
    w.declare(["label=b", "conf=core/conf.txt"], ["reportDir"], two)
    new("two b three")

    def never(options, outputs, jar=one):
        w.declare(options, outputs, jar)
        before = w.kotlin()
        roots = [w.fresh() for _ in range(2)]
        assert all(why != RESTORED for _, why, _ in roots), roots
        assert w.kotlin() == before, "a result was kept"
        return [r[0] for r in roots]

    # Nobody said what this plugin writes, so nothing is kept, whether an option shows it or not.
    outside = folder / "outside"
    for root in never(["label=a", f"reportDir={outside}"], None):
        assert not (root / ".tandoor/main/core/plugins").exists()
        assert (outside / "deep/report.txt").read_bytes() == b"one a "
    never(["label=a", "reportDir=reports"], None)
    # Declared, but it may read more than the key can hold, or its report names a folder of this machine.
    never(["label=a/b"], ["reportDir"])
    never([f"label={folder}"], ["reportDir"])
    never(["label=a", "tell=yes"], ["reportDir"])
    # Declared and yet writing where an option of its own points outside.
    never(["label=a", f"tell={outside}"], ["reportDir"])
    # The declaration goes, and its folder with it.
    w.declare(["label=a"], ["reportDir"], one)
    root, _, _ = w.fresh()
    write(root, "core/tandoor.xdl", "jvmLibrary { java 17 }")
    w.run(root, "lock")
    assert w.build(root)[0] and not (root / ".tandoor/main/core/plugins").exists()
    print("Declared plugin outputs are restored byte for byte, and undeclared ones are never kept.")


if __name__ == "__main__":
    os.environ["CI"] = "1"
    os.environ.update(TANDOOR_THREADS="4", TANDOOR_HEAP="1g", TANDOOR_CACHE="on")
    with TemporaryDirectory() as tmp:
        check(Path(tmp).resolve())
