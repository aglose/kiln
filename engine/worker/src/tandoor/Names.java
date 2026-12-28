package tandoor;

import java.io.*;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import org.jetbrains.kotlin.buildtools.api.trackers.CompilerLookupTracker;
import tandoor.Worker.*;

/**
 * Every name the compiler looked up in a module, found or not. If none of the names that changed elsewhere is among them, the module need not be compiled again.
 * This is the test Kotlin's own incremental compiler makes; here it is made before the module is started at all.
 *
 * The file: per source file its path (2 bytes length, UTF-8), a count (4 bytes) and that many sorted hashes (8 bytes each), all big-endian.
 */
final class Names implements CompilerLookupTracker {
    final Map<String, Set<Long>> of = new ConcurrentHashMap<>();
    static final long[] UNKNOWN = {};
    static long hash(String scope, String name) {
        long h = 0xcbf29ce484222325L;
        for (int i = 0; i < scope.length(); i++) h = (h ^ scope.charAt(i)) * 0x100000001b3L;
        h = (h ^ 0xffff) * 0x100000001b3L;
        for (int i = 0; i < name.length(); i++) h = (h ^ name.charAt(i)) * 0x100000001b3L;
        return h ^ h >>> 32;
    }
    public void recordLookup(String file, String scope, ScopeKind kind, String name) { of.computeIfAbsent(file, k -> ConcurrentHashMap.newKeySet()).add(hash(scope, name)); }
    public void clear() { of.clear(); }

    // Some compilers emit no lookups for a file that only declares enum
    // entries or a literal String. Recognize only a closed grammar. Reject
    // imports, interpolation, type references, annotations and nested comments.
    static boolean literalOnly(String source) {
        if (source.length() > 65536 || source.indexOf('$') >= 0) return false;
        int end = source.indexOf('\n');
        if (end < 0 || !source.substring(0, end).trim().matches("package [a-zA-Z_][a-zA-Z_0-9.]*")) return false;
        String body = source.substring(end + 1).trim();
        if (body.startsWith("/**")) {
            int close = body.indexOf("*/", 3);
            if (close < 0 || body.substring(2, close).contains("/*")) return false;
            body = body.substring(close + 2).trim();
        }
        if (body.startsWith("internal ")) body = body.substring(9).trim();
        if (body.startsWith("enum class ") && body.endsWith("}")) {
            int brace = body.indexOf('{');
            if (brace < 11 || !body.substring(11, brace).trim().matches("[A-Za-z_][A-Za-z0-9_]*")) return false;
            String[] entries = body.substring(brace + 1, body.length() - 1).split(",", -1);
            for (int i = 0; i < entries.length; i++) {
                if (i > 0 && i == entries.length - 1 && entries[i].isBlank()) break;
                if (!entries[i].trim().matches("[A-Za-z_][A-Za-z0-9_]*")) return false;
            }
            return true;
        }
        int equal = body.indexOf('=');
        if (equal < 0 || !body.substring(0, equal).trim().matches("const val [A-Za-z_][A-Za-z0-9_]*")) return false;
        String value = body.substring(equal + 1).trim();
        int quotes = value.startsWith("\"\"\"") ? 3 : 1;
        String delimiter = "\"".repeat(quotes);
        return value.length() >= quotes * 2 && value.startsWith(delimiter) && value.endsWith(delimiter)
            && !value.substring(quotes, value.length() - quotes).contains("\"");
    }

