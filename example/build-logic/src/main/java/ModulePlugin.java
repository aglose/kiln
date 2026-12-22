import org.gradle.api.Plugin;
import org.gradle.api.Project;
import org.gradle.api.plugins.JavaPluginExtension;

/** What every module of the example shares. */
public class ModulePlugin implements Plugin<Project> {
    public void apply(Project p) {
        p.getPluginManager().apply("java-library");
        p.getExtensions().getByType(JavaPluginExtension.class).setSourceCompatibility("17");
        p.getDependencies().add("testImplementation", "junit:junit:4.13.2");
    }
}
