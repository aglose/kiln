package tandoor;

import java.net.URLClassLoader;
import java.nio.file.*;
import java.util.function.UnaryOperator;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.locks.ReentrantReadWriteLock;
import org.jetbrains.kotlin.buildtools.api.*;
import tandoor.Worker.*;

/** Kotlin through its own Build Tools API, in the version the project uses. */
final class Kotlin {
    static final Map<List<String>, KotlinToolchains> CHAINS = new ConcurrentHashMap<>();

    static KotlinToolchains chain(Msg in) {
        // The compiler plugins sit in the compiler's own loader too. The compiler makes a new loader for them at every call; that one asks its parent first,
        // so the plugins are loaded and warmed up once, not once per module.
        var jars = new ArrayList<>(in.all("compiler")); for (var p : in.all("plugin")) if (!jars.contains(p)) jars.add(p);
        return CHAINS.computeIfAbsent(jars, k -> KotlinToolchains.loadImplementation(Worker.loader(k, SharedApiClassesClassLoader.newInstance())));
    }
    /** Reuse any already-loaded compiler toolchain for plugin-free operations (snapshot, diff, ABI). */
    static KotlinToolchains anyChain(Msg in) {
        var exact = new ArrayList<>(in.all("compiler")); for (var p : in.all("plugin")) if (!exact.contains(p)) exact.add(p);
        var hit = CHAINS.get(exact);
        if (hit != null) return hit;
        if (in.opt("edit-session", null) == null) {
            var base = in.all("base");
            if (!base.isEmpty()) {
                for (var e : CHAINS.entrySet()) {
                    if (e.getKey().containsAll(base)) return e.getValue();
                }
            }
        }
        return chain(in);
    }
    static KotlinLogger logger(Log log) {
        return new KotlinLogger() {
            public boolean isDebugEnabled() { return false; }
            public void error(String m, Throwable t) { log.line("e", t == null ? m : m + "\n" + t); }
            public void warn(String m) { log.line("w", m); }
            public void warn(String m, Throwable t) { log.line("w", m); }
            public void info(String m) { } public void debug(String m) { } public void lifecycle(String m) { }
        };
    }
    // Closing a session clears Kotlin's JDK and jar indexes. Keep at most
    // one session across isolated edits against the same whole compilation.
    // A regular operation, another toolchain or changed inputs close it
    // before the compiler can read a different jar under the same path.
    private static final ReentrantReadWriteLock sessions = new ReentrantReadWriteLock();
    private static KotlinToolchains owner;
    private static String anchor;
    private static KotlinToolchains.BuildSession retained;
    private static synchronized void discard() throws Exception {
        var old = retained;
        retained = null;
        owner = null;
        anchor = null;
        if (old != null) old.close();
    }
    private interface Operation {
        void run(KotlinToolchains.BuildSession session) throws Exception;
    }
    private static void execute(KotlinToolchains kt, Msg in, Operation op) throws Exception {
        var key = in.opt("edit-session", null);
        if (key != null && sessions.writeLock().tryLock()) {
            try {
                if (owner != kt || !key.equals(anchor)) {
                    discard();
                    retained = kt.createBuildSession();
                    anchor = key;
                    owner = kt;
                }
                op.run(retained);
            } catch (Exception | Error e) {
                discard();
                throw e;
            } finally {
                sessions.writeLock().unlock();
            }
        } else {
            // Ordinary compilations and snapshots can still run together.
            sessions.readLock().lock();
            try {
                discard();
                try (var session = kt.createBuildSession()) { op.run(session); }
            } finally {
                sessions.readLock().unlock();
            }
        }
    }
    /** With `ic`, compiles only what the changed files and changed classes of the libraries reach. `changes` is `known` (then `modified` and `removed` are complete) or `unknown` (then everything is compiled). */
    static void compile(Msg in, Msg out, Log log) throws Exception {
        int shards = Integer.getInteger("test.shards", 0);
        var files = in.paths("source").stream().filter(p -> p.toString().endsWith(".kt")).toList();
        boolean resource = files.size() >= 28 && files.stream().allMatch(p -> p.toString().contains("/compose-generated/"));
        if (resource && Boolean.getBoolean("test.parallel")) in.put("arg", "-Xbackend-threads=2");
        if (!resource || shards < 2) {
            regular(in, out, log);
            if (resource) Files.writeString(Path.of(in.one("module-out"), "probe"), Integer.toString(files.size()));
            return;
        }
        var tmp = Files.createTempDirectory("tandoor-split");
        var stubs = new LinkedHashMap<Path,Path>();
        for (var file : files) {
            var text = Files.readString(file);
            var idx = text.indexOf("\n@InternalResourceApi\ninternal fun _collect");
            if (idx < 0) continue;
            var stub = tmp.resolve(file.getFileName());
            Files.writeString(stub, text.substring(0, text.indexOf("private const val MD:")) +
                text.substring(idx, text.indexOf('{',idx)) + "{}\n");
            stubs.put(file,stub);
        }
        var pool = java.util.concurrent.Executors.newFixedThreadPool(shards);
        try {
            var jobs = new ArrayList<java.util.concurrent.Future<Path>>();
            for (int i = 0; i < shards; i++) {
                int index = i;
                jobs.add(pool.submit(() -> {
                    var src = new Msg();
                    var dest = tmp.resolve("" + index);
                    for (var entry : in.m.entrySet()) for (var value : entry.getValue()) {
                        var key = entry.getKey();
                        if (key.equals("arg") || key.equals("source")) {
                            int n = 0;
                            for (var e : stubs.entrySet()) {
                                if ((n++ % shards) != index) value = value.replace(e.getKey().toString(),e.getValue().toString());
                            }
                        }
                        if (key.equals("out")) value = dest.resolve("classes").toString();
                        if (key.equals("names")) value = dest.resolve("names").toString();
                        src.put(key, value);
                    }
                    regular(src, new Msg(), log);
                    return dest;
                }));
            }
            var merged = new TreeMap<String, long[]>();
            var dst = Path.of(in.one("out"));
            for (int i = 0; i < shards; i++) {
                var root = jobs.get(i).get();
                var unowned = new HashSet<String>();
                int n = 0;
                for (var file : stubs.keySet()) {
                    if ((n++ % shards) == i) continue;
                    var stem = file.getFileName().toString();
                    unowned.add(stem.substring(0,stem.length()-3).replace('.','_') + "Kt.class");
                }
                for (var e : Names.load(root.resolve("names")).entrySet()) {
                    if (in.all("source").contains(e.getKey())) {
                        var old = merged.put(e.getKey(), e.getValue());
                        if (old!=null && !Arrays.equals(old,e.getValue())) throw new Failed("lookup mismatch");
                    }
                }
                var from = root.resolve("classes");
                try (var walk = Files.walk(from)) {
                    for (var path : walk.filter(Files::isRegularFile).toList()) {
                        if (unowned.contains(path.getFileName().toString())) continue;
                        var target = dst.resolve(from.relativize(path));
                        Files.createDirectories(target.getParent());
                        if (Files.exists(target)) {
                            if (Files.mismatch(target,path)!=-1) throw new Failed("class mismatch");
                        } else Files.copy(path,target);
                    }
                }
            }
            if (!merged.keySet().containsAll(files.stream().map(Object::toString).toList())) throw new Failed("missing lookup");
            Names.write(Path.of(in.one("names")),merged);
            Files.writeString(Path.of(in.one("module-out"), "probe"), stubs.size() + "/" + files.size());
        } finally {
            pool.shutdown();
            pool.awaitTermination(5,java.util.concurrent.TimeUnit.MINUTES);
            try (var walk = Files.walk(tmp)) {
                for (var p : walk.sorted(Comparator.reverseOrder()).toList()) Files.delete(p);
            }
        }
    }
    static void regular(Msg in, Msg out, Log log) throws Exception {
        var kt = chain(in); var dest = Path.of(in.one("out")); Files.createDirectories(dest);
        var args = new ArrayList<String>(in.all("arg"));
        // K2 reports expect/actual classes as beta unless explicitly enabled.
        if (args.contains("-Xmulti-platform") && !args.contains("-Xexpect-actual-classes"))
            args.add("-Xexpect-actual-classes");
        args.add("-classpath"); args.add(String.join(java.io.File.pathSeparator, in.all("lib")));
        for (var p : in.all("plugin")) args.add("-Xplugin=" + p);
        for (var p : in.all("child-plugin")) args.add("-Xplugin=" + p);
        for (var p : in.all("plugin-option")) { args.add("-P"); args.add("plugin:" + p); }
        if (in.m.containsKey("ic")) Files.createDirectories(Path.of(in.one("ic")));
        var names = in.m.containsKey("names") ? new Names(in) : null;
        var op = Calls.compile(kt, in, dest, args, names);
        execute(kt, in, session -> {
            var r = session.executeOperation(op, kt.createInProcessExecutionPolicy(), logger(log));
            if (r != CompilationResult.COMPILATION_SUCCESS) throw new Failed(r == CompilationResult.COMPILATION_ERROR ? null : "Kotlin: " + r);
        });
        if (names != null) {
            boolean merge = in.m.containsKey("ic") && in.one("changes").equals("known");
            if (names.save(Path.of(in.one("names")), merge, new HashSet<>(in.all("source"))))
                out.put("metro-verified", "true");
        }
    }
    // Reuse the compiler's loaded metadata parser and shaded ASM. The worker
    // itself deliberately has neither of them on its application class path.
    private static final Map<ClassLoader, UnaryOperator<byte[]>> ABI = new ConcurrentHashMap<>();
    @SuppressWarnings("unchecked")
    private static UnaryOperator<byte[]> abiWriter(ClassLoader compiler) {
        try {
            var location = Kotlin.class.getProtectionDomain().getCodeSource().getLocation();
            var loader = new URLClassLoader(new java.net.URL[] { location }, compiler);
            return (UnaryOperator<byte[]>) loader.loadClass("tandoor.Abi").getConstructor().newInstance();
        } catch (ReflectiveOperationException e) { throw new IllegalStateException(e); }
    }

