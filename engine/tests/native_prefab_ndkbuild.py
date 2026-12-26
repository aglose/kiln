"""Native code built by ndk-build and by CMake, both using C++ libraries from AARs (Prefab).

After every edit the APK must equal, byte for byte, that of a clean build of the same sources.
Needs `kiln` on the PATH, ANDROID_HOME, an NDK and CMake in it. Without those two it says so and does nothing.
With --gradle it also imports the project from Gradle and compares the libraries with those of Android's plugin.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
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
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("KILN_CACHE", "off")

ABIS = {"arm64-v8a": "aarch64-linux-android", "x86_64": "x86_64-linux-android"}
CMAKE = "3.22.1"
EXAMPLE = Path(__file__).resolve().parents[1] / "example"


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def replace(path, old, new):
    text = path.read_text(encoding="utf-8")
    assert old in text, (path, old)
    path.write_text(text.replace(old, new), encoding="utf-8")


def find_ndk(sdk, version=None):
    """The newest NDK of the SDK, or this one, if CMake is there too."""
    def number(path):
        return [int(p) if p.isdigit() else 0 for p in path.name.split(".")]
    all_of_them = [d for d in (sdk / "ndk").glob(version or "*") if (d / "ndk-build").is_file() and (d / "meta/abis.json").is_file()]
    if not all_of_them or not (sdk / "cmake" / CMAKE / "bin/cmake").is_file():
        return None
    return max(all_of_them, key=number)


class Tools:
    def __init__(self, sdk, ndk):
        self.sdk, self.ndk = sdk, ndk
        self.bin = next((ndk / "toolchains/llvm/prebuilt").glob("*")) / "bin"

    def run(self, name, *args):
        return subprocess.run([str(self.bin / name), *map(str, args)], check=True, stdout=subprocess.PIPE, text=True).stdout

    def needed(self, data, directory):
        """The shared libraries that a library asks for."""
        file = Path(directory) / "library.so"
        file.write_bytes(data)
        out = self.run("llvm-readelf", "--needed-libs", file)
        return {line.strip() for line in out.splitlines() if line.strip().endswith(".so")}


def aar(tools, work, to, package, greeting="hello", dependencies=()):
    """An AAR with a Prefab package: a shared library, a static one, and headers alone. Its shared library is in `jni` too."""
    source = work / "source"
    header = source / f"{package}/include/{package}/{package}.h"
    write(header, f'#pragma once\nextern "C" const char* {package}_text();\n')
    write(source / "text.cpp", f'#include <{package}/{package}.h>\nextern "C" const char* {package}_text() {{ return "{greeting}"; }}\n')
    write(source / f"head/include/{package}/{package}_number.h", "#pragma once\n#define NUMBER 40\n")
    write(source / f"fixed/include/{package}/{package}_fixed.h", f'#pragma once\n#include <{package}/{package}_number.h>\nextern "C" int {package}_fixed();\n')
    write(source / "fixed.cpp", f'#include <{package}/{package}_fixed.h>\nextern "C" int {package}_fixed() {{ return NUMBER; }}\n')
    info = {"schema_version": 2, "name": package, "version": "1.2.3", "dependencies": list(dependencies)}
    files = {
        "AndroidManifest.xml": f'<manifest package="org.example.{package}"/>',
        "R.txt": "",
        "prefab/prefab.json": json.dumps(info),
        f"prefab/modules/{package}/module.json": json.dumps({"export_libraries": ["-llog", *(f"//{d}:{d}" for d in dependencies)]}),
        f"prefab/modules/{package}_head/module.json": json.dumps({"export_libraries": []}),
        f"prefab/modules/{package}_fixed/module.json": json.dumps({"export_libraries": [f":{package}_head"]}),
    }
    for module, folder in ((package, package), (f"{package}_head", "head"), (f"{package}_fixed", "fixed")):
        for f in sorted((source / folder / "include").rglob("*.h")):
            files[f"prefab/modules/{module}/include/{f.relative_to(source / folder / 'include')}"] = f.read_bytes()
    for abi, triple in ABIS.items():
        shared, whole, obj, static = (source / f"{abi}-{n}" for n in (f"lib{package}.so", "whole.so", "fixed.o", "fixed.a"))
        flags = [f"--target={triple}24", "-fPIC", *(f"-I{source / d / 'include'}" for d in (package, "head", "fixed"))]
        tools.run("clang++", *flags, "-shared", "-nostdlib++", f"-Wl,-soname,lib{package}.so", source / "text.cpp", "-o", whole)
        tools.run("llvm-strip", "--strip-unneeded", whole, "-o", shared)
        tools.run("clang++", *flags, "-c", source / "fixed.cpp", "-o", obj)
        static.unlink(missing_ok=True)
        tools.run("llvm-ar", "rcsD", static, obj)
        files[f"jni/{abi}/lib{package}.so"] = shared.read_bytes()
        for module, file, fixed in ((package, shared, False), (f"{package}_fixed", static, True)):
            at = f"prefab/modules/{module}/libs/android.{abi}"
            files[f"{at}/abi.json"] = json.dumps({"abi": abi, "api": 24, "ndk": 27, "stl": "none", "static": fixed})
            files[f"{at}/lib{module}{'.a' if fixed else '.so'}"] = file.read_bytes()
    to.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(to, "w", ZIP_DEFLATED) as z:
        for name, data in files.items():
            z.writestr(ZipInfo(name, (1980, 1, 1, 0, 0, 0)), data)


def sources(root, tools):
    """`:viacmake` and `:viandk`, an app with both, a repository with the package `greet`, and a file with `more`, which needs it."""
    aar(tools, root / "made/greet", root / "repo/org/example/greet/1.2.3/greet-1.2.3.aar", "greet")
    write(root / "repo/org/example/greet/1.2.3/greet-1.2.3.pom",
          "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>greet</artifactId>"
          "<version>1.2.3</version><packaging>aar</packaging></project>")
    aar(tools, root / "made/more", root / "viandk/libs/more.aar", "more", greeting="more-1", dependencies=["greet"])
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "shared/outside.h", '#define OUTSIDE "outside-1"\n')

    cpp = root / "viacmake/src/main/cpp"
    write(cpp / "CMakeLists.txt", """cmake_minimum_required(VERSION 3.22.1)
