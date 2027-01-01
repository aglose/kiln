import java.nio.file.Path;
import java.util.*;
import jdk.jfr.consumer.*;

/** Offline reader for the hosted R8 screen. Emit aggregates only, never recordings, paths or project names. */
public class R8Samples {
    static final String R8 = "com.android.tools.r8.";
    static final Map<String,Map<String,Long>> stats = new TreeMap<>();

    static void add(String name, String key, long amount) {
        stats.computeIfAbsent(name, unused -> new HashMap<>()).merge(key, amount, Long::sum);
    }

    static String group(String owner) {
        if (owner.startsWith(R8)) return "r8";
        for (var pkg : List.of("java.util.concurrent.", "java.util.stream.", "java.util.", "java.lang.", "java.io.",
                "java.nio.", "jdk.", "kotlin.", "com.google.", "org.objectweb.asm.", "sun.")) {
            if (owner.startsWith(pkg)) return pkg;
        }
        return owner.startsWith("[") ? "array" : "other";
    }

    static String method(RecordedMethod m) {
        if (m == null) return "unknown";
        String owner = m.getType().getName();
        String g = group(owner);
        if (!g.equals("r8") && !g.startsWith("java.") && !g.startsWith("jdk.")) return g;
        if (owner.contains("$$Lambda") || owner.contains("/")) return g + ".lambda";
        return owner + "." + m.getName();
    }

    static void record(RecordedEvent e) {
        switch (e.getEventType().getName()) {
            case "jdk.ExecutionSample" -> {
                if (e.getStackTrace() == null) return;
                var stack = e.getStackTrace().getFrames();
                if (stack.isEmpty()) return;
                var top = stack.get(0);
                add("execution", method(top.getMethod()), 1);
                add("by package", group(top.getMethod().getType().getName()), 1);
                add("by frame", top.getType(), 1);
                for (var f : stack) {
                    if (f.getMethod().getType().getName().startsWith(R8)) {
                        add("first R8 frame", method(f.getMethod()), 1);
                        break;
                    }
                }
            }
            case "jdk.Compilation" -> {
                RecordedMethod m = e.getValue("method");
                String label = "tier " + e.getInt("compileLevel") + (e.getBoolean("isOsr") ? " OSR" : "");
                long micros = e.getDuration().toNanos() / 1000;
                add("compilation count", label, 1);
                add("compilation us", label, micros);
                add("compilation us by method", method(m), micros);
                if (m != null) add("compilation us by package", group(m.getType().getName()), micros);
            }
            case "jdk.ObjectAllocationSample" -> {
                long weight = e.getLong("weight");
                add("allocated bytes", group(e.getClass("objectClass").getName()), weight);
                if (e.getStackTrace() != null && !e.getStackTrace().getFrames().isEmpty())
                    add("allocated bytes by method", method(e.getStackTrace().getFrames().get(0).getMethod()), weight);
            }
            case "jdk.JavaMonitorEnter" -> add("monitor ms", group(e.getClass("monitorClass").getName()), e.getDuration().toMillis());
            case "jdk.GCPhasePause" -> add("GC ms", "pause", e.getDuration().toMillis());
        }
    }

    public static void main(String[] args) throws Exception {
        try (var rec = new RecordingFile(Path.of(args[0]))) {
            while (rec.hasMoreEvents()) record(rec.readEvent());
        }
        for (var e : stats.entrySet()) {
            var top = e.getValue().entrySet().stream().sorted(Map.Entry.<String, Long>comparingByValue().reversed()).limit(14).toList();
            long total = e.getValue().values().stream().mapToLong(n -> n).sum();
            System.out.println("PROFILE " + e.getKey() + " " + total + " " + top);
        }
        if (!stats.containsKey("execution") || !stats.containsKey("compilation count")) throw new IllegalStateException();
    }
}
