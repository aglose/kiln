package tandoor;

import java.util.Map;

/** A separate image with only the whole-application shrink entry point. */
public final class Native {
    public static void main(String[] args) throws Exception { Worker.main(args); }

    static Map<String, Worker.Step> steps() {
        return Map.of("ping", (i, o, l) -> { }, "shrink", Shrink::run);
    }

    static Object make(String name) {
        if ("tandoor.R8Tool".equals(name)) return new R8Tool();
        throw new Worker.Failed("not a built-in R8 step");
    }
}
