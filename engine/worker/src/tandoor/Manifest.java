package tandoor;

import com.android.manifmerger.*;
import com.android.manifmerger.ManifestMerger2.Invoker.Feature;
import com.android.utils.ILogger;
import com.android.utils.PositionXmlParser;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.function.BiConsumer;
import java.util.zip.ZipFile;

/**
 * Merges the manifests of a library with its own overlays, or of an application with those of everything it uses, as AGP's ManifestHelper does.
 *
 * tool        jars: manifest-merger, common, sdk-common, sdklib, guava, gson, kotlin-stdlib
 * kind        library or application
 * main        src/main/AndroidManifest.xml. A library may name a file that is not there: it then has an empty one, as in AGP
 * overlay     manifests of the variant, build type and flavors, the strongest first (repeats); files that are not there are left out by the caller
 * dep         application only: name, tab, manifest or .aar file, in the order in which Gradle lists the artifacts of the runtime class path (a consumer before what it uses):
 *             it decides the order of the elements and who wins (repeats). The name shows in messages
 * navigation  navigation.json files (repeats)
 * namespace; package: the application id, for a library its namespace; minSdk; targetSdk, maxSdk, compileSdk, versionCode, versionName: when set
 * debug, testOnly, profileable    true or false, application only
 * legacyJni   application, required there, `none` for that of tests: packaging.jniLibs.useLegacyPackaging, which AGP takes as minSdk < 23 when the build file does not say
 * localeConfig   the reference of the generated locale config, when there is one
 * placeholder name, tab, value (repeats)
 * feature     more features of the merger by their name there, for the switches in gradle.properties (repeats); -NAME takes away one that is on by default
 * featureName application only: it is the dynamic feature with this name, whose components must say so
 * forBase     with featureName: the same manifest as the application of the feature takes it in, where `namespace` is the package
 * out         the merged manifest        aaptOut   library: the same with ${placeholders} that aapt2 accepts        blame, report   when wanted
 *
 * Answer: wrote, for each file with new content.
 */
public final class Manifest implements Tools.Run {
    private static final String EMPTY = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n            <manifest xmlns:android=\"http://schemas.android.com/apk/res/android\"/>";
    private record Dep(String name, File file) implements ManifestProvider { public String getName() { return name; } public File getManifest() { return file; } }

    @Override public void run(Map<String, List<String>> in, BiConsumer<String, String> out, BiConsumer<String, String> log) throws Exception {
        var kind = Tools.one(in, "kind"); boolean app = kind.equals("application"); if (!app && !kind.equals("library")) throw new Tools.No("kind must be library or application, not " + kind);
        var main = new File(Tools.one(in, "main")); boolean empty = !main.isFile(); if (app && empty) throw new Tools.No("the application's manifest is not there: " + main);
        if (!app) for (var k : List.of("dep", "debug", "testOnly", "profileable", "legacyJni")) if (in.containsKey(k)) throw new Tools.No("'" + k + "' is for an application's manifest, not for a library's");
        if (app) Tools.one(in, "legacyJni");
        var tell = new Tell(log);
        var m = ManifestMerger2.newMerger(main, tell, app ? ManifestMerger2.MergeType.APPLICATION : ManifestMerger2.MergeType.LIBRARY);
        var values = new HashMap<String, Object>(); for (var p : Tools.all(in, "placeholder")) { var kv = pair(p, "placeholder"); values.put(kv[0], kv[1]); }
        m.setPlaceHolderValues(values).setNamespace(Tools.one(in, "namespace")).setGeneratedLocaleConfigAttribute(Tools.opt(in, "localeConfig", null));
        for (var o : Tools.all(in, "overlay")) m.addFlavorAndBuildTypeManifest(there(o));
        var deps = new ArrayList<ManifestProvider>(); for (var d : Tools.all(in, "dep")) { var kv = pair(d, "dep"); deps.add(new Dep(kv[0], there(kv[1]))); } m.addManifestProviders(deps);
        m.addNavigationJsons(Tools.all(in, "navigation").stream().map(Manifest::there).toList());
        var report = Tools.opt(in, "report", null); if (report != null) { Files.createDirectories(Path.of(report).toAbsolutePath().getParent()); m.setMergeReportFile(new File(report)); }

        var features = EnumSet.of(Feature.CHECK_IF_PACKAGE_IN_MAIN_MANIFEST, Feature.USES_SDK_IN_MANIFEST_LENIENT_HANDLING);
        if (app) { features.add(Feature.REMOVE_TOOLS_DECLARATIONS); features.add(Feature.VALIDATE_EXTRACT_NATIVE_LIBS_FROM_DEPENDENCIES); }
        var name = Tools.opt(in, "featureName", null); if (name != null) { m.setFeatureName(name); features.add(Feature.ADD_DYNAMIC_FEATURE_ATTRIBUTES); }
        if (Tools.on(in, "debug")) features.add(Feature.DEBUGGABLE);
        if (Tools.on(in, "testOnly")) features.add(Feature.TEST_ONLY);
        if (in.containsKey("aaptOut")) features.add(Feature.MAKE_AAPT_SAFE);
        for (var f : Tools.all(in, "feature")) try { if (f.startsWith("-")) features.remove(Feature.valueOf(f.substring(1))); else features.add(Feature.valueOf(f)); } catch (IllegalArgumentException e) { throw new Tools.No("this manifest merger knows no feature " + f); }
        m.withFeatures(features.toArray(Feature[]::new));

        var sdk = Tools.opt(in, "compileSdk", null);
        set(m, ManifestSystemProperty.Document.PACKAGE, Tools.opt(in, "package", null));
        var code = Tools.opt(in, "versionCode", null); if (code != null && Tools.num(in, "versionCode", null) > 0) set(m, ManifestSystemProperty.Manifest.VERSION_CODE, code);
        set(m, ManifestSystemProperty.Manifest.VERSION_NAME, Tools.opt(in, "versionName", null));
        set(m, ManifestSystemProperty.UsesSdk.MIN_SDK_VERSION, Tools.opt(in, "minSdk", null)); set(m, ManifestSystemProperty.UsesSdk.TARGET_SDK_VERSION, Tools.opt(in, "targetSdk", null)); set(m, ManifestSystemProperty.UsesSdk.MAX_SDK_VERSION, Tools.opt(in, "maxSdk", null));
        if (Tools.on(in, "profileable")) { set(m, ManifestSystemProperty.Profileable.SHELL, "true"); if (sdk != null && Tools.num(in, "compileSdk", null) >= 30) set(m, ManifestSystemProperty.Profileable.ENABLED, "true"); }
        if (Tools.on(in, "testOnly")) set(m, ManifestSystemProperty.Application.TEST_ONLY, "true");
        if (app && !Tools.one(in, "legacyJni").equals("none") && (sdk == null || Tools.num(in, "compileSdk", null) >= 23)) set(m, ManifestSystemProperty.Application.EXTRACT_NATIVE_LIBS, Tools.on(in, "legacyJni") ? "true" : "false");

        // Libraries' manifests are read from inside their .aar, so nobody has to unpack them for this.
        m.withFileStreamProvider(new ManifestMerger2.FileStreamProvider() {
            @Override protected InputStream getInputStream(File f) throws IOException {
                if (empty && f.equals(main)) return new ByteArrayInputStream(EMPTY.getBytes(StandardCharsets.UTF_8));
                if (!f.getName().endsWith(".aar")) return new BufferedInputStream(new FileInputStream(f));
                try (var z = new ZipFile(f)) { var e = z.getEntry("AndroidManifest.xml"); if (e == null) throw new IOException("no AndroidManifest.xml in " + f); return new ByteArrayInputStream(z.getInputStream(e).readAllBytes()); }
            }
        });
        MergingReport r;
        try { r = m.merge(); }
        catch (ManifestMerger2.MergeFailureException e) { Throwable c = e; while (c.getCause() != null) c = c.getCause(); throw new Tools.No("cannot merge the manifests into " + main + ": " + (c.getMessage() == null ? c : c.getMessage())); }
        if (!r.getResult().isSuccess()) for (var x : r.getLoggingRecords()) if (x.getSeverity() != MergingReport.Record.Severity.INFO) log.accept(x.getSeverity() == MergingReport.Record.Severity.ERROR ? "e" : "w", x.getSourceLocation().print(false) + ": " + x.getMessage());
        if (r.getResult().isError()) throw new Tools.No("the manifests cannot be merged into " + main);
        var merged = r.getMergedDocument(MergingReport.MergedManifestKind.MERGED);
        save(in, "out", merged, out); save(in, "aaptOut", r.isAaptSafeManifestUnchanged() ? merged : r.getMergedDocument(MergingReport.MergedManifestKind.AAPT_SAFE), out);
        if (in.containsKey("forBase")) save(in, "forBase", forBase(merged, Tools.one(in, "namespace")), out);
        if (in.containsKey("blame")) save(in, "blame", r.getMergedDocument(MergingReport.MergedManifestKind.BLAME), out);
    }

