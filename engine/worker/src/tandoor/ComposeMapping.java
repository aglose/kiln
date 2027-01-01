package tandoor;

import java.io.*;
import java.lang.reflect.*;
import java.nio.file.*;
import java.security.*;
import java.util.*;
import java.util.function.BiConsumer;
import java.util.zip.ZipFile;

import static java.nio.charset.StandardCharsets.UTF_8;

/** Add Compose stack traces to the final R8 + L8 mapping. The original is an input to other steps. */
public final class ComposeMapping implements Tools.Run {
    @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        var source = Path.of(Tools.one(in, "mapping"));
        var target = Path.of(Tools.one(in, "out"));
        if (Files.exists(target) && Files.isSameFile(source, target)) throw new Tools.No("Compose mapping needs a separate output file");

        // Kotlin 2.3.0-2.3.10 exposed append(byte[]) and ErrorReporter.reportError(Throwable);
        // Kotlin 2.3.20+ switched to append(String, byte[]) and split ErrorReporter callbacks.
        var loader = ComposeMapping.class.getClassLoader();
        var mappingClass = loader.loadClass("androidx.compose.compiler.mapping.ComposeMapping");
        var reporterClass = loader.loadClass("androidx.compose.compiler.mapping.ErrorReporter");
        var reporter = Proxy.newProxyInstance(loader, new Class<?>[] { reporterClass }, (proxy, method, args) -> {
            switch (method.getName()) {
                case "reportAnalysisError", "reportError" -> log.accept("w", "Compose stack trace analysis: " + args[0]);
                case "reportClassReadError" -> log.accept("i", "Failed to read class " + args[0] + ": " + args[1]);
                case "toString" -> { return "TandoorComposeErrorReporter"; }
                case "hashCode" -> { return System.identityHashCode(proxy); }
                case "equals" -> { return proxy == args[0]; }
            }
            return null;
        });
        Object mapping;
        Method appendNamed = null;
        Method appendBytes = null;
        Method writeProguardMapping;
        try {
            mapping = mappingClass.getConstructor(reporterClass).newInstance(reporter);
            try {
                appendNamed = mappingClass.getMethod("append", String.class, byte[].class);
            } catch (NoSuchMethodException ignored) {
                appendBytes = mappingClass.getMethod("append", byte[].class);
            }
            writeProguardMapping = mappingClass.getMethod("writeProguardMapping", Appendable.class);
        } catch (ReflectiveOperationException e) {
            throw new Tools.No("Unsupported compose-group-mapping API: " + e.getMessage());
        }

        // ProduceMappingFileTask uses all runtime classes. Preserve the order
        // of the inputs and JAR entries, and stabilize loose class traversal.
        for (var input : Tools.all(in, "in")) {
            var path = Path.of(input);
            if (Files.isDirectory(path)) {
                try (var files = Files.walk(path)) {
                    for (var file : files.filter(f -> f.toString().endsWith(".class") && Files.isRegularFile(f)).sorted().toList()) {
                        append(mapping, appendNamed, appendBytes, file.getFileName().toString(), Files.readAllBytes(file));
                    }
                }
            } else {
                try (var zip = new ZipFile(input)) {
                    for (var entries = zip.entries(); entries.hasMoreElements();) {
                        var entry = entries.nextElement();
                        if (entry.getName().endsWith(".class")) try (var bytes = zip.getInputStream(entry)) {
                            append(mapping, appendNamed, appendBytes, entry.getName(), bytes.readAllBytes());
                        }
                    }
                }
            }
        }
        var compose = new StringBuilder();
        invoke(writeProguardMapping, mapping, compose);
        merge(source, target, compose);
    }

    private static void append(Object mapping, Method named, Method bytesOnly, String name, byte[] bytes) throws Exception {
        if (named != null) invoke(named, mapping, name, bytes);
        else invoke(bytesOnly, mapping, bytes);
    }

    private static void invoke(Method method, Object target, Object... args) throws Exception {
        try {
            method.invoke(target, args);
        } catch (InvocationTargetException e) {
            var cause = e.getCause();
            if (cause instanceof Exception x) throw x;
            if (cause instanceof Error x) throw x;
            throw e;
        }
    }

    private static final String HASH = "# pg_map_hash: SHA-256 ";

    // Preserve pg_map_id. Reserve fixed-width hash fields so we can normalize
    // and hash even a large R8 map in one pass, then fill in the header.
    static void merge(Path source, Path target, CharSequence compose) throws Exception {
        var digest = MessageDigest.getInstance("SHA-256");
        var offsets = new ArrayList<Long>();
        Files.createDirectories(target.toAbsolutePath().getParent());
        try (var reader = Files.newBufferedReader(source);
             var file = new FileOutputStream(target.toFile())) {
            var channel = file.getChannel();
            var line = reader.readLine();
            while (line != null && line.startsWith("#")) {
                if (line.startsWith(HASH)) {
                    file.write(HASH.getBytes(UTF_8));
                    offsets.add(channel.position());
                    file.write(new byte[64]);
                } else {
                    file.write(line.getBytes(UTF_8));
                }
                file.write('\n');
                line = reader.readLine();
            }
            try (var writer = new BufferedWriter(new OutputStreamWriter(new DigestOutputStream(file, digest), UTF_8.newEncoder()))) {
                while (line != null) {
                    writer.append(line).append('\n');
                    line = reader.readLine();
                }
                writer.append(compose);
                writer.flush();
                var hash = HexFormat.of().formatHex(digest.digest()).getBytes(UTF_8);
                for (long offset : offsets) {
                    channel.position(offset);
                    file.write(hash);
                }
            }
        }
    }
}
