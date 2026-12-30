import com.android.tools.lint.Main;
import com.android.tools.lint.client.api.LintDriver;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.io.PrintStream;
import java.net.Proxy;
import java.net.ProxySelector;
import java.net.SocketAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.logging.Level;
import java.util.logging.Logger;

/**
 * Runs several SDK lint command lines in one process, as the Android Gradle plugin does. Each starts its own
 * {@code Main}, so nothing but loaded and compiled classes is shared on purpose.
 *
 * <p>The arguments are how many run side by side, then one file per command line with one argument in each line.
 * What a command line prints goes to {@code FILE.text}, standard output first. {@code FILE.code} is written last,
 * and only if lint came to an end by itself and no check broke down meanwhile. Without it, Tandoor runs that command
 * line in a process of its own. It says {@code once} if a check meanwhile turned to the network: another day the
 * same command line may say something else.
 *
 * <p>If Tandoor knows this version of lint, {@code LintMemo} follows this class in the same file.
 */
public final class LintJobs {
    private static final InheritableThreadLocal<OutputStream> OUT = new InheritableThreadLocal<>();
    private static final InheritableThreadLocal<OutputStream> ERR = new InheritableThreadLocal<>();

    /** Lint prints to System.out and System.err. This gives each command line its own. */
    private static PrintStream divided(InheritableThreadLocal<OutputStream> own, PrintStream usual) {
        return new PrintStream(new OutputStream() {
            private OutputStream to() {
                OutputStream o = own.get();
                return o == null ? usual : o;
            }
            @Override public void write(int b) throws IOException { to().write(b); }
            @Override public void write(byte[] b, int start, int length) throws IOException { to().write(b, start, length); }
            @Override public void flush() throws IOException { to().flush(); }
        }, true, StandardCharsets.UTF_8);
    }

    /** Says with the time that more than three parsers are at work, which no command line by itself ever sees. */
    private static final Logger PARSERS = Logger.getLogger("com.android.utils.PositionXmlParser");

    private static final AtomicInteger CONNECTIONS = new AtomicInteger();

    /** Java asks this about every connection it opens, so it is where they can be counted. */
    private static ProxySelector counted(ProxySelector usual) {
        return new ProxySelector() {
            @Override public List<Proxy> select(URI uri) {
                CONNECTIONS.incrementAndGet();
                return usual == null ? List.of(Proxy.NO_PROXY) : usual.select(uri);
            }
            @Override public void connectFailed(URI uri, SocketAddress address, IOException e) {
                if (usual != null) usual.connectFailed(uri, address, e);
            }
        };
    }

    public static void main(String[] args) throws Exception {
        System.setOut(divided(OUT, System.out));
        System.setErr(divided(ERR, System.err));
        PARSERS.setLevel(Level.WARNING);
        ProxySelector.setDefault(counted(ProxySelector.getDefault()));
        // Tandoor holds the other end open while it lives. Without it, nobody may write reports: the next run may be at them.
        Thread watch = new Thread(() -> {
            try {
                while (System.in.read() >= 0) { }
            } catch (IOException e) {
                // Gone as well.
            }
            Runtime.getRuntime().halt(1);
        }, "tandoor-watch");
        watch.setDaemon(true);
        watch.start();
        try {
            Class.forName("LintMemo").getDeclaredMethod("install").invoke(null);
        } catch (ClassNotFoundException e) {
            // Another version of lint. Anything else ends this process, and Tandoor starts the SDK's script instead.
        }
        ConcurrentLinkedQueue<String> jobs = new ConcurrentLinkedQueue<>(List.of(args).subList(1, args.length));
        List<Thread> threads = new ArrayList<>();
        for (int i = Integer.parseInt(args[0]); i > 0; i--) {
            Thread t = new Thread(() -> {
                for (String job; (job = jobs.poll()) != null; ) run(Path.of(job));
            }, "lint-" + i);
            threads.add(t);
            t.start();
        }
        for (Thread t : threads) t.join();
        // Lint leaves threads behind that would keep the process alive.
        System.exit(0);
    }

    private static void run(Path job) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        ByteArrayOutputStream err = new ByteArrayOutputStream();
        OUT.set(out);
        ERR.set(err);
        try {
            int crashes = LintDriver.getCrashCount();
            int connections = CONNECTIONS.get();
            int code = new Main().run(Files.readAllLines(job).toArray(new String[0]));
            System.out.flush();
            System.err.flush();
            err.writeTo(out);
            Files.write(Path.of(job + ".text"), out.toByteArray());
            // Lint goes on after an error in a check and reports it, unless that is turned off or there were many before.
            // The count is that of the process, so whoever ran at the same time is looked at again as well.
            if (LintDriver.getCrashCount() == crashes) {
                Files.writeString(Path.of(job + ".code"), code + (CONNECTIONS.get() == connections ? "" : " once"));
            }
        } catch (Throwable t) {
            OUT.remove();
            ERR.remove();
            System.err.println(job);
            t.printStackTrace();
        }
    }
}
