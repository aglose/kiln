"""End-to-end verification of AIDL compilation and Java annotationProcessor / testAnnotationProcessor."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def tandoor_bin():
    found = shutil.which("tandoor")
    if found:
        return found
    candidate = Path(__file__).resolve().parents[1] / "target/debug/tandoor"
    if candidate.is_file():
        return str(candidate)
    raise RuntimeError("tandoor binary not found on PATH or at engine/target/debug/tandoor")


def tandoor_env(extra=None):
    env = dict(os.environ)
    if not env.get("ANDROID_HOME") and not env.get("ANDROID_SDK_ROOT"):
        default_sdk = Path.home() / "Library/Android/sdk"
        if default_sdk.is_dir():
            env["ANDROID_HOME"] = str(default_sdk)
    if extra:
        env.update(extra)
    return env


def tandoor(root, *args, env=None, ok=True):
    result = subprocess.run(
        [tandoor_bin(), *args, "--json"],
        cwd=root,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=tandoor_env(env),
    )
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, report, result.stderr)
    return report


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def tree_hashes(root):
    root = Path(root)
    return {
        str(p.relative_to(root)): sha256(p)
        for p in sorted(root.rglob("*"))
        if p.is_file()
    }


def check_aidl():
    with TemporaryDirectory() as directory:
        root = Path(directory) / "aidl-example"
        shutil.copytree(
            Path(__file__).resolve().parents[1] / "example",
            root,
            ignore=shutil.ignore_patterns(".tandoor"),
        )
        greeting = root / "greeting"
        app = root / "app"

        # Enable aidl {} in both library (:greeting) and application (:app).
        for module_dir in (greeting, app):
            xdl = module_dir / "tandoor.xdl"
            text = xdl.read_text(encoding="utf-8")
            xdl.write_text(text.rstrip()[:-1] + "\n  aidl {}\n}\n", encoding="utf-8")

        # Library AIDL: non-structured parcelable declaration + structured parcelable + interface + removable interface.
        lib_aidl = greeting / "src/main/aidl/tandoor/example/greeting"
        lib_java = greeting / "src/main/java/tandoor/example/greeting"
        lib_aidl.mkdir(parents=True)
        lib_java.mkdir(parents=True)

        (lib_aidl / "GreetingMeta.aidl").write_text(
            "package tandoor.example.greeting;\nparcelable GreetingMeta;\n",
            encoding="utf-8",
        )
        (lib_java / "GreetingMeta.java").write_text(
            """package tandoor.example.greeting;

import android.os.Parcel;
import android.os.Parcelable;

public final class GreetingMeta implements Parcelable {
    public final String tag;
    public GreetingMeta(String tag) { this.tag = tag; }
    private GreetingMeta(Parcel in) { this.tag = in.readString(); }
    @Override public int describeContents() { return 0; }
    @Override public void writeToParcel(Parcel dest, int flags) { dest.writeString(tag); }
    public static final Creator<GreetingMeta> CREATOR = new Creator<GreetingMeta>() {
        @Override public GreetingMeta createFromParcel(Parcel in) { return new GreetingMeta(in); }
        @Override public GreetingMeta[] newArray(int size) { return new GreetingMeta[size]; }
    };
}
""",
            encoding="utf-8",
        )
        data_aidl = lib_aidl / "GreetingData.aidl"
        data_aidl.write_text(
            """package tandoor.example.greeting;

parcelable GreetingData {
    String label;
    int revision;
}
""",
            encoding="utf-8",
        )
        (lib_aidl / "IGreetingService.aidl").write_text(
            """package tandoor.example.greeting;

import tandoor.example.greeting.GreetingData;
import tandoor.example.greeting.GreetingMeta;

interface IGreetingService {
    GreetingData describe(in GreetingMeta meta);
}
""",
            encoding="utf-8",
        )
        obsolete_aidl = lib_aidl / "IObsolete.aidl"
        obsolete_aidl.write_text(
            """package tandoor.example.greeting;

interface IObsolete {
    int ping();
}
""",
            encoding="utf-8",
        )
        binder_java = lib_java / "GreetingBinder.java"
        binder_java.write_text(
            """package tandoor.example.greeting;

