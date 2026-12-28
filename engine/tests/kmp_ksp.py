#!/usr/bin/env python3
"""Android and JVM KMP Room 3 generation, schema invalidation and clean parity."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kmp import TANDOOR, tandoor, write

VERSION = "2.4.21"
KSP_VERSION = "2.3.14"
ROOM3_VERSION = "3.0.3"
SQLITE_VERSION = "2.7.0"


def room3_fixture(root):
    write(root, "tandoor.xdl", f'''project {{
  name "room3-kmp"
  tools {{ kotlin "{VERSION}", ksp "{KSP_VERSION}", androidPlugin "9.6.0-alpha08" }}
}}''')
    write(root, "database/tandoor.xdl", f'''kmpLibrary {{
  android {{ namespace "example.db", compileSdk 36, minSdk 24, androidResources false }}
  jvm {{ java 17 }}
  kotlin {{ compilerArguments ["-Xexpect-actual-classes"] }}
  room {{ schemaDirectory "schemas", version 3 }}
  commonMain {{
    api ["androidx.room3:room3-runtime:{ROOM3_VERSION}"]
  }}
  androidMain {{
    implementation ["androidx.sqlite:sqlite-bundled:{SQLITE_VERSION}"]
    ksp ["androidx.room3:room3-compiler:{ROOM3_VERSION}"]
  }}
  jvmMain {{
    implementation ["androidx.sqlite:sqlite-bundled:{SQLITE_VERSION}"]
    ksp ["androidx.room3:room3-compiler:{ROOM3_VERSION}"]
  }}
}}''')
    dao = write(root, "database/src/commonMain/kotlin/ItemDao.kt", '''package example.db

import androidx.room3.ConstructedBy
import androidx.room3.Dao
import androidx.room3.Database
import androidx.room3.Entity
import androidx.room3.Insert
import androidx.room3.PrimaryKey
import androidx.room3.Query
import androidx.room3.RoomDatabase
import androidx.room3.RoomDatabaseConstructor

@Entity(tableName = "items")
data class ItemEntity(
    @PrimaryKey val id: Long,
    val title: String,
)

@Dao
interface ItemDao {
    @Insert
    suspend fun insert(item: ItemEntity)

    @Query("SELECT * FROM items")
    suspend fun all(): List<ItemEntity>
}

@Database(entities = [ItemEntity::class], version = 1)
@ConstructedBy(AppDatabaseConstructor::class)
abstract class AppDatabase : RoomDatabase() {
    abstract fun itemDao(): ItemDao
}

@Suppress("KotlinNoActualForExpect")
expect object AppDatabaseConstructor : RoomDatabaseConstructor<AppDatabase> {
    override fun initialize(): AppDatabase
}

fun helperTag(): String {
    val prefix = "v1"
    return "$prefix:db"
}
''')
    for target in ("android", "jvm"):
        write(root, f"database/src/{target}Main/kotlin/PlatformDb.kt",
              f'package example.db\nfun dbPlatform(): String = "{target}"\n')
    return dao


def check_room3_kmp(root):
    dao = room3_fixture(root)
    schema = root / "database/schemas/example.db.AppDatabase/1.json"
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)

    def build(offline=True):
        outputs = []
        for target, kind in (("android", "aar"), ("jvm", "jar")):
            flags = ["--offline"] if offline else []
            result = tandoor(root, "build", ":database", "--target", target, "--locked", *flags)
            outputs.append(hashlib.sha256(Path(result[kind]).read_bytes()).digest())
            assert schema.is_file(), f"{target}: missing Room schema"
            outputs.append(schema.read_bytes())
        return outputs

    baseline = build(offline=False)
    assert b'"tableName": "items"' in baseline[1]
    assert baseline[1] == baseline[3]
    for target in ("android", "jvm"):
        unchanged = tandoor(root, "build", ":database", "--target", target, "--locked", "--offline")
        assert unchanged["steps"] == [], unchanged["steps"]

    for old, new in [('"v1"', '"v2"'), ("items", "products")]:
        dao.write_text(dao.read_text().replace(old, new))
        incremental = build()
        assert incremental[0] != baseline[0] and incremental[2] != baseline[2]
        if new == "products":
            assert b'"tableName": "products"' in incremental[1]
            assert incremental[1] == incremental[3]
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        # A real clean compile must regenerate the schema, not reuse one
        # written by either of the incremental compilations.
        schema.unlink()
        previous_cache = os.environ.get("TANDOOR_CACHE")
        os.environ["TANDOOR_CACHE"] = "off"
        try:
            assert incremental == build(), f"Room parity failed for {new}"
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
            if previous_cache is None:
                os.environ.pop("TANDOOR_CACHE", None)
            else:
                os.environ["TANDOOR_CACHE"] = previous_cache
        baseline = incremental


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        try:
            check_room3_kmp(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root, check=False)
    print("KMP Room 3 schema and artifact parity passed")
