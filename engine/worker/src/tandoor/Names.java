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
    // Kotlin records the import under its declared name, but probes
    // implicit receivers at the call site under its local spelling.
    private record Change(String pkg, String from, String to, String oldLocal, String newLocal) {
        private static String path(String ref) {
            int i = ref.indexOf(" as ");
            return i < 0 ? ref : ref.substring(0, i);
        }
        private static String local(String ref) {
            int i = ref.indexOf(" as ");
            return ref.substring(i < 0 ? ref.lastIndexOf('.') + 1 : i + 4);
        }
        Change(String pkg, String from, String to) {
            this(pkg, path(from), path(to), local(from), local(to));
        }
        String target() { return to.substring(to.lastIndexOf('.') + 1); }
        boolean alias() { return from.equals(to) && !oldLocal.equals(newLocal); }
    }
    private static final class Edits {
        final List<Change> changes = new ArrayList<>();
        final Map<String, Set<String>> scopes = new HashMap<>();
        final Set<String> receivers = ConcurrentHashMap.newKeySet();
        Set<String> oldStars = Set.of(), newStars = Set.of();
        Set<String> probes;
        private static Set<String> stars(String key) {
            return key.equals("*") ? Set.of() : Set.of(key.substring(1).split("[|]"));
        }
        void add(Change change) {
            if (change.from().startsWith("*")) {
                oldStars = stars(change.from());
                newStars = stars(change.to());
                probes = ConcurrentHashMap.newKeySet();
                return;
            }
            changes.add(change);
            scopes.computeIfAbsent(change.target(), k -> ConcurrentHashMap.newKeySet());
            if (change.alias()) scopes.computeIfAbsent(change.newLocal(), k -> ConcurrentHashMap.newKeySet());
        }
    }
    private final Map<String, Edits> edits = new HashMap<>();
    private Set<String> modified = Set.of();
    private final boolean verify;
    private final boolean isolatedCall;
    private List<String> witnesses = List.of();

    Names() { verify = isolatedCall = false; }
    Names(Msg in) {
        probe = in.on("mixed-probe");
        verify = in.on("verify-metro");
        isolatedCall = !in.all("ledger-source").isEmpty();
        if (verify) modified = Set.copyOf(in.all("modified"));
        witnesses = in.all("witness");
        var files = in.all("rename-file");
        for (int i = 0; i < files.size(); i++) {
            edits.computeIfAbsent(files.get(i), k -> new Edits()).add(new Change(
                in.all("rename-package").get(i), in.all("rename-from").get(i), in.all("rename-to").get(i)));
        }
    }

    private boolean probe;
    private final Map<String, Set<String>> global = new ConcurrentHashMap<>();
    public void recordLookup(String file, String scope, ScopeKind kind, String name) {
        if (probe && file.contains("/androidMain/") && StackWalker.getInstance().walk(frames -> frames.anyMatch(f ->
             f.getClassName().equals("org.jetbrains.kotlin.fir.backend.Fir2IrPluginContext") &&
             f.getMethodName().equals("recordLookupsWithoutSpecificFile"))))
            global.computeIfAbsent(file,k -> ConcurrentHashMap.newKeySet()).add(scope+"."+name);
        of.computeIfAbsent(file, k -> ConcurrentHashMap.newKeySet()).add(hash(scope, name));
        if (!edits.isEmpty()) {
            var edit = edits.get(file);
            if (edit != null) {
                edit.receivers.add(scope);
                if (edit.probes != null && !edit.newStars.contains(scope)) edit.probes.add(name);
                var seen = edit.scopes.get(name);
                if (seen != null) seen.add(scope);
            }
        }
    }
    public void clear() {
        of.clear(); global.clear();
        for (var edit : edits.values()) {
            edit.scopes.values().forEach(Set::clear);
            edit.receivers.clear();
            if (edit.probes != null) edit.probes.clear();
        }
    }

    // Known graph lookups can disappear even in a one-file compilation.
    private static final Set<Long> GRAPH = Set.of(
        hash("dev.zacsweers.metro.internal", "Factory"),
        hash("dev.zacsweers.metro.internal", "ComptimeOnly"),
        hash("dev.zacsweers.metro.internal", "MetroImplMarker"),
        hash("dev.zacsweers.metro", "MembersInjector"),
        hash("dev.zacsweers.metro", "Provider"),
        hash("dev.zacsweers.metro", "SuspendProvider"),
        hash("kotlin.jvm", "JvmStatic"), hash("kotlin.js", "JsStatic"),
        hash("kotlin.native", "HiddenFromObjC"),
        hash("kotlin", "Deprecated"), hash("kotlin", "DeprecationLevel")
    );

    private static boolean plugin(String scope) {
        return scope.startsWith("dev.zacsweers.metro") || scope.startsWith("androidx.compose.runtime") || scope.startsWith("javax.inject");
    }

    // Compare against the original row throughout. A swap, fan-out or
    // repeated use must not depend on the order of the substitutions.
    private boolean explain(Change change, Edits edit, long[] old, Set<Long> allowed) {
        var scopes = edit.scopes.get(change.target());
        if (scopes.isEmpty() || scopes.stream().anyMatch(Names::plugin)) return false;
        String from = change.from(), to = change.to();
        int a = from.lastIndexOf('.'), b = to.lastIndexOf('.');
        if (isolatedCall && (a >= 0 || b >= 0 || edit.probes != null)) return false;
        if (change.alias() && a >= 0) {
            String owner = from.substring(0, a);
            long declaration = hash(owner, change.target());
            if (!scopes.contains(owner) || Arrays.binarySearch(old, declaration) < 0) return false;
            for (String scope : edit.scopes.get(change.newLocal())) {
                if (scope.equals(owner) && change.newLocal().equals(change.target())) continue;
                long source = hash(scope, change.oldLocal()), target = hash(scope, change.newLocal());
                if (plugin(scope) || GRAPH.contains(source) || GRAPH.contains(target)
                        || Arrays.binarySearch(old, source) < 0) return false;
                allowed.add(source);
                allowed.add(target);
            }
            return true;
        }
        if (a >= 0 || b >= 0) {
            Set<String> before = a >= 0 ? Set.of(from.substring(0, a)) : edit.oldStars;
            Set<String> after = b >= 0 ? Set.of(to.substring(0, b)) : edit.newStars;
            if (a < 0) {
                before = new HashSet<>(before);
                before.add(change.pkg());
            }
            if (b < 0) {
                after = new HashSet<>(after);
                after.add(change.pkg());
            }
            if (before.stream().anyMatch(Names::plugin) || !scopes.containsAll(after)) return false;
            if (!scopes.equals(after)) {
                // Replacing an explicit extension import with its package's
                // star keeps probes on implicit receivers. Require the same
                // spelling and prior reads. Never authorize a receiver delta.
                if (a < 0 || b >= 0 || !change.oldLocal().equals(to) || !from.endsWith("." + to)
                        || !edit.oldStars.isEmpty() || !edit.newStars.equals(before)) return false;
                for (String scope : scopes) if (!after.contains(scope)) {
                    long probe = hash(scope, to);
                    if (GRAPH.contains(probe) || Arrays.binarySearch(old, probe) < 0) return false;
                }
            }
            for (String scope : before) {
                long source = hash(scope, from.substring(a + 1));
                if (GRAPH.contains(source) || Arrays.binarySearch(old, source) < 0) return false;
                allowed.add(source);
            }
            for (String scope : after) {
                long target = hash(scope, change.target());
                if (GRAPH.contains(target)) return false;
                allowed.add(target);
            }
            return true;
        }
        // Moving between String members and Kotlin text extensions can
        // change package probes as well as the CharSequence receiver read.
        boolean string = scopes.contains("kotlin.String")
            && Arrays.binarySearch(old, hash("kotlin.String", from)) >= 0;
        if (isolatedCall && !string) return false;
        // For a simultaneous rename and star change the old spelling
        // may no longer occur in any lookup. Verify the non-star scopes
        // normally and account for the retired probes independently.
        if (edit.probes != null) {
            if (edit.newStars.containsAll(scopes)) return false;
            for (String scope : edit.oldStars) {
                if (!edit.newStars.contains(scope)) allowed.add(hash(scope, from));
            }
        }
        for (String scope : scopes) {
            if (edit.newStars.contains(scope) && !edit.oldStars.contains(scope)) continue;
            long source = hash(scope, from), target = hash(scope, to);
            if (GRAPH.contains(source) || GRAPH.contains(target)) return false;
            // Another receiver may already call the new method. That
            // unchanged read is not evidence for a rename on that receiver.
            if (string && Arrays.binarySearch(old, source) < 0 && Arrays.binarySearch(old, target) >= 0) continue;
            if (Arrays.binarySearch(old, source) < 0 &&
                    !(string && (scope.equals("kotlin.text") || scope.equals(change.pkg())
                        || scope.startsWith(change.pkg() + ".")))) return false;
            allowed.add(source);
            allowed.add(target);
        }
        if (string) {
            // An extension probes implicit receivers that a String member
            // bypasses. Only consider scopes also observed in this file.
            for (String scope : edit.receivers) {
                if (scope.startsWith(change.pkg() + ".") && !plugin(scope)) allowed.add(hash(scope, from));
            }
            allowed.add(hash("kotlin.text", from));
            allowed.add(hash(change.pkg(), from));
            allowed.add(hash("kotlin", "CharSequence"));
        }
        return true;
    }

    // Prove the complete batch before changing or publishing any row.
    // A neutral body may only lose universal reads. With changed names,
    // require evidence that the compiler omitted the read independently
    // of the edit. A common ordinary reference can still be retired.
    private boolean verifyMetro(Map<String, long[]> previous, Set<String> sources, Map<String, long[]> updates) {
        if (of.isEmpty() || !of.keySet().containsAll(edits.keySet()) || !sources.containsAll(previous.keySet())) return false;
        for (String path : sources) if (path.endsWith(".kt") && !previous.containsKey(path)) return false;
        for (long[] row : previous.values()) if (row == UNKNOWN) return false;
        var missing = new HashSet<Long>();
        var omittedElsewhere = new HashSet<Long>();
        var restore = new HashMap<String, Set<Long>>();
        for (var entry : of.entrySet()) {
            String path = entry.getKey();
            var old = previous.get(path);
            var fresh = entry.getValue();
            if (old == null || fresh.isEmpty()) return false;
            var edit = edits.get(path);
            var allowed = new HashSet<Long>();
            if (edit != null) {
                // A star import probes unrelated names too. Only permit
                // the changed package's probes for observed spellings.
                // Keep actual compiler rows, including failed lookups.
                if (edit.probes != null) {
                    var changed = new HashSet<>(edit.oldStars);
                    for (String scope : edit.newStars) if (!changed.add(scope)) changed.remove(scope);
                    for (String scope : changed) {
                        if (plugin(scope)) return false;
                        for (String name : edit.probes) allowed.add(hash(scope, name));
                    }
                }
                for (var change : edit.changes) {
                    if (!explain(change, edit, old, allowed)) return false;
                }
            }
            for (long h : fresh) {
                if (Arrays.binarySearch(old, h) < 0 && !allowed.contains(h)) return false;
            }
            for (long h : old) {
                if (fresh.contains(h) || allowed.contains(h)) continue;
                missing.add(h);
                if (!edits.isEmpty() && edit == null && !modified.contains(path)) omittedElsewhere.add(h);
                if (edit != null) restore.computeIfAbsent(path, k -> new HashSet<>()).add(h);
            }
        }
        if (!missing.isEmpty() && previous.size() == of.size()) return false;
        if (!edits.isEmpty()) {
            for (long h : missing) if (!GRAPH.contains(h) && !omittedElsewhere.contains(h)) return false;
        }
        for (long[] row : previous.values()) {
            for (long h : missing) if (Arrays.binarySearch(row, h) < 0) return false;
        }
        for (String path : edits.keySet()) {
            var row = of.get(path);
            row.addAll(restore.getOrDefault(path, Set.of()));
            // Renaming an alias often changes no hashes at all.
            long[] old = previous.get(path);
            if (old.length == row.size() && Arrays.stream(old).allMatch(row::contains)) continue;
            var values = row.stream().mapToLong(x -> x).toArray();
            Arrays.sort(values);
            updates.put(path, values);
        }
        return true;
    }

    // The edit may change what ordinary code looks up. Names that all files of the
    // last whole compile share include what plugins read without a location. A
    // partial compile misses some of them, so the compiled files keep them all.
    // An unchanged file reads what it did before. Anything new in its row comes
    // from a plugin and concerns every file, so the whole module is needed.
    private boolean verifyOutside(Map<String, long[]> previous, Set<String> sources, Map<String, long[]> updates) {
        if (!sources.containsAll(previous.keySet()) || !of.keySet().containsAll(modified)) return false;
        for (String path : sources) if (path.endsWith(".kt") && !previous.containsKey(path)) return false;
        Set<Long> every = null;
        for (long[] row : previous.values()) {
            if (row == UNKNOWN) return false;
            if (row.length == 0) continue;
            if (every == null) every = Arrays.stream(row).boxed().collect(java.util.stream.Collectors.toSet());
            else every.removeIf(h -> Arrays.binarySearch(row, h) < 0);
        }
        if (every == null || every.isEmpty()) return false;
        // Common ordinary references can disappear too. Only an independent
        // omission in an unchanged file is evidence for a missing plugin read.
        var omitted = new HashSet<Long>();
        for (String path : witnesses) {
            var fresh = of.get(path);
            var old = previous.get(path);
            if (fresh == null || old == null) return false;
            for (long h : fresh) if (Arrays.binarySearch(old, h) < 0) return false;
            for (long h : old) if (!fresh.contains(h)) {
                if (!every.contains(h)) return false;
                omitted.add(h);
            }
        }
        for (var entry : of.entrySet()) {
            var row = new HashSet<>(entry.getValue());
            if (!previous.containsKey(entry.getKey()) || row.isEmpty()) return false;
            for (long h : every) if (!row.contains(h)) {
                if (of.size() == previous.size() || !(omitted.contains(h) || GRAPH.contains(h))) return false;
                row.add(h);
            }
            var values = row.stream().mapToLong(x -> x).sorted().toArray();
            if (!Arrays.equals(values, previous.get(entry.getKey()))) updates.put(entry.getKey(), values);
        }
        return true;
    }

    // Some compilers emit no lookups for a file that only declares enum
    // entries or literal strings. Recognize only a closed grammar. Reject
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
        if (body.startsWith("object ") && body.endsWith("}")) {
            // A singleton of string constants has no external reads. Require
            // one declaration per line. A comment cannot hide a line break.
            String[] lines = body.split("\n");
            if (!lines[0].trim().matches("object [A-Za-z_][A-Za-z0-9_]*[ \\t]*\\{")
                    || !lines[lines.length - 1].trim().equals("}")) return false;
            boolean found = false;
            for (int i = 1; i < lines.length - 1; i++) {
                String line = lines[i].trim();
                if (line.isEmpty() || line.matches("//[ -~\\t]*")) continue;
                if (!line.matches("const val [A-Za-z_][A-Za-z0-9_]*[ \\t]*=[ \\t]*\"[^\"\\\\\\r\\n]*\"")) return false;
                found = true;
            }
            return found;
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
    boolean save(Path to, boolean merge, Set<String> sources) throws IOException {
        if (probe) {
            var lines = new ArrayList<String>();
            global.forEach((f,reads) -> lines.add(f+"\t"+String.join(" ",new TreeSet<>(reads))));
            Files.write(to.resolveSibling("globals"),lines);
            Files.write(to.resolveSibling("tracked"),of.keySet());
        }
        var all = new TreeMap<String, long[]>();
        if (merge) all.putAll(load(to));
        if (verify) {
            var updates = new HashMap<String, long[]>();
            if (!merge || !(witnesses.isEmpty() ? verifyMetro(all, sources, updates) : verifyOutside(all, sources, updates))) return false;
            // Keep the original bytes and mtime on lookup-neutral edits.
            if (updates.isEmpty()) return true;
            all.putAll(updates);
            write(to, all);
            return true;
        }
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
        write(to, all);
        return false;
    }

    private static void write(Path to, Map<String, long[]> all) throws IOException {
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
