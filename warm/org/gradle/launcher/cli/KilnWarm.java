package org.gradle.launcher.cli; // next to Gradle's own command line code, whose parts are package-private

import java.io.*;
import java.lang.invoke.MethodType;
import java.lang.reflect.*;
import java.nio.file.*;
import java.util.*;
import java.util.function.Consumer;
import org.gradle.api.internal.StartParameterInternal;
import org.gradle.api.internal.file.FileCollectionFactory;
import org.gradle.api.logging.configuration.*;
import org.gradle.cache.FileLockReleasedSignal;
import org.gradle.cache.internal.locklistener.*;
import org.gradle.cli.CommandLineParser;
import org.gradle.initialization.layout.BuildLayoutFactory;
import org.gradle.internal.buildprocess.BuildProcessState;
import org.gradle.internal.concurrent.ExecutorFactory;
import org.gradle.internal.installation.CurrentGradleInstallation;
import org.gradle.internal.instrumentation.agent.*;
import org.gradle.internal.logging.*;
import org.gradle.internal.logging.services.LoggingServiceRegistry;
import org.gradle.internal.nativeintegration.services.NativeServices;
import org.gradle.internal.service.ServiceRegistry;
import org.gradle.launcher.exec.*;

/**
 * One Java process that runs Gradle builds, like Gradle's daemon, but that can be saved to disk while it is warm and brought back on another machine.
 * Arguments: a folder, how often to build before saving, and the Gradle user home. The folder holds "args" (a Gradle argument per line), "props" (system properties, name=value) and "env" (the names of the variables the build gets). They are read again after the process was brought back.
 * It is compiled against the Gradle that the project uses. If that fails for some version, Kiln starts Gradle the normal way.
 */
public class KilnWarm {
  private static ServiceRegistry logging, basic;
  private static LoggingManagerInternal manager;
  private static BuildProcessState state;
  private static Path home;

  public static void main(String[] a) {
    try { go(a); } catch (Throwable e) { System.err.println("kiln-warm: error: " + e); e.printStackTrace(); end(4); } // threads of Gradle would keep the process alive
  }

  private static void go(String[] a) throws Exception {
    Path dir = Path.of(a[0]); home = Path.of(a[2]).toAbsolutePath().normalize(); Set<Path> top = lying(); Properties clean = copy(System.getProperties());
    logging = LoggingServiceRegistry.newCommandLineProcessLogging();
    manager = logging.get(LoggingManagerFactory.class).createLoggingManager(); manager.start();
    NativeServices.initializeOnDaemon(new File(a[2]), NativeServices.NativeServicesMode.fromSystemProperties());
    for (Method m : LoggingManagerInternal.class.getMethods()) // from 9.4 on it also wants to know about Unicode
      if (m.getName().equals("attachProcessConsole")) { m.setAccessible(true); m.invoke(manager, m.getParameterCount() == 1 ? new Object[] {ConsoleOutput.Plain} : new Object[] {ConsoleOutput.Plain, m.getParameterTypes()[1].getEnumConstants()[0]}); break; }
    basic = new DefaultCommandLineActionFactory().createBasicGlobalServices(logging);
    Path graph = dir.resolveSibling("graph.json"); Object same = Files.getLastModifiedTime(graph);
    long begin = System.nanoTime();
    for (int i = 0, n = Integer.parseInt(a[1]); i < n && (i < 5 || System.nanoTime() - begin < 120e9); i++) {
      long t = System.nanoTime(); int code = build(dir, clean);
      System.err.printf("kiln-warm: build %d took %.2f s%n", i + 1, (System.nanoTime() - t) / 1e9);
      if (code != 0) end(code);
      if (!same.equals(Files.getLastModifiedTime(graph))) { System.err.println("kiln-warm: error: Gradle did not reuse the setup"); end(3); }
      letGo(); tidy(top); takeUp(); // every round meets what the first build on another machine meets: files Gradle has not seen, and caches it has to open
    }
    letGo(); System.gc(); Thread.sleep(200); // only once: Java takes compiled code that nothing has used during a few collections for dead, and drops it
    forget();
    Class.forName("jdk.crac.Core").getMethod("checkpointRestore").invoke(null); // the process ends here, and goes on here on the other machine
    takeUp(); int code = build(dir, clean);
    Thread close = new Thread(() -> { try { state.close(); } catch (Throwable e) { System.err.println("kiln-warm: while closing: " + e); } }); // the build is over, so this cannot change its result
    close.setDaemon(true); close.start(); close.join(15000); end(code);
  }

