// Run as a Java source file with the pinned Android SDK command-line tools.
// Use the SDK's parsers for dex instructions, switch payloads, catches and
// ART bitmaps. No Gradle, third-party downloads or disassembly tree on disk.
import com.android.tools.profgen.ArtProfileKt;
import com.android.tools.profgen.ArtProfileSerializer;
import com.android.tools.smali.baksmali.Adaptors.ClassDefinition;
import com.android.tools.smali.baksmali.BaksmaliOptions;
import com.android.tools.smali.baksmali.formatter.BaksmaliWriter;
import com.android.tools.smali.dexlib2.dexbacked.DexBackedDexFile;
import com.android.tools.smali.dexlib2.iface.ClassDef;
import java.io.*;
import java.util.*;
import java.util.regex.Pattern;
import java.util.zip.ZipFile;

class ReleaseParity {
    private static final BaksmaliOptions options = new BaksmaliOptions();
    static {
        options.debugInfo = false;
        options.accessorComments = false;
        options.sequentialLabels = true; // Branches and catches by target, not code offset.
    }

    // Baksmali still emits the class source file (which can embed the R8
    // mapping ID) with debugInfo off. Ignore this debug directive too.
    private static final Pattern sourceFile = Pattern.compile("(?m)^\\.source [^\\n]*\\n");
    // Only rewrite opcode positions, never string literals or descriptors.
    private static final Pattern widths = Pattern.compile("(?m)^    (const-string)/jumbo |^    (goto)/(?:16|32) ");
    private static final Pattern padding = Pattern.compile("(?m)^    nop\\n\\n(?=    :(?:array|[ps]switch)_data_)");
    private static final Pattern callSite = Pattern.compile("(?m)^(    invoke-custom(?:/range)? \\{[^}]*}, call_site_)\\d+\\(");

    private static String disassemble(ClassDef type) throws IOException {
        var writer = new StringWriter();
        var definition = new ClassDefinition(options, type);
        definition.writeTo(new BaksmaliWriter(writer));
        if (definition.hadValidationErrors()) throw new IOException("Invalid dex class " + type.getType());
        var code = sourceFile.matcher(writer.toString()).replaceAll("");
        code = widths.matcher(code).replaceAll("    $1$2 ");
        code = padding.matcher(code).replaceAll("");
        return callSite.matcher(code).replaceAll("$1(");
    }

    private record Dex(DexBackedDexFile file, long crc) {}
    private final Map<Integer, Dex> dex = new HashMap<>();
    private final Map<String, ClassDef> classes = new TreeMap<>();

    private ReleaseParity(String apk) throws IOException {
        try (var zip = new ZipFile(apk)) {
            for (var entry : Collections.list(zip.entries())) {
                String name = entry.getName();
                if (!name.matches("classes[0-9]*\\.dex")) continue;
                int index = name.equals("classes.dex") ? 0 : Integer.parseInt(name.substring(7, name.length() - 4)) - 1;
                var file = new DexBackedDexFile(null, zip.getInputStream(entry).readAllBytes());
                if (dex.put(index, new Dex(file, entry.getCrc())) != null) throw new IOException("Duplicate " + name);
                for (var type : file.getClasses()) {
                    if (classes.put(type.getType(), type) != null) throw new IOException("Duplicate class " + type.getType());
                }
            }
        }
        if (classes.isEmpty()) throw new IOException("No classes in " + apk);
        for (int i = 0; i < dex.size(); i++) if (!dex.containsKey(i)) throw new IOException("Gap in dex numbering in " + apk);
    }

    // P/S profiles use type and method IDs. Metadata 002 uses class_def
    // indexes. Resolve each against its own APK before comparing the rules.
    private Set<Integer> read(ZipFile zip, String name, ArtProfileSerializer version, Set<String> rules) throws IOException {
        var entry = zip.getEntry(name);
        if (entry == null) throw new IOException(zip.getName() + " lacks " + name);
        byte[] data = zip.getInputStream(entry).readAllBytes();
        if (ArtProfileKt.readProfileVersion(new ByteArrayInputStream(data)) != version)
            throw new IOException(zip.getName() + " " + name + " expected " + version);
        var profile = ArtProfileKt.ArtProfile(new ByteArrayInputStream(data));
        var seen = new HashSet<Integer>();
        for (var item : profile.getProfileData().entrySet()) {
            var header = item.getKey();
            int index = header.getDexIndex();
            var source = dex.get(index);
            String where = zip.getName() + " " + name + " dex index " + index;
            if (source == null || !seen.add(index)) throw new IOException("Invalid " + where);
            var file = source.file();
            var counts = header.getHeader$unnamed();
            if (version != ArtProfileSerializer.METADATA_0_0_2 &&
                    (header.getDexChecksum() != source.crc() || counts.getMethodIds().getSize() != file.getMethodSection().size()))
                throw new IOException("Wrong dex checksum or method count in " + where);
            if (version != ArtProfileSerializer.V0_1_0_P && counts.getTypeIds().getSize() != file.getTypeSection().size())
                throw new IOException("Wrong dex type count in " + where);
            var values = item.getValue();
            for (int id : values.getTypeIndexes()) rules.add("type " + file.getTypeSection().get(id));
            for (int id : values.getClassIndexes()) rules.add("metadata " + file.getClassSection().get(id).getType());
            values.getMethods().forEach((id, method) -> {
                var flags = new StringBuilder();
                method.print(flags);
                rules.add("method " + flags + file.getMethodSection().get(id));
            });
        }
        return seen;
    }

