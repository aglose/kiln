#!/usr/bin/env python3
"""Build and check the pinned KotlinConf UI library. See ../KOTLINCONF_UI.md."""
import argparse
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kotlinconf_core import REVISION, ROOT_XDL, TARGETS, contents, digest, run

MODULE = Path("app/ui-components")
PACKAGE = "org.jetbrains.kotlinconf.ui.generated.resources"
PREFIX = f"composeResources/{PACKAGE}/"
GENERATED = PACKAGE.replace(".", "/") + "/"
GERMAN = "values-de/strings.commonMain.cvr"
SOURCE = MODULE / "src/commonMain/composeResources/values-de/strings.xml"
GRADLE = ["./gradlew", ":app:ui-components:jvmJar", ":app:ui-components:bundleAndroidMainAar",
          ":app:ui-components:compileKotlinIosSimulatorArm64", "--configuration-cache", "--no-build-cache"]
UI_XDL = '''kmpLibrary {
  java 11
  kotlin { moduleName "KotlinConfApp.app:ui-components", compilerArguments ["-Xexpect-actual-classes"] }
  jvm { java 21 }
  android { namespace "com.jetbrains.kotlinconf.ui", compileSdk 37, compileSdkMinor 2, minSdk 28 }
  iosSimulatorArm64 {}
  iosArm64 {}
  compose {}
  composeResources {
    packageOfResClass "org.jetbrains.kotlinconf.ui.generated.resources"
    nameOfResClass "UiRes"
    publicResClass true
  }
  customSourceSets [nonAndroidMain: { dependsOn ["commonMain"] }]
  commonMain {
    api [
      :libs.compose.runtime, :libs.compose.foundation, :libs.compose.animation,
      :libs.compose.components.resources,
    ]
    implementation [
      :libs.compose.material.ripple, :libs.compose.ui.tooling.preview,
      :libs.coil.compose, :libs.coil.network.ktor3, :libs.coil.svg,
      :libs.androidx.lifecycle.runtime.compose, :libs.androidx.lifecycle.viewmodel.compose,
      :libs.multiplatform.markdown.renderer,
    ]
  }
  androidMain {
    implementation [:libs.ktor.client.okhttp]
    runtimeOnly [:libs.compose.ui.tooling]
  }
  jvmMain {
    dependsOn ["commonMain", "nonAndroidMain"]
    implementation [:libs.ktor.client.okhttp]
  }
  iosMain {
    dependsOn ["appleMain", "nonAndroidMain"]
    implementation [:libs.ktor.client.darwin]
  }
}
'''

# Exercise the actual public UiRes collectors, including qualifiers and byte ranges
# into the compiled values files. Compose's ResourceItem has a stable rendering in 1.13.0.
COLLECTORS = '''import java.util.*;
import org.jetbrains.compose.resources.Resource;
import org.jetbrains.kotlinconf.ui.generated.resources.ActualResourceCollectorsKt;
import org.jetbrains.kotlinconf.ui.generated.resources.UiRes;

class Check {
  public static void main(String[] args) {
    var res = UiRes.INSTANCE;
    var items = new TreeSet<String>();
    for (var map : List.of(
        ActualResourceCollectorsKt.getAllDrawableResources(res),
        ActualResourceCollectorsKt.getAllFontResources(res),
        ActualResourceCollectorsKt.getAllStringResources(res),
        ActualResourceCollectorsKt.getAllPluralStringResources(res),
        ActualResourceCollectorsKt.getAllStringArrayResources(res))) {
      map.forEach((key, value) -> {
        Resource resource = value;
        for (var item : resource.getItems$components_resources_library()) {
          items.add(key + " " + resource.getId$components_resources_library() + " " + item);
        }
      });
    }
    items.forEach(System.out::println);
  }
}
'''


def prepare(source, tmp):
    gradle, tandoor = tmp / "gradle", tmp / "tandoor"
    gradle.mkdir()
    archive = tmp / "project.zip"
    subprocess.run(["git", "-C", source, "archive", "--format=zip", "-o", archive, REVISION], check=True)
    with ZipFile(archive) as z:
        z.extractall(gradle)
    (gradle / "gradlew").chmod(0o755)
    shutil.copytree(gradle / MODULE / "src", tandoor / MODULE / "src")
    (tandoor / "gradle").mkdir()
    shutil.copyfile(gradle / "gradle/libs.versions.toml", tandoor / "gradle/libs.versions.toml")
    (tandoor / "tandoor.xdl").write_text(ROOT_XDL.replace("kotlinconf-core", "kotlinconf-ui"))
    (tandoor / MODULE / "tandoor.xdl").write_text(UI_XDL)
    (tmp / "Check.java").write_text(COLLECTORS)
    return gradle, tandoor


