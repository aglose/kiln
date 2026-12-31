
/** A benchmark of repeated UAST queries, installed only for known SDK 24.0. */
final class CallResolution implements org.jetbrains.uast.kotlin.FirKotlinUastResolveProviderService {
    private static final boolean VERIFY = Boolean.getBoolean("verify.calls");
    private static final java.util.concurrent.atomic.LongAdder asked = new java.util.concurrent.atomic.LongAdder();
    private static final java.util.concurrent.atomic.LongAdder hits = new java.util.concurrent.atomic.LongAdder();
    private static final java.util.concurrent.atomic.LongAdder mismatches = new java.util.concurrent.atomic.LongAdder();
    private record Memo(org.jetbrains.kotlin.psi.KtElement site, long revision, com.intellij.psi.PsiMethod target) {}
    private static final com.intellij.openapi.util.Key<Memo> KEY = com.intellij.openapi.util.Key.create("tandoor.call");
    private final org.jetbrains.uast.kotlin.BaseKotlinUastResolveProviderService original;

    private CallResolution(org.jetbrains.uast.kotlin.BaseKotlinUastResolveProviderService original) {
        this.original = original;
    }

    static void install(com.intellij.mock.MockApplication app) {
        var service = org.jetbrains.uast.kotlin.BaseKotlinUastResolveProviderService.class;
        var provider = app.getService(service);
        if (provider == null || provider.getClass() != org.jetbrains.uast.kotlin.internal.FirCliKotlinUastResolveProviderService.class)
            throw new IllegalStateException();
        app.getPicoContainer().unregisterComponent(service.getName());
        app.registerService(service, new CallResolution(provider));
    }

    @Override public com.intellij.psi.PsiMethod resolveCall(org.jetbrains.kotlin.psi.KtElement site) {
        if (VERIFY) asked.increment();
        var previous = site.getUserData(KEY);
        var revision = site.getManager().getModificationTracker().getModificationCount();
        if (previous != null && previous.site == site && previous.revision == revision && previous.target.isValid() && site.isValid()) {
            if (!VERIFY) return previous.target;
            hits.increment();
            var actual = original.resolveCall(site);
            if (actual != previous.target) mismatches.increment();
            return actual;
        }
        var answer = original.resolveCall(site);
        // Synthetic UAST methods, including reified calls, can differ between lookups.
        if (answer instanceof com.intellij.psi.impl.compiled.ClsMethodImpl)
            site.putUserData(KEY, new Memo(site, revision, answer));
        return answer;
    }

    static void done() throws Exception {
        if (VERIFY) java.nio.file.Files.writeString(java.nio.file.Path.of(System.getProperty("call.stats")),
            asked.sum()+" "+hits.sum()+" "+mismatches.sum());
    }
}
