package tandoor;

import java.util.Arrays;
import java.util.function.BiPredicate;
import java.util.function.UnaryOperator;
import org.jetbrains.kotlin.inline.InlineUtilKt;
import org.jetbrains.kotlin.load.kotlin.FileBasedKotlinClass;
import org.jetbrains.kotlin.load.kotlin.header.KotlinClassHeader;
import org.jetbrains.kotlin.metadata.deserialization.MetadataVersion;
import org.jetbrains.org.objectweb.asm.*;
import org.jetbrains.org.objectweb.asm.tree.ClassNode;
import org.jetbrains.org.objectweb.asm.tree.MethodNode;
import static org.jetbrains.org.objectweb.asm.Opcodes.*;

/** Loaded next to the locked Kotlin compiler. Never used for runtime artifacts. */
public final class Abi implements UnaryOperator<byte[]>, BiPredicate<byte[], byte[]> {
    // Compare every declaration in order, including private and generated
    // methods. A fresh pool for each body keeps a change in one method's
    // constants from renumbering the operands in an unrelated method.
    @Override public boolean test(byte[] old, byte[] next) {
        var a = new ClassReader(old);
        var b = new ClassReader(next);
        var left = new ClassWriter(0);
        var right = new ClassWriter(0);
        a.accept(left, ClassReader.SKIP_CODE);
        b.accept(right, ClassReader.SKIP_CODE);
        if (!Arrays.equals(left.toByteArray(), right.toByteArray())) return false;
        var before = new ClassNode();
        var after = new ClassNode();
        a.accept(before, 0);
        b.accept(after, 0);
        boolean changed = false;
        for (int i = 0; i < before.methods.size(); i++) {
            var m = before.methods.get(i);
            if (Arrays.equals(body(before, m), body(after, after.methods.get(i)))) continue;
            if (changed || m.name.startsWith("<") || (m.access & (ACC_SYNTHETIC | ACC_BRIDGE)) != 0)
                return false;
            changed = true;
        }
        return changed;
    }

    private static byte[] body(ClassNode owner, MethodNode method) {
        var writer = new ClassWriter(0);
        writer.visit(owner.version, owner.access, owner.name, null, owner.superName, null);
        method.accept(writer);
        return writer.toByteArray();
    }

    @Override public byte[] apply(byte[] bytes) {
        // Keep complete inline owners (including default arguments and SMAP),
        // nested helpers, local classes, multifile facades and unfamiliar output.
        KotlinClassHeader header = FileBasedKotlinClass.create(bytes, MetadataVersion.INSTANCE,
            (id, version, h, inner) -> id.isNestedClass() || id.isLocal() ? null : h);
        if (header == null || header.getData() == null ||
                (header.getKind() != KotlinClassHeader.Kind.CLASS && header.getKind() != KotlinClassHeader.Kind.FILE_FACADE) ||
                !InlineUtilKt.inlineFunctionsAndAccessors(header, false).isEmpty()) return bytes;

        // A fresh pool drops constants referenced solely by Code. Keep every
        // declaration and annotation, even private ones mentioned in metadata.
        var writer = new ClassWriter(ClassWriter.COMPUTE_MAXS);
        new ClassReader(bytes).accept(new ClassVisitor(ASM9, writer) {
            @Override public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] exceptions) {
                var method = super.visitMethod(access, name, desc, sig, exceptions);
                if ((access & (ACC_ABSTRACT | ACC_NATIVE)) != 0) return method;
                return new MethodVisitor(ASM9, method) {
                    @Override public void visitEnd() {
                        visitCode();
                        visitInsn(ACONST_NULL);
                        visitInsn(ATHROW);
                        visitMaxs(0, 0);
                        super.visitEnd();
                    }
                };
            }
        }, ClassReader.SKIP_CODE);
        return writer.toByteArray();
    }
}
