package tandoor;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.regex.Pattern;
import java.util.stream.Collectors;
import javax.tools.ToolProvider;
import tandoor.Worker.*;

/** See android.sh. Everything the steps read is written here, so no built app is needed. */
public final class AndroidTest {
    static Map<String, String> jars = new HashMap<>(); static String android; static Path work; static int failed, passed;

    public static void main(String[] a) throws Exception {
        for (var l : Files.readAllLines(Path.of(a[0]))) jars.put(Path.of(l).getFileName().toString().replaceFirst("-[0-9][^-]*(-jre)?\\.jar$", ""), l);
        android = a[1]; work = Files.createDirectories(Path.of(a[2]));
        test("lookup coverage", AndroidTest::lookupCoverage);
        test("Kotlin compilation fanout", AndroidTest::fanout);
        test("Metro reference edits", AndroidTest::referenceEdits);
        test("transform", AndroidTest::transform); test("transform again", AndroidTest::transformAgain); test("transform a jar", AndroidTest::transformJar); test("hilt", AndroidTest::hilt);
        test("dex history", AndroidTest::dexHistory); test("dex again", AndroidTest::dexAgain); test("dex below 24", AndroidTest::dexOld); test("globals", AndroidTest::globals); test("l8", AndroidTest::l8);
        test("library manifest", AndroidTest::libraryManifest); test("application manifest", AndroidTest::appManifest);
        test("profileable manifest", AndroidTest::profileableManifest);
        System.out.println(passed + " checks passed, " + failed + " failed"); System.exit(failed == 0 ? 0 : 1);
    }

    static void fanout() {
        Path root = work.toAbsolutePath().resolve("project");
        String core = root.resolve("src files/Core.kt").toString();
        String user = root.resolve("User.kt").toString();
        String generated = root.resolve("../out/Helper.kt").normalize().toString();
        var in = new Msg().put("root", root.toString()).put("source", core)
                .put("source", user).put("source", generated);
        var report = new Kotlin.Fanout(in);
        var out = new Msg();
        report.debug("Compile iteration:");
        report.debug("  src files/Core.kt <- was modified");
        report.save(out);
        check("no summary is not zero files", out.m.isEmpty());
        String prefix = "[KOTLIN] compile iteration: ";
        String rel = root.relativize(Path.of(core)).toString();
        report.debug(prefix + rel);
        report.debug(prefix + "User.kt, " + rel + ", " + root.relativize(Path.of(generated)));
        report.save(out);
        check("repeated input across rounds", out.one("rounds").equals("2")
                && out.all("round-size").equals(List.of("1", "3"))
                && out.all("compiled").equals(List.of(core, user, generated)));
        out = new Msg();
        report.debug(prefix + "unknown.kt");
        report.save(out);
        check("incomplete evidence", out.m.isEmpty());
        var ambiguous = new Kotlin.Fanout(in.put("source", root.resolve("User.kt, User.kt").toString()));
        ambiguous.debug(prefix + "User.kt, User.kt");
        ambiguous.save(out);
        check("ambiguous summary", out.m.isEmpty());
    }

    static void lookupCoverage() throws Exception {
        String pkg = "package test.sample\n";
        for (String body : List.of("enum class A { B, C, }", "/** docs */ internal enum class A { B }",
                "const val TEXT = \"ok\"", "const val TEXT = \"\"\"a\nb\"\"\""))
            check("no external references", Names.literalOnly(pkg + body));
        for (String body : List.of("import a.B\nenum class A { B }", "enum class A : T { B }",
                "enum class A { B; fun f() = external() }", "const val TEXT = \"$external\"",
                "const val TEXT = \"a\" + OTHER + \"b\"", "const val TEXT = OTHER",
                "/** /* nested */ enum class A { B }", "@Marker enum class A { B }"))
            check("unknown references", !Names.literalOnly(pkg + body));
        String constants = "object Values {\n    // Values\n    const val A = \"a\"\n\n    const val B = \"https://example.org/\"\n}";
        check("literal object", Names.literalOnly(pkg + constants));
        check("internal and CRLF", Names.literalOnly(pkg + "internal " + constants.replace("\n", "\r\n")));
        for (String extra : List.of("const val C = OTHER", "const val C = \"$OTHER\"", "const val C = \"x\" + OTHER + \"y\"",
                "const val C: String = \"x\"", "@Marker const val C = \"x\"", "val c = other()", "init { other() }",
                "// comment\rval c = other()", "// comment\u2028val c = other()", "/* comment */ val c = other()"))
            check("unproven member", !Names.literalOnly(pkg + constants.replace("// Values", extra)));
        check("supertype", !Names.literalOnly(pkg + constants.replace("Values {", "Values : Base {")));
        check("imports", !Names.literalOnly(pkg + "import other.Values\n" + constants));
        check("second declaration", !Names.literalOnly(pkg + constants + "\nobject Other {\n}"));
        Path file = work.resolve("Literal.kt"), saved = work.resolve("lookups");
        Files.writeString(file, pkg + "enum class A { B }");
        var names = new Names();
        var sources = Set.of(file.toString(), "Tracked.kt");
        names.save(saved, false, sources);
        check("silent tracker", Names.load(saved).get(file.toString()) == Names.UNKNOWN);
        names.of.put("Tracked.kt", Set.of(1L));
        names.save(saved, false, sources);
        check("proved empty", Names.load(saved).get(file.toString()) != Names.UNKNOWN);
        Files.writeString(file, pkg + "fun f() = external()");
        names.save(saved, true, sources);
        check("recheck on merge", Names.load(saved).get(file.toString()) == Names.UNKNOWN);
        Files.writeString(file, pkg + constants);
        names.of.clear();
        names.save(saved, false, sources);
        check("silent tracker with object", Names.load(saved).get(file.toString()) == Names.UNKNOWN);
        names.of.put("Tracked.kt", Set.of(1L));
        names.of.put(file.toString(), Set.of(2L));
        names.save(saved, false, sources);
        check("keep reported reads", Arrays.equals(Names.load(saved).get(file.toString()), new long[] {2L}));
        names.of.remove(file.toString());
        names.save(saved, false, sources);
        long[] row = Names.load(saved).get(file.toString());
        check("proved empty object", row != Names.UNKNOWN && row.length == 0);
        Files.writeString(file, pkg + constants.replace("\"a\"", "EXTERNAL"));
        names.save(saved, true, sources);
        check("object now reads a dependency", Names.load(saved).get(file.toString()) == Names.UNKNOWN);
        Files.delete(file);
        names.save(saved, true, sources);
        check("missing source", Names.load(saved).get(file.toString()) == Names.UNKNOWN);
    }

