package tandoor;

import java.io.BufferedInputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.Signature;
import java.util.Arrays;

/** A standalone JDK process. Only the signature and public certificates leave it. */
public final class BundleSign {
    private static char[] field(DataInputStream in) throws Exception {
        byte[] bytes = new byte[in.readInt()];
        try {
            in.readFully(bytes);
            var decoded = StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes));
            var chars = new char[decoded.remaining()];
            decoded.get(chars);
            decoded.clear();
            while (decoded.hasRemaining()) decoded.put('\0');
            return chars;
        } finally {
            Arrays.fill(bytes, (byte) 0);
        }
    }

    // Only these fixed exit codes cross the process boundary on failure.
    private static final int STORE = 11, ENTRY = 12, CERTIFICATE = 13, OPERATION = 14;
    private static int stage = STORE;

    public static void main(String[] args) {
        try {
            sign();
        } catch (Exception failure) {
            System.exit(stage);
        }
    }

    private static void sign() throws Exception {
        var in = new DataInputStream(System.in);
        var path = Path.of(new String(field(in)));
        var alias = new String(field(in));
        KeyStore store;
        var password = field(in);
        try (var file = new DataInputStream(new BufferedInputStream(Files.newInputStream(path)))) {
            // Use the file contents, never the filename or a second identity on failure.
            file.mark(4);
            String type = switch (file.readInt()) {
                case 0xfeedfeed -> "JKS";
                case 0xcececece -> "JCEKS";
                default -> "PKCS12";
            };
            file.reset();
            store = KeyStore.getInstance(type);
            store.load(file, password);
        } finally {
            Arrays.fill(password, '\0');
        }
        stage = ENTRY;
        var signer = Signature.getInstance("SHA256withRSA");
        password = field(in);
        try {
            signer.initSign((PrivateKey) store.getKey(alias, password));
        } finally {
            Arrays.fill(password, '\0');
        }
        stage = CERTIFICATE;
        var certificates = store.getCertificateChain(alias);
        if (certificates == null || certificates.length == 0) throw new IllegalArgumentException();
        var verifier = Signature.getInstance("SHA256withRSA");
        verifier.initVerify(certificates[0].getPublicKey());
        stage = OPERATION;
        var buffer = new byte[8192];
        for (int n; (n = in.read(buffer)) != -1;) {
            signer.update(buffer, 0, n);
            verifier.update(buffer, 0, n);
        }
        var signature = signer.sign();
        stage = CERTIFICATE;
        if (!verifier.verify(signature)) throw new IllegalArgumentException();
        stage = OPERATION;
        var out = new DataOutputStream(System.out);
        out.writeInt(signature.length);
        out.write(signature);
        for (var certificate : certificates) out.write(certificate.getEncoded());
        out.flush();
    }
}
