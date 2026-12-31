package tandoor;

import java.io.*;
import java.nio.charset.StandardCharsets;

// Only generated requests. Remember where the reader writes them, without
// looking at process memory or instrumenting the real compiler.
public class RequestRetention {
    public static void main(String[] args) throws Exception {
        var pipe = new PipedInputStream();
        var input = new PipedOutputStream(pipe);
        var trace = new CheckpointTraining.Trace(pipe);
        var reader = new BufferedReader(trace, 1 << 16);
        String marker = "OnlyInTrainingRequest.kt";
        input.write(("step\tkotlin\nsource\t/generated/" + marker + "\n\n").getBytes(StandardCharsets.UTF_8));
        if (!Worker.read(reader).one("source").endsWith(marker)) throw new AssertionError();
        var first = trace.last;
        input.write("step\tcheckpoint\n\n".getBytes(StandardCharsets.UTF_8));
        if (!Worker.read(reader).one("step").equals("checkpoint")) throw new AssertionError();
        System.gc();
        if (first.get() == null || first.get() != trace.last.get() || !String.valueOf(first.get()).contains(marker)) throw new AssertionError("control did not retain marker");
        System.out.println("control reader retained the generated filename");
        reader.close();
        input.close();
        var isolated = CheckpointTraining.once(new ByteArrayInputStream(
            ("step\tkotlin\nsource\t/generated/" + marker + "\n\n").getBytes(StandardCharsets.UTF_8)), false);
        System.gc();
        if (isolated.get() != null) throw new AssertionError("isolated buffer retained");
        System.out.println("dedicated reader released its request buffer");
    }
}
