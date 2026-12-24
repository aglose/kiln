package kiln.run;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.regex.Pattern;
import org.junit.runner.*;
import org.junit.runner.manipulation.*;
import org.junit.runner.notification.*;

/**
 * Runs JUnit 4 tests in a process of their own, with the class path of the module they belong to. Kiln compiles this against the project's JUnit.
 * The only argument is a file of lines `name<TAB>value`: class (repeats, in the order to run), only (patterns, repeats), xml (folder for JUnit's XML files) and out:
 * the file for what happened, written as it happens, so that something is left when the process dies.
 *
 *   begin CLASS          test CLASS NAME passed|failed|skipped MILLISECONDS MESSAGE TRACE          end CLASS MILLISECONDS
 */
public final class Tests {
    private static final PrintStream OUT = System.out, ERR = System.err;
    private static Writer to;
    private record Case(String cls, String name, String how, long ms, String message, String trace) { }

    public static void main(String[] a) {
        // Threads that a test left behind must not keep the process, however this ends.
        int code = 0; try { all(a); } catch (Throwable e) { code = 1; try { ERR.println("Kiln could not run the tests: " + trace(e)); } catch (Throwable x) { } }
        System.exit(code);
    }
    private static void all(String[] a) throws Exception {
        var in = new HashMap<String, List<String>>();
        for (var l : Files.readAllLines(Path.of(a[0]))) { int t = l.indexOf('\t'); in.computeIfAbsent(l.substring(0, t), k -> new ArrayList<>()).add(l.substring(t + 1)); }
        // Kiln holds the other end. When it is gone, nobody wants the result any more.
        var end = System.in; System.setIn(new ByteArrayInputStream(new byte[0]));
        var watch = new Thread(() -> { try { while (end.read() >= 0) { } } catch (IOException e) { } Runtime.getRuntime().halt(3); }, "kiln"); watch.setDaemon(true); watch.start();
        to = Files.newBufferedWriter(Path.of(in.get("out").get(0))); var xml = Path.of(in.get("xml").get(0)); var only = in.getOrDefault("only", List.of()).stream().map(Tests::pattern).toList();
        for (var c : in.getOrDefault("class", List.of())) run(c, only, xml);
        to.close();
    }

    private static void run(String name, List<Pattern> only, Path xml) throws Exception {
        var cases = new ArrayList<Case>(); var stdout = new ByteArrayOutputStream(); var stderr = new ByteArrayOutputStream(); long start = System.currentTimeMillis(), t0 = System.nanoTime(); say("begin", name);
        System.setOut(new PrintStream(stdout, true, StandardCharsets.UTF_8)); System.setErr(new PrintStream(stderr, true, StandardCharsets.UTF_8));
        try {
            // Not started yet, as in Gradle: a class that cannot start is a failure of its tests, not of the run.
            var request = Request.aClass(Class.forName(name, false, Thread.currentThread().getContextClassLoader())); var runner = request.getRunner(); boolean some = true;
            if (!only.isEmpty() && only.stream().noneMatch(p -> p.matcher(name).matches())) try { new Pick(name, only).apply(runner); } catch (NoTestsRemainException e) { some = false; }
            if (some) { var n = new RunNotifier(); n.addListener(new Watch(name, cases)); runner.run(n); }
        } catch (Throwable e) { add(cases, new Case(name, "initializationError", "failed", 0, message(e), trace(e))); }
        System.out.flush(); System.err.flush(); System.setOut(OUT); System.setErr(ERR); long ms = (System.nanoTime() - t0) / 1_000_000;
        if (!cases.isEmpty()) Files.writeString(xml.resolve("TEST-" + name + ".xml"), xml(name, cases, start, ms, stdout.toString(StandardCharsets.UTF_8), stderr.toString(StandardCharsets.UTF_8)));
        say("end", name, "" + ms);
    }