project(viacmake CXX)
find_package(greet 1.2 REQUIRED CONFIG)
add_library(viacmake SHARED viacmake.cpp)
target_link_libraries(viacmake greet::greet greet::greet_fixed)
""")
    write(cpp / "viacmake.cpp", """#include <string>
#include <greet/greet.h>
#include <greet/greet_fixed.h>
extern "C" const char* viacmake() {
    static std::string s;
    s = std::string("cmake-1") + greet_text() + std::to_string(greet_fixed() + FROM_CMAKE);
    return s.c_str();
}
""")
    jni = root / "viandk/src/main/jni"
    write(jni / "Android.mk", """LOCAL_PATH := $(call my-dir)
MY_PATH := $(LOCAL_PATH)
include $(CLEAR_VARS)
LOCAL_MODULE := viandk
LOCAL_SRC_FILES := $(patsubst $(LOCAL_PATH)/%,%,$(sort $(wildcard $(LOCAL_PATH)/*.cpp))) plain.c
LOCAL_C_INCLUDES := $(LOCAL_PATH)/../include
LOCAL_CPPFLAGS := -DLOCAL=1
LOCAL_SHARED_LIBRARIES := more
LOCAL_STATIC_LIBRARIES := greet_fixed
include $(BUILD_SHARED_LIBRARY)

include $(CLEAR_VARS)
LOCAL_MODULE := second
LOCAL_SRC_FILES := second/second.c
include $(BUILD_SHARED_LIBRARY)

$(call import-module,prefab/more)
$(call import-module,prefab/greet)
""")
    write(jni / "Application.mk", "APP_STL := c++_shared\n")
    write(root / "viandk/src/main/include/own.h", '#define OWN "own-1"\n')
    write(jni / "plain.c", 'const char* plain(void) { return &"c-1"[FROM_C]; }\n')
    write(jni / "second/second.c", 'const char* second(void) { return "second-1"; }\n')
    write(jni / "viandk.cpp", """#include <string>
#include <greet/greet.h>
#include <greet/greet_fixed.h>
#include <more/more.h>
#include "own.h"
#include "../../../../shared/outside.h"
extern "C" const char* plain();
extern "C" const char* viandk() {
    static std::string s;
    s = std::string("ndk-1" OWN OUTSIDE) + plain() + greet_text() + more_text() + std::to_string(greet_fixed() + LOCAL + FROM_CPP);
    return s.c_str();
}
""")


def engine_project(root, tools, app=("viacmake", "viandk")):
    sources(root, tools)
    shutil.copytree(EXAMPLE / "gradle", root / "gradle")
    write(root / "kiln.xdl", f"""project {{
  name "native"
  defaultVariant "debug"
  repositories [{{ url "{(root / 'repo').as_uri()}" }}, :google, :mavenCentral]
  tools {{ kotlin :libs.versions.kotlin, androidBuildTools "36.0.0" }}
  defaults [Module {{ java 11 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""")
    write(root / "app/kiln.xdl", f"""androidApplication {{
  namespace "org.example.app"
  applicationId "org.example.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  packaging {{ nativeLibraries {{ ndk "{tools.ndk.name}" }} }}
  buildTypes [debug: {{}}, release: {{ signing :debug }}]
  dependencies {{ implementation [{", ".join(f":projects.{m}" for m in app)}] }}
}}
""")
    abis = ", ".join(f'"{a}"' for a in ABIS)
    write(root / "viacmake/kiln.xdl", f"""androidLibrary {{
  namespace "org.example.viacmake"
  prefab {{}}
  nativeCode {{
    cmake "src/main/cpp/CMakeLists.txt"
    ndk "{tools.ndk.name}"
    abis [{abis}]
    arguments ["-DANDROID_STL=c++_shared"]
    cppFlags ["-DFROM_CMAKE=1"]
  }}
  dependencies {{ implementation ["org.example:greet:1.2.3"] }}
}}
""")
    write(root / "viandk/kiln.xdl", f"""androidLibrary {{
  namespace "org.example.viandk"
  prefab {{}}
  nativeCode {{
    ndkBuild "src/main/jni/Android.mk"
    ndk "{tools.ndk.name}"
    abis [{abis}]
    cFlags ["-DFROM_C=0"]
    cppFlags ["-DFROM_CPP=1"]
  }}
  dependencies {{ implementation ["org.example:greet:1.2.3", {{ files ["libs/more.aar"] }}] }}
}}
""")


class Kiln:
    def __init__(self, root, tools, *options):
        self.root, self.options = root, options
        self.env = dict(os.environ, ANDROID_HOME=str(tools.sdk))
        self.env.pop("KILN_OUT", None)

    def build(self, ok=True):
        r = subprocess.run(["kiln", "build", "--once", *self.options, "--json"], cwd=self.root, env=self.env,
                           text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        assert r.stdout, r.stderr
        report = json.loads(r.stdout)
        said = "\n".join(e["message"] for f in report.get("failed", []) for e in f["errors"])
        assert (r.returncode == 0) == report["ok"] == ok, f"{r.returncode}\n{said or r.stdout}\n{r.stderr}"
        if ok:
            self.report, self.steps = report, [s["step"] for s in report["steps"]]
            self.data = (self.root / report["apk"]).read_bytes()
        return report

    def libraries(self):
        with ZipFile(self.root / self.report["apk"]) as z:
            return {n.removeprefix("lib/"): z.read(n) for n in z.namelist() if n.startswith("lib/")}

    def same_as_clean(self, what):
        """Builds the same sources from nothing in the same place, then puts the kept state back."""
        kept, aside = self.root / ".kiln", self.root / ".kiln-kept"
        incremental, steps = self.data, self.steps
        kept.rename(aside)
        try:
            self.build()
            assert self.data == incremental, f"{what}: {len(incremental)} bytes differ from a clean build's {len(self.data)}"
        finally:
            shutil.rmtree(kept, ignore_errors=True)
            aside.rename(kept)
        self.data, self.steps = incremental, steps


def names(*libraries):
    return {f"{abi}/lib{n}.so" for abi in ABIS for n in libraries}


def everywhere(libraries, name, text):
    return all(text.encode() in libraries[f"{abi}/lib{name}.so"] for abi in ABIS)


def objects(root):
    """When each object of ndk-build was made."""
    at = root / ".kiln/debug/viandk/native"
    return {str(f.relative_to(at)): f.stat().st_mtime_ns for f in at.rglob("*.o")}


def made_again(root, before):
    after = objects(root)
    return {Path(f).name for f, t in after.items() if before.get(f) != t}


def check_ndk_build(tools, root):
    engine_project(root, tools)
    kiln = Kiln(root, tools)
    kiln.build()
    first = kiln.data
    libraries = kiln.libraries()
    assert set(libraries) == names("viacmake", "viandk", "second", "greet", "more", "c++_shared"), sorted(libraries)
    assert everywhere(libraries, "viandk", "ndk-1own-1outside-1") and everywhere(libraries, "viandk", "c-1"), "own code"
    for abi in ABIS:
        assert tools.needed(libraries[f"{abi}/libviandk.so"], root) >= {"libmore.so", "libgreet.so", "libc++_shared.so"}
        assert tools.needed(libraries[f"{abi}/libviacmake.so"], root) >= {"libgreet.so", "libc++_shared.so"}
        # Stripped in the app, whole beside the objects.
        whole = root / f".kiln/debug/viandk/native/libs/{abi}/libviandk.so"
        assert b".debug_info" in whole.read_bytes() and b".debug_info" not in libraries[f"{abi}/libviandk.so"]
    kiln.build()
    assert not kiln.steps and kiln.data == first, kiln.steps
    kiln.same_as_clean("nothing changed")

    jni = root / "viandk/src/main/jni"
    before = objects(root)
    # A file from an archive or a stash may be older than what was made from its successor. Make alone would not look at it.
    replace(jni / "viandk.cpp", "ndk-1", "ndk-2")
    os.utime(jni / "viandk.cpp", (1_000_000_000, 1_000_000_000))
    kiln.build()
    assert kiln.steps == [":viandk native", ":app apk"], kiln.steps
    assert made_again(root, before) == {"viandk.o"}, made_again(root, before)
    changed = kiln.libraries()
    assert everywhere(changed, "viandk", "ndk-2own-1")
    assert {n for n in libraries if libraries[n] != changed[n]} == names("viandk")
    kiln.same_as_clean("a line of C++")

    # A header of the module, one outside of it, and new code for a pattern in the makefile.
    before = objects(root)
    replace(root / "viandk/src/main/include/own.h", "own-1", "own-2")
    replace(root / "shared/outside.h", "outside-1", "outside-2")
    kiln.build()
    assert kiln.steps == [":viandk native", ":app apk"] and made_again(root, before) == {"viandk.o"}, kiln.steps
    assert everywhere(kiln.libraries(), "viandk", "ndk-2own-2outside-2")
    write(jni / "found.cpp", 'extern "C" const char* found() { return "found-1"; }\n')
    kiln.build()
    assert everywhere(kiln.libraries(), "viandk", "found-1")
    kiln.same_as_clean("headers and a new file")
    # A new header that is found before the one used so far. No file that was read has changed.
    write(jni / "own.h", '#define OWN "own-3"\n')
    kiln.build()
    assert everywhere(kiln.libraries(), "viandk", "ndk-2own-3outside-2")
    kiln.same_as_clean("a header in front of another")
    # Without its source the code must leave the library. Every object that is still wanted is up to date, so make alone would not link again.
    (jni / "found.cpp").unlink()
    kiln.build()
    assert not everywhere(kiln.libraries(), "viandk", "found-1")
    kiln.same_as_clean("a removed file")

    # An error leaves nothing behind that a later build would trust.
    good = (jni / "second/second.c").read_text(encoding="utf-8")
    replace(jni / "plain.c", "c-1", "c-1x")
    write(jni / "second/second.c", "nonsense\n")
    failed = kiln.build(ok=False)
    assert "second.c" in json.dumps(failed), failed
    write(jni / "second/second.c", good)
    replace(jni / "plain.c", "c-1x", "c-1")
    os.utime(jni / "plain.c", (1_000_000_000, 1_000_000_000))
    kiln.build()
    assert everywhere(kiln.libraries(), "viandk", "c-1") and not everywhere(kiln.libraries(), "viandk", "c-1x")
    kiln.same_as_clean("an error and its end")

    # A library that the makefile does not name any more leaves the app, and so does what only it needed.
    text = (jni / "Android.mk").read_text(encoding="utf-8")
    start, end = text.index("include $(CLEAR_VARS)\nLOCAL_MODULE := second"), text.index("$(call import-module,prefab/more)")
    write(jni / "Android.mk", (text[:start] + text[end:]).replace("LOCAL_SHARED_LIBRARIES := more", "LOCAL_SHARED_LIBRARIES := greet"))
    replace(jni / "viandk.cpp", " + more_text()", "")
    replace(jni / "viandk.cpp", "#include <more/more.h>\n", "")
    kiln.build()
    assert "second" not in "".join(kiln.libraries()), sorted(kiln.libraries())
    assert not (root / ".kiln/debug/viandk/native/libs/arm64-v8a/libmore.so").exists()
    replace(root / "viandk/kiln.xdl", "FROM_CPP=1", "FROM_CPP=2")
    kiln.build()
    kiln.same_as_clean("a makefile and a flag")


def check_prefab(tools, root):
    engine_project(root, tools)
    kiln = Kiln(root, tools)
    kiln.build()
    # The library in the module's folder changes: both users of Prefab look at what it brings, here only ndk-build.
    aar(tools, root / "made/more", root / "viandk/libs/more.aar", "more", greeting="more-2", dependencies=["greet"])
    kiln.build()
    assert ":viandk native" in kiln.steps and ":viacmake native" not in kiln.steps, kiln.steps
    assert everywhere(kiln.libraries(), "more", "more-2")
    kiln.same_as_clean("another AAR")

    cpp = root / "viacmake/src/main/cpp"
    replace(cpp / "viacmake.cpp", "cmake-1", "cmake-2")
    kiln.build()
    assert kiln.steps == [":viacmake native", ":app apk"], kiln.steps
    assert everywhere(kiln.libraries(), "viacmake", "cmake-2")
    kiln.same_as_clean("a line of C++ for CMake")

    # Another name for the library: the old one must not stay in the app.
    replace(cpp / "CMakeLists.txt", "(viacmake ", "(renamed ")
    replace(cpp / "CMakeLists.txt", "project(renamed", "project(viacmake")
    kiln.build()
    assert set(kiln.libraries()) == names("renamed", "viandk", "second", "greet", "more", "c++_shared"), sorted(kiln.libraries())
    # The shared library is not linked any more, so the module does not bring it.
    replace(cpp / "CMakeLists.txt", "greet::greet ", "")
    replace(cpp / "viacmake.cpp", "greet_text()", '""')
    replace(cpp / "viacmake.cpp", "#include <greet/greet.h>\n", "")
    kiln.build()
    assert not (root / ".kiln/debug/viacmake/native/libs/arm64-v8a/libgreet.so").exists()
    kiln.same_as_clean("another target")

    # What does not fit is named where the build fails.
    replace(root / "viandk/kiln.xdl", 'cFlags', 'arguments ["APP_STL=c++_static"]\n    cFlags')
    replace(root / "viacmake/kiln.xdl", "  prefab {}\n", "")
    failed = json.dumps(kiln.build(ok=False))
    assert "greet" in failed and ":viacmake native" in failed, failed


def check_release(tools, root):
    engine_project(root, tools)
    kiln = Kiln(root, tools, "--variant", "release")
    kiln.build()
    libraries = kiln.libraries()
    assert set(libraries) == names("viacmake", "viandk", "second", "greet", "more", "c++_shared"), sorted(libraries)
    with ZipFile(root / kiln.report["nativeSymbols"]) as z:
        assert {n.removesuffix(".sym") for n in z.namelist()} >= names("viandk", "second", "viacmake"), z.namelist()
    replace(root / "viandk/src/main/jni/viandk.cpp", "ndk-1", "ndk-2")
    kiln.build()
    assert ":viandk native" in kiln.steps and ":viacmake native" not in kiln.steps, kiln.steps
    assert everywhere(kiln.libraries(), "viandk", "ndk-2")
    kiln.same_as_clean("a release")


def check_gradle(tools, root, gradle):
    """The same project in Gradle, imported. The libraries must be those of Android's plugin but for the id of the build, a hash that covers folders."""
    sources(root, tools)
    plugin = "9.3.2"
    abis = ", ".join(f'"{a}"' for a in ABIS)
    write(root / "settings.gradle", f"""pluginManagement {{ repositories {{ google(); mavenCentral(); gradlePluginPortal() }} }}
dependencyResolutionManagement {{ repositories {{ maven {{ url = uri("{(root / 'repo').as_uri()}") }}; google(); mavenCentral() }} }}
rootProject.name = "native"
include ":app", ":viacmake", ":viandk"
""")
    write(root / "gradle.properties", "android.useAndroidX=true\norg.gradle.jvmargs=-Xmx2g\n")
    write(root / "build.gradle", f'plugins {{ id "com.android.application" version "{plugin}" apply false; id "com.android.library" version "{plugin}" apply false }}\n')
    picks = ", ".join(f'"**/lib{n}.so"' for n in ("greet", "more", "c++_shared"))
    write(root / "app/build.gradle", f"""plugins {{ id "com.android.application" }}
android {{
    namespace "org.example.app"
    compileSdk 36
    ndkVersion "{tools.ndk.name}"
    defaultConfig {{ applicationId "org.example.app"; minSdk 24; targetSdk 36; versionCode 1; versionName "1" }}
    packaging {{ jniLibs {{ pickFirsts += [{picks}] }} }}
}}
dependencies {{ implementation project(":viacmake"); implementation project(":viandk") }}
""")
    library = """plugins {{ id "com.android.library" }}
android {{
    namespace "org.example.{name}"
    compileSdk 36
    ndkVersion "{ndk}"
    buildFeatures {{ prefab true }}
    defaultConfig {{ minSdk 24; externalNativeBuild {{ {tool} {{ abiFilters {abis}; {settings} }} }} }}
    externalNativeBuild {{ {tool} {{ path "{path}" }} }}
}}
dependencies {{ implementation "org.example:greet:1.2.3"{more} }}
"""
    write(root / "viacmake/build.gradle", library.format(name="viacmake", ndk=tools.ndk.name, tool="cmake", abis=abis, more="",
          path="src/main/cpp/CMakeLists.txt", settings='arguments "-DANDROID_STL=c++_shared"; cppFlags "-DFROM_CMAKE=1"'))
    # Gradle takes no AAR from a folder in a library, so this one comes from the repository.
    shutil.copytree(root / "repo/org/example/greet", root / "repo/org/example/more")
    for f in (root / "repo/org/example/more/1.2.3").iterdir():
        f.rename(f.with_name(f.name.replace("greet", "more")))
    (root / "viandk/libs/more.aar").rename(root / "repo/org/example/more/1.2.3/more-1.2.3.aar")
    replace(root / "repo/org/example/more/1.2.3/more-1.2.3.pom", "<artifactId>greet", "<artifactId>more")
    write(root / "viandk/build.gradle", library.format(name="viandk", ndk=tools.ndk.name, tool="ndkBuild", abis=abis, more='; implementation "org.example:more:1.2.3"',
          path="src/main/jni/Android.mk", settings='cFlags "-DFROM_C=0"; cppFlags "-DFROM_CPP=1"'))
    env = dict(os.environ, ANDROID_HOME=str(tools.sdk), PATH=f"{Path(gradle).resolve().parent}{os.pathsep}{os.environ['PATH']}")
    built = subprocess.run([str(gradle), "-q", ":app:assembleDebug"], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    assert built.returncode == 0, built.stdout[-6000:]

    def bring(*options):
        return subprocess.run(["kiln", "import", "--variant", "debug", *options], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    # Gradle says file:/ for a repository in a folder, which Kiln does not take. Only this test has one.
    first = bring()
    assert "is not the address of a repository" in first.stdout, first.stdout
    replace(root / "kiln.xdl", '"file:/', '"file:///')
    done = bring("--model", ".kiln/gradle.json")
    assert "ndk-build" not in done.stdout and "prefab" not in done.stdout and "CMake" not in done.stdout, done.stdout
    assert done.returncode == 0, done.stdout
    text = (root / "viandk/kiln.xdl").read_text(encoding="utf-8")
    assert 'ndkBuild "src/main/jni/Android.mk"' in text and "prefab {}" in text, text
    # The plugin's own Kotlin is older than what Kiln can start. There is no Kotlin here.
    text = (root / "kiln.xdl").read_text(encoding="utf-8")
    kotlin = re.search(r'^kotlin *= *"(.+)"', (EXAMPLE / "gradle/libs.versions.toml").read_text(encoding="utf-8"), re.M).group(1)
    write(root / "kiln.xdl", re.sub(r'kotlin "[\d.]+"', f'kotlin "{kotlin}"', text))
    kiln = Kiln(root, tools)
    kiln.build()
    ours = kiln.libraries()
    with ZipFile(root / "app/build/outputs/apk/debug/app-debug.apk") as z:
        theirs = {n.removeprefix("lib/"): z.read(n) for n in z.namelist() if n.startswith("lib/")}
    assert set(ours) == set(theirs), (sorted(ours), sorted(theirs))

    def without_id(data):
        file = root / "compare.so"
        file.write_bytes(data)
        tools.run("llvm-objcopy", "--remove-section=.note.gnu.build-id", file)
        return file.read_bytes()
    different = [n for n in ours if without_id(ours[n]) != without_id(theirs[n])]
    assert not different, different


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="also compare with Android's plugin, run by this Gradle")
    parser.add_argument("--ndk", help="the version of the NDK, a folder in the SDK; without it, the newest")
    args = parser.parse_args()
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not sdk:
        sys.exit("ANDROID_HOME is not set")
    ndk = find_ndk(Path(sdk), args.ndk)
    if ndk is None:
        print(f"skipped: needs {f'the NDK {args.ndk}' if args.ndk else 'an NDK'} and CMake {CMAKE} in {sdk}. Install them with: sdkmanager \"ndk;27.1.12297006\" \"cmake;{CMAKE}\"")
        return
    tools = Tools(Path(sdk), ndk)
    checks = {"ndk-build": check_ndk_build, "Prefab": check_prefab, "release": check_release}
    if args.gradle:
        checks["Gradle"] = lambda t, r: check_gradle(t, r, args.gradle.resolve())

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
        for name, run in runs.items():
            try:
                print(f"{name}: passed in {run.result():.0f} s", flush=True)
            except Exception:
                failed = True
                print(f"{name}: FAILED\n{traceback.format_exc()}", flush=True)
    if failed:
        sys.exit(1)
    print(f"Native code with ndk-build, CMake and Prefab: all checks passed (NDK {ndk.name})")


if __name__ == "__main__":
    main()