    static void referenceEdits() throws Exception {
        Path saved = work.resolve("metro-lookups");
        var sources = Set.of("Screen.kt", "Graph.kt");
        var initial = new Names();
        for (String file : sources) {
            initial.recordLookup(file, "demo", null, "before");
            initial.recordLookup(file, "demo", null, "unrelated");
            initial.recordLookup(file, "dev.zacsweers.metro", null, "Provider");
        }
        initial.save(saved, false, sources);
        var partial = new Names(new Msg().put("verify-metro", "true").put("rename-file", "Screen.kt")
            .put("rename-package", "demo").put("rename-from", "before").put("rename-to", "after"));
        partial.recordLookup("Screen.kt", "demo", null, "after");
        partial.recordLookup("Screen.kt", "demo", null, "unrelated");
        check("verified target", partial.save(saved, true, sources));
        var result = Names.load(saved);
        var row = result.get("Screen.kt");
        check("retire even a common ordinary read", Arrays.binarySearch(row, Names.hash("demo", "before")) < 0);
        check("add target", Arrays.binarySearch(row, Names.hash("demo", "after")) >= 0);
        check("keep graph read", Arrays.binarySearch(row, Names.hash("dev.zacsweers.metro", "Provider")) >= 0);
        check("other source unchanged", Arrays.binarySearch(result.get("Graph.kt"), Names.hash("demo", "before")) >= 0);
        initial.save(saved, false, sources);
        partial.clear();
        for (String name : List.of("before", "after", "unrelated")) partial.recordLookup("Screen.kt", "demo", null, name);
        check("both still referenced", partial.save(saved, true, sources));
        check("keep observed old target", Arrays.binarySearch(Names.load(saved).get("Screen.kt"), Names.hash("demo", "before")) >= 0);
        for (var extra : List.of("missing", "scope", "extra", "silent", "plugin")) {
            initial.save(saved, false, sources);
            partial.clear();
            if (!extra.equals("silent")) partial.recordLookup("Screen.kt", extra.equals("scope") ? "other" : "demo", null, "after");
            if (!extra.equals("missing")) partial.recordLookup("Screen.kt", "demo", null, "unrelated");
            if (extra.equals("extra")) partial.recordLookup("Screen.kt", "demo", null, "surprise");
            if (extra.equals("plugin")) partial.recordLookup("Screen.kt", "dev.zacsweers.metro", null, "after");
            check("reject " + extra, !partial.save(saved, true, sources));
        }
        var neutral = new Names(new Msg().put("verify-metro", "true"));
        initial.recordLookup("Screen.kt", "demo", null, "specific");
        initial.save(saved, false, sources);
        byte[] baseline = Files.readAllBytes(saved);
        neutral.recordLookup("Screen.kt", "demo", null, "before");
        neutral.recordLookup("Screen.kt", "demo", null, "unrelated");
        check("neutral edit cannot drop a file-specific lookup", !neutral.save(saved, true, sources));
        neutral.recordLookup("Screen.kt", "demo", null, "specific");
        check("neutral edit can omit shared reads", neutral.save(saved, true, sources));
        check("neutral edit does not replace lookup bytes", Arrays.equals(baseline, Files.readAllBytes(saved)));
        neutral.recordLookup("Screen.kt", "demo", null, "unexpected");
        check("neutral edit cannot introduce reads", !neutral.save(saved, true, sources));
        neutral.clear();
        check("silent tracker cannot prove an edit", !neutral.save(saved, true, sources));

        var batch = new Names(new Msg().put("verify-metro", "true")
            .put("rename-file", "Screen.kt").put("rename-package", "demo")
            .put("rename-from", "before").put("rename-to", "after")
            .put("rename-file", "Screen.kt").put("rename-package", "demo")
            .put("rename-from", "demo.specific").put("rename-to", "other.specific"));
        batch.recordLookup("Screen.kt", "demo", null, "after");
        batch.recordLookup("Screen.kt", "demo", null, "unrelated");
        check("one missing substitution rejects the batch", !batch.save(saved, true, sources));
        check("rejection leaves original rows intact", Arrays.equals(baseline, Files.readAllBytes(saved)));
        batch.recordLookup("Screen.kt", "other", null, "specific");
        check("verify import and name together", batch.save(saved, true, sources));
        row = Names.load(saved).get("Screen.kt");
        check("retire old scope", Arrays.binarySearch(row, Names.hash("demo", "specific")) < 0);
        check("record new scope", Arrays.binarySearch(row, Names.hash("other", "specific")) >= 0);

        var star = new Names(new Msg().put("verify-metro", "true")
            .put("rename-file", "Screen.kt").put("rename-package", "demo")
            .put("rename-from", "*").put("rename-to", "*one|two"));
        initial.save(saved, false, sources);
        for (String bad : List.of("unknown", "third", "missing", "ok")) {
            star.clear();
            for (String name : List.of("before", "unrelated", "specific")) {
                if (!bad.equals("missing") || !name.equals("specific")) star.recordLookup("Screen.kt", "demo", null, name);
                star.recordLookup("Screen.kt", "one", null, name);
                star.recordLookup("Screen.kt", "two", null, name);
            }
            if (bad.equals("unknown")) star.recordLookup("Screen.kt", "one", null, "surprise");
            if (bad.equals("third")) star.recordLookup("Screen.kt", "three", null, "specific");
            check("star probes " + bad, bad.equals("ok") == star.save(saved, true, sources));
            if (!bad.equals("ok")) check("rejected star leaves original rows", Arrays.equals(baseline, Files.readAllBytes(saved)));
        }
        var drop = new Names(new Msg().put("verify-metro", "true")
            .put("rename-file", "Screen.kt").put("rename-package", "demo")
            .put("rename-from", "*one|two").put("rename-to", "*"));
        for (String name : List.of("before", "unrelated", "specific")) drop.recordLookup("Screen.kt", "demo", null, name);
        check("remove both stars", drop.save(saved, true, sources));
        check("retire only wildcard probes", Arrays.equals(baseline, Files.readAllBytes(saved)));

        // An implicit receiver lookup survives the change from an
        // explicit extension import to a star. It must already be present.
        var extension = new Names();
        extension.recordLookup("Screen.kt", "one", null, "decorate");
        extension.recordLookup("Screen.kt", "ui.Sheet", null, "decorate");
        extension.recordLookup("Graph.kt", "demo", null, "graph");
        extension.save(saved, false, sources);
        byte[] explicit = Files.readAllBytes(saved);
        for (String mode : List.of("new receiver", "missing receiver", "missing package", "missing import", "ok")) {
            var ic = new Names(new Msg().put("verify-metro", "true").put("modified", "Screen.kt")
                .put("rename-file", "Screen.kt").put("rename-package", "demo").put("rename-from", "*").put("rename-to", "*one")
                .put("rename-file", "Screen.kt").put("rename-package", "demo").put("rename-from", "one.decorate").put("rename-to", "decorate"));
            if (!mode.equals("missing receiver")) ic.recordLookup("Screen.kt", "ui.Sheet", null, "decorate");
            if (!mode.equals("missing package")) ic.recordLookup("Screen.kt", "demo", null, "decorate");
            if (!mode.equals("missing import")) ic.recordLookup("Screen.kt", "one", null, "decorate");
            if (mode.equals("new receiver")) ic.recordLookup("Screen.kt", "ui.Other", null, "decorate");
            check("extension star " + mode, ic.save(saved, true, sources) == mode.equals("ok"));
            if (!mode.equals("ok")) check("failed star is atomic", Arrays.equals(explicit, Files.readAllBytes(saved)));
        }
        extension.recordLookup("Screen.kt", "demo", null, "decorate");
        byte[] accepted = Files.readAllBytes(saved);
        extension.save(saved, false, sources);
        check("keep receiver and add package probe", Arrays.equals(accepted, Files.readAllBytes(saved)));

        for (String scope : List.of("kotlin.String", "demo.Title")) {
            var previous = new Names();
            previous.recordLookup("Screen.kt", scope, null, "lowercase");
            previous.recordLookup("Graph.kt", "demo", null, "graph");
            previous.save(saved, false, sources);
            var call = new Names(new Msg().put("verify-metro", "true").put("modified", "Screen.kt")
                .put("ledger-source", "Screen.kt").put("ledger-source", "Graph.kt")
                .put("rename-file", "Screen.kt").put("rename-package", "demo")
                .put("rename-from", "lowercase").put("rename-to", "toString"));
            call.recordLookup("Screen.kt", scope, null, "toString");
            check("isolated call on " + scope, call.save(saved, true, sources) == scope.equals("kotlin.String"));
        }

        // A partial compile can omit graph reads even in files it recompiles
        // unchanged. An edited second file cannot establish that omission.
        var files = Set.of("Screen.kt", "Other.kt", "Graph.kt");
        var full = new Names();
        for (var file : files) {
            full.recordLookup(file, "demo", null, "Widget");
            full.recordLookup(file, "graph", null, "SharedService");
        }
        full.recordLookup("Screen.kt", "base.Parent", null, "Widget");
        for (var mode : List.of("changed", "present", "wrong receiver", "ok")) {
            full.save(saved, false, files);
            byte[] original = Files.readAllBytes(saved);
            var msg = new Msg().put("verify-metro", "true").put("modified", "Screen.kt")
                .put("rename-file", "Screen.kt").put("rename-package", "app")
                .put("rename-from", "demo.Widget").put("rename-to", "demo.Widget as Item");
            if (mode.equals("changed")) msg.put("modified", "Other.kt");
            var ic = new Names(msg);
            ic.recordLookup("Screen.kt", "demo", null, "Widget");
            ic.recordLookup("Screen.kt", mode.equals("wrong receiver") ? "base.Other" : "base.Parent", null, "Item");
            ic.recordLookup("Other.kt", "demo", null, "Widget");
            if (mode.equals("present")) ic.recordLookup("Other.kt", "graph", null, "SharedService");
            check("alias graph evidence " + mode, ic.save(saved, true, files) == mode.equals("ok"));
            if (!mode.equals("ok")) check("failed alias is atomic", Arrays.equals(original, Files.readAllBytes(saved)));
        }
        long[] aliased = Names.load(saved).get("Screen.kt");
        check("shared graph lookup restored", Arrays.binarySearch(aliased, Names.hash("graph", "SharedService")) >= 0);
        check("old receiver probe retired", Arrays.binarySearch(aliased, Names.hash("base.Parent", "Widget")) < 0);
        check("new receiver probe saved", Arrays.binarySearch(aliased, Names.hash("base.Parent", "Item")) >= 0);

        // Changing a parameter type is not evidence that an ordinary read
        // shared by all sources can be copied into the new row.
        for (String mode : List.of("silent", "ordinary", "new witness read", "whole", "ok")) {
            full.save(saved, false, files);
            byte[] original = Files.readAllBytes(saved);
            var sig = new Names(new Msg().put("verify-metro", "true")
                .put("modified", "Screen.kt").put("modified", "Other.kt").put("witness", "Other.kt"));
            sig.recordLookup("Other.kt", "demo", null, "Widget");
            if (!mode.equals("silent")) sig.recordLookup("Screen.kt", "demo", null, "NewType");
            if (!mode.equals("ordinary") && !mode.equals("silent")) sig.recordLookup("Screen.kt", "demo", null, "Widget");
            if (mode.equals("new witness read")) sig.recordLookup("Other.kt", "demo", null, "NewType");
            if (mode.equals("whole")) sig.recordLookup("Graph.kt", "demo", null, "Widget");
            check("signature evidence " + mode, sig.save(saved, true, files) == mode.equals("ok"));
            if (!mode.equals("ok")) check("rejected signature is atomic", Arrays.equals(original, Files.readAllBytes(saved)));
        }
        row = Names.load(saved).get("Screen.kt");
        check("signature retains witnessed plugin read", Arrays.binarySearch(row, Names.hash("graph", "SharedService")) >= 0);
        check("signature retires receiver", Arrays.binarySearch(row, Names.hash("base.Parent", "Widget")) < 0);
        check("signature records new type", Arrays.binarySearch(row, Names.hash("demo", "NewType")) >= 0);
    }

