//! Scope a Gradle comparison to Android before writing XDL or resolving locks.
//! Keep all Android and ordinary JVM modules. In particular, Android host tests
//! may consume JVM-only helpers. Never discard module-level gap diagnostics.
use tandoor_xdl::project::Kmp;
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn project(model: &mut Value) -> Result<(), String> {
    let modules = model.get_mut("modules").and_then(Value::as_array_mut)
        .ok_or("Android import needs a Gradle module list")?;
    let mut excluded = BTreeSet::new();
    let mut android = false;
    let mut paths = BTreeSet::new();
    for module in modules.iter_mut() {
        let path = module["path"].as_str().ok_or("missing Gradle module path")?.to_owned();
        if !paths.insert(path.clone()) { return Err(format!("duplicate Gradle module {path}")); }
        match module["kind"].as_str() {
            Some("androidApplication" | "androidLibrary" | "androidTest") => android = true,
            Some("jvmLibrary") if module["desktopApplication"].is_object() => {
                excluded.insert(path);
            }
            Some("kmpLibrary") => {
                let kmp = &mut module["kmp"];
                let android_sources = kmp["sourceSets"].get("androidMain").is_some();
                let targets = kmp.get_mut("targets").and_then(Value::as_object_mut)
                    .ok_or_else(|| format!("{path}: missing KMP targets"))?;
                if !targets.contains_key("android") {
                    if android_sources || targets.is_empty() {
                        return Err(format!("{path}: cannot verify KMP targets for Android"));
                    }
                    excluded.insert(path);
                    continue;
                }
                android = true;
                targets.retain(|target, _| target == "android");
                let target = &targets["android"];
                if !target.is_object() { return Err(format!("{path}: invalid KMP Android target")); }
                let host = target["hostTest"] == true;
                let device = target["deviceTest"] == true;
                // Follow the same explicit dependsOn edges and defaults as XDL.
                // A shared intermediate set may have an arbitrary name.
                let parents = tandoor_xdl::convert::kmp_parents(kmp)?;
                let mut active = BTreeSet::new();
                for test in [false, true] {
                    active.extend(Kmp::resolve_for("android", "android", host, test, &parents)?.sets);
                }
                if device { active.extend(Kmp::resolve_device(&parents)?.sets); }
                let sets = kmp.get_mut("sourceSets").and_then(Value::as_object_mut)
                    .ok_or_else(|| format!("{path}: missing KMP source sets"))?;
                for name in ["androidMain", "androidHostTest", "androidUnitTest", "androidDeviceTest"] {
                    if sets.contains_key(name) && !active.contains(name) {
                        return Err(format!("{path}: Android source set {name} is not covered by the selected test graph"));
                    }
                }
                sets.retain(|name, _| active.contains(name));
            }
            _ => {}
        }
    }
    if !android { return Err("no Android targets in the Gradle model".into()); }
    modules.retain(|m| !excluded.contains(m["path"].as_str().unwrap()));
    // Do not trim dependency lists or resolved classpaths. A reference to
    // an excluded module must block the import, even on a test classpath.
    for module in modules {
        if let Some(path) = excluded_dependency(module, &excluded) {
            return Err(format!("{} depends on {path}, which is outside the Android import", module["path"]));
        }
    }
    Ok(())
}

fn excluded_dependency<'a>(value: &'a Value, excluded: &BTreeSet<String>) -> Option<&'a str> {
    match value {
        Value::Object(map) => map.get("module").and_then(Value::as_str)
            .filter(|name| excluded.contains(*name))
            .or_else(|| map.values().find_map(|v| excluded_dependency(v, excluded))),
        Value::Array(items) => items.iter().find_map(|v| excluded_dependency(v, excluded)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({"variant":"debug", "modules":[
            {"path":":app", "kind":"androidApplication", "deviceRuntime":[{"module":":helper"}]},
            {"path":":helper", "kind":"jvmLibrary"},
            {"path":":shared", "kind":"kmpLibrary","kmp":{
                "gaps":["unknown processor option"],
                "targets":{
                    "android":{"hostTest":true, "deviceTest":true, "processors":[{"lib":"room"}]},
                    "jvm":{"targetName":"desktop"},
                    "iosArm64":{"processors":[{"lib":"ios"}]}
                },
                "sourceSets":{
                    "commonMain":{"dependsOn":[]},
                    "mobileMain":{"dependsOn":["commonMain"]},
                    "androidMain":{"dependsOn":["mobileMain"],"ksp":[{"lib":"room"}]},
                    "commonTest":{"dependsOn":[]},
                    "androidHostTest":{"dependsOn":["commonTest"]},
                    "integrationTest":{"dependsOn":["commonTest"]},
                    "androidDeviceTest":{"dependsOn":["integrationTest"],"implementation":[{"module":":helper"}]},
                    "desktopMain":{"dependsOn":["commonMain"]},
                    "iosArm64Main":{"dependsOn":["mobileMain"],"implementation":[{"module":":native"}]}
                }
            }},
            {"path":":desktop", "kind":"jvmLibrary","desktopApplication":{"mainClass":"a.Main"}},
            {"path":":native","kind":"kmpLibrary","kmp":{"targets":{"iosArm64":{}}}}
        ]})
    }

    #[test]
    fn preserves_android_dependencies_tests_and_unresolved_gaps() {
        let mut model = fixture();
        let original = model.clone();
        project(&mut model).unwrap();
        let modules = model["modules"].as_array().unwrap();
        assert_eq!(modules.len(), 3);
        assert_eq!(&modules[..2], &original["modules"].as_array().unwrap()[..2]);
        let scoped = &modules[2]["kmp"];
        let full = &original["modules"][2]["kmp"];
        assert_eq!(scoped["gaps"], full["gaps"]);
        assert_eq!(scoped["targets"], json!({"android":full["targets"]["android"]}));
        let sets = scoped["sourceSets"].as_object().unwrap();
        assert_eq!(sets.len(), 7);
        for set in ["commonMain", "mobileMain", "androidMain", "commonTest", "androidHostTest", "integrationTest", "androidDeviceTest"] {
            assert_eq!(sets[set], full["sourceSets"][set]);
        }
        let once = model.clone();
        project(&mut model).unwrap();
        assert_eq!(model, once);
    }

    #[test]
    fn excluded_modules_cannot_vanish_from_retained_classpaths() {
        let mut model = fixture();
        model["modules"][0]["deviceRuntime"][0]["module"] = ":desktop".into();
        assert!(project(&mut model).unwrap_err().contains(":desktop"));
        let mut model = fixture();
        model["modules"][2]["kmp"]["sourceSets"]["commonMain"]["api"] = json!([{"module":":native"}]);
        assert!(project(&mut model).unwrap_err().contains(":native"));
    }

    #[test]
    fn refuses_missing_android_graph_and_invalid_edges() {
        let mut model = fixture();
        model["modules"][2]["kmp"]["targets"].as_object_mut().unwrap().remove("android");
        assert!(project(&mut model).is_err());
        let mut model = fixture();
        model["modules"][2]["kmp"]["sourceSets"]["mobileMain"]["dependsOn"] = json!(["mobileMain"]);
        assert!(project(&mut model).unwrap_err().contains("cycle"));
        let mut model = fixture();
        model["modules"][2]["kmp"]["targets"]["android"]["deviceTest"] = false.into();
        assert!(project(&mut model).unwrap_err().contains("androidDeviceTest"));
        assert!(project(&mut json!({"modules":[{"path":":helper","kind":"jvmLibrary"}]})).is_err());
    }
}
