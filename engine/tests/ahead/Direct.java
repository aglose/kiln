package tandoor;

import java.nio.file.*;
import java.util.*;

/**
 * Runs a recorded shrink request in this process, with R8 on the ordinary class path. Arguments: the request, how often,
 * and perhaps a file: then this process is saved after that, and once it is back it does the request that the file names, once.
 */
public final class Direct {
    public static void main(String[] a) throws Exception {
        run(a[0], Integer.parseInt(a[1]));
        if (a.length > 2) {
            System.gc(); Thread.sleep(300);
            Class.forName("jdk.crac.Core").getMethod("checkpointRestore").invoke(null);
            System.out.println("BACK"); run(Files.readString(Path.of(a[2])).strip(), 1);
        }
        System.exit(0);
    }
    private static void run(String request, int times) throws Exception {
        Worker.Msg in; try (var r = Files.newBufferedReader(Path.of(request))) { in = Worker.read(r); }
        for (var k : List.of("hilt", "perf")) if (in.on(k)) throw new IllegalStateException(k);
        if (!in.all("jacoco").isEmpty()) throw new IllegalStateException("jacoco");
        for (int n = times; n > 0; n--) {
            long t = System.nanoTime(); var classes = new ArrayList<Tools.Input>(); var log = new StringBuilder();
            for (var part : List.of("app", "in")) for (var f : in.all(part)) try (var all = new ClassFiles(List.of(Path.of(f)))) {
                for (var c : all) classes.add(new Tools.Input(c.path(), c.bytes().get(), f));
            }
            try { new R8Tool().dex(in.m, classes, null, (k, v) -> { }, (l, s) -> { synchronized (log) { log.append(l).append(": ").append(s).append('\n'); } }); }
            catch (Throwable e) { System.out.println(log); throw e; }
            System.out.println("ROUND " + (System.nanoTime() - t) / 1_000_000 + " " + Integer.toHexString(log.toString().hashCode()));
            System.out.flush();
        }
    }
}
