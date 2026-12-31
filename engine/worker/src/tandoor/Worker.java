package tandoor;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;

/**
 * Keeps the compilers loaded. Requests arrive on standard input, answers leave on standard output, both as lines
 * `name<TAB>value`, ended by an empty line. A name that repeats makes a list. Requests run side by side; the engine
 * decides how many, because it knows the cores and the memory.
 */
public final class Worker {
    /** One request or answer. */
    public static final class Msg {
        final Map<String, List<String>> m = new LinkedHashMap<>();
        Msg put(String k, String v) { m.computeIfAbsent(k, x -> new ArrayList<>()).add(v); return this; }
        String one(String k) { var l = m.get(k); if (l == null) throw new IllegalArgumentException("missing: " + k); return l.get(0); }
        String opt(String k, String d) { var l = m.get(k); return l == null ? d : l.get(0); }
        List<String> all(String k) { return m.getOrDefault(k, List.of()); }
        List<File> files(String k) { var r = new ArrayList<File>(); for (var s : all(k)) r.add(new File(s)); return r; }
        List<Path> paths(String k) { var r = new ArrayList<Path>(); for (var s : all(k)) r.add(Path.of(s)); return r; }
        boolean on(String k) { return "true".equals(opt(k, "false")); }
    }
    interface Step { void run(Msg in, Msg out, Log log) throws Exception; }

    /** What a step has to say. Errors and warnings keep the place they are about, so that the engine can show it. */
    static final class Log {
        final StringBuilder text = new StringBuilder();
        synchronized void line(String level, String s) { text.append(level).append(": ").append(s).append('\n'); }
    }

