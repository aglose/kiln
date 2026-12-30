import java.nio.file.Path;
import java.util.*;
import jdk.jfr.consumer.*;

/** Says for a recording of lint's process how often each method was at work, itself or in something it called. */
public final class LintProfile {
    public static void main(String[] args) throws Exception {
        Map<String, Integer> within = new HashMap<>(), at = new HashMap<>(), packages = new HashMap<>();
        Map<String, Long> made = new HashMap<>(), waited = new HashMap<>();
        int all = 0, other = 0, deep = 0;
        try (RecordingFile f = new RecordingFile(Path.of(args[0]))) {
            while (f.hasMoreEvents()) {
                RecordedEvent e = f.readEvent();
                String type = e.getEventType().getName();
                if (e.getStackTrace() == null) continue;
                List<RecordedFrame> frames = e.getStackTrace().getFrames();
                if (type.equals("jdk.ObjectAllocationSample")) {
                    for (String n : names(frames)) if (n.startsWith("com.android.tools.lint")) made.merge(n, e.getLong("weight"), Long::sum);
                    continue;
                }
                if (type.equals("jdk.JavaMonitorEnter")) {
                    waited.merge(e.getClass("monitorClass").getName(), e.getDuration().toMillis(), Long::sum);
                    continue;
                }
                if (!type.endsWith("Sample")) continue;
                RecordedThread t = e.getThread("sampledThread");
                if (t == null || t.getJavaName() == null || !t.getJavaName().startsWith("lint-")) { other++; continue; }
                all++;
                if (e.getStackTrace().isTruncated()) deep++;
                for (String n : names(frames)) within.merge(n, 1, Integer::sum);
                String top = name(frames.get(0));
                at.merge(top, 1, Integer::sum);
                String[] p = top.split("\\.");
                packages.merge(String.join(".", Arrays.copyOf(p, Math.min(4, p.length - 2))), 1, Integer::sum);
            }
        }
        System.out.println("PROFILE " + all + " samples of lint's threads, " + other + " of others, " + deep + " too deep");
        print("WITHIN lint", within, all, 130, "com.android.tools.lint");
        print("WITHIN analysis", within, all, 110, "org.jetbrains.kotlin.analysis", "org.jetbrains.kotlin.cli", "org.jetbrains.uast", "com.intellij", "org.jetbrains.kotlin.fir", "org.jetbrains.kotlin.light");
        print("WITHIN java", within, all, 40, "java.", "jdk.", "sun.");
        print("AT", at, all, 60, "");
        print("AT package", packages, all, 40, "");
        long bytes = made.getOrDefault("com.android.tools.lint.Main.run", 1L);
        System.out.println("ALLOCATED " + bytes / (1 << 20) + " MiB");
        made.entrySet().stream().sorted((a, b) -> Long.compare(b.getValue(), a.getValue())).limit(50).forEach(x -> System.out.printf("%6.1f%% %s%n", 100.0 * x.getValue() / bytes, x.getKey()));
        System.out.println("WAITED " + waited);
    }
    private static String name(RecordedFrame f) { return f.getMethod().getType().getName().replaceAll("[/$]?[$]Lambda.*", "\\$Lambda") + "." + f.getMethod().getName(); }
    private static Set<String> names(List<RecordedFrame> frames) {
        Set<String> s = new HashSet<>();
        for (RecordedFrame f : frames) s.add(name(f));
        return s;
    }
    private static void print(String what, Map<String, Integer> m, int all, int most, String... starts) {
        System.out.println(what);
        m.entrySet().stream().filter(x -> Arrays.stream(starts).anyMatch(x.getKey()::startsWith)).sorted((a, b) -> b.getValue() - a.getValue())
            .limit(most).forEach(x -> System.out.printf("%6.1f%% %s%n", 100.0 * x.getValue() / all, x.getKey()));
    }
}
