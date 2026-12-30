package tandoor;

import com.android.tools.r8.*;
import com.android.tools.r8.diagnostic.*;
import com.android.tools.r8.errors.*;
import com.android.tools.r8.origin.*;
import com.android.tools.r8.profile.art.*;
import com.android.tools.r8.references.Reference;
import com.android.tools.r8.startup.*;
import java.io.*;
import java.lang.management.ManagementFactory;
import java.util.concurrent.Executors;
import java.nio.charset.*;
import java.nio.file.*;
import java.util.*;
import java.util.function.BiConsumer;
import java.util.zip.*;

/** The side of R8 of the steps shrink and l8-shrink. */
public final class R8Tool implements Tools.Dexer {
    /** Names a file of rules as people know it: by its library. */
    private static final class Named extends PathOrigin { private final String name; Named(String name, Path p) { super(p); this.name = name; } @Override public String part() { return name; } }

    @Override public List<String[]> dex(Map<String, List<String>> in, List<Tools.Input> classes, Tools.Fn<String, byte[]> own, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        var to = Path.of(Tools.one(in, "out")); var reports = Path.of(Tools.one(in, "reports")); Files.createDirectories(reports); var dex = new D8Tool.Output(to, out);
        for (var n : List.of("mapping.txt", "seeds.txt", "usage.txt", "configuration.txt", "resources.txt", "missing_rules.txt", "r8.json")) Files.deleteIfExists(reports.resolve(n));
        var say = new D8Tool.Say(log) {
            @Override public void error(Diagnostic d) {
                if (d instanceof MissingDefinitionsDiagnostic m) {
                    var b = new StringBuilder("# Add these rules to the keep rules if the classes are really not needed.\n"); m.getMissingDefinitions().forEach(x -> { if (x.isMissingClass()) b.append("-dontwarn ").append(x.asMissingClass().getClassReference().getTypeName()).append('\n'); });
                    try { Files.writeString(reports.resolve("missing_rules.txt"), b); no("the code uses classes that are not there; the rules that would hide this are in " + reports.resolve("missing_rules.txt")); } catch (IOException e) { throw new UncheckedIOException("cannot write " + reports, e); }
                }
                super.error(d);
            }
        };
        var b = R8Command.builder(say); b.setMinApiLevel(Tools.num(in, "minSdk", null));
        var lib = Tools.opt(in, "desugarLib", null); if (lib != null) b.addSpecialLibraryConfiguration(D8Tool.config(Path.of(lib)));
        for (var r : Tools.all(in, "rules")) { int t = r.indexOf('\t'); var f = Path.of(r.substring(t + 1)); b.addProguardConfiguration(Files.readAllLines(f), new Named(r.substring(0, t), f)); }
        if (!Tools.all(in, "rule").isEmpty()) b.addProguardConfiguration(Tools.all(in, "rule"), Origin.unknown());
        b.setProguardMapOutputPath(reports.resolve("mapping.txt")).setProguardSeedsConsumer(file(reports, "seeds.txt")).setProguardUsageConsumer(file(reports, "usage.txt")).setProguardConfigurationConsumer(file(reports, "configuration.txt"));
        b.setBuildMetadataConsumer(m -> { try { Files.writeString(reports.resolve("r8.json"), m.toJson()); } catch (IOException e) { throw new UncheckedIOException("cannot write " + reports, e); } });
        var javaOut = Tools.opt(in, "javaOut", null); var rest = javaOut == null ? null : new Rest(Path.of(javaOut));
        b.setProgramConsumer(new DexIndexedConsumer.ForwardingConsumer(dex.indexed(0)) { @Override public DataResourceConsumer getDataResourceConsumer() { return rest; } });
        boolean debug = Tools.on(in, "debug"); if (debug) b.addAssertionsConfiguration(AssertionsConfiguration.Builder::compileTimeEnableAllAssertions);
        b.setMode(debug ? CompilationMode.DEBUG : CompilationMode.RELEASE).setEnableVerboseSyntheticNames(true).setProguardCompatibility(Tools.on(in, "compat")).enableLegacyFullModeForKeepRules(Tools.on(in, "lenient")).setEnableExperimentalMissingLibraryApiModeling(true);
        for (var c : classes) b.addClassProgramData(c.bytes(), new ArchiveEntryOrigin(c.path(), new PathOrigin(Path.of(c.from()))));
        for (var l : Tools.all(in, "lib")) b.addProgramResourceProvider(new ClassesOnly(ArchiveProgramResourceProvider.fromArchive(Path.of(l))));
        for (var l : Tools.all(in, "library")) b.addLibraryResourceProvider(D8Tool.jar(Path.of(l)));
        var java = Tools.opt(in, "java", null); if (java != null) b.addProgramResourceProvider(new Data(Path.of(java)));
        var profile = Tools.opt(in, "profile", null); if (profile != null) rewrite(b, Path.of(profile), Path.of(Tools.one(in, "profileOut")));
        var startup = Tools.opt(in, "startup", null);
        if (startup != null) b.addStartupProfileProviders(new StartupProfileProvider() {
            public Origin getOrigin() { return new PathOrigin(Path.of(startup)); }
            public void getStartupProfile(StartupProfileBuilder p) { p.addHumanReadableArtProfile(text(Path.of(startup)), x -> { }); }
        });
        var splits = new ArrayList<Rest>(); var parts = new ArrayList<D8Tool.Output>();
        for (var name : Tools.all(in, "split")) {
            var at = reports.resolve("features").resolve(name); Files.createDirectories(at.resolve("dex")); var files = new D8Tool.Output(at.resolve("dex"), out); parts.add(files); var more = new Rest(at.resolve("java.jar")); splits.add(more); var mine = named(in, "splitIn", name); var data = named(in, "splitJava", name);
            b.addFeatureSplit(f -> {
                for (var p : mine) f.addProgramResourceProvider(Files.isDirectory(p) ? new Folder(p) : new ClassesOnly(ArchiveProgramResourceProvider.fromArchive(p)));
                for (var p : data) f.addProgramResourceProvider(new Data(p));
                return f.setProgramConsumer(new DexIndexedConsumer.ForwardingConsumer(files.indexed(0)) { @Override public DataResourceConsumer getDataResourceConsumer() { return more; } }).build();
            });
        }
        var res = Tools.opt(in, "res", null);
        if (res != null) {
            // As AGP does it: the resources come as a split without code, the files with rules for them with the application.
            b.addFeatureSplit(f -> f.setAndroidResourceProvider(new ArchiveProtoAndroidResourceProvider(Path.of(res))).setAndroidResourceConsumer(new ArchiveProtoAndroidResourceConsumer(Path.of(Tools.one(in, "resOut")))).setProgramConsumer(DexIndexedConsumer.emptyConsumer()).build());
            var keep = Tools.all(in, "resKeep").stream().map(f -> (AndroidResourceInput) new KeepFile(Path.of(f))).toList();
            b.setAndroidResourceProvider(() -> keep); b.setAndroidResourceConsumer((r, h) -> { });
            boolean both = Tools.opt(in, "optimizeRes", "true").equals("true"); b.setResourceShrinkerConfiguration(c -> { if (both) c.enableOptimizedShrinkingWithR8(); return c.setDebugConsumer(file(reports, "resources.txt")).build(); });
        }
        try { D8Tool.go(say, "R8", () -> {
            var command = b.build();
            var test = System.getenv("TANDOOR_SCREEN_POOL");
            if (test != null && !test.equals("fork")) in.put("threads", List.of(test));
            var pool = "fork".equals(test) ? Executors.newWorkStealingPool(4) : D8Tool.pool(in);
            var file = System.getenv("TANDOOR_SCREEN_START");
            if (file != null) Files.writeString(Path.of(file), Long.toString(ManagementFactory.getRuntimeMXBean().getUptime()));
            R8.run(command, pool);
        }, in); } finally { if (rest != null) rest.close(); for (var r : splits) r.close(); }
        for (var f : parts) f.stale();
        dex.stale(); if (!Files.exists(reports.resolve("mapping.txt"))) Files.createFile(reports.resolve("mapping.txt")); return List.of();
    }