public final class GreetingBinder extends IGreetingService.Stub {
    @Override
    public GreetingData describe(GreetingMeta meta) {
        GreetingData d = new GreetingData();
        d.label = "hello:" + meta.tag;
        d.revision = 1;
        return d;
    }
}
""",
            encoding="utf-8",
        )

        # App AIDL importing library exported AIDL headers.
        app_aidl = app / "src/main/aidl/tandoor/example"
        app_java = app / "src/main/java/tandoor/example"
        app_aidl.mkdir(parents=True)
        app_java.mkdir(parents=True)
        (app_aidl / "IAppBridge.aidl").write_text(
            """package tandoor.example;

import tandoor.example.greeting.GreetingData;
import tandoor.example.greeting.IGreetingService;

interface IAppBridge {
    String summarize(in IGreetingService service, in GreetingData data);
}
""",
            encoding="utf-8",
        )
        bridge_java = app_java / "AppBridgeImpl.java"
        bridge_java.write_text(
            """package tandoor.example;

import android.os.RemoteException;
import tandoor.example.greeting.GreetingBinder;
import tandoor.example.greeting.GreetingData;
import tandoor.example.greeting.GreetingMeta;
import tandoor.example.greeting.IGreetingService;

public final class AppBridgeImpl extends IAppBridge.Stub {
    @Override
    public String summarize(IGreetingService service, GreetingData data) throws RemoteException {
        GreetingData out = service.describe(new GreetingMeta(data.label));
        return out.label + "#" + out.revision;
    }

    public static String localSummary() throws RemoteException {
        GreetingBinder binder = new GreetingBinder();
        GreetingData data = new GreetingData();
        data.label = "world";
        data.revision = 1;
        return new AppBridgeImpl().summarize(binder, data);
    }
}
""",
            encoding="utf-8",
        )

        # Cold build compiles both library and app AIDL and packages into the APK.
        cold = tandoor(root, "build", "--once", "--locked")
        cold_steps = [s["step"] for s in cold["steps"]]
        assert ":greeting aidl" in cold_steps, cold_steps
        assert ":app aidl" in cold_steps, cold_steps
        apk = root / cold["apk"]
        lib_gen_aidl = root / ".tandoor/debug/greeting/generated/aidl/tandoor/example/greeting"
        app_gen_aidl = root / ".tandoor/debug/app/generated/aidl/tandoor/example"
        assert (lib_gen_aidl / "IGreetingService.java").is_file()
        assert (lib_gen_aidl / "GreetingData.java").is_file()
        assert (lib_gen_aidl / "IObsolete.java").is_file()
        assert not (lib_gen_aidl / "GreetingMeta.java").exists(), "empty parcelable stub must be removed"
        assert (app_gen_aidl / "IAppBridge.java").is_file()
        baseline_sha = sha256(apk)

        # Warm rebuild runs zero steps and preserves exact APK checksum.
        warm = tandoor(root, "build", "--once", "--locked", "--offline")
        assert not warm["steps"], warm["steps"]
        assert sha256(apk) == baseline_sha

        # Incremental edit of library AIDL invalidates BOTH :greeting aidl and dependent :app aidl.
        data_aidl.write_text(
            """package tandoor.example.greeting;

parcelable GreetingData {
    String label;
    int revision;
    String suffix;
}
""",
            encoding="utf-8",
        )
        binder_java.write_text(
            """package tandoor.example.greeting;

