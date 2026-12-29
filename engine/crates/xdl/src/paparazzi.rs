//! Paparazzi 2.0.0-alpha05.1 host tests of an Android library.
//! Its Gradle plugin writes a list of resources, changes one class of androidx.core and tells the test process where layoutlib is.
//! Tandoor does the same only for the plugin, runtime and layoutlib whose bytes were reviewed, wired as the plugin itself wires them.
use serde_json::Value;

pub const PLUGIN: &str = "app.cash.paparazzi.gradle.PaparazziPlugin";
pub const VERSION: &str = "2.0.0-alpha05.1";
/// The Android plugin whose instrumentation and resource artifacts were compared.
pub const AGP: &str = "9.5.3";
type Jar = (&'static str, &'static str);
pub const PLUGIN_JAR: Jar = ("app.cash.paparazzi:paparazzi-gradle-plugin:2.0.0-alpha05.1", "9dc69d566430c01a36ba9a00e238156e16d0ea4fe208c953fad92ea435e631d7");
pub const RUNTIME: Jar = ("app.cash.paparazzi:paparazzi:2.0.0-alpha05.1", "e4d118201c4538adee7b3a029b0f89be9f4b932358395239c208e0d951bb325b");
pub const LAYOUTLIB_RUNTIME: &str = "com.android.tools.layoutlib:layoutlib-runtime:16.2.3";
pub const LAYOUTLIB_RESOURCES: Jar = ("com.android.tools.layoutlib:layoutlib-resources:16.2.3", "b4c4582e3680cbc8e0248223dc6ccf393bdedecd38cfccd03a33014b9238c559");
/// The native part for each system that Tandoor runs on, by Maven classifier.
pub const LAYOUTLIB_NATIVE: [Jar; 3] = [
    ("mac", "2b4462089c3976735cd79570e3ce35b4fe24d1c70112a8c75f422dac477ef732"),
    ("mac-arm", "2ca430114a7ec0c718b998ef12af915a724f7a2530dc3c382c616a2ca9076e38"),
    ("linux", "a529ccf82fb438a66387dba8e44d0629d93fd80ad0f01c9f3d327ad3abd10098"),
];
/// Element X 608f229d: its precompiled scripts and their helpers share one JAR.
pub const ELEMENT_JAR: &str = "e1fac7689d2e006630740f0c12c5d5d6cfc1ab99a815e042c207b88c0a1f4fe1";
const ELEMENT_COMMON: &str = "Io_element_androidCommonPlugin";
/// Deletes old Paparazzi reports before the tests. Tandoor always starts with none.
const ELEMENT_ACTION: &str = "extension.CommonConventionsKt$configureScreenshots$1$2$1";
pub const KOVER_PLUGIN: &str = "kotlinx.kover.gradle.plugin.KoverGradlePlugin";
pub const KOVER_JAR: &str = "617753b30fab53058713a9cda39a021ac523abcb0daee9ca0980c74926d069f4";
const KOVER_CLEANUP: &str = "kotlinx.kover.gradle.plugin.appliers.instrumentation.JvmTestTaskConfiguratorKt$instrument$1$1";

fn strings(v: &Value) -> Option<Vec<&str>> { v.as_array()?.iter().map(Value::as_str).collect() }

