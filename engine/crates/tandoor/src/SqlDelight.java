import app.cash.sqldelight.core.SqlDelightEnvironment;
import app.cash.sqldelight.dialect.api.SqlDelightDialect;
import app.cash.sqldelight.gradle.SqlDelightCompilationUnitImpl;
import app.cash.sqldelight.gradle.SqlDelightDatabaseOptionsImpl;
import app.cash.sqldelight.gradle.SqlDelightSourceFolderImpl;
import java.io.File;
import java.util.*;

class SqlDelight {
    public static void main(String[] args) {
        var options = new SqlDelightDatabaseOptionsImpl(args[0], args[1], List.of(), false, false, false, true, Set.of());
        var folders = new LinkedHashSet<SqlDelightSourceFolderImpl>();
        var roots = new ArrayList<File>();
        for (int i = 6; i < args.length; i++) {
            var dir = new File(args[i]);
            folders.add(new SqlDelightSourceFolderImpl(dir, false));
            if (dir.isDirectory()) roots.add(dir);
        }
        var unit = new SqlDelightCompilationUnitImpl(args[2], folders, new File(args[3]));
        var dialect = ServiceLoader.load(SqlDelightDialect.class).findFirst().orElseThrow();
        var env = new SqlDelightEnvironment(options, unit, Boolean.parseBoolean(args[4]), dialect,
                args[5], Set.of(), roots, List.of());
        var result = env.generateSqlDelightFiles(line -> kotlin.Unit.INSTANCE);
        if (result instanceof SqlDelightEnvironment.CompilationStatus.Failure failure) {
            failure.getErrors().forEach(System.err::println);
            System.exit(1);
        }
    }
}
