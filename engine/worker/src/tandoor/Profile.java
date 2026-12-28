package tandoor;

import com.android.tools.profgen.*;
import java.io.*;
import java.nio.file.*;
import java.util.*;
import java.util.function.BiConsumer;

/**
 * The baseline profile: which classes and methods Android compiles when it installs the application.
 *
 * tool       jars of AGP, which has the compiler for profiles             rules      files with the rules, joined in this order (repeats)
 * classes    jars and folders with all classes: the rules with wildcards become one for each class and method in them, as R8 needs it (repeats); out: the file with these rules
 * dex        instead of `classes`: the folders with the dex files, in the order in which they are packed (repeats); out: a folder for baseline.prof and baseline.profm
 */
public final class Profile implements Tools.Run {
    // AGP 9.5 can read multiple logical dex files from a single container.
    // The starting index is zero-based and spans all the APK's inputs.
    private static void readDex(List<DexFile> dex, InputStream in) throws ReflectiveOperationException {
        try {
            var parse = DexFileParserKt.class.getMethod("parseDexFiles", InputStream.class, int.class);
            for (var file : (List<?>) parse.invoke(null, in, dex.size())) dex.add((DexFile) file);
        } catch (NoSuchMethodException legacy) {
            var parse = DexDataKt.class.getMethod("DexFile", InputStream.class, String.class);
            String name = dex.isEmpty() ? "classes.dex" : "classes" + (dex.size() + 1) + ".dex";
            dex.add((DexFile) parse.invoke(null, in, name));
        }
    }

    @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        var to = Path.of(Tools.one(in, "out")); var text = new StringBuilder(); for (var f : Tools.all(in, "rules")) { if (text.length() > 0) text.append('\n'); text.append(Files.readString(Path.of(f))); }
        var all = Files.createTempFile("profile", ".txt"); Diagnostics no = e -> { throw new Tools.No("the rules of the baseline profile have an error: " + e); };
        try {
            Files.writeString(all, text);
            if (in.containsKey("classes")) {
                var l = new ArrayList<String>(); for (var c : Tools.all(in, "classes")) { var p = Path.of(c); if (Files.isDirectory(p)) for (var n : ClassFiles.list(p)) l.add(c + ":" + n); else l.add(c); }
                Files.createDirectories(to.getParent()); ProfgenUtilsKt.expandWildcards(all.toString(), to.toString(), l, no); return;
            }
            var dex = new ArrayList<DexFile>();
            for (var d : Tools.all(in, "dex")) {
                var here = new TreeMap<Integer, Path>(); try (var s = Files.list(Path.of(d))) { for (var f : (Iterable<Path>) s::iterator) { var n = f.getFileName().toString(); if (n.startsWith("classes") && n.endsWith(".dex")) here.put(n.length() == 11 ? 1 : Integer.parseInt(n.substring(7, n.length() - 4)), f); } }
                for (var f : here.values()) try (var s = new BufferedInputStream(Files.newInputStream(f))) { readDex(dex, s); }
            }
            var rules = HumanReadableProfileKt.HumanReadableProfile(all.toFile(), no); if (rules == null) throw new Tools.No("the rules of the baseline profile cannot be read");
            var p = ArtProfileKt.ArtProfile(rules, ObfuscationMap.Companion.getEmpty(), dex, ""); Files.createDirectories(to);
            // Android 12+ uses the S format at install time. Keep the embedded
            // profile in P format for ProfileInstaller, as AGP does.
            for (var x : List.of(Map.entry("baseline.prof", ArtProfileSerializer.V0_1_0_P),
                    Map.entry("baseline.profm", ArtProfileSerializer.METADATA_0_0_2),
                    Map.entry("baseline-s.prof", ArtProfileSerializer.V0_1_5_S))) {
                var b = new ByteArrayOutputStream();
                p.save(b, x.getValue());
                Files.write(to.resolve(x.getKey()), b.toByteArray());
            }
        } finally { Files.deleteIfExists(all); }
    }
}
