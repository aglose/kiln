package tandoor;

import app.cash.paparazzi.gradle.instrumentation.ResourcesCompatVisitorFactory;
import com.android.build.api.instrumentation.ClassContext;
import org.objectweb.asm.ClassVisitor;

/** Lets ResourcesCompat load fonts from folders that are not named res/. Only compiled for projects that use Paparazzi. */
public final class PaparazziVisitor implements AsmChange.Visitor {
    @Override public boolean wants(String name) { return name.equals("androidx/core/content/res/ResourcesCompat"); }
    @Override public ClassVisitor on(int api, ClassVisitor to, ClassContext c) { return new ResourcesCompatVisitorFactory.ResourcesCompatTransform(to); }
}
