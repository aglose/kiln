import jdk.internal.org.objectweb.asm.*;
import java.lang.instrument.*;
import java.security.ProtectionDomain;
import java.nio.charset.StandardCharsets;
public class DexPhases {
  public static void premain(String args, Instrumentation inst) {
    inst.addTransformer(new ClassFileTransformer() {
      public byte[] transform(ClassLoader cl, String cls, Class<?> redef, ProtectionDomain pd, byte[] bytes) {
        if (cls == null || !cls.startsWith("com/android/tools/r8/") || !new String(bytes, StandardCharsets.ISO_8859_1).contains("printtimes.minvalue")) return null;
        ClassReader r = new ClassReader(bytes);
        ClassWriter w = new ClassWriter(r, ClassWriter.COMPUTE_MAXS);
        r.accept(new ClassVisitor(Opcodes.ASM8, w) {
          public MethodVisitor visitMethod(int flags, String name, String d, String sig, String[] exc) {
            var mv = super.visitMethod(flags, name, d, sig, exc);
            if ((flags & Opcodes.ACC_STATIC) != 0) return mv;
            return new MethodVisitor(Opcodes.ASM8, mv) {
              public void visitCode() {
                super.visitCode();
                if (d.startsWith("(Ljava/lang/String;)")) {
                  super.visitVarInsn(Opcodes.ALOAD, 1);
                  super.visitMethodInsn(Opcodes.INVOKESTATIC, "tandoor/Tools", "phase", "(Ljava/lang/String;)V", false);
                }
              }
              public void visitMethodInsn(int op, String owner, String method, String descriptor, boolean itf) {
                if (owner.equals("java/util/ArrayDeque") && method.equals("pop")) {
                  if (method.equals("pop")) super.visitInsn(Opcodes.ACONST_NULL);
                  else super.visitVarInsn(Opcodes.ALOAD, 1);
                  super.visitMethodInsn(Opcodes.INVOKESTATIC, "tandoor/Tools", "phase", "(Ljava/lang/String;)V", false);
                }
                super.visitMethodInsn(op, owner, method, descriptor, itf);
              }
            };
          }
        }, 0);
        return w.toByteArray();
      }
    });
  }
}
