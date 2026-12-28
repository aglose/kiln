"""C++ libraries that a module publishes in its AAR (`prefabPublishing`), and what uses them: CMake and ndk-build, in other projects and in this one.

After every edit the AAR and the APK must equal, byte for byte, those of a clean build of the same sources.
Needs `tandoor` on the PATH, ANDROID_HOME, an NDK and CMake in it. Without those two it says so and does nothing.
With --gradle it also imports a project from Gradle, compares the packages with those of Android's plugin, and lets that use one of Tandoor's.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import traceback
from zipfile import ZipFile

from native_prefab_ndkbuild import ABIS, CMAKE, EXAMPLE, Tandoor, Tools, everywhere, find_ndk, names, replace, write

EPOCH = 1798205820
VERSION = "1.2-SNAPSHOT"


def library_sources(root):
    """`:mylib`, built by CMake, with a shared library, a renamed one, a static one and headers alone, and `:ndklib`, built by ndk-build."""
    cpp = root / "mylib/src/main/cpp"
    write(cpp / "CMakeLists.txt", """cmake_minimum_required(VERSION 3.22.1)
project(mylib CXX)
include_directories(include head fixed)
add_library(mylib SHARED mylib.cpp)
target_link_libraries(mylib log)
add_library(renamed SHARED renamed.cpp)
set_target_properties(renamed PROPERTIES OUTPUT_NAME other)
# Nothing here links or asks for this one.
add_library(mylib_fixed STATIC EXCLUDE_FROM_ALL fixed.cpp)
add_library(mylib_head INTERFACE head/mylib/number.h)
""")
    write(cpp / "include/mylib/mylib.h", """#pragma once
#include <string>
#define MYLIB_HEADER "header-1"
std::string mylib_text();
""")
    write(cpp / "mylib.cpp", '#include <mylib/mylib.h>\nstd::string mylib_text() { return std::string("mylib-1"); }\n')
    write(cpp / "include/mylib/other.h", '#pragma once\nextern "C" const char* other_text();\n')
    write(cpp / "renamed.cpp", '#include <mylib/other.h>\nextern "C" const char* other_text() { return "other-1"; }\n')
    write(cpp / "head/mylib/number.h", "#pragma once\n#define NUMBER 40\n")
    write(cpp / "fixed/mylib/fixed.h", '#pragma once\n#include <mylib/number.h>\nextern "C" const char* fixed_text(int);\n')
    write(cpp / "fixed.cpp", '#include <mylib/fixed.h>\nextern "C" const char* fixed_text(int n) { return n == NUMBER ? "fixed-1" : ""; }\n')
    jni = root / "ndklib/src/main/jni"
    write(jni / "Android.mk", """LOCAL_PATH := $(call my-dir)
include $(CLEAR_VARS)
LOCAL_MODULE := ndklib_fixed
LOCAL_SRC_FILES := fixed.cpp
include $(BUILD_STATIC_LIBRARY)

include $(CLEAR_VARS)
LOCAL_MODULE := ndklib
LOCAL_SRC_FILES := ndklib.cpp
LOCAL_C_INCLUDES := $(LOCAL_PATH)/include
LOCAL_STATIC_LIBRARIES := ndklib_fixed
include $(BUILD_SHARED_LIBRARY)

