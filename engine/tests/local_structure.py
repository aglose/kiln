"""Cumulative edits that change executable Kotlin, declarations and Compose trees."""
from local_edits import LEVELS, write

# The first Compose case edits a new, unmodified public function. The
# second edits the pinned app's annotated preview or the HomeSafe fixture.
PREVIEW_START = {
    "kotlinconf": "private fun MainHeaderSchedulePreview() {",
    "duckduckgo": "private fun DaxTextTitlePreview() {",
    "homesafe": "public fun Heading(): Unit {",
}
CASES = tuple(f"{level}-{action}{suffix}" for level in LEVELS
              for action in ("statements", "function") for suffix in ("", "-annotated")) + (
    "compose-call", "compose-call-annotated")


def marker(case, revision):
    return f"local_{case.replace('-', '_')}_{revision}"


def text_call(label):
    return f'''    androidx.compose.foundation.text.BasicText(
        text = "{label}",
        modifier = androidx.compose.ui.Modifier.localRaceTag("tag_{label}"),
    )'''


class StructuralEdits:
    def __init__(self, edits):
        self.preview = edits.preview
        self.declaration = PREVIEW_START[edits.app]
        self.files = {}
        for level in LEVELS:
            for annotated in (False, True):
                name = "Decorated" if annotated else "Plain"
                path = edits.files[level].with_name(name + ".kt")
                if path.exists():
                    raise ValueError("unexpected fixture collision")
                self.files[level, annotated] = path
                # Keep the two private block bodies identical. Change only
                # the declaration beside them and the new function's prefix.
                prefix = '@Suppress("unused")\npublic ' if annotated else ""
                write(path, f'''package localrace.{level}

private fun format{name}(input: String): String {{
    var value = input
    return value
}}

{prefix}fun read{name}(input: String): String = format{name}(input)
''')
        source = self.preview.read_text()
        if source.count(self.declaration) != 1 or "localRaceTag" in source:
            raise ValueError("review Compose preview")
        # Import and use the extension before the initial build. The timed
        # change adds only the call and its modifier in an existing body.
        head, package, rest = source.partition("package ")
        package_name, newline, tail = rest.partition("\n")
        if not package or not newline:
            raise ValueError("expected Kotlin package")
        self.plain = "fun LocalRaceRow(): Unit {"
        write(self.preview, f'''{head}package {package_name}
import androidx.compose.ui.platform.testTag as localRaceTag
{tail}
@androidx.compose.runtime.Composable
{self.plain}
{text_call("original")}
}}
''')

    def change(self, case, revision):
        label = marker(case, revision)
        annotated = case.endswith("-annotated")
        if case.startswith("compose-"):
            declaration = self.declaration if annotated else self.plain
            source = self.preview.read_text()
            if source.count(declaration) != 1 or label in source:
                raise ValueError("expected fresh Compose edit")
            write(self.preview, source.replace(declaration, declaration + "\n" + text_call(label)))
            return
        level, action = case.removesuffix("-annotated").split("-")
        file = self.files[level, annotated]
        source = file.read_text()
        if label in source:
            raise ValueError("expected fresh Kotlin edit")
        if action == "statements":
            anchor = "    return value"
            if source.count(anchor) != 1:
                raise ValueError("expected a single return")
            source = source.replace(anchor, f'''    val trimmed{revision} = value.trim()
    value = trimmed{revision} + "{label}"
{anchor}''')
        elif action == "function":
            prefix = '@Suppress("unused")\npublic ' if annotated else ""
            name = "Decorated" if annotated else "Plain"
            source += f'\n{prefix}fun added{name}{revision}(input: String): String = input.trim() + "{label}"\n'
        else:
            raise ValueError(case)
        write(file, source)
