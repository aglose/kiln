package kiln;

import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import org.jetbrains.kotlin.buildtools.api.*;
import org.jetbrains.kotlin.buildtools.api.jvm.JvmPlatformToolchain;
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
    static void compile(Msg in, Msg out, Log log) throws Exception {
        var kt = chain(in); var dest = Path.of(in.one("out")); Files.createDirectories(dest);
        var op = JvmPlatformToolchain.from(kt).createJvmCompilationOperation(in.paths("source"), dest);
        var args = new ArrayList<String>(in.all("arg"));
        args.add("-classpath"); args.add(String.join(java.io.File.pathSeparator, in.all("lib")));
        for (var p : in.all("plugin")) args.add("-Xplugin=" + p);
        for (var p : in.all("plugin-option")) { args.add("-P"); args.add("plugin:" + p); }
        op.getCompilerArguments().applyArgumentStrings(args);
        try (var session = kt.createBuildSession()) {
            var r = session.executeOperation(op, kt.createInProcessExecutionPolicy(), logger(log));
            if (r != CompilationResult.COMPILATION_SUCCESS) throw new Failed(r == CompilationResult.COMPILATION_ERROR ? null : "Kotlin: " + r);
        }
    }
}
