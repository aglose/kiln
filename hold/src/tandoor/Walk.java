package tandoor;
import java.lang.reflect.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicReference;

/** Finds every value in the tasks that Gradle reads lazily and then freezes, remembers it as it was before the first run, and puts it back. */
public final class Walk {
  private static final class Slot { final Object o; final Field[] f; final Object[] v; Slot(Object o, Field[] f) throws Exception { this.o = o; this.f = f; v = new Object[f.length]; for (int i = 0; i < f.length; i++) v[i] = f[i].get(o); } }
  private final List<Slot> slots = new ArrayList<>();
  private final List<Object[]> calcs = new ArrayList<>(); // container, calculator, leaseRegistry, context
  private final List<AtomicReference<?>> refs = new ArrayList<>(); // value-source instances, made anew each time
  private final Set<Object> seen = Collections.newSetFromMap(new IdentityHashMap<>());
  private final ArrayDeque<Object> todo = new ArrayDeque<>();
  private static final ConcurrentHashMap<Class<?>, Field[]> FIELDS = new ConcurrentHashMap<>();
  private static final ConcurrentHashMap<Class<?>, Integer> KIND = new ConcurrentHashMap<>();
  public int properties, fileCollections, valueSources, artifactCollections, lazies, taskFields, unreadable; public int containers; public long visited; public final Map<String, Integer> byType = new HashMap<>();
  private static Constructor<?> calcState;

  private static final String[] STOP = {"org.gradle.api.Project", "org.gradle.api.invocation.Gradle", "org.gradle.api.initialization.Settings", "org.gradle.internal.service.ServiceLookup",
    "org.gradle.api.artifacts.Configuration", "org.gradle.api.artifacts.ConfigurationContainer", "org.gradle.api.tasks.TaskContainer", "org.slf4j.Logger", "org.gradle.execution.plan.Node",
    "org.gradle.api.services.BuildService", "org.gradle.internal.operations.BuildOperationRunner", "org.gradle.internal.resources.ResourceLock", "org.gradle.api.internal.tasks.TaskStateInternal",
    "org.gradle.internal.work.WorkerLeaseService", "org.gradle.internal.logging.LoggingManagerInternal", "org.gradle.internal.build.BuildState", "org.gradle.api.artifacts.dsl.DependencyHandler",
    "org.gradle.internal.event.ListenerManager", "org.gradle.internal.model.ModelContainer", "org.gradle.api.internal.artifacts.ivyservice.resolveengine.artifact.ResolvedArtifactSet"};
  private static final Set<String> TASK_BASE_KEEP = Set.of("actions", "onlyIfSpec", "taskInputs", "taskOutputs", "timeout", "reasonsNotToTrackState", "taskLocalState", "taskDestroyables", "taskRequiredServices");
  static final int SKIP = 0, PLAIN = 1, PROPERTY = 2, FILES = 3, VALUE_SOURCE = 4, ARTIFACTS = 5, LAZY = 6, COLL = 7, MAP = 8, ARRAY = 9, TASK = 10, REF = 11;

