#!/usr/bin/env python3
"""Build KotlinConf :app:shared and compare with a prebuilt, read-only Gradle reference."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kotlinconf_core import CORE_XDL, REVISION, contents, digest, run
from kotlinconf_ui import compare_files, prepare as prepare_ui, sha

MODULE = Path("app/shared")
PREFIX = "composeResources/org.jetbrains.kotlinconf.generated.resources/"
GENERATED = "org/jetbrains/kotlinconf/generated/resources/"
ABOUT = Path("build/generated/aboutLibraries/androidMain/res/raw/aboutlibraries.json")
# Match Gradle's plugin order so that serialized routes get the same generated fields.
SHARED_XDL = '''kmpLibrary {
  java 11
  kotlin {
    moduleName "KotlinConfApp.app:shared"
    compilerArguments [
      "-Xexpect-actual-classes",
      "-Xcompiler-plugin-order=org.jetbrains.kotlinx.serialization>androidx.compose.compiler.plugins.kotlin",
    ]
  }
  jvm { java 21 }
  android { namespace "org.jetbrains.kotlinconf", compileSdk 37, compileSdkMinor 2, minSdk 28 }
  iosSimulatorArm64 { framework { baseName "shared", isStatic true } }
  iosArm64 { framework { baseName "shared", isStatic true } }
  compose {}
  composeResources { packageOfResClass "org.jetbrains.kotlinconf.generated.resources" }
  serialization {}
  metro { version "1.6.1" }
  customSourceSets [
    nonAndroidMain: { dependsOn ["commonMain"] },
    nonWebMain: { dependsOn ["commonMain"], implementation [:libs.okio] },
  ]
  commonMain {
    api [
      :projects.core, :projects.app.ui-components,
      :libs.compose.runtime, :libs.compose.foundation, :libs.compose.animation,
      :libs.compose.components.resources,
      :libs.ktor.client.logging, :libs.ktor.serialization.kotlinx.json,
      :libs.ktor.client.content.negotiation, :libs.ktor.utils,
      :libs.kmpnotifier.local, :libs.kmpnotifier.push.firebase,
    ]
    implementation [
      :libs.compose.ui.tooling.preview, :libs.metrox.viewmodel.compose,
      :libs.kotlinx.datetime, :libs.androidx.lifecycle.runtime.compose,
      :libs.androidx.navigation3.ui, :libs.androidx.lifecycle.viewmodel.navigation3,
      :libs.ktor.client.core, :libs.aboutlibraries.core, :libs.coil.compose,
      :libs.settings, :libs.settings.serialization, :libs.settings.observable,
      :libs.settings.coroutines, :libs.doistx.normalize,
    ]
  }
  compilerPlugins [
    {
      id "org.jetbrains.kotlin.powerassert"
      dep "org.jetbrains.kotlin:kotlin-power-assert-compiler-plugin-embeddable:2.5.0"
      testsOnly true
      options [
        "function=kotlin.test.assertTrue", "function=kotlin.test.assertFalse",
        "function=kotlin.test.assertEquals", "function=kotlin.test.assertNotEquals",
        "function=kotlin.test.assertNull", "function=kotlin.test.assertNotNull",
      ]
    },
  ]
  commonTest { implementation [:libs.kotlin.test, :libs.settings.test, :libs.kotlinx.coroutines.test] }
  jvmTest { implementation ["org.jetbrains.kotlin:kotlin-power-assert-runtime:2.5.0", :libs.kotlin.test, :libs.kotlinx.coroutines.test] }
  androidMain {
    dependsOn ["commonMain", "nonWebMain"]
    implementation [:libs.android.svg, :libs.androidx.preference, :libs.ktor.client.okhttp, :libs.metrox.android]
    runtimeOnly [:libs.compose.ui.tooling]
  }
  jvmMain {
    dependsOn ["commonMain", "nonAndroidMain", "nonWebMain"]
    implementation [:libs.ktor.client.okhttp, :libs.slf4j.nop]
  }
  iosMain {
    dependsOn ["appleMain", "nonAndroidMain", "nonWebMain"]
    implementation [:libs.kotlinx.coroutines.core, :libs.ktor.client.darwin]
  }
}
'''


def prepare(source, tmp, android=True):
    """Archive the pinned sources. Only the disposable Kiln copy receives XDL and generated files."""
    gradle, kiln = prepare_ui(source, tmp)
    # Preserve only these two runtime settings for the optional native framework link.
    settings = [line for line in (gradle / "gradle.properties").read_text().splitlines()
                if line.startswith(("kotlin.native.binary.gc=", "kotlin.native.binary.smallBinary="))]
    if settings != ["kotlin.native.binary.gc=cms", "kotlin.native.binary.smallBinary=true"]:
        raise ValueError("Unexpected native runtime settings in the pinned Gradle build")
    (kiln / "gradle.properties").write_text("\n".join(settings) + "\n")
    core = CORE_XDL.replace("  java 11", '  kotlin { moduleName "KotlinConfApp:core" }\n  java 11')
    for module, config in [(Path("core"), core), (MODULE, SHARED_XDL)]:
        shutil.copytree(gradle / module / "src", kiln / module / "src")
        (kiln / module / "kiln.xdl").write_text(config)
    if android:
        # This plugin also maintains a separate, committed full license list in composeResources/files.
        # Its generated Android resource is an empty JSON index at the pinned revision.
        index = source / MODULE / ABOUT
        empty_index = b'{"libraries":[],"licenses":{}}'
        if index.exists() and index.read_bytes() != empty_index:
            raise ValueError(f"Unexpected AboutLibraries Android index at {index}")
        copied = kiln / MODULE / "src/androidMain/res/raw/aboutlibraries.json"
        copied.parent.mkdir(parents=True, exist_ok=True)
        copied.write_bytes(empty_index)
        print("Staged the pinned empty AboutLibraries Android index. The Compose license list is unchanged.")
    return gradle, kiln


def compare_classes(platform, reference, product, env):
    """Compare the actual runtime classpath. Gradle's compile-only Android JAR also has R stubs."""
    def classes(path):
        return {n: b for n, b in contents(path).items() if n.endswith(".class")}

    expected, actual = classes(reference), classes(product)
    count, version = (775, 65) if platform == "jvm" else (790, 55)
    if len(expected) != count or expected.keys() != actual.keys():
        raise ValueError(f"{platform} expected {count} matching classes, found {len(expected)} and {len(actual)}")
    if any(int.from_bytes(data[6:8], "big") != version for data in actual.values()):
        raise ValueError(f"{platform} expected class major version {version}")
    generated = sorted(n[:-6].replace("/", ".") for n in expected if n.startswith(GENERATED))
    if len(generated) != 13 or not any("MetroFactory" in n for n in actual):
        raise ValueError(f"{platform} missing generated resources or Metro factories")

    def handwritten_and_plugins(entries):
        return {n: b for n, b in entries.items() if not n.startswith(GENERATED)}

    def api(path):
        return subprocess.check_output(["javap", "-public", "-s", "-classpath", path, *generated], env=env)

    compare_files(f"{platform} non-resource classes", handwritten_and_plugins(expected),
                  handwritten_and_plugins(actual))
    signatures = api(reference)
    if signatures != api(product):
        raise ValueError(f"{platform} Compose accessor APIs differ")
    return {"classes": count, "generated_classes": len(generated), "generated_api_sha256": sha(signatures),
            "non_resource_sha256": digest(handwritten_and_plugins(actual))}


