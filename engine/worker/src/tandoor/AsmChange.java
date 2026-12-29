package tandoor;

import com.android.build.api.instrumentation.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import tandoor.Tools.No;
import org.objectweb.asm.*;

/**
 * What the Android plugin does with the class visitors of other plugins, for those that Tandoor knows: Hilt gives classes marked AndroidEntryPoint
 * or HiltAndroidApp their generated superclass, Firebase Performance wraps network calls and AddTrace methods, Paparazzi changes one class for tests. The visitors are the plugins' own;
 * how classes are read and written follows AGP's AsmInstrumentationManager, so the result is the same to the byte.
 */
public final class AsmChange implements Tools.ShapedChange {
    private static final int API = Opcodes.ASM9;
    /** The marks in a class that Hilt changes. Looking for the bytes first saves reading every class. */
    private static final byte[][] HILT = { "Ldagger/hilt/android/AndroidEntryPoint;".getBytes(StandardCharsets.UTF_8), "Ldagger/hilt/android/HiltAndroidApp;".getBytes(StandardCharsets.UTF_8) };
    /** What another plugin does with a class. */
    public interface Visitor { boolean wants(String name); ClassVisitor on(int api, ClassVisitor to, ClassContext c); }
    private final Visitor hilt, perf, paparazzi;
    private final boolean together;
    private final Hierarchy classes;

    public AsmChange(Map<String, List<String>> in) { hilt = visitor(in, "hilt", "tandoor.HiltVisitor"); perf = visitor(in, "perf", "tandoor.PerfVisitor"); paparazzi = visitor(in, "paparazzi", "tandoor.PaparazziVisitor"); together = Tools.on(in, "together"); classes = new Hierarchy(in); }

    /** The class for a plugin that the project does not have is not there. */
    private static Visitor visitor(Map<String, List<String>> in, String key, String cls) {
        if (!Tools.on(in, key)) return null;
        try { return (Visitor) Class.forName(cls).getConstructor().newInstance(); } catch (ReflectiveOperationException e) { throw new No("Tandoor's part for " + key + " is missing: " + e); }
    }

    @Override public byte[] change(String path, byte[] b) {
        String name = path.substring(0, path.length() - 6);   // the path decides, as in AGP
        boolean h = hilt != null && (contains(b, HILT[0]) || contains(b, HILT[1])) && classes.entryPoint(name), p = perf != null && perf.wants(name);
        if (paparazzi != null && paparazzi.wants(name)) return safely(name, b, paparazzi, false, false, false);   // on its own: no other plugin wants this class
        if (!h && !p) return b;
        // In a library, Hilt's change belongs to its own build and Firebase's to the application's, one after the other. In the application both visit at once.
        if (h && p && !together) { b = safely(name, b, null, true, false, false); h = false; }
        return safely(name, b, null, h, p, perf != null && (p || together));
    }
    private byte[] safely(String name, byte[] b, Visitor other, boolean h, boolean p, boolean whole) {
        int version = (b[6] & 255) << 8 | b[7] & 255;
        try { return run(name, b, other, h, p, whole, version < Opcodes.V1_6); }
        catch (RuntimeException e) {
            // Java 6 classes may still use jumps into subroutines, for which no frames can be computed.
            if (version == Opcodes.V1_6 && "JSR/RET are not supported with computeFrames option".equals(e.getMessage())) return run(name, b, other, h, p, whole, true);
            throw new No("cannot change the class " + name.replace('/', '.') + ": " + e);
        }
    }

    @Override public String shape(byte[] b) { return Hierarchy.read(b).toString(); }

    private byte[] run(String name, byte[] b, Visitor other, boolean h, boolean p, boolean whole, boolean old) {
        var r = new ClassReader(b);
        var w = new ClassWriter(r, old ? ClassWriter.COMPUTE_MAXS : ClassWriter.COMPUTE_FRAMES) { @Override protected String getCommonSuperClass(String x, String y) { return classes.common(x, y); } };
        // Firebase asks for new frames in the whole class, Hilt only for the methods it visits. The first also needs every method visited, or its stack size stays as it was.
        ClassVisitor v = whole ? new ClassVisitor(API, w) {
            @Override public MethodVisitor visitMethod(int a, String n, String d, String s, String[] e) { return new MethodVisitor(api, super.visitMethod(a, n, d, s, e)) { }; }
        } : w;
        ClassContext c = classes.context(name);
        if (p) v = perf.on(API, v, c);
        if (h) v = hilt.on(API, v, c);
        if (other != null) v = other.on(API, v, c);
        r.accept(v, old || !whole ? ClassReader.EXPAND_FRAMES : ClassReader.SKIP_FRAMES);
        return w.toByteArray();
    }

    private static boolean contains(byte[] b, byte[] what) {
        outer: for (int i = 0, n = b.length - what.length; i <= n; i++) { if (b[i] != what[0]) continue; for (int j = what.length - 1; j > 0; j--) if (b[i + j] != what[j]) continue outer; return true; }
        return false;
    }
}