    // --- transform

    static final String MARKS = "package dagger.hilt.android; public @interface AndroidEntryPoint { }";
    static Path screens(String name, String base) throws Exception {
        return compile(name, "dagger/hilt/android/AndroidEntryPoint.java", MARKS,
            "a/Screen.java", "package a; @dagger.hilt.android.AndroidEntryPoint public class Screen extends Base { public Screen() { super(); } @Override protected void start() { super.start(); } }",
            "a/Hilt_Screen.java", "package a; public class Hilt_Screen extends Base { @Override protected void start() { super.start(); } }",
            "a/Base.java", "package a; public class Base " + (base.isEmpty() ? "{" : base) + " protected void start() { } }",
            "a/Net.java", "package a; public class Net { public static Object load(java.net.URL u) throws Exception { return u.openConnection(); } }",
            "a/R.java", "package a; public class R { public static int x = 1; }");
    }
    static String[] tools() { return list("asm", "asm-commons", "asm-tree", "asm-analysis", "gradle-api", "hilt-android-gradle-plugin", "perf-plugin", "guava", "slf4j-api", "kotlin-stdlib"); }
    static String[] jacoco() { return list("org.jacoco.core", "asm", "asm-commons", "asm-tree"); }

    static void transform() throws Exception {
        var in = screens("t1", ""); var out = work.resolve("t1.out");
        var r = ok(Transform::run, "in", in, "out", out, "hilt", true, "tool", tools(), "boot", android);
        check("hilt touches one class", r.one("touched").equals("1")); check("the superclass is Hilt's", superOf(out.resolve("a/Screen.class")).equals("a/Hilt_Screen"));
        check("others are copied as they are", same(in.resolve("a/Base.class"), out.resolve("a/Base.class")));
        r = ok(Transform::run, "in", in, "out", out, "hilt", true, "perf", true, "tool", tools(), "jacoco", jacoco(), "boot", android, "threads", 2);
        check("firebase wraps the call", has(out.resolve("a/Net.class"), "FirebasePerfUrlConnection")); check("jacoco counts", has(out.resolve("a/Net.class"), "$jacocoInit"));
        check("jacoco leaves R alone", !has(out.resolve("a/R.class"), "$jacocoInit"));
        no("must be true or false", Transform::run, "in", in, "out", out, "perf", "yes");
        no("no such jar or folder", Transform::run, "in", in.resolve("nope.jar"), "out", work.resolve("x.jar"));
    }
    static void transformAgain() throws Exception {
        var in = screens("t2", ""); var out = work.resolve("t2.out"); Object[] all = { "in", in, "out", out, "hilt", true, "perf", true, "tool", tools(), "boot", android, "state", work.resolve("t2.state") };
        ok(Transform::run, all); var before = tree(out);
        var r = ok(Transform::run, plus(all, "changed", "a/Net.class")); check("only the changed class", r.one("classes").equals("1")); check("nothing new to write", r.all("wrote").isEmpty()); check("same result", equal(before, tree(out)));
        // Base now implements an interface. Others may look at that, so all are done again.
        screens("t2", "implements Runnable { public void run() { } class Other { }"); r = ok(Transform::run, plus(all, "changed", "a/Base.class", "changed", "a/Base$Other.class")); check("a new interface does all again", Integer.parseInt(r.one("classes")) == 7);
        Files.delete(in.resolve("a/Base$Other.class")); r = ok(Transform::run, plus(all, "changed", "a/Base$Other.class")); check("a class that is gone", !Files.exists(out.resolve("a/Base$Other.class")) && r.all("wrote").contains("a/Base$Other.class"));
    }
    static void transformJar() throws Exception {
        var in = screens("t3", ""); var jar = work.resolve("t3.jar"); ok(Transform::run, "in", in, "out", jar);
        var aar = work.resolve("t3.aar"); try (var z = new java.util.zip.ZipOutputStream(Files.newOutputStream(aar))) { z.putNextEntry(new java.util.zip.ZipEntry("classes.jar")); z.write(Files.readAllBytes(jar)); }
        ok(Transform::run, "in", aar, "out", work.resolve("t3b.jar"), "threads", 3); check("jar and aar give the same", same(jar, work.resolve("t3b.jar")));
        no("is there twice", Transform::run, "in", aar, "in", jar, "out", work.resolve("t3c.jar")); check("nothing half written", !Files.exists(work.resolve("t3c.jar")) && !Files.exists(work.resolve("t3c.jar.part")));
    }