  private static void end(int code) {
    try { if (manager != null) { logging.get(LoggingOutputInternal.class).flush(); manager.stop(); } } catch (Throwable e) { System.err.println("kiln-warm: " + e); } // Gradle hands its lines on in batches
    System.out.flush(); System.err.flush(); Runtime.getRuntime().halt(code);
  }

  private static int build(Path dir, Properties clean) throws Exception {
    Properties p = copy(clean);
    for (String l : Files.readAllLines(dir.resolve("props"))) if (l.indexOf('=') > 0) p.setProperty(l.substring(0, l.indexOf('=')), l.substring(l.indexOf('=') + 1));
    System.setProperties(p); environment(Files.readString(dir.resolve("env")));
    org.gradle.internal.deprecation.DeprecationLogger.reset(); org.gradle.util.internal.IncubationLogger.reset(); // as the daemon does before each build
    CurrentGradleInstallation here = CurrentGradleInstallation.locate();
    BuildEnvironmentConfigurationConverter converter = new BuildEnvironmentConfigurationConverter(new BuildLayoutFactory(), basic.get(FileCollectionFactory.class));
    BuildActionsFactory factory = make(BuildActionsFactory.class, logging, basic, here); CommandLineParser parser = new CommandLineParser();
    converter.configure(parser); factory.configureCommandLineParser(parser);
    Parameters all = converter.convertParameters(parser.parse(Files.readAllLines(dir.resolve("args"))), new File(System.getProperty("user.dir")));
    StartParameterInternal start = all.getStartParameter(); var jvm = all.getDaemonParameters();
    Properties now = new Properties(); now.putAll(jvm.getEffectiveSystemProperties()); System.setProperties(now);
    if (state == null) {
      state = make(BuildProcessState.class, true, AgentStatus.of(true), here, org.gradle.internal.classpath.ClassPath.EMPTY, Collections.emptySet(), Arrays.asList(logging, NativeServices.getInstance()), new ServiceRegistry[] {logging, NativeServices.getInstance()});
      state.getServices().get(AgentInitializer.class).maybeConfigureInstrumentationAgent();
    }
    ServiceRegistry g = state.getServices(); manager.setLevelInternal(start.getLogLevel());
    @SuppressWarnings({"unchecked", "rawtypes"}) BuildActionExecutor<BuildActionParameters, org.gradle.internal.daemon.client.execution.ClientBuildRequestContext> executor =
        (BuildActionExecutor) make(Class.forName("org.gradle.tooling.internal.provider.RunInProcess"), g.get(BuildExecutor.class));
    BuildActionParameters params = (BuildActionParameters) method(BuildActionsFactory.class, "createBuildActionParameters", org.gradle.StartParameter.class, jvm.getClass()).invoke(factory, start, jvm);
    var client = (org.gradle.configuration.GradleLauncherMetaData) method(BuildActionsFactory.class, "clientMetaData").invoke(factory);
    Files.writeString(dir.resolve("up"), ""); // from now on a failure is the build's own: Kiln must not start Gradle once more
    try {
      make(RunBuildAction.class, executor, start, client, System.currentTimeMillis(), params, g, logging.get(org.gradle.internal.logging.events.OutputEventListener.class), (org.gradle.internal.concurrent.Stoppable) () -> { }).run(); return 0;
    } catch (org.gradle.initialization.ReportedException e) { // Gradle has printed what went wrong
      return 1;
    }
  }

  /** The build gets the variables of this machine and no others. Java adds the new ones when a process is brought back, but keeps the old ones. */
  private static void environment(String names) {
    Map<String, String> has = System.getenv(), want = new HashMap<>();
    for (String n : names.split("\0")) if (!n.isEmpty()) { String v = has.get("KILN_ENV_" + n); if (v == null) v = has.get(n); if (v == null) throw new IllegalStateException("the variable " + n + " is missing"); want.put(n, v); }
    NativeServices.getInstance().get(org.gradle.internal.nativeintegration.ProcessEnvironment.class).maybeSetEnvironment(want);
    if (!System.getenv().equals(want)) throw new IllegalStateException("the environment could not be set");
  }