/// Whether Gradle's own tasks show that the module uses the plugin exactly as Tandoor reproduces it. The reason names no value of the project.
pub fn importable(m: &Value) -> Result<(), String> {
    let e = &m["paparazzi"];
    if !m["plugins"].as_array().is_some_and(|l| l.iter().any(|p| p == PLUGIN)) { return Err("its plugin was not recognized".into()); }
    if m["kind"] != "androidLibrary" { return Err("only Android libraries are supported".into()); }
    if !e.is_object() { return Err("the plugin's settings could not be read".into()); }
    if m["agp"] != AGP { return Err(format!("it was verified with Android plugin {AGP} only")); }
    if e["plugin"] != PLUGIN_JAR.1 { return Err(format!("the plugin is not the reviewed {VERSION} JAR")); }
    let from_plugin = |v: &Value, class: &str| v[0] == class && v[1] == PLUGIN_JAR.1;
    let v = m["variant"].as_str().filter(|v| !v.is_empty()).ok_or("the variant is unknown")?;
    if m["paparazziResources"] != format!("preparePaparazzi{}Resources", crate::project::upper(v)) { return Err("the unit tests do not depend on the plugin's resource task".into()); }

    let p = &e["prepare"];
    if !from_plugin(&p["type"], "app.cash.paparazzi.gradle.PrepareResourcesTask") || p["plain"] != true
        || p["actions"] != serde_json::json!([["standard", "Execute writeResourcesFile"]]) {
        return Err("its resource task has other actions, conditions or dependencies".into());
    }
    for list in ["projectResourceDirs", "moduleResourceDirs", "aarExplodedDirs", "projectAssetDirs", "aarAssetDirs"] {
        if p["lists"][list] != PLUGIN_JAR.1 { return Err(format!("{list} of its resource task was changed")); }
    }
    if p["package"].as_str().is_none_or(|n| Some(n) != m["android"]["namespace"].as_str()) || p["sameArtifacts"] != true || p["output"] != true {
        return Err("the inputs or the output of its resource task were changed".into());
    }
    if p["nonTransitive"] != true { return Err("android.nonTransitiveRClass=false is not supported".into()); }
    let sdk = |v: &Value| v.as_i64().map(|n| n.to_string());
    if p["targetSdk"].as_str().map(String::from) != sdk(&m["android"]["tests"]["targetSdk"]).or_else(|| sdk(&m["android"]["compileSdk"])) {
        return Err("the targetSdk of its resource task was changed".into());
    }

    let t = &e["test"];
    let mut actions = t["actions"].as_array().ok_or("the actions of the unit tests are unknown")?.clone();
    // Kover 0.9.11 keeps this doFirst even with instrumentation disabled.
    // It only deletes its previous binary coverage report. The model records
    // inactiveTools only after checking disabledForAll and the task graph.
    if actions.first() == Some(&serde_json::json!([KOVER_CLEANUP, KOVER_JAR]))
        && m["inactiveTools"][KOVER_PLUGIN] == KOVER_JAR
        && m["plugins"].as_array().is_some_and(|l| l.iter().any(|p| p == KOVER_PLUGIN)) {
        actions.remove(0);
    }
    if m["elementConventions"][ELEMENT_COMMON] == ELEMENT_JAR {
        if let Some(i) = actions.iter().take(2).position(|a| a[1] == ELEMENT_JAR && a[0] == ELEMENT_ACTION) { actions.remove(i); }
    }
    let [before, run, after] = actions.as_slice() else { return Err("the unit tests have actions of their own".into()) };
    if !from_plugin(before, "app.cash.paparazzi.gradle.PaparazziPlugin$setupPaparazzi$1$8$3") || *run != serde_json::json!(["standard", "Execute executeTests"])
        || !from_plugin(after, "app.cash.paparazzi.gradle.PaparazziPlugin$setupPaparazzi$1$8$4") {
        return Err("the unit tests have actions of their own".into());
    }
    if !from_plugin(&t["reporter"], "app.cash.paparazzi.gradle.reporting.PaparazziTestReporter") || t["reportType"] != "legacy" { return Err("only its legacy test reports are supported".into()); }
    if t["localPaths"] != false { return Err("its Gradle properties name folders of this computer".into()); }

    let i = &e["instrumentation"];
    if i["visitors"].as_array().is_none_or(|l| l.len() != 1 || !from_plugin(&l[0], "app.cash.paparazzi.gradle.instrumentation.ResourcesCompatVisitorFactory"))
        || i["frames"] != "COMPUTE_FRAMES_FOR_INSTRUMENTED_METHODS" {
        return Err("the classes of the unit tests are changed in another way".into());
    }
    if strings(&e["layoutlib"]) != Some(vec![LAYOUTLIB_RUNTIME, LAYOUTLIB_RESOURCES.0]) { return Err("it uses another layoutlib".into()); }
    if e["snapshots"] != "src/test/snapshots" { return Err("its snapshots are not in src/test/snapshots".into()); }
    let Some([packages, resources, assets]) = lists(m) else { return Err("the order of its resources is unknown".into()) };
    // AGP publishes resource and asset directories even for Android modules
    // with no R class. The lock check verifies all of those modules in order.
    if modules(&resources) != modules(&assets) { return Err("its resource and asset modules differ".into()); }
    let disabled = match e.get("withoutSymbols") {
        None => vec![],
        Some(v) => strings(v).ok_or("its modules without an R class are unknown")?,
    };
    if disabled.iter().any(|n| !n.starts_with(':') || !resources.contains(n)) {
        return Err("its modules without an R class differ from its resource modules".into());
    }
    for l in [resources, assets] {
        let with_symbols: Vec<_> = l.into_iter().filter(|n| !disabled.contains(n)).collect();
        let mut rest = packages.iter();
        if modules(&with_symbols) != modules(&packages) || !with_symbols.iter().all(|n| rest.any(|p| p == n)) { return Err("its resources have another order than their packages".into()); }
    }
    Ok(())
}

