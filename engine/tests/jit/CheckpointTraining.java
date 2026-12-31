package tandoor;

import java.io.*;
import java.lang.ref.WeakReference;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;

// Only the synthetic probe starts here. The real worker does not handle
// checkpoint requests or read the private training channel.
public final class CheckpointTraining {
    static final class Trace extends InputStreamReader {
        WeakReference<char[]> last;
        Trace(InputStream in) { super(in, StandardCharsets.UTF_8); }
        @Override public int read(char[] buf, int off, int len) throws IOException {
            last = new WeakReference<>(buf);
            return super.read(buf, off, len);
        }
    }

    static WeakReference<char[]> once(InputStream input, boolean compile) throws Exception {
        var trace = new Trace(input);
        try (var reader = new BufferedReader(trace, 1 << 16)) {
            var request = Worker.read(reader);
            if (!"kotlin".equals(request.one("step")) || request.m.containsKey("edit-session")
                    || request.m.containsKey("ic") || Worker.read(reader) != null) throw new AssertionError();
            if (compile) {
                // Ordinary operations close the BuildSession in Kotlin.execute().
                for (int i=0; i<3; ++i) {
                    Kotlin.compile(request, new Worker.Msg(), new Worker.Log());
                }
            }
            return trace.last;
        }
    }

    static WeakReference<char[]> train() throws Exception {
        var file = Path.of("request");
        var old = once(Files.newInputStream(file), true);
        Files.delete(file);
        return old;
    }

    public static void main(String[] args) throws Exception {
        var real = System.out;
        System.setOut(System.err);
        System.setProperty("kotlin.environment.keepalive", "true");
        System.setProperty("java.awt.headless", "true");
        var old = train();
        System.gc();
        if (old.get() != null) throw new AssertionError("training buffer still live");
        Class.forName("jdk.crac.Core").getMethod("checkpointRestore").invoke(null);
        // Read the new launcher's expected working directory only after restore.
        var cwd = System.getProperty("user.dir");
        var expected = Files.readAllLines(Path.of("/home/runner/probe/expected"));
        var next = expected.get(0);
        var prior = expected.get(1);
        var source = Path.of("Unrelated.kt");
        var output = Path.of("relative-out");
        var matches = cwd.equals(next);
        var inputOk = source.toAbsolutePath().equals(Path.of(next, "Unrelated.kt"));
        var outputOk = output.toAbsolutePath().equals(Path.of(next, "relative-out"));
        var realInput = false;
        try { realInput = Files.isSameFile(source, Path.of(next, "Unrelated.kt")); }
        catch (IOException missing) { /* an old directory may be gone */ }
        var osMatches = Files.isSameFile(Path.of("/proc/self/cwd"), Path.of(next));
        real.printf(Locale.ROOT, "state %b %b %b %b %b %b %b %d %d%n",
                old.get() != null, cwd.equals(prior), matches, inputOk, outputOk, realInput, osMatches,
                Kotlin.CHAINS.size(), Worker.LOADERS.size());
        real.flush();
        if (!matches || !inputOk || !outputOk || !realInput || !osMatches || old.get() != null) {
            System.exit(2);
        }
        System.setOut(real);
        Worker.main(new String[0]);
    }
}
