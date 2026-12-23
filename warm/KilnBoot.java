import java.io.File;
import java.util.*;

/** Starts KilnWarm the way Gradle's own ProcessBootstrap starts its daemon: all of Gradle in one class loader. Arguments: Gradle's folder, the folder with KilnWarm's classes, KilnWarm's arguments. */
public class KilnBoot {
  public static void main(String[] a) throws Exception {
    List<File> files = new ArrayList<>(List.of(new File(a[1])));
    File[] jars = new File(a[0], "lib").listFiles((d, n) -> n.endsWith(".jar")); Arrays.sort(jars); files.addAll(Arrays.asList(jars));
    Object path = Class.forName("org.gradle.internal.classpath.DefaultClassPath").getMethod("of", Iterable.class).invoke(null, files);
    ClassLoader loader = (ClassLoader) Class.forName("org.gradle.internal.classloader.VisitableURLClassLoader")
        .getMethod("fromClassPath", String.class, ClassLoader.class, Class.forName("org.gradle.internal.classpath.ClassPath")).invoke(null, "ant-and-gradle-loader", ClassLoader.getPlatformClassLoader(), path);
    Thread.currentThread().setContextClassLoader(loader);
    loader.loadClass("org.gradle.launcher.cli.KilnWarm").getMethod("main", String[].class).invoke(null, (Object) Arrays.copyOfRange(a, 2, a.length));
  }
}