    // --- hilt

    static void hilt() throws Exception {
        var in = compile("h", "dagger/hilt/internal/aggregatedroot/AggregatedRoot.java", "package dagger.hilt.internal.aggregatedroot; public @interface AggregatedRoot { String root(); String rootPackage(); String[] rootSimpleNames(); String originatingRoot(); String originatingRootPackage(); String[] originatingRootSimpleNames(); Class<?> rootAnnotation(); String rootComponentPackage(); String[] rootComponentSimpleNames(); }",
            "dagger/hilt/android/HiltAndroidApp.java", "package dagger.hilt.android; public @interface HiltAndroidApp { }",
            "dagger/hilt/internal/aggregatedroot/codegen/_a_App.java", "package dagger.hilt.internal.aggregatedroot.codegen; @dagger.hilt.internal.aggregatedroot.AggregatedRoot(root = \"a.App\", rootPackage = \"a\", rootSimpleNames = \"App\", originatingRoot = \"a.App\", originatingRootPackage = \"a\", originatingRootSimpleNames = \"App\", rootAnnotation = dagger.hilt.android.HiltAndroidApp.class, rootComponentPackage = \"dagger.hilt.components\", rootComponentSimpleNames = \"SingletonComponent\") public class _a_App { }",
            "a/Other.java", "package a; class Other { }");
        var out = work.resolve("h.out"); var step = Tools.step("tandoor.Hilt", "tool"); Object[] all = { "in", in, "out", out, "tool", list("hilt-android-gradle-plugin", "asm", "javapoet", "kotlin-stdlib", "slf4j-api") };
        var r = ok(step, all); check("one marker", r.one("markers").equals("1") && r.one("roots").equals("1")); check("the tree is written", Files.readString(out.resolve("a/App_ComponentTreeDeps.java")).contains("_a_App.class"));
        Files.delete(in.resolve("a/Other.class")); r = ok(step, plus(all, "digest", r.one("digest"))); check("other classes do not matter", r.one("same").equals("true"));
        Files.delete(in.resolve("dagger/hilt/internal/aggregatedroot/codegen/_a_App.class")); r = ok(step, plus(all, "digest", r.one("digest"))); check("without a root nothing is left", r.one("roots").equals("0") && tree(out).isEmpty());
    }

