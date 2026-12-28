"""A lookup hit, a lookup miss, a no-op and an invalidated build report."""
from pathlib import Path
from tempfile import TemporaryDirectory

from aidl_apt import tandoor
from kapt import write


def check(root):
    write(root, "tandoor.xdl", 'project { name "explain", tools { kotlin "2.3.0" } }')
    write(root, "api/tandoor.xdl", "jvmLibrary {}")
    write(root, "other/tandoor.xdl", "jvmLibrary {}")
    write(root, "use/tandoor.xdl", "jvmLibrary { dependencies { implementation [:projects.api] } }")
    source = write(root, "api/src/main/kotlin/Api.kt", "package sample\nfun value(): Int = 1\n")
    write(root, "use/src/main/kotlin/Use.kt", "package sample\nfun result() = value()\n")
    assert "no completed build" in str(tandoor(root, "why", ":use", ok=False))
    first = tandoor(root, "build", ":use", "--once")
    why = tandoor(root, "why", ":use", "--variant", "main")
    assert why["status"] == "ran" and why["targets"] == [":use"]
    assert [(s["step"], s["why"]) for s in why["steps"]] == [
        (s["step"], s["why"]) for s in first["steps"] if s["step"].startswith(":use ")]
    assert "variant main" in str(tandoor(root, "why", ":use", "--variant", "debug", ok=False))
    assert tandoor(root, "why", ":other")["status"] == "not_planned"
    assert "no module" in str(tandoor(root, "why", ":missing", ok=False))

    def edit(content):
        source.write_text("package sample\n" + content + "\n")
        tandoor(root, "build", ":use", "--once", "--locked", "--offline")
        why = tandoor(root, "why", "--module", ":use")
        return next(s for s in why["steps"] if s["step"] == ":use kotlin")

    skipped = edit("fun value(): Int = 2")
    assert not skipped["ran"] and "no changed Kotlin names" in skipped["why"], skipped
    miss = edit("fun value(): Int = 2\nfun unrelated() = 3")
    assert not miss["ran"] and "none of" in miss["why"], miss
    hit = edit("fun value(): Long = 2L\nfun unrelated() = 3")
    assert hit["ran"] and "ABI snapshot" in hit["why"] and "lookup " in hit["why"], hit
    assert "Api.kt" in str(tandoor(root, "why", ":api"))
    assert not tandoor(root, "build", ":use", "--once", "--locked", "--offline")["steps"]
    empty = tandoor(root, "why", ":use")
    assert empty["status"] == "skipped" and empty["steps"] == [], empty
    tandoor(root, "build", ":missing", "--once", ok=False)
    assert "no completed build" in str(tandoor(root, "why", ":use", ok=False))


if __name__ == "__main__":
    with TemporaryDirectory() as directory:
        check(Path(directory))
    print("Verified build reasons, Kotlin lookup changes, skipped modules and failed builds.")