def resources(files, prefix):
    found = {n[len(prefix):]: data for n, data in files.items() if n.startswith(prefix)}
    if len(found) != 154 or "files/aboutlibraries.json" not in found:
        raise ValueError(f"Expected 154 files including the Compose license list under {prefix}")
    return found


def compare_android(reference, product, env, tmp):
    aar = contents(product)
    classes = tmp / "shared-classes.jar"
    classes.write_bytes(aar["classes.jar"])
    expected = reference / "intermediates/runtime_library_classes_dir/androidMain/bundleLibRuntimeToDirAndroidMain"
    result = compare_classes("android", expected, classes, env)
    assets = resources(aar, "assets/" + PREFIX)
    original = reference / "intermediates/assets/androidMain/mergeAndroidMainAssets" / PREFIX
    compare_files("Android Compose assets", contents(original), assets)
    raw = reference / "intermediates/packaged_res/androidMain/packageAndroidMainResources/res/raw/aboutlibraries.json"
    if aar.get("res/raw/aboutlibraries.json") != raw.read_bytes():
        raise ValueError("Gradle and Kiln packaged different Android AboutLibraries indexes")
    result["resource_sha256"] = digest(assets)
    return result


def compare_jvm(reference, product, env):
    jar = reference / "libs/shared-jvm.jar"
    result = compare_classes("jvm", jar, product, env)
    files = resources(contents(product), PREFIX)
    compare_files("JVM Compose resources", resources(contents(jar), PREFIX), files)
    result["resource_sha256"] = digest(files)
    return result