    /** Java's newer library classes under the names that they have on older Android versions, as class files: to find out which of them an application uses. d8, minSdk, desugarLib, in, library, threads as in l8; out: a jar. */
    public static final class Whole implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            var say = new D8Tool.Say(log); var parts = Tools.all(in, "in").stream().map(Path::of).toList(); var library = Tools.all(in, "library").stream().map(Path::of).toList();
            var b = L8Command.builder(say).addProgramFiles(parts).addSpecialLibraryConfiguration(D8Tool.config(Path.of(Tools.one(in, "desugarLib")))).addLibraryFiles(library).setMinApiLevel(Tools.num(in, "minSdk", null)).setMode(CompilationMode.RELEASE).setProgramConsumer(new ClassFileConsumer.ArchiveConsumer(Path.of(Tools.one(in, "out"))));
            D8Tool.go(say, "L8", () -> com.android.tools.r8.L8.run(b.build(), D8Tool.pool(in)), in);
        }
    }

    /**
     * Java's newer library classes for older Android versions, as dex, without what the application does not use.
     * d8, minSdk, desugarLib, in, library, out, threads as in l8; dex: the folders with the dex files of the application (repeats); whole: the jar of l8-classes;
     * keepNames: true for an application that is not renamed itself; mapping: that of R8; mappingOut: the same with the names of these classes at its end; profile, profileOut as in shrink.
     */
    public static final class Desugared implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            var say = new D8Tool.Say(log); var to = Path.of(Tools.one(in, "out")); var files = new D8Tool.Output(to, out); int min = Tools.num(in, "minSdk", null); var config = D8Tool.config(Path.of(Tools.one(in, "desugarLib")));
            var parts = Tools.all(in, "in").stream().map(Path::of).toList(); var library = Tools.all(in, "library").stream().map(Path::of).toList(); var whole = Path.of(Tools.one(in, "whole"));
            var dex = new ArrayList<Path>(); for (var d : Tools.all(in, "dex")) try (var l = Files.walk(Path.of(d))) { l.filter(f -> f.toString().endsWith(".dex")).sorted().forEach(dex::add); }
            var map = Tools.opt(in, "mapping", null); var mapOut = map == null ? null : Path.of(Tools.one(in, "mappingOut")); if (map != null) Files.copy(Path.of(map), mapOut, StandardCopyOption.REPLACE_EXISTING);
            var rules = new StringBuilder();
            D8Tool.go(say, "R8", () -> com.android.tools.r8.tracereferences.TraceReferences.run(com.android.tools.r8.tracereferences.TraceReferencesCommand.builder(say).setConsumer(com.android.tools.r8.tracereferences.TraceReferencesKeepRules.builder().setAllowObfuscation(false).setOutputConsumer((s, h) -> rules.append(s)).build()).addLibraryFiles(library).addTargetFiles(whole).addSourceFiles(dex).build()), in);
            if (rules.toString().isBlank()) { files.stale(); return; }   // the application uses none of them
            var names = map == null ? null : Files.createTempFile("l8", ".txt");
            var b = L8Command.builder(say).addProgramFiles(parts).addSpecialLibraryConfiguration(config).addLibraryFiles(library).setMinApiLevel(min).setMode(Tools.on(in, "debug") ? CompilationMode.DEBUG : CompilationMode.RELEASE).setProgramConsumer(files.indexed(1000)).addProguardConfiguration(List.of(rules.toString().split("\n")), Origin.unknown());
            if (Tools.on(in, "keepNames")) b.addProguardConfiguration(List.of("-dontobfuscate", "-dontoptimize"), Origin.unknown());
            if (names != null) {
                b.setProguardMapOutputPath(names); String id = null; try (var l = Files.lines(Path.of(map))) { id = l.takeWhile(x -> x.startsWith("#")).filter(x -> x.startsWith("# pg_map_id: ")).findFirst().map(x -> x.substring(13).trim()).orElse(null); }
                if (id != null) b.addProguardConfiguration(List.of("-keepattributes SourceFile", "-renamesourcefileattribute \"r8-map-id-" + id + "\""), Origin.unknown());
            }
            var profile = Tools.opt(in, "profile", null); if (profile != null) rewrite(b, Path.of(profile), Path.of(Tools.one(in, "profileOut")));
            D8Tool.go(say, "L8", () -> com.android.tools.r8.L8.run(b.build(), D8Tool.pool(in)), in); files.stale();
            if (names != null) try (var w = Files.newBufferedWriter(mapOut, StandardOpenOption.APPEND); var l = Files.lines(names)) {
                w.write("\n# L8 Desugaring Mapping\n"); var i = l.dropWhile(x -> x.stripLeading().startsWith("#")).iterator(); while (i.hasNext()) { w.write(i.next()); w.write('\n'); }
            } finally { Files.deleteIfExists(names); }
        }
    }

    private static List<Path> named(Map<String, List<String>> in, String key, String name) { return Tools.all(in, key).stream().filter(x -> x.startsWith(name + "\t")).map(x -> Path.of(x.substring(name.length() + 1))).toList(); }
    /** The classes in a folder, in the order of their names. */
    private record Folder(Path at) implements ProgramResourceProvider {
        public Collection<ProgramResource> getProgramResources() throws ResourceException {
            try (var l = Files.walk(at)) {
                var r = new ArrayList<ProgramResource>();
                for (var f : (Iterable<Path>) l.filter(x -> Files.isRegularFile(x)).sorted()::iterator) {
                    var n = at.relativize(f).toString().replace('\\', '/'); if (ClassFiles.isClass(n)) r.add(ProgramResource.fromBytes(new ArchiveEntryOrigin(n, new PathOrigin(at)), ProgramResource.Kind.CF, Files.readAllBytes(f), Set.of("L" + n.substring(0, n.length() - 6) + ";")));
                }
                return r;
            } catch (IOException e) { throw new ResourceException(new PathOrigin(at), e); }
        }
    }
    private static StringConsumer file(Path dir, String name) { return new StringConsumer.FileConsumer(dir.resolve(name)); }
    private static TextInputStream text(Path f) { return new TextInputStream() { public InputStream getInputStream() { try { return Files.newInputStream(f); } catch (IOException e) { throw new UncheckedIOException("cannot read " + f, e); } } public Charset getCharset() { return StandardCharsets.UTF_8; } }; }
    /** The baseline profile names classes and methods, so it has to follow when they get other names. */
    private static void rewrite(BaseCompilerCommand.Builder<?, ?> b, Path from, Path to) {
        b.addArtProfileForRewriting(new ArtProfileProvider() {
            public Origin getOrigin() { return new PathOrigin(from); }
            public void getArtProfile(ArtProfileBuilder p) { p.addHumanReadableArtProfile(text(from), x -> { }); }
        }, new ArtProfileConsumer() {
            @Override public TextOutputStream getHumanReadableArtProfileConsumer() { return new TextOutputStream() { public OutputStream getOutputStream() { try { return new BufferedOutputStream(Files.newOutputStream(to)); } catch (IOException e) { throw new UncheckedIOException("cannot write " + to, e); } } public Charset getCharset() { return StandardCharsets.UTF_8; } }; }
            @Override public void finished(DiagnosticsHandler h) { }
        });
    }
    private record KeepFile(Path f) implements AndroidResourceInput {
        public Origin getOrigin() { return new PathOrigin(f); }
        public ResourcePath getPath() { return () -> f.toString().replace('\\', '/'); }
        public Kind getKind() { return Kind.KEEP_RULE_FILE; }
        public InputStream getByteStream() { try { return new ByteArrayInputStream(Files.readAllBytes(f)); } catch (IOException e) { throw new UncheckedIOException("cannot read " + f, e); } }
    }
    /** The other files in the jar of a library come from the merged jar. */
    private record ClassesOnly(ProgramResourceProvider of) implements ProgramResourceProvider {
        public Collection<ProgramResource> getProgramResources() throws ResourceException { return of.getProgramResources(); }
        @Override public DataResourceProvider getDataResourceProvider() { return null; }
    }
    /** Files that are no classes. */
    private record Data(Path jar) implements ProgramResourceProvider {
        public Collection<ProgramResource> getProgramResources() { return List.of(); }
        @Override public DataResourceProvider getDataResourceProvider() {
            return v -> {
                try (var z = new ZipFile(jar.toFile())) {
                    var at = new PathOrigin(jar); var l = z.entries();
                    while (l.hasMoreElements()) { var e = l.nextElement(); if (!e.isDirectory()) { byte[] b; try (var s = z.getInputStream(e)) { b = s.readAllBytes(); } v.visit(DataEntryResource.fromBytes(b, e.getName(), new ArchiveEntryOrigin(e.getName(), at))); } }
                } catch (IOException e) { throw new ResourceException(new PathOrigin(jar), e); }
            };
        }
    }
    /** What R8 leaves of these files, as a jar in a fixed order. */
    private static final class Rest implements DataResourceConsumer {
        private final Path to; private final TreeMap<String, byte[]> all = new TreeMap<>(); private boolean done; Rest(Path to) { this.to = to; }
        @Override public void accept(DataDirectoryResource d, DiagnosticsHandler h) { }
        @Override public synchronized void accept(DataEntryResource f, DiagnosticsHandler h) { try (var s = f.getByteStream()) { all.put(f.getName(), s.readAllBytes()); } catch (IOException | ResourceException e) { throw new IllegalStateException("cannot read " + f.getName(), e); } }
        @Override public void finished(DiagnosticsHandler h) { done = true; }
        void close() throws IOException { if (!done) return; try (var j = new ClassFiles.Jar(to)) { for (var e : all.entrySet()) j.put(e.getKey(), e.getValue()); j.done(); } }
    }
}
