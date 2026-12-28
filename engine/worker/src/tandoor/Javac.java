package tandoor;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import javax.tools.*;
import tandoor.Worker.*;

/** The JDK's own compiler, in this process. */
final class Javac {
    static void run(Msg in, Msg out, Log log) throws Exception {
        var c = ToolProvider.getSystemJavaCompiler(); var dest = Path.of(in.one("out")); Files.createDirectories(dest);
        var args = new ArrayList<String>(in.all("arg"));
        args.addAll(List.of("-d", dest.toString(), "-classpath", String.join(File.pathSeparator, in.all("lib"))));
        if (in.all("processor").isEmpty()) args.add("-proc:none"); else { args.add("-processorpath"); args.add(String.join(File.pathSeparator, in.all("processor"))); }
        if (in.m.containsKey("gen")) { Files.createDirectories(Path.of(in.one("gen"))); args.add("-s"); args.add(in.one("gen")); }
        DiagnosticListener<JavaFileObject> d = x -> { if (x.getKind() == Diagnostic.Kind.ERROR) log.line("e", (x.getSource() == null ? "" : "file://" + x.getSource().getName() + ":" + x.getLineNumber() + " ") + x.getMessage(Locale.ENGLISH)); };
        try (var fm = c.getStandardFileManager(d, Locale.ENGLISH, StandardCharsets.UTF_8)) {
            if (!c.getTask(Writer.nullWriter(), fm, d, args, null, fm.getJavaFileObjectsFromPaths(in.paths("source"))).call()) throw new Failed(null);
        }
    }
}