    /** `merge`: only some files were compiled, so the others keep what is known about them. */
    void save(Path to, boolean merge, Set<String> sources) throws IOException {
        var all = new TreeMap<String, long[]>();
        if (merge) all.putAll(load(to));
        of.forEach((f, s) -> { var a = s.stream().mapToLong(x -> x).toArray(); Arrays.sort(a); all.put(f, a); });
        all.keySet().retainAll(sources);
        // Nothing reported for a file: it may hold only comments, but that is not certain. Its count is -1, and the module then runs at every change.
        for (var f : sources) if (f.endsWith(".kt")) all.putIfAbsent(f, UNKNOWN);
        // Revalidate even a previously empty entry on IC merge. Never turn
        // off the conservative fallback when the tracker was entirely silent.
        boolean tracked = all.values().stream().anyMatch(a -> a.length > 0);
        for (var e : all.entrySet()) if (e.getValue().length == 0) {
            e.setValue(UNKNOWN);
            if (tracked) {
                var path = Path.of(e.getKey());
                try {
                    if (Files.size(path) <= 65536 && literalOnly(Files.readString(path))) e.setValue(new long[0]);
                } catch (IOException ignored) {
                    // Source evidence unavailable. Keep UNKNOWN.
                }
            }
        }
        var tmp = to.resolveSibling(to.getFileName() + ".new"); Files.createDirectories(to.getParent());
        try (var o = new DataOutputStream(new BufferedOutputStream(Files.newOutputStream(tmp), 1 << 16))) {
            for (var e : all.entrySet()) { o.writeUTF(e.getKey()); o.writeInt(e.getValue() == UNKNOWN ? -1 : e.getValue().length); for (long x : e.getValue()) o.writeLong(x); }
        }
        Files.move(tmp, to, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
    }
    static Map<String, long[]> load(Path p) throws IOException {
        var r = new HashMap<String, long[]>(); var b = ByteBuffer.wrap(Files.readAllBytes(p));
        while (b.hasRemaining()) { var n = new byte[b.getShort() & 0xffff]; b.get(n); int c = b.getInt(); if (c < 0) { r.put(new String(n, "UTF-8"), UNKNOWN); continue; } var a = new long[c]; b.asLongBuffer().get(a); b.position(b.position() + 8 * a.length); r.put(new String(n, "UTF-8"), a); }
        return r;
    }

    /**
     * What changed between two states of the project's own classes, as Kotlin's incremental compiler sees it: also the members of subclasses of a changed class.
     * `before` and `after`: snapshot files of all modules. Answers `name` (hash) for the test above and `class` (binary name) for what a code generator can see.
     */
    static void changes(Msg in, Msg out, Log log) throws Exception {
        var l = Kotlin.anyChain(in).getClass().getClassLoader(); var api = API.computeIfAbsent(l, Diff::new);
        var before = api.load(in.files("before")); var after = api.load(in.files("after"));
        var set = api.compute.invoke(api.computer, after, before, api.reporter);
        var names = new TreeSet<Long>(); var classes = new TreeSet<String>();
        for (var c : (Set<?>) api.get(set, "getClasses")) { var o = api.get(c, "getParentClassId"); names.add(hash(fq(o != null ? api.get(o, "asSingleFqName") : api.get(c, "getPackageFqName")), api.get(c, "getShortClassName").toString())); classes.add(binary(api, c)); }
        for (var e : ((Map<?, ?>) api.get(set, "getClassMembers")).entrySet()) { var s = fq(api.get(e.getKey(), "asSingleFqName")); for (var m : (Set<?>) e.getValue()) names.add(hash(s, (String) m)); classes.add(binary(api, e.getKey())); }
        for (var e : ((Map<?, ?>) api.get(set, "getPackageMembers")).entrySet()) for (var m : (Set<?>) e.getValue()) names.add(hash(fq(e.getKey()), (String) m));
        for (var n : names) out.put("name", Long.toHexString(n)); for (var c : classes) out.put("class", c);
    }
    static String fq(Object o) { var s = o.toString(); return s.equals("<root>") ? "" : s; }
    static String binary(Diff api, Object id) throws Exception { return api.get(id, "asString").toString().replace('.', '$'); }

    static final Map<ClassLoader, Diff> API = new ConcurrentHashMap<>();
    /** The part of the compiler that compares snapshots; it is not in the Build Tools API, so it is reached by name and checked at the first use. */
    static final class Diff {
        final Object computer, reporter, cache; final Method compute, load, distinct; final Map<String, Method> methods = new ConcurrentHashMap<>();
        Diff(ClassLoader l) {
            try {
                var p = "org.jetbrains.kotlin.incremental.classpathDiff."; var c = l.loadClass(p + "ClasspathChangesComputer"); computer = c.getField("INSTANCE").get(null);
                compute = Arrays.stream(c.getMethods()).filter(m -> m.getName().equals("computeChangedAndImpactedSet")).findFirst().orElseThrow();
                var s = l.loadClass(p + "CachedClasspathSnapshotSerializer"); cache = s.getField("INSTANCE").get(null); load = Arrays.stream(s.getMethods()).filter(m -> m.getName().equals("load")).findFirst().orElseThrow();
                distinct = l.loadClass(p + "ClasspathSnapshotShrinkerKt").getMethod("removeDuplicateAndInaccessibleClasses", l.loadClass(p + "ClasspathSnapshot"));
                var none = l.loadClass("org.jetbrains.kotlin.build.report.DoNothingBuildReporter").getField("INSTANCE").get(null);
                reporter = load.getParameterTypes()[1].getConstructors()[0].newInstance(none);
            } catch (ReflectiveOperationException e) { throw new IllegalStateException("This version of Kotlin compares classes in another way than Tandoor knows: " + e, e); }
        }
        List<?> load(List<File> f) throws Exception { return (List<?>) distinct.invoke(null, load.invoke(cache, f, reporter)); }
        Object get(Object o, String m) throws Exception { return methods.computeIfAbsent(o.getClass().getName() + m, k -> { try { return o.getClass().getMethod(m); } catch (NoSuchMethodException e) { throw new IllegalStateException(e); } }).invoke(o); }
    }
}