def runtime(env):
    # Both runtimes come from the pinned Gradle build. Check the exact files before
    # launching the same JVM probe against Gradle's and Tandoor's JARs.
    modules = Path(env.get("GRADLE_USER_HOME", Path.home() / ".gradle")) / "caches/modules-2/files-2.1"
    jars = []
    for path, sha256 in [
        ("org.jetbrains.compose.components/components-resources-desktop/1.13.0/*/library-desktop-1.13.0.jar",
         "50250413b91dd1393d9562e4578c66c08bf7802d54bb815bdc5bf0274a9b639e"),
        ("org.jetbrains.kotlin/kotlin-stdlib/2.5.0/*/kotlin-stdlib-2.5.0.jar",
         "6163cdd7e635d01bf9f0329f9b4e7f67bb46454497c235e82d129fee470183a7"),
    ]:
        jar = next((p for p in modules.glob(path) if sha(p.read_bytes()) == sha256), None)
        if not jar:
            raise ValueError(f"Missing pinned runtime {path} in {modules}")
        jars.append(jar)
    return jars


def sha(data):
    return hashlib.sha256(data).hexdigest()


def compare_files(label, left, right):
    different = sorted(k for k in left.keys() | right.keys() if left.get(k) != right.get(k))
    if different:
        raise ValueError(f"{label} differs in {len(different)} entries, e.g. {different[:4]}")


def inspect(root, env):
    if root.name == "tandoor":
        out = root / ".tandoor"
        jar = out / "debug/app/ui-components@jvm/ui-components.jar"
        aar = out / "debug/app/ui-components/ui-components-debug.aar"
        klib = out / "iosSimulatorArm64/app/ui-components/ui-components.klib"
    else:
        out = root / MODULE / "build"
        jar = out / "libs/ui-components-jvm.jar"
        aar = out / "outputs/aar/ui-components.aar"
        klib = out / "classes/kotlin/iosSimulatorArm64/main/klib/ui-components"

    jvm, android = contents(jar), contents(aar)
    resources = {n[len(PREFIX):]: b for n, b in jvm.items() if n.startswith(PREFIX)}
    if len(resources) != 118 or GERMAN not in resources:
        raise ValueError(f"{jar} expected 118 resource files including {GERMAN}, found {len(resources)}")
    prefix = "assets/" + PREFIX
    compare_files(f"{aar} assets", resources, {n[len(prefix):]: b for n, b in android.items() if n.startswith(prefix)})
    if root.name == "tandoor":
        native_resources = klib.parent / "compose-resources" / PREFIX
        compare_files("native staged resources", resources, contents(native_resources))

    def output(*cmd):
        return subprocess.check_output(cmd, env=env)

    classpath = os.pathsep.join(map(str, [jar, *runtime(env)]))
    items = output("java", "-cp", classpath, root.parent / "Check.java")
    if len(items.splitlines()) != 176:
        raise ValueError(f"{jar} expected 176 collector entries")
    result = {"collector_sha256": sha(items), "resource_sha256": digest(resources)}
    if root.name == "tandoor":
        result["archive_sha256"] = {p.suffix[1:]: sha(p.read_bytes()) for p in (jar, aar, klib)}
    classes_jar = root.parent / f"{root.name}-classes.jar"
    classes_jar.write_bytes(android["classes.jar"])
    for name, file, version in [("jvm", jar, 65), ("android", classes_jar, 55)]:
        classes = {n: b for n, b in contents(file).items() if n.endswith(".class")}
        if len(classes) != 139 or any(int.from_bytes(b[6:8], "big") != version for b in classes.values()):
            raise ValueError(f"Expected 139 classes with major version {version} in {file}")
        names = sorted(n[:-6].replace("/", ".") for n in classes)
        api = output("javap", "-public", "-s", "-classpath", file, *names)
        source_classes = {n: b for n, b in classes.items() if not n.startswith(GENERATED)}
        if len(source_classes) != 127:
            raise ValueError(f"Expected 127 non-resource classes in {file}")
        result[name] = {
            "class_sha256": digest(classes),
            "source_class_sha256": digest(source_classes),
            "inventory_sha256": sha("\n".join(names).encode()),
            "public_api_sha256": sha(api),
        }
    home = Path(env.get("TANDOOR_KONAN_HOME", Path.home() / ".konan/kotlin-native-prebuilt-macos-aarch64-2.5.0"))
    native = contents(klib)
    manifest = native["default/manifest"].splitlines()
    if b"native_targets=ios_simulator_arm64" not in manifest or b"compiler_version=2.5.0" not in manifest:
        raise ValueError(f"{klib} wrong Kotlin/Native version or target")
    result["native_abi_sha256"] = sha(output(home / "bin/klib", "dump-abi", klib))
    result["native_sha256"] = digest(native)
    return result, resources