    private Set<String> profile(String path, boolean embedded, ArtProfileSerializer version) throws IOException {
        try (var zip = new ZipFile(path)) {
            String base = embedded ? "assets/dexopt/baseline" : "primary";
            var rules = new TreeSet<String>();
            var indexes = read(zip, base + ".prof", version, rules);
            var metadata = read(zip, base + ".profm", ArtProfileSerializer.METADATA_0_0_2, rules);
            if (!indexes.equals(metadata) || rules.isEmpty()) throw new IOException("Missing profile data in " + path);
            return rules;
        }
    }

    private static int differences, shown;
    private static void difference(String text) {
        differences++;
        if (++shown <= 20) System.err.println(text);
    }

    private static void compareRules(String label, Set<String> expected, Set<String> actual) {
        shown = 0;
        for (String rule : expected) if (!actual.contains(rule)) difference(label + " missing " + rule);
        for (String rule : actual) if (!expected.contains(rule)) difference(label + " extra " + rule);
        System.out.println(label + " rules: expected " + expected.size() + ", actual " + actual.size());
    }

    private Set<String> profiles(String label, String apk, String p, String s) throws IOException {
        var embedded = profile(apk, true, ArtProfileSerializer.V0_1_0_P);
        if (!p.isEmpty()) compareRules(label + " API 28 .dm", embedded, profile(p, false, ArtProfileSerializer.V0_1_0_P));
        if (!s.isEmpty()) compareRules(label + " API 31 .dm", embedded, profile(s, false, ArtProfileSerializer.V0_1_5_S));
        return embedded;
    }

    private static final Pattern method = Pattern.compile("(?ms)^(\\.method [^\\n]+)\\n.*?^\\.end method$");

    // Report the actual signature and instruction, even when an earlier
    // method was added or removed. Keep fields and class annotations too.
    private static Map<String, String> parts(String code) {
        var result = new TreeMap<String, String>();
        var matcher = method.matcher(code);
        var rest = new StringBuilder();
        while (matcher.find()) {
            if (result.put(matcher.group(1), matcher.group()) != null)
                throw new IllegalArgumentException("Duplicate " + matcher.group(1));
            matcher.appendReplacement(rest, "");
        }
        result.put("class", matcher.appendTail(rest).toString().strip());
        return result;
    }

    private static void explain(String name, String a, String b) {
        var expected = parts(a);
        var actual = parts(b);
        for (var key : expected.keySet()) {
            var x = expected.get(key);
            var y = actual.remove(key);
            if (x.equals(y)) continue;
            if (y == null) {
                difference("Gradle only " + name + " " + key);
                continue;
            }
            var left = x.split("\n", -1);
            var right = y.split("\n", -1);
            int i = Arrays.mismatch(left, right);
            difference(name + " " + key + " first difference at smali line " + (i + 1)
                    + "\n Gradle: " + (i < left.length ? left[i] : "<end>")
                    + "\n Tandoor:   " + (i < right.length ? right[i] : "<end>"));
        }
        for (var key : actual.keySet()) difference("Tandoor only " + name + " " + key);
    }

    private static void compareCode(ReleaseParity gradle, ReleaseParity tandoor) throws IOException {
        shown = 0;
        int changed = 0;
        for (var name : gradle.classes.keySet()) {
            if (!tandoor.classes.containsKey(name)) {
                difference("Gradle only dex class " + name);
                changed++;
                continue;
            }
            var a = disassemble(gradle.classes.get(name));
            var b = disassemble(tandoor.classes.get(name));
            if (a.equals(b)) continue;
            int before = differences;
            explain(name, a, b);
            if (differences != before) changed++;
        }
        for (var name : tandoor.classes.keySet()) if (!gradle.classes.containsKey(name)) {
            difference("Tandoor only dex class " + name);
            changed++;
        }
        System.out.printf("Dex classes: Gradle %d, Tandoor %d, differing %d%n",
                gradle.classes.size(), tandoor.classes.size(), changed);
    }

    public static void main(String[] args) throws IOException {
        var gradle = new ReleaseParity(args[0]);
        var tandoor = new ReleaseParity(args[3]);
        compareRules("Tandoor vs Gradle baseline", gradle.profiles("Gradle", args[0], args[1], args[2]),
                tandoor.profiles("Tandoor", args[3], args[4], args[5]));
        compareCode(gradle, tandoor);
        if (differences > 0) throw new AssertionError(differences + " release differences (first 20 per check shown)");
    }
}
