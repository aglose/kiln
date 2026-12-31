import java.nio.file.Path;
import java.util.*;
import jdk.jfr.consumer.*;

public class AnalyzerSamples {
    public static void main(String[] args) throws Exception {
        var totals = new TreeMap<String,Integer>();
        try (var file = new RecordingFile(Path.of(args[0]))) {
            while (file.hasMoreEvents()) {
                var event = file.readEvent();
                String kind = event.getEventType().getName();
                if (!kind.equals("jdk.ExecutionSample") && !kind.equals("jdk.NativeMethodSample")) continue;
                var stack = event.getStackTrace();
                if (stack == null) continue;
                var found = new HashSet<String>();
                found.add("all");
                if (stack.isTruncated()) found.add("truncated");
                var thread = event.getThread("sampledThread");
                if (thread != null && Objects.toString(thread.getJavaName()).startsWith("lint-")) found.add("lint worker");
                for (var frame : stack.getFrames()) {
                    String n = frame.getMethod().getType().getName();
                    if (n.startsWith("com.skydoves.")) found.add("stability");
                    if (n.startsWith("org.jetbrains.kotlin.")) found.add("Kotlin");
                    if (n.startsWith("com.android.tools.r8.")) found.add("dex");
                    if (n.startsWith("org.jetbrains.uast.")) found.add("UAST");
                    if (n.contains("JoinEffectDetector")) found.add("join effect");
                    if (n.contains("KaFirResolver")) found.add("FIR resolver");
                    if (n.contains("DecompiledPsiDeclarationProvider")) found.add("binary symbols");
                    if (n.startsWith("java.util.HashMap") || n.startsWith("java.util.concurrent.ConcurrentHashMap")) found.add("maps");
                }
                for (var label : found) totals.merge(label, 1, Integer::sum);
            }
        }
        System.out.println("Inclusive samples " + totals);
    }
}
