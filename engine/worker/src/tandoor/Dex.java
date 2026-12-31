package tandoor;

import java.io.IOException;
import java.nio.file.*;
import java.util.*;
import tandoor.Worker.*;

/**
 * Compiled classes to dex with D8, as AGP does it. The changes of the transform step can be made on the way, in memory, instead of a step before.
 *
 * in         folders, jars or .aar files with classes (repeats)     out       folder; belongs to this step alone
 * perClass   true: a/b/C.dex for each class, with the lambdas and helpers it needs; false: classes.dex, classes2.dex, ...
 * d8         jars of D8: AGP's builder is enough                    minSdk    number
 * debug      true or false                                          library   what D8 compiles against: android.jar and the optional libraries the app names
 * desugarLib desugar_jdk_libs_configuration's jar or its desugar.json, when core library desugaring is on
 * dexClasspath   for minSdk below 24: the other classes of the app, which D8 looks up for default methods; not needed, and refused, from 24 on
 * apiModel   true for AGP's modelling of missing API, its default for apps that are not debuggable
 * globals    `universal`: the app gets the dex of the global-synthetics step, so what this input needs of it is dropped, as AGP does for debug apps;
 *            or a folder for .globals files, which the dex-merge step takes. Without it, an input that needs any is an error
 * threads    default 1
 * hilt, perf, jacoco, tool, classpath, boot, together    see Transform
 * changed    perClass only: the classes that are new, different or gone (repeats)
 * graph      a file this step keeps for `changed`: who looked at whom while desugaring. Without it everything is done again
 *
 * Answer: classes (how many were done), wrote (each dex file with new content, or gone), full (true or false).
 */
final class Dex {
    static void run(Msg in, Msg out, Log log) throws Exception { Tools.step(() -> { dex(in, out, log); return null; }); }
    private static void dex(Msg in, Msg out, Log log) throws Exception {
        var from = in.paths("in"); boolean each = Tools.on(in.m, "perClass"); var how = Transform.changes(in); var asm = Transform.shapes(how); int threads = Tools.num(in.m, "threads", "1");
        if (!each && (!in.all("changed").isEmpty() || in.opt("graph", null) != null)) throw new Failed("`changed` and `graph` need perClass true");
        if (Tools.num(in.m, "minSdk", null) >= 24 && !in.all("dexClasspath").isEmpty()) throw new Failed("from minSdk 24 on D8 needs no dexClasspath, and with it the output would depend on more than it must");
        var to = Path.of(Tools.one(in.m, "out")); var graph = in.opt("graph", null) == null ? null : Path.of(in.one("graph"));
        var shapes = new TreeMap<String, String>(); var edges = new TreeSet<String>(); Set<String> only = null;
        if (!in.all("changed").isEmpty()) for (var f : from) if (!Files.isDirectory(f)) throw new Failed("`changed` works for folders, not for " + f);
        if (!in.all("changed").isEmpty() && graph != null && Files.isRegularFile(graph)) {
            for (var l : Files.readAllLines(graph)) if (l.startsWith("> ")) edges.add(l.substring(2)); else { int t = l.indexOf('\t'); shapes.put(l.substring(0, t), l.substring(t + 1)); }
            only = new TreeSet<>(); for (var c : in.all("changed")) if (ClassFiles.isClass(c)) only.add(c);
            if (asm != null && Transform.reshaped(asm, from, only, shapes)) only = null; else only = withDependents(only, edges);
        }
        boolean full = only == null; if (full) { shapes.clear(); edges.clear(); }
        if (graph != null) Files.deleteIfExists(graph);

        var classes = new ArrayList<Tools.Input>(); var done = new HashSet<String>();
        Tools.Sink<Tools.Input[]> add = i -> { if (!done.add(i[1].path())) throw new Failed("the class " + i[1].path() + " is there twice, the second time in " + i[1].from()); classes.add(i[1]); if (graph != null) shapes.put(i[1].path(), asm == null ? "" : asm.shape(i[0].bytes())); };
        for (var f : from) {
            Tools.Fn<ClassFiles.One, Tools.Input[]> work = c -> { var b = c.bytes().get(); return new Tools.Input[] { new Tools.Input(c.path(), b, f.toString()), new Tools.Input(c.path(), Transform.apply(how, c.path(), b), f.toString()) }; };
            if (full) try (var all = new ClassFiles(List.of(f))) { Tools.ordered(threads, all, work, add); }
            else for (var c : only) { var p = f.resolve(c); if (Files.isRegularFile(p)) add.take(work.of(new ClassFiles.One(c, () -> Files.readAllBytes(p)))); }
        }
        if (!full) for (var c : only) if (!done.contains(c)) { shapes.remove(c); drop(to, c, out); }
        Files.createDirectories(to);
        var wrote = new HashSet<String>();
        if (!classes.isEmpty()) {
            Tools.Fn<String, byte[]> own = c -> { if (full) return null; var p = Transform.find(from, c); return p == null ? null : Transform.apply(how, c, Files.readAllBytes(p)); };
            var d8 = Tools.make(Tools.Dexer.class, "tandoor.D8Tool", in.all("d8"), null);
            var looked = Tools.with(d8.getClass().getClassLoader(), "D8", () -> d8.dex(in.m, classes, own, (k, v) -> { if (k.equals("file")) wrote.add(v); else out.put(k, v); }, log::line));
            for (var e : looked) edges.add(e[0] + '\t' + e[1]);
        }
        if (full) stale(to, wrote, out);
        if (graph != null) {
            var b = new StringBuilder(); shapes.forEach((k, v) -> b.append(k).append('\t').append(v).append('\n')); for (var e : edges) b.append("> ").append(e).append('\n');
            ClassFiles.write(graph, b.toString().getBytes("UTF-8"));
        }
        if (!full && in.on("trackWarnings")) for (var c : only) out.put("rechecked", c);
        out.put("classes", "" + classes.size()).put("full", "" + full);
    }

    /** The changed classes and all that looked at them, also through others. Their edges go; the run writes them again. */
    private static Set<String> withDependents(Set<String> changed, Set<String> edges) {
        var by = new HashMap<String, List<String>>(); for (var e : edges) { int t = e.indexOf('\t'); by.computeIfAbsent(e.substring(t + 1), k -> new ArrayList<>()).add(e.substring(0, t)); }
        var all = new TreeSet<>(changed); var next = new ArrayDeque<>(changed);
        while (!next.isEmpty()) for (var d : by.getOrDefault(next.poll(), List.of())) if (all.add(d)) next.add(d);
        edges.removeIf(e -> all.contains(e.substring(0, e.indexOf('\t')))); return all;
    }
    private static void drop(Path to, String c, Msg out) throws IOException { var n = c.substring(0, c.length() - 6) + ".dex"; if (Files.deleteIfExists(to.resolve(n))) out.put("wrote", n); }
    private static void stale(Path to, Set<String> keep, Msg out) throws IOException {
        try (var all = Files.walk(to)) { for (var f : (Iterable<Path>) all.filter(Files::isRegularFile)::iterator) { var n = to.relativize(f).toString().replace('\\', '/'); if (n.endsWith(".dex") && !keep.contains(n)) { Files.delete(f); out.put("wrote", n); } } }
    }
}
