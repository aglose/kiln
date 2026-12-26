import java.io.ByteArrayOutputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import org.jetbrains.kotlin.cli.jvm.K2JVMCompiler;
import org.jetbrains.kotlin.protobuf.CodedInputStream;
import org.jetbrains.kotlin.protobuf.CodedOutputStream;

/** Singleplex worker. Kotlin's compiler already bundles the protobuf wire codec. */
final class BazelWorker {
    public static void main(String[] argv) throws Exception {
        if (argv.length != 1 || !argv[0].equals("--persistent_worker")) {
            throw new IllegalArgumentException("This benchmark requires Bazel's worker strategy");
        }
        var input = CodedInputStream.newInstance(System.in);
        var output = CodedOutputStream.newInstance(System.out);
        System.setOut(System.err); // Reserve the original stdout for framed WorkResponses.
        while (!input.isAtEnd()) {
            int limit = input.pushLimit(input.readRawVarint32());
            int id = 0;
            var args = new ArrayList<String>();
            for (int tag; (tag = input.readTag()) != 0;) {
                switch (tag) {
                    case 10 -> args.add(input.readStringRequireUtf8()); // WorkRequest.arguments
                    case 24 -> id = input.readInt32(); // WorkRequest.request_id
                    default -> input.skipField(tag);
                }
            }
            input.popLimit(limit);

            var diagnostics = new ByteArrayOutputStream();
            int status;
            try (var stream = new PrintStream(diagnostics, true, StandardCharsets.UTF_8)) {
                status = new K2JVMCompiler().exec(stream, args.toArray(String[]::new)).getCode();
            }
            var bytes = new ByteArrayOutputStream();
            var response = CodedOutputStream.newInstance(bytes);
            response.writeInt32(1, status);
            response.writeString(2, diagnostics.toString(StandardCharsets.UTF_8));
            response.writeInt32(3, id);
            response.flush();
            output.writeRawVarint32(bytes.size());
            output.writeRawBytes(bytes.toByteArray());
            output.flush();
        }
    }
}
