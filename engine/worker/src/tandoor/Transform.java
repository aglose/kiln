package tandoor;

import java.io.*;
import java.lang.invoke.*;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.atomic.AtomicInteger;
import tandoor.Worker.*;

/**
 * Changes compiled classes before they become dex, in the order Gradle does it: Hilt's superclass, Firebase Performance, JaCoCo.
 *
 * in         folders, jars or .aar files with classes (repeats)          out        a .jar file, or a folder when it ends otherwise
 * hilt, perf true or false                                               jacoco     JaCoCo's jars (repeats); none means no coverage
 * paparazzi  true: the one class of androidx.core that its tests need changed
 * tool       jars for hilt, perf and paparazzi: the plugins, ASM, AGP's gradle-api  classpath, boot   where hilt and perf look up superclasses (repeat)
 * together   true for the application's own classes: Hilt and Firebase in one pass, as Gradle does there
 * threads    default 1                                                   changed    folder to folder: only these class files (repeats)
 * overlay    true: a folder gets only the classes that were changed, to stand before the others on a class path
 * state      a file this step keeps for `changed`; without it, or when a superclass changed, everything is done again
 *
 * Answer: classes (number of classes in the output of this run), touched (how many were changed), wrote (folders: every file with new content, or gone).
 */
final class Transform {
    static void run(Msg in, Msg out, Log log) throws Exception { Tools.step(() -> { change(in, out); return null; }); }
    private static void change(Msg in, Msg out) throws Exception {
        var from = in.paths("in"); var to = Path.of(Tools.one(in.m, "out")); var how = changes(in); int threads = Tools.num(in.m, "threads", "1");
        var touched = new AtomicInteger(); int[] n = { 0 };
        Tools.Fn<ClassFiles.One, Done> work = c -> { var b = c.bytes().get(); var r = apply(how, c.path(), b); if (r != b) touched.incrementAndGet(); return new Done(c.path(), b, r); };
        if (to.toString().endsWith(".jar")) {
            if (!in.all("changed").isEmpty()) throw new Failed("`changed` works from folder to folder only, not into " + to);
            try (var all = new ClassFiles(from); var jar = new ClassFiles.Jar(to)) { Tools.ordered(threads, all, work, d -> { jar.put(d.path, d.after); n[0]++; }); jar.done(); }
            catch (Tools.No e) { throw new Tools.No(e.getMessage() + ", in " + String.join(", ", in.all("in"))); }
        } else folder(in, out, from, to, how, threads, work, n);
        out.put("classes", "" + n[0]).put("touched", "" + touched);
    }
    private record Done(String path, byte[] before, byte[] after) { }

    private static void folder(Msg in, Msg out, List<Path> from, Path to, List<Tools.Change> how, int threads, Tools.Fn<ClassFiles.One, Done> work, int[] n) throws Exception {
        for (var f : from) if (!Files.isDirectory(f)) throw new Failed("a folder as output needs folders as input, not " + f);
        var state = in.opt("state", null) == null ? null : Path.of(in.one("state")); var shapes = new TreeMap<String, String>();
        var asm = shapes(how);
        Set<String> only = null;
        if (!in.all("changed").isEmpty() && state != null && Files.isRegularFile(state)) {
            for (var l : Files.readAllLines(state)) { int t = l.indexOf('\t'); shapes.put(l.substring(0, t), l.substring(t + 1)); }
            only = new TreeSet<>(); for (var c : in.all("changed")) if (ClassFiles.isClass(c)) only.add(c);
            if (asm != null && reshaped(asm, from, only, shapes)) { only = null; shapes.clear(); }
        }
        if (state != null) Files.deleteIfExists(state);   // comes back when all went well
        var todo = new ArrayList<ClassFiles.One>(); var there = new HashSet<String>();
        if (only != null) {
            for (var c : only) { var f = find(from, c); if (f != null) todo.add(new ClassFiles.One(c, () -> Files.readAllBytes(f))); else { shapes.remove(c); if (Files.deleteIfExists(to.resolve(c))) out.put("wrote", c); } }
        } else {
            for (var f : from) for (var c : ClassFiles.list(f)) { if (!there.add(c)) throw new Failed("the class " + c + " is in two folders of " + from); todo.add(new ClassFiles.One(c, () -> Files.readAllBytes(f.resolve(c)))); }
            if (Files.isDirectory(to)) for (var c : ClassFiles.list(to)) if (!there.contains(c)) { Files.delete(to.resolve(c)); out.put("wrote", c); }
        }
        Files.createDirectories(to); boolean overlay = in.on("overlay");
        Tools.ordered(threads, todo, work, d -> { n[0]++; shapes.put(d.path, asm == null ? "" : asm.shape(d.before)); if (overlay && d.after == d.before) { if (Files.deleteIfExists(to.resolve(d.path))) out.put("wrote", d.path); } else if (ClassFiles.write(to.resolve(d.path), d.after)) out.put("wrote", d.path); });
        if (state != null) { var b = new StringBuilder(); shapes.forEach((k, v) -> b.append(k).append('\t').append(v).append('\n')); ClassFiles.write(state, b.toString().getBytes("UTF-8")); }
    }
    /** Another class may depend on what a changed one extends, implements or is marked with. If that is different now, or the class is gone, all are done again. */
    static boolean reshaped(AsmSide asm, List<Path> from, Set<String> changed, Map<String, String> old) throws IOException {
        for (var c : changed) { var o = old.get(c); if (o == null) continue; var f = find(from, c); if (f == null || !asm.shape(Files.readAllBytes(f)).equals(o)) return true; }
        return false;
    }
    static AsmSide shapes(List<Tools.Change> how) { return !how.isEmpty() && how.get(0) instanceof AsmSide a ? a : null; }
    static Path find(List<Path> in, String c) { for (var f : in) { var p = f.resolve(c); if (Files.isRegularFile(p)) return p; } return null; }

