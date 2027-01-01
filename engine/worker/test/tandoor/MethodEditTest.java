package tandoor;

import java.util.Collections;
import java.util.function.Consumer;
import org.jetbrains.org.objectweb.asm.*;
import org.jetbrains.org.objectweb.asm.tree.*;
import static org.jetbrains.org.objectweb.asm.Opcodes.*;

// Compile alongside Abi.java with the locked Kotlin compiler and stdlib.
public final class MethodEditTest {
    static class Example {
        int value() { return 1; }
        private int other() { return 2; }
    }

    static void edit(ClassNode owner, String name) {
        var m = owner.methods.stream().filter(a -> a.name.equals(name)).findFirst().orElseThrow();
        m.instructions.insert(new InsnNode(NOP));
    }

    static byte[] rewrite(byte[] original, Consumer<ClassNode> edit) {
        var owner = new ClassNode();
        new ClassReader(original).accept(owner, 0);
        edit.accept(owner);
        var out = new ClassWriter(0);
        out.newConst("unrelated pool entry");
        owner.accept(out);
        return out.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        byte[] before = Example.class.getResourceAsStream("MethodEditTest$Example.class").readAllBytes();
        var check = new Abi();
        if (!check.test(before, rewrite(before, c -> edit(c, "value")))) throw new AssertionError();
        if (check.test(before, rewrite(before, c -> {}))) throw new AssertionError();
        if (check.test(before, rewrite(before, c -> edit(c, "<init>")))) throw new AssertionError();
        if (check.test(before, rewrite(before, c -> {
            edit(c, "value");
            edit(c, "other");
        }))) throw new AssertionError();
        if (check.test(before, rewrite(before, c -> {
            edit(c, "value");
            Collections.swap(c.methods, 1, 2);
        }))) throw new AssertionError();
    }
}
