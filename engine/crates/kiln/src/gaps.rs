//! Where Kiln would build something else than Gradle, as far as Gradle's own model shows it.
//!
//! Kiln does not have a word for everything Android's plugin can do. That is no harm as long as nobody finds out from a wrong app: `kiln import` lists every such place.
use crate::compile::java_text;
use kiln_xdl::convert::NATIVE;
use kiln_xdl::project::{ConstantValue, Module, ModuleKind, Project};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, path::Path};

/// The Android plugin whose behaviour the steps follow.
pub const PLUGIN: &str = kiln_xdl::project::ANDROID_PLUGIN;

pub fn find(model: &Value, p: &Project) -> Vec<String> {
    let mut out = vec![]; let root = model["root"].as_str().unwrap_or(""); let mut plugins: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for x in model["modules"].as_array().into_iter().flatten() {
        let path = x["path"].as_str().unwrap_or(""); let Some(m) = p.module(path) else { continue }; for u in kiln_xdl::convert::unknown_plugins(x) { plugins.entry(u).or_default().push(path); }
        let mut l = vec![]; if m.kind != ModuleKind::AndroidTest { module(x, m, p, root, &mut l); } out.extend(l.into_iter().map(|g| format!("{path}: {g}")));
        if let Some(v) = x["agp"].as_str().filter(|v| *v != PLUGIN && m.kind == ModuleKind::AndroidApplication) { out.push(format!("Kiln follows version {PLUGIN} of the Android plugin, and the project uses {v}")); }
    }
    out.extend(plugins.into_iter().map(|(n, m)| format!("the plugin {n} ({}): Kiln does not know what it does", m.join(", ")))); out
}
fn words(v: &Value) -> Vec<&str> { v.as_array().into_iter().flatten().filter_map(Value::as_str).collect() }
fn module(x: &Value, m: &Module, p: &Project, root: &str, out: &mut Vec<String>) {
    let (a, e) = (&x["android"], &x["effective"]);
    // Folders with sources in places Kiln does not look at.
    let base = Path::new(root).join(&m.dir); let all: Vec<&str> = if m.android.is_some() { words(&e["sets"]) } else { vec!["main"] }; let sets = if m.android.is_some() { &a["sourceSets"] } else { &x["sourceSets"] };
    let mut odd = BTreeSet::new();
    for s in &all { for (kind, dirs) in sets[*s].as_object().into_iter().flatten() {
        if kind == "manifest" { if let Some(f) = dirs.as_str().filter(|f| Path::new(f).is_file() && Path::new(f) != base.join("src").join(s).join("AndroidManifest.xml")) { odd.insert(f.to_string()); } continue; }
        let usual: Vec<_> = match kind.as_str() { "jni" => vec!["jniLibs"], "java" | "kotlin" => vec!["java", "kotlin"], k => vec![k] }.iter().map(|k| base.join("src").join(s).join(k)).collect();
        for d in words(dirs) { let d = Path::new(d); let k = match kind.as_str() { "jni" => "jniLibs", "java" => "kotlin", k => k }; if m.sources.iter().filter(|x| x.0 == *s).flat_map(|x| &x.1).any(|x| x.0 == k && crate::files::plain(&base.join(&x.1)) == crate::files::plain(d)) { continue; } // Kiln runs protoc itself.
            if m.features.protobuf.is_some() && d.starts_with(base.join("build/generated/sources/proto")) { continue; }
            if !usual.iter().any(|u| u == d) && holds_files(d) { odd.insert(d.to_string_lossy().into_owned()); } }
    } }
    for d in odd { out.push(format!("it takes sources from {}, and Kiln only from src/<name>/<kind>", d.strip_prefix(root).unwrap_or(&d).trim_start_matches('/'))); }
    let declared = |n: &dyn Fn(&str) -> bool| x["declared"].as_object().into_iter().flatten().any(|(c, l)| n(c) && l.as_array().is_some_and(|l| !l.is_empty()));
    if declared(&|c| c == "kapt" || c.starts_with("kapt")) { out.push("kapt is not supported; many generators have a version for KSP".into()); }
    if declared(&|c| c == "annotationProcessor" || (c.ends_with("AnnotationProcessor") && !c.to_lowercase().contains("test"))) { out.push("annotation processors for Java are not supported".into()); }
    let Some(k) = &m.android else { return }; for f in ["dataBinding", "aidl", "renderScript", "prefab", "mlModelBinding"] { if a["features"][f] == true { out.push(format!("the build feature {f} is not supported")); } }
    if e.is_null() { return; }
    for (what, l) in [("resValues", &e["resValues"]), ("abiFilters", &e["abiFilters"]), ("splits", &e["splits"]), ("parts of an app that the store delivers separately", &e["parts"]), ("noCompress", &e["noCompress"]), ("filters for languages", &e["locales"])] { let l = words(l); if !l.is_empty() { out.push(format!("{what} are not supported: {}", l.iter().map(|x| x.strip_prefix(root).unwrap_or(x)).collect::<Vec<_>>().join(", "))); } }
    if e["localeConfig"] == true { out.push("generateLocaleConfig is not supported".into()); }
    // What the build files say about this variant.
    let name = x["variant"].as_str().unwrap_or(""); let Some(v) = m.variants().into_iter().find(|v| v.name == name) else { out.push(format!("the build files give it no variant {name}")); return };
    let flavors: Vec<_> = v.flavors.iter().filter_map(|n| k.flavors.iter().find(|f| &f.name == n)).collect(); let bt = k.build_types.iter().find(|b| b.name == v.build_type); let o = &p.outside;
    match (&m.features.native_code, e["native"].as_array().is_some_and(|l| !l.is_empty())) {
        (Some(n), true) => { let c = &e["cmake"]; let lists = [&n.arguments, &n.c_flags, &n.cpp_flags, &n.targets, &n.abis]; if c["ndk"] != n.ndk.as_str() || c["version"].as_str().is_some_and(|v| v != n.cmake_version) || NATIVE.iter().zip(lists).any(|(w, l)| words(&c[w.0]) != *l) { out.push("CMake gets other settings from Gradle than nativeCode says".into()); } }
        (None, false) => {} _ => out.push("native code built by CMake or ndk-build is in only one of Gradle and the build files".into()) }
    let mine: BTreeSet<&str> = k.placeholders.iter().chain(flavors.iter().flat_map(|f| &f.placeholders)).chain(bt.iter().flat_map(|b| &b.placeholders)).map(|x| x.0.as_str()).collect();
    let l: Vec<&str> = words(&e["placeholders"]).into_iter().filter(|n| !mine.contains(n)).collect(); if !l.is_empty() { out.push(format!("Gradle fills these placeholders in the manifest, and the build files do not: {}", l.join(", "))); }
    if (a["features"]["viewBinding"] == true) != m.features.view_binding.is_some() { out.push("viewBinding is on in only one of Gradle and the build files".into()); }
    let mut same = |what: &str, gradle: Option<String>, kiln: Option<String>| if gradle.is_some() && gradle != kiln { out.push(format!("{what} is {} in Gradle and {} in the build files", gradle.unwrap(), kiln.unwrap_or("not set".into()))); };
    let (text, number) = (|v: &Value| v.as_str().map(String::from), |v: &Value| v.as_i64().map(|n| n.to_string()));
    same("minSdk", number(&e["minSdk"]), Some(flavors.iter().find_map(|f| f.min_sdk).unwrap_or(k.min_sdk).to_string()));
    if m.kind == ModuleKind::AndroidApplication {
        let (mut id, mut ver) = (k.application_id.clone().unwrap_or(k.namespace.clone()), k.version_name.as_ref().and_then(|g| o.text(g).ok()));
        for (i, n) in flavors.iter().map(|f| (&f.application_id_suffix, &f.version_name_suffix)).chain(bt.map(|b| (&b.application_id_suffix, &b.version_name_suffix))) { if let Some(s) = i { if !s.starts_with('.') { id.push('.'); } id.push_str(s); } if let (Some(s), Some(v)) = (n, ver.as_mut()) { v.push_str(s); } }
        same("applicationId", text(&e["applicationId"]), Some(id)); same("versionName", text(&e["versionName"]), ver); same("versionCode", number(&e["versionCode"]), k.version_code.as_ref().and_then(|c| o.number(c).ok()).map(|n| n.to_string())); same("targetSdk", number(&e["targetSdk"]), k.target_sdk.map(|n| n.to_string()));
        if let Some(f) = e["signing"]["file"].as_str() {
            let key = bt.and_then(|b| b.signing.as_deref()).unwrap_or("debug"); let own = k.signing.iter().find(|s| s.name == key).and_then(|s| o.text(&s.store_file).ok()).map(|s| base.join(s));
            if own.as_deref().map_or(!f.ends_with(".android/debug.keystore"), |s| s != Path::new(f)) { out.push(format!("Gradle signs with {}, and the build files do not", f.strip_prefix(root).unwrap_or(f))); }
        }
    }
    // Names only: a value may be a secret.
    if a["features"]["buildConfig"] == true {
        let mut mine: BTreeMap<&str, (String, String)> = BTreeMap::new(); let more = flavors.iter().rev().flat_map(|f| &f.build_config).chain(bt.into_iter().flat_map(|b| &b.build_config));
        for c in k.build_config.iter().flatten().chain(more) { let v = match &c.value { ConstantValue::Java(j) => j.clone(), ConstantValue::Plain(g) => { let t = o.text(g).unwrap_or_default(); if c.java_type == "String" { java_text(&t) } else { t } } }; mine.insert(&c.name, (c.java_type.clone(), v)); }
        let theirs: BTreeMap<&str, (String, String)> = e["buildConfigFields"].as_object().into_iter().flatten().map(|(n, f)| (n.as_str(), (f[0].as_str().unwrap_or("").into(), f[1].as_str().unwrap_or("").into()))).collect();
        let odd: BTreeSet<&str> = mine.keys().chain(theirs.keys()).copied().filter(|n| mine.get(n) != theirs.get(n)).collect(); if !odd.is_empty() { out.push(format!("these fields of BuildConfig are not the same in Gradle and in the build files: {}", odd.into_iter().collect::<Vec<_>>().join(", "))); }
        if k.build_config.is_none() { out.push("Gradle gives it a class BuildConfig, and the build files do not".into()); }
    }
}
fn holds_files(d: &Path) -> bool { !crate::files::list(d, &|_| true).is_empty() }