  private static boolean isA(Class<?> c, String name) { for (Class<?> k = c; k != null; k = k.getSuperclass()) { if (k.getName().equals(name)) return true; for (Class<?> i : k.getInterfaces()) if (isA(i, name)) return true; } return false; }
  private static int kind(Class<?> c) {
    if (c.isPrimitive() || c.isEnum() || c == String.class || Number.class.isAssignableFrom(c) || c == Boolean.class || c == Character.class || c == Class.class || java.io.File.class.isAssignableFrom(c) || ClassLoader.class.isAssignableFrom(c) || Thread.class.isAssignableFrom(c)) return SKIP;
    if (c.isArray()) return c.getComponentType().isPrimitive() ? SKIP : ARRAY;
    if (isA(c, "org.gradle.api.internal.provider.AbstractProperty")) return PROPERTY;
    if (isA(c, "org.gradle.api.internal.file.collections.DefaultConfigurableFileCollection")) return FILES;
    if (c.getName().endsWith("DefaultValueSourceProviderFactory$LazilyObtainedValue")) return VALUE_SOURCE;
    if (c.getName().endsWith("configurations.DefaultArtifactCollection")) return ARTIFACTS;
    if (c.getName().equals("kotlin.SynchronizedLazyImpl") || c.getName().equals("kotlin.UnsafeLazyImpl")) return LAZY;
    for (String s : STOP) if (isA(c, s)) return SKIP;
    if (isA(c, "org.gradle.api.internal.AbstractTask")) return TASK;
    if (Map.class.isAssignableFrom(c)) return MAP;
    if (Collection.class.isAssignableFrom(c)) return isA(c, "org.gradle.api.DomainObjectCollection") ? SKIP : COLL;
    if (c == AtomicReference.class || c == Optional.class) return REF;
    String n = c.getName(); if (n.startsWith("java.") || n.startsWith("javax.") || n.startsWith("jdk.") || n.startsWith("sun.")) return SKIP;
    return PLAIN;
  }
  private static final ClassValue<ConcurrentHashMap<String, Field>> BY_NAME = new ClassValue<>() { protected ConcurrentHashMap<String, Field> computeValue(Class<?> c) { return new ConcurrentHashMap<>(); } };
  private static Field field(Class<?> c, String n) throws NoSuchFieldException { ConcurrentHashMap<String, Field> m = BY_NAME.get(c); Field f = m.get(n); if (f == null) m.put(n, f = find(c, n)); return f; }
  private static Field find(Class<?> c, String n) throws NoSuchFieldException { for (Class<?> k = c; k != null; k = k.getSuperclass()) try { Field f = k.getDeclaredField(n); f.setAccessible(true); return f; } catch (NoSuchFieldException e) { } throw new NoSuchFieldException(c.getName() + "." + n); }
  private Field[] fields(Class<?> c) {
    return FIELDS.computeIfAbsent(c, k0 -> { List<Field> out = new ArrayList<>(); boolean task = isA(c, "org.gradle.api.internal.AbstractTask");
      for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) for (Field f : k.getDeclaredFields()) {
        if (Modifier.isStatic(f.getModifiers()) || f.getType().isPrimitive() || f.getType() == String.class) continue;
        if (task && k.getName().startsWith("org.gradle.api.") && (k.getName().endsWith(".AbstractTask") || k.getName().endsWith(".DefaultTask")) && !TASK_BASE_KEEP.contains(f.getName())) continue;
        try { f.setAccessible(true); out.add(f); } catch (RuntimeException e) { unreadable++; } }
      return out.toArray(new Field[0]); });
  }
  private void push(Object o) { if (o == null) return; Class<?> c = o.getClass(); Integer k = KIND.get(c); if (k == null) KIND.put(c, k = kind(c)); if (k != SKIP && seen.add(o)) todo.add(o); }
  private void calc(Object container) throws Exception {
    Object st = field(container.getClass(), "calculationState").get(container); if (st == null) return; // already worked out while configuring: Gradle would keep it too
    if (calcState == null) { calcState = st.getClass().getDeclaredConstructors()[0]; calcState.setAccessible(true); }
    calcs.add(new Object[]{container, field(st.getClass(), "supplier").get(st), field(st.getClass(), "projectLeaseRegistry").get(st), field(st.getClass(), "defaultContext").get(st)}); push(calcs.get(calcs.size() - 1)[1]);
  }
  private void flags(Object state) throws Exception { if (!state.getClass().getName().endsWith("NonFinalizedValue")) return; // one byte of flags in newer versions, separate true/false fields in older ones
    List<Field> own = new ArrayList<>(); for (Field f : state.getClass().getDeclaredFields()) if (!Modifier.isStatic(f.getModifiers()) && !Modifier.isFinal(f.getModifiers())) { f.setAccessible(true); own.add(f); }
    slots.add(new Slot(state, own.toArray(new Field[0]))); }
  /** Also remember this container's recipe, so that it is worked out again for each request. */
  public void addContainer(Object container) throws Exception { calc(container); containers++; }
  /** Remembers everything reachable from these tasks. Only reads fields; runs no project code. */
  public void capture(Collection<?> tasks) throws Exception {
    for (Object t : tasks) push(t);
    while (!todo.isEmpty()) { Object o = todo.poll(); Class<?> c = o.getClass(); visited++; if (System.getProperty("hold.types") != null) byType.merge(c.getName(), 1, Integer::sum);
      try { switch (KIND.get(c)) {
        case PROPERTY: { slots.add(new Slot(o, new Field[]{field(c, "state"), field(c, "value")})); flags(field(c, "state").get(o)); properties++; push(field(c, "value").get(o)); push(field(c, "state").get(o)); break; }
        case FILES: { slots.add(new Slot(o, new Field[]{field(c, "valueState"), field(c, "value")})); flags(field(c, "valueState").get(o)); fileCollections++; push(field(c, "value").get(o)); push(field(c, "valueState").get(o)); break; }
        case VALUE_SOURCE: { boolean old = true; for (Field f : c.getDeclaredFields()) if (f.getName().equals("sourceRef")) old = false;
          if (old) { slots.add(new Slot(o, new Field[]{field(c, "parameters"), field(c, "value")})); valueSources++; push(field(c, "parameters").get(o)); break; } // up to 8.8 or so the answer is a plain field
          slots.add(new Slot(o, new Field[]{field(c, "parameters")})); valueSources++; refs.add((AtomicReference<?>) field(c, "sourceRef").get(o)); push(field(c, "parameters").get(o)); calc(field(c, "value").get(o)); break; }
        case ARTIFACTS: { artifactCollections++; calc(field(c, "result").get(o)); break; }
        case LAZY: { slots.add(new Slot(o, new Field[]{field(c, "initializer"), field(c, "_value")})); lazies++; push(field(c, "initializer").get(o)); push(field(c, "_value").get(o)); break; }
        case COLL: for (Object x : ((Collection<?>) o).toArray()) push(x); break;
        case MAP: for (Map.Entry<?, ?> e : new ArrayList<>(((Map<?, ?>) o).entrySet())) { push(e.getKey()); push(e.getValue()); } break;
        case ARRAY: for (Object x : (Object[]) o) push(x); break;
        case REF: push(o instanceof Optional ? ((Optional<?>) o).orElse(null) : ((AtomicReference<?>) o).get()); break;
        case TASK: { // a task's own ordinary fields too: with a fresh build they would start at their configured value
          List<Field> own = new ArrayList<>(); for (Field f : fields(c)) if (!Modifier.isFinal(f.getModifiers()) && !f.getDeclaringClass().getName().startsWith("org.gradle.api.")) own.add(f);
          if (!own.isEmpty()) { slots.add(new Slot(o, own.toArray(new Field[0]))); taskFields += own.size(); } } // and fall through to look inside
        default: for (Field f : fields(c)) push(f.get(o));
      } } catch (Exception | LinkageError e) { unreadable++; } }
    seen.clear();
  }
  /** Every file under a folder, leaving out build output and tool folders. */
  public static Set<String> files(java.io.File root) throws java.io.IOException {
    Set<String> out = Collections.synchronizedSet(new HashSet<>()); Set<String> skip = Set.of(".git", ".gradle", "build", "node_modules", ".kotlin");
    java.nio.file.Files.walkFileTree(root.toPath(), new java.nio.file.SimpleFileVisitor<java.nio.file.Path>() {
      @Override public java.nio.file.FileVisitResult preVisitDirectory(java.nio.file.Path d, java.nio.file.attribute.BasicFileAttributes a) { return skip.contains(String.valueOf(d.getFileName())) ? java.nio.file.FileVisitResult.SKIP_SUBTREE : java.nio.file.FileVisitResult.CONTINUE; }
      @Override public java.nio.file.FileVisitResult visitFile(java.nio.file.Path f, java.nio.file.attribute.BasicFileAttributes a) { out.add(f.toString()); return java.nio.file.FileVisitResult.CONTINUE; }
      @Override public java.nio.file.FileVisitResult visitFileFailed(java.nio.file.Path f, java.io.IOException e) { return java.nio.file.FileVisitResult.CONTINUE; } });
    return out; }
  private static boolean same(Object a, Object b) { return a == b || (a instanceof Byte || a instanceof Boolean) && a.equals(b); }
  /** Puts back whatever a run has frozen since. Returns how many values that was. */
  public int restore() throws Exception { int n = 0;
    for (Slot s : slots) for (int i = 0; i < s.f.length; i++) if (!same(s.f[i].get(s.o), s.v[i])) { s.f[i].set(s.o, s.v[i]); n++; }
    for (Object[] k : calcs) if (field(k[0].getClass(), "calculationState").get(k[0]) == null) { reset(k[0], k[1], k[2], k[3]); n++; }
    for (AtomicReference<?> r : refs) r.set(null);
    return n; }
  public static void reset(Object container, Object calculator, Object leases, Object ctx) throws Exception {
    if (calcState == null) { calcState = Class.forName("org.gradle.internal.model.CalculatedValueContainer$CalculationState", true, container.getClass().getClassLoader()).getDeclaredConstructors()[0]; calcState.setAccessible(true); }
    field(container.getClass(), "calculationState").set(container, calcState.getParameterCount() == 4 ? calcState.newInstance(field(container.getClass(), "displayName").get(container), calculator, leases, ctx) : calcState.newInstance(calculator, leases, ctx)); field(container.getClass(), "result").set(container, null); }
  public String toString() { return "visited " + visited + ", properties " + properties + ", file collections " + fileCollections + ", value sources " + valueSources + ", artifact collections " + artifactCollections + ", lazies " + lazies + ", task fields " + taskFields + ", transform parameters " + containers + ", unreadable " + unreadable; }
}