def compare_native(source, product, env):
    reference = source / MODULE / "build/classes/kotlin/iosSimulatorArm64/main/klib/shared"
    home = Path(env.get("KILN_KONAN_HOME", Path.home() / ".konan/kotlin-native-prebuilt-macos-aarch64-2.5.0"))

    def abi(path):
        manifest = contents(path)["default/manifest"].splitlines()
        if b"native_targets=ios_simulator_arm64" not in manifest or b"compiler_version=2.5.0" not in manifest:
            raise ValueError(f"Unexpected native compiler or target in {path}")
        return subprocess.check_output([home / "bin/klib", "dump-abi", path], env=env)

    signatures = abi(reference)
    if not signatures or signatures != abi(product):
        raise ValueError("Kotlin/Native simulator ABI differs")
    expected = {}
    for name in ["ui-components", "shared"]:
        jar = source / f"app/{name}/build/libs/{name}-jvm.jar"
        expected.update({n: b for n, b in contents(jar).items() if n.startswith("composeResources/")})
    actual = contents(product.parent / "compose-resources")
    if len(expected) != 272:
        raise ValueError(f"Expected 272 staged Compose files from both libraries, got {len(expected)}")
    compare_files("Native staged resources", expected, actual)
    return {"abi_sha256": sha(signatures), "resource_sha256": digest(actual)}


def compare_framework(reference, product, env):
    """Compare the ARM64 static framework, including Kotlin/Native debugger support."""
    gradle = reference / "bin/iosSimulatorArm64/debugFramework/shared.framework"
    header = (product / "Headers/shared.h").read_bytes()
    if not header or header != (gradle / "Headers/shared.h").read_bytes():
        raise ValueError("Objective-C framework headers differ")
    if (product / "Modules/module.modulemap").read_bytes() != (gradle / "Modules/module.modulemap").read_bytes():
        raise ValueError("Objective-C module maps differ")

    def symbols(framework):
        library = framework / "shared"
        with library.open("rb") as f:
            if f.read(8) != b"!<arch>\n":
                raise ValueError(f"Expected a static framework archive at {library}")
        archs = subprocess.check_output(["lipo", "-archs", library], env=env).split()
        if archs != [b"arm64"]:
            raise ValueError(f"Unexpected architecture for {library}")
        # nm -gU includes private symbols from dependency caches. Read Mach-O
        # visibility to distinguish those from the framework's exported symbols.
        names = set()
        for row in subprocess.check_output(["nm", "-mgU", library], env=env).splitlines():
            flags, marker, name = row.partition(b" external ")
            if marker and b"private" not in flags and b"automatically hidden" not in name:
                names.add(name.rsplit(None, 1)[-1])
        return names

    expected = symbols(gradle)
    actual = symbols(product)
    missing, extra = expected - actual, actual - expected
    if missing or extra:
        raise ValueError(f"Framework exports differ, {len(missing)} missing and {len(extra)} extra, "
                         f"e.g. {sorted(missing | extra)[:3]}")
    objc = sum(name.startswith(b"_OBJC_") for name in actual)
    if not objc or b"_Konan_DebugPrint" not in actual:
        raise ValueError("Expected Objective-C and debugger exports in the shared framework")
    print(f"Framework header and all {len(actual)} exports match, including {objc} Objective-C symbols.")
    return {"header_sha256": sha(header), "objc_exports": objc, "exports": len(actual),
            "export_sha256": sha(b"\n".join(sorted(actual)))}