/// The modules and libraries with an R class, resources and assets, in the order of the class path.
fn lists(m: &Value) -> Option<[Vec<&str>; 3]> {
    let e = &m["paparazzi"];
    Some([strings(&e["packages"])?, strings(&e["resources"])?, strings(&e["assets"])?])
}
pub fn packages(m: &Value) -> Vec<&str> { lists(m).map(|[p, ..]| p).unwrap_or_default() }
fn modules<'a>(list: &[&'a str]) -> Vec<&'a str> { list.iter().copied().filter(|n| n.starts_with(':')).collect() }
pub fn resource_modules(m: &Value) -> Vec<&str> { lists(m).map(|[_, r, _]| modules(&r)).unwrap_or_default() }

/// A model of a module as Gradle gives it with the untouched plugin, for tests.
#[doc(hidden)]
pub fn sample() -> Value {
    let from = |class: &str| serde_json::json!([format!("app.cash.paparazzi.gradle.{class}"), PLUGIN_JAR.1]);
    let own = PLUGIN_JAR.1;
    serde_json::json!({
        "path": ":ui", "kind": "androidLibrary", "variant": "debug", "agp": AGP, "plugins": [PLUGIN], "paparazziResources": "preparePaparazziDebugResources",
        "android": {"namespace": "ex.ui", "compileSdk": 36},
        "paparazzi": {
            "plugin": own,
            "prepare": {
                "type": from("PrepareResourcesTask"), "plain": true, "actions": [["standard", "Execute writeResourcesFile"]],
                "lists": {"projectResourceDirs": own, "moduleResourceDirs": own, "aarExplodedDirs": own, "projectAssetDirs": own, "aarAssetDirs": own},
                "package": "ex.ui", "targetSdk": "36", "nonTransitive": true, "sameArtifacts": true, "output": true
            },
            "test": {
                "actions": [from("PaparazziPlugin$setupPaparazzi$1$8$3"), ["standard", "Execute executeTests"], from("PaparazziPlugin$setupPaparazzi$1$8$4")],
                "reporter": from("reporting.PaparazziTestReporter"), "reportType": "legacy", "localPaths": false
            },
            "instrumentation": {"visitors": [from("instrumentation.ResourcesCompatVisitorFactory")], "frames": "COMPUTE_FRAMES_FOR_INSTRUMENTED_METHODS"},
            "layoutlib": [LAYOUTLIB_RUNTIME, LAYOUTLIB_RESOURCES.0], "snapshots": "src/test/snapshots",
            "packages": [":theme", "androidx.core:core:1.17.0", ":base"], "resources": [":theme", "androidx.core:core:1.17.0", ":base"], "assets": [":theme", ":base"]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(m: &mut Value, pointer: &str, v: Value) { *m.pointer_mut(pointer).unwrap_or_else(|| panic!("{pointer}")) = v; }

    #[test]
    fn every_piece_of_evidence_is_needed() {
        importable(&sample()).unwrap();
        fn leaves(v: &Value, at: String, out: &mut Vec<String>) {
            match v {
                Value::Object(o) => for (k, x) in o { leaves(x, format!("{at}/{k}"), out) },
                Value::Array(l) => for (i, x) in l.iter().enumerate() { leaves(x, format!("{at}/{i}"), out) },
                _ => out.push(at),
            }
        }
        let mut all = vec![];
        leaves(&sample()["paparazzi"], "/paparazzi".into(), &mut all);
        assert!(all.len() > 30);
        for at in all.iter().map(String::as_str).chain(["/kind", "/agp", "/plugins/0", "/variant", "/paparazziResources", "/android/namespace", "/android/compileSdk"]) {
            for other in [Value::Null, json!("other")] {
                let mut m = sample();
                set(&mut m, at, other);
                assert!(importable(&m).is_err(), "{at}");
            }
        }
    }

    #[test]
    fn altered_tasks_stay_blocked() {
        let action = json!(["build_1234$_run_closure1", null]);
        for (at, i) in [("/paparazzi/prepare/actions", 0), ("/paparazzi/prepare/actions", 1), ("/paparazzi/test/actions", 0), ("/paparazzi/test/actions", 3), ("/paparazzi/instrumentation/visitors", 1)] {
            let mut m = sample();
            m.pointer_mut(at).unwrap().as_array_mut().unwrap().insert(i, action.clone());
            assert!(importable(&m).is_err(), "{at}");
        }
        let mut m = sample();
        m["paparazzi"]["resources"] = json!([":base", "androidx.core:core:1.17.0", ":theme"]);
        assert!(importable(&m).is_err());
        m = sample();
        m["android"]["tests"] = json!({"targetSdk": 35});
        assert!(importable(&m).is_err());
        m["paparazzi"]["prepare"]["targetSdk"] = json!("35");
        importable(&m).unwrap();
    }

    #[test]
    fn an_asset_module_needs_explicit_evidence_to_omit_its_r_class() {
        let mut m = sample();
        for field in ["resources", "assets"] {
            m["paparazzi"][field].as_array_mut().unwrap().insert(1, json!(":icons"));
        }
        assert!(importable(&m).is_err());
        m["paparazzi"]["withoutSymbols"] = json!([":icons"]);
        importable(&m).unwrap();
        assert_eq!(resource_modules(&m), [":theme", ":icons", ":base"]);
        assert!(!packages(&m).contains(&":icons"));
        m["paparazzi"]["assets"].as_array_mut().unwrap().swap(0, 1);
        assert!(importable(&m).is_err());
    }

    #[test]
    fn element_with_disabled_kover_only_accepts_the_reviewed_cleanup() {
        let mut m = sample();
        m["plugins"] = json!([PLUGIN, ELEMENT_COMMON, KOVER_PLUGIN]);
        m["elementConventions"] = json!({(ELEMENT_COMMON): ELEMENT_JAR});
        m["inactiveTools"] = json!({(KOVER_PLUGIN): KOVER_JAR});
        let actions = m["paparazzi"]["test"]["actions"].as_array_mut().unwrap();
        actions.insert(1, json!([ELEMENT_ACTION, ELEMENT_JAR]));
        actions.insert(0, json!([KOVER_CLEANUP, KOVER_JAR]));
        importable(&m).unwrap();
        for at in ["/plugins/2", "/inactiveTools/kotlinx.kover.gradle.plugin.KoverGradlePlugin",
                   "/paparazzi/test/actions/0/0", "/paparazzi/test/actions/0/1", "/elementConventions"] {
            for value in [Value::Null, json!("other")] {
                let mut n = m.clone();
                set(&mut n, at, value);
                assert!(importable(&n).is_err(), "{at}");
            }
        }
        for i in 1..5 {
            let mut n = m.clone();
            n["paparazzi"]["test"]["actions"].as_array_mut().unwrap().swap(0, i);
            assert!(importable(&n).is_err());
        }
        m["paparazzi"]["test"]["actions"].as_array_mut().unwrap().insert(0, json!([KOVER_CLEANUP, KOVER_JAR]));
        assert!(importable(&m).is_err());
    }

    #[test]
    fn only_the_reviewed_element_action_may_come_first() {
        let mut m = sample();
        let add = |m: &mut Value, class: &str, jar: &str| m["paparazzi"]["test"]["actions"].as_array_mut().unwrap().insert(0, json!([class, jar]));
        add(&mut m, ELEMENT_ACTION, ELEMENT_JAR);
        assert!(importable(&m).is_err());
        m["elementConventions"] = json!({(ELEMENT_COMMON): ELEMENT_JAR});
        importable(&m).unwrap();
        for (class, jar) in [(ELEMENT_ACTION, "other"), ("extension.CommonConventionsKt$configureScreenshots$1$1$2", ELEMENT_JAR)] {
            let mut n = sample();
            n["elementConventions"] = m["elementConventions"].clone();
            add(&mut n, class, jar);
            assert!(importable(&n).is_err());
        }
    }
}
