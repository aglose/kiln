package tandoor;

import com.android.tools.r8.*;
import com.android.tools.r8.errors.*;
import com.android.tools.r8.origin.*;
import com.android.tools.r8.references.ClassReference;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.BiConsumer;
import java.util.zip.ZipFile;

/** The side of D8 of the steps dex, dex-merge, global-synthetics and l8. The settings are AGP's (D8DexArchiveBuilder, D8DexArchiveMerger, GlobalSyntheticsGeneratorTool, L8). */
public final class D8Tool implements Tools.Dexer {
    @Override public List<String[]> dex(Map<String, List<String>> in, List<Tools.Input> classes, Tools.Fn<String, byte[]> own, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        boolean debug = Tools.on(in, "debug"), each = Tools.on(in, "perClass"); var to = Path.of(Tools.one(in, "out")); var say = debug ? new DebugDiagnostics(log) : new Say(log); var files = new Output(to, out);
        var b = D8Command.builder(say); for (var c : classes) b.addClassProgramData(c.bytes(), new Class(c.path(), new PathOrigin(Path.of(c.from()))));
        b.setMode(debug ? CompilationMode.DEBUG : CompilationMode.RELEASE).setMinApiLevel(Tools.num(in, "minSdk", null)).setIntermediate(true).setIncludeClassesChecksum(debug).setEnableVerboseSyntheticNames(true);
        b.setProgramConsumer(each ? files.perClass() : files.indexed(0));
        if (debug) b.addAssertionsConfiguration(AssertionsConfiguration.Builder::compileTimeEnableAllAssertions);
        if (Tools.on(in, "apiModel")) b.setEnableExperimentalMissingLibraryApiModeling(true);
        for (var l : must(in, "library")) b.addLibraryResourceProvider(jar(Path.of(l)));
        b.addClasspathResourceProvider(new Own(own)); for (var l : Tools.all(in, "dexClasspath")) b.addClasspathResourceProvider(provider(Path.of(l)));
        var lib = Tools.opt(in, "desugarLib", null); if (lib != null) b.addSpecialLibraryConfiguration(config(Path.of(lib)));
        var globals = Tools.opt(in, "globals", null);
        b.setGlobalSyntheticsConsumer((data, of, h) -> {
            if (globals == null) say.no((of == null ? "this input" : of.getTypeName()) + " needs classes that a whole app may hold only once (global synthetics), but the request does not say what to do with them (`globals`)");
            else if (!globals.equals("universal")) Output.write(Path.of(globals), of == null ? "global.globals" : of.getBinaryName() + ".globals", data, null);
        });
        var edges = Collections.synchronizedList(new ArrayList<String[]>());
        b.setDesugarGraphConsumer(new DesugarGraphConsumer() {
            // What a class took from android.jar does not matter: that is an input of the whole step.
            @Override public void accept(Origin from, Origin on) { if (from instanceof Class f && on instanceof Class o && !f.path.equals(o.path)) edges.add(new String[] { f.path, o.path }); }
            @Override public void finished() { }
        });
        go(say, "D8", () -> D8.run(b.build(), pool(in)), in); files.check(); return edges;
    }

