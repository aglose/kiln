import com.google.protobuf.CodedInputStream;
import com.google.protobuf.CodedOutputStream;
import io.grpc.MethodDescriptor;
import io.grpc.ServerServiceDefinition;
import io.grpc.netty.NettyServerBuilder;
import io.grpc.stub.ServerCalls;
import io.netty.channel.kqueue.KQueueEventLoopGroup;
import io.netty.channel.kqueue.KQueueServerDomainSocketChannel;
import io.netty.channel.unix.DomainSocketAddress;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.concurrent.Executors;
import org.jetbrains.kotlin.cli.jvm.K2JVMCompiler;

/** Buck2's local Worker/Execute RPC on the Apple silicon benchmark host. */
public final class KotlinWorker {
    private static final MethodDescriptor.Marshaller<byte[]> BYTES = new MethodDescriptor.Marshaller<>() {
        public InputStream stream(byte[] bytes) { return new ByteArrayInputStream(bytes); }
        public byte[] parse(InputStream in) {
            try {
                return in.readAllBytes();
            } catch (IOException e) {
                throw new UncheckedIOException(e);
            }
        }
    };

    private static byte[] execute(byte[] request) {
        var input = CodedInputStream.newInstance(request);
        var args = new ArrayList<String>();
        var log = new ByteArrayOutputStream();
        var output = new PrintStream(log, true, StandardCharsets.UTF_8);
        int code = 1;
        try {
            // WorkerRequest field 1 is repeated bytes argv. The action has no environment inputs.
            for (int tag; (tag = input.readTag()) != 0; ) {
                if (tag == 10) args.add(input.readStringRequireUtf8());
                else input.skipField(tag);
            }
            code = new K2JVMCompiler().exec(output, args.toArray(String[]::new)).getCode();
        } catch (Exception e) {
            e.printStackTrace(output);
        }
        try {
            var bytes = new ByteArrayOutputStream();
            var response = CodedOutputStream.newInstance(bytes);
            response.writeInt32(1, code);
            response.writeString(2, log.toString(StandardCharsets.UTF_8));
            response.flush();
            return bytes.toByteArray();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    public static void main(String[] args) throws Exception {
        String socket = System.getenv("WORKER_SOCKET");
        if (socket == null) throw new IllegalStateException("Expected a persistent Buck2 worker");
        // Buck2 can leave a worker orphaned on daemon shutdown.
        ProcessHandle.current().parent().orElseThrow().onExit().thenRun(() -> System.exit(0));
        var method = MethodDescriptor.<byte[], byte[]>newBuilder()
            .setFullMethodName("worker.Worker/Execute").setType(MethodDescriptor.MethodType.UNARY)
            .setRequestMarshaller(BYTES).setResponseMarshaller(BYTES).build();
        var service = ServerServiceDefinition.builder("worker.Worker")
            .addMethod(method, ServerCalls.asyncUnaryCall((request, reply) -> {
                reply.onNext(execute(request));
                reply.onCompleted();
            })).build();
        NettyServerBuilder.forAddress(new DomainSocketAddress(socket))
            .channelType(KQueueServerDomainSocketChannel.class)
            .bossEventLoopGroup(new KQueueEventLoopGroup(1)).workerEventLoopGroup(new KQueueEventLoopGroup(1))
            .executor(Executors.newSingleThreadExecutor()).addService(service)
            .build().start().awaitTermination();
    }
}
