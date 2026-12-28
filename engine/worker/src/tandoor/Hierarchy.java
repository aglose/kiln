package tandoor;

import com.android.build.api.instrumentation.*;
import java.io.*;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.zip.*;
import org.objectweb.asm.*;

/**
 * Superclasses, interfaces and annotations by class name, without loading a class. Looks in `in`, then `classpath`, then `boot`, in their order.
 * What it read from a jar is kept for later requests, because every library asks for the same few hundred classes.
 */
final class Hierarchy {
    record Info(String superName, List<String> interfaces, List<String> annotations) { }
    private static final Info NONE = new Info(null, List.of(), List.of());
    interface Source { Info find(String name) throws IOException; }

    private final List<Source> sources = new ArrayList<>();
    private final Map<String, Info> seen = new ConcurrentHashMap<>();

    Hierarchy(Map<String, List<String>> in) {
        var paths = new LinkedHashSet<String>(); for (var k : List.of("in", "classpath", "boot")) paths.addAll(Tools.all(in, k));
        for (var p : paths) { var s = source(Path.of(p)); if (s != null) sources.add(s); }
    }

    private record Kept(long time, long size, Source source) { }
    private static final Map<Path, Kept> JARS = new ConcurrentHashMap<>();
    private static Source source(Path p) {
        try {
            if (Files.isDirectory(p)) return n -> { var f = p.resolve(n + ".class"); return Files.isRegularFile(f) ? read(Files.readAllBytes(f)) : null; };
            if (!Files.isRegularFile(p)) return null;   // a module without classes has no folder; AGP leaves it out too
            long time = Files.getLastModifiedTime(p).toMillis(), size = Files.size(p);
            return JARS.compute(p, (k, old) -> {
                if (old != null && old.time == time && old.size == size) return old;
                try { return new Kept(time, size, p.toString().endsWith(".aar") ? aar(p) : jar(p)); } catch (IOException e) { throw new UncheckedIOException("cannot read " + p, e); }
            }).source;
        } catch (IOException e) { throw new UncheckedIOException("cannot read " + p, e); }
    }
    private static Source jar(Path p) throws IOException {
        var zip = new ZipFile(p.toFile()); var kept = new ConcurrentHashMap<String, Info>();
        return n -> {
            var i = kept.get(n); if (i != null) return i;
            var e = zip.getEntry(n + ".class"); if (e == null) return null;
            try (var s = zip.getInputStream(e)) { i = read(s.readAllBytes()); }
            kept.put(n, i); return i;
        };
    }
    private static Source aar(Path p) throws IOException {
        var all = new HashMap<String, Info>();
        try (var in = new ClassFiles(List.of(p))) { for (var c : in) all.putIfAbsent(c.path().substring(0, c.path().length() - 6), read(c.bytes().get())); }
        return all::get;
    }
    static Info read(byte[] b) {
        var r = new ClassReader(b); var notes = new ArrayList<String>(2);
        r.accept(new ClassVisitor(Opcodes.ASM9) {
            @Override public AnnotationVisitor visitAnnotation(String d, boolean v) { if (!d.equals("Lkotlin/Metadata;")) notes.add(d.substring(1, d.length() - 1).replace('/', '.')); return null; }
        }, ClassReader.SKIP_CODE | ClassReader.SKIP_FRAMES | ClassReader.SKIP_DEBUG);
        return new Info(r.getSuperName(), List.of(r.getInterfaces()), List.copyOf(notes));
    }

    Info info(String name) {
        var i = seen.get(name);
        if (i == null) {
            try { for (var s : sources) if ((i = s.find(name)) != null) break; } catch (IOException e) { throw new UncheckedIOException(e); }
            seen.put(name, i == null ? i = NONE : i);
        }
        return i;
    }
    boolean entryPoint(String name) { var a = info(name).annotations; return a.contains("dagger.hilt.android.AndroidEntryPoint") || a.contains("dagger.hilt.android.HiltAndroidApp"); }
    /** Nearest first. */
    private List<String> supers(String name) { var l = new ArrayList<String>(); for (var s = info(name).superName; s != null; s = info(s).superName) l.add(s); return l; }
    private TreeSet<String> interfaces(String name) { var s = new TreeSet<String>(); for (var n = name; n != null; n = info(n).superName) add(n, s); return s; }
    private void add(String name, Set<String> to) { for (var i : info(name).interfaces) if (to.add(i)) for (var n = i; n != null; n = info(n).superName) add(n, to); }

    /** The class two types share, as AGP's FixFramesClassWriter finds it: also for interfaces, and Object when a class is not on the class path. */
    String common(String a, String b) {
        final String object = "java/lang/Object";
        if (a.startsWith("[") || b.startsWith("[")) {
            int da = depth(a), db = depth(b); if (da != db) return object;
            String ca = a.substring(da + 1, a.length() - 1), cb = b.substring(db + 1, b.length() - 1);
            return is(cb, ca) ? a : is(ca, cb) ? b : object;
        }
        if (is(b, a)) return a;
        if (is(a, b)) return b;
        for (var s : supers(a)) if (is(b, s)) return s;
        return object;
    }
    private static int depth(String s) { int i = 0; while (i < s.length() && s.charAt(i) == '[') i++; return i; }
    private boolean is(String type, String of) { return type.equals(of) || interfaces(type).contains(of) || supers(type).contains(of); }

    ClassContext context(String name) {
        return new ClassContext() {
            public ClassData getCurrentClassData() { return data(name); }
            public ClassData loadClassData(String n) { var i = n.replace('.', '/'); return info(i).superName == null && !i.equals("java/lang/Object") ? null : data(i); }
        };
    }
    private ClassData data(String name) {
        return new ClassData() {
            public String getClassName() { return name.replace('/', '.'); }
            public List<String> getClassAnnotations() { return info(name).annotations; }
            public List<String> getInterfaces() { return interfaces(name).stream().map(s -> s.replace('/', '.')).toList(); }
            public List<String> getSuperClasses() { return supers(name).stream().map(s -> s.replace('/', '.')).toList(); }
        };
    }
}
