#!/usr/bin/env python3
"""End-to-end checks on a small composite build, with real Gradle. usage: tests/run.py GRADLE_FOLDER [GRADLE_FOLDER ...]   (unpacked distributions, 8.6 or later)
The main check: after Tandoor ran only what it believes a change needs, a full Gradle run must find nothing left to do."""
import json, os, re, shutil, subprocess, sys, tarfile, tempfile, threading, time, zipfile
from pathlib import Path

TANDOOR = Path(__file__).resolve().parent.parent / "tandoor"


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
        self.env = dict(os.environ, GRADLE_USER_HOME=str(tmp / "home"), TANDOOR_STORE=str(tmp / "store"), GRADLE_ENCRYPTION_KEY="MDEyMzQ1Njc4OWFiY2RlZg==", CI="1"); self.env.pop("GITHUB_WORKFLOW_REF", None)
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

    def tandoor(self, *a, tasks=("check2", "scan")):
        rep = self.t / "r.json"; rep.unlink(missing_ok=True)
        r = self.sh(sys.executable, str(TANDOOR), "run", "--report", str(rep), *a, "--", *tasks); r.all = r.stdout + r.stderr; r.rep = json.loads(rep.read_text()) if rep.exists() else {}
        r.done = {m[1] for m in re.finditer(r"^> Task (:\S+)$", r.stdout, re.M)}; return r

    def leftover(self):
        """What a full build still has to do."""
        r = self.sh("./gradlew", "check2", "scan", "--console=plain"); self.ok("full build works", r.returncode == 0, r.stdout + r.stderr)
        return {m[1] for m in re.finditer(r"^> Task (:\S+)$", r.stdout, re.M) if not m[1].startswith(":build-logic:")}  # build logic is never skipped

    def case(self, name, edit, reused, runs=(), not_runs=(), everything=False, base="HEAD"):
        """Everything is built; then the edit; then Tandoor; then a full build must find nothing to do."""
        self.fresh(); self.sh("./gradlew", "check2", "scan"); shutil.rmtree(self.p / ".gradle/configuration-cache", ignore_errors=True); shutil.rmtree(self.p / ".gradle/tandoor", ignore_errors=True)
        edit(); r = self.tandoor("--base", base)
        self.ok(name + ": works", r.returncode == 0, r.all); self.ok(name + f": setup reused = {reused}", r.rep.get("reused", None) == reused, r.all)
        for t in runs:
            self.ok(f"{name}: runs {t}", t in r.done, r.all)
        for t in not_runs:
            self.ok(f"{name}: leaves {t}", t not in r.done and f"> Task {t} SKIPPED" in r.stdout, r.all)
        self.ok(name + ": the warm Gradle did it", not WARM or r.rep.get("warm") is True or "was empty before" in str(r.rep["restore_note"]), r.all)
        self.ok(name + f": everything = {everything}", bool(r.rep.get("everything_because")) == everything, r.all)
        left = self.leftover(); self.ok(name + f": nothing left to do {sorted(left) or str()}", not left, r.all)
        return r

    def add(self, f, s):
        with open(self.p / f, "a") as h:
            h.write(s)

    def sub(self, f, a, b):
        p = self.p / f; s = p.read_text(); assert a in s, (f, a); p.write_text(s.replace(a, b))

    def all(self):
        r = self.tandoor("--save"); self.ok("save", r.returncode == 0 and "setup saved" in r.all, r.all)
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
        self.fresh(); r = self.tandoor("--base", "HEAD"); self.ok("no change: Gradle not started", r.returncode == 0 and r.rep["gradle_started"] is False, r.all)
        self.add("README.md", "more\n"); r = self.tandoor("--base", "HEAD"); self.ok("only a README: just the task of the root project runs", r.returncode == 0 and ":lonely:check2" not in r.done and "SKIPPED" in r.stdout, r.all)
        r = self.tandoor("--save", tasks=("check2",)); self.sh("git", "clean", "-qffdx"); r = self.tandoor("--base", "HEAD", tasks=("check2",)); self.ok("only a README, no root task: Gradle not started", r.returncode == 0 and r.rep["gradle_started"] is False, r.all)
        self.sub("lonely/build.gradle", "// deps", "// deps!"); self.sh("git", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qam", "main moves on"); self.add("README.md", "more\n")
        r = self.tandoor("--base", "HEAD", tasks=("check2",)); self.ok("saved graph older than the branch: Gradle is asked", r.returncode == 0 and r.rep["gradle_started"], r.all); a = self.sh(sys.executable, str(TANDOOR), "affected", "--base", "HEAD", "--", "check2"); self.ok("affected says the same", a.stdout.startswith("affected"), a.stdout + a.stderr)
        self.sh("git", "reset", "-q", "--hard", "HEAD^")
        tar = next(p for p in (self.t / "store").glob("*/setup.tar") if "scan" in (p.parent / "graph.json").read_text()); good = tar.read_bytes(); tar.write_bytes(good[:len(good) // 2 // 512 * 512]); self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); r = self.tandoor("--base", "HEAD"); tar.write_bytes(good)
        self.ok("damaged setup: works from scratch", r.returncode == 0 and not r.rep["restored"] and ":ui:compileJava" in r.done, r.all)
        r = self.tandoor("--base", "no-such-branch"); self.ok("unknown base: everything runs", r.returncode == 0 and ":lonely:compileJava" in r.done, r.all)
        self.fresh(); self.sub("ui/src/main/java/p/ui/Ui.java", "return", "retrun"); r = self.tandoor("--base", "HEAD"); self.ok("a broken change fails", r.returncode == 1 and r.rep["reused"], r.all)
        self.fresh(); self.sub("ui/src/main/java/p/ui/Ui.java", '"ui"', '"ui?"'); r = self.tandoor("--base", "HEAD", "--shadow"); self.ok("shadow runs everything", r.returncode == 0 and ":lonely:compileJava" in r.done and r.rep["shadow"]["would_skip"] > 0 and not r.rep["shadow"]["failed"], r.all)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); self.sub("lonely/src/main/java/p/lonely/Lonely.java", "return", "return"); key = self.env.pop("GRADLE_ENCRYPTION_KEY"); r = self.tandoor("--base", "HEAD"); self.env["GRADLE_ENCRYPTION_KEY"] = key
        self.ok("no key: works from scratch", r.returncode == 0 and not r.rep["restored"] and not r.rep["reused"], r.all)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); self.env["GRADLE_ENCRYPTION_KEY"] = "ZmVkY2JhOTg3NjU0MzIxMA=="; r = self.tandoor("--base", "HEAD"); self.env["GRADLE_ENCRYPTION_KEY"] = key
        self.ok("another key: works from scratch", r.returncode == 0 and (not r.rep["reused"] or self.v < (8, 6)), r.all)  # 8.5 has a key of its own on each machine
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); lib = self.t / "home/caches/modules-2/files-2.1/x.y"
        if lib.exists():
            shutil.move(lib, self.t / "aside"); r = self.tandoor("--base", "HEAD"); self.ok("a missing download: not restored, still works", r.returncode == 0 and not r.rep["restored"], r.all); shutil.rmtree(lib, ignore_errors=True); shutil.move(self.t / "aside", lib)
        self.fresh(); self.add("ui/src/main/java/p/ui/Ui.java", "// x\n"); st = next((self.t / "store").glob("*/graph.json")); good = st.read_text(); st.write_text(good[:200]); r = self.tandoor("--base", "HEAD"); st.write_text(good)
        self.ok("damaged graph: still right", r.returncode == 0 and ":ui:compileJava" in r.done, r.all)
        self.fresh(); r = self.sh(sys.executable, str(TANDOOR), "deps", "why", ":app", "x.y:alpha"); self.ok("deps why", ":app -> :data -> x.y:alpha" in r.stdout, r.stdout + r.stderr)
        r = self.sh(sys.executable, str(TANDOOR), "deps", "users", ":core"); self.ok("deps users, from the snapshot", ":data" in r.stdout and "snapshot checked" in r.stderr, r.stdout + r.stderr)
        r = self.sh(sys.executable, str(TANDOOR), "deps", "unused"); self.ok("deps unused", ":data -> :core" not in r.stdout, r.stdout)
        self.sh("./gradlew", "--stop")

    def extras(self):
        """What other tools rely on: the drop-in, preparing a command, and what a skipped task tells later steps."""
        W = str(TANDOOR.parent / "tandoorw"); K = [sys.executable, str(TANDOOR)]; J = "// x\n"
        def kw(*a, **e):
            old = dict(self.env); self.env.update(e); r = self.sh(sys.executable, W, *a); self.env = old; r.all = r.stdout + r.stderr; return r
        self.fresh(); r = kw("check2", TANDOOR_JOB="w", TANDOOR_SAVE="true"); self.ok("tandoorw saves", r.returncode == 0 and "setup saved" in r.stderr, r.all)
        self.fresh(); r = kw("check2", TANDOOR_JOB="w"); self.ok("tandoorw reuses and runs everything", r.returncode == 0 and "setup was reused" in r.stderr and "> Task :lonely:check2\n" in r.stdout, r.all)
        r = kw("check2", "-q", TANDOOR_JOB="w"); self.ok("tandoorw -q: only the build's own output on stdout", r.returncode == 0 and set(r.stdout.split()) <= {"checked"}, repr(r.stdout))
        r = kw("--version"); self.ok("tandoorw --version is plain Gradle", r.returncode == 0 and "Gradle " in r.stdout and "tandoor:" not in r.all, r.all)
        r = kw("no-such-task", TANDOOR_JOB="w"); self.ok("tandoorw passes a failure on", r.returncode != 0 and "no-such-task" in r.stderr, r.all)
        r = kw("check2", TANDOOR_JOB="w", TANDOOR_STORE="/proc/no"); self.ok("tandoorw without a usable store still builds", r.returncode == 0, r.all)
        r = kw("check2", TANDOOR_JOB="w", TANDOOR_REPORT="/proc/no/r.json"); self.ok("a report that cannot be written does not fail the build", r.returncode == 0 and "could not be written" in r.stderr, r.all)
        r = kw("check2", "-Pa=hunter2", "-P", "b=hunter2", "--project-prop=c=hunter2", TANDOOR_JOB="w", TANDOOR_REPORT=str(self.t / "r.json")); self.ok("no property values in the report", r.returncode == 0 and "hunter2" not in (self.t / "r.json").read_text(), r.all)
        w(self.p / "tandoor.json", '{"jobs": {"w": {"keep": "check2"}}}'); r = kw("check2", TANDOOR_JOB="w"); self.ok("tandoorw with a wrong tandoor.json: plain Gradle", r.returncode == 0 and "plain Gradle runs" in r.stderr, r.all); (self.p / "tandoor.json").unlink()
        # a checkout that is kept: what another branch left there must not decide for this one
        self.fresh(); self.sh(*K, "run", "--job", "kept", "--save", "--", ":app:check2"); self.sh("git", "clean", "-qffdx")
        B = [*K, "run", "--job", "kept", "--base", "HEAD", "--", ":app:check2"]
        self.sub("app/build.gradle", "  api project(':ui')\n", ""); self.sub("app/src/main/java/p/app/App.java", "p.ui.Ui.v() + ", ""); r = self.sh(*B); self.ok("branch A drops a module", r.returncode == 0, r.stdout + r.stderr)
        self.sh("git", "checkout", "-q", "."); self.sub("ui/src/main/java/p/ui/Ui.java", '"ui"', '"ui2"'); r = self.sh(*B)
        self.ok("branch B changes it: its tasks run", r.returncode == 0 and {"> Task :ui:compileJava", "> Task :app:check2"} <= set(r.stdout.splitlines()), r.stdout + r.stderr); self.sh("git", "checkout", "-q", ".")
        # a command only pull requests run
        self.fresh(); r = self.sh(*K, "prepare", "--job", "pr", "--", "check2", "testClasses"); self.ok("prepare saves", r.returncode == 0 and "setup saved" in r.stderr, r.stdout + r.stderr)
        self.ok("prepare does no work", not re.search(r"^> Task (?!:build-logic)(:\S+)$", r.stdout, re.M) and not (self.p / "core/build/classes").exists(), r.stdout)
        self.sh("git", "clean", "-qffdx", "-e", ".gradle"); r = self.sh(*K, "prepare", "--job", "pr", "--", "check2", "testClasses"); self.ok("prepare again, same checkout", r.returncode == 0 and not (self.p / "core/build/classes").exists(), r.stdout + r.stderr)
        self.fresh(); r = kw("check2", "testClasses", TANDOOR_JOB="pr"); self.ok("and the pull request reuses it, doing all the work", r.returncode == 0 and "setup was reused" in r.stderr and "> Task :lonely:check2\n" in r.stdout, r.all)
        r = kw("check2", "classes", TANDOOR_JOB="pr"); self.ok("another command under the same name: says so", "the one saved for this job is another" in r.stderr or "already has its own" in r.stderr, r.all)
        # what an earlier plain run stored, perhaps with the main branch's passwords, stays out of the saved setup
        self.fresh(); self.sh("./gradlew", "check2", "-Psecret=hunter2"); time.sleep(0.05); start = time.time()
        r = self.sh(*K, "prepare", "--job", "clean", "--", "check2"); tar = next((self.t / "store").glob("clean-*/setup.tar"), None)
        files = {n.name: n.mtime for t in ([tarfile.open(tar)] if tar else []) for n in t.getmembers() if n.isfile() and n.name.startswith(".gradle/configuration-cache/") and n.name.count("/") > 2}
        self.ok("only its own setup is saved", any(n.endswith("/entry.bin") for n in files) and min(files.values()) >= start - 0.02, r.stdout + r.stderr + str(sorted(files)))
        # init scripts written by another tool
        self.fresh(); ini = self.t / "x.gradle"; ini.write_text("// 1\n"); self.tandoor("--save", "--job", "i", tasks=("check2", "-I", str(ini)))
        self.fresh(); self.add("README.md", "m\n"); r = self.tandoor("--job", "i", "--base", "HEAD", tasks=("check2", "-I", str(ini))); self.ok("same init script: Gradle not started", r.rep.get("gradle_started") is False and r.rep["affected"] is False and ":app:check2" in r.rep["skipped"], r.all)
        ini.write_text("println 'two'\n"); r = self.tandoor("--job", "i", "--base", "HEAD", tasks=("check2", "-I", str(ini))); self.ok("changed init script: everything runs", r.returncode == 0 and ":lonely:check2" in r.done and r.rep["skipped"] == [], r.all)
        # settings for one job, and the list of skipped tasks
        self.fresh(); self.tandoor("--save", "--job", "k", tasks=("check2",)); self.fresh(); w(self.p / "tandoor.json", json.dumps({"ignore": ["tandoor.json"], "jobs": {"k": {"keep": [":lonely:check2"], "ignore": ["config/*"]}}})); self.add("config/rules.txt", "z\n"); self.add("ui/src/main/java/p/ui/Ui.java", J)
        r = self.tandoor("--job", "k", "--base", "HEAD", tasks=("check2",)); self.ok("kept task runs, others are listed as skipped", r.returncode == 0 and ":lonely:check2" in r.done and ":data:check2" in r.rep["skipped"] and ":lonely:check2" not in r.rep["skipped"] and ":app:check2" not in r.rep["skipped"], str(r.rep) + r.all)
        # a tool that reads every module's classes
        self.fresh(); ini.write_text("allprojects { tasks.register('axiomExportClasspath') { dependsOn { project.tasks.matching { it.name == 'testClasses' } }; doLast { println 'exported' } } }\n"); cmd = ("axiomExportClasspath", "-I", str(ini)); self.tandoor("--save", "--job", "ax", tasks=cmd)
        self.fresh(); self.add("README.md", "m\n"); r = self.tandoor("--job", "ax", "--base", "HEAD", tasks=cmd); self.ok("axiom's export is never skipped", r.returncode == 0 and r.rep["reused"] and ":lonely:axiomExportClasspath" in r.done and ":lonely:compileJava" in r.done, r.all)
        # a variable that differs on every machine
        ini.write_text("gradle.beforeProject { System.getenv('RUN_ID') }\n"); cmd = ("check2", "-I", str(ini)); self.fresh(); self.env["RUN_ID"] = "1"; self.tandoor("--save", "--job", "e", tasks=cmd); self.fresh(); self.env["RUN_ID"] = "2"; r = self.tandoor("--job", "e", tasks=cmd); self.ok("a changed variable: set up again", r.returncode == 0 and not r.rep["reused"], r.all)
        self.fresh(); self.env.update(TANDOOR_HIDE_ENV="RUN_* !RUN_X"); self.tandoor("--save", "--job", "h", tasks=cmd); self.fresh(); self.env["RUN_ID"] = "3"; r = self.tandoor("--job", "h", tasks=cmd); self.ok("a hidden variable: reused", r.returncode == 0 and r.rep["reused"], r.all); del self.env["TANDOOR_HIDE_ENV"], self.env["RUN_ID"]
        if self.v < (8, 14):  # older versions reject this small build under isolated projects without Tandoor, too
            return
        iso = "-Dorg.gradle.unsafe.isolated-projects=true"; self.fresh(); r = self.tandoor("--save", "--job", "iso", tasks=("check2", iso)); self.ok("isolated projects: saved", "setup saved" in r.all, r.all)
        self.fresh(); self.sub("data/src/main/java/p/data/Data.java", '"data"', '"data!"'); r = self.tandoor("--job", "iso", "--base", "HEAD", tasks=("check2", iso)); self.ok("isolated projects: reused, and the right tasks", r.returncode == 0 and r.rep["reused"] and ":data:check2" in r.done and ":lonely:check2" not in r.done, r.all)


    def saving(self):
        """Nothing that goes wrong while saving may change the build's result, and what is published is whole."""
        T = ("lonely:check2",); pub = self.t / "pub"; pub.mkdir(); (pub / "old").mkdir(); (self.t / "link").symlink_to(pub); self.env.update(GRADLE_OPTS="-Dteam=Bob's", TANDOOR_PUBLISH=str(self.t / "link") + "/")
        self.fresh(); r = self.tandoor("--save", "--job", "p", tasks=T); self.ok("an odd quote in GRADLE_OPTS, a link and a slash: saved and published", r.returncode == 0 and r.rep["save_note"] is None and not (pub / "old").exists() and len(list(pub.glob("p-*/setup.tar"))) == 1 and not list(pub.glob("*.tmp")), r.all)
        ini = self.t / "wipe.gradle"; ini.write_text("rootProject { def d = file('.gradle/tandoor'); tasks.register('wipe') { doLast { d.deleteDir() } }; tasks.register('after') { dependsOn 'wipe'; doLast { println 'went on' } } }\n")
        self.fresh(); r = self.tandoor("--job", "w", tasks=("after", "-I", str(ini))); self.ok("a build that deletes Tandoor's folder goes on", r.returncode == 0 and "went on" in r.stdout, r.all)
        for n in ("GRADLE_OPTS", "TANDOOR_PUBLISH"):
            self.env.pop(n)

    def folders(self):
        """A plugin makes an empty folder while Gradle sets itself up, as the baseline profile plugin does. A task makes one too, which is its own business."""
        ini = self.t / "made.gradle"; ini.write_text("gradle.beforeProject { p -> if (p.path == ':lonely') { def d = new File(p.projectDir, 'src/x/made'); d.mkdirs(); p.fileTree(d).files; d.listFiles(); p.tasks.register('own') { def o = new File(p.projectDir, 'src/y/own'); doLast { o.mkdirs() } } } }\n"); T = ("own", "lonely:check2", "-I", str(ini)); made, own = self.p / "lonely/src/x/made", self.p / "lonely/src/y/own"
        self.fresh(); a = self.tandoor("--save", "--job", "made", tasks=T); both = made.is_dir() and own.is_dir(); meta = json.loads(next((self.t / "store").glob("made-*/meta.json")).read_text()); self.fresh(); gone = not made.exists(); r = self.tandoor("--job", "made", tasks=T)
        self.ok("an empty folder that a plugin made is brought along", both and gone and r.rep["reused"] and made.is_dir() and meta["empty"] == ["lonely/src/x/made"], str(meta["empty"]) + a.all + r.all)

    def fetching(self):
        """The CI step fetches in the background; actions/cache is played by a small script."""
        if not shutil.which("node"):
            print("  no node, so fetching in the background is not tested"); return
        T = ("lonely:check2",); self.fresh(); self.tandoor("--save", "--job", "f", tasks=T); there, late = self.t / "store", self.t / "late"; fake = self.t / "work/_actions/actions/cache/v5/dist/restore-only/index.js"; envf = self.t / "github.env"; js = TANDOOR.parent / "scripts/fetch.js"; release = self.t / "release"
        def begin(script):
            fake.parent.mkdir(parents=True, exist_ok=True); fake.write_text(script); envf.write_text(""); shutil.rmtree(late, ignore_errors=True)
            e = dict(os.environ, RUNNER_WORKSPACE=str(self.t / "work/repo"), RUNNER_TEMP=str(self.t), GITHUB_ENV=str(envf), TANDOOR_PATH=str(late), TANDOOR_KEY="k", TANDOOR_RESTORE_KEYS="k-", FROM=str(there), TO=str(late), RELEASE=str(release))
            r = subprocess.run(["node", "-e", f"require('{js}')({{ core: {{ info: console.error, exportVariable: (k, v) => require('fs').appendFileSync(process.env.GITHUB_ENV, k + '=' + v) }} }}).then(r => console.log(r))"], env=e, capture_output=True, text=True, timeout=30); self.env["TANDOOR_FETCH"] = envf.read_text().partition("=")[2]; return r, not late.exists()
        def go():
            old = self.env.get("TANDOOR_STORE"); live = self.t / "live"; shutil.rmtree(live, ignore_errors=True); live.mkdir(); self.env.update(TANDOOR_STORE=str(live), TANDOOR_PUBLISH=str(late)); self.fresh(); late_on = threading.Timer(4, release.touch); late_on.start(); r = self.tandoor("--job", "f", tasks=T); late_on.cancel(); self.env["TANDOOR_STORE"] = old; self.env.pop("TANDOOR_PUBLISH"); return r
        copy = "if (process.env['INPUT_RESTORE-KEYS'] !== 'k-' || process.env.INPUT_PATH !== process.env.TO || process.env.GITHUB_ENV === undefined) process.exit(1); const fs = require('fs'), t = setInterval(() => { if (fs.existsSync(process.env.RELEASE)) { clearInterval(t); fs.cpSync(process.env.FROM, process.env.TO, { recursive: true }) } }, 50)"  # it arrives when the test says so, not after a time
        b, early = begin(copy); r = go(); self.ok("fetched in the background: the step ends before it has arrived, and tandoor waits for it", b.stdout.strip() == "true" and early and r.returncode == 0 and r.rep["reused"] and "for the saved setup to arrive" in r.all, b.stdout + b.stderr + r.all)
        # a store of two commands, unpacked slowly, while the scripts of the action run
        act = lambda s, **e: subprocess.run(["bash", str(TANDOOR.parent / "scripts" / s)], env=dict({k: v for k, v in os.environ.items() if not k.startswith("TANDOOR_")}, HOME=str(self.t / "h"), RUNNER_TEMP=str(self.t), GITHUB_ACTION_PATH=str(TANDOOR.parent), GITHUB_PATH=str(self.t / "gp"), GITHUB_ENV=str(self.t / "ge"), GITHUB_OUTPUT=str(self.t / "go"), GRADLE_ENCRYPTION_KEY="", TANDOOR_KEY="any", **{f"TANDOOR_{k}": "" for k in "TASKS PR SKIP SHADOW BASE HIDE_ENV SAVE SAVES".split()}, TANDOOR_JOB="f", TANDOOR_WARM="false", **e), capture_output=True, text=True, timeout=30)
        for f in ("gp", "ge", "go"): (self.t / f).write_text("")
        keep, late = late, self.t / "h/.cache/tandoor-store-any"; late.parent.mkdir(parents=True, exist_ok=True); live = late.parent / "tandoor-live"
        slow = "const fs = require('fs'), d = process.env.TO; let i = 0; const f = () => { fs.mkdirSync(d + '/c' + i, { recursive: true }); fs.writeFileSync(d + '/c' + i + '/x', ''); if (++i < 20) setTimeout(f, 100) }; f()"
        b, _ = begin(slow); self.ok("a slow fetch starts in the background", b.stdout.strip() == "true", b.stdout + b.stderr); time.sleep(0.5); a = act("action.sh", TANDOOR_FETCHING="true"); code = f"import sys; sys.path.insert(0, {str(TANDOOR.parent)!r}); from tandoorlib import run; print(run.default_store('x'))"
        look = lambda: subprocess.run([sys.executable, "-c", code], env=dict(os.environ, TANDOOR_FETCH=self.env["TANDOOR_FETCH"], TANDOOR_STORE=str(live), TANDOOR_PUBLISH=str(late)), capture_output=True, text=True); p = look()
        self.ok("the step ends in the middle of unpacking: nothing is lost", a.returncode == 0 and p.stdout.strip() == str(live) and len(list(live.iterdir())) == 20 and not late.exists(), a.stdout + a.stderr + p.stdout + p.stderr)
        b, _ = begin(slow); time.sleep(0.5); a = act("key.sh", TANDOOR_FETCH=self.env["TANDOOR_FETCH"]); time.sleep(0.5); self.ok("a second step takes the place of a fetch that still runs", a.returncode == 0 and not late.exists() and "tasks=any" in (self.t / "go").read_text(), a.stdout + a.stderr)
        b, _ = begin("setTimeout(() => 0, 30000)"); os.utime(self.env["TANDOOR_FETCH"] + ".started", (1, 1)); q = time.time(); p = look(); self.ok("a fetch that hangs is not waited for again and again", time.time() - q < 20 and p.stdout.strip().endswith(".none"), p.stdout + p.stderr); late = keep
        b, _ = begin("process.exit(1)"); r = go(); self.ok("it could not be fetched: works from scratch", b.stdout.strip() == "true" and r.returncode == 0 and not r.rep["restored"], b.stderr + r.all)
        shutil.rmtree(self.t / "work"); (self.t / "x").write_text(""); e = dict(os.environ, RUNNER_WORKSPACE=str(self.t / "work/repo"), GITHUB_ENV=str(envf))
        b = subprocess.run(["node", "-e", f"require('{js}')({{ core: {{ info: console.error, exportVariable: () => process.exit(9) }} }}).then(r => console.log(r))"], env=e, capture_output=True, text=True); self.ok("no actions/cache: the step fetches the normal way", b.stdout.strip() == "false", b.stdout + b.stderr); self.env.pop("TANDOOR_FETCH")

    def homing(self):
        """restore/action.yml: an entry of the GitHub cache, fetched in pieces. Both the cache and its storage are played by a small server."""
        if not all(map(shutil.which, ("node", "zstd"))):
            print("  no node or no zstd, so the fast restore is not tested"); return
        import fcntl, hashlib, http.server, io, tarfile
        h = self.t / "hm"; ws = h / "work/r/r"; src = h / ".gradle"; ws.mkdir(parents=True); files = {f"caches/modules-2/m{i}/a b.jar": os.urandom(700_000 + i) for i in range(30)}; files["caches/ü/empty"] = b""
        def fill():
            for n, d in files.items(): (src / n).parent.mkdir(parents=True, exist_ok=True); (src / n).write_bytes(d)
            (src / "caches/link").symlink_to("ü"); os.utime(src / "caches/ü/empty", (1e9, 1e9))
        fill(); subprocess.run(["bash", "-c", "tar -cf ../../../a.tar -P -C . ../../../.gradle && zstd -q ../../../a.tar"], cwd=ws, check=True); data = (h / "a.tar.zst").read_bytes(); shutil.rmtree(src)
        mode = {"m": "", "n": 0, "d": data}; gate = threading.Event()
        class S(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def log_message(self, *a): pass
            def send(self, code, d, **k):
                self.send_response(code); [self.send_header(a.replace("_", "-"), b) for a, b in k.items()]; self.send_header("Content-Length", str(len(d))); self.end_headers(); self.wfile.write(d)
            def do_POST(self):
                q = json.loads(self.rfile.read(int(self.headers["Content-Length"]))); good = q["version"] == hashlib.sha256(b"~/.gradle|zstd-without-long|1.0").hexdigest() and self.headers["Authorization"] == "Bearer tok" and (q["key"] == "g-1" or "g-" in q["restore_keys"])
                self.send(200, json.dumps({"ok": True, "signed_download_url": f"http://127.0.0.1:{srv.server_port}/x?sig=hunter9", "matched_key": "g-1"} if good else {"ok": False}).encode())
            def do_GET(self):
                a, b = map(int, self.headers["Range"][6:].split("-")); mode["n"] += 1; data = mode["d"]; d = data[a:b + 1]
                if mode["m"] == "wait" and b: gate.wait(20)
                if mode["m"] == "closed": return self.send(503, b"")
                if mode["m"] == "flaky" and b and mode["n"] % 4 == 0: return self.send(503, b"")
                if mode["m"] == "broken" and a > 8 << 20: return self.send(500, b"")
                if mode["m"] == "damaged" and a <= 9_000_000 <= b: d = d[:9_000_000 - a] + b"xxxx" + d[9_000_004 - a:]
                self.send(206, d, Content_Range=f"bytes {a}-{b}/{len(data)}")
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), S); srv.handle_error = lambda *a: None; threading.Thread(target=srv.serve_forever, daemon=True).start()
        def go(m="", key="g-1", later="false", keep=False, **e):
            if not keep: shutil.rmtree(src, ignore_errors=True)
            mode.update(m=m, n=0); out = h / "out"; out.write_text(""); env = {k: v for k, v in os.environ.items() if k.lower() != "https_proxy"}
            env.update(HOME=str(h), GITHUB_WORKSPACE=str(ws), ACTIONS_RESULTS_URL=f"http://127.0.0.1:{srv.server_port}/", ACTIONS_RUNTIME_TOKEN="tok", ACTIONS_CACHE_SERVICE_V2="true", TANDOOR_PATH="~/.gradle", TANDOOR_KEY=key, TANDOOR_RESTORE_KEYS="other-\ng-", TANDOOR_LATER=later, OUT=str(out)); env.update(e)
            r = subprocess.run(["node", "-e", f"const w = (k, v) => require('fs').appendFileSync(process.env.OUT, k + '=' + v + '\\n'); require('{TANDOOR.parent}/scripts/restore.js')({{ core: {{ info: console.log, setSecret: () => 0, setOutput: w, exportVariable: w }} }}).then(r => console.log('=' + r))"], env=env, capture_output=True, text=True, timeout=60)
            r.all = r.stdout + r.stderr; r.ok = r.stdout.strip().endswith("=true"); r.out = dict(x.split("=", 1) for x in out.read_text().splitlines()); return r
        # macOS tar can emit decomposed Unicode for both names and link targets.
        # Keep byte-for-byte path assertions on filesystems where these are distinct.
        import unicodedata
        def spelling(name):
            return unicodedata.normalize("NFC", name) if sys.platform == "darwin" else name
        same = lambda: src.is_dir() and {spelling(str(p.relative_to(src))): p.read_bytes() for p in src.rglob("*") if p.is_file() and "link" not in p.parts} == files and spelling(os.readlink(src / "caches/link")) == "ü" and (src / "caches/ü/empty").stat().st_mtime == 1e9
        clean = lambda: not list(h.glob(".tandoor-home-*"))
        r = go("flaky"); self.ok("fast restore, with a server that often says no", r.ok and same() and clean() and r.out == {"matched": "g-1", "hit": "true"} and "hunter9" not in r.all, r.all)
        w(src / "init.d/x.gradle", "mine"); w(src / "caches/ü/empty", "old"); (src / "caches/link").unlink(); r = go(key="g-2", keep=True); mine = (src / "init.d/x.gradle").read_text() == "mine"; shutil.rmtree(src / "init.d"); self.ok("into a folder that has files, by a restore key", r.ok and mine and same() and r.out["hit"] == "false", r.all)
        for m in ("broken", "damaged"): r = go(m); self.ok(f"{m}: nothing is left behind, and actions/cache does it", r.stdout.strip().endswith("=false") and not src.exists() and clean() and "hunter9" not in r.all, r.all)
        r = go(key="none", TANDOOR_RESTORE_KEYS=""); a = go(ACTIONS_CACHE_SERVICE_V2=""); self.ok("not found, or another cache: actions/cache does it", r.stdout.strip().endswith("=false") and a.stdout.strip().endswith("=false") and not src.exists(), r.all + a.all)
        def pack(up, **e):
            """An entry with other contents: names from /, with `up` times ../ in front. A str is a link, None a folder that cannot be written to."""
            b = io.BytesIO()
            with tarfile.open(fileobj=b, mode="w", format=tarfile.GNU_FORMAT) as t:
                for n, v in e.items():
                    i = tarfile.TarInfo("../" * up + str(self.t / n).lstrip("/")); i.mtime = 1e9; i.mode = 0o644
                    if v is None: i.type, i.mode = tarfile.DIRTYPE, 0o555
                    elif isinstance(v, str): i.type, i.linkname = tarfile.SYMTYPE, v
                    else: i.size = len(v)
                    t.addfile(i, io.BytesIO(v) if isinstance(v, bytes) else None)
            return subprocess.run(["zstd", "-q", "-c"], input=b.getvalue(), stdout=subprocess.PIPE, check=True).stdout
        deep = len(ws.parts) - 1; o = self.t / "opt"; (o / "v1").mkdir(parents=True); (o / "now").symlink_to("v1"); mode["d"] = pack(deep, **{"opt/v2/f": b"2", "opt/now": "v2", "opt/ro": None, "opt/ro/f": b"r"}); r = go(); a = go()
        self.ok("links are replaced, not followed, and folders that cannot be written to arrive", r.ok and a.ok and os.readlink(o / "now") == "v2" and not list((o / "v1").iterdir()) and (o / "ro/f").read_bytes() == b"r" and (o / "ro").stat().st_mode & 0o777 == 0o555 and clean(), r.all + a.all)
        mode["d"] = pack(deep + 3, **{"opt/deep/f": b"d"}); r = go(); self.ok("saved in a deeper workspace: the same place", r.ok and (o / "deep/f").read_bytes() == b"d" and clean() and not (h / "opt").exists(), r.all); mode["d"] = data
        shm = Path("/dev/shm")
        if shm.is_dir() and shm.stat().st_dev != h.stat().st_dev:
            top = Path(tempfile.mkdtemp(dir=shm)); d = top / "g"; d.mkdir(); src.symlink_to(d); r = go(keep=True); self.ok("Gradle's folder is a link to another disk", r.ok and src.is_symlink() and same() and clean() and [p.name for p in d.iterdir()] == ["caches"] and [p.name for p in top.iterdir()] == ["g"], r.all); src.unlink(); src.mkdir(); (src / "caches").symlink_to(d / "caches"); r = go(keep=True); self.ok("its parts are on several disks: actions/cache does it", not r.ok and "moved" in r.all and clean(), r.all); shutil.rmtree(src); shutil.rmtree(top)
        old = h / ".tandoor-home-old"; (old / "tree/x").mkdir(parents=True); (old / "tree/x").chmod(0o555); os.utime(old, (1e9, 1e9)); r = go(); self.ok("what an earlier job left is cleared away", r.ok and same() and clean(), r.all)
        if sys.platform == "linux":
            code = f"import sys; sys.path.insert(0, {str(TANDOOR.parent)!r}); from tandoorlib.home import arrive; arrive(print, {str(src)!r}, *map(int, sys.argv[1:]))"
            take = lambda r, *a: subprocess.Popen([sys.executable, "-c", code, *a], env=dict(os.environ, TANDOOR_HOME=r.out["TANDOOR_HOME"]), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            gate.clear(); r = go("wait", later="true"); early = not src.exists(); two = [take(r), take(r)]; threading.Timer(1, gate.set).start(); o = "".join(p.communicate(timeout=60)[0] for p in two); self.ok("in the background: the step ends first, and two tandoorw at once find all of it", r.ok and early and same() and clean() and "waited" in o and "not" not in o, r.all + o)
            r = go("broken", later="true"); o = take(r).communicate(timeout=60)[0]; self.ok("in the background, broken: nothing is left behind, and tandoorw says so", r.ok and not src.exists() and clean() and "could not be fetched" in o and "hunter9" not in o, o)
            r = go(later="true"); (src / "caches/modules-2/x").mkdir(parents=True); o = take(r).communicate(timeout=60)[0]; self.ok("another Gradle ran meanwhile: its folder stays as it is", "not used" in o and [p.name for p in (src / "caches").iterdir()] == ["modules-2"] and clean(), o)
            r = go("closed", later="true"); self.ok("in the background, no answer at all: the step says so", r.stdout.strip().endswith("=false") and "TANDOOR_HOME" not in r.out and clean(), r.all)
            r = go(later="true"); w(src / "caches/ü/empty", "newer"); o = take(r).communicate(timeout=60)[0]; kept = (src / "caches/ü/empty").read_text(); w(src / "caches/ü/empty", ""); os.utime(src / "caches/ü/empty", (1e9, 1e9)); self.ok("in the background: what a step has written since is kept", kept == "newer" and same() and clean(), o)
            r = go(keep=True, later="true"); self.ok("Gradle's folder is already there: not left to the background", r.ok and "TANDOOR_HOME" not in r.out and same() and clean(), r.all)
            r = go(later="true"); mode["d"] = pack(deep, **{"hm/.gradle/wrapper/w": b"w"}); r = go(keep=True, later="true", TANDOOR_HOME=r.out["TANDOOR_HOME"]); mode["d"] = data; two = [take(r), take(r)]; o = "".join(p.communicate(timeout=60)[0] for p in two); there = (src / "wrapper/w").exists() and (src / "wrapper/w").read_bytes() == b"w"; shutil.rmtree(src / "wrapper", ignore_errors=True); self.ok("two steps in the background, and two tandoorw", r.ok and there and same() and clean() and "not" not in o, r.all + o)
            r = go(later="true"); d = Path(r.out["TANDOOR_HOME"]); q = time.time()
            while not (d / "done").exists() and time.time() < q + 30: time.sleep(0.02)
            os.utime(d / "started", (1e9, 1e9)); hold = open(d / "lock"); fcntl.flock(hold, fcntl.LOCK_EX); p = take(r); time.sleep(1); busy = p.poll() is None and not src.exists(); hold.close(); o = p.communicate(timeout=60)[0]; self.ok("long after the step: a tandoorw still waits for another one that is putting it in place", busy and same() and clean() and "not" not in o, o)
            gate.clear(); r = go("wait", later="true"); o = take(r, "1").communicate(timeout=60)[0]; gate.set(); self.ok("it does not arrive: tandoorw goes on", "not there after 1 s" in o and not src.exists() and clean(), o)
        srv.shutdown()

    def warm(self):
        """A Gradle that was saved warm and brought back. Needs a JDK with CRaC as JAVA_HOME."""
        if self.v < (8, 14):
            print("  no warm Gradle before 8.14"); return
        shm = self.t / "shm"; shm.mkdir(); self.env["TANDOOR_WARM_DIR"] = str(shm); T = ("check2", "say", "-I", str(self.t / "say.gradle")); ini = self.t / "say.gradle"
        ini.write_text("rootProject { tasks.register('say') { doLast { println 'env=' + System.getenv('RUN_ID') + ' only=' + System.getenv('ONLY_MAIN') + ' tool=' + System.getenv('JDK_JAVA_OPTIONS') + ' x=' + System.getProperty('x') + ' prop=' + System.getProperty('my.prop') + ' dir=' + new File('.').absoluteFile.parent; def o = new ByteArrayOutputStream(); def p = ['sh', '-c', 'echo child=$RUN_ID only=$ONLY_MAIN. tool=$JDK_JAVA_OPTIONS. in $PWD'].execute(); p.waitForProcessOutput(o, o); println o.toString().trim() } } }\n")
        self.env.update(RUN_ID="one", GRADLE_OPTS="-Dmy.prop=one", SECRET="hunter2hunter2", ONLY_MAIN="yes", JDK_JAVA_OPTIONS="-Dx=y"); w(self.t / "home/gradle.properties", "org.gradle.jvmargs=-Xmx512m -Djavax.net.ssl.keyStorePassword=hunter3hunter3\n"); r = self.tandoor("--save", "--job", "s", tasks=T); d = next(p.parent for p in (self.t / "store").glob("s-*/setup.tar"))
        self.ok("saved with a warm Gradle", r.returncode == 0 and r.rep.get("warm_note", 0) is None and (d / "warm.json").exists(), r.all); self.ok("what the build made is still there", (self.p / "lonely/build/classes").is_dir() and not list((self.p / ".gradle").glob("tandoor/*/made")), r.all)
        packed = b"".join(p.read_bytes() for p in d.glob("warm*")); self.ok("no secret can be read in the store", b"hunter3" not in b"".join(p.read_bytes() for p in d.iterdir())); self.ok("no secret can be read in it", b"hunter2hunter2" not in packed and b"RUN_ID" not in packed)
        def go(**e):
            old = dict(self.env); self.env.pop("ONLY_MAIN", None); self.env.update(e); self.fresh(); r = self.tandoor("--job", "s", tasks=T); self.env = old; return r
        r = go(RUN_ID="two", GRADLE_OPTS="-Dmy.prop=two"); self.ok("it comes back, with this machine's environment", r.returncode == 0 and r.rep["warm"] and r.rep["reused"] and f"env=two only=null tool=-Dx=y x=y prop=two dir={self.p}" in r.stdout and f"child=two only=. tool=-Dx=y. in {self.p}" in r.stdout and re.search(r"BUILD SUCCESSFUL.*Configuration cache entry reused", r.stdout, re.S) and ":lonely:check2" in r.done and "warp:" not in r.all, r.all)
        P = self.env.get("PATH") or os.environ["PATH"]; r = go(PATH=f"{P}:{TANDOOR.parent}"); self.ok("Tandoor's own place in PATH does not matter", r.rep["warm"] and r.rep["reused"], r.all); r = go(PATH=f"{self.t}:{P}"); self.ok("another PATH: says so, and Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"] and r.rep["reused"] and "something has changed: PATH" in r.all and "Java options" not in r.all, r.all)
        self.fresh(); self.sub("lonely/src/main/java/p/lonely/Lonely.java", "return", "retrun"); r = self.tandoor("--job", "s", tasks=T); self.ok("a broken change fails, once", r.returncode == 1 and r.rep["warm"] and r.all.count("BUILD FAILED") == 1, r.all)
        for f in ("warm.1.bin", "warm.json"):
            good = (d / f).read_bytes(); (d / f).write_bytes(good[:200] + bytes([good[200] ^ 1]) + good[201:]); r = go(); (d / f).write_bytes(good); self.ok(f"damaged {f}: Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"] and r.rep["reused"], r.all)
        old = os.environ.get("JAVA_HOME"); bad = self.t / "jdk"; shutil.copytree(old, bad, symlinks=True); (bad / "bin/java").unlink(); w(bad / "bin/java", f'#!/bin/sh\ncase "$1" in -XX:CRaCRestoreFrom*) echo no >&2; exit 1;; esac\nexec {old}/bin/java "$@"\n'); (bad / "bin/java").chmod(0o755)
        meta = json.loads((d / "warm.json").read_text()); shutil.copy(d / "warm.json", self.t / "keep"); sys.path.insert(0, str(TANDOOR.parent)); from tandoorlib import warm as W; os.environ["GRADLE_ENCRYPTION_KEY"] = self.env["GRADLE_ENCRYPTION_KEY"]
        meta.pop("sum"); meta["java_home"] = str(bad); (d / "warm.json").write_text(json.dumps(dict(meta, sum=W._sum(None, json.dumps(meta, sort_keys=True))))); r = go(JAVA_HOME=str(bad)); shutil.copy(self.t / "keep", d / "warm.json")
        self.ok("it does not come back: Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"] and "did not come back" in r.all and r.stdout.count("BUILD SUCCESSFUL") == 1, r.all)
        r = go(PATH=self.env["PATH"] + ":/opt"); self.ok("another PATH: Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"], r.all)
        self.ok("no command line is left", not [p for p in self.p.glob(".gradle/tandoor/*/warm/*") if p.name in ("args", "props", "env")])
        r = go(TZ="Asia/Tokyo"); self.ok("another time zone: Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"], r.all)
        self.fresh(); self.add("gradle.properties", "org.gradle.daemon.idletimeout=60000\n"); r = self.tandoor("--job", "s", tasks=T); self.ok("other properties to start with: Gradle starts the normal way", r.returncode == 0 and not r.rep["warm"], r.all)
        r = go(TANDOOR_WARM="false"); self.ok("not asked for: not used", r.returncode == 0 and not r.rep["warm"], r.all)
        self.fresh(); r = self.tandoor("--save", "--job", "s", tasks=T); self.ok("saved again with nothing new: stays", r.returncode == 0 and r.rep["save_note"] == "already saved" and "warm_s" not in r.rep, r.all)
        was = (d / "warm.json").read_bytes(); self.env.pop("SECRET"); self.fresh(); r = self.tandoor("--save", "--job", "s", tasks=T); self.ok("a variable was taken away: a new one is made", r.returncode == 0 and (d / "warm.json").read_bytes() != was and r.rep.get("warm_note", 0) is None, r.all)
        # a variable the build reads while it sets up, and only the main branch has
        ini2 = self.t / "reads.gradle"; ini2.write_text("gradle.beforeProject { if (System.getenv('ONLY_MAIN')) it.ext.release = true }\nrootProject { tasks.register('rel') { def x = System.getenv('ONLY_MAIN'); doLast { println 'release=' + x } } }\n"); T2 = ("rel", "-I", str(ini2))
        self.fresh(); self.env["ONLY_MAIN"] = "yes"; self.tandoor("--save", "--job", "v", tasks=T2); self.env.pop("ONLY_MAIN"); self.fresh(); r = self.tandoor("--job", "v", tasks=T2); self.ok("a variable only main has: set up again without it", r.returncode == 0 and r.rep["warm"] and not r.rep["reused"] and "release=null" in r.stdout, r.all)
        # a build that never fits: warming up must not do the work
        T3 = ("touch", "-I", str(self.t / "odd.gradle"))
        (self.t / "odd.gradle").write_text("rootProject { def n = providers.of(Now) {}.get(); def f = new File('%s'); tasks.register('touch') { doLast { f.append('x') } } }\nabstract class Now implements org.gradle.api.provider.ValueSource<String, org.gradle.api.provider.ValueSourceParameters.None> { String obtain() { System.nanoTime().toString() } }\n" % (self.t / "count"))
        self.fresh(); r = self.tandoor("--save", "--job", "odd", tasks=T3); self.ok("a setup that never fits: no warm Gradle, and the work is done once", r.returncode == 0 and "did not reuse" in str(r.rep.get("warm_note")) and (self.t / "count").read_text() == "x", r.all)
        # a task that throws away every condition it was given, and something the build does when it ends
        (self.t / "own.gradle").write_text("rootProject { def f = new File('%s'); tasks.register('deploy') { setOnlyIf { true }; doLast { f.append('x') } } }\n" % (self.t / "deployed"))
        self.fresh(); r = self.tandoor("--save", "--job", "own", tasks=("deploy", "-I", str(self.t / "own.gradle"))); self.ok("a task with only its own condition: the work is done once", r.returncode == 0 and r.rep.get("warm_note", 0) is None and (self.t / "deployed").read_text() == "x", r.all)
        (self.t / "end.gradle").write_text("""import org.gradle.api.flow.*
abstract class Tell implements FlowAction<P> { interface P extends FlowParameters { @org.gradle.api.tasks.Input Property<String> getTo() }; void execute(P p) { new File(p.to.get()).append('x') } }
abstract class Reg implements Plugin<Project> { @javax.inject.Inject abstract FlowScope getFlow(); void apply(Project p) { flow.always(Tell) { it.parameters.to.set('%s') } } }
if (gradle.parent == null) rootProject { it.apply(plugin: Reg) }
""" % (self.t / "told"))
        self.fresh(); r = self.tandoor("--save", "--job", "end", tasks=("lonely:check2", "-I", str(self.t / "end.gradle"))); self.ok("a report when the build ends: sent once, and no warm Gradle", r.returncode == 0 and "Tell" in str(r.rep.get("warm_note")) and (self.t / "told").read_text() == "x" and r.rep["save_note"] is None, r.all)
        # a checkout that is kept
        self.fresh(); K = ("--save", "--job", "k"); L = ("lonely:check2",); self.tandoor(*K, tasks=L); k = next((self.t / "store").glob("k-*")); was = (k / "warm.json").read_bytes(); r = self.tandoor(*K, tasks=L); self.ok("same checkout again: it stays", r.rep["reused"] and "warm_s" not in r.rep and (k / "warm.json").read_bytes() == was, r.all)
        was = self.env["GRADLE_OPTS"]; self.env["GRADLE_OPTS"] = "-Dorg.gradle.jvmargs=-Xmx600m"; r = self.tandoor(*K, tasks=L); self.env["GRADLE_OPTS"] = was; self.ok("same checkout, other Java options: made again with these", r.returncode == 0 and r.rep.get("warm_note", 0) is None and "-Xmx600m" in json.loads((k / "graph.json").read_text())["jvm"], r.all)
        with open(self.p / ".gradle/tandoor/lock", "w") as f:
            import fcntl; fcntl.flock(f, fcntl.LOCK_SH); (k / "warm.json").unlink(); r = self.tandoor(*K, tasks=L); self.ok("another command is working here: nothing is moved", r.returncode == 0 and "another command" in str(r.rep.get("warm_note")), r.all)
        self.fresh(); r = self.tandoor("--save", "--job", "c", tasks=("lonely:check2", "--console=plain")); self.fresh(); r2 = self.tandoor("--job", "c", tasks=("lonely:check2", "--console=plain")); self.ok("--console=plain is fine", r2.returncode == 0 and r2.rep["warm"], r.all + r2.all)
        self.env["TANDOOR_WARM"] = "false"; self.fresh(); r = self.tandoor("--save", "--job", "s", tasks=T); self.env["TANDOOR_WARM"] = "true"; self.ok("switched off: the old one is gone", not list(d.glob("warm.*")) and r.rep["save_note"] is None, r.all)
        self.ok("nothing is left behind", not list(shm.iterdir()), str(list(shm.iterdir())))


WARM = os.environ.get("TANDOOR_WARM") == "true"


def main():
    fail = 0
    part = [a for a in ("--main", "--extras", "--warm") if a in sys.argv] or ["--main", "--extras"]  # parts that can run side by side
    for g in [a for a in sys.argv[1:] if not a.startswith("-")]:
        t = tempfile.mkdtemp(prefix="tandoor-test-")
        try:
            c = Check(Path(g).resolve(), Path(t).resolve())
            [dict(zip(("--main", "--extras", "--warm"), (c.all, lambda: (c.extras(), c.saving(), c.folders(), c.homing(), c.fetching()), c.warm)))[x]() for x in part]; print(f"{Path(g).name}: {c.n - len(c.bad)} of {c.n} checks pass"); fail += len(c.bad)
        finally:
            shutil.rmtree(t, ignore_errors=True)
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
