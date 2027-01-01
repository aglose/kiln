package tandoor.run;

import java.io.*;
import java.nio.ByteBuffer;
import java.nio.channels.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.regex.Pattern;
/**
 * Runs tests in a process of their own, with the class path of the module they belong to. Tandoor compiles this against the project's JUnit.
 * The first argument names a file (or - for a length-prefixed UTF-8 plan on stdin) of lines `name<TAB>value`: class (repeats, in the order to run), only (patterns, repeats), xml (folder for JUnit's XML files) and out:
 * the file for what happened, written as it happens, so that something is left when the process dies.
 *
 *   begin CLASS          test CLASS NAME passed|failed|skipped MILLISECONDS MESSAGE TRACE          end CLASS MILLISECONDS
 */
public final class Tests {
    static final PrintStream OUT = System.out, ERR = System.err;
    static Writer to;
    static Set<String> skippedClasses;
    static List<Pattern> includeTests, excludeTests;
    /// Where processes that share the classes claim them, and how many this one may take.
    static Path claims; static int most;
    static List<String> includeTags, excludeTags, includeCategories, excludeCategories;
    record Case(String cls, String name, String how, long ms, String message, String trace) { }

    interface Framework { void execute(List<String> classes, List<Pattern> only, Path xml) throws Exception; }

    static void main(String[] a, Framework framework) {
        // Threads that a test left behind must not keep the process, however this ends.
        int code = 0; try { all(a, framework); } catch (Throwable e) { code = 1; try { ERR.println("Tandoor could not run the tests: " + trace(e)); } catch (Throwable x) { } }
        System.exit(code);
    }
    static void all(String[] a, Framework framework) throws Exception {
        var in = new HashMap<String, List<String>>();
        // Consume exactly one plan before the parent-liveness watcher takes over the same pipe.
        // A recorder must not see the runner's own request as an application file dependency.
        List<String> plan;
        if (a[0].equals("-")) {
            var input = new DataInputStream(System.in);
            var bytes = new byte[input.readInt()];
            input.readFully(bytes);
            plan = new String(bytes, StandardCharsets.UTF_8).lines().toList();
        } else {
            plan = Files.readAllLines(Path.of(a[0]));
        }
        for (var l : plan) { int t = l.indexOf('\t'); in.computeIfAbsent(l.substring(0, t), k -> new ArrayList<>()).add(l.substring(t + 1)); }
        var end = System.in; System.setIn(new ByteArrayInputStream(new byte[0]));
        var channel = System.inheritedChannel(); if (channel instanceof SocketChannel s) s.configureBlocking(false);
        var watch = new Thread(() -> { try { gone(end, channel); } catch (IOException e) { } Runtime.getRuntime().halt(3); }, "tandoor"); watch.setDaemon(true); watch.start();
        to = Files.newBufferedWriter(Path.of(in.get("out").get(0)), StandardOpenOption.CREATE, StandardOpenOption.APPEND); var xml = Path.of(in.get("xml").get(0)); var only = in.getOrDefault("only", List.of()).stream().map(Tests::pattern).toList();
        skippedClasses = new HashSet<>(in.getOrDefault("skip", List.of()));
        includeTests = in.getOrDefault("includeTest", List.of()).stream().map(Tests::pattern).toList();
        excludeTests = in.getOrDefault("excludeTest", List.of()).stream().map(Tests::pattern).toList();
        includeTags = in.getOrDefault("includeTag", List.of());
        excludeTags = in.getOrDefault("excludeTag", List.of());
        includeCategories = in.getOrDefault("includeCategory", List.of());
        excludeCategories = in.getOrDefault("excludeCategory", List.of());
        claims = in.containsKey("claims") ? Path.of(in.get("claims").get(0)) : null;
        most = Integer.parseInt(in.getOrDefault("most", List.of("0")).get(0));
        framework.execute(in.getOrDefault("class", List.of()), only, xml);
        if (a[0].equals("-") || claims != null) say("complete");
        to.close();
    }

    /**
     * Returns when Tandoor, which holds the other end, is gone: nobody wants the result any more. A JVM that ends waits at least 0.3 s for any
     * thread in native code, such as a blocked read, even in halt(). So this one sleeps between looks, and goes on while shutdown hooks run.
     */
    static void gone(InputStream end, Channel channel) throws IOException {
        if (!(channel instanceof SocketChannel s)) { while (end.read() >= 0) { } return; }
        var b = ByteBuffer.allocate(64);
        while (s.read(b.clear()) >= 0) try { Thread.sleep(100); } catch (InterruptedException e) { /* a test may interrupt every thread it finds */ }
    }

