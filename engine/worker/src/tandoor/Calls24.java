package tandoor;

import java.nio.file.*;
import java.util.*;
import org.jetbrains.kotlin.buildtools.api.*;
import org.jetbrains.kotlin.buildtools.api.jvm.*;
import org.jetbrains.kotlin.buildtools.api.jvm.operations.*;
import tandoor.Worker.*;

/** What of Kotlin's Build Tools API looks different since Kotlin 2.4. The engine takes the file that fits. */
final class Calls {
    static JvmCompilationOperation compile(KotlinToolchains kt, Msg in, Path dest, List<String> args, Names names) throws Exception {
        var op = JvmPlatformToolchain.from(kt).jvmCompilationOperationBuilder(in.paths("source"), dest);
        op.getCompilerArguments().applyArgumentStrings(args);
        if (in.m.containsKey("ic")) {
            var ic = Path.of(in.one("ic")); var known = in.one("changes").equals("known");
            var modified = in.files("modified");
            modified.addAll(in.files("alias-witness"));
            var o = op.snapshotBasedIcConfigurationBuilder(ic, known ? new SourcesChanges.Known(modified, in.files("removed")) : SourcesChanges.Unknown.INSTANCE, in.paths("snapshot"), ic.resolve("libs.bin"));
            // The paired flag and fragment mapping isolate shared declarations
            // from platform classes on Kotlin 2.5's incremental classpath.
            if (in.on("common-ic")) {
                if (!args.contains("-Xuse-metadata-on-incremental-classpath") || args.stream().noneMatch(a -> a.startsWith("-Xfragments=")))
                    throw new IllegalArgumentException("common source IC requires fragment metadata");
                // Kotlin 2.3.20 and 2.3.21 have builders but not this type, and
                // compile this file too. Only Kotlin 2.5 gets here.
                var base = "org.jetbrains.kotlin.buildtools.api.BaseIncrementalCompilationConfiguration";
                var option = Class.forName(base).getField("UNSAFE_INCREMENTAL_COMPILATION_FOR_MULTIPLATFORM").get(null);
                Class.forName(base + "$Builder").getMethod("set", Class.forName(base + "$Option"), Object.class).invoke(o, option, true);
            }
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.ROOT_PROJECT_DIR, Path.of(in.one("root")));
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.MODULE_BUILD_DIR, Path.of(in.one("module-out")));
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.KEEP_IC_CACHES_IN_MEMORY, true);
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.PRECISE_JAVA_TRACKING, true);
            // A failed compile leaves the old classes, so the next one can still be incremental.
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.BACKUP_CLASSES, known);
            o.set(JvmSnapshotBasedIncrementalCompilationConfiguration.ASSURED_NO_CLASSPATH_SNAPSHOT_CHANGES, known && in.on("libs-same"));
            op.set(JvmCompilationOperation.INCREMENTAL_COMPILATION, o.build());
        }
        if (names != null) op.set(JvmCompilationOperation.LOOKUP_TRACKER, names);
        return op.build();
    }
    static JvmClasspathSnapshottingOperation snapshot(KotlinToolchains kt, Msg in) {
        var op = JvmPlatformToolchain.from(kt).classpathSnapshottingOperationBuilder(Path.of(in.one("entry")));
        op.set(JvmClasspathSnapshottingOperation.GRANULARITY, in.on("members") ? ClassSnapshotGranularity.CLASS_MEMBER_LEVEL : ClassSnapshotGranularity.CLASS_LEVEL);
        op.set(JvmClasspathSnapshottingOperation.PARSE_INLINED_LOCAL_CLASSES, true);
        return op.build();
    }
}
