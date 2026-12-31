package tandoor;

import java.nio.file.*;
import java.util.*;
import java.util.function.BiFunction;
import org.jetbrains.org.objectweb.asm.*;
import static org.jetbrains.org.objectweb.asm.Opcodes.*;

/** Counts how the classes of a header compilation differ from the real ones, by kind. */
public final class HeaderCheck implements BiFunction<Path, Path, String> {
    static final class Shape { String metadata = "", notes = ""; boolean kotlin, local; int access; final Set<String> visible = new TreeSet<>(), all = new TreeSet<>(); }
    static AnnotationVisitor text(StringBuilder b, Runnable end) {
        return new AnnotationVisitor(ASM9) {
            @Override public void visit(String n, Object v) { b.append(n).append('=').append(v instanceof int[] a ? Arrays.toString(a) : String.valueOf(v)).append(';'); }
            @Override public void visitEnum(String n, String d, String v) { b.append(n).append('=').append(d).append(v).append(';'); }
            @Override public AnnotationVisitor visitArray(String n) { b.append(n).append('['); return text(b, () -> b.append(']')); }
            @Override public AnnotationVisitor visitAnnotation(String n, String d) { b.append(n).append(d).append('{'); return text(b, () -> b.append('}')); }
            @Override public void visitEnd() { end.run(); }
        };
    }
    static Shape read(byte[] bytes) {
        var s = new Shape();
        new ClassReader(bytes).accept(new ClassVisitor(ASM9) {
            @Override public void visit(int v, int a, String n, String sig, String sup, String[] is) { s.access = a; s.all.add("class " + a + sig + sup + Arrays.toString(is)); }
            @Override public void visitOuterClass(String o, String n, String d) { s.local = true; }
            @Override public AnnotationVisitor visitAnnotation(String d, boolean v) {
                var b = new StringBuilder(d); boolean meta = d.equals("Lkotlin/Metadata;");
                return text(b, () -> { if (meta) { s.kotlin = true; s.metadata = b.toString(); } else s.notes += b; });
            }
            void member(int a, String name) { s.all.add(name); if ((a & (ACC_PRIVATE | ACC_SYNTHETIC)) == 0) s.visible.add(name); }
            @Override public FieldVisitor visitField(int a, String n, String d, String sig, Object v) { member(a, "f" + a + n + d + sig + v); return null; }
            @Override public MethodVisitor visitMethod(int a, String n, String d, String sig, String[] ex) {
                var b = new StringBuilder("m" + a + n + d + sig + Arrays.toString(ex));
                return new MethodVisitor(ASM9) {
                    @Override public AnnotationVisitor visitAnnotation(String e, boolean v) { b.append(e); return text(b, () -> { }); }
                    @Override public void visitEnd() { member(a, b.toString()); }
                };
            }
        }, ClassReader.SKIP_CODE | ClassReader.SKIP_DEBUG);
        return s;
    }
    static Map<String, byte[]> all(Path root) {
        var m = new TreeMap<String, byte[]>();
        try (var l = Files.walk(root)) { for (var f : l.filter(Files::isRegularFile).toList()) m.put(root.relativize(f).toString(), Files.readAllBytes(f)); } catch (java.io.IOException e) { throw new java.io.UncheckedIOException(e); }
        return m;
    }
    @Override public String apply(Path header, Path full) {
        var c = new TreeMap<String, Integer>(); var h = all(header); var f = all(full);
        for (var e : f.entrySet()) {
            var name = e.getKey(); var other = h.remove(name);
            if (!name.endsWith(".class")) { c.merge(other == null ? "file-missing" : Arrays.equals(other, e.getValue()) ? "file-same" : "file-differs", 1, Integer::sum); continue; }
            var s = read(e.getValue());
            if (other == null) { c.merge("missing-" + (s.local ? "local" : name.contains("WhenMappings") ? "when" : name.contains("ComposableSingletons") ? "singletons" : s.kotlin ? "KOTLIN" : "other"), 1, Integer::sum); continue; }
            var o = read(other); c.merge("both", 1, Integer::sum);
            if (!o.metadata.equals(s.metadata)) c.merge("metadata-differs" + (s.local ? "-local" : ""), 1, Integer::sum);
            if (!o.notes.equals(s.notes)) c.merge("annotations-differ" + (s.local ? "-local" : ""), 1, Integer::sum);
            if (!o.visible.equals(s.visible)) c.merge("visible-differ" + (s.local ? "-local" : ""), 1, Integer::sum);
            if (!o.all.equals(s.all)) c.merge("all-differ" + (s.local ? "-local" : ""), 1, Integer::sum);
        }
        if (!h.isEmpty()) c.put("only-in-header", h.size());
        return c.toString().replace(" ", "");
    }
}