    interface Each { void run(String name) throws Exception; }
    /** The classes in turn, or those of them that no other process has taken yet. */
    static void each(List<String> classes, Each run) throws Exception {
        int taken = 0;
        for (int i = 0; i < classes.size() && (most == 0 || taken < most); i++) {
            if (claims != null) {
                try { Files.createFile(claims.resolve("" + i)); } catch (FileAlreadyExistsException e) { continue; }
                taken++; say("claim", classes.get(i));
            }
            run.run(classes.get(i));
        }
    }
    /** Two classes can report under one name, such as that of the class they extend. */
    static Path report(Path xml, String name) {
        var f = xml.resolve("TEST-" + name + ".xml"); if (claims == null) return f;
        try { return Files.createFile(f); } catch (IOException e) { return xml.resolve("TEST-" + name + "-" + ProcessHandle.current().pid() + "-" + System.nanoTime() + ".xml"); }
    }

    /** As with Gradle's --tests: * is anything, and a name that starts with a capital letter needs no package. */
    static Pattern pattern(String p) {
        var b = new StringBuilder(!p.isEmpty() && Character.isUpperCase(p.charAt(0)) ? "(?:.*\\.)?" : ""); var parts = p.split("\\*", -1);
        for (int i = 0; i < parts.length; i++) b.append(i > 0 ? ".*" : "").append(Pattern.quote(parts[i]));
        return Pattern.compile(b.toString());
    }

    static boolean matches(List<Pattern> patterns, String cls, String method) {
        String base = method;
        int b = method.indexOf('[');
        if (b > 0) base = method.substring(0, b);
        String dotted = cls.indexOf('$') >= 0 ? cls.replace('$', '.') : null;
        for (var p : patterns) {
            if (p.matcher(cls).matches()) return true;
            if (!method.isEmpty() && (p.matcher(cls + "." + method).matches() || !base.equals(method) && p.matcher(cls + "." + base).matches())) return true;
            if (dotted != null) {
                if (p.matcher(dotted).matches()) return true;
                if (!method.isEmpty() && (p.matcher(dotted + "." + method).matches() || !base.equals(method) && p.matcher(dotted + "." + base).matches())) return true;
            }
        }
        return false;
    }

    static boolean nameAllowed(List<Pattern> only, String cls, String method) {
        if (!includeTests.isEmpty() && !matches(includeTests, cls, method)) return false;
        if (!excludeTests.isEmpty() && matches(excludeTests, cls, method)) return false;
        if (!only.isEmpty() && !matches(only, cls, method)) return false;
        return true;
    }

    static synchronized void add(List<Case> cases, Case c) { cases.add(c); say("test", c.cls, c.name, c.how, "" + c.ms, c.message, c.trace); }
    static synchronized void say(String... p) {
        try { for (int i = 0; i < p.length; i++) { if (i > 0) to.write('\t'); to.write(p[i].replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "").replace("\t", "\\t")); } to.write('\n'); to.flush(); } catch (IOException e) { throw new UncheckedIOException(e); }
    }
    static String message(Throwable e) { String t; try { t = e.toString(); } catch (Throwable x) { t = e.getClass().getName(); } return t == null ? "" : t; }
    static String trace(Throwable e) { var w = new StringWriter(); try { e.printStackTrace(new PrintWriter(w)); } catch (Throwable x) { w.append(e.getClass().getName()); } return w.toString(); }

    static String xml(String name, List<Case> cases, long start, long ms, String out, String err) {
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
    static String lines(String s) { return esc(s).replace("&#10;", "\n").replace("&#9;", "\t"); }
    static long count(List<Case> l, String how) { return l.stream().filter(c -> c.how.equals(how)).count(); }
    static String esc(String s) {
        var b = new StringBuilder(s.length() + 16);
        s.codePoints().forEach(c -> { switch (c) { case '&' -> b.append("&amp;"); case '<' -> b.append("&lt;"); case '>' -> b.append("&gt;"); case '"' -> b.append("&quot;"); case '\n' -> b.append("&#10;"); case '\r' -> b.append("&#13;"); case '\t' -> b.append("&#9;"); default -> { if (c >= 32 && c != 0xFFFE && c != 0xFFFF && !(c >= 0xD800 && c < 0xE000)) b.appendCodePoint(c); else b.append('\uFFFD'); } } });
        return b.toString();
    }
}
