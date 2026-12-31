package tandoor;
import java.nio.file.*;
import java.util.*;
import tandoor.Worker.Msg;
/** Throwaway: what an incremental Kotlin compile spends its time on. */
final class Trace {
    final boolean on; final String out; final long start = System.nanoTime(); volatile boolean end; Thread sampler; int samples;
    final Map<String, Integer> seen = new HashMap<>(); final Map<String, Integer> own = new HashMap<>(); final Msg in;
    static final Map<String, Integer> notes = new TreeMap<>();
    static synchronized void note(String m) {
        if (m.startsWith("Process ")) notes.merge("process " + m.replaceAll("fqName = ([a-z0-9]+(?:\\.[a-z0-9]+)?).*", "$1"), 1, Integer::sum);
        for (var line : m.startsWith("  ") || m.contains("\n  ") ? m.split("\n") : new String[0]) if (line.startsWith("  "))
            notes.merge("why " + (line.contains("<-") ? line.substring(line.indexOf("<-")) : "no reason"), 1, Integer::sum);
        if (m.contains("compile iteration")) notes.merge("round of " + m.split(",").length, 1, Integer::sum);
    }
    static synchronized String notes() { var b = new StringBuilder(); notes.entrySet().stream().sorted(Map.Entry.<String, Integer>comparingByValue().reversed()).limit(70).forEach(e -> b.append("## N ").append(e.getValue()).append(' ').append(e.getKey(), 0, Math.min(200, e.getKey().length())).append('\n')); notes.clear(); return b.toString(); }
    Trace(Msg in) {
        if ("known".equals(in.opt("changes", null))) notes();
        this.in = in; out = in.one("out");
        on = "known".equals(in.opt("changes", null));
        if (!on) return;
        sampler = new Thread(() -> {
            while (!end) {
                samples++;
                for (var stack : Thread.getAllStackTraces().values()) {
                    var once = new LinkedHashSet<String>(); boolean kotlin = false, outer = false;
                    for (var f : stack) { var n = f.getClassName(); kotlin |= n.startsWith("org.jetbrains.kotlin.") || n.startsWith("dev.zacsweers."); outer |= n.startsWith("tandoor."); once.add(n.replace("org.jetbrains.kotlin.", "") + "." + f.getMethodName()); }
                    if (!kotlin || outer) continue;
                    for (var f : once) seen.merge(f, 1, Integer::sum);
                    own.merge(stack[0].getClassName() + "." + stack[0].getMethodName(), 1, Integer::sum);
                }
                try { Thread.sleep(250); } catch (InterruptedException e) { return; }
            }
        });
        sampler.setDaemon(true); sampler.start();
    }
    void stop(Names names) throws Exception {
        if (!on) return;
        end = true; sampler.join();
        double s = (System.nanoTime() - start) / 1e9;
        if (s < 1) return;
        var b = new StringBuilder(String.format("## %.2f s, %d samples, %s, modified %d%n", s, samples, out, in.all("modified").size()));
        for (var f : in.all("modified")) b.append("##  modified ").append(f).append('\n');
        for (var f : in.all("witness")) b.append("##  witness ").append(f).append('\n');
        b.append(notes());
        if (names != null) {
            var files = new TreeSet<>(names.files()); b.append("##  compiled ").append(files.size()).append('\n');
            files.stream().limit(60).forEach(f -> b.append("##   ").append(f).append('\n'));
        }
        for (var m : List.of(seen, own)) {
            b.append("## --\n");
            m.entrySet().stream().sorted(Map.Entry.<String, Integer>comparingByValue().reversed()).limit(m == seen ? 170 : 25)
                .forEach(e -> b.append(String.format("## %5d %s%n", e.getValue(), e.getKey())));
        }
        synchronized (Trace.class) { Files.writeString(Path.of("/tmp/apk-trace.txt"), b, StandardOpenOption.CREATE, StandardOpenOption.APPEND); }
    }
}