    /** As AGP's ProcessApplicationManifest writes the metadata of a feature: its minSdk and the features it needs do not hold for the application. */
    private static String forBase(String merged, String namespace) throws Exception {
        var doc = PositionXmlParser.parse(merged); var root = doc.getDocumentElement(); root.setAttribute("package", namespace);
        for (var tag : List.of("uses-sdk", "uses-split")) {
            var l = root.getElementsByTagName(tag); var all = new ArrayList<org.w3c.dom.Element>(); for (int i = 0; i < l.getLength(); i++) all.add((org.w3c.dom.Element) l.item(i));
            for (var e : all) if (tag.equals("uses-sdk")) e.removeAttributeNS("http://schemas.android.com/apk/res/android", "minSdkVersion"); else e.getParentNode().removeChild(e);
        }
        return XmlDocument.prettyPrint(doc);
    }

    private static void set(ManifestMerger2.Invoker m, ManifestSystemProperty p, String v) { if (v != null && !v.isEmpty()) m.setOverride(p, v); }
    private static String[] pair(String s, String what) { int t = s.indexOf('\t'); if (t < 0) throw new Tools.No("'" + what + "' needs a name, a tab and a value: " + s); return new String[] { s.substring(0, t), s.substring(t + 1) }; }
    private static File there(String p) { var f = new File(p); if (!f.isFile()) throw new Tools.No("a manifest to merge is not there: " + p); return f; }
    private static void save(Map<String, List<String>> in, String key, String text, BiConsumer<String, String> out) throws IOException {
        if (key.equals("out") || in.containsKey(key)) { var p = Tools.one(in, key); if (ClassFiles.write(Path.of(p), text.getBytes(StandardCharsets.UTF_8))) out.accept("wrote", p); }
    }
    /** The merger's own log repeats what is in its report, so only what it cannot put there is passed on. */
    private record Tell(BiConsumer<String, String> log) implements ILogger {
        public void error(Throwable t, String f, Object... a) { log.accept("e", (f == null ? "" : a.length == 0 ? f : String.format(f, a)) + (t == null ? "" : ": " + t)); }
        public void warning(String f, Object... a) { log.accept("w", a.length == 0 ? f : String.format(f, a)); }
        public void info(String f, Object... a) { }
        public void verbose(String f, Object... a) { }
    }
}
