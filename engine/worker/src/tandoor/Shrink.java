package tandoor;

import java.io.IOException;
import java.nio.file.*;
import java.util.*;
import tandoor.Worker.*;

/**
 * A whole application through R8: shrinks, optimizes, renames, and makes the dex files, in one go. The settings are AGP's (runR8).
 *
 * app        folders with the application's own classes (repeats) in         folders with the classes of its modules (repeats)
 * lib        jars with the classes of libraries, and the classes R (repeats)
 * hilt, perf, jacoco, tool, classpath, boot   see Transform; hilt is not for libraries, the others are for all
 * d8, minSdk, desugarLib, library, threads    see Dex
 * rules      files with keep rules, as name, tab, file: the name shows in messages (repeats)        rule   a rule by itself (repeats)
 * java       a jar with the files that are no classes, which R8 may rename along with the classes   javaOut   the same after R8
 * profile    the rules of the baseline profile, for the classes before R8        profileOut   the same for the classes after R8
 * startup    rules of a startup profile, for the order of the classes in the dex files
 * res        the linked resources in aapt2's proto format, to shrink them too    resOut       what is left of them
 * resKeep    XML files that may say `tools:keep` (repeats)
 * lenient    true: a class that is kept keeps its constructor without parameters, android.r8.strictFullModeForKeepRules=false
 * compat     true: ProGuard's looser reading of rules, android.enableR8.fullMode=false        optimizeRes   false for android.r8.optimizedResourceShrinking=false
 * split      the name of a dynamic feature (repeats); its dex files go to features/NAME/dex below `reports`, and its other files to features/NAME/java.jar
 * splitIn    name, tab, a folder or jar with classes that only this feature has (repeats)        splitJava   name, tab, its jar with files that are no classes
 * out        folder for the dex files        reports   folder for mapping.txt, seeds.txt, usage.txt, configuration.txt, resources.txt, missing_rules.txt
 */
final class Shrink {
    static void run(Msg in, Msg out, Log log) throws Exception { Tools.step(() -> { go(in, out, log); return null; }); }
    private static void go(Msg in, Msg out, Log log) throws Exception {
        int threads = Tools.num(in.m, "threads", "1"); var classes = new ArrayList<Tools.Input>(); var from = new HashMap<String, String>();
        for (var part : List.of("app", "in", "lib")) {
            var q = new Msg(); q.m.putAll(in.m); if (part.equals("lib")) q.m.remove("hilt"); if (part.equals("app")) q.m.put("together", List.of("true")); var how = Transform.changes(q);
            // R8 reads the jars itself unless something changes their classes.
            if (part.equals("lib") && how.isEmpty()) continue;
            for (var f : in.all(part).stream().map(Path::of).toList()) try (var all = new ClassFiles(List.of(f))) {
                Tools.ordered(threads, all, c -> new Tools.Input(c.path(), Transform.apply(how, c.path(), c.bytes().get()), f.toString()), c -> {
                    var other = from.put(c.path(), c.from()); if (other != null) throw new Failed("the class " + c.path() + " is there twice, in " + other + " and in " + c.from()); classes.add(c);
                });
            }
            if (part.equals("lib")) in.m.remove("lib");
        }
        var r8 = Tools.make(Tools.Dexer.class, "tandoor.R8Tool", in.all("d8"), null);
        Tools.with(r8.getClass().getClassLoader(), "R8", () -> r8.dex(in.m, classes, null, out::put, log::line));
    }
}