  /** The saved process keeps no variable, so that none can be left over on the other machine. */
  private static void forget() throws Exception { Map<?, ?> e = System.getenv(); ((Map<?, ?>) field(e, "m").get(e)).clear(); }

  /** Lets go of what belongs to this machine. Gradle's caches are handed over the way they are when another process asks for them, so Gradle looks at the files again before it trusts what it remembers. */
  private static void letGo() throws Exception {
    Object h = state.getServices().get(FileLockContentionHandler.class); Map<?, ?> held = (Map<?, ?>) field(h, "contendedActions").get(h);
    for (Object a : new ArrayList<>(held.values())) { @SuppressWarnings("unchecked") Consumer<FileLockReleasedSignal> c = (Consumer<FileLockReleasedSignal>) field(a, "action").get(a); c.accept(() -> { }); }
    for (int i = 0; i < 1000 && !held.isEmpty(); i++) Thread.sleep(10); // a cache that is still being written is let go when that is done
    if (!held.isEmpty()) throw new IllegalStateException(held.size() + " of Gradle's caches are still in use");
    ((DefaultFileLockContentionHandler) h).stop();
  }

  private static void takeUp() throws Exception {
    Object h = state.getServices().get(FileLockContentionHandler.class);
    Object fresh = new DefaultFileLockContentionHandler((ExecutorFactory) field(h, "executorFactory").get(h), (InetAddressProvider) field(h, "inetAddressProvider").get(h));
    field(h, "communicator").set(h, field(fresh, "communicator").get(fresh)); field(h, "fileLockRequestListener").set(h, null); field(h, "unlockActionExecutor").set(h, null); field(h, "stopped").set(h, false);
  }

  /** What is in the root of the project, and in its .gradle. A build leaves folders such as build/ there. A clean checkout does not have them, and Gradle counts that as a change. */
  private static Set<Path> lying() throws IOException {
    Set<Path> r = new HashSet<>();
    for (String d : home.startsWith(Path.of(".gradle").toAbsolutePath()) ? new String[] {""} : new String[] {"", ".gradle"}) { String[] n = new File(d.isEmpty() ? "." : d).list(); if (n != null) for (String x : n) r.add(Path.of(d, x)); }
    return r;
  }

  private static void tidy(Set<Path> top) throws IOException {
    for (Path n : lying()) if (!top.contains(n) && !home.startsWith(n.toAbsolutePath())) try (var w = Files.walk(n)) { for (Path q : (Iterable<Path>) w.sorted(Comparator.reverseOrder())::iterator) Files.delete(q); }
  }

  private static Properties copy(Properties p) { Properties r = new Properties(); r.putAll(p); return r; }
  private static Method method(Class<?> c, String n, Class<?>... p) throws Exception { Method m = c.getDeclaredMethod(n, p); m.setAccessible(true); return m; }
  /** Calls the constructor with the parts it asks for: which parts these are differs between Gradle's versions. */
  private static <T> T make(Class<T> c, Object... parts) throws Exception {
    Constructor<?> k = c.getDeclaredConstructors()[0]; k.setAccessible(true); List<Object> left = new ArrayList<>(Arrays.asList(parts)), args = new ArrayList<>();
    for (Class<?> t : k.getParameterTypes()) {
      Class<?> w = MethodType.methodType(t).wrap().returnType(); Object o = left.stream().filter(w::isInstance).findFirst().orElseThrow(() -> new NoSuchMethodException(c.getName() + " wants a " + t.getName()));
      left.removeIf(x -> x == o); args.add(o);
    }
    try { return c.cast(k.newInstance(args.toArray())); } catch (InvocationTargetException e) { throw e.getCause() instanceof Exception x ? x : e; }
  }
  private static Field field(Object o, String n) throws Exception { for (Class<?> c = o.getClass(); c != null; c = c.getSuperclass()) try { Field f = c.getDeclaredField(n); f.setAccessible(true); return f; } catch (NoSuchFieldException e) { } throw new NoSuchFieldException(o.getClass().getName() + "." + n); }
}