include $(CLEAR_VARS)
LOCAL_MODULE := ndklib_alone
LOCAL_SRC_FILES := fixed.cpp
include $(BUILD_STATIC_LIBRARY)
""")
    write(jni / "Application.mk", "APP_STL := c++_shared\n")
    write(jni / "include/ndklib.h", '#pragma once\nextern "C" const char* ndklib_text();\n')
    write(jni / "ndklib.cpp", '#include <ndklib.h>\nextern "C" const char* ndklib_fixed();\nextern "C" const char* ndklib_text() { return ndklib_fixed(); }\n')
    write(jni / "fixed.cpp", 'extern "C" const char* ndklib_fixed() { return "ndklib-1"; }\n')


CMAKE_MODULES = """[
    mylib: { headers "src/main/cpp/include", exportLibraries ["-llog", ":mylib_head"] },
    renamed: { headers "src/main/cpp/include", libraryName "libother" },
    mylib_fixed: { headers "src/main/cpp/fixed", exportLibraries [":mylib_head"] },
    mylib_head: { headers "src/main/cpp/head", headerOnly true },
  ]"""


def library_modules(root, tools):
    abis = ", ".join(f'"{a}"' for a in ABIS)
    for name, tool, modules in (("mylib", 'cmake "src/main/cpp/CMakeLists.txt", arguments ["-DANDROID_STL=c++_shared"]', CMAKE_MODULES),
                                ("ndklib", 'ndkBuild "src/main/jni/Android.mk"', """[
    ndklib: { headers "src/main/jni/include" },
    ndklib_fixed: {},
    ndklib_alone: {},
  ]""")):
        write(root / f"{name}/tandoor.xdl", f"""androidLibrary {{
  namespace "org.example.{name}"
  publishing {{ group "org.example", version "{VERSION}" }}
  nativeCode {{ {tool}, ndk "{tools.ndk.name}", abis [{abis}] }}
  prefabPublishing {modules}
}}
""")


def user_sources(root):
    """`:viacmake` and `:viandk`, which link what the others publish, and an app with both."""
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    body = """#include <mylib/mylib.h>
#include <mylib/other.h>
#include <mylib/fixed.h>
#include <ndklib.h>
extern "C" const char* %s() {
    static std::string s;
    s = std::string("%s-1 " MYLIB_HEADER) + mylib_text() + other_text() + fixed_text(NUMBER) + ndklib_text();
    return s.c_str();
}
"""
    write(root / "viacmake/src/main/cpp/CMakeLists.txt", """cmake_minimum_required(VERSION 3.22.1)
project(viacmake CXX)
find_package(mylib 1.2 REQUIRED CONFIG)
find_package(ndklib REQUIRED CONFIG)
add_library(viacmake SHARED viacmake.cpp)
target_link_libraries(viacmake mylib::mylib mylib::renamed mylib::mylib_fixed ndklib::ndklib)
""")
    write(root / "viacmake/src/main/cpp/viacmake.cpp", body % ("viacmake", "viacmake"))
    write(root / "viandk/src/main/jni/Android.mk", """LOCAL_PATH := $(call my-dir)
include $(CLEAR_VARS)
LOCAL_MODULE := viandk
LOCAL_SRC_FILES := viandk.cpp
LOCAL_SHARED_LIBRARIES := mylib renamed ndklib
LOCAL_STATIC_LIBRARIES := mylib_fixed
include $(BUILD_SHARED_LIBRARY)