    // --- dex

    static Path shapes(String name, String greet, String user) throws Exception {
        return compile(name, "b/Greeter.java", "package b; public interface Greeter { default String hi() { return \"" + greet + "\"; } String name(); }",
            "b/Tom.java", "package b; public class Tom implements Greeter { public String name() { return \"Tom\"; } }",
            "b/User.java", "package b; public class User { int n; Runnable r() { return () -> n++; } String s(int i) { return i + \"" + user + "\"; } }",
            "b/Nest.java", "package b; public class Nest { private int x; static class In { int f(Nest n) { return n.x; } } }");
    }
    static Object[] dexing(Path in, String out, int min) { return new Object[] { "in", in, "out", work.resolve(out), "perClass", true, "debug", true, "minSdk", min, "library", android, "d8", list("builder"), "globals", "universal", "graph", work.resolve(out + ".graph") }; }
    static void dexHistory() {
        var key = new Tools.DexMerge.Key(AndroidTest.class, "test", 24, "inputs");
        var history = new Tools.DexMerge();
        var block = new byte[1 << 20];
        var names = new HashSet<String>();
        for (int i = 0; i < 24; i++) {
            var name = "part" + i;
            history.remember(name, block); names.add(name);
        }
        history.save(key, Set.of("part0"));
        check("incomplete output not saved", history.lookup(key) == null);
        history.save(key, names);
        check("complete result fits", history.lookup(key).size() == 24);
        var large = new Tools.DexMerge.Key(AndroidTest.class, "test", 24, "larger");
        history.remember("more", new byte[1]); names.add("more"); history.save(large, names);
        var next = new Tools.DexMerge();
        check("over budget drops all parts", next.lookup(large) == null && next.lookup(key).size() == 24);
    }
    static void dexAgain() throws Exception {
        for (int min : new int[] { 21, 24 }) {
            var name = "d" + min; var in = shapes(name, "Hello", "a"); var all = dexing(in, name + ".out", min); var out = work.resolve(name + ".out");
            var r = ok(Dex::run, all); check(min + ": one file for each class", r.all("wrote").size() == 5 && r.one("full").equals("true"));
            var firstUser = Files.readAllBytes(out.resolve("b/User.dex"));
            r = ok(Dex::run, plus(all, "changed", "b/User.class")); check(min + ": nothing new", r.one("classes").equals("1") && r.all("wrote").isEmpty());
            shapes(name, "Good day", "b"); r = ok(Dex::run, plus(all, "changed", "b/Greeter.class", "changed", "b/User.class"));
            // Below 24 a class that implements an interface carries bridges to its default methods.
            check(min + ": and who depends on it", r.one("full").equals("false") && r.one("classes").equals(min < 24 ? "3" : "2")); var changed = tree(out);
            r = ok(Dex::run, dexing(in, name + ".again", min)); check(min + ": as if all were done", equal(changed, tree(work.resolve(name + ".again"))));
            Files.delete(in.resolve("b/Tom.class")); r = ok(Dex::run, plus(all, "changed", "b/Tom.class")); check(min + ": a class that is gone", r.all("wrote").equals(List.of("b/Tom.dex")) && !Files.exists(out.resolve("b/Tom.dex")));
            var merged = work.resolve(name + ".merged"); ok(Tools.step("tandoor.D8Tool$Merge", "d8"), "in", out, "out", merged, "debug", true, "minSdk", min, "d8", list("builder")); check(min + ": merged into one", tree(merged).keySet().equals(Set.of("classes.dex")));
            var merge = Tools.step("tandoor.D8Tool$Merge", "d8");
            var base = new Object[] { "in", out, "out", merged, "d8", list("builder") };
            var inputs = plus(base, "remember", "settings");
            var request = plus(inputs, "debug", true, "minSdk", min);
            var original = tree(merged);
            check("ordinary merge did not seed history", ok(merge, request).all("restored").isEmpty());
            Files.write(out.resolve("b/Tom.dex"), changed.get("b/Tom.dex"));
            check("extra class is a miss", ok(merge, request).all("restored").isEmpty());
            var alternative = tree(merged);
            check("different merge", !equal(original, alternative));
            Files.delete(out.resolve("b/Tom.dex"));
            Files.write(merged.resolve("classes.dex"), new byte[original.get("classes.dex").length]);
            Files.write(merged.resolve("classes2.dex"), new byte[1]);
            check("undo replaces every output", ok(merge, request).one("restored").equals("true") && equal(original, tree(merged)));
            Files.write(out.resolve("b/Tom.dex"), changed.get("b/Tom.dex"));
            check("redo restores second merge", ok(merge, request).one("restored").equals("true") && equal(alternative, tree(merged)));
            Files.delete(merged.resolve("classes.dex"));
            check("a hit repairs a missing file", ok(merge, request).all("wrote").equals(List.of("classes.dex")) && equal(alternative, tree(merged)));
            check("unchanged output is left alone", ok(merge, request).all("wrote").isEmpty());
            check("release never restores", ok(merge, plus(inputs, "debug", false, "minSdk", min)).all("restored").isEmpty());
            var metadata = work.resolve(name + ".json");
            check("metadata still written", ok(merge, plus(request, "about", metadata)).all("restored").isEmpty() && Files.size(metadata) > 0);
            check("global inputs bypass history", ok(merge, plus(request, "globals", Files.createDirectories(work.resolve("empty")))).all("restored").isEmpty());
            no("must be a number", merge, plus(request, "threads", "invalid"));
            check("without opt-in", ok(merge, "in", out, "out", merged, "d8", list("builder"), "debug", true, "minSdk", min).all("restored").isEmpty());
            check("different min SDK", ok(merge, plus(inputs, "debug", true, "minSdk", min + 1)).all("restored").isEmpty());
            var other = plus(base, "remember", "other settings", "debug", true, "minSdk", min);
            check("locked inputs changed", ok(merge, other).all("restored").isEmpty());
            check("third merge evicted first", ok(merge, request).all("restored").isEmpty());
            check("another D8 loader", ok(merge, plus(request, "d8", list("builder"))).all("restored").isEmpty());
            check("original loader still hits", ok(merge, request).on("restored"));
            Files.move(out.resolve("b/Tom.dex"), out.resolve("b/Renamed.dex"));
            check("different input origins", ok(merge, request).all("restored").isEmpty());
            Files.move(out.resolve("b/Renamed.dex"), out.resolve("b/Tom.dex"));
            check("return to original origins", ok(merge, request).on("restored"));
            Files.write(out.resolve("b/User.dex"), firstUser);
            check("same paths, different bytes", ok(merge, request).all("restored").isEmpty() && !equal(alternative, tree(merged)));
            Files.write(out.resolve("b/User.dex"), new byte[firstUser.length]);
            no("D8 failed", merge, request);
            Files.write(out.resolve("b/User.dex"), firstUser);
            check("failure kept prior good result", ok(merge, request).on("restored"));
            // The pinned D8 reports a warning for an unsupported API level.
            String first = null;
            for (int i = 0; i < 2; i++) {
                var log = new Log(); var result = new Msg();
                merge.run(msg(plus(inputs, "debug", true, "minSdk", 1000)), result, log);
                var text = log.text.toString();
                check("warnings survive repeat", !result.on("restored") && text.contains("w: ") && (first == null || first.equals(text)));
                first = text;
            }
        }
    }
    static void dexOld() throws Exception {
        var all = shapes("o", "Hello", "a"); var lib = Files.createDirectories(work.resolve("o.lib/b")); Files.move(all.resolve("b/Greeter.class"), lib.resolve("Greeter.class"), StandardCopyOption.REPLACE_EXISTING);
        ok(Dex::run, plus(dexing(all, "o.with", 21), "dexClasspath", work.resolve("o.lib"))); check("the bridge to another module's default method", has(work.resolve("o.with/b/Tom.dex"), "Greeter$-CC"));
        no("needs no dexClasspath", Dex::run, plus(dexing(all, "o.no", 24), "dexClasspath", work.resolve("o.lib")));
        no("need perClass", Dex::run, "in", all, "out", work.resolve("o.no"), "debug", true, "minSdk", 24, "library", android, "d8", list("builder"), "graph", work.resolve("o.g"));
    }
    static void globals() throws Exception {
        var in = compile("g", "c/Point.java", "package c; public record Point(int x, int y) { }"); Object[] all = { "in", in, "out", work.resolve("g.out"), "debug", false, "minSdk", 24, "library", android, "d8", list("builder") };
        no("global synthetics", Dex::run, all);
        var g = work.resolve("g.globals"); ok(Dex::run, plus(all, "globals", g)); check("kept for the merge", tree(g).containsKey("global.globals"));
        ok(Tools.step("tandoor.D8Tool$Merge", "d8"), "in", work.resolve("g.out"), "globals", g, "out", work.resolve("g.merged"), "debug", false, "minSdk", 24, "d8", list("builder")); check("and in the merged dex once", has(work.resolve("g.merged/classes.dex"), "Lcom/android/tools/r8/RecordTag;"));
        ok(Tools.step("tandoor.D8Tool$Globals", "d8"), "out", work.resolve("g.all"), "minSdk", 24, "library", android, "d8", list("builder")); check("or in the dex for all", has(work.resolve("g.all/classes.dex"), "Lcom/android/tools/r8/RecordTag;"));
    }
    static void l8() throws Exception {
        Object[] all = { "in", jars.get("desugar_jdk_libs"), "in", jars.get("desugar_jdk_libs_configuration"), "desugarLib", jars.get("desugar_jdk_libs_configuration"), "out", work.resolve("l8"), "minSdk", 24, "library", android, "d8", list("builder"), "threads", 2 };
        var step = Tools.step("tandoor.D8Tool$L8", "d8"); no("not supported yet", step, plus(all, "debug", false)); ok(step, plus(all, "debug", true)); check("java.time for old versions", has(work.resolve("l8/classes1000.dex"), "Lj$/time/TimeConversions;"));
    }

