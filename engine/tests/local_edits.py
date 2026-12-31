"""Deterministic editing sessions for the hosted local race. No build commands here."""
from dataclasses import dataclass
import subprocess


@dataclass(frozen=True)
class Project:
    module: str
    middle: str
    low: str
    test_dir: str
    test_module: str
    test_task: str
    variant: str = "debug"

    @property
    def app(self):
        return self.module[1:].replace(":", "/")


PROJECTS = {
    "kotlinconf": Project(":app:androidApp", "app/shared", "core", "app/androidApp", ":app:androidApp", "testDebugUnitTest"),
    "homesafe": Project(":androidApp", "shared", "core-model", "core-model", ":core-model", "testAndroidHostTest"),
    "duckduckgo": Project(":app", "duckchat/duckchat-impl", "common/common-utils",
                          "settings/settings-api", ":settings-api", "testDebugUnitTest", "playDebug"),
}
LEVELS = ("app", "middle", "low")
# Changing the defaulted parameter's JVM type changes the call site too. A different
# type every round keeps both build caches from having the answer before the edit.
TYPES = ("Int", "Long", "Float", "Double", "Short", "Byte", "Boolean")
CASES = ("restart", "unchanged", "app-body", "undo", "branch", "middle-body", "low-body",
         "app-signature", "middle-signature", "low-signature", "compose", "value", "new-resource", "manifest", "test")
PREVIEWS = {
    "kotlinconf": ("app/ui-components/src/commonMain/kotlin/org/jetbrains/kotlinconf/ui/components/MainHeader.kt", '"Schedule"'),
    "duckduckgo": ("android-design-system/design-system/src/main/java/com/duckduckgo/common/ui/compose/text/DaxText.kt", '"Title Text"'),
}


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class Edits:
    def __init__(self, root, app):
        self.root, self.app = root, app
        self.project = p = PROJECTS[app]
        android = "main/java" if app == "duckduckgo" else "main/kotlin"
        library = android if app == "duckduckgo" else "commonMain/kotlin"
        self.files = {level: root / directory / "src" / (android if level == "app" else library)
                      / f"localrace/{level}/Message.kt"
                      for level, directory in zip(LEVELS, (p.app, p.middle, p.low))}
        self.manifest = root / p.app / "src/main/AndroidManifest.xml"
        self.original = self.manifest.read_text()
        if self.original.count("</application>") != 1:
            raise ValueError("expected one application")
        self.values = self.manifest.parent / "res/values"
        if app in PREVIEWS:
            path, self.label = PREVIEWS[app]
            self.preview = root / path
            self.template = self.preview.read_text()
        else:
            self.preview = self.files["middle"].with_name("Preview.kt")
            self.label = '"Heading"'
            self.template = '''package localrace.middle

@androidx.compose.runtime.Composable
public fun Heading(): Unit {
    androidx.compose.foundation.text.BasicText("Heading")
}
'''
        if self.template.count(self.label) != 1:
            raise ValueError("review pinned preview")
        source = "commonTest" if app == "homesafe" else "test"
        self.test = root / p.test_dir / f"src/{source}/kotlin/localrace/MessageTest.kt"
        if any(path.exists() for path in [self.test, *self.files.values(), self.values / "local_race.xml"]):
            raise ValueError("benchmark file already exists")
        self.body = dict.fromkeys(LEVELS, 0)
        self.signature = dict.fromkeys(LEVELS, 0)
        for level in LEVELS:
            self.kotlin(level)
        for case in ("value", "compose", "test", "manifest"):
            self.change(case, 0)

    def kotlin(self, level):
        # A real consumer across both module boundaries. The application has a
        # second file for its own caller so even its signature edits have a reader.
        typ = TYPES[self.signature[level]]
        caller = {"app": "middle", "middle": "low"}.get(level)
        dependency = f' + localrace.{caller}.message()' if caller else ""
        write(self.files[level], f'''package localrace.{level}

private fun part(): String = "local_{level}_{self.body[level]}_body"

public fun message(option: {typ}? = null): String = part() + option.toString(){dependency}
''')
        if level == "app":
            path = self.files[level].with_name("Reader.kt")
            if not path.exists():
                write(path, "package localrace.app\n\npublic fun read(): String = message()\n")

    def change(self, case, revision):
        if case.endswith(("-signature", "-body")):
            level, kind = case.split("-")
            (self.signature if kind == "signature" else self.body)[level] = revision
            self.kotlin(level)
        elif case == "compose":
            write(self.preview, self.template.replace(self.label, f'"local_title_{revision}"'))
        elif case in ("value", "new-resource"):
            key = "local_race" if case == "value" else f"local_new_{revision}"
            path = self.values / f"{key}.xml"
            if case == "new-resource" and path.exists():
                raise ValueError("new resource already present")
            write(path, f'<resources><string name="{key}" translatable="false">value_{revision}</string></resources>\n')
        elif case == "manifest":
            tag = f'<meta-data android:name="localrace.revision" android:value="rev_{revision}"/>'
            write(self.manifest, self.original.replace("</application>", tag + "\n    </application>"))
        elif case == "test":
            annotation = "kotlin.test.Test" if self.app == "homesafe" else "org.junit.Test"
            assertion = {
                "kotlinconf": f'localrace.app.read().startsWith("local_app_{revision}_body")',
                "homesafe": f'localrace.low.message().startsWith("local_low_{revision}_body")',
                "duckduckgo": 'com.duckduckgo.settings.api.SafeSearch.ON.serpCode == "-1"',
            }[self.app]
            write(self.test, f'''package localrace

public class MessageTest {{
    @{annotation}
    public fun revision{revision}(): Unit {{
        check({assertion})
    }}
}}
''')
        else:
            raise ValueError(case)

    def branches(self, folder, revision):
        """Two local branches with Kotlin and resource differences. Keep the app's own Git metadata intact."""
        def git(*args):
            subprocess.run(["git", "--git-dir", folder, "--work-tree", self.root,
                            "-c", "user.name=Local race", "-c", "user.email=race@example.invalid", *args],
                           cwd=self.root, check=True, capture_output=True, timeout=30)

        def commit():
            git("add", "-f", "--", self.files["app"], self.values / "local_race.xml")
            git("commit", "-qm", "Fixture")

        git("init", "-q", "-b", "a")
        commit()
        git("switch", "-qc", "b")
        self.change("app-body", revision)
        self.change("value", 100 + revision)
        commit()
        return lambda branch: git("switch", "-q", branch)
