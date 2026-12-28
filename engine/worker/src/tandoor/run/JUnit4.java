package tandoor.run;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.regex.Pattern;
import org.junit.experimental.categories.Category;
import org.junit.runner.*;
import org.junit.runner.manipulation.*;
import org.junit.runner.notification.*;

import static tandoor.run.Tests.*;

final class JUnit4 {
    public static void main(String[] args) { Tests.main(args, JUnit4::execute); }

    static void execute(List<String> classes, List<Pattern> only, Path xml) throws Exception {
        var cl = Thread.currentThread().getContextClassLoader();
        var incCats = loadCategories(includeCategories, cl);
        var excCats = loadCategories(excludeCategories, cl);
        for (var c : classes) run(c, only, incCats, excCats, xml);
    }

    private static List<Class<?>> loadCategories(List<String> names, ClassLoader cl) {
        var out = new ArrayList<Class<?>>(names.size());
        for (var n : names) {
            try { out.add(Class.forName(n, false, cl)); }
            catch (ClassNotFoundException e) { out.add(null); }
        }
        return out;
    }

    private static void run(String name, List<Pattern> only, List<Class<?>> incCats, List<Class<?>> excCats, Path xml) throws Exception {
        var cases = new ArrayList<Case>(); var stdout = new ByteArrayOutputStream(); var stderr = new ByteArrayOutputStream(); long start = System.currentTimeMillis(), t0 = System.nanoTime(); say("begin", name);
        System.setOut(new PrintStream(stdout, true, StandardCharsets.UTF_8)); System.setErr(new PrintStream(stderr, true, StandardCharsets.UTF_8));
        try {
            // Not started yet, as in Gradle: a class that cannot start is a failure of its tests, not of the run.
            var cls = Class.forName(name, false, Thread.currentThread().getContextClassLoader());
            var request = Request.aClass(cls); var runner = request.getRunner(); boolean some = true;
            boolean filtering = !only.isEmpty() || !includeTests.isEmpty() || !excludeTests.isEmpty()
                || !includeCategories.isEmpty() || !excludeCategories.isEmpty();
            if (filtering) try { new Pick(name, cls, only, incCats, excCats).apply(runner); } catch (NoTestsRemainException e) { some = false; }
            if (some) { var n = new RunNotifier(); n.addListener(new Watch(name, cases)); runner.run(n); }
        } catch (Throwable e) { add(cases, new Case(name, "initializationError", "failed", 0, message(e), trace(e))); }
        System.out.flush(); System.err.flush(); System.setOut(OUT); System.setErr(ERR); long ms = (System.nanoTime() - t0) / 1_000_000;
        if (!cases.isEmpty()) Files.writeString(xml.resolve("TEST-" + name + ".xml"), xml(name, cases, start, ms, stdout.toString(StandardCharsets.UTF_8), stderr.toString(StandardCharsets.UTF_8)));
        say("end", name, "" + ms);
    }

    private static final class Watch extends RunListener {
        private final String name; private final List<Case> cases; private final Map<Description, Long> began = new HashMap<>(); private final Map<Description, Failure> bad = new HashMap<>(); private final Set<Description> skipped = new HashSet<>();
        Watch(String name, List<Case> cases) { this.name = name; this.cases = cases; }
        @Override public synchronized void testStarted(Description d) { began.put(d, System.nanoTime()); }
        @Override public synchronized void testAssumptionFailure(Failure f) { if (began.containsKey(f.getDescription())) skipped.add(f.getDescription()); }
        @Override public synchronized void testFailure(Failure f) {
            var d = f.getDescription(); if (began.containsKey(d)) { bad.putIfAbsent(d, f); return; }
            put(d, "failed", 0, f);   // before or after all tests of the class
        }
        @Override public synchronized void testFinished(Description d) { long ms = (System.nanoTime() - began.remove(d)) / 1_000_000; var f = bad.remove(d); put(d, f != null ? "failed" : skipped.remove(d) ? "skipped" : "passed", ms, f); }
        @Override public synchronized void testIgnored(Description d) { if (d.isSuite()) { if (d.getChildren().isEmpty()) put(d, "skipped", 0, null); else d.getChildren().forEach(this::testIgnored); } else put(d, "skipped", 0, null); }
        private void put(Description d, String how, long ms, Failure f) {
            var c = d.getClassName() == null ? name : d.getClassName(); var m = d.getMethodName() == null ? f == null ? d.getDisplayName() : "initializationError" : d.getMethodName();
            add(cases, new Case(c, m, how, ms, f == null ? "" : message(f.getException()), f == null ? "" : trace(f.getException())));
        }
    }
    private static final class Pick extends Filter {
        private final String name; private final Class<?> rootClass; private final List<Pattern> only;
        private final List<Class<?>> incCats, excCats;
        Pick(String name, Class<?> rootClass, List<Pattern> only, List<Class<?>> incCats, List<Class<?>> excCats) {
            this.name = name; this.rootClass = rootClass; this.only = only; this.incCats = incCats; this.excCats = excCats;
        }
        @Override public boolean shouldRun(Description d) {
            if (!d.isTest()) { for (var c : d.getChildren()) if (shouldRun(c)) return true; return false; }
            var c = d.getClassName() == null ? name : d.getClassName(); var m = d.getMethodName() == null ? "" : d.getMethodName();
            if (!nameAllowed(only, c, m)) return false;
            if (!includeCategories.isEmpty() || !excludeCategories.isEmpty()) {
                var found = categoriesOf(d, rootClass);
                if (!includeCategories.isEmpty() && !hasCategory(found, incCats)) return false;
                if (!excludeCategories.isEmpty() && hasCategory(found, excCats)) return false;
            }
            return true;
        }
        @Override public String describe() { return "the tests asked for"; }
    }
    private static Set<Class<?>> categoriesOf(Description d, Class<?> rootClass) {
        var out = new HashSet<Class<?>>();
        var onMethod = d.getAnnotation(Category.class);
        if (onMethod != null) Collections.addAll(out, onMethod.value());
        var tc = d.getTestClass() != null ? d.getTestClass() : rootClass;
        for (var c = tc; c != null && c != Object.class; c = c.getSuperclass()) {
            var onClass = c.getDeclaredAnnotation(Category.class);
            if (onClass != null) Collections.addAll(out, onClass.value());
        }
        return out;
    }
    private static boolean hasCategory(Set<Class<?>> found, List<Class<?>> wanted) {
        for (var w : wanted) {
            if (w == null) continue;
            for (var f : found) if (w.isAssignableFrom(f)) return true;
        }
        return false;
    }
}