    /** Read the complete output, including unchanged files left by IC. Only
     * one class at a time is in memory. Publish the sorted jar atomically. */
    static void abi(Msg in, Msg out, Log log) throws Exception {
        var strip = ABI.computeIfAbsent(anyChain(in).getClass().getClassLoader(), Kotlin::abiWriter);
        var root = Path.of(in.one("entry"));
        try (var jar = new ClassFiles.Jar(Path.of(in.one("out"))); var files = Files.walk(root)) {
            for (var f : files.filter(Files::isRegularFile).sorted().toList()) {
                var name = root.relativize(f).toString().replace(java.io.File.separatorChar, '/');
                var bytes = Files.readAllBytes(f);
                jar.put(name, name.endsWith(".class") ? strip.apply(bytes) : bytes);
            }
            jar.done();
        }
    }

    /** Generate stubs with the project's compiler. Process them once together with
     * Java sources, using a fresh processor loader and a separate class output. */
    static void kapt(Msg in, Msg out, Log log) throws Exception {
        var root = Path.of(in.one("kapt-dir"));
        var stubs = Files.createDirectories(root.resolve("stubs"));
        var java = Files.createDirectories(root.resolve("java"));
        var kotlin = Files.createDirectories(root.resolve("kotlin"));
        var classes = Files.createDirectories(root.resolve("classes"));
        var apt = new Msg().put("out", classes.toString()).put("gen", java.toString());
        for (var key : List.of("processor", "lib")) for (var f : in.all(key)) apt.put(key, f);
        for (var arg : in.all("javac-arg")) apt.put("arg", arg);
        apt.put("arg", "-proc:only").put("arg", "-Akapt.kotlin.generated=" + kotlin);
        for (var option : in.all("option")) apt.put("arg", "-A" + option);
        for (var f : in.all("source")) if (f.endsWith(".java")) apt.put("source", f);
        if (in.all("source").stream().anyMatch(f -> f.endsWith(".kt"))) {
            var prefix = "org.jetbrains.kotlin.kapt3:";
            for (var opt : List.of("aptMode=stubs", "stubs=" + stubs, "sources=" + java, "classes=" + classes,
                    "includeCompileClasspath=false", "correctErrorTypes=" + in.one("correct-errors"))) {
                in.put("plugin-option", prefix + opt);
            }
            for (var f : in.all("processor")) in.put("plugin-option", prefix + "apclasspath=" + f);
            compile(in.put("out", root.resolve("scratch").toString()), out, log);
            try (var files = Files.walk(stubs)) {
                files.filter(f -> f.toString().endsWith(".java")).sorted().forEach(f -> apt.put("source", f.toString()));
            }
        }
        if (!apt.all("source").isEmpty()) Javac.run(apt, out, log);
    }
    /** Save Kotlin's own classpath snapshot and return its content-addressed path. */
    static void snapshot(Msg in, Msg out, Log log) throws Exception {
        var kt = anyChain(in); var op = Calls.snapshot(kt, in);
        execute(kt, in, session -> {
            var s = session.executeOperation(op, kt.createInProcessExecutionPolicy(), logger(log));
            // Named after its content: Kotlin remembers these files by name and would not notice a new content.
            var dir = Path.of(in.one("to"));
            Files.createDirectories(dir);
            var tmp = Files.createTempFile(dir, "new", null);
            try {
                s.saveSnapshot(tmp.toFile());
                // Only the saved file is consumed. Stream it without copying the
                // entire snapshot or materializing a second map of all classes.
                var digest = java.security.MessageDigest.getInstance("SHA-256");
                try (var sink = new java.security.DigestOutputStream(java.io.OutputStream.nullOutputStream(), digest)) {
                    Files.copy(tmp, sink);
                }
                var to = dir.resolve(HexFormat.of().formatHex(digest.digest(), 0, 16) + ".snap");
                Files.move(tmp, to, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
                out.put("file", to.toString());
            } finally {
                Files.deleteIfExists(tmp);
            }
        });
    }
}
