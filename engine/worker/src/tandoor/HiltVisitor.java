package tandoor;

import com.android.build.api.instrumentation.ClassContext;
import dagger.hilt.android.plugin.transform.AndroidEntryPointClassVisitor;
import org.objectweb.asm.ClassVisitor;

/** Gives a class marked AndroidEntryPoint or HiltAndroidApp its generated superclass. Only compiled for projects that use Hilt. */
public final class HiltVisitor implements AsmChange.Visitor {
    @Override public boolean wants(String name) { return true; }
    @Override public ClassVisitor on(int api, ClassVisitor to, ClassContext c) { return new AndroidEntryPointClassVisitor(api, to, c); }
}
