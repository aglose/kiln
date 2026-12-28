package tandoor;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.Signature;
import java.util.Arrays;

/** A standalone JDK process. Only the signature and public certificates leave it. */
public final class BundleSign {
    private static char[] password(DataInputStream in) throws Exception {
        byte[] bytes = in.readNBytes(in.readInt());
        try {
            return new String(bytes, StandardCharsets.UTF_8).toCharArray();
        } finally {
            Arrays.fill(bytes, (byte) 0);
        }
    }

    public static void main(String[] args) throws Exception {
        var in = new DataInputStream(System.in);
        var store = KeyStore.getInstance("JCEKS");
        var password = password(in);
        try (var file = Files.newInputStream(Path.of(args[0]))) {
            store.load(file, password);
        } finally {
            Arrays.fill(password, '\0');
        }
        var signer = Signature.getInstance("SHA256withRSA");
        password = password(in);
        try {
            signer.initSign((PrivateKey) store.getKey(args[1], password));
        } finally {
            Arrays.fill(password, '\0');
        }
        var buffer = new byte[8192];
        for (int n; (n = in.read(buffer)) != -1;) signer.update(buffer, 0, n);
        var signature = signer.sign();
        var certificates = store.getCertificateChain(args[1]);
        if (certificates == null || certificates.length == 0) throw new IllegalArgumentException();
        var out = new DataOutputStream(System.out);
        out.writeInt(signature.length);
        out.write(signature);
        for (var certificate : certificates) out.write(certificate.getEncoded());
        out.flush();
    }
}
