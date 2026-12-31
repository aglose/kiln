package tandoor;

import java.lang.reflect.InvocationTargetException;
import java.net.URLClassLoader;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.BiConsumer;
import tandoor.Worker.*;

/**
 * Runs Android's tools in the versions the project uses. The classes that call them (AsmChange, D8Tool, HiltTool, ManifestTool) are written
 * against one version and loaded again next to the project's jars, so no reflection is needed and nothing of the worker's own class path leaks
 * in. Between the two sides only the types of the JDK and the interfaces here are shared.
 */
public final class Tools {
    public static final ThreadLocal<Deque<long[]>> times = ThreadLocal.withInitial(ArrayDeque::new);
    public static final ThreadLocal<Deque<String>> titles = ThreadLocal.withInitial(ArrayDeque::new);
    static final java.lang.management.ThreadMXBean tm = java.lang.management.ManagementFactory.getThreadMXBean();
    static final com.sun.management.OperatingSystemMXBean os = (com.sun.management.OperatingSystemMXBean)java.lang.management.ManagementFactory.getOperatingSystemMXBean();
    public static void phase(String label) {
        if (!Thread.currentThread().getName().equals("step")) return;
        var t=times.get(); var q=titles.get();
        if (label != null) {
            q.push(label);
            t.push(new long[]{System.nanoTime(),tm.getCurrentThreadCpuTime(), t.size()<3?os.getProcessCpuTime():0});
        } else if (!t.isEmpty()) {
            var prev=t.pop(); var name=q.pop(); long wall=System.nanoTime()-prev[0], cpu=tm.getCurrentThreadCpuTime()-prev[1];
            if (t.size()<3 && wall>1000000 && name.matches("[a-zA-Z0-9 ()+_/.-]{1,80}")) record(t.size()+" "+name+" "+wall/1000+" "+cpu/1000+" "+(os.getProcessCpuTime()-prev[2])/1000);
        }
    }
    public static synchronized void record(String line) {
        try { Files.writeString(Path.of("/tmp/dex-phases"),line+"\n",StandardOpenOption.CREATE,StandardOpenOption.APPEND); }
        catch (Exception e) { throw new RuntimeException(e); }
    }
    /** One step on the tool's side: the request, where answers go, where messages go. */
    public interface Run { void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception; }
    /** Changes one class. The same array back means: nothing to change. Called from several threads. */
    public interface Change { byte[] change(String path, byte[] bytes) throws Exception; }
    /** `shape` is what other classes can see of this one: superclass, interfaces, annotations. */
    public interface ShapedChange extends Change { String shape(byte[] bytes); }
    /** A class for D8: its path, its bytes, and the jar or folder it is from, for messages. */
    public record Input(String path, byte[] bytes, String from) { }
    /** Makes dex files. `own` finds the module's other classes, the ones that are not in `classes`. Gives back which class looked at which, as pairs. */
    public interface Dexer { List<String[]> dex(Map<String, List<String>> in, List<Input> classes, Fn<String, byte[]> own, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception; }
    /** The step ran and its answer is no. Worker.Failed cannot be seen from the tool's side. */
    public static final class No extends RuntimeException { public No(String m) { super(m, null, false, false); } }

    /** Shows a tool the JDK and this class only. Gradle's own types, which some plugins name but do not use here, become empty interfaces. */
    private static final ClassLoader WALL = new ClassLoader(ClassLoader.getPlatformClassLoader()) {
        @Override protected Class<?> findClass(String n) throws ClassNotFoundException {
            if (n.equals("tandoor.Tools") || n.startsWith("tandoor.Tools$")) return Tools.class.getClassLoader().loadClass(n);
            if (n.startsWith("org.gradle.")) { var b = emptyInterface(n.replace('.', '/')); return defineClass(n, b, 0, b.length); }
            throw new ClassNotFoundException(n);
        }
    };
    private static byte[] emptyInterface(String name) {
        try (var o = new java.io.ByteArrayOutputStream(); var d = new java.io.DataOutputStream(o)) {
            d.writeInt(0xCAFEBABE); d.writeInt(52); d.writeShort(5);
            d.writeByte(1); d.writeUTF(name); d.writeByte(7); d.writeShort(1); d.writeByte(1); d.writeUTF("java/lang/Object"); d.writeByte(7); d.writeShort(3);
            d.writeShort(0x0601); d.writeShort(2); d.writeShort(4); d.writeInt(0); d.writeInt(0); return o.toByteArray();
        } catch (java.io.IOException e) { throw new AssertionError(e); }
    }