    static final Map<List<String>, URLClassLoader> LOADERS = new ConcurrentHashMap<>();
    /** The same files give the same loader, so what the JVM has compiled is used again. */
    static URLClassLoader loader(List<String> jars, ClassLoader parent) {
        return LOADERS.computeIfAbsent(List.copyOf(jars), k -> {
            var u = new URL[k.size()];
            try { for (int i = 0; i < u.length; i++) u[i] = Path.of(k.get(i)).toUri().toURL(); } catch (MalformedURLException e) { throw new IllegalArgumentException(e); }
            return new URLClassLoader(u, parent);
        });
    }
    static final Map<List<String>, String> MARKS = new HashMap<>();
    /** Files that may change under the same name, such as class folders of the project: `mark` stands for their content. */
    static URLClassLoader loader(List<String> jars, String mark, ClassLoader parent) {
        synchronized (MARKS) { var old = MARKS.put(List.copyOf(jars), mark); if (old != null && !old.equals(mark)) LOADERS.remove(jars); return loader(jars, parent); }
    }
    static String esc(String s) { return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t"); }
    static String unesc(String s) {
        if (s.indexOf('\\') < 0) return s;
        var b = new StringBuilder();
        for (int i = 0; i < s.length(); i++) { char c = s.charAt(i); if (c != '\\' || i + 1 == s.length()) { b.append(c); continue; } char d = s.charAt(++i); b.append(d == 'n' ? '\n' : d == 't' ? '\t' : d); }
        return b.toString();
    }
    static Msg read(BufferedReader r) throws IOException {
        var m = new Msg(); String l; boolean any = false;
        while ((l = r.readLine()) != null) { if (l.isEmpty()) { if (any) return m; continue; } any = true; int t = l.indexOf('\t'); m.put(l.substring(0, t), unesc(l.substring(t + 1))); }
        return any ? m : null;
    }

    public static void main(String[] a) throws Exception {
        var real = System.out; System.setOut(System.err);   // whatever a compiler prints must not mix with the answers
        System.setProperty("kotlin.environment.keepalive", "true"); System.setProperty("java.awt.headless", "true");
        // Each one names its class only when it runs: a project without KSP has no KSP to load.
        Map<String, Step> steps = Map.ofEntries(Map.entry("kapt", Kotlin::kapt), Map.entry("kotlin", (i, o, l) -> Kotlin.compile(i, o, l)), Map.entry("snapshot", (i, o, l) -> Kotlin.snapshot(i, o, l)), Map.entry("changes", (i, o, l) -> Names.changes(i, o, l)), Map.entry("ksp", (i, o, l) -> ((Step) Class.forName("tandoor.Ksp").getDeclaredConstructor().newInstance()).run(i, o, l)), Map.entry("javac", (i, o, l) -> Javac.run(i, o, l)), Map.entry("ping", (i, o, l) -> {
                o.put("matching-cwd", Boolean.toString(System.getProperty("user.dir").equals(i.one("target"))));
                o.put("chains", Integer.toString(Kotlin.CHAINS.size()));
                o.put("loaders", Integer.toString(LOADERS.size()));
            }),
            Map.entry("abi", Kotlin::abi),
            Map.entry("compose-mapping", Tools.step("tandoor.ComposeMapping", "tool")),
            Map.entry("transform", (i, o, l) -> Transform.run(i, o, l)), Map.entry("dex", (i, o, l) -> Dex.run(i, o, l)), Map.entry("dex-merge", Tools.step("tandoor.D8Tool$Merge", "d8")), Map.entry("global-synthetics", Tools.step("tandoor.D8Tool$Globals", "d8")), Map.entry("l8", Tools.step("tandoor.D8Tool$L8", "d8")), Map.entry("hilt-aggregate", Tools.step("tandoor.Hilt", "tool")), Map.entry("shrink", (i, o, l) -> Shrink.run(i, o, l)), Map.entry("l8-classes", Tools.step("tandoor.R8Tool$Whole", "d8")), Map.entry("l8-shrink", Tools.step("tandoor.R8Tool$Desugared", "d8")), Map.entry("profile", Tools.step("tandoor.Profile", "tool")), Map.entry("manifest", Tools.step("tandoor.Manifest", "tool")),
            Map.entry("binding-layouts", Tools.step("tandoor.DataBinding$Layouts", "tool")), Map.entry("binding-classes", Tools.step("tandoor.DataBinding$Classes", "tool")));
        var pool = Executors.newCachedThreadPool(r -> { var t = new Thread(null, r, "step", 64L << 20); t.setDaemon(true); return t; });
        var in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8), 1 << 16);
        for (Msg q; (q = read(in)) != null; ) {
            var req = q;
            if (req.one("step").equals("exit")) break;
            // Nobody reads from standard input meanwhile. The process that is brought back goes on with the pipes that it was started with.
            if (req.one("step").equals("checkpoint")) { Kotlin.rest(); System.gc(); Class.forName("jdk.crac.Core").getMethod("checkpointRestore").invoke(null); continue; }
            pool.execute(() -> {
                var out = new Msg(); var log = new Log(); long t = System.nanoTime(); String ok = "true";
                try { var s = steps.get(req.one("step")); if (s == null) throw new IllegalArgumentException("unknown step " + req.one("step")); s.run(req, out, log); }
                catch (Failed f) { ok = "false"; if (f.getMessage() != null) log.line("e", f.getMessage()); }
                catch (Throwable e) { ok = "false"; var w = new StringWriter(); e.printStackTrace(new PrintWriter(w)); log.line("e", "the " + req.opt("step", "?") + " step broke: " + w); }
                var b = new StringBuilder("id\t").append(esc(req.opt("id", ""))).append("\nok\t").append(ok).append("\nms\t").append((System.nanoTime() - t) / 1_000_000).append('\n');
                out.m.forEach((k, v) -> v.forEach(x -> b.append(k).append('\t').append(esc(x)).append('\n')));
                if (log.text.length() > 0) b.append("log\t").append(esc(log.text.toString())).append('\n');
                synchronized (real) { real.write(b.append('\n').toString().getBytes(StandardCharsets.UTF_8), 0, b.toString().getBytes(StandardCharsets.UTF_8).length); real.flush(); }
            });
        }
        System.exit(0);
    }
    /** The step ran and its answer is no, for example because the code has an error. */
    static final class Failed extends RuntimeException { Failed(String m) { super(m, null, false, false); } }
}
