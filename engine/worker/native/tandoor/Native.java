package tandoor;

import java.util.Map;

/** Bind only the debug D8 steps to the classes compiled into this image. */
public final class Native {
    public static void main(String[] args) throws Exception { Worker.main(args); }

    static Map<String, Worker.Step> steps() {
        return Map.of("ping", (i, o, l) -> { }, "dex", Dex::run,
                "dex-merge", Tools.step("tandoor.D8Tool$Merge", "d8"),
                "global-synthetics", Tools.step("tandoor.D8Tool$Globals", "d8"));
    }

    static Object make(String name) {
        return switch (name) {
            case "tandoor.D8Tool" -> new D8Tool();
            case "tandoor.D8Tool$Merge" -> new D8Tool.Merge();
            case "tandoor.D8Tool$Globals" -> new D8Tool.Globals();
            default -> throw new Worker.Failed("not a built-in D8 step");
        };
    }
}
