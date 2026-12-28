package tandoor;

import dagger.hilt.android.plugin.root.*;
import dagger.hilt.android.plugin.task.Aggregator;
import dagger.hilt.processor.internal.root.ir.*;
import java.io.*;
import java.lang.reflect.Method;
import java.nio.file.*;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.function.BiConsumer;
import org.objectweb.asm.Opcodes;
import org.slf4j.helpers.NOPLogger;

/**
 * What Hilt's AggregateDepsTask does for an application: finds the marker classes that Hilt left in every module and library, and writes the Java
 * sources that name them all. Runs next to the project's Hilt plugin.
 *
 * tool     jars: the Hilt plugin, ASM, JavaPoet, kotlin-stdlib, slf4j-api
 * in       the application's class path in order, its own classes last: jars, .aar files, folders (repeats)
 * out      folder for the sources; belongs to this step alone
 * digest   the answer of the run before; when nothing it stands for changed, the sources stay as they are
 * crossCompilationRootValidation   as in the hilt block, default true
 *
 * Answer: digest, over the marker classes alone and in order: only these decide the result. markers and roots (counts), same (true: nothing was written).
 */
public final class Hilt implements Tools.Run {
    private record Marker(String path, byte[] bytes) { }
    private record Kept(long time, long size, List<Marker> markers) { }
    private static final Map<Path, Kept> JARS = new ConcurrentHashMap<>();

    @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        boolean validate = !Tools.opt(in, "crossCompilationRootValidation", "true").equals("false"); var to = Path.of(Tools.one(in, "out"));
        var all = new ArrayList<Marker>(); for (var p : Tools.all(in, "in")) all.addAll(markers(Path.of(p)));
        var sha = MessageDigest.getInstance("SHA-256"); sha.update((byte) (validate ? 1 : 0));
        for (var m : all) { sha.update(m.path.getBytes("UTF-8")); sha.update((byte) 0); sha.update(m.bytes); }
        var digest = HexFormat.of().formatHex(sha.digest());
        out.accept("digest", digest); out.accept("markers", "" + all.size());
        if (digest.equals(Tools.opt(in, "digest", "")) && Files.isDirectory(to)) { out.accept("same", "true"); return; }

        // The plugin reads whole jars itself. Its method for one class is private, but reading only the markers saves opening every jar on each build.
        var found = Aggregator.Companion.from(NOPLogger.NOP_LOGGER, Opcodes.ASM9, List.of());
        Method visit = Aggregator.class.getDeclaredMethod("visitClass", InputStream.class); visit.setAccessible(true);
        for (var m : all) visit.invoke(found, new ByteArrayInputStream(m.bytes));
        Set<AggregatedRootIr> roots;
        try { roots = AggregatedRootIrValidator.rootsToProcess(!validate, found.getProcessedRoots(), found.getAggregatedRoots()); }
        catch (InvalidRootsException e) { throw new Tools.No("Hilt: " + e.getMessage()); }

        clear(to); out.accept("roots", "" + roots.size()); out.accept("same", "false");
        if (roots.isEmpty()) return;
        var dir = to.toFile(); var proxies = new HashMap<com.squareup.javapoet.ClassName, com.squareup.javapoet.ClassName>();
        for (var p : found.getAllAggregatedDepProxies()) proxies.put(p.getValue(), p.getFqName());
        var trees = new ComponentTreeDepsGenerator(proxies, dir);
        for (var t : ComponentTreeDepsIrCreator.Companion.components(true, roots, found.getDefineComponentDeps(), found.getAliasOfDeps(), found.getAggregatedDeps(), found.getUninstallModulesDeps(), found.getEarlyEntryPointDeps())) trees.generate(t);
        var proxy = new AggregatedElementProxyGenerator(dir); for (var p : found.getAllAggregatedDepProxies()) if (!found.getAggregatedDepProxies().contains(p)) proxy.generate(p);
        var done = new ProcessedRootSentinelGenerator(dir); var names = new LinkedHashSet<com.squareup.javapoet.ClassName>(); for (var r : roots) names.add(r.getRoot()); for (var n : names) done.generate(n);
    }

    private static List<Marker> markers(Path p) throws IOException {
        if (Files.isDirectory(p)) { var r = new ArrayList<Marker>(); for (var c : ClassFiles.list(p)) if (marker(c)) r.add(new Marker(c, Files.readAllBytes(p.resolve(c)))); return r; }
        if (!Files.isRegularFile(p)) throw new Tools.No("on the class path for Hilt, but not there: " + p);
        long time = Files.getLastModifiedTime(p).toMillis(), size = Files.size(p); var k = JARS.get(p);
        if (k == null || k.time != time || k.size != size) {
            var r = new ArrayList<Marker>(); try (var in = new ClassFiles(List.of(p))) { for (var c : in) if (marker(c.path())) r.add(new Marker(c.path(), c.bytes().get())); }
            JARS.put(p, k = new Kept(time, size, List.copyOf(r)));
        }
        return k.markers;
    }
    private static boolean marker(String path) {
        int s = path.lastIndexOf('/'); if (s < 0) return false;
        for (var a : AggregatedAnnotation.Companion.getAGGREGATED_PACKAGES()) if (path.startsWith(a, s - a.length()) && s >= a.length()) return true;
        return false;
    }
    private static void clear(Path dir) throws IOException {
        Files.createDirectories(dir);
        try (var all = Files.walk(dir)) { for (var f : (Iterable<Path>) all.sorted(Comparator.reverseOrder())::iterator) if (!f.equals(dir)) Files.delete(f); }
    }
}