    /**
     * Joins dex files into as few as possible, without compiling again.
     * d8, minSdk, debug as in the dex step; in: .dex files or folders of them (repeats); globals: .globals files or folders of them (repeats); out: folder; threads.
     */
    public static final class Merge implements Tools.Run {
        // Scoped to this D8 class loader. Two complete results are enough for
        // undo and redo. Never keep partial output or silence a diagnostic.
        private record Key(int minSdk, String digest) {}
        private static final Map<Key, Map<String, byte[]>> recent = Collections.synchronizedMap(
            new LinkedHashMap<>(4, .75f, true) {
                @Override protected boolean removeEldestEntry(Map.Entry<Key, Map<String, byte[]>> e) { return size() > 2; }
            });
        private static void field(java.security.MessageDigest hash, byte[] data) {
            for (int n = 24; n >= 0; n -= 8) hash.update((byte) (data.length >>> n));
            hash.update(data);
        }
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            boolean debug = Tools.on(in, "debug"); int min = Tools.num(in, "minSdk", null); var to = Path.of(Tools.one(in, "out")); var files = new Output(to, out);
            var say = new Say((level, message) -> { files.discard(); log.accept(level, message); });
            if (min < 21) throw new Tools.No("minSdk " + min + ": below 21 Android loads only the first dex file itself, and choosing the classes for it is not supported");
            var b = D8Command.builder(say).setDisableDesugaring(true).setEnableVerboseSyntheticNames(true).setIncludeClassesChecksum(debug).setMode(debug ? CompilationMode.DEBUG : CompilationMode.RELEASE).setMinApiLevel(min).setIntermediate(false).setProgramConsumer(files.indexed(0));
            var parts = all(Tools.all(in, "in"), ".dex");
            var hash = debug && Tools.on(in, "remember") && !in.containsKey("about") && !in.containsKey("globals")
                ? java.security.MessageDigest.getInstance("SHA-256") : null;
            for (var f : parts) {
                var data = Files.readAllBytes(f);
                if (hash != null) { field(hash, f.toString().getBytes(StandardCharsets.UTF_8)); field(hash, data); }
                b.addDexProgramData(data, new PathOrigin(f));
            }
            var globals = all(Tools.all(in, "globals"), ".globals"); b.addGlobalSyntheticsFiles(globals);
            if (parts.isEmpty() && globals.isEmpty()) throw new Tools.No("nothing to merge into " + to);
            var about = Tools.opt(in, "about", null); if (about != null) b.setBuildMetadataConsumer(m -> { try { Files.writeString(Path.of(about), m.toJson()); } catch (IOException e) { throw new UncheckedIOException("cannot write " + about, e); } });
            Key key = null;
            if (hash != null) {
                key = new Key(min, HexFormat.of().formatHex(hash.digest()));
                var previous = recent.get(key);
                if (previous != null) {
                    for (var entry : previous.entrySet()) files.restore(entry.getKey(), entry.getValue());
                    files.stale();
                    out.accept("restored", "true");
                    return;
                }
                files.record();
            }
            go(say, "D8", () -> D8.run(b.build(), pool(in)), in); files.stale();
            if (key != null && files.saved != null && !files.saved.isEmpty()) recent.put(key, files.saved);
        }
        private static List<Path> all(List<String> in, String end) throws IOException {
            var r = new ArrayList<Path>();
            for (var i : in) { var p = Path.of(i); if (Files.isDirectory(p)) { try (var w = Files.walk(p)) { w.filter(f -> f.toString().endsWith(end) && Files.isRegularFile(f)).sorted().forEach(r::add); } } else if (Files.isRegularFile(p)) r.add(p); else throw new Tools.No("nothing to merge at " + p); }
            return r;
        }
    }

    /**
     * Every class that D8 may want once per app for this minSdk, as one dex. Depends on D8, library and minSdk alone, so it is made once for all builds.
     * d8, minSdk, library as in the dex step; out: folder; threads.
     */
    public static final class Globals implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            int min = Tools.num(in, "minSdk", null); var lib = must(in, "library").stream().map(Path::of).toList(); var files = new Output(Path.of(Tools.one(in, "out")), out); var made = Collections.synchronizedList(new ArrayList<byte[]>());
            // Both runs warn of classes that android.jar lacks. AGP hides that as well: these classes are about newer versions of Android.
            var say = new Say(log) { @Override public void warning(Diagnostic d) { } };
            go(say, "D8", () -> GlobalSyntheticsGenerator.run(GlobalSyntheticsGeneratorCommand.builder(say).addLibraryFiles(lib).setMinApiLevel(min).setGlobalSyntheticsConsumer((data, of, h) -> made.add(data.copyByteData())).build()), in);
            var b = D8Command.builder(say).addLibraryFiles(lib).setMinApiLevel(min).setMode(CompilationMode.DEBUG).setDisableDesugaring(true).setProgramConsumer(files.indexed(0));
            for (var m : made) b.addGlobalSyntheticsResourceProviders(new GlobalSyntheticsResourceProvider() { public Origin getOrigin() { return Origin.unknown(); } public InputStream getByteStream() { return new ByteArrayInputStream(m); } });
            go(say, "D8", () -> D8.run(b.build(), pool(in)), in); files.stale();
        }
    }

    /**
     * Java's newer library classes for older Android versions, as dex, for a debuggable app: all of them.
     * d8, minSdk, desugarLib as in the dex step; in: desugar_jdk_libs' jar and its configuration's jar, which has the conversions; library: android.jar and all optional libraries of the platform; out: folder; threads.
     */
    public static final class L8 implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            if (!Tools.on(in, "debug")) throw new Tools.No("core library desugaring for an app that is not debuggable: Gradle keeps only the classes that the app uses, which is not supported yet");
            var say = new Say(log); var files = new Output(Path.of(Tools.one(in, "out")), out);
            var b = L8Command.builder(say).addProgramFiles(must(in, "in").stream().map(Path::of).toList()).addSpecialLibraryConfiguration(config(Path.of(Tools.one(in, "desugarLib")))).addLibraryFiles(must(in, "library").stream().map(Path::of).toList())
                .setMinApiLevel(Tools.num(in, "minSdk", null)).setMode(CompilationMode.DEBUG).setProgramConsumer(files.indexed(1000));   // AGP counts from 1000, so that the names never meet the app's own
            go(say, "L8", () -> com.android.tools.r8.L8.run(b.build(), pool(in)), in); files.stale();
        }
    }

    // --- what goes in

    /** Where a class is from. The path is kept for the graph. */
    private static final class Class extends Origin { final String path; Class(String path, Origin in) { super(in); this.path = path; } @Override public String part() { return path; } }

    private static List<String> must(Map<String, List<String>> in, String k) { var l = Tools.all(in, k); if (l.isEmpty()) throw new Tools.No("the request misses '" + k + "'"); return l; }

    /** The module's classes that are not compiled in this run. D8 asks for the few that it needs. */
    private record Own(Tools.Fn<String, byte[]> find) implements ClassFileResourceProvider {
        public Set<String> getClassDescriptors() { return Set.of(); }
        public ProgramResource getProgramResource(String d) {
            var path = d.substring(1, d.length() - 1) + ".class";
            try { var b = find.of(path); return b == null ? null : ProgramResource.fromBytes(new Class(path, Origin.root()), ProgramResource.Kind.CF, b, Set.of(d)); } catch (Exception e) { throw new IllegalStateException("cannot read " + path, e); }
        }
    }

    private record Kept(long time, long size, ClassFileResourceProvider of) { }
    private static final Map<Path, Kept> JARS = new ConcurrentHashMap<>();
    private static ClassFileResourceProvider provider(Path p) {
        return Files.isDirectory(p) ? new Own(c -> { var f = p.resolve(c); return Files.isRegularFile(f) ? Files.readAllBytes(f) : null; }) : jar(p);
    }
    /** A jar stays open for the next requests, with its list of classes. */
    static ClassFileResourceProvider jar(Path p) {
        try {
            long time = Files.getLastModifiedTime(p).toMillis(), size = Files.size(p);
            return JARS.compute(p, (k, old) -> { if (old != null && old.time == time && old.size == size) return old; try { return new Kept(time, size, new Jar(new ZipFile(p.toFile()), p)); } catch (IOException e) { throw new Tools.No("cannot read " + p + ": " + e.getMessage()); } }).of;
        } catch (IOException e) { throw new Tools.No("cannot read the jar " + p); }
    }
    private static final class Jar implements ClassFileResourceProvider {
        private final ZipFile zip; private final Origin at; private final Set<String> names = new HashSet<>();
        /** R8 wants everything at once, and then reads on many threads. */
        @Override public void getProgramResources(java.util.function.Consumer<ProgramResource> to) { for (var n : names) to.accept(getProgramResource(n)); }
        Jar(ZipFile zip, Path p) { this.zip = zip; at = new PathOrigin(p); zip.stream().forEach(e -> { var n = e.getName(); if (ClassFiles.isClass(n)) names.add('L' + n.substring(0, n.length() - 6) + ';'); }); }
        @Override public Set<String> getClassDescriptors() { return names; }
        @Override public ProgramResource getProgramResource(String d) {
            if (!names.contains(d)) return null; var n = d.substring(1, d.length() - 1) + ".class";
            try (var s = zip.getInputStream(zip.getEntry(n))) { return ProgramResource.fromBytes(new ArchiveEntryOrigin(n, at), ProgramResource.Kind.CF, s.readAllBytes(), Set.of(d)); } catch (IOException e) { throw new UncheckedIOException("cannot read " + n + " in " + at, e); }
        }
        @Override public void finished(DiagnosticsHandler h) { }   // D8 is done with it, others are not
    }
    static String config(Path p) throws IOException {
        if (p.toString().endsWith(".json")) return Files.readString(p);
        try (var z = new ZipFile(p.toFile())) {
            var e = z.getEntry("META-INF/desugar/d8/desugar.json"); if (e == null) throw new Tools.No("no META-INF/desugar/d8/desugar.json in " + p);
            return new String(z.getInputStream(e).readAllBytes(), StandardCharsets.UTF_8);
        }
    }

    // --- what comes out

    /** Writes dex files into a folder and remembers which. Files with the same content stay as they are. */
    static final class Output {
        private volatile Map<String, byte[]> saved;
        private int remaining = 16 << 20;
        synchronized void record() { if (remaining > 0) saved = new TreeMap<>(); }
        synchronized void discard() { saved = null; remaining = 0; }
        private synchronized void remember(String name, byte[] bytes) {
            if (saved == null) return;
            if (bytes.length > remaining) { discard(); return; }
            remaining -= bytes.length;
            saved.put(name, bytes);
        }
        void restore(String name, byte[] bytes) throws IOException {
            all.add(name);
            if (ClassFiles.write(to.resolve(name), bytes)) out.accept("wrote", name);
        }
        private final Path to; private final BiConsumer<String, String> out; private final Set<String> all = ConcurrentHashMap.newKeySet(); private volatile IOException broke;
        Output(Path to, BiConsumer<String, String> out) { this.to = to; this.out = out; }
        DexFilePerClassFileConsumer perClass() {
            return new DexFilePerClassFileConsumer() {
                @Override public void accept(String of, ByteDataView data, Set<String> classes, DiagnosticsHandler h) { put(of.substring(1, of.length() - 1) + ".dex", data); }
                @Override public void finished(DiagnosticsHandler h) { }
            };
        }
        DexIndexedConsumer indexed(int from) {
            return new DexIndexedConsumer() {
                @Override public void accept(int i, ByteDataView data, Set<String> classes, DiagnosticsHandler h) { put(from == 0 && i == 0 ? "classes.dex" : "classes" + (from == 0 ? i + 1 : from + i) + ".dex", data); }
                @Override public void finished(DiagnosticsHandler h) { }
            };
        }
        private void put(String name, ByteDataView data) {
            all.add(name);
            try { write(to, name, data, this); } catch (UncheckedIOException e) { broke = e.getCause(); }
        }
        static void write(Path to, String name, ByteDataView data, Output of) {
            var bytes = data.copyByteData();
            try { if (ClassFiles.write(to.resolve(name), bytes) && of != null) synchronized (of.out) { of.out.accept("wrote", name); } } catch (IOException e) { throw new UncheckedIOException("cannot write " + to.resolve(name), e); }
            if (of != null && of.saved != null) of.remember(name, bytes);
        }
        void check() throws IOException { if (broke != null) throw broke; for (var n : all) out.accept("file", n); }
        /** For steps that always write all their files: removes what an earlier run left. */
        void stale() throws IOException {
            if (broke != null) throw broke; if (!Files.isDirectory(to)) return;
            try (var l = Files.list(to)) { for (var f : (Iterable<Path>) l::iterator) { var n = f.getFileName().toString(); if (n.endsWith(".dex") && !all.contains(n)) { Files.delete(f); out.accept("wrote", n); } } }
        }
    }

    // --- running and messages

    interface Work { void run() throws Exception; }
    static void go(Say say, String tool, Work w, Map<String, List<String>> in) throws Exception {
        try { w.run(); if (say.errors.get() > 0) throw new Tools.No(tool + " failed"); }
        catch (CompilationFailedException e) {
            // D8 says what is wrong through the handler. If it did not, its exception is all there is.
            if (say.errors.get() == 0) throw new Tools.No(tool + " failed: " + (e.getCause() == null ? e.getMessage() : e.getCause().toString()));
            throw new Tools.No(tool + " failed" + (say.sdk > 0 ? "; the code needs minSdk " + say.sdk + " or higher" : ""));
        } finally { var p = POOL.get(); if (p != null) { POOL.remove(); p.shutdown(); } }
    }
    static class Say implements DiagnosticsHandler {
        private final BiConsumer<String, String> log; final java.util.concurrent.atomic.AtomicInteger errors = new java.util.concurrent.atomic.AtomicInteger(); volatile int sdk;
        Say(BiConsumer<String, String> log) { this.log = log; }
        private synchronized void say(String level, Diagnostic d) { var o = d.getOrigin(); var p = d.getPosition() == com.android.tools.r8.position.Position.UNKNOWN ? "" : d.getPosition().getDescription(); log.accept(level, (o == null || o == Origin.unknown() ? "" : o + (p == null || p.isEmpty() ? "" : " " + p) + ": ") + d.getDiagnosticMessage()); }
        synchronized void no(String m) { errors.incrementAndGet(); log.accept("e", m); }
        @Override public void error(Diagnostic d) { errors.incrementAndGet(); if (d instanceof UnsupportedFeatureDiagnostic f) sdk = Math.max(sdk, f.getSupportedApiLevel()); say("e", d); }
        @Override public void warning(Diagnostic d) { say("w", d); }
        @Override public void info(Diagnostic d) { }
        @Override public DiagnosticsLevel modifyDiagnosticsLevel(DiagnosticsLevel l, Diagnostic d) { return d instanceof DesugarDiagnostic ? DiagnosticsLevel.INFO : d instanceof UnsupportedFeatureDiagnostic ? DiagnosticsLevel.ERROR : l; }
    }

    // D8 reports the incompatible Kotlin metadata versions only at info level.
    // Keep its warnings intact and explain each mismatch once per dex invocation.
    private static final class DebugDiagnostics extends Say {
        private static final java.util.regex.Pattern VERSION = java.util.regex.Pattern.compile(
            "Provided Metadata instance has version ([0-9]+(?:\\.[0-9]+)+), while maximum supported version is ([0-9]+(?:\\.[0-9]+)+)");
        private final Set<String> reported = new HashSet<>();
        private final BiConsumer<String, String> log;
        DebugDiagnostics(BiConsumer<String, String> log) { super(log); this.log = log; }
        @Override public synchronized void info(Diagnostic d) {
            var match = VERSION.matcher(d.getDiagnosticMessage());
            if (match.find() && reported.add(match.group())) {
                log.accept("w", "D8 " + Version.getVersionString().split(" ", 2)[0] + " supports Kotlin metadata through " + match.group(2)
                    + " but found " + match.group(1) + ". Select a compatible Android builder or Kotlin version and run tandoor lock.");
            }
        }
    }

    private static final ThreadLocal<ExecutorService> POOL = new ThreadLocal<>();
    /** One thread means this one: many small jars at a time, each on its own request, is the usual case. */
    static ExecutorService pool(Map<String, List<String>> in) {
        int n = Tools.num(in, "threads", "1"); ExecutorService p = n > 1 ? Executors.newFixedThreadPool(n, r -> { var t = new Thread(null, r, "d8", 16L << 20); t.setDaemon(true); return t; }) : new AbstractExecutorService() {
            private volatile boolean off;
            @Override public void execute(Runnable r) { r.run(); }
            @Override public void shutdown() { off = true; }
            @Override public List<Runnable> shutdownNow() { off = true; return List.of(); }
            @Override public boolean isShutdown() { return off; }
            @Override public boolean isTerminated() { return off; }
            @Override public boolean awaitTermination(long t, TimeUnit u) { return true; }
        };
        POOL.set(p); return p;
    }
}