    // --- manifests

    static String[] merger() { return list("manifest-merger", "common", "sdk-common", "sdklib", "guava", "gson", "kotlin-stdlib"); }
    static String xml(String root, String body) { return "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" xmlns:tools=\"http://schemas.android.com/tools\"" + root + ">" + body + "</manifest>"; }
    static void libraryManifest() throws Exception {
        var main = write("ml/main.xml", xml("", "<application><activity android:name=\".Lib\" android:label=\"${label}\"/></application>")); var step = Tools.step("tandoor.Manifest", "tool"); var out = work.resolve("ml/out.xml"); var aapt = work.resolve("ml/aapt.xml");
        ok(step, "tool", merger(), "kind", "library", "main", main, "namespace", "a.lib", "package", "a.lib", "minSdk", 24, "out", out, "aaptOut", aapt);
        check("names are complete, placeholders stay", has(out, "android:name=\"a.lib.Lib\"") && has(out, "${label}") && has(out, "minSdkVersion=\"24\"")); check("for aapt2 without the dollar", !has(aapt, "${label}"));
        ok(step, "tool", merger(), "kind", "library", "main", work.resolve("ml/none.xml"), "namespace", "a.lib", "package", "a.lib", "minSdk", 24, "out", out); check("a library without a manifest", has(out, "package=\"a.lib\""));
        no("is for an application", step, "tool", merger(), "kind", "library", "main", main, "namespace", "a.lib", "out", out, "debug", true);
    }
    static void profileableManifest() throws Exception {
        var step = Tools.step("tandoor.Manifest", "tool");
        var main = write("profile/main.xml", xml("", "<application/>"));
        var out = work.resolve("profile/out.xml");
        Object[] base = {"tool", merger(), "kind", "application", "main", main, "namespace", "a.app",
                "package", "a.app", "minSdk", 24, "legacyJni", false, "out", out};
        ok(step, plus(base, "compileSdk", 30));
        var original = Files.readString(out);
        check("no profiling by default", !original.contains("<profileable"));
        for (int sdk : new int[]{29, 30, 36}) {
            ok(step, plus(base, "compileSdk", sdk, "profileable", true));
            check("shell profiling on SDK " + sdk, has(out, "<profileable") && has(out, "android:shell=\"true\""));
            check("enabled since SDK 30", has(out, "android:enabled=\"true\"") == (sdk >= 30));
        }
        ok(step, plus(base, "compileSdk", 30, "profileable", false));
        check("disabling profiling restores the original manifest", Files.readString(out).equals(original));
    }
    static void appManifest() throws Exception {
        var step = Tools.step("tandoor.Manifest", "tool"); var out = work.resolve("ma/out.xml");
        var main = write("ma/main.xml", xml("", "\n<application android:label=\"${title}\" android:allowBackup=\"true\" tools:ignore=\"x\"/>")); var debug = write("ma/debug.xml", xml("", "<uses-permission android:name=\"p.Debug\"/>"));
        var one = write("ma/one.xml", xml(" package=\"a.one\"", "<uses-permission android:name=\"p.One\"/>")); var aar = work.resolve("ma/two.aar"); try (var z = new java.util.zip.ZipOutputStream(Files.newOutputStream(aar))) { z.putNextEntry(new java.util.zip.ZipEntry("AndroidManifest.xml")); z.write(xml(" package=\"a.two\"", "<uses-permission android:name=\"p.Two\"/>").getBytes()); }
        Object[] all = { "tool", merger(), "kind", "application", "main", main, "overlay", debug, "namespace", "a.app", "package", "a.app.debug", "versionCode", 7, "versionName", "1.2", "minSdk", 24, "targetSdk", 36, "compileSdk", 37, "debug", true, "placeholder", "title\tMy app", "out", out };
        no("misses 'legacyJni'", step, all); all = plus(all, "legacyJni", false);
        ok(step, plus(all, "dep", ":one\t" + one, "dep", "g:two:1\t" + aar)); var text = Files.readString(out);
        check("ids, versions and switches", text.contains("package=\"a.app.debug\"") && text.contains("versionCode=\"7\"") && text.contains("debuggable=\"true\"") && text.contains("extractNativeLibs=\"false\"") && text.contains("label=\"My app\"") && !text.contains("tools:"));
        check("in the order given", text.contains("p.Debug") && text.indexOf("p.One") > 0 && text.indexOf("p.One") < text.indexOf("p.Two"));
        var clash = write("ma/clash.xml", xml(" package=\"a.clash\"", "<application android:allowBackup=\"false\"/>"));
        no("main.xml:2:", step, "tool", merger(), "kind", "application", "main", main, "namespace", "a.app", "package", "a.app", "minSdk", 24, "legacyJni", false, "placeholder", "title\tMy app", "out", out, "dep", ":clash\t" + clash); no("not there", step, plus(all, "dep", ":gone\t" + work.resolve("gone.xml")));
    }