def compare(gradle, tandoor):
    left, right = gradle[0], tandoor[0]
    compare_files("Gradle and Tandoor resources", gradle[1], tandoor[1])
    for key in ("collector_sha256", "native_abi_sha256"):
        if left[key] != right[key]:
            raise ValueError(f"Gradle and Tandoor differ in {key}")
    for platform in ("jvm", "android"):
        for key in ("inventory_sha256", "public_api_sha256", "source_class_sha256"):
            if left[platform][key] != right[platform][key]:
                raise ValueError(f"Gradle and Tandoor differ in {platform} {key}")


def check(gradle, tandoor, binary, env, offline):
    setup = ["--offline"] if offline else []
    run(tandoor, [binary, "lock", *setup], env)
    command = [binary, "build", ":app:ui-components", *TARGETS, "--locked"]
    results = {}
    original = (gradle / SOURCE).read_bytes()
    if original.count(b"Kurzvortrag") != 1:
        raise ValueError("Unexpected pinned German strings")
    edited = original.replace(b"Kurzvortrag", b"Kurzvortrag zum Test")
    try:
        for phase, data in [("baseline", original), ("edit", edited), ("undo", original)]:
            flags = setup if phase == "baseline" else ["--offline"]
            pair = []
            for root, args in ((gradle, GRADLE), (tandoor, command)):
                print(f"{phase} {root.name}", flush=True)
                if phase != "baseline":
                    (root / SOURCE).write_bytes(data)
                run(root, [*args, *flags], env)
                pair.append(inspect(root, env))
            compare(*pair)
            results[phase] = {"gradle": pair[0][0], "tandoor": pair[1][0]}
            if phase == "baseline":
                resources = pair[0][1]
            elif phase == "edit":
                if resources[GERMAN] == pair[0][1][GERMAN]:
                    raise ValueError("German edit did not reach the packaged files")
                compare_files("Unedited resources", {**resources, GERMAN: pair[0][1][GERMAN]}, pair[0][1])
                for key in ("collector_sha256", "native_sha256"):
                    if results[phase]["tandoor"][key] == results["baseline"]["tandoor"][key]:
                        raise ValueError(f"Stale {key} after the edit")
                run(tandoor, [binary, "stop"], env)
                shutil.rmtree(tandoor / ".tandoor")
                run(tandoor, [*command, "--offline"], env)
                compare_files("Incremental and clean Tandoor builds", pair[1][0], inspect(tandoor, env)[0])
            else:
                compare_files("Tandoor baseline and undo", results["baseline"]["tandoor"], results[phase]["tandoor"])
    finally:
        run(tandoor, [binary, "stop"], env)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="clone of JetBrains/kotlinconf-app")
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    parser.add_argument("--offline", action="store_true", help="require cached dependencies at setup too")
    parser.add_argument("--out", type=Path, help="write product digests as JSON")
    args = parser.parse_args()
    env = dict(os.environ, TANDOOR_CACHE="off")
    env.setdefault("TANDOOR_THREADS", "2")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME") or not env.get("ANDROID_HOME"):
        parser.error("set JAVA_HOME to JDK 21 and ANDROID_HOME to an SDK with platform 37.2")
    env["PATH"] = os.pathsep.join([str(Path(env["JAVA_HOME"]) / "bin"), env["PATH"]])
    binary = str(args.tandoor.resolve())
    binary_hash = sha(Path(binary).read_bytes())
    with TemporaryDirectory(prefix="tandoor-kotlinconf-ui-") as work:
        roots = prepare(args.source.resolve(), Path(work).resolve())
        result = check(*roots, binary, env, args.offline)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        if sha(Path(binary).read_bytes()) != binary_hash:
            raise ValueError("The Tandoor binary changed during the comparison")
        report = {"revision": REVISION, "tandoor_sha256": binary_hash, "phases": result}
        args.out.write_text(json.dumps(report, indent=2) + "\n")
    print("KotlinConf UI resources, collectors, JVM/Android APIs and iOS simulator ABI passed edit, clean and undo checks.")


if __name__ == "__main__":
    main()
