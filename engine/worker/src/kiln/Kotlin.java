package kiln;

import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import org.jetbrains.kotlin.buildtools.api.*;
import org.jetbrains.kotlin.buildtools.api.jvm.*;
import org.jetbrains.kotlin.buildtools.api.jvm.operations.*;
import kiln.Worker.*;

/** Kotlin through its own Build Tools API, in the version the project uses. */
final class Kotlin {
    static final Map<List<String>, KotlinToolchains> CHAINS = new ConcurrentHashMap<>();

    static KotlinToolchains chain(Msg in) {
        // The compiler plugins sit in the compiler's own loader too. The compiler makes a new loader for them at every call; that one asks its parent first,
        // so the plugins are loaded and warmed up once, not once per module.
        var jars = new ArrayList<>(in.all("compiler")); for (var p : in.all("plugin")) if (!jars.contains(p)) jars.add(p);
        return CHAINS.computeIfAbsent(jars, k -> KotlinToolchains.loadImplementation(Worker.loader(k, SharedApiClassesClassLoader.newInstance())));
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
    /** With `ic`, compiles only what the changed files and changed classes of the libraries reach. `changes` is `known` (then `modified` and `removed` are complete) or `unknown` (then everything is compiled). */
    static void compile(Msg in, Msg out, Log log) throws Exception {
        var kt = chain(in); var dest = Path.of(in.one("out")); Files.createDirectories(dest);
        var op = JvmPlatformToolchain.from(kt).createJvmCompilationOperation(in.paths("source"), dest);
        var args = new ArrayList<String>(in.all("arg"));
        args.add("-classpath"); args.add(String.join(java.io.File.pathSeparator, in.all("lib")));
        for (var p : in.all("plugin")) args.add("-Xplugin=" + p);
        for (var p : in.all("plugin-option")) { args.add("-P"); args.add("plugin:" + p); }
        op.getCompilerArguments().applyArgumentStrings(args);
        if (in.m.containsKey("ic")) {
            var ic = Path.of(in.one("ic")); Files.createDirectories(ic);
            var known = in.one("changes").equals("known"); var o = op.createSnapshotBasedIcOptions();
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.ROOT_PROJECT_DIR, Path.of(in.one("root")));
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.MODULE_BUILD_DIR, Path.of(in.one("module-out")));
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.KEEP_IC_CACHES_IN_MEMORY, true);
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.PRECISE_JAVA_TRACKING, true);
            // A failed compile leaves the old classes, so the next one can still be incremental.
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.BACKUP_CLASSES, known);
            o.set(JvmSnapshotBasedIncrementalCompilationOptions.ASSURED_NO_CLASSPATH_SNAPSHOT_CHANGES, known && in.on("libs-same"));
            op.set(JvmCompilationOperation.INCREMENTAL_COMPILATION, new JvmSnapshotBasedIncrementalCompilationConfiguration(ic,
                known ? new SourcesChanges.Known(in.files("modified"), in.files("removed")) : SourcesChanges.Unknown.INSTANCE, in.paths("snapshot"), ic.resolve("libs.bin"), o));
        }
        var names = in.m.containsKey("names") ? new Names() : null;
        if (names != null) op.set(JvmCompilationOperation.LOOKUP_TRACKER, names);
        try (var session = kt.createBuildSession()) {
            var r = session.executeOperation(op, kt.createInProcessExecutionPolicy(), logger(log));
            if (r != CompilationResult.COMPILATION_SUCCESS) throw new Failed(r == CompilationResult.COMPILATION_ERROR ? null : "Kotlin: " + r);
        }
        if (names != null) { var all = new HashSet<String>(in.all("source")); names.save(Path.of(in.one("names")), in.m.containsKey("ic") && in.one("changes").equals("known"), all); }
    }
    /** What others can see of a jar or class folder: the folder `to` receives Kotlin's own description of it as `file`, `abi` is a hash of it. */
    static void snapshot(Msg in, Msg out, Log log) throws Exception {
        var kt = chain(in); var op = JvmPlatformToolchain.from(kt).createClasspathSnapshottingOperation(Path.of(in.one("entry")));
        op.set(JvmClasspathSnapshottingOperation.GRANULARITY, in.on("members") ? ClassSnapshotGranularity.CLASS_MEMBER_LEVEL : ClassSnapshotGranularity.CLASS_LEVEL);
        op.set(JvmClasspathSnapshottingOperation.PARSE_INLINED_LOCAL_CLASSES, true);
        try (var session = kt.createBuildSession()) {
            var s = session.executeOperation(op, kt.createInProcessExecutionPolicy(), logger(log));
            // Named after its content: Kotlin remembers these files by name and would not notice a new content.
            var dir = Path.of(in.one("to")); Files.createDirectories(dir); var tmp = Files.createTempFile(dir, "new", null); s.saveSnapshot(tmp.toFile());
            var sum = java.security.MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(tmp)); var to = dir.resolve(HexFormat.of().formatHex(sum, 0, 16) + ".snap"); Files.move(tmp, to, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE); out.put("file", to.toString());
            long h = 1469598103934665603L;
            for (var e : new TreeMap<>(s.getClassSnapshots()).entrySet()) if (e.getValue() instanceof AccessibleClassSnapshot a) { h = (h ^ e.getKey().hashCode()) * 1099511628211L; h = (h ^ a.getClassAbiHash()) * 1099511628211L; h ^= h >>> 29; }
            out.put("abi", Long.toHexString(h));
        }
    }
}
