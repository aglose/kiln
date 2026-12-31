package tandoor;

import java.io.*;
import java.lang.reflect.Modifier;
import java.util.*;

/**
 * A sufficient condition for a processor to see only declarations from
 * dependencies. Follow class references, including helpers, lambdas, static
 * initializers and branches not taken this round. Stop at known APIs only.
 * This is a build optimization for trusted processors, not a JVM sandbox.
 */
final class KspReads {
    private final ClassLoader loader;
    private final Set<File> path, poet, room;
    private final Set<Class<?>> seen = new HashSet<>();
    private final Deque<Class<?>> pending = new ArrayDeque<>();
    private boolean local = true;

    private KspReads(ClassLoader loader, Worker.Msg in) {
        this.loader = loader;
        path = Set.copyOf(in.files("processor"));
        poet = Set.copyOf(in.files("kotlinpoet-jar"));
        room = Set.copyOf(in.files("room-jar"));
    }

    static void detect(ClassLoader loader, Worker.Msg in, List<?> providers, Worker.Msg out) {
        if (providers.isEmpty()) return;
        try {
            var reads = new KspReads(loader, in);
            for (var p : providers) {
                Class<?> type = p.getClass();
                // Room is already declaration-based. In a mixed invocation
                // require the real compiler artifact as well as its name.
                if (type.getName().equals("androidx.room.RoomKspProcessor$Provider")
                        && reads.room.contains(origin(type))) continue;
                reads.pending.add(type);
            }
            while (!reads.pending.isEmpty()) {
                Class<?> type = reads.pending.removeFirst();
                if (!reads.seen.add(type)) continue;
                if (reads.seen.size() > 128 || !reads.inspect(type)) return;
            }
            out.put("binary-declarations", "true");
            if (reads.local) out.put("local-declarations", "true");
        } catch (Exception | LinkageError unavailable) {
            // Optional dependencies, unsupported class files or absent
            // evidence must never turn a successful KSP run into a failure.
            return;
        }
    }

    private static File origin(Class<?> type) throws Exception {
        return new File(type.getProtectionDomain().getCodeSource().getLocation().toURI());
    }

    // Keep the allowed JDK surface small. In particular no file input,
    // process, resource, class loader or reflective invocation APIs.
    private static final Set<String> JDK = Set.of(
        "java.lang.Object", "java.lang.String", "java.lang.StringBuilder", "java.lang.CharSequence",
        "java.lang.Boolean", "java.lang.Integer", "java.lang.Float", "java.lang.Long", "java.lang.Double",
        "java.lang.Number", "java.lang.Iterable", "java.lang.Appendable", "java.lang.Enum",
        "java.lang.Throwable", "java.lang.Exception", "java.lang.IllegalArgumentException",
        "java.lang.IllegalStateException", "java.lang.annotation.Annotation", "java.lang.Class",
        "java.lang.Package", "java.lang.invoke.LambdaMetafactory", "java.lang.invoke.StringConcatFactory",
        "java.lang.invoke.MethodHandles", "java.lang.invoke.MethodHandles$Lookup",
        "java.util.ArrayList", "java.util.Arrays", "java.util.Collection", "java.util.Iterator",
        "java.util.LinkedHashMap", "java.util.LinkedHashSet", "java.util.List", "java.util.Map",
        "java.util.Map$Entry", "java.util.Set", "java.util.Locale", "java.util.NoSuchElementException",
        "java.util.UUID", "java.io.BufferedWriter", "java.io.OutputStreamWriter", "java.io.Writer",
        "java.io.Closeable", "java.io.OutputStream", "java.nio.charset.Charset"
    );

    private boolean reference(String name) throws Exception {
        Class<?> type = Class.forName(name.replace('/', '.'), false, loader);
        while (type.isArray()) type = type.getComponentType();
        if (type.isPrimitive()) return true;
        String n = type.getName();
        if (type.getClassLoader() == null) return JDK.contains(n);
        if (type.getClassLoader() != loader) {
            // Only the worker's own Kotlin and KSP runtimes qualify.
            return n.startsWith("com.google.devtools.ksp.symbol.")
                || n.startsWith("com.google.devtools.ksp.processing.")
                || n.equals("com.google.devtools.ksp.UtilsKt")
                || n.startsWith("kotlin.collections.") || n.startsWith("kotlin.sequences.")
                || n.startsWith("kotlin.ranges.") || n.startsWith("kotlin.text.")
                || n.startsWith("kotlin.jvm.functions.")
                || switch (n) {
                    case "kotlin.Lazy", "kotlin.LazyKt", "kotlin.Pair", "kotlin.TuplesKt", "kotlin.Unit",
                         "kotlin.jvm.internal.Intrinsics", "kotlin.jvm.internal.Lambda",
                         "kotlin.jvm.JvmSuppressWildcards", "kotlin.io.CloseableKt",
                         "kotlin.jvm.internal.Reflection", "kotlin.reflect.KClass" -> true;
                    default -> false;
                };
        }
        if (n.startsWith("com.squareup.kotlinpoet.") && poet.contains(origin(type))) return true;
        pending.add(type);
        return true;
    }

