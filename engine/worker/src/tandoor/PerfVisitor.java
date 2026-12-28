package tandoor;

import com.android.build.api.instrumentation.ClassContext;
import com.google.firebase.perf.plugin.instrumentation.*;
import org.objectweb.asm.ClassVisitor;

/** Wraps network calls and AddTrace methods for Firebase Performance. Only compiled for projects that use it. */
public final class PerfVisitor implements AsmChange.Visitor {
    @Override public boolean wants(String name) { return Instrument.isClassInstrumentable(name); }
    @Override public ClassVisitor on(int api, ClassVisitor to, ClassContext c) { return new InstrumentationVisitor(api, to, new InstrumentationConfigFactory().newClassDataBasedInstrumentationConfig(c)); }
}