    static byte[] apply(List<Tools.Change> how, String path, byte[] b) throws Exception { for (var c : how) b = c.change(path, b); return b; }

    /** The changes a request asks for, in their order. */
    static List<Tools.Change> changes(Msg in) throws Exception {
        var r = new ArrayList<Tools.Change>(2);
        if (Tools.on(in.m, "hilt") | Tools.on(in.m, "perf") | Tools.on(in.m, "paparazzi")) r.add(new AsmSide(Tools.make(Tools.ShapedChange.class, "tandoor.AsmChange", in.all("tool"), in)));
        if (!in.all("jacoco").isEmpty()) r.add(jacoco(in.all("jacoco")));
        return r;
    }
    record AsmSide(Tools.ShapedChange c) implements Tools.Change {
        public byte[] change(String path, byte[] b) throws Exception { return Tools.with(c.getClass().getClassLoader(), "Hilt, Firebase Performance or Paparazzi", () -> c.change(path, b)); }
        String shape(byte[] b) { return c.shape(b); }
    }

    /** JaCoCo's offline instrumentation. It brings its own ASM, so it gets a loader of its own, like in AGP, and two calls by name are enough. */
    private static Tools.Change jacoco(List<String> jars) throws Exception {
        var l = Tools.loader(jars); String p = "org.jacoco.core.";
        var tool = Tools.with(l, "JaCoCo", () -> { var g = l.loadClass(p + "runtime.OfflineInstrumentationAccessGenerator").getConstructor().newInstance(); return l.loadClass(p + "instr.Instrumenter").getConstructor(l.loadClass(p + "runtime.IExecutionDataAccessorGenerator")).newInstance(g); });
        var call = MethodHandles.publicLookup().findVirtual(tool.getClass(), "instrument", MethodType.methodType(byte[].class, byte[].class, String.class)).bindTo(tool);
        return (path, b) -> {
            if (skip(path)) return b;
            try { return (byte[]) call.invokeExact(b, path); } catch (IOException e) { throw new Failed("JaCoCo cannot instrument " + path + ": " + (e.getCause() == null ? e : e.getCause())); } catch (Exception | Error e) { throw e; } catch (Throwable e) { throw new IllegalStateException(e); }
        };
    }
    /** AGP leaves these alone: JaCoCo itself, JUnit's listener, and generated R, Manifest and BuildConfig classes that are in a package. */
    static boolean skip(String path) {
        if (path.startsWith("org/jacoco") || path.startsWith("org/junit/runner/notification/RunListener")) return true;
        int s = path.lastIndexOf('/'); if (s < 1) return false;
        var n = path.substring(s + 1, path.length() - 6);
        return n.equals("BuildConfig") || n.equals("R") || n.startsWith("R$") && n.length() > 2 || n.equals("Manifest") || n.startsWith("Manifest$") && n.length() > 9;
    }
}
