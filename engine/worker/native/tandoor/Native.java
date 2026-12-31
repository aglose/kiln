package tandoor;

import java.util.Map;

/**
 * The worker's steps with D8 and R8, for GraalVM's native image: compiled ahead of time together with one version of R8, so nothing has to warm up.
 * It speaks the same protocol as {@link Worker}, from the same classes. Changes by plugins (Hilt, Firebase, JaCoCo) need classes that the project
 * brings, so requests with them belong to the JVM, and the engine sends them there.
 */
public final class Native {
    public static void main(String[] a) throws Exception {
        Tools.BUILT_IN.putAll(Map.of("tandoor.D8Tool", D8Tool::new, "tandoor.D8Tool$Merge", D8Tool.Merge::new, "tandoor.D8Tool$Globals", D8Tool.Globals::new, "tandoor.D8Tool$L8", D8Tool.L8::new,
                "tandoor.R8Tool", R8Tool::new, "tandoor.R8Tool$Whole", R8Tool.Whole::new, "tandoor.R8Tool$Desugared", R8Tool.Desugared::new));
        Worker.serve(Map.of("ping", (i, o, l) -> { }, "dex", (i, o, l) -> Dex.run(i, o, l), "dex-merge", Tools.step("tandoor.D8Tool$Merge", "d8"), "global-synthetics", Tools.step("tandoor.D8Tool$Globals", "d8"),
                "l8", Tools.step("tandoor.D8Tool$L8", "d8"), "shrink", (i, o, l) -> Shrink.run(i, o, l), "l8-classes", Tools.step("tandoor.R8Tool$Whole", "d8"), "l8-shrink", Tools.step("tandoor.R8Tool$Desugared", "d8")));
    }
}
