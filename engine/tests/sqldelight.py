"""Verify SQLDelight interface generation against Gradle and an independent clean build."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from aidl_apt import tandoor, sha256, tree_hashes


def check(root, gradle):
    def write(name, body):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        return path

    write("settings.gradle", """\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "sql"
include ":app"
""")
    write("build.gradle", """\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies {
        classpath "com.android.tools.build:gradle:9.3.2"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
        classpath "app.cash.sqldelight:gradle-plugin:2.4.1"
    }
}
""")
    script = write("app/build.gradle", """\
plugins {
    id "com.android.application"
    id "app.cash.sqldelight"
}
android {
    namespace "ex.db"
    compileSdk 36
    defaultConfig {
        applicationId "ex.db"
        minSdk 28
        targetSdk 36
        versionCode 1
        versionName "1"
    }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
sqldelight {
    databases {
        create("Catalog") {
            packageName.set("ex.db")
            verifyMigrations.set(true)
            dialect("app.cash.sqldelight:sqlite-3-18-dialect:2.4.1")
        }
    }
}
""")
    write("app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write("app/src/main/java/ex/db/Use.kt", "package ex.db\nfun names(db: Catalog) = db.itemQueries.names()\n")
    query = write("app/src/main/sqldelight/ex/db/Item.sq", """\
CREATE TABLE item (id INTEGER NOT NULL PRIMARY KEY, name TEXT NOT NULL);
names:
SELECT name FROM item ORDER BY id;
""")
    model = root / "model.json"
    init = Path(__file__).resolve().parents[1] / "import/model.init.gradle"

    def gradle_model(*tasks):
        subprocess.run([gradle, "-q", "--no-configuration-cache", "-I", init, "tandoorModel", *tasks],
                       cwd=root, check=True, env=dict(os.environ, TANDOOR_VARIANT="debug", TANDOOR_MODEL=str(model)))
        return next(m for m in json.loads(model.read_text())["modules"] if m["path"] == ":app")

    ref = root / "app/build/generated/sqldelight/code/Catalog/debug"
    generated = root / ".tandoor/debug/app/generated/sqldelight"
    app = gradle_model(":app:generateDebugCatalogInterface")
    assert "sqlDelight" in app, app["extraWork"]
    tandoor(root, "import", "--model", model, "--variant", "debug")
    assert "sqlDelight" in (root / "app/tandoor.xdl").read_text()

    def build(**options):
        return tandoor(root, "build", "--locked", "--offline", "--once", **options)

    original = build()
    assert tree_hashes(generated) == tree_hashes(ref) and tree_hashes(ref)
    assert not build()["steps"]
    old = sha256(original["apk"])
    next(generated.rglob("ItemQueries.kt")).unlink()
    assert ":app sqldelight" in [s["step"] for s in build()["steps"]]
    assert sha256(original["apk"]) == old
    query.write_text(query.read_text().replace("ORDER BY id", "ORDER BY id DESC"))
    changed = build()
    assert sha256(changed["apk"]) != old
    fresh = build(env={"TANDOOR_OUT": str(root / "clean")})
    assert sha256(changed["apk"]) == sha256(fresh["apk"])
    gradle_model(":app:generateDebugCatalogInterface")
    assert tree_hashes(generated) == tree_hashes(ref)
    query.write_text("broken query;")
    assert "SQLDelight failed" in str(build(ok=False))
    script.write_text(script.read_text() + """
tasks.matching { it.name == "generateDebugCatalogInterface" }.configureEach { doLast { throw new Error("must not run") } }
""")
    assert "sqlDelight" not in gradle_model()
    errors = str(tandoor(root, "import", "--model", model, "--variant", "debug", ok=False)["errors"])
    assert "SqlDelightPlugin" in errors and "generateDebugCatalogInterface" in errors, errors
    print("SQLDelight sources match Gradle, edited APK matches clean, unsupported tasks blocked")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    with TemporaryDirectory() as directory:
        check(Path(directory).resolve(), parser.parse_args().gradle_home.resolve() / "bin/gradle")