public final class GreetingBinder extends IGreetingService.Stub {
    @Override
    public GreetingData describe(GreetingMeta meta) {
        GreetingData d = new GreetingData();
        d.label = "hello:" + meta.tag;
        d.revision = 2;
        d.suffix = "ok";
        return d;
    }
}
""",
            encoding="utf-8",
        )
        bridge_java.write_text(
            bridge_java.read_text(encoding="utf-8").replace(
                'return out.label + "#" + out.revision;',
                'return out.label + "#" + out.revision + ":" + out.suffix;',
            ),
            encoding="utf-8",
        )
        edited = tandoor(root, "build", "--once", "--locked", "--offline")
        edited_steps = [s["step"] for s in edited["steps"]]
        assert ":greeting aidl" in edited_steps, edited_steps
        assert ":app aidl" in edited_steps, edited_steps
        edited_sha = sha256(apk)
        assert edited_sha != baseline_sha

        # Clean build in fresh TANDOOR_OUT matches incremental edited APK byte for byte.
        clean_out_1 = Path(directory) / "clean-aidl-1"
        clean_1 = tandoor(root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_out_1)})
        assert sha256(root / clean_1["apk"]) == edited_sha

        # Deleting an AIDL file cleans stale generated .java and .class outputs and matches clean build byte for byte.
        obsolete_aidl.unlink()
        deleted = tandoor(root, "build", "--once", "--locked", "--offline")
        assert ":greeting aidl" in [s["step"] for s in deleted["steps"]], deleted["steps"]
        assert not (lib_gen_aidl / "IObsolete.java").exists()
        assert not (root / ".tandoor/debug/greeting/javac/tandoor/example/greeting/IObsolete.class").exists()
        deleted_sha = sha256(apk)
        assert deleted_sha != edited_sha

        clean_out_2 = Path(directory) / "clean-aidl-2"
        clean_2 = tandoor(root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_out_2)})
        assert sha256(root / clean_2["apk"]) == deleted_sha

    print("AIDL end-to-end checks passed (lib+app headers, parcelables, edit, stale cleanup, clean byte-for-byte APK parity)")


def check_java_apt():
    with TemporaryDirectory() as directory:
        root = Path(directory) / "apt-example"
        shutil.copytree(
            Path(__file__).resolve().parents[1] / "example",
            root,
            ignore=shutil.ignore_patterns(".tandoor", "tandoor.lock"),
        )

        # Create :annotations (jvmLibrary) with @AutoGreet.
        ann = root / "annotations"
        (ann / "src/main/java/tandoor/apt").mkdir(parents=True)
        (ann / "tandoor.xdl").write_text("jvmLibrary {\n  java 17\n}\n", encoding="utf-8")
        (ann / "src/main/java/tandoor/apt/AutoGreet.java").write_text(
            """package tandoor.apt;

import java.lang.annotation.*;

@Retention(RetentionPolicy.SOURCE)
@Target(ElementType.TYPE)
public @interface AutoGreet {
    String value();
}
""",
            encoding="utf-8",
        )

        # Create :processor (jvmLibrary) implementing javax.annotation.processing.Processor.
        proc = root / "processor"
        (proc / "src/main/java/tandoor/apt").mkdir(parents=True)
        (proc / "src/main/resources/META-INF/services").mkdir(parents=True)
        (proc / "tandoor.xdl").write_text(
            """jvmLibrary {
  java 17
  dependencies {
    implementation [:projects.annotations]
  }
}
""",
            encoding="utf-8",
        )
        (proc / "src/main/resources/META-INF/services/javax.annotation.processing.Processor").write_text(
            "tandoor.apt.AutoGreetProcessor\n",
            encoding="utf-8",
        )
        proc_java = proc / "src/main/java/tandoor/apt/AutoGreetProcessor.java"

        def write_processor(fmt_prefix, fmt_suffix):
            proc_java.write_text(
                f"""package tandoor.apt;

import java.io.IOException;
import java.io.Writer;
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
import javax.tools.JavaFileObject;

@SupportedAnnotationTypes("tandoor.apt.AutoGreet")
@SupportedOptions("greet.prefix")
public final class AutoGreetProcessor extends AbstractProcessor {{
    @Override
    public SourceVersion getSupportedSourceVersion() {{
        return SourceVersion.latestSupported();
    }}