def check(source, kiln, binary, env, targets, offline, framework=False):
    """Build each platform separately so compiler memory stays bounded."""
    reference = source / MODULE / "build"
    result = {}
    setup = ["--offline"] if offline else []
    run(kiln, [binary, "lock", *setup], env)
    for target in targets:
        print(f"Building :app:shared for {target}", flush=True)
        command = [binary, "build", ":app:shared", "--target", target, "--locked", "--json"]
        if target == "iosSimulatorArm64":
            command.extend(["--framework", "--variant", "debug"] if framework else ["--klib"])
        try:
            run(kiln, [*command, *setup], env)
            second = subprocess.check_output([*command, "--offline"], cwd=kiln, env=env, text=True)
            build = json.loads(second)
            if build["steps"]:
                raise ValueError(f"Unexpected {target} work on the unchanged offline build: {build['steps']}")
            if target == "jvm":
                report = compare_jvm(reference, Path(build["jar"]), env)
            elif target == "android":
                report = compare_android(reference, Path(build["aar"]), env, kiln.parent)
            else:
                report = compare_native(source, Path(build["klib"]), env)
                if framework:
                    report["framework"] = compare_framework(reference, Path(build["framework"]), env)
            archive = build["klib"] if target == "iosSimulatorArm64" else build["artifact"]
            report["archive_sha256"] = sha(Path(archive).read_bytes())
            result[target] = report
            print(f"{target} passed the Gradle comparison and unchanged offline build", flush=True)
        finally:
            run(kiln, [binary, "stop"], env)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, epilog=(
        "Use a prebuilt reference at the pinned commit. Gradle tasks for all three targets are "
        ":app:ui-components:jvmJar :app:shared:jvmJar :app:androidApp:assembleDebug "
        ":app:shared:compileKotlinIosSimulatorArm64. This script does not run Gradle."))
    parser.add_argument("source", type=Path, help="read-only JetBrains/kotlinconf-app clone with Gradle outputs")
    parser.add_argument("--kiln", type=Path, default=os.getenv("KILN") or
                        Path(__file__).resolve().parents[1] / "target/release/kiln")
    platforms = ["jvm", "android", "iosSimulatorArm64"]
    parser.add_argument("--target", action="append", choices=platforms, help="repeat to select a subset")
    parser.add_argument("--framework", action="store_true",
                        help="also link and compare with :app:shared:linkDebugFrameworkIosSimulatorArm64")
    parser.add_argument("--offline", action="store_true", help="require cached dependencies during setup")
    parser.add_argument("--out", type=Path, help="write verified output digests as JSON")
    args = parser.parse_args()
    targets = args.target or platforms
    if args.framework and "iosSimulatorArm64" not in targets:
        parser.error("--framework requires the iosSimulatorArm64 target")
    env = dict(os.environ, KILN_CACHE="off", KILN_THREADS="2")
    for key in ("CI", "KILN_OUT", "KILN_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME") or not env.get("ANDROID_HOME"):
        parser.error("set JAVA_HOME to JDK 21 and ANDROID_HOME to an SDK with platform 37.2")
    env["PATH"] = os.pathsep.join([str(Path(env["JAVA_HOME"]) / "bin"), env["PATH"]])
    source = args.source.resolve()
    binary = str(args.kiln.resolve())
    with TemporaryDirectory(prefix="kiln-kotlinconf-shared-") as work:
        gradle, kiln = prepare(source, Path(work).resolve(), android="android" in targets)
        for path in ["core/src", "app/ui-components/src", "app/shared/src"]:
            compare_files(f"Pinned {path}", contents(gradle / path), contents(source / path))
        products = check(source, kiln, binary, env, targets, args.offline, args.framework)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        report = {"revision": REVISION, "kiln_sha256": sha(Path(binary).read_bytes()), "products": products}
        args.out.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
