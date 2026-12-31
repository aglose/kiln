import jdk.internal.org.objectweb.asm.*;
import java.lang.instrument.*;
import java.security.ProtectionDomain;
import java.nio.charset.StandardCharsets;
public class DexPhases {
  public static void premain(String args, Instrumentation inst) {
    inst.addTransformer(new ClassFileTransformer() {
      public byte[] transform(ClassLoader cl, String cls, Class<?> redef, ProtectionDomain pd, byte[] bytes) {
        if (cls == null || !cls.startsWith("com/android/tools/r8/")) return null;
        boolean modern=cls.equals("com/android/tools/r8/utils/timing/e");
        if (!modern && !new String(bytes, StandardCharsets.ISO_8859_1).contains("printtimes.minvalue")) return null;
        ClassReader r = new ClassReader(bytes);
        ClassWriter w = new ClassWriter(r, ClassWriter.COMPUTE_MAXS);
        r.accept(new ClassVisitor(Opcodes.ASM8, w) {
          public MethodVisitor visitMethod(int flags, String name, String d, String sig, String[] exc) {
            var mv = super.visitMethod(flags, name, d, sig, exc);
            if ((flags & Opcodes.ACC_STATIC) != 0) return mv;
            return new MethodVisitor(Opcodes.ASM8, mv) {
              public void visitCode() {
                super.visitCode();
                if (modern && name.equals("e") && d.startsWith("()")) {
                  closePhase();
                } else if (modern && (d.startsWith("(Ljava/lang/Object;Ljava/util/function/Function;)") || d.startsWith("(ILjava/util/function/IntFunction;)"))) {
                  super.visitLdcInsn("Nested");
                  super.visitMethodInsn(Opcodes.INVOKESTATIC, "tandoor/Tools", "phase", "(Ljava/lang/String;)V", false);
                } else if (d.startsWith("(Ljava/lang/String;)") || wrapped()) {
                  super.visitVarInsn(Opcodes.ALOAD, 1);
                  super.visitMethodInsn(Opcodes.INVOKESTATIC, "tandoor/Tools", "phase", "(Ljava/lang/String;)V", false);
                }
              }
              private boolean wrapped() {
                return modern && d.startsWith("(Ljava/lang/String;L") && (d.endsWith(")V") || d.endsWith(")Ljava/lang/Object;"));
              }
              private void closePhase() {
                super.visitInsn(Opcodes.ACONST_NULL);
                super.visitMethodInsn(Opcodes.INVOKESTATIC, "tandoor/Tools", "phase", "(Ljava/lang/String;)V", false);
              }
              public void visitInsn(int op) {
                if ((op == Opcodes.RETURN || op == Opcodes.ARETURN) && wrapped()) closePhase();
                super.visitInsn(op);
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
