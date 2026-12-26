//! Gradle's own metadata, `.module` files.
use crate::model::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)] #[serde(default, rename_all = "camelCase")] #[derive(Default)] struct Doc { component: Comp, variants: Vec<Var> }
#[derive(Deserialize, Default)] #[serde(default)] struct Comp { attributes: serde_json::Map<String, Value> }
#[derive(Deserialize, Default)] #[serde(default, rename_all = "camelCase")]
struct Var { name: String, attributes: serde_json::Map<String, Value>, #[serde(rename = "available-at")] available_at: Option<At>, dependencies: Vec<D>, dependency_constraints: Vec<D>, files: Vec<F>, capabilities: Vec<Cap> }
#[derive(Deserialize)] struct At { group: String, module: String, version: String }
#[derive(Deserialize)] struct F { name: String, url: String, sha256: Option<String> }
#[derive(Deserialize)] struct Cap { group: String, name: String }
#[derive(Deserialize, Default)] #[serde(default, rename_all = "camelCase")]
struct D { group: String, module: String, version: V, excludes: Vec<X>, endorse_strict_versions: bool, requested_capabilities: Vec<Cap>, attributes: serde_json::Map<String, Value>, third_party_compatibility: Option<Third> }
#[derive(Deserialize, Default)] #[serde(default)] struct V { requires: String, prefers: String, strictly: String, rejects: Vec<String> }
#[derive(Deserialize)] struct X { group: Option<String>, module: Option<String> }
#[derive(Deserialize)] #[serde(rename_all = "camelCase")] struct Third { artifact_selector: Option<Sel> }
#[derive(Deserialize)] struct Sel { name: String, r#type: String, extension: Option<String>, classifier: Option<String> }

fn attributes(own: &serde_json::Map<String, Value>, under: &serde_json::Map<String, Value>) -> Vec<(Text, Text)> {
    let t = |v: &Value| -> Text { match v { Value::String(s) => s.as_str().into(), v => v.to_string().into() } };
    let mut l: Vec<(Text, Text)> = vec![]; for (k, v) in under.iter().chain(own) { let v = t(v); match l.iter_mut().find(|x| *x.0 == **k) { Some(x) => x.1 = v, None => l.push((k.as_str().into(), v)) } }
    // Before Gradle 5.6 what is in the file was part of the usage.
    if let Some(u) = l.iter().position(|x| &*x.0 == USAGE) { for (end, e) in [("-jars", "jar"), ("-classes", "classes"), ("-resources", "resources")] { if let Some(b) = l[u].1.strip_suffix(end).filter(|b| matches!(*b, "java-api" | "java-runtime")).map(Text::from) { l[u].1 = b; if !l.iter().any(|x| &*x.0 == ELEMENTS) { l.push((ELEMENTS.into(), e.into())); } } } }
    l
}
fn dep(d: D, constraint: bool) -> Dep {
    let any = |s: Option<String>| -> Text { s.unwrap_or_else(|| "*".into()).into() };
    Dep { group: d.group.into(), name: d.module.into(), version: Want { requires: d.version.requires.into(), prefers: d.version.prefers.into(), strictly: d.version.strictly.into(), rejects: d.version.rejects.into_iter().map(Into::into).collect() },
        constraint, endorse: d.endorse_strict_versions && !constraint, force: false, alone: false, attributes: attributes(&d.attributes, &Default::default()), capabilities: d.requested_capabilities.into_iter().map(|c| (c.group.into(), c.name.into())).collect(),
        exclude: d.excludes.into_iter().map(|x| (any(x.group), any(x.module))).collect(), files: d.third_party_compatibility.and_then(|t| t.artifact_selector).map(|s| Named { name: s.name.into(), extension: s.extension.unwrap_or_else(|| s.r#type.clone()).into(), kind: s.r#type.into(), classifier: s.classifier.map(Into::into) }).into_iter().collect() }
}
/// Only variants that a class path can take. Libraries for several platforms have dozens of others.
fn wanted(a: &[(Text, Text)]) -> bool {
    let ok = |k: &str, l: &[&str]| a.iter().find(|x| &*x.0 == k).is_none_or(|x| l.contains(&&*x.1)); ok(CATEGORY, &["library", "platform", "enforced-platform"]) && if a.iter().any(|(k,v)| &**k == PLATFORM && &**v == "native") {
        ok(USAGE, &["kotlin-api", "kotlin-runtime"])
    } else { ok(PLATFORM, &["jvm", "androidJvm"]) && ok(USAGE, &["java-api", "java-runtime"]) }
}
pub fn parse(b: &[u8], from: usize) -> Result<Component, String> {
    let doc: Doc = serde_json::from_slice(b).map_err(|e| e.to_string())?; if doc.variants.is_empty() { return Err("no variants in it".into()); } let mut out = vec![];
    for v in doc.variants {
        let attributes = attributes(&v.attributes, &doc.component.attributes); if !wanted(&attributes) { continue; } let elsewhere = v.available_at.is_some();
        let mut deps: Vec<Dep> = match v.available_at { Some(a) => vec![Dep { group: a.group.into(), name: a.module.into(), version: Want::of(&a.version), ..Default::default() }], None => v.dependencies.into_iter().map(|d| dep(d, false)).chain(v.dependency_constraints.into_iter().map(|d| dep(d, true))).collect() };
        let mut i = 0; while i < deps.len() { if deps[..i].contains(&deps[i]) { deps.remove(i); } else { i += 1; } }
        let files = if elsewhere || v.files.is_empty() { Files::None } else { Files::Listed(v.files.into_iter().map(|f| (f.name.into(), f.url.into(), f.sha256.map(Into::into))).collect()) };
        out.push(Variant { name: v.name.into(), attributes, capabilities: v.capabilities.into_iter().map(|c| (c.group.into(), c.name.into())).collect(), deps, files, elsewhere, exclude: vec![] });
    }
    let forced: Vec<Variant> = out.iter().filter(|v| v.capabilities.is_empty() && v.get(CATEGORY).is_some_and(|c| &**c == "platform")).map(|v| { let mut v = v.clone(); v.name = format!("enforced-{}", v.name).into(); for a in &mut v.attributes { if &*a.0 == CATEGORY { a.1 = "enforced-platform".into(); } } for d in &mut v.deps { d.force = true; } v }).collect();
    out.extend(forced); Ok(Component { variants: out, from })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn keeps_what_a_class_path_can_take() {
        let c = parse(br#"{"formatVersion":"1.1","component":{"group":"x","attributes":{"org.gradle.status":"release"}},"variants":[
            {"name":"metadata","attributes":{"org.gradle.usage":"kotlin-metadata"}},
            {"name":"api","attributes":{"org.gradle.usage":"java-api-jars","org.gradle.jvm.version":8},"dependencies":[{"group":"a","module":"b","version":{"requires":"1"},"excludes":[{"group":"q"}]},{"group":"a","module":"b","version":{"requires":"1"},"excludes":[{"group":"q"}]},{"group":"a","module":"c"}],"dependencyConstraints":[{"group":"a","module":"d","version":{"strictly":"2","requires":"2"}}],"files":[{"name":"x.aar","url":"x-android-1.aar","sha256":"00"}]},
            {"name":"android","attributes":{"org.jetbrains.kotlin.platform.type":"androidJvm"},"available-at":{"url":"../..","group":"g","module":"x-android","version":"1"}}]}"#, 0).unwrap();
        assert_eq!(c.variants.len(), 2); let v = &c.variants[0]; assert_eq!((&**v.get(USAGE).unwrap(), &**v.get(ELEMENTS).unwrap(), &**v.get(JVM).unwrap()), ("java-api", "jar", "8"));
        assert_eq!(v.deps.iter().map(|d| (&*d.name, d.constraint)).collect::<Vec<_>>(), [("b", false), ("c", false), ("d", true)]); assert_eq!(&*v.deps[0].exclude[0].1, "*"); assert!(c.variants[1].elsewhere && &*c.variants[1].deps[0].name == "x-android");
    }
}
