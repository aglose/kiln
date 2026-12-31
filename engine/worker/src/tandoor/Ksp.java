package tandoor;

import com.google.devtools.ksp.impl.KotlinSymbolProcessing;
import com.google.devtools.ksp.processing.*;
import com.google.devtools.ksp.symbol.KSNode;
import com.google.devtools.ksp.symbol.FileLocation;
import java.io.File;
import java.util.*;
import tandoor.Worker.*;

/** KSP 2, which carries its own copy of the Kotlin compiler. */
final class Ksp implements Step {
    @Override public void run(Msg in, Msg out, Log log) throws Exception {
        var api = Ksp.class.getClassLoader(); var procs = Worker.loader(in.all("processor"), in.opt("processor-mark", ""), api); var o = new File(in.one("out"));
        var b = new KSPJvmConfig.Builder();
        b.moduleName = in.one("module"); b.setSourceRoots(in.files("source")); b.setJavaSourceRoots(in.files("java-root")); b.setCommonSourceRoots(in.files("common-source"));
        b.setLibraries(in.files("lib")); b.setFriends(List.of()); b.projectBaseDir = new File(in.one("project")); b.outputBaseDir = o; b.cachesDir = new File(in.one("cache"));
        b.classOutputDir = new File(o, "classes"); b.kotlinOutputDir = new File(o, "kotlin"); b.javaOutputDir = new File(o, "java"); b.resourceOutputDir = new File(o, "resources");
        b.languageVersion = in.one("language"); b.apiVersion = in.one("api"); b.jvmTarget = in.one("jvm-target"); b.setJvmDefaultMode(in.opt("jvm-default", "enable"));
        if (in.m.containsKey("jdk")) b.setJdkHome(new File(in.one("jdk")));
        var opts = new LinkedHashMap<String, String>(); for (var s : in.all("option")) { int i = s.indexOf('='); opts.put(s.substring(0, i), s.substring(i + 1)); } b.setProcessorOptions(opts);
        b.setIncremental(in.on("incremental")); b.setModifiedSources(in.files("modified")); b.setRemovedSources(in.files("removed")); b.setChangedClasses(in.all("changed-class"));
        var providers = new ArrayList<SymbolProcessorProvider>(); for (var p : ServiceLoader.load(SymbolProcessorProvider.class, procs)) providers.add(p);
        // The resolved path can include providers from transitive dependencies.
        for (var p : providers) out.put("provider", p.getClass().getName());
        var fail = new boolean[1];
        var code = new KotlinSymbolProcessing(b.build(), providers, new KSPLogger() {
            String at(String m, KSNode n) { return n != null && n.getLocation() instanceof FileLocation f ? "file://" + f.getFilePath() + ":" + f.getLineNumber() + " " + m : m; }
            public void error(String m, KSNode n) { fail[0] = true; log.line("e", at(m, n)); }
            public void warn(String m, KSNode n) { log.line("w", at(m, n)); }
            public void info(String m, KSNode n) { } public void logging(String m, KSNode n) { }
            public void exception(Throwable t) { fail[0] = true; log.line("e", t.toString()); }
        }).execute();
        if (fail[0] || code != KotlinSymbolProcessing.ExitCode.OK) throw new Failed(null);
        if (in.on("detect-declarations") && KspReads.declarations(procs, in, providers))
            out.put("binary-declarations", "true");
    }
}