$(call import-module,prefab/mylib)
$(call import-module,prefab/ndklib)
""")
    write(root / "viandk/src/main/jni/Application.mk", "APP_STL := c++_shared\n")
    write(root / "viandk/src/main/jni/viandk.cpp", body % ("viandk", "viandk"))


def user_modules(root, tools, dependencies):
    abis = ", ".join(f'"{a}"' for a in ABIS)
    write(root / "app/tandoor.xdl", f"""androidApplication {{
  namespace "org.example.app"
  applicationId "org.example.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  packaging {{ nativeLibraries {{ ndk "{tools.ndk.name}" }} }}
  dependencies {{ implementation [:projects.viacmake, :projects.viandk] }}
}}
""")
    for name, tool in (("viacmake", 'cmake "src/main/cpp/CMakeLists.txt", arguments ["-DANDROID_STL=c++_shared"]'), ("viandk", 'ndkBuild "src/main/jni/Android.mk"')):
        write(root / f"{name}/tandoor.xdl", f"""androidLibrary {{
  namespace "org.example.{name}"
  prefab {{}}
  nativeCode {{ {tool}, ndk "{tools.ndk.name}", abis [{abis}] }}
  dependencies {{ implementation [{dependencies}] }}
}}
""")


def project(root, name, repositories=""):
    shutil.copytree(EXAMPLE / "gradle", root / "gradle")
    write(root / "tandoor.xdl", f"""project {{
  name "{name}"
  defaultVariant "debug"
  repositories [{repositories}:google, :mavenCentral]
  tools {{ kotlin :libs.versions.kotlin, androidBuildTools "36.0.0" }}
  defaults [Module {{ java 11 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""")


def run(root, tools, *args, ok=True, **env):
    env = dict(os.environ, ANDROID_HOME=str(tools.sdk), SOURCE_DATE_EPOCH=str(EPOCH), **env)
    r = subprocess.run(["tandoor", *args, "--once", "--json"] if args[0] != "lock" else ["tandoor", *args], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert (r.returncode == 0) == ok, f"{args}: {r.returncode}\n{r.stdout[-6000:]}\n{r.stderr[-6000:]}"
    return r.stdout if args[0] == "lock" else json.loads(r.stdout)


def package(data):
    """What is in `prefab` of an AAR."""
    with ZipFile(io.BytesIO(data)) as z:
        return {n.removeprefix("prefab/"): z.read(n) for n in z.namelist() if n.startswith("prefab/") and not n.endswith("/")}


class Library:
    """The project that publishes. Every AAR is built twice, the second time from nothing in the same place."""
    def __init__(self, root, tools, repo):
        self.root, self.tools, self.repo, self.count = root, tools, repo, 0

    def publish(self, what, modules=("mylib", "ndklib")):
        self.count += 1
        out = {}
        for m in modules:
            report = run(self.root, self.tools, "publish", f":{m}", "--repo", str(self.repo))
            out[m] = Path(report["file"]).read_bytes()
            assert re.fullmatch(rf"1\.2-\d{{8}}\.\d{{6}}-{self.count}", report["snapshot"]), report
            self.steps = [s["step"] for s in report["steps"]]
        kept, aside = self.root / ".tandoor", self.root / ".tandoor-kept"
        kept.rename(aside)
        try:
            report = run(self.root, self.tools, "build")
            clean = {a["module"][1:]: (self.root / a["file"]).read_bytes() for a in report["artifacts"]}
            for m in modules:
                assert out[m] == clean[m], f"{what}: the AAR of {m} differs from that of a clean build"
        finally:
            shutil.rmtree(kept, ignore_errors=True)
            aside.rename(kept)
        return out


def check_package(tools, aars):
    """The files, and their text as Android's plugin writes it."""
    ndk = int(tools.ndk.name.split(".")[0])
    mine = package(aars["mylib"])
    libraries = {"mylib": "libmylib.so", "renamed": "libother.so", "mylib_fixed": "libmylib_fixed.a"}
    expected = {"prefab.json", "modules/mylib/include/mylib/mylib.h", "modules/mylib/include/mylib/other.h", "modules/renamed/include/mylib/mylib.h",
                "modules/renamed/include/mylib/other.h", "modules/mylib_head/include/mylib/number.h", "modules/mylib_fixed/include/mylib/fixed.h",
                *(f"modules/{m}/module.json" for m in (*libraries, "mylib_head")),
                *(f"modules/{m}/libs/android.{abi}/{f}" for m, lib in libraries.items() for abi in ABIS for f in ("abi.json", lib))}
    assert set(mine) == expected, sorted(set(mine) ^ expected)
    assert json.loads(mine["prefab.json"]) == {"name": "mylib", "schema_version": 2, "dependencies": [], "version": "1.2"}
    assert mine["modules/renamed/module.json"].decode() == '{\n  "export_libraries": [],\n  "library_name": "libother",\n  "android": {}\n}'
    assert json.loads(mine["modules/mylib/module.json"]) == {"export_libraries": ["-llog", ":mylib_head"], "android": {}}
    for abi in ABIS:
        for m, library in libraries.items():
            about = json.loads(mine[f"modules/{m}/libs/android.{abi}/abi.json"])
            assert about == {"abi": abi, "api": 24, "ndk": ndk, "stl": "c++_shared", "static": library.endswith(".a")}, about
    with ZipFile(io.BytesIO(aars["mylib"])) as z:
        jni = {n.removeprefix("jni/") for n in z.namelist() if n.startswith("jni/")}
        assert jni == names("mylib", "other", "c++_shared"), jni
    theirs = package(aars["ndklib"])
    assert {n for n in theirs if ".json" not in n} == {"modules/ndklib/include/ndklib.h", *(f"modules/{m}/libs/android.{a}/lib{m}.{e}" for a in ABIS for m, e in (("ndklib", "so"), ("ndklib_fixed", "a"), ("ndklib_alone", "a")))}, sorted(theirs)


def check_published(tools, root):
    """Published as a snapshot, locked and used by both tools in another project, over edits of the code, a header and the settings."""
    lib, use = root / "lib", root / "use"
    project(lib, "lib")
    library_sources(lib)
    library_modules(lib, tools)
    library = Library(lib, tools, root / "repo")
    aars = library.publish("first")
    check_package(tools, aars)
    project(use, "use", f'{{ url "{(root / "repo").as_uri()}" }}, ')
    user_sources(use)
    user_modules(use, tools, f'"org.example:mylib:{VERSION}", "org.example:ndklib:{VERSION}"')
    tandoor = Tandoor(use, tools)

    def used(what, *texts):
        run(use, tools, "lock")
        tandoor.build()
        libraries = tandoor.libraries()
        assert set(libraries) == names("viacmake", "viandk", "mylib", "other", "ndklib", "c++_shared"), sorted(libraries)
        for library_name, text in texts:
            assert everywhere(libraries, library_name, text), (what, library_name, text)
        tandoor.same_as_clean(what)
        return tandoor.data

    first = used("first", ("mylib", "mylib-1"), ("viacmake", "viacmake-1 header-1"), ("viandk", "viandk-1 header-1"), ("viandk", "fixed-1"), ("ndklib", "ndklib-1"))
    for abi in ABIS:
        for name in ("viacmake", "viandk"):
            assert tools.needed(tandoor.libraries()[f"{abi}/lib{name}.so"], root) >= {"libmylib.so", "libother.so", "libndklib.so", "libc++_shared.so"}
    cpp = lib / "mylib/src/main/cpp"
    # Code of a shared and of the static libraries, with a time from before the last build.
    for file, old, new in ((cpp / "mylib.cpp", "mylib-1", "mylib-2"), (cpp / "fixed.cpp", "fixed-1", "fixed-2"), (lib / "ndklib/src/main/jni/fixed.cpp", "ndklib-1", "ndklib-2")):
        replace(file, old, new)
        os.utime(file, (1_000_000_000, 1_000_000_000))
    library.publish("C++")
    # The lock still has the old ones.
    tandoor.build()
    assert tandoor.data == first and not tandoor.steps, tandoor.steps
    used("C++", ("mylib", "mylib-2"), ("viacmake", "fixed-2"), ("viandk", "fixed-2"), ("ndklib", "ndklib-2"))
    replace(cpp / "include/mylib/mylib.h", "header-1", "header-2")
    replace(cpp / "head/mylib/number.h", "40", "41")
    changed = library.publish("headers", ["mylib"])
    assert library.steps == [":mylib native", ":mylib prefab", ":mylib aar"], library.steps
    assert b"header-2" in package(changed["mylib"])["modules/mylib/include/mylib/mylib.h"]
    used("headers", ("viacmake", "viacmake-1 header-2"), ("viandk", "viandk-1 header-2"), ("viandk", "fixed-2"))

    # Settings alone. The old name, header and module must be gone.
    replace(cpp / "CMakeLists.txt", "OUTPUT_NAME other", "OUTPUT_NAME another")
    replace(cpp / "CMakeLists.txt", "add_library(mylib_head INTERFACE head/mylib/number.h)\n", "")
    (cpp / "head/mylib/number.h").rename(cpp / "fixed/mylib/number.h")
    replace(lib / "mylib/tandoor.xdl", '"libother"', '"libanother"')
    replace(lib / "mylib/tandoor.xdl", '    mylib_head: { headers "src/main/cpp/head", headerOnly true },\n', "")
    replace(lib / "mylib/tandoor.xdl", ', exportLibraries [":mylib_head"]', "")
    replace(lib / "mylib/tandoor.xdl", ', ":mylib_head"]', ', "-latomic"]')
    after = package(library.publish("settings", ["mylib"])["mylib"])
    assert not [n for n in after if "mylib_head" in n or "libother" in n] and "modules/renamed/libs/android.x86_64/libanother.so" in after, sorted(after)
    assert json.loads(after["modules/mylib/module.json"])["export_libraries"] == ["-llog", "-latomic"]
    # The version is the one that is published.
    report = run(lib, tools, "publish", ":mylib", "--version", "3.4.5.6.7", "--repo", str(root / "repo"))
    assert json.loads(package(Path(report["file"]).read_bytes())["prefab.json"])["version"] == "3.4.5.6"
    # Without the setting nothing of it is left.
    write(lib / "mylib/tandoor.xdl", re.sub(r"  prefabPublishing \[.*?\n  \]\n", "", (lib / "mylib/tandoor.xdl").read_text(encoding="utf-8"), flags=re.S))
    assert not package(library.publish("without", ["mylib"])["mylib"])


def check_same_project(tools, root):
    """The modules of one project use each other's packages without publishing them."""
    project(root, "one")
    library_sources(root)
    library_modules(root, tools)
    user_sources(root)
    user_modules(root, tools, ":projects.mylib, :projects.ndklib")
    tandoor = Tandoor(root, tools)
    tandoor.build()
    first = tandoor.data
    assert set(tandoor.libraries()) == names("viacmake", "viandk", "mylib", "other", "ndklib", "c++_shared"), sorted(tandoor.libraries())
    assert everywhere(tandoor.libraries(), "viandk", "viandk-1 header-1") and everywhere(tandoor.libraries(), "viacmake", "viacmake-1 header-1")
    tandoor.build()
    assert not tandoor.steps and tandoor.data == first, tandoor.steps
    tandoor.same_as_clean("nothing changed")
    cpp = root / "mylib/src/main/cpp"
    replace(cpp / "fixed.cpp", "fixed-1", "fixed-2")
    os.utime(cpp / "fixed.cpp", (1_000_000_000, 1_000_000_000))
    replace(cpp / "mylib.cpp", "mylib-1", "mylib-2")
    tandoor.build()
    assert {":mylib native", ":mylib prefab", ":viacmake native", ":viandk native", ":app apk"} == set(tandoor.steps), tandoor.steps
    assert everywhere(tandoor.libraries(), "viandk", "fixed-2") and everywhere(tandoor.libraries(), "viacmake", "fixed-2") and everywhere(tandoor.libraries(), "mylib", "mylib-2")
    tandoor.same_as_clean("C++")
    replace(cpp / "include/mylib/mylib.h", "header-1", "header-2")
    tandoor.build()
    assert everywhere(tandoor.libraries(), "viandk", "viandk-1 header-2") and everywhere(tandoor.libraries(), "viacmake", "viacmake-1 header-2")
    tandoor.same_as_clean("a header")
    # In front of the one that was used so far. No file that was read has changed.
    write(cpp / "include/ndklib.h", '#pragma once\nextern "C" const char* ndklib_text();\n#undef MYLIB_HEADER\n#define MYLIB_HEADER "header-3"\n')
    tandoor.build()
    assert everywhere(tandoor.libraries(), "viandk", "viandk-1 header-3") and everywhere(tandoor.libraries(), "viacmake", "viacmake-1 header-3")
    tandoor.same_as_clean("a header in front of another")


def check_refused(tools, root):
    """What Android's plugin leaves out in silence, or what nobody could link, is an error."""
    project(root, "refused")
    library_sources(root)
    library_modules(root, tools)
    good = (root / "mylib/tandoor.xdl").read_text(encoding="utf-8")
    lists = root / "mylib/src/main/cpp/CMakeLists.txt"

    def fails(word, module="mylib"):
        r = run(root, tools, "build", "--module", f":{module}", ok=False)
        assert word in json.dumps(r, ensure_ascii=False).replace("\\", ""), (word, r)
        write(root / "mylib/tandoor.xdl", good)
    for old, new, word in (
        ("mylib_head: {", "gone: {", "did you mean"),
        (", headerOnly true", "", "no target of that name builds a library"),
        ("mylib_fixed: {", "mylib_fixed: { headerOnly true,", "Remove `headerOnly`"),
        (', libraryName "libother"', "", 'Say `libraryName "libother"`'),
        ('"src/main/cpp/head"', '"src/main/cpp/nothing"', "which is no folder"),
        ("abis [", 'targets ["mylib", "renamed"], abis [', "add it to `targets`"),
        (f'"{VERSION}"', '"next"', "starts with a number"),
        ('"-llog"', '"-l$(HOME)"', "is not allowed here"),
    ):
        replace(root / "mylib/tandoor.xdl", old, new)
        fails(word)
    replace(lists, "add_library(renamed SHARED", "add_library(renamed OBJECT")
    fails("OBJECT_LIBRARY")
    replace(root / "ndklib/tandoor.xdl", "ndklib_fixed: {}", "ndklib_gone: {}")
    fails("no target of that name", "ndklib")
    write(root / "mylib/tandoor.xdl", re.sub(r"  nativeCode .*\n", "", good))
    fails("has no native code")


def check_gradle(tools, root, gradle):
    """The same project in Gradle: the packages and the app must be those of Android's plugin, which then uses a package from Tandoor."""
    mine = root / "mine"
    library_sources(mine)
    user_sources(mine)
    abis = ", ".join(f'"{a}"' for a in ABIS)
    env = dict(os.environ, ANDROID_HOME=str(tools.sdk), PATH=f"{gradle.parent}{os.pathsep}{os.environ['PATH']}")

    def scripts(at, repository, modules):
        write(at / "settings.gradle", f"""pluginManagement {{ repositories {{ google(); mavenCentral(); gradlePluginPortal() }} }}
dependencyResolutionManagement {{ repositories {{ {repository}google(); mavenCentral() }} }}
rootProject.name = "native"
include {", ".join(f'":{m}"' for m in modules)}
""")
        write(at / "gradle.properties", "android.useAndroidX=true\norg.gradle.jvmargs=-Xmx2g\n")
        write(at / "build.gradle", 'plugins { id "com.android.application" version "9.3.2" apply false; id "com.android.library" version "9.3.2" apply false }\n')
        # What comes from a package is in its AAR as well. Tandoor knows that these are the same.
        picks = ", ".join(f'"**/lib{n}.so"' for n in ("mylib", "other", "ndklib", "c++_shared"))
        write(at / "app/build.gradle", f"""plugins {{ id "com.android.application" }}
android {{
    namespace "org.example.app"
    compileSdk 36
    ndkVersion "{tools.ndk.name}"
    defaultConfig {{ applicationId "org.example.app"; minSdk 24; targetSdk 36; versionCode 1; versionName "1" }}
    packaging {{ jniLibs {{ pickFirsts += [{picks}] }} }}
}}
dependencies {{ implementation project(":viacmake"); implementation project(":viandk") }}
""")

    def library(at, name, dependencies="", more=""):
        cmake = name in ("mylib", "viacmake")
        # Header-only ones need a target, and one that builds nothing must be in the list.
        targets = '; targets "mylib", "renamed", "mylib_fixed", "mylib_head"' if name == "mylib" else ""
        tool = f'cmake {{ {"abiFilters " + abis + "; " if name != "mylib" else ""}arguments "-DANDROID_STL=c++_shared"{targets} }}' if cmake else f"ndkBuild {{ abiFilters {abis} }}"
        path = 'cmake { path "src/main/cpp/CMakeLists.txt" }' if cmake else 'ndkBuild { path "src/main/jni/Android.mk" }'
        write(at / name / "build.gradle", f"""plugins {{ id "com.android.library" }}
{'version = "' + VERSION + '"' if name == "mylib" else ""}
android {{
    namespace "org.example.{name}"
    compileSdk 36
    ndkVersion "{tools.ndk.name}"
    defaultConfig {{ minSdk 24; externalNativeBuild {{ {tool} }} }}
    externalNativeBuild {{ {path} }}
{more}}}
dependencies {{ {dependencies} }}
""")
    scripts(mine, "", ("app", "viacmake", "viandk", "mylib", "ndklib"))
    # Its processors are named in the other place that Android's plugin looks at.
    library(mine, "mylib", more=f"""    defaultConfig {{ ndk {{ abiFilters {abis} }} }}
    buildFeatures {{ prefabPublishing true }}
    prefab {{
        mylib {{ headers "src/main/cpp/include" }}
        renamed {{ headers "src/main/cpp/include"; libraryName "libother" }}
        mylib_fixed {{ headers "src/main/cpp/fixed" }}
        mylib_head {{ headers "src/main/cpp/head"; headerOnly true }}
    }}
    externalNativeBuild {{
        experimentalProperties["prefab.mylib.exportLibraries"] = ["-llog", ":mylib_head"]
        experimentalProperties["prefab.mylib_fixed.exportLibraries"] = [":mylib_head"]
    }}
""")
    # `ndklib_alone` is not published here: Android's plugin does not find a static library that nothing links.
    library(mine, "ndklib", more="""    buildFeatures { prefabPublishing true }
    prefab { ndklib { headers "src/main/jni/include" }; ndklib_fixed {} }
""")
    both = 'implementation project(":mylib"); implementation project(":ndklib")'
    for name in ("viacmake", "viandk"):
        library(mine, name, both, "    buildFeatures { prefab true }\n")

    def assemble(at, *tasks):
        r = subprocess.run([str(gradle), "-q", *tasks], cwd=at, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        assert r.returncode == 0, r.stdout[-6000:]
    assemble(mine, ":app:assembleDebug", ":mylib:assembleDebug", ":ndklib:assembleDebug")

    def bring(ok=True, *options):
        r = subprocess.run(["tandoor", "import", "--variant", "debug", *options], cwd=mine, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        assert (r.returncode == 0) == ok, r.stdout
        return r.stdout
    said = bring()
    assert "refab" not in said and "native" not in said and "CMake" not in said, said
    text = (mine / "mylib/tandoor.xdl").read_text(encoding="utf-8")
    assert "prefabPublishing" in text and f'"{VERSION}"' in text, text
    lock = (mine / "tandoor.lock").read_text(encoding="utf-8")
    assert "[gaps]" not in lock, lock[lock.index("[gaps]"):][:2000]
    # A value that is not the same any more is named.
    write(mine / "mylib/tandoor.xdl", text.replace("libother", "libanother"))
    stale = subprocess.run(["tandoor", "check", "--model", ".tandoor/gradle.json"], cwd=mine, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    assert stale.returncode != 0 and "prefabPublishing renamed differs in libraryName" in stale.stdout, stale.stdout
    write(mine / "mylib/tandoor.xdl", text)

    # The plugin's own Kotlin is older than what Tandoor can start. There is no Kotlin here.
    main = (mine / "tandoor.xdl").read_text(encoding="utf-8")
    kotlin = re.search(r'^kotlin *= *"(.+)"', (EXAMPLE / "gradle/libs.versions.toml").read_text(encoding="utf-8"), re.M).group(1)
    write(mine / "tandoor.xdl", re.sub(r'kotlin "[\d.]+"', f'kotlin "{kotlin}"', main))

    def comparable(data, archive=False):
        """Without the places on the disk and the id that is made from them."""
        file = root / ("compare.a" if archive else "compare.so")
        file.write_bytes(data)
        tools.run("llvm-objcopy", "--strip-debug", "--remove-section=.note.gnu.build-id", file)
        return file.read_bytes()
    for name in ("mylib", "ndklib"):
        ours = package((mine / run(mine, tools, "build", "--module", f":{name}")["aar"]).read_bytes())
        theirs = package((mine / f"{name}/build/outputs/aar/{name}-debug.aar").read_bytes())
        assert set(ours) == set(theirs), sorted(set(ours) ^ set(theirs))
        for f in ours:
            if f.endswith((".so", ".a")):
                assert comparable(ours[f], f.endswith(".a")) == comparable(theirs[f], f.endswith(".a")), f"{name}: {f}"
            else:
                assert ours[f] == theirs[f], (name, f, ours[f], theirs[f])
    tandoor = Tandoor(mine, tools)
    tandoor.build()
    ours = tandoor.libraries()
    with ZipFile(mine / "app/build/outputs/apk/debug/app-debug.apk") as z:
        theirs = {n.removeprefix("lib/"): z.read(n) for n in z.namelist() if n.startswith("lib/")}
    assert set(ours) == set(theirs), (sorted(ours), sorted(theirs))
    different = [n for n in ours if comparable(ours[n]) != comparable(theirs[n])]
    assert not different, different

    # The other way round: Android's plugin, and with it Google's prefab, takes what Tandoor has published.
    for name in ("mylib", "ndklib"):
        run(mine, tools, "publish", f":{name}", "--group", "org.example", "--version", VERSION, "--repo", str(root / "repo"))
    theirs = root / "theirs"
    user_sources(theirs)
    scripts(theirs, f'maven {{ url = uri("{(root / "repo").as_uri()}") }}; ', ("app", "viacmake", "viandk"))
    for name in ("viacmake", "viandk"):
        library(theirs, name, f'implementation "org.example:mylib:{VERSION}"; implementation "org.example:ndklib:{VERSION}"', "    buildFeatures { prefab true }\n")
    assemble(theirs, ":app:assembleDebug")
    with ZipFile(theirs / "app/build/outputs/apk/debug/app-debug.apk") as z:
        built = {n.removeprefix("lib/"): z.read(n) for n in z.namelist() if n.startswith("lib/")}
    assert set(built) == set(ours) and everywhere(built, "viacmake", "viacmake-1 header-1") and everywhere(built, "viandk", "fixed-1"), sorted(built)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="also compare with Android's plugin, run by this Gradle")
    parser.add_argument("--ndk", help="the version of the NDK, a folder in the SDK; without it, the newest")
    parser.add_argument("--only", help="one of: published, project, refused, Gradle")
    args = parser.parse_args()
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not sdk:
        sys.exit("ANDROID_HOME is not set")
    ndk = find_ndk(Path(sdk), args.ndk)
    if ndk is None:
        print(f"skipped: needs {f'the NDK {args.ndk}' if args.ndk else 'an NDK'} and CMake {CMAKE} in {sdk}. Install them with: sdkmanager \"ndk;27.1.12297006\" \"cmake;{CMAKE}\"")
        return
    tools = Tools(Path(sdk), ndk)
    checks = {"published": check_published, "project": check_same_project, "refused": check_refused}
    if args.gradle:
        checks["Gradle"] = lambda t, r: check_gradle(t, r, args.gradle.resolve())
    if args.only:
        checks = {args.only: checks[args.only]}

    def timed(check, directory):
        since = time.monotonic()
        check(tools, directory)
        return time.monotonic() - since
    # Projects of their own, so they need not wait for one another.
    with TemporaryDirectory() as directory, ThreadPoolExecutor(len(checks)) as pool:
        runs, failed = {}, False
        for name, check in checks.items():
            root = Path(directory).resolve() / name
            root.mkdir()
            runs[name] = pool.submit(timed, check, root)
        for name, one in runs.items():
            try:
                print(f"{name}: passed in {one.result():.0f} s", flush=True)
            except Exception:
                failed = True
                print(f"{name}: FAILED\n{traceback.format_exc()}", flush=True)
    if failed:
        sys.exit(1)
    print(f"Published C++ libraries (Prefab): all checks passed (NDK {ndk.name})")


if __name__ == "__main__":
    main()
