package tandoor;

import android.databinding.tool.BaseDataBinder;
import android.databinding.tool.LayoutXmlProcessor;
import android.databinding.tool.processing.Scope;
import android.databinding.tool.processing.ScopedException;
import android.databinding.tool.store.GenClassInfoLog;
import android.databinding.tool.store.LayoutInfoInput;
import android.databinding.tool.util.L;
import android.databinding.tool.util.LoggedErrorException;
import android.databinding.tool.util.RelativizableFile;
import android.databinding.tool.writer.JavaFileWriter;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.function.BiConsumer;
import javax.tools.Diagnostic;

/**
 * The two parts of data binding that Android's plugin does outside of the Java compiler, with its own library. The third part, the
 * annotation processor, runs in `javac` or on Java sources and Kotlin stubs in `kapt`.
 *
 * The library keeps its errors and who hears of them in static fields, so only one request at a time may use it.
 */
public final class DataBinding {
    private static final Object ONE = new Object();
    private interface Work { void run() throws Exception; }

    private static void alone(BiConsumer<String, String> log, Work work) throws Exception {
        synchronized (ONE) {
            var said = new ArrayList<String>();
            L.setClient((kind, text, element) -> { if (kind == Diagnostic.Kind.ERROR) said.add(text); else if (kind == Diagnostic.Kind.WARNING) log.accept("w", text); });
            try { work.run(); Scope.assertNoError(); }
            catch (ScopedException e) { throw new Tools.No(e.createHumanReadableMessage()); }
            catch (LoggedErrorException e) { throw new Tools.No(said.isEmpty() ? e.getMessage() : String.join("\n", said)); }
            finally {
                L.setClient(null);
                // What a failed request left behind must not become an error of the next one.
                try { Scope.assertNoError(); } catch (LoggedErrorException e) { }
            }
        }
    }
    private static void fresh(Path dir) throws IOException { delete(dir); Files.createDirectories(dir); }
    private static void delete(Path dir) throws IOException {
        if (!Files.exists(dir, LinkOption.NOFOLLOW_LINKS)) return;
        try (var all = Files.walk(dir)) { for (var p : all.sorted(Comparator.reverseOrder()).toList()) Files.delete(p); }
    }
    /** Files of an earlier run that this one did not write. */
    private static void stale(Path dir, Set<Path> keep) throws IOException {
        if (!Files.isDirectory(dir)) return;
        List<Path> all; try (var s = Files.walk(dir)) { all = s.filter(Files::isRegularFile).toList(); }
        for (var p : all) if (!keep.contains(p)) Files.delete(p);
    }

    /**
     * Takes `&lt;layout>`, variables and expressions out of layouts, and writes down what they said.
     *
     * tool         jars: databinding-compiler-common and what it uses
     * namespace; root: the project's folder, for the paths in the descriptions; viewBinding: true or false
     * layout       own or weak, tab, name below `out` (such as 0/layout/main.xml), tab, file (repeats). weak: a stronger source set has the same layout
     * out          gets the layouts that changed        info   gets a description of each own layout; plain ones have one for view binding
     */
    public static final class Layouts implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            var to = Path.of(Tools.one(in, "out")); var info = Path.of(Tools.one(in, "info")); var root = new File(Tools.one(in, "root")); boolean view = Tools.on(in, "viewBinding");
            alone(log, () -> {
                var none = new Sources(Map.of()); var own = new LayoutXmlProcessor(Tools.one(in, "namespace"), none, f -> null, true); var weak = new LayoutXmlProcessor(Tools.one(in, "namespace"), none, f -> null, true);
                var keep = new HashSet<Path>(); var made = to.resolveSibling(to.getFileName() + ".new");
                try {
                    for (var l : Tools.all(in, "layout")) {
                        var p = l.split("\t", 3); var file = new File(p[2]); var temp = made.resolve(p[1]); Files.createDirectories(temp.getParent());
                        (p[0].equals("own") ? own : weak).processSingleFile(RelativizableFile.fromAbsoluteFile(file, root), temp.toFile(), view, true);
                        var bytes = Files.readAllBytes(temp); if (Arrays.equals(bytes, Files.readAllBytes(file.toPath()))) continue;
                        var f = to.resolve(p[1]); ClassFiles.write(f, bytes); keep.add(f);
                    }
                } finally { delete(made); }
                fresh(info); own.writeLayoutInfoFiles(info.toFile()); Files.createDirectories(to); stale(to, keep);
            });
        }
    }

    /**
     * Writes the classes that a project's own code names, `ActivityMainBinding` for `activity_main.xml`, from the descriptions.
     *
     * tool         as above        namespace, info: as above        viewBinding: true or false
     * out          the Java files        log   gets `namespace-binding_classes.json`: every layout with a class, here and in what the module uses
     * dep          the same files of modules and libraries, in the order of the class path (repeats)
     * old          a folder with the descriptions of layouts that libraries from the first version of data binding have
     * r            `namespace`, tab, `name`: ids and the package whose class R has them, the first wins (repeats). The module's own have no package
     */
    public static final class Classes implements Tools.Run {
        @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
            var to = Path.of(Tools.one(in, "out")); var list = Path.of(Tools.one(in, "log")); var temp = list.resolveSibling(list.getFileName() + ".new"); var namespace = Tools.one(in, "namespace");
            var ids = new HashMap<String, String>(); for (var r : Tools.all(in, "r")) { int t = r.indexOf('\t'); ids.putIfAbsent(r.substring(t + 1), r.substring(0, t)); }
            alone(log, () -> {
                fresh(temp); fresh(list);
                try {
                    var all = new GenClassInfoLog(); for (var d : Tools.all(in, "dep")) all.addAll(GenClassInfoLog.fromFile(new File(d)));
                    var deps = temp.resolve("deps"); Files.createDirectories(deps); all.serialize(deps.resolve("all-binding_classes.json").toFile());
                    var old = Tools.opt(in, "old", null);
                    var args = new LayoutInfoInput.Args(List.of(), List.of(), new File(Tools.one(in, "info")), List.of(deps.toFile()), list.toFile(), temp.resolve("log").toFile(), namespace, false, old == null ? null : new File(old), true, Tools.on(in, "viewBinding"), true);
                    Files.createDirectories(temp.resolve("log")); var files = new TreeMap<String, String>();
                    new BaseDataBinder(new LayoutInfoInput(args), (type, name) -> { var p = type.equals("id") ? ids.get(name.replace('.', '_')) : null; if (p == null) throw new Tools.No("there is no resource @" + type + "/" + name); return p; }).generateAll(new Sources(files));
                    var keep = new HashSet<Path>(); for (var f : files.entrySet()) { var p = to.resolve(f.getKey().replace('.', '/') + ".java"); ClassFiles.write(p, f.getValue().getBytes(StandardCharsets.UTF_8)); keep.add(p); }
                    Files.createDirectories(to); stale(to, keep);
                } finally { delete(temp); }
            });
        }
    }

    private static final class Sources extends JavaFileWriter {
        private final Map<String, String> files;
        Sources(Map<String, String> files) { this.files = files; }
        @Override public void writeToFile(String name, String text) { files.put(name, text); }
        @Override public void deleteFile(String name) { files.remove(name); }
    }
}
