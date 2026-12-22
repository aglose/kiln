#!/usr/bin/env python3
"""End-to-end checks on a small composite build, with real Gradle. usage: tests/run.py GRADLE_FOLDER [GRADLE_FOLDER ...]   (unpacked distributions, 8.6 or later)
The main check: after Kiln ran only what it believes a change needs, a full Gradle run must find nothing left to do."""
import json, os, re, shutil, subprocess, sys, tempfile, zipfile
from pathlib import Path

KILN = Path(__file__).resolve().parent.parent / "kiln"


def w(p, s):
    p.parent.mkdir(parents=True, exist_ok=True); p.write_text(s)


def project(d, repo):
    mods = {"core": [], "util": [], "data": ["core"], "ui": ["core", "util"], "app": ["data", "ui"], "lonely": []}
    w(d / "settings.gradle", 'pluginManagement { includeBuild("build-logic") }\ndependencyResolutionManagement { repositories { maven { url = uri("%s") } } }\nincludeBuild("shared")\nrootProject.name = "toy"\ninclude %s\n[*(new File(rootDir, "found").listFiles() ?: [])].each { include ":found:" + it.name }\n' % (repo.as_uri(), ", ".join(f"':{m}'" for m in mods)))
    w(d / "build.gradle", "buildscript { repositories { maven { url = uri('%s') } }; dependencies { classpath libs.gamma } }\n" % repo.as_uri() + "tasks.register('scan') { def t = fileTree(rootDir) { include '*/src/**' }; inputs.files(t); def o = layout.buildDirectory.file('scan.txt'); outputs.file(o); doLast { o.get().asFile.text = t.files.size() } }\n")
    w(d / "gradle.properties", "org.gradle.configuration-cache=true\norg.gradle.caching=false\norg.gradle.parallel=true\norg.gradle.jvmargs=-Xmx512m\n")
    w(d / "gradle/libs.versions.toml", '[versions]\nalpha = "1"\nbeta = "1"\ngamma = "1"\nloose = "1"\n[libraries]\ngamma = { module = "x.y:gamma", version.ref = "gamma" }\nloose = { module = "x.y:loose", version.ref = "loose" }\nalpha = { module = "x.y:alpha", version.ref = "alpha" }\nbeta = { module = "x.y:beta", version.ref = "beta" }\n')
    w(d / "build-logic/settings.gradle", 'rootProject.name = "build-logic"\n'); w(d / "build-logic/build.gradle", "plugins { id 'java-gradle-plugin' }\ngradlePlugin { plugins { toy { id = 'toy.lib'; implementationClass = 'ToyPlugin' } } }\n")
    w(d / "build-logic/src/main/java/ToyPlugin.java", 'import org.gradle.api.*; import org.gradle.api.file.FileCollection;\npublic class ToyPlugin implements Plugin<Project> { public void apply(Project p) { p.getPluginManager().apply("java-library"); p.getPluginManager().apply("java-test-fixtures"); p.getDependencies().add("api", "x.y:beta"); p.getDependencies().getConstraints().add("api", "x.y:beta:1");\n FileCollection cp = p.getExtensions().getByType(org.gradle.api.tasks.SourceSetContainer.class).getByName("test").getRuntimeClasspath(); java.io.File out = p.getLayout().getBuildDirectory().file("check2.txt").get().getAsFile();\n p.getTasks().register("check2", t -> { t.getInputs().files(cp); t.getOutputs().file(out); t.doLast(new Hello(out)); }); }\n static class Hello implements Action<Task> { final java.io.File out; Hello(java.io.File f) { out = f; } public void execute(Task t) { try { java.nio.file.Files.writeString(out.toPath(), "x"); } catch (java.io.IOException e) { throw new RuntimeException(e); } System.out.println("checked"); } } }\n')
    w(d / "shared/settings.gradle", 'rootProject.name = "shared"\ninclude "text", "unused"\n'); w(d / "shared/text/build.gradle", "plugins { id 'java-library' }\ngroup = 'toy.shared'\n"); w(d / "shared/unused/build.gradle", "plugins { id 'java-library' }\ngroup = 'toy.shared'\n")
    w(d / "shared/text/src/main/java/s/Text.java", 'package s; public class Text { public static String t() { return "t"; } }\n'); w(d / "shared/unused/src/main/java/s/U.java", "package s; public class U { }\n")
    for m, deps in mods.items():
        extra = "implementation libs.alpha\n" if m == "data" else "implementation 'toy.shared:text'\n" if m == "util" else ""
        w(d / m / "build.gradle", "plugins { id 'toy.lib' }\ndependencies {\n" + "".join(f"  api project(':{x}')\n" for x in deps) + ("  testImplementation testFixtures(project(':core'))\n" if m == "ui" else "") + "  " + extra + "}\n// deps\n")
        c = m.capitalize(); calls = " + ".join([f'p.{x}.{x.capitalize()}.v()' for x in deps] + (["s.Text.t()"] if m == "util" else []) + ['"%s"' % m])
        w(d / m / f"src/main/java/p/{m}/{c}.java", f"package p.{m}; public class {c} {{ public static String v() {{ return {calls}; }} }}\n")
        w(d / m / f"src/test/java/p/{m}/{c}Check.java", f"package p.{m}; class {c}Check {{ String x = {c}.v(); }}\n")
    with open(d / "lonely/build.gradle", "a") as f:
        f.write("apply from: 'shared.gradle'\n")
    w(d / "lonely/shared.gradle", "// shared\n")
    w(d / "core/src/testFixtures/java/f/Fix.java", "package f; public class Fix { public static int n = 1; }\n"); w(d / "ui/src/test/java/p/ui/UsesFix.java", "package p.ui; class UsesFix { int n = f.Fix.n; }\n")
    w(d / "README.md", "toy\n"); w(d / "config/rules.txt", "x\n"); w(d / ".gitignore", "build/\n.gradle/\n")