    @Override
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment roundEnv) {{
        String prefix = processingEnv.getOptions().getOrDefault("greet.prefix", "default");
        for (Element el : roundEnv.getElementsAnnotatedWith(AutoGreet.class)) {{
            if (el.getKind() != ElementKind.CLASS) continue;
            TypeElement type = (TypeElement) el;
            String pkg = processingEnv.getElementUtils().getPackageOf(type).getQualifiedName().toString();
            String genName = type.getSimpleName() + "Generated";
            String qname = pkg.isEmpty() ? genName : pkg + "." + genName;
            String val = type.getAnnotation(AutoGreet.class).value();
            try {{
                JavaFileObject file = processingEnv.getFiler().createSourceFile(qname, type);
                try (Writer w = file.openWriter()) {{
                    if (!pkg.isEmpty()) w.write("package " + pkg + ";\\n");
                    w.write("public final class " + genName + " {{\\n");
                    w.write("    public static String greet() {{ return \\"{fmt_prefix}" + prefix + ":" + val + "{fmt_suffix}\\"; }}\\n");
                    w.write("}}\\n");
                }}
            }} catch (IOException e) {{
                throw new RuntimeException(e);
            }}
        }}
        return true;
    }}
}}
""",
                encoding="utf-8",
            )

        write_processor("", "")

        # Wire :greeting with BOTH main annotationProcessor AND unit testAnnotationProcessor + processorOptions.
        greeting = root / "greeting"
        greeting_xdl = greeting / "tandoor.xdl"

        def write_greeting_xdl(prefix):
            greeting_xdl.write_text(
                f"""androidLibrary {{
  namespace "tandoor.example.greeting"
  processorOptions ["greet.prefix": "{prefix}"]
  dependencies {{
    compileOnly [:projects.annotations]
    annotationProcessor [:projects.processor]
  }}
  testDependencies {{
    unit {{
      compileOnly [:projects.annotations]
      annotationProcessor [:projects.processor]
      implementation [:libs.junit]
    }}
  }}
}}
""",
                encoding="utf-8",
            )

        write_greeting_xdl("v1")

        g_main_java = greeting / "src/main/java/tandoor/example/greeting"
        g_main_java.mkdir(parents=True)
        main_target = g_main_java / "MainTarget.java"
        main_target.write_text(
            """package tandoor.example.greeting;

import tandoor.apt.AutoGreet;

@AutoGreet("main")
public final class MainTarget {
    public static String call() { return MainTargetGenerated.greet(); }
}
""",
            encoding="utf-8",
        )
        temp_target = g_main_java / "TempTarget.java"
        temp_target.write_text(
            """package tandoor.example.greeting;

import tandoor.apt.AutoGreet;

@AutoGreet("temp")
public final class TempTarget {}
""",
            encoding="utf-8",
        )

        # Unit test annotated with @AutoGreet (processed by testAnnotationProcessor).
        g_test_java = greeting / "src/test/java/tandoor/example/greeting"
        g_test_java.mkdir(parents=True, exist_ok=True)
        test_target = g_test_java / "TestTarget.java"
        test_target.write_text(
            """package tandoor.example.greeting;

import tandoor.apt.AutoGreet;

@AutoGreet("unit")
public final class TestTarget {}
""",
            encoding="utf-8",
        )
        apt_unit_test = g_test_java / "AptUnitTest.java"

        def write_unit_test(expected_main, expected_unit):
            apt_unit_test.write_text(
                f"""package tandoor.example.greeting;

import org.junit.Assert;
import org.junit.Test;

public class AptUnitTest {{
    @Test
    public void verifiesMainAndTestGeneratedClasses() {{
        Assert.assertEquals("{expected_main}", MainTarget.call());
        Assert.assertEquals("{expected_unit}", TestTargetGenerated.greet());
    }}
}}
""",
                encoding="utf-8",
            )

        write_unit_test("v1:main", "v1:unit")

        # App Java consumer referencing the library's APT-generated class.
        app = root / "app"
        app_java = app / "src/main/java/tandoor/example"
        app_java.mkdir(parents=True)
        (app_java / "AppAptConsumer.java").write_text(
            """package tandoor.example;

import tandoor.example.greeting.MainTarget;
import tandoor.example.greeting.MainTargetGenerated;

