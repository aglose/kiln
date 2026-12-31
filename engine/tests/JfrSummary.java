import java.nio.file.*;
import java.util.*;
import jdk.jfr.consumer.*;

/** Counts samples of the compiler process by method: only names of public tools. */
public class JfrSummary {
    static String name(RecordedFrame f) { var m = f.getMethod(); return m.getType().getName().replaceAll("^org\\.jetbrains\\.kotlin\\.", "k.") + "." + m.getName(); }
    public static void main(String[] a) throws Exception {
        var self = new HashMap<String, Integer>(); var with = new HashMap<String, Integer>(); var files = new HashMap<String, Long>(); var alloc = new HashMap<String, Long>(); var types = new HashMap<String, Long>();
        int n = 0, kotlin = 0; long gc = 0, allocated = 0;
        try (var in = new RecordingFile(Path.of(a[0]))) {
            while (in.hasMoreEvents()) {
                var e = in.readEvent(); var kind = e.getEventType().getName();
                if (kind.equals("jdk.GCPhasePause")) gc += e.getDuration().toNanos();
                if (kind.equals("jdk.ObjectAllocationSample") && e.getStackTrace() != null) {
                    long w = e.getLong("weight"); allocated += w; types.merge(e.getClass("objectClass").getName(), w, Long::sum);
                    var seen = new HashSet<String>(); for (var f : e.getStackTrace().getFrames()) if (seen.add(name(f))) alloc.merge(name(f), w, Long::sum);
                }
                if (!kind.equals("jdk.ExecutionSample") && !kind.equals("jdk.NativeMethodSample") || e.getStackTrace() == null) continue;
                var frames = e.getStackTrace().getFrames(); if (frames.isEmpty()) continue;
                if (kind.equals("jdk.NativeMethodSample") && name(frames.get(0)).matches(".*(read0|readBytes0|accept|poll|wait0|EPoll.*)")) { if (name(frames.get(0)).contains("read") && frames.stream().anyMatch(f -> name(f).contains("Worker.main"))) continue; }
                n++; self.merge(name(frames.get(0)), 1, Integer::sum); var seen = new HashSet<String>(); boolean k = false;
                for (var f : frames) { var x = name(f); if (seen.add(x)) with.merge(x, 1, Integer::sum); k |= x.startsWith("k.") || x.startsWith("tandoor.Kotlin"); }
                if (k) kotlin++;
            }
        }
        System.out.println("samples " + n + ", kotlin " + kotlin + ", gc pauses s " + gc / 1e9 + ", allocated MiB " + allocated / 1048576);
        top("self", self, n, 60); top("inclusive", with, n, 400); System.out.println("-- allocation");
        top("allocating", alloc, allocated, 160); top("types", types, allocated, 25);
    }
    static void top(String title, Map<String, ? extends Number> m, double all, int k) {
        System.out.println("-- " + title);
        m.entrySet().stream().sorted((x, y) -> Double.compare(y.getValue().doubleValue(), x.getValue().doubleValue())).limit(k).forEach(e -> System.out.printf("%5.1f%% %s%n", 100 * e.getValue().doubleValue() / all, e.getKey()));
    }
}