#[cfg(test)]
mod tests {
    use super::*;
    /// A small application as Gradle and the build file have it, with one thing changed in Gradle at a time.
    fn gaps(change: &str) -> Vec<String> {
        let d = std::env::temp_dir().join(format!("kiln-gaps-{}", crate::files::unique())); let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n"); w("app/kiln.xdl", "androidApplication {\n  applicationId \"a.b\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.b\"\n  compileSdk 36\n  minSdk 24\n  java 11\n}\n"); w("shared/res/values/a.xml", "<resources/>");
        let mut m: Value = serde_json::from_str(r#"{"modules":[{"path":":app","variant":"debug","agp":"9.3.2","plugins":[],"declared":{},"android":{"features":{},"sourceSets":{}},"effective":{"applicationId":"a.b","versionCode":1,"versionName":"1","minSdk":24,"sets":["main","debug"],"signing":{"file":"/home/u/.android/debug.keystore"}}}]}"#).unwrap(); m["root"] = d.to_str().unwrap().into();
        fn merge(a: &mut Value, b: Value) { match (a, b) { (Value::Object(a), Value::Object(b)) => for (k, v) in b { merge(a.entry(k).or_insert(Value::Null), v) }, (a, b) => *a = b } }
        merge(&mut m["modules"][0], serde_json::from_str(&change.replace("ROOT", d.to_str().unwrap())).unwrap()); let p = kiln_xdl::load(&d, &[]).unwrap_or_else(|e| panic!("{e:?}")); let r = find(&m, &p); crate::files::remove(&d).unwrap(); r
    }
    #[test] fn nothing_is_dropped_in_silence() {
        assert!(gaps("{}").is_empty(), "{:?}", gaps("{}"));
        for (change, word) in [(r#"{"effective":{"applicationId":"a.pro"}}"#, "applicationId"), (r#"{"effective":{"versionName":"9"}}"#, "versionName"), (r#"{"effective":{"minSdk":28}}"#, "minSdk"), (r#"{"effective":{"signing":{"file":"/x/team.jks"}}}"#, "signs"), (r#"{"effective":{"native":["/x/CMakeLists.txt"]}}"#, "CMake"), (r#"{"effective":{"abiFilters":["arm64-v8a"]}}"#, "abiFilters"),
            (r#"{"effective":{"noCompress":["onnx"]}}"#, "noCompress"), (r#"{"effective":{"parts":[":maps"]}}"#, "delivers separately are not supported: :maps"), (r#"{"effective":{"placeholders":["key"]}}"#, "placeholders"), (r#"{"effective":{"resValues":["key"]}}"#, "resValues"), (r#"{"android":{"features":{"viewBinding":true}}}"#, "viewBinding"), (r#"{"android":{"features":{"buildConfig":true}}}"#, "BuildConfig"), (r#"{"android":{"sourceSets":{"main":{"res":["ROOT/shared/res"]}}}}"#, "shared/res"),
            (r#"{"plugins":["com.acme.MagicPlugin_Decorated"]}"#, "MagicPlugin"), (r#"{"declared":{"kapt":[{"lib":"a:b:1"}]}}"#, "kapt"), (r#"{"agp":"8.0.0"}"#, "8.0.0")] { let g = gaps(change); assert!(g.len() == 1 && g[0].contains(word), "{change}: {g:?}"); }
    }
}