public final class AppAptConsumer {
    public static String read() {
        return MainTarget.call() + "/" + MainTargetGenerated.greet();
    }
}
""",
            encoding="utf-8",
        )

        # Cold build + unit test (resolves and writes tandoor.lock including tests), then warm builds.
        cold = tandoor(root, "build", "--once")
        cold_steps = [s["step"] for s in cold["steps"]]
        assert ":processor javac" in cold_steps, cold_steps
        assert ":greeting javac" in cold_steps, cold_steps
        apk = root / cold["apk"]
        assert (root / ".tandoor/debug/greeting/apt-generated/tandoor/example/greeting/MainTargetGenerated.java").is_file()
        assert (root / ".tandoor/debug/greeting/apt-generated/tandoor/example/greeting/TempTargetGenerated.java").is_file()
        baseline_sha = sha256(apk)

        warm = tandoor(root, "build", "--once", "--locked", "--offline")
        assert not warm["steps"], warm["steps"]
        assert sha256(apk) == baseline_sha

        test_cold = tandoor(root, "test", "--once", ":greeting")
        assert test_cold["failed"] == 0 and test_cold["passed"] >= 1, test_cold
        assert (root / ".tandoor/debug/greeting@test/apt-generated/tandoor/example/greeting/TestTargetGenerated.java").is_file()
        test_warm = tandoor(root, "test", "--once", "--locked", "--offline", ":greeting")
        assert test_warm["modules"] and all(m["same"] for m in test_warm["modules"]), test_warm

        # 1. Incremental edit of annotated main & test source files.
        main_target.write_text(main_target.read_text(encoding="utf-8").replace('"main"', '"main-v2"'), encoding="utf-8")
        test_target.write_text(test_target.read_text(encoding="utf-8").replace('"unit"', '"unit-v2"'), encoding="utf-8")
        write_unit_test("v1:main-v2", "v1:unit-v2")

        src_edit = tandoor(root, "build", "--once", "--locked", "--offline")
        assert ":greeting javac" in [s["step"] for s in src_edit["steps"]], src_edit["steps"]
        src_edit_sha = sha256(apk)
        assert src_edit_sha != baseline_sha
        clean_src = Path(directory) / "clean-apt-src"
        clean_src_build = tandoor(root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_src)})
        assert sha256(root / clean_src_build["apk"]) == src_edit_sha

        src_test = tandoor(root, "test", "--once", "--offline", ":greeting")
        assert src_test["failed"] == 0 and src_test["passed"] >= 1, src_test
        tandoor(root, "test", "--once", "--offline", ":greeting", env={"TANDOOR_OUT": str(clean_src)})
        assert tree_hashes(root / ".tandoor/debug/greeting@test/javac") == tree_hashes(clean_src / "debug/greeting@test/javac")

        # 2. Incremental edit of the annotation processor itself (:processor).
        write_processor("[", "]")
        write_unit_test("[v1:main-v2]", "[v1:unit-v2]")
        proc_edit = tandoor(root, "build", "--once", "--locked", "--offline")
        proc_steps = [s["step"] for s in proc_edit["steps"]]
        assert ":processor javac" in proc_steps and ":greeting javac" in proc_steps, proc_steps
        proc_edit_sha = sha256(apk)
        assert proc_edit_sha != src_edit_sha
        clean_proc = Path(directory) / "clean-apt-proc"
        clean_proc_build = tandoor(root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_proc)})
        assert sha256(root / clean_proc_build["apk"]) == proc_edit_sha
        proc_test = tandoor(root, "test", "--once", "--offline", ":greeting")
        assert proc_test["failed"] == 0 and proc_test["passed"] >= 1, proc_test

        # 3. Incremental edit of -A processorOptions and stale-file cleanup on deleting TempTarget.java.
        write_greeting_xdl("v2")
        temp_target.unlink()
        write_unit_test("[v2:main-v2]", "[v2:unit-v2]")
        opt_edit = tandoor(root, "build", "--once", "--locked", "--offline")
        assert ":greeting javac" in [s["step"] for s in opt_edit["steps"]], opt_edit["steps"]
        assert not (root / ".tandoor/debug/greeting/apt-generated/tandoor/example/greeting/TempTargetGenerated.java").exists()
        assert not (root / ".tandoor/debug/greeting/javac/tandoor/example/greeting/TempTargetGenerated.class").exists()
        opt_edit_sha = sha256(apk)
        assert opt_edit_sha != proc_edit_sha
        clean_opt = Path(directory) / "clean-apt-opt"
        clean_opt_build = tandoor(root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_opt)})
        assert sha256(root / clean_opt_build["apk"]) == opt_edit_sha
        opt_test = tandoor(root, "test", "--once", "--offline", ":greeting")
        assert opt_test["failed"] == 0 and opt_test["passed"] >= 1, opt_test
        tandoor(root, "test", "--once", "--offline", ":greeting", env={"TANDOOR_OUT": str(clean_opt)})
        assert tree_hashes(root / ".tandoor/debug/greeting@test/javac") == tree_hashes(clean_opt / "debug/greeting@test/javac")

    print("Java annotationProcessor / testAnnotationProcessor end-to-end checks passed (main+test, -A options, source+processor edits, stale cleanup, clean byte-for-byte parity)")


if __name__ == "__main__":
    check_aidl()
    check_java_apt()
