package tandoor;

import java.util.function.UnaryOperator;
import org.jetbrains.kotlin.inline.InlineUtilKt;
import org.jetbrains.kotlin.load.kotlin.FileBasedKotlinClass;
import org.jetbrains.kotlin.load.kotlin.header.KotlinClassHeader;
import org.jetbrains.kotlin.metadata.deserialization.MetadataVersion;
import org.jetbrains.org.objectweb.asm.*;
import static org.jetbrains.org.objectweb.asm.Opcodes.*;

/** Loaded next to the locked Kotlin compiler. Never used for runtime artifacts. */
public final class Abi implements UnaryOperator<byte[]> {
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
