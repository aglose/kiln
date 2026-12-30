#!/usr/bin/env python3
"""A Compose app's desktop tests with Gradle and with Tandoor: the same tests, the same results, the same pictures.

The app has what KMP apps have there: jvm("desktop"), a source folder that desktop shares with iOS, resources, UI tests in a
folder of their own, a test task with several forks and system properties, and a desktop application that uses it all.
Needs JDK 21 and GRADLE. Takes no Android SDK. Run on Linux it also proves that no screen is needed.
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from xml.etree import ElementTree

from compose_import import REPOSITORIES
from kmp import TANDOOR, tandoor, write

KOTLIN, COMPOSE = "2.5.0", "1.13.0"
SCREENS = 6
PLUGINS = "\n".join(f"    id '{p}' version '{v}' apply false" for p, v in (
    ("org.jetbrains.kotlin.multiplatform", KOTLIN), ("org.jetbrains.kotlin.jvm", KOTLIN),
    ("org.jetbrains.kotlin.plugin.compose", KOTLIN), ("org.jetbrains.compose", COMPOSE)))


def project(root, gradle):
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    write(root, "settings.gradle", f"""pluginManagement {{ repositories {{ {REPOSITORIES}; gradlePluginPortal() }} }}
dependencyResolutionManagement {{ repositories {{ {REPOSITORIES} }} }}
rootProject.name = 'desktop-fixture'
include ':ui', ':app', ':desktopApp'
""")
    write(root, "gradle.properties", "org.jetbrains.compose.hot.reload.disable=true\n")
    write(root, "build.gradle", f"plugins {{\n{PLUGINS}\n}}\n")
    kmp = """plugins { id 'org.jetbrains.kotlin.multiplatform'; id 'org.jetbrains.kotlin.plugin.compose'; id 'org.jetbrains.compose' }
"""
    write(root, "ui/build.gradle", kmp + f"""kotlin {{
    jvm('desktop')
    sourceSets.commonMain.dependencies {{
        api 'org.jetbrains.compose.foundation:foundation:{COMPOSE}'
        api 'org.jetbrains.compose.components:components-resources:{COMPOSE}'
    }}
    sourceSets.commonTest.dependencies {{ implementation 'org.jetbrains.kotlin:kotlin-test' }}
    sourceSets.desktopMain.kotlin.srcDir 'src/skiaMain/kotlin'
}}
compose.resources {{ packageOfResClass = 'sample.res'; publicResClass = true }}
""")
    write(root, "app/build.gradle", kmp + f"""def arm = System.getProperty('os.arch') in ['aarch64', 'arm64']
def machine = (System.getProperty('os.name').toLowerCase().contains('mac') ? 'macos-' : 'linux-') + (arm ? 'arm64' : 'x64')
kotlin {{
    jvm('desktop')
    sourceSets.commonMain.dependencies {{ api project(':ui') }}
    sourceSets.desktopTest.kotlin.srcDir 'src/uiTest/kotlin'
    sourceSets.desktopTest.dependencies {{
        implementation 'org.jetbrains.kotlin:kotlin-test-junit'
        implementation 'org.jetbrains.compose.ui:ui-test-junit4:{COMPOSE}'
        implementation "org.jetbrains.compose.desktop:desktop-jvm-$machine:{COMPOSE}"
    }}
}}
compose.resources {{ generateResClass = never }}
tasks.named('desktopTest') {{
    maxParallelForks = 2
    maxHeapSize = '700m'
    systemProperty 'sample.pictures', layout.buildDirectory.dir('pictures').get().asFile.path
    systemProperty 'java.awt.headless', 'true'
}}
""")
    write(root, "desktopApp/build.gradle", """plugins { id 'org.jetbrains.kotlin.jvm'; id 'org.jetbrains.kotlin.plugin.compose'; id 'org.jetbrains.compose' }
dependencies { implementation project(':app') }
compose.desktop { application { mainClass = 'sample.desktop.MainKt' } }
""")
    write(root, "ui/src/commonMain/composeResources/values/strings.xml",
          '<resources><string name="hello">Hello from a resource</string></resources>')
    write(root, "ui/src/commonMain/kotlin/Screen.kt", """package sample
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import org.jetbrains.compose.resources.stringResource
import sample.res.*
expect fun renderer(): String
@Composable fun Screen(number: Int) {
    var taps by remember { mutableIntStateOf(0) }
    Column(Modifier.size(200.dp).background(Color(0xFF000000 or (number * 0x202020L)))) {
        BasicText(stringResource(Res.string.hello))
        Box(Modifier.size(60.dp).background(if (taps % 2 == 0) Color.Red else Color.Green).testTag("box").clickable { taps++ })
        BasicText("tapped $taps", Modifier.testTag("count"))
    }
}
""")
    # Drawn with Skia, which the desktop target shares with iOS through a source folder.
    write(root, "ui/src/skiaMain/kotlin/Renderer.kt", """package sample
actual fun renderer(): String = org.jetbrains.skia.Color.makeRGB(1, 2, 3).toString(16)
""")
    write(root, "ui/src/commonTest/kotlin/RendererTest.kt", """package sample
import kotlin.test.*
class RendererTest { @Test fun drawsWithSkia() = assertEquals("-fefdfd", renderer()) }
""")
    write(root, "app/src/commonMain/kotlin/App.kt", """package sample