def libs(repo):
    for n in ("alpha", "beta", "gamma"):
        for v in ("1", "2"):
            p = repo / f"x/y/{n}/{v}"; p.mkdir(parents=True)
            with zipfile.ZipFile(p / f"{n}-{v}.jar", "w") as z:
                z.writestr("v.txt", v)
            w(p / f"{n}-{v}.pom", f"<project><modelVersion>4.0.0</modelVersion><groupId>x.y</groupId><artifactId>{n}</artifactId><version>{v}</version></project>")


class Check:
    def __init__(self, gradle, tmp):
        self.g, self.bad, self.n = Path(gradle), [], 0
        self.t = tmp; self.p = tmp / "p"; self.repo = tmp / "repo"; libs(self.repo)
        self.env = dict(os.environ, GRADLE_USER_HOME=str(tmp / "home"), KILN_STORE=str(tmp / "store"), GRADLE_ENCRYPTION_KEY="MDEyMzQ1Njc4OWFiY2RlZg==", CI="1"); self.env.pop("GITHUB_WORKFLOW_REF", None)
        project(self.p, self.repo)
        v = re.search(r"gradle-([\d.]+)", self.g.name)[1]; self.v = tuple(map(int, v.split(".")[:2]))
        w(self.p / "gradle/wrapper/gradle-wrapper.properties", f"distributionUrl=https\\://services.gradle.org/distributions/gradle-{v}-bin.zip\n")
        w(self.p / "gradlew", f'#!/bin/sh\nexec "{self.g}/bin/gradle" "$@"\n'); (self.p / "gradlew").chmod(0o755)
        self.sh("git", "init", "-q"); self.sh("git", "add", "-A"); self.sh("git", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "base")

    def sh(self, *a, **kw):
        return subprocess.run(a, cwd=self.p, env=self.env, capture_output=True, text=True, **kw)

    def ok(self, what, cond, log=""):
        self.n += 1
        if not cond:
            self.bad.append(what); print(f"  BAD {what}\n" + "\n".join("      " + x for x in str(log).splitlines()[-25:]))

    def fresh(self):
        self.sh("git", "checkout", "-q", "-f", "."); self.sh("git", "clean", "-qffdx")

    def kiln(self, *a, tasks=("check2", "scan")):
        rep = self.t / "r.json"; rep.unlink(missing_ok=True)
        r = self.sh(sys.executable, str(KILN), "run", "--report", str(rep), *a, "--", *tasks); r.all = r.stdout + r.stderr; r.rep = json.loads(rep.read_text()) if rep.exists() else {}
        r.done = {m[1] for m in re.finditer(r"^> Task (:\S+)$", r.stdout, re.M)}; return r

    def leftover(self):
        """What a full build still has to do."""
        r = self.sh("./gradlew", "check2", "scan", "--console=plain"); self.ok("full build works", r.returncode == 0, r.stdout + r.stderr)
        return {m[1] for m in re.finditer(r"^> Task (:\S+)$", r.stdout, re.M) if not m[1].startswith(":build-logic:")}  # build logic is never skipped

    def case(self, name, edit, reused, runs=(), not_runs=(), everything=False, base="HEAD"):
        """Everything is built; then the edit; then Kiln; then a full build must find nothing to do."""
        self.fresh(); self.sh("./gradlew", "check2", "scan"); shutil.rmtree(self.p / ".gradle/configuration-cache", ignore_errors=True); shutil.rmtree(self.p / ".gradle/kiln", ignore_errors=True)
        edit(); r = self.kiln("--base", base)
        self.ok(name + ": works", r.returncode == 0, r.all); self.ok(name + f": setup reused = {reused}", r.rep.get("reused", None) == reused, r.all)
        for t in runs:
            self.ok(f"{name}: runs {t}", t in r.done, r.all)
        for t in not_runs:
            self.ok(f"{name}: leaves {t}", t not in r.done and f"> Task {t} SKIPPED" in r.stdout, r.all)
        self.ok(name + f": everything = {everything}", bool(r.rep.get("everything_because")) == everything, r.all)
        left = self.leftover(); self.ok(name + f": nothing left to do {sorted(left) or str()}", not left, r.all)
        return r

    def add(self, f, s):
        with open(self.p / f, "a") as h:
            h.write(s)

    def sub(self, f, a, b):
        p = self.p / f; s = p.read_text(); assert a in s, (f, a); p.write_text(s.replace(a, b))

    def all(self):
        r = self.kiln("--save"); self.ok("save", r.returncode == 0 and "setup saved" in r.all, r.all)
        J = "public class New { }\n"
        self.case("source", lambda: self.sub("data/src/main/java/p/data/Data.java", '"data"', '"data!"'), True, runs=[":data:compileJava"], not_runs=[":lonely:compileJava", ":lonely:check2", ":ui:check2"])
        self.case("source, seen by the root project's task", lambda: w(self.p / "lonely/src/main/java/p/lonely/New.java", "package p.lonely; " + J), True, runs=[":scan", ":lonely:compileJava"], not_runs=[":app:check2"])
        self.case("shared source", lambda: self.sub("core/src/main/java/p/core/Core.java", '"core"', '"core!"; } public static String w() { return "w"'), True, runs=[":core:compileJava", ":app:check2", ":ui:check2", ":data:check2"], not_runs=[":lonely:check2"])
        self.case("test only", lambda: self.add("core/src/test/java/p/core/CoreCheck.java", "class More { }\n"), True, runs=[":core:compileTestJava"], not_runs=[":app:check2", ":ui:check2"])
        def both():
            self.sub("util/src/main/java/p/util/Util.java", '"util"', '"util!"'); self.add("ui/src/test/java/p/ui/UiCheck.java", "class More { }\n")
        self.case("a real change below a module where only a test changed", both, True, runs=[":ui:check2", ":app:check2"], not_runs=[":data:check2"])
        self.case("test fixtures", lambda: self.sub("core/src/testFixtures/java/f/Fix.java", "n = 1;", "n = 1; public static int m = 2;"), True, runs=[":core:compileTestFixturesJava", ":ui:compileTestJava"], not_runs=[":lonely:check2"])
        self.case("library in another build", lambda: self.sub("shared/text/src/main/java/s/Text.java", 'return "t"; }', 'return "t"; } public static int z() { return 1; }'), True, runs=[":shared:text:compileJava", ":util:compileJava"], not_runs=[":data:check2", ":lonely:check2"])
        def move():
            (self.p / "ui/src/main/java/p/core").mkdir(parents=True); w(self.p / "core/src/main/java/p/core/X.java", "package p.core; " + J.replace("New", "X"))
        def moved():
            shutil.move(self.p / "util/src/test/java/p/util/UtilCheck.java", self.p / "lonely/src/test/java/p/lonely/UtilCheck.java"); w(self.p / "lonely/src/test/java/p/lonely/UtilCheck.java", "package p.lonely; class UtilCheck { }\n")
        self.case("file moved between modules", moved, True, runs=[":lonely:compileTestJava"], not_runs=[":data:check2"])
        self.case("new file", lambda: w(self.p / "lonely/src/main/java/p/lonely/New.java", "package p.lonely; " + J), True, runs=[":lonely:compileJava"], not_runs=[":app:check2"])
        self.case("module script, new dependency", lambda: self.sub("lonely/build.gradle", "// deps", "dependencies { implementation project(':util') }"), False, runs=[":lonely:check2"], not_runs=[":data:check2"])
        self.case("version of a library", lambda: self.sub("gradle/libs.versions.toml", 'alpha = "1"', 'alpha = "2"'), False, runs=[":data:check2"], not_runs=[":lonely:check2", ":ui:check2"])
        self.case("version of a library no module names", lambda: self.sub("gradle/libs.versions.toml", 'loose = "1"', 'loose = "2"'), False, everything=True)
        self.case("version of a library on a build script's classpath", lambda: self.sub("gradle/libs.versions.toml", 'gamma = "1"', 'gamma = "2"'), False, everything=True)
        self.case("shared script in a module's folder", lambda: self.sub("lonely/shared.gradle", "// shared", "ext.more = 1"), False, everything=True)
        self.case("module the settings script finds by itself", lambda: (w(self.p / "found/new/build.gradle", "plugins { id 'toy.lib' }\n"), w(self.p / "found/new/src/main/java/n/N.java", "package n; " + J.replace("New", "N"))), False, runs=[":found:new:compileJava"], not_runs=[":lonely:check2"])
        self.case("build logic", lambda: self.sub("build-logic/src/main/java/ToyPlugin.java", '"checked"', '"checked!"'), False, everything=True)
        self.case("file outside every module", lambda: self.add("config/rules.txt", "y\n"), True, everything=True)
        self.fresh(); r = self.kiln("--base", "HEAD"); self.ok("no change: Gradle not started", r.returncode == 0 and r.rep["gradle_started"] is False, r.all)
        self.add("README.md", "more\n"); r = self.kiln("--base", "HEAD"); self.ok("only a README: just the task of the root project runs", r.returncode == 0 and ":lonely:check2" not in r.done and "SKIPPED" in r.stdout, r.all)
        r = self.kiln("--save", tasks=("check2",)); self.sh("git", "clean", "-qffdx"); r = self.kiln("--base", "HEAD", tasks=("check2",)); self.ok("only a README, no root task: Gradle not started", r.returncode == 0 and r.rep["gradle_started"] is False, r.all)
        self.sub("lonely/build.gradle", "// deps", "// deps!"); self.sh("git", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qam", "main moves on"); self.add("README.md", "more\n")
        r = self.kiln("--base", "HEAD", tasks=("check2",)); self.ok("saved graph older than the branch: Gradle is asked", r.returncode == 0 and r.rep["gradle_started"], r.all); a = self.sh(sys.executable, str(KILN), "affected", "--base", "HEAD", "--", "check2"); self.ok("affected says the same", a.stdout.startswith("affected"), a.stdout + a.stderr)
        self.sh("git", "reset", "-q", "--hard", "HEAD^")
        tar = next(p for p in (self.t / "store").glob("*/setup.tar") if "scan" in (p.parent / "graph.json").read_text()); good = tar.read_bytes(); tar.write_bytes(good[:len(good) // 2]); self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); r = self.kiln("--base", "HEAD"); tar.write_bytes(good)
        self.ok("damaged setup: works from scratch", r.returncode == 0 and not r.rep["restored"] and ":ui:compileJava" in r.done, r.all)
        r = self.kiln("--base", "no-such-branch"); self.ok("unknown base: everything runs", r.returncode == 0 and ":lonely:compileJava" in r.done, r.all)
        self.fresh(); self.sub("ui/src/main/java/p/ui/Ui.java", "return", "retrun"); r = self.kiln("--base", "HEAD"); self.ok("a broken change fails", r.returncode == 1 and r.rep["reused"], r.all)
        self.fresh(); self.sub("ui/src/main/java/p/ui/Ui.java", '"ui"', '"ui?"'); r = self.kiln("--base", "HEAD", "--shadow"); self.ok("shadow runs everything", r.returncode == 0 and ":lonely:compileJava" in r.done and r.rep["shadow"]["would_skip"] > 0 and not r.rep["shadow"]["failed"], r.all)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); self.sub("lonely/src/main/java/p/lonely/Lonely.java", "return", "return"); key = self.env.pop("GRADLE_ENCRYPTION_KEY"); r = self.kiln("--base", "HEAD"); self.env["GRADLE_ENCRYPTION_KEY"] = key
        self.ok("no key: works from scratch", r.returncode == 0 and not r.rep["restored"] and not r.rep["reused"], r.all)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); self.env["GRADLE_ENCRYPTION_KEY"] = "ZmVkY2JhOTg3NjU0MzIxMA=="; r = self.kiln("--base", "HEAD"); self.env["GRADLE_ENCRYPTION_KEY"] = key
        self.ok("another key: works from scratch", r.returncode == 0 and not r.rep["reused"], r.all)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); lib = self.t / "home/caches/modules-2/files-2.1/x.y"
        if lib.exists():
            shutil.move(lib, self.t / "aside"); r = self.kiln("--base", "HEAD"); self.ok("a missing download: not restored, still works", r.returncode == 0 and not r.rep["restored"], r.all); shutil.rmtree(lib, ignore_errors=True); shutil.move(self.t / "aside", lib)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); st = next((self.t / "store").glob("*/graph.json")); good = st.read_text(); st.write_text(good[:200]); r = self.kiln("--base", "HEAD"); st.write_text(good)
        self.ok("damaged graph: still right", r.returncode == 0 and ":ui:compileJava" in r.done, r.all)
        self.fresh(); r = self.sh(sys.executable, str(KILN), "deps", "why", ":app", "x.y:alpha"); self.ok("deps why", ":app -> :data -> x.y:alpha" in r.stdout, r.stdout + r.stderr)
        r = self.sh(sys.executable, str(KILN), "deps", "users", ":core"); self.ok("deps users, from the snapshot", ":data" in r.stdout and "snapshot checked" in r.stderr, r.stdout + r.stderr)
        r = self.sh(sys.executable, str(KILN), "deps", "unused"); self.ok("deps unused", ":data -> :core" not in r.stdout, r.stdout)
        self.sh("./gradlew", "--stop")


def main():
    fail = 0
    for g in sys.argv[1:]:
        t = tempfile.mkdtemp(prefix="kiln-test-")
        try:
            c = Check(Path(g).resolve(), Path(t).resolve())
            c.all(); print(f"{Path(g).name}: {c.n - len(c.bad)} of {c.n} checks pass"); fail += len(c.bad)
        finally:
            shutil.rmtree(t, ignore_errors=True)
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
