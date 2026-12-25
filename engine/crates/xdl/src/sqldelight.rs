//! SQLDelight 2.4.1 Android interface generation with the SQLite 3.18 dialect.
//! The Gradle task runs in a worker with a separate dialect class path.
//! Check the plugin, core and worker JARs before recognizing its task wiring.
use crate::project::SqlDelight;
use serde_json::Value;

pub const PLUGIN: &str = "app.cash.sqldelight.gradle.SqlDelightPlugin_Decorated";
type Jar = (&'static str, &'static str);
const PLUGIN_JAR: Jar = ("app.cash.sqldelight:gradle-plugin:2.4.1", "5c6183e17d1b3d3bd53962279fb82364f4da4d64ec0d62b80c9d71988ad0f5a2");
const CORE: Jar = ("app.cash.sqldelight:core:2.4.1", "987267dd56ceeba7e3e058d138d34e41afef6eff1a8b5078a62c89333568f045");
const WORKER: &[Jar] = &[
    ("app.cash.sqldelight:compiler-env:2.4.1", "5a4d5f8485ace1654678a9240deaa25a46fc48ff070c8a1235ad3576111ce8ab"),
    ("org.jetbrains.kotlin:kotlin-stdlib:2.3.10", "f61662c6d3a2f8ef5bd34362a02d877772c39f393cd394feb259dfaf7f4d8437"),
    ("org.jetbrains:annotations:13.0", "ace2a10dc8e2d5fd34925ecac03e4988b2c0f851650c94b8cef49ba1bd111478"),
    ("app.cash.sqldelight:migration-env:2.4.1", "d2e8e7bbe1966e2ecf7683ec90588b1a9823eb8821e4973fa4e2305f91d2973f"),
    ("app.cash.sqldelight:sqlite-3-18-dialect:2.4.1", "9f4ee903457495dab295ce7342526438ffd1507ffe5632d9aae689853e643c7c"),
    ("app.cash.sqldelight:dialect-api:2.4.1", "ee4b5e69b7e8906a715771f9da3e880258c42e219ed43baa4a0cd1587d7560f0"),
    ("dev.lysine.sql-psi:core:0.8.1", "92e742d8d0d22ca85278e4944496ec524231dc8bcffb235c510f48cab9a7b6ce"),
    ("com.squareup:kotlinpoet-jvm:2.4.0", "e953c425aa2887b54dfa29b474915f7a50bf9f5d8cd243209dc9a039a8ab3af0"),
];
// Additional compiler dependencies supplied by the plugin class loader.
const RUNTIME: &[Jar] = &[
    ("dev.lysine.sql-psi:environment:0.8.1", "af801d4d6aa914360b4a741436601625dfd85f2925ec11afed32043f11de61f2"),
    ("org.jgrapht:jgrapht-core:1.5.3", "a026a34523286e1bf510e4bd4625935e3c97ce0fc40e1891f4262309f3b64c3e"),
];

pub fn tools() -> impl Iterator<Item = Jar> {
    [PLUGIN_JAR, CORE].into_iter().chain(WORKER.iter().chain(RUNTIME).copied())
}

pub fn model(module: &Value) -> Option<SqlDelight> {
    let sql = &module["sqlDelight"];
    if !module["plugins"].as_array()?.iter().any(|p| p == PLUGIN)
        || sql["plugin"] != PLUGIN_JAR.1 || sql["core"] != CORE.1 { return None; }
    if !sql["classpath"].as_array()?.iter().map(Value::as_str).eq(WORKER.iter().map(|t| Some(t.1))) {
        return None;
    }
    Some(SqlDelight {
        database: sql["database"].as_str()?.into(),
        package_name: sql["packageName"].as_str()?.into(),
        verify_migrations: sql["verifyMigrations"].as_bool()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn custom_or_missing_compiler_inputs_stay_blocked() {
        let module = json!({
            "plugins": [PLUGIN],
            "sqlDelight": {
                "plugin": PLUGIN_JAR.1, "core": CORE.1,
                "classpath": WORKER.iter().map(|t| t.1).collect::<Vec<_>>(),
                "database": "Catalog", "packageName": "ex.db", "verifyMigrations": true
            }
        });
        assert_eq!(model(&module).unwrap().database, "Catalog");
        for field in ["plugin", "core", "classpath", "verifyMigrations"] {
            let mut other = module.clone();
            other["sqlDelight"][field] = Value::Null;
            assert!(model(&other).is_none());
        }
        let mut other = module.clone();
        other["sqlDelight"]["classpath"][4] = json!("different dialect");
        assert!(model(&other).is_none());
        let mut fake = module;
        fake["plugins"][0] = json!("example.SqlDelightPlugin");
        assert!(model(&fake).is_none());
    }
}
