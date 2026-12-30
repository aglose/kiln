package tandoor.run;

import java.nio.file.*;
import java.util.*;
import java.util.regex.Pattern;
import org.junit.platform.engine.*;
import org.junit.platform.engine.discovery.ClassNameFilter;
import org.junit.platform.engine.discovery.DiscoverySelectors;
import org.junit.platform.engine.support.descriptor.*;
import org.junit.platform.launcher.*;
import org.junit.platform.launcher.core.*;
import static tandoor.run.Tests.*;

/** Let each engine discover its tests, including inherited, nested and dynamic ones. */
final class Platform implements TestExecutionListener {
    private final Map<String, List<Case>> cases = new LinkedHashMap<>();
    private final Map<String, Long> began = new HashMap<>();
    private TestPlan plan;

    public static void main(String[] args) {
        Tests.main(args, (inputs, only, xml) -> execute(inputs, only, xml, args.length == 1 ? "" : args[1]));
    }

    static void execute(List<String> inputs, List<Pattern> only, Path xml, String mode) throws Exception {
        // A class at a time, because another process may take the next.
        if (mode.equals("claim")) { each(inputs, name -> execute(List.of(name), only, xml, "batch")); return; }
        var request = LauncherDiscoveryRequestBuilder.request();
        if (!skippedClasses.isEmpty()) {
            request.filters((ClassNameFilter) name -> FilterResult.includedIf(!skippedClasses.contains(name)));
        }
        if (mode.equals("batch")) {
            for (var name : inputs) request.selectors(DiscoverySelectors.selectClass(name));
        } else {
            var roots = new LinkedHashSet<Path>();
            for (var f : inputs) roots.add(Path.of(f));
            request.selectors(DiscoverySelectors.selectClasspathRoots(roots));
        }
        if (!includeTags.isEmpty()) request.filters(TagFilter.includeTags(includeTags));
        if (!excludeTags.isEmpty()) request.filters(TagFilter.excludeTags(excludeTags));
        if (!only.isEmpty() || !includeTests.isEmpty() || !excludeTests.isEmpty()) request.filters((PostDiscoveryFilter) d -> {
            var source = d.getSource().orElse(null);
            if (source instanceof MethodSource m) {
                return FilterResult.includedIf(nameAllowed(only, m.getClassName(), m.getMethodName()));
            }
            if (d.isTest() && source instanceof ClassSource c) {
                return FilterResult.includedIf(nameAllowed(only, c.getClassName(), ""));
            }
            return FilterResult.included("container");
        });
        if (mode.equals("discover")) {
            // Keep nested classes and dynamic tests with their top-level container.
            var plan = LauncherFactory.create().discover(request.build());
            var names = new TreeSet<String>();
            for (var root : plan.getRoots()) for (var child : plan.getChildren(root)) {
                if (!(child.getSource().orElse(null) instanceof ClassSource c))
                    throw new IllegalStateException("forkEvery needs a class-based JUnit engine: " + child.getUniqueId());
                names.add(c.getClassName());
            }
            for (var name : names) to.write(name + "\n");
            return;
        }
        var listener = new Platform();
        long start = System.currentTimeMillis();
        LauncherFactory.create().execute(request.build(), listener);
        for (var e : listener.cases.entrySet()) {
            var tests = e.getValue();
            Files.writeString(report(xml, e.getKey()),
                xml(e.getKey(), tests, start, tests.stream().mapToLong(Case::ms).sum(), "", ""));
        }
    }

    @Override public void testPlanExecutionStarted(TestPlan plan) { this.plan = plan; }
    @Override public synchronized void executionStarted(TestIdentifier id) { began.put(id.getUniqueId(), System.nanoTime()); }
    @Override public synchronized void executionSkipped(TestIdentifier id, String why) {
        if (id.isTest()) record(id, "skipped", null);
        else for (var child : plan.getChildren(id)) executionSkipped(child, why);
    }
    @Override public synchronized void executionFinished(TestIdentifier id, TestExecutionResult result) {
        if (id.isTest() || result.getStatus() == TestExecutionResult.Status.FAILED) {
            var how = switch (result.getStatus()) { case FAILED -> "failed"; case ABORTED -> "skipped"; case SUCCESSFUL -> "passed"; };
            record(id, how, result.getThrowable().orElse(null));
        }
        began.remove(id.getUniqueId());
    }

    private void record(TestIdentifier id, String how, Throwable failure) {
        String cls = "JUnitPlatform";
        for (var at = id; at != null; at = plan.getParent(at).orElse(null)) {
            var source = at.getSource().orElse(null);
            if (source instanceof MethodSource m) { cls = m.getClassName(); break; }
            if (source instanceof ClassSource c) { cls = c.getClassName(); break; }
        }
        Long start = began.get(id.getUniqueId());
        long ms = start == null ? 0 : (System.nanoTime() - start) / 1_000_000;
        add(cases.computeIfAbsent(cls, k -> new ArrayList<>()), new Case(cls, id.getDisplayName(), how, ms,
            failure == null ? "" : message(failure), failure == null ? "" : trace(failure)));
    }
}