    static URLClassLoader loader(List<String> jars) {
        if (jars.isEmpty()) throw new Failed("the request names no tool jars");
        for (var j : jars) if (!Files.isRegularFile(Path.of(j))) throw new Failed("tool jar is missing: " + j);
        var all = new ArrayList<>(jars);
        try { all.add(Path.of(Tools.class.getProtectionDomain().getCodeSource().getLocation().toURI()).toString()); } catch (java.net.URISyntaxException e) { throw new IllegalStateException(e); }
        return Worker.loader(all, WALL);
    }
    /** Makes an object of a tool-side class. Its constructor takes the request, or nothing. */
    static <T> T make(Class<T> type, String cls, List<String> jars, Msg in) throws Exception {
        var l = loader(jars);
        return with(l, cls, () -> { var c = l.loadClass(cls); return type.cast(in == null ? c.getConstructor().newInstance() : c.getConstructor(Map.class).newInstance(in.m)); });
    }
    /** The tool sees its own loader as the thread's, as it would in Gradle: some look up services there. */
    static <T> T with(ClassLoader l, String what, Callable<T> work) throws Exception {
        var t = Thread.currentThread(); var old = t.getContextClassLoader(); t.setContextClassLoader(l);
        try { return work.call(); }
        catch (InvocationTargetException e) { throw plain(what, e.getCause()); }
        catch (Throwable e) { throw plain(what, e); }
        finally { t.setContextClassLoader(old); }
    }
    /** For steps that begin on the worker's side: a wrong request is an answer, not a crash. */
    static void step(Callable<Void> work) throws Exception { try { work.call(); } catch (No e) { throw new Failed(e.getMessage()); } catch (java.io.UncheckedIOException e) { throw new Failed(e.getMessage() + ": " + e.getCause().getMessage()); } }
    private static Exception plain(String what, Throwable e) {
        if (e instanceof No) return new Failed(e.getMessage());
        if (e instanceof LinkageError || e instanceof ClassNotFoundException) return new Failed(what + " does not fit the tool jars of the request (another version, or a jar is missing): " + e);
        if (e instanceof Error x) throw x;
        return (Exception) e;
    }
    /** A step that runs wholly on the tool's side. `jars` is the key in the request that names the tool's jars. */
    static Step step(String cls, String jars) {
        return (in, out, log) -> { var r = make(Run.class, cls, in.all(jars), null); with(r.getClass().getClassLoader(), cls, () -> { r.run(in.m, out::put, log::line); return null; }); };
    }

    // For both sides: reading a request.
    public static String one(Map<String, List<String>> m, String k) { var l = m.get(k); if (l == null) throw new No("the request misses '" + k + "'"); return l.get(0); }
    public static String opt(Map<String, List<String>> m, String k, String d) { var l = m.get(k); return l == null ? d : l.get(0); }
    public static List<String> all(Map<String, List<String>> m, String k) { return m.getOrDefault(k, List.of()); }
    public static boolean on(Map<String, List<String>> m, String k) { var v = opt(m, k, "false"); if (v.equals("true")) return true; if (v.equals("false")) return false; throw new No("'" + k + "' must be true or false, not " + v); }
    public static int num(Map<String, List<String>> m, String k, String d) { var v = d == null ? one(m, k) : opt(m, k, d); try { return Integer.parseInt(v); } catch (NumberFormatException e) { throw new No("'" + k + "' must be a number, not " + v); } }

    /** Does the work on up to `threads` threads and gives the results in the order of the input, with only a few waiting, so memory stays small. */
    public static <A, B> void ordered(int threads, Iterable<A> in, Fn<A, B> work, Sink<B> sink) throws Exception {
        if (threads <= 1) { for (var a : in) sink.take(work.of(a)); return; }
        var pool = Executors.newFixedThreadPool(threads, r -> { var t = new Thread(null, r, "part", 16L << 20); t.setDaemon(true); return t; });
        var wait = new ArrayDeque<Future<B>>();
        try {
            for (var a : in) { wait.add(pool.submit(() -> work.of(a))); if (wait.size() > threads * 2) sink.take(get(wait.poll())); }
            while (!wait.isEmpty()) sink.take(get(wait.poll()));
        } finally { pool.shutdownNow(); }
    }
    private static <B> B get(Future<B> f) throws Exception {
        try { return f.get(); } catch (ExecutionException e) { if (e.getCause() instanceof Exception x) throw x; if (e.getCause() instanceof Error x) throw x; throw e; }
    }
    public interface Fn<A, B> { B of(A a) throws Exception; }
    public interface Sink<B> { void take(B b) throws Exception; }
}
