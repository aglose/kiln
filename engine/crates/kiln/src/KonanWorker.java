import java.io.*;
import static java.nio.charset.StandardCharsets.UTF_8;
import org.jetbrains.kotlin.cli.utilities.MainKt;

// Loaded by the JDK's source launcher against the selected Native distribution.
// daemonMain disposes the per-compilation allocator without exiting the JVM.
class KonanWorker {
    public static void main(String[] ignored) throws IOException {
        var requests = new DataInputStream(new BufferedInputStream(System.in));
        var replies = new DataOutputStream(new FileOutputStream(FileDescriptor.out));
        System.setIn(InputStream.nullInputStream());
        replies.writeInt(0x4b4c4942); // KLIB
        while (true) {
            int count;
            try {
                count = requests.readInt();
            } catch (EOFException stopped) {
                System.exit(0);
                return;
            }
            String[] args = new String[1 + count];
            args[0] = "konanc";
            for (int i = 1; i < args.length; i++) {
                byte[] arg = new byte[requests.readInt()];
                requests.readFully(arg);
                args[i] = new String(arg, UTF_8);
            }
            var messages = new ByteArrayOutputStream();
            boolean ok = false;
            try (var log = new PrintStream(messages, true, UTF_8)) {
                System.setErr(log);
                System.setOut(log);
                try {
                    MainKt.daemonMain(args);
                    ok = true;
                } catch (Throwable failure) {
                    if (messages.size() == 0) failure.printStackTrace(log);
                }
            }
            replies.writeBoolean(ok);
            replies.writeInt(messages.size());
            messages.writeTo(replies);
            replies.flush();
            // Never share compiler state after a failed invocation.
            if (!ok) System.exit(1);
        }
    }
}
