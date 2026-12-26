#!/usr/bin/env python3
"""Model KotlinConf's Android AboutLibraries task. Print its Gradle input check when run."""
from hashlib import sha256
import json

# AboutLibraries 15.3.0, AGP 9.3.3 and Kotlin 2.5.0. Recheck the model if
# the applied plugins, configuration, Android target or classpaths change.
INPUTS = ("app/shared/build.gradle.kts", "build.gradle.kts", "settings.gradle.kts",
          "gradle/releases.gradle.kts", "gradle/libs.versions.toml", "gradle.properties",
          "gradle/wrapper/gradle-wrapper.properties")
REVIEWED = "c8853b868156da36c89504d9ed44b312ef77382e538ea4003da2de53167f1b39"
VARIANT = "androidMain"
CLASSPATHS = ("androidCompileClasspath", "androidRuntimeClasspath")


def resource(variant, classpaths):
    # BaseAboutLibrariesTask.configure removes each suffix and compares the
    # remainder with the AGP variant, not the KMP target. Only the no-input
    # case can be serialized without collecting Maven metadata and licenses.
    selected = [name for name in classpaths if name in
                (variant + "CompileClasspath", variant + "RuntimeClasspath")]
    if selected:
        raise ValueError(f"AboutLibraries requires dependency collection for {selected}")
    return json.dumps({"libraries": [], "licenses": {}}, separators=(",", ":")).encode()


def android_index(root):
    inputs = b"\0".join((root / name).read_bytes() for name in INPUTS)
    if sha256(inputs).hexdigest() != REVIEWED:
        raise ValueError("KotlinConf AboutLibraries inputs changed. Recheck the Android task model.")
    return resource(VARIANT, CLASSPATHS)


# Only the reference build runs this script. Observe a task already in the
# graph without adding tasks, resolving dependencies or reading build outputs.
def gradle_check():
    return f"""if (gradle.parent != null) return
gradle.taskGraph.whenReady {{ graph ->
    def task = graph.allTasks.find {{ it.path == ':app:shared:prepareLibraryDefinitionsAndroidMain' }}
    assert task != null
    assert task.class.name == 'com.mikepenz.aboutlibraries.plugin.AboutLibrariesTask_Decorated'
    assert task.variant.get() == '{VARIANT}'
    def names = task.project.configurations.names.findAll {{
        it.startsWith('android') && (it.endsWith('CompileClasspath') || it.endsWith('RuntimeClasspath'))
    }}.toList().sort()
    assert names == {json.dumps(CLASSPATHS)}
    assert !task.collectAll.get() && task.filterVariants.get().isEmpty()
    assert !task.configPath.present
    assert !task.includeMetaData.get() && !task.prettyPrint.get() && task.excludeFields.get().isEmpty()
    assert task.'getConfigurationNames$com_mikepenz_aboutlibraries_plugin_plugin'().get().isEmpty()
    println 'Verified AboutLibraries Android variant, classpaths and export settings.'
}}"""


if __name__ == "__main__":
    print(gradle_check())