    // Some class literals and compiler-generated calls need Class or
    // KClass. Do not accept arbitrary calls through those types.
    private boolean member(String owner, String name) {
        if (owner.startsWith("com/google/devtools/ksp/")) {
            // Local declarations and visitors can expose changes that are
            // invisible in binaries. The default annotation query excludes
            // locals, but the explicit overload can request them.
            local &= switch (name) {
                case "getDeclarations" -> owner.equals("com/google/devtools/ksp/symbol/KSFile")
                    || owner.equals("com/google/devtools/ksp/symbol/KSClassDeclaration");
                case "getClassDeclarationByName", "getKSNameFromString", "getSymbolsWithAnnotation$default",
                     "getDeclarationsFromPackage", "getNewFiles", "getAllFiles", "getFileName",
                     "getConstructors", "getDeclaredFunctions", "getDeclaredProperties", "validate$default",
                     "getAnnotations", "getAnnotationType", "getArguments", "getAllProperties", "getAllFunctions",
                     "getClassKind", "getContainingFile", "getPackageName", "getQualifiedName", "getSimpleName",
                     "getSuperTypes", "getParameters", "getReturnType", "getType", "getDeclaration", "getValue",
                     "getHasDefault", "getName", "asString", "getShortName", "resolve", "getModifiers",
                     "getLocation", "toString", "getCodeGenerator", "getLogger", "getOptions", "finish", "onError" -> true;
                default -> owner.equals("com/google/devtools/ksp/processing/CodeGenerator")
                    || owner.equals("com/google/devtools/ksp/processing/Dependencies")
                    || owner.equals("com/google/devtools/ksp/processing/KSPLogger")
                    || owner.equals("com/google/devtools/ksp/symbol/ClassKind");
            };
        }
        return switch (owner) {
            // javac records these types in InnerClasses for lambdas and
            // string concatenation. Calls through either are out of scope.
            case "java/lang/invoke/MethodHandles", "java/lang/invoke/MethodHandles$Lookup" -> false;
            case "java/util/UUID" -> name.equals("nameUUIDFromBytes") || name.equals("toString");
            case "java/lang/Class" -> name.equals("getSimpleName") || name.equals("getPackage");
            case "java/lang/Package" -> name.equals("getName");
            case "kotlin/jvm/internal/Reflection" -> name.equals("getOrCreateKotlinClass");
            case "kotlin/reflect/KClass" -> name.equals("getSimpleName") || name.equals("getQualifiedName");
            default -> true;
        };
    }

    private boolean inspect(Class<?> type) throws Exception {
        if (type.getClassLoader() != loader || !path.contains(origin(type))) return false;
        for (var method : type.getDeclaredMethods()) if (Modifier.isNative(method.getModifiers())) return false;
        String resource = "/" + type.getName().replace('.', '/') + ".class";
        try (var in = new DataInputStream(new BufferedInputStream(type.getResourceAsStream(resource)))) {
            if (in.readInt() != 0xcafebabe) return false;
            in.skipNBytes(4);
            int count = in.readUnsignedShort();
            String[] utf = new String[count];
            int[] classes = new int[count], names = new int[count];
            List<int[]> members = new ArrayList<>();
            // JVM constant pool. Method handles (including lambda targets)
            // point at ordinary member references checked below.
            for (int i = 1; i < count; i++) {
                switch (in.readUnsignedByte()) {
                    case 1 -> utf[i] = in.readUTF();
                    case 3, 4, 18 -> in.skipNBytes(4);
                    case 5, 6 -> { in.skipNBytes(8); i++; }
                    case 7 -> classes[i] = in.readUnsignedShort();
                    case 8, 16 -> in.skipNBytes(2);
                    case 9, 10, 11 -> members.add(new int[]{in.readUnsignedShort(), in.readUnsignedShort()});
                    case 12 -> { names[i] = in.readUnsignedShort(); in.skipNBytes(2); }
                    case 15 -> in.skipNBytes(3);
                    default -> { return false; }
                }
            }
            for (int[] m : members) if (!member(utf[classes[m[0]]], utf[names[m[1]]])) return false;
            for (int index : classes) if (index != 0 && !reference(utf[index])) return false;
            return true;
        }
    }
}