import androidx.compose.runtime.Composable
@Composable fun App() = Screen(1)
""")
    write(root, "app/src/desktopTest/kotlin/Pictures.kt", """package sample
import androidx.compose.ui.graphics.toAwtImage
import androidx.compose.ui.test.*
import java.io.File
import javax.imageio.ImageIO
@OptIn(ExperimentalTestApi::class)
fun ComposeUiTest.picture(name: String) {
    val file = File(System.getProperty("sample.pictures"), "$name.png")
    file.parentFile.mkdirs()
    ImageIO.write(onRoot().captureToImage().toAwtImage(), "png", file)
}
""")
    for i in range(SCREENS):
        write(root, f"app/src/uiTest/kotlin/Screen{i}UiTest.kt", f"""package sample
import androidx.compose.ui.test.*
import kotlin.test.*
@OptIn(ExperimentalTestApi::class)
class Screen{i}UiTest {{
    @Test fun aTapIsCountedAndDrawn() = runComposeUiTest {{
        setContent {{ Screen({i}) }}
        waitUntil {{ onAllNodesWithText("Hello from a resource").fetchSemanticsNodes().isNotEmpty() }}
        picture("screen{i}/before")
        onNodeWithTag("box").performClick()
        onNodeWithTag("count").assertTextEquals("tapped 1")
        picture("screen{i}/after")
    }}
    @Ignore @Test fun notYet(): Unit = fail("ignored tests do not run")
}}
""")
    write(root, "desktopApp/src/main/kotlin/Main.kt", """package sample.desktop
import androidx.compose.ui.window.singleWindowApplication
import sample.App
fun main() = singleWindowApplication { App() }
""")


def cases(folder):
    out = []
    for report in folder.glob("*.xml"):
        for case in ElementTree.parse(report).iter("testcase"):
            how = next((k for k in ("failure", "error", "skipped") if case.find(k) is not None), "passed")
            out.append((case.get("classname"), case.get("name").removesuffix("[desktop]"), how))
    assert len(out) == len(set(out)), out
    return sorted(out)


def pictures(folder):
    return {str(f.relative_to(folder)): hashlib.sha256(f.read_bytes()).hexdigest() for f in folder.rglob("*.png")}


def classes(folder):
    return sorted(str(f.relative_to(folder)) for f in folder.rglob("*.class"))


def check(root, gradle):
    project(root, gradle)
    subprocess.run([str(root / "gradlew"), "-q", "desktopTest", ":desktopApp:compileKotlin"], cwd=root, check=True)
    build = root / "app/build"
    expected = {m: cases(root / m / "build/test-results/desktopTest") for m in ("ui", "app")}
    drawn = pictures(build / "pictures")
    assert len(expected["app"]) == 2 * SCREENS and len(drawn) == 2 * SCREENS and len(set(drawn.values())) == 2 * SCREENS, (expected, drawn)
    app = classes(root / "desktopApp/build/classes/kotlin/main")
    shutil.rmtree(build / "pictures")

    result = tandoor(root, "import")
    assert not result["gaps"], result
    xdl = (root / "app/tandoor.xdl").read_text()
    for part in ("parallelForks 2", 'heap "700m"', '"sample.pictures": "build/pictures"', '"java.awt.headless": "true"'):
        assert part in xdl, (part, xdl)
    tests = tandoor(root, "test", "--target", "jvm", "--locked")
    assert (tests["passed"], tests["failed"], tests["skipped"]) == (SCREENS + 1, 0, SCREENS), tests
    ours = {m["module"].strip(":"): cases(Path(m["xml"])) for m in tests["modules"]}
    assert ours == expected, (ours, expected)
    assert pictures(build / "pictures") == drawn, "The pictures differ from Gradle's"
    jar = tandoor(root, "build", ":desktopApp", "--locked")["jar"]
    assert [n for n in subprocess.run(["jar", "tf", jar], text=True, capture_output=True, check=True).stdout.split() if n.endswith(".class")] and app

    # Nothing changed, so nothing runs. A test that no longer holds fails, and only its class.
    assert all(m["same"] for m in tandoor(root, "test", "--target", "jvm", "--locked")["modules"])
    source = root / "ui/src/commonMain/kotlin/Screen.kt"
    source.write_text(source.read_text().replace("tapped $taps", "touched $taps"))
    broken = tandoor(root, "test", ":app", "--target", "jvm", "--locked", ok=False)
    assert broken["failed"] == SCREENS and "tapped 1" in broken["failures"][0]["message"], broken

    # What the task does by itself, Tandoor cannot know.
    script = root / "app/build.gradle"
    script.write_text(script.read_text().replace("maxParallelForks = 2", "maxParallelForks = 2; doFirst { delete 'x' }"))
    for f in [*root.rglob("tandoor.xdl"), *root.rglob("tandoor.lock")]:
        f.unlink()
    refused = subprocess.run([TANDOOR, "import", "--json"], cwd=root, text=True, capture_output=True)
    assert refused.returncode and "KMP JVM test addedActions" in refused.stdout, refused.stdout


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        try:
            check(root, os.environ["GRADLE"])
            print(f"Desktop tests, results and {2 * SCREENS} pictures match Gradle")
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
