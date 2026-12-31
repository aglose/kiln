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
        Tools.phase("ComposeScan");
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
        Tools.phase(null); Tools.phase("ComposeRender");
        var compose = new StringBuilder();
        invoke(writeProguardMapping, mapping, compose);
        Tools.phase(null); Tools.phase("ComposeMerge"); merge(source, target, compose); Tools.phase(null);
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

    // The Compose plugin keeps pg_map_id. Only the hash of the combined body
    // changes. Stream both passes since the R8 mapping can be hundreds of MB.
    static void merge(Path source, Path target, CharSequence compose) throws Exception {
        var digest = MessageDigest.getInstance("SHA-256");
        var header = new ArrayList<String>();
        try (var sink = new DigestOutputStream(OutputStream.nullOutputStream(), digest);
             var writer = new BufferedWriter(new OutputStreamWriter(sink, UTF_8))) {
            body(source, compose, writer, header);
        }
        var hash = HexFormat.of().formatHex(digest.digest());
        Files.createDirectories(target.toAbsolutePath().getParent());
        try (var writer = Files.newBufferedWriter(target)) {
            for (var line : header) writer.append(line.startsWith(HASH) ? HASH + hash : line).append('\n');
            body(source, compose, writer, null);
        }
    }

    private static void body(Path source, CharSequence compose, Writer writer, List<String> header) throws IOException {
        try (var reader = Files.newBufferedReader(source)) {
            var line = reader.readLine();
            while (line != null && line.startsWith("#")) {
                if (header != null) header.add(line);
                line = reader.readLine();
            }
            while (line != null) {
                writer.append(line).append('\n');
                line = reader.readLine();
            }
            writer.append(compose);
        }
    }
}
