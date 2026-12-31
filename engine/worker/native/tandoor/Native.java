package tandoor;

import java.util.Map;

/** Only full debug dex conversions. Plugin transforms and shrinking use the ordinary JVM worker. */
public final class Native {
    public static void main(String[] a) throws Exception {
        Tools.BUILT_IN.putAll(Map.of("tandoor.D8Tool", D8Tool::new,
                "tandoor.D8Tool$Merge", D8Tool.Merge::new, "tandoor.D8Tool$Globals", D8Tool.Globals::new));
        Worker.serve(Map.of("ping", (i, o, l) -> { }, "dex", Dex::run,
                "dex-merge", Tools.step("tandoor.D8Tool$Merge", "d8"),
                "global-synthetics", Tools.step("tandoor.D8Tool$Globals", "d8")));
    }
}
