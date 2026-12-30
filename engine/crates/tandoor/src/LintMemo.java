
/**
 * Lint's own answer to which method in a jar a Kotlin symbol stands for, asked once for each symbol. For every call in every
 * file lint 24.0 compares the symbol with all methods of that name again, which was a quarter of the work on a large app.
 *
 * <p>The answer depends on nothing but the symbol, the module that asks and the jars of the project, and none of them changes
 * while a report is made. The symbol of a function in a jar is one object as long as the compiler's session lives, so it is
 * compared by identity. The answers belong to the project and go with it.
 */
final class LintMemo implements org.jetbrains.uast.kotlin.internal.FirKotlinUastLibraryPsiProviderService {
    private record Question(Object symbol, Object module) {
        @Override public boolean equals(Object o) { return o instanceof Question q && q.symbol == symbol && q.module == module; }
        @Override public int hashCode() { return 31 * System.identityHashCode(symbol) + System.identityHashCode(module); }
    }
    private static final com.intellij.openapi.util.Key<java.util.concurrent.ConcurrentHashMap<Question, java.util.Optional<com.intellij.psi.PsiElement>>> KEY =
        com.intellij.openapi.util.Key.create("tandoor.lint.memo");
    private final org.jetbrains.uast.kotlin.internal.FirKotlinUastLibraryPsiProviderService lint;

    private LintMemo(org.jetbrains.uast.kotlin.internal.FirKotlinUastLibraryPsiProviderService lint) { this.lint = lint; }

    /**
     * Lint sets up what all its reports share with the first of them. An empty one does that before there are others.
     * Whatever is not as it was in lint 24.0 stays as it is.
     */
    static void install() {
        com.android.tools.lint.UastEnvironment.create(com.android.tools.lint.UastEnvironment.Configuration.create(false)).dispose();
        var service = org.jetbrains.uast.kotlin.internal.FirKotlinUastLibraryPsiProviderService.class;
        if (!(com.intellij.openapi.application.ApplicationManager.getApplication() instanceof com.intellij.mock.MockApplication application)) return;
        var lint = application.getService(service);
        if (lint == null || lint.getClass() != com.android.tools.lint.uast.DecompiledPsiDeclarationProvider.class) return;
        application.getPicoContainer().unregisterComponent(service.getName());
        application.registerService(service, new LintMemo(lint));
    }

    @Override public com.intellij.psi.PsiElement provide(org.jetbrains.kotlin.analysis.api.KaSession session,
            org.jetbrains.kotlin.analysis.api.symbols.KaSymbol symbol, org.jetbrains.kotlin.psi.KtElement context) {
        // For a property it matters whether the context reads or writes it.
        if (!(symbol instanceof org.jetbrains.kotlin.analysis.api.symbols.KaFunctionSymbol)
                || !(symbol instanceof org.jetbrains.kotlin.analysis.api.fir.symbols.KaFirSymbol<?> fir)) return lint.provide(session, symbol, context);
        var project = session.getContainingModule(symbol).getProject();
        var known = project.getUserData(KEY);
        if (known == null) {
            synchronized (project) {
                known = project.getUserData(KEY);
                if (known == null) project.putUserData(KEY, known = new java.util.concurrent.ConcurrentHashMap<>());
            }
        }
        var question = new Question(fir.getFirSymbol(), session.getUseSiteModule());
        var answer = known.get(question);
        // Not inside of the map: lint may ask for another symbol meanwhile.
        if (answer == null) known.put(question, answer = java.util.Optional.ofNullable(lint.provide(session, symbol, context)));
        return answer.orElse(null);
    }
}