    private static final class Watch extends RunListener {
        private final String name; private final List<Case> cases; private final Map<Description, Long> began = new HashMap<>(); private final Map<Description, Failure> bad = new HashMap<>(); private final Set<Description> skipped = new HashSet<>();
        Watch(String name, List<Case> cases) { this.name = name; this.cases = cases; }
        @Override public synchronized void testStarted(Description d) { began.put(d, System.nanoTime()); }
        @Override public synchronized void testAssumptionFailure(Failure f) { if (began.containsKey(f.getDescription())) skipped.add(f.getDescription()); }
        @Override public synchronized void testFailure(Failure f) {
            var d = f.getDescription(); if (began.containsKey(d)) { bad.putIfAbsent(d, f); return; }
            put(d, "failed", 0, f);   // before or after all tests of the class
        }
        @Override public synchronized void testFinished(Description d) { long ms = (System.nanoTime() - began.remove(d)) / 1_000_000; var f = bad.remove(d); put(d, f != null ? "failed" : skipped.remove(d) ? "skipped" : "passed", ms, f); }
        @Override public synchronized void testIgnored(Description d) { if (d.isSuite()) { if (d.getChildren().isEmpty()) put(d, "skipped", 0, null); else d.getChildren().forEach(this::testIgnored); } else put(d, "skipped", 0, null); }
        private void put(Description d, String how, long ms, Failure f) {
            var c = d.getClassName() == null ? name : d.getClassName(); var m = d.getMethodName() == null ? f == null ? d.getDisplayName() : "initializationError" : d.getMethodName();
            add(cases, new Case(c, m, how, ms, f == null ? "" : message(f.getException()), f == null ? "" : trace(f.getException())));
        }
    }
    private static final class Pick extends Filter {
        private final String name; private final List<Pattern> only;
        Pick(String name, List<Pattern> only) { this.name = name; this.only = only; }
        @Override public boolean shouldRun(Description d) {
            if (!d.isTest()) { for (var c : d.getChildren()) if (shouldRun(c)) return true; return false; }
            var c = d.getClassName() == null ? name : d.getClassName(); var m = d.getMethodName() == null ? "" : d.getMethodName(); int b = m.indexOf('[');   // name[0] of a parameterized test
            return only.stream().anyMatch(p -> p.matcher(c).matches() || p.matcher(c + "." + m).matches() || b > 0 && p.matcher(c + "." + m.substring(0, b)).matches());
        }
        @Override public String describe() { return "the tests asked for"; }
    }
    /** As with Gradle's --tests: * is anything, and a name that starts with a capital letter needs no package. */
    static Pattern pattern(String p) {
        var b = new StringBuilder(!p.isEmpty() && Character.isUpperCase(p.charAt(0)) ? "(?:.*\\.)?" : ""); var parts = p.split("\\*", -1);
        for (int i = 0; i < parts.length; i++) b.append(i > 0 ? ".*" : "").append(Pattern.quote(parts[i]));
        return Pattern.compile(b.toString());
    }

    private static synchronized void add(List<Case> cases, Case c) { cases.add(c); say("test", c.cls, c.name, c.how, "" + c.ms, c.message, c.trace); }
    private static synchronized void say(String... p) {
        try { for (int i = 0; i < p.length; i++) { if (i > 0) to.write('\t'); to.write(p[i].replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "").replace("\t", "\\t")); } to.write('\n'); to.flush(); } catch (IOException e) { throw new UncheckedIOException(e); }
    }
    private static String message(Throwable e) { String t; try { t = e.toString(); } catch (Throwable x) { t = e.getClass().getName(); } return t == null ? "" : t; }
    private static String trace(Throwable e) { var w = new StringWriter(); try { e.printStackTrace(new PrintWriter(w)); } catch (Throwable x) { w.append(e.getClass().getName()); } return w.toString(); }

    private static String xml(String name, List<Case> cases, long start, long ms, String out, String err) {
        var b = new StringBuilder("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"").append(esc(name)).append("\" tests=\"").append(cases.size()).append("\" skipped=\"").append(count(cases, "skipped")).append("\" failures=\"").append(count(cases, "failed"))
            .append("\" errors=\"0\" timestamp=\"").append(java.time.Instant.ofEpochMilli(start)).append("\" time=\"").append(ms / 1000.0).append("\">\n  <properties/>\n");
        for (var c : cases) {
            b.append("  <testcase name=\"").append(esc(c.name)).append("\" classname=\"").append(esc(c.cls)).append("\" time=\"").append(c.ms / 1000.0).append('"');
            if (c.how.equals("passed")) b.append("/>\n");
            else if (c.how.equals("skipped")) b.append(">\n    <skipped/>\n  </testcase>\n");
            else { int colon = c.message.indexOf(':'); b.append(">\n    <failure message=\"").append(esc(c.message)).append("\" type=\"").append(esc(colon < 0 ? c.message : c.message.substring(0, colon))).append("\">").append(lines(c.trace)).append("</failure>\n  </testcase>\n"); }
        }
        return b.append("  <system-out>").append(lines(out)).append("</system-out>\n  <system-err>").append(lines(err)).append("</system-err>\n</testsuite>\n").toString();
    }
    /** Between two tags a line may stay a line. */
    private static String lines(String s) { return esc(s).replace("&#10;", "\n").replace("&#9;", "\t"); }
    private static long count(List<Case> l, String how) { return l.stream().filter(c -> c.how.equals(how)).count(); }
    private static String esc(String s) {
        var b = new StringBuilder(s.length() + 16);
        s.codePoints().forEach(c -> { switch (c) { case '&' -> b.append("&amp;"); case '<' -> b.append("&lt;"); case '>' -> b.append("&gt;"); case '"' -> b.append("&quot;"); case '\n' -> b.append("&#10;"); case '\r' -> b.append("&#13;"); case '\t' -> b.append("&#9;"); default -> { if (c >= 32 && c != 0xFFFE && c != 0xFFFF && !(c >= 0xD800 && c < 0xE000)) b.appendCodePoint(c); else b.append('\uFFFD'); } } });
        return b.toString();
    }
}