    // --- helpers

    interface Body { void run() throws Exception; }
    static void test(String name, Body b) { System.out.println(name); try { b.run(); } catch (Throwable e) { failed++; System.out.println("  FAILED: " + e); if (!(e instanceof AssertionError)) e.printStackTrace(System.out); } }
    static void check(String what, boolean yes) { if (yes) passed++; else { failed++; System.out.println("  FAILED: " + what); } }
    static Msg msg(Object... kv) {
        var m = new Msg(); for (int i = 0; i < kv.length; i += 2) { if (kv[i + 1] instanceof String[] l) for (var x : l) m.put((String) kv[i], x); else m.put((String) kv[i], kv[i + 1].toString()); } return m;
    }
    static Object[] plus(Object[] a, Object... b) { var r = Arrays.copyOf(a, a.length + b.length); System.arraycopy(b, 0, r, a.length, b.length); return r; }
    static Msg ok(Step s, Object... kv) throws Exception { var out = new Msg(); var log = new Log(); try { s.run(msg(kv), out, log); } catch (Failed e) { throw new AssertionError(e.getMessage() + "\n" + log.text); } return out; }
    static void no(String why, Step s, Object... kv) throws Exception {
        var log = new Log(); try { s.run(msg(kv), new Msg(), log); } catch (Failed e) { check("says: " + why + ", but it was: " + e.getMessage() + "\n" + log.text, (log.text + e.getMessage()).contains(why)); return; }
        check("should have failed: " + why, false);
    }
    static String[] list(String... names) { return Arrays.stream(names).map(n -> Objects.requireNonNull(jars.get(n), n)).toArray(String[]::new); }
    static Path write(String name, String text) throws IOException { var p = work.resolve(name); Files.createDirectories(p.getParent()); return Files.writeString(p, text); }
    static Path compile(String name, String... files) throws Exception {
        var src = work.resolve(name + ".src"); var out = Files.createDirectories(work.resolve(name)); var args = new ArrayList<>(List.of("-nowarn", "-proc:none", "--release", "17", "-d", out.toString()));
        for (int i = 0; i < files.length; i += 2) args.add(write(name + ".src/" + files[i], files[i + 1]).toString());
        var err = new ByteArrayOutputStream(); if (ToolProvider.getSystemJavaCompiler().run(null, err, err, args.toArray(String[]::new)) != 0) throw new IllegalStateException(err.toString()); return out;
    }
    static Map<String, byte[]> tree(Path d) throws IOException { if (!Files.isDirectory(d)) return Map.of(); try (var w = Files.walk(d)) { var r = new TreeMap<String, byte[]>(); for (var f : w.filter(Files::isRegularFile).collect(Collectors.toList())) r.put(d.relativize(f).toString(), Files.readAllBytes(f)); return r; } }
    static boolean equal(Map<String, byte[]> a, Map<String, byte[]> b) { return a.keySet().equals(b.keySet()) && a.keySet().stream().allMatch(k -> Arrays.equals(a.get(k), b.get(k))); }
    static boolean same(Path a, Path b) throws IOException { return Files.mismatch(a, b) < 0; }
    static boolean has(Path f, String text) throws IOException { return new String(Files.readAllBytes(f), StandardCharsets.ISO_8859_1).contains(text); }
    static String superOf(Path c) throws Exception { var o = new ByteArrayOutputStream(); java.util.spi.ToolProvider.findFirst("javap").get().run(new PrintStream(o), System.err, c.toString()); var m = Pattern.compile("extends (\\S+)").matcher(o.toString()); return m.find() ? m.group(1).replace('.', '/') : ""; }
}
