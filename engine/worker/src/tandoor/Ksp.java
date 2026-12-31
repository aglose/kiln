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
    static final class Trace {
        final long t0 = System.nanoTime();
        final Thread owner = Thread.currentThread();
        final java.lang.management.ThreadMXBean threads = java.lang.management.ManagementFactory.getThreadMXBean();
        final long cpu = threads.getCurrentThreadCpuTime();
        final java.lang.management.CompilationMXBean jit = java.lang.management.ManagementFactory.getCompilationMXBean();
        final long compiled = jit.getTotalCompilationTime();
        final Map<String, Long> times = new TreeMap<>();
        final Map<String, Integer> counts = new TreeMap<>(), samples = new HashMap<>();
        volatile boolean done;
        final Thread observer = new Thread(() -> {
            while (!done) {
                try { Thread.sleep(15); } catch (InterruptedException e) { return; }
                if (done) break;
                var methods = new HashSet<String>();
                for (var f : owner.getStackTrace()) {
                    String c = f.getClassName();
                    if (c.startsWith("tandoor.Ksp")) break;
                    methods.add(c.substring(c.lastIndexOf('.')+1) + "." + f.getMethodName());
                }
                for (var m : methods) samples.merge(m,1,Integer::sum);
            }
        });
        Trace() { observer.setDaemon(true); observer.start(); }
        void add(String key, long start) {
            times.merge(key, (System.nanoTime()-start)/1000, Long::sum);
            counts.merge(key,1,Integer::sum);
        }
        SymbolProcessorProvider profile(SymbolProcessorProvider provider) {
            String name = provider.getClass().getName();
            return env -> {
                long start = System.nanoTime();
                var processor = provider.create(env);
                add(name+".create",start);
                return (SymbolProcessor) java.lang.reflect.Proxy.newProxyInstance(Ksp.class.getClassLoader(),
                    new Class<?>[]{SymbolProcessor.class},(proxy,method,args) -> {
                        long t = System.nanoTime();
                        try { return method.invoke(processor,args); }
                        catch (java.lang.reflect.InvocationTargetException failure) { throw failure.getCause(); }
                        finally { add(name+"."+method.getName(),t); }
                    });
            };
        }
        void finish(Msg in, ClassLoader loader) throws Exception {
            add("total",t0); times.put("cpu",(threads.getCurrentThreadCpuTime()-cpu)/1000);
            times.put("jit",(jit.getTotalCompilationTime()-compiled)*1000);
            done = true;
            observer.join();
            var text = new StringBuilder("KSPTRACE ").append(in.one("module")).append(" ").append(System.identityHashCode(loader))
              .append(" ").append(in.all("source").size()).append(" ").append(in.all("lib").size());
            times.forEach((k,v) -> text.append(" ").append(k).append(":").append(v).append(":").append(counts.getOrDefault(k,1)));
            text.append(" samples");
            samples.forEach((k,v) -> text.append(" ").append(k).append(":").append(v));
            System.err.println(text);
        }
    }
    @Override public void run(Msg in, Msg out, Log log) throws Exception {
        var trace = new Trace();
        var api = Ksp.class.getClassLoader(); var procs = Worker.loader(in.all("processor"), in.opt("processor-mark", ""), api); var o = new File(in.one("out"));
        var b = new KSPJvmConfig.Builder();
        b.moduleName = in.one("module"); b.setSourceRoots(in.files("source")); b.setJavaSourceRoots(in.files("java-root")); b.setCommonSourceRoots(in.files("common-source"));
        b.setLibraries(in.files("lib")); b.setFriends(List.of()); b.projectBaseDir = new File(in.one("project")); b.outputBaseDir = o; b.cachesDir = new File(in.one("cache"));
        b.classOutputDir = new File(o, "classes"); b.kotlinOutputDir = new File(o, "kotlin"); b.javaOutputDir = new File(o, "java"); b.resourceOutputDir = new File(o, "resources");
        b.languageVersion = in.one("language"); b.apiVersion = in.one("api"); b.jvmTarget = in.one("jvm-target"); b.setJvmDefaultMode(in.opt("jvm-default", "enable"));
        if (in.m.containsKey("jdk")) b.setJdkHome(new File(in.one("jdk")));
        var opts = new LinkedHashMap<String, String>(); for (var s : in.all("option")) { int i = s.indexOf('='); opts.put(s.substring(0, i), s.substring(i + 1)); } b.setProcessorOptions(opts);
        b.setIncremental(in.on("incremental")); b.setModifiedSources(in.files("modified")); b.setRemovedSources(in.files("removed")); b.setChangedClasses(in.all("changed-class"));
        trace.add("setup",trace.t0); long service = System.nanoTime();
        var providers = new ArrayList<SymbolProcessorProvider>(); for (var p : ServiceLoader.load(SymbolProcessorProvider.class, procs)) providers.add(p);
        // The resolved path can include providers from transitive dependencies.
        for (var p : providers) out.put("provider", p.getClass().getName());
        trace.add("service",service); long run = System.nanoTime();
        var fail = new boolean[1];
        var code = new KotlinSymbolProcessing(b.build(), providers.stream().map(trace::profile).toList(), new KSPLogger() {
            String at(String m, KSNode n) { return n != null && n.getLocation() instanceof FileLocation f ? "file://" + f.getFilePath() + ":" + f.getLineNumber() + " " + m : m; }
            public void error(String m, KSNode n) { fail[0] = true; log.line("e", at(m, n)); }
            public void warn(String m, KSNode n) { log.line("w", at(m, n)); }
            public void info(String m, KSNode n) { } public void logging(String m, KSNode n) { }
            public void exception(Throwable t) { fail[0] = true; log.line("e", t.toString()); }
        }).execute();
        trace.add("execute",run); long detect = System.nanoTime();
        if (fail[0] || code != KotlinSymbolProcessing.ExitCode.OK) throw new Failed(null);
        if (in.on("detect-declarations")) KspReads.detect(procs, in, providers, out);
        trace.add("detect",detect); trace.finish(in,procs);
    }
}
