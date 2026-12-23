//! `kiln.lock`: every file from outside that a build uses, with its checksum, and the class paths as Gradle resolved them, in its order.
//!
//! One thing per line, so that a review shows what an update changed:
//! ```text
//! library androidx.activity:activity:1.12.0 activity-1.12.0.aar 5a0c…
//! [runtime :app]
//! :core:data
//! androidx.activity:activity:1.12.0
//! ```
use crate::files::{sha256, Store};
use kiln_xdl::project::{Bucket, Module, Project};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet, HashSet}, fmt::Write, path::PathBuf};

pub const FILE: &str = "kiln.lock";

#[derive(Default, Debug)]
pub struct Lock { pub variant: String, /// Name to files: file name and checksum.
    pub libraries: BTreeMap<String, Vec<(String, String)>>, /// `runtime :app` to the names of modules and libraries in order.
    pub lists: BTreeMap<String, Vec<String>> }

/// What the steps need besides the project's own libraries, tried with this version of the Android tools. `{agp}` and the like are replaced.
const TOOLS: &[(&str, &[&str])] = &[
    ("kotlin", &["org.jetbrains.kotlin:kotlin-build-tools-impl:{kotlin}", "org.jetbrains.kotlin:kotlin-compiler-embeddable:{kotlin}", "org.jetbrains.kotlin:kotlin-compiler-runner:{kotlin}", "org.jetbrains.kotlin:kotlin-daemon-client:{kotlin}", "org.jetbrains.kotlin:kotlin-daemon-embeddable:{kotlin}",
        "org.jetbrains.kotlin:kotlin-script-runtime:{kotlin}", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.jetbrains.kotlin:kotlin-reflect:{kotlin}", "org.jetbrains.kotlin:kotlin-build-tools-api:{kotlin}", "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.8.0", "org.jetbrains:annotations:13.0"]),
    ("worker", &["org.jetbrains.kotlin:kotlin-build-tools-api:{kotlin}", "com.google.devtools.ksp:symbol-processing-api:{ksp}", "com.google.devtools.ksp:symbol-processing-common-deps:{ksp}", "com.google.devtools.ksp:symbol-processing-aa-embeddable:{ksp}", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.8.0"]),
    ("compose", &["org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable:{kotlin}"]),
    ("serialization", &["org.jetbrains.kotlin:kotlin-serialization-compiler-plugin-embeddable:{kotlin}"]),
    ("transform", &["org.ow2.asm:asm:9.9", "org.ow2.asm:asm-commons:9.9", "org.ow2.asm:asm-tree:9.9", "org.ow2.asm:asm-analysis:9.9", "com.android.tools.build:gradle-api:{agp}", "com.google.dagger:hilt-android-gradle-plugin:{hilt}?", "com.google.firebase:perf-plugin:{perf}?", "com.google.guava:guava:33.3.1-jre", "org.slf4j:slf4j-api:2.0.17", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"]),
    ("hilt", &["com.google.dagger:hilt-android-gradle-plugin:{hilt}?", "org.ow2.asm:asm:9.9", "com.squareup:javapoet:1.13.0", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.slf4j:slf4j-api:2.0.17"]),
    ("jacoco", &["org.jacoco:org.jacoco.core:0.8.14", "org.ow2.asm:asm:9.9", "org.ow2.asm:asm-commons:9.9", "org.ow2.asm:asm-tree:9.9"]),
    ("d8", &["com.android.tools.build:builder:{agp}"]),
    ("manifest", &["com.android.tools.build:manifest-merger:{tools}", "com.android.tools:common:{tools}", "com.android.tools:sdk-common:{tools}", "com.android.tools:sdklib:{tools}", "com.google.guava:guava:33.3.1-jre", "com.google.code.gson:gson:2.9.0", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"]),
    ("aapt2", &["com.android.tools.build:aapt2:{agp}-*:{os}"]),
];

impl Lock {
    pub fn parse(text: &str) -> Result<Lock, String> {
        let mut l = Lock::default(); let mut list: Option<String> = None;
        for (i, t) in text.lines().enumerate() {
            let bad = |m: &str| format!("{FILE}:{}: {m}. The file is written by `kiln import`", i + 1);
            if t.is_empty() || t.starts_with('#') { continue; }
            if let Some(n) = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) { l.lists.insert(n.into(), vec![]); list = Some(n.into()); continue; }
            if let Some(n) = &list { l.lists.get_mut(n).unwrap().push(t.into()); continue; }
            let p: Vec<&str> = t.split(' ').collect();
            match p[..] { ["variant", v] => l.variant = v.into(), ["library", n, f, s] => l.libraries.entry(n.into()).or_default().push((f.into(), s.into())), _ => return Err(bad("this line means nothing here")) }
        }
        Ok(l)
    }
    pub fn text(&self) -> String {
        let mut o = format!("# Written by `kiln import`; do not edit. Every file from outside, with its checksum, and the class paths in order.\nvariant {}\n", self.variant);
        for (n, l) in &self.libraries { for (f, s) in l { let _ = writeln!(o, "library {n} {f} {s}"); } }
        for (n, l) in &self.lists { let _ = writeln!(o, "\n[{n}]"); for x in l { let _ = writeln!(o, "{x}"); } }
        o
    }
    pub fn list(&self, kind: &str, module: &str) -> &[String] { self.lists.get(&if module.is_empty() { kind.to_string() } else { format!("{kind} {module}") }).map_or(&[], Vec::as_slice) }

    /// Files of a tool, in order. An empty list means that this project does not have it.
    pub fn tool(&self, name: &str, store: &Store) -> Result<Vec<PathBuf>, String> { self.list("tool", name).iter().map(|n| self.files(n, store)).collect::<Result<Vec<_>, _>>().map(|v| v.concat()) }
    pub fn files(&self, library: &str, store: &Store) -> Result<Vec<PathBuf>, String> {
        self.libraries.get(library).ok_or_else(|| format!("{FILE} uses {library} but does not list it"))?.iter().map(|(f, s)| store.find(library, f, s)).collect()
    }

    /// From what Gradle ended up with, as `import/model.init.gradle` writes it.
    pub fn of_model(m: &Value, p: &Project, store: &Store) -> Result<Lock, String> {
        let mut l = Lock { variant: m["variant"].as_str().unwrap_or("").into(), ..Default::default() }; let mods = m["modules"].as_array().ok_or("the model has no modules")?;
        let mut versions: BTreeMap<&str, String> = BTreeMap::new(); let mut protoc = None;
        for x in mods {
            let path = x["path"].as_str().unwrap_or("");
            for kind in ["compile", "runtime", "processors", "desugarLib"] {
                let Some(a) = x[kind].as_array() else { continue }; let mut names: Vec<(u64, usize, String)> = vec![]; let mut seen = HashSet::new();
                for (i, e) in a.iter().enumerate() {
                    if let Some(u) = e["unresolved"].as_str() { return Err(format!("Gradle could not resolve {u} for {path}: {}", e["why"].as_str().unwrap_or(""))); }
                    let name = e["module"].as_str().or(e["lib"].as_str()).unwrap_or("").to_string(); if !seen.insert(name.clone()) { continue; }
                    if e["module"].is_null() { l.add(&name, e["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(PathBuf::from))?; }
                    names.push((e["rank"].as_u64().unwrap_or(u64::MAX), i, name));
                }
                names.sort(); let names: Vec<String> = names.into_iter().map(|n| n.2).collect();
                if kind == "desugarLib" { if !names.is_empty() { l.lists.insert("desugaring".into(), names); } } else if !names.is_empty() { l.lists.insert(format!("{kind} {path}"), names); }
            }
            if let Some(a) = x["manifests"].as_array() { l.lists.insert(format!("manifests {path}"), a.iter().filter_map(|v| v.as_str().map(String::from)).collect()); }
            if let Some(v) = x["agp"].as_str() { versions.insert("agp", v.into()); }
            for j in x["pluginJars"].as_array().into_iter().flatten().filter_map(Value::as_str) { for (k, n) in [("hilt", "hilt-android-gradle-plugin-"), ("perf", "perf-plugin-")] { if let Some(v) = j.strip_prefix(n).and_then(|j| j.strip_suffix(".jar")) { versions.insert(k, v.into()); } } }
            for c in x["declared"].as_object().into_iter().flatten().flat_map(|(_, v)| v.as_array().into_iter().flatten()) { if let Some(v) = c["lib"].as_str().and_then(|s| s.strip_prefix("com.google.protobuf:protoc:")) { protoc = Some(v.to_string()); } }
        }
        versions.insert("kotlin", p.kotlin_version.clone()); if let Some(k) = &p.ksp_version { versions.insert("ksp", k.clone()); }
        // The Android tools count their versions 23 ahead of the plugin's.
        if let Some(a) = versions.get("agp").cloned() { let (major, rest) = a.split_once('.').ok_or("the Android plugin has an odd version")?; versions.insert("tools", format!("{}.{rest}", major.parse::<u32>().map_err(|e| e.to_string())? + 23)); }
        versions.insert("os", match (std::env::consts::OS, std::env::consts::ARCH) { ("macos", _) => "osx", _ => "linux" }.into());
        for (tool, want) in TOOLS {
            let mut names = vec![];
            for w in *want {
                let (w, optional) = w.strip_suffix('?').map_or((*w, false), |w| (w, true)); let mut n = w.to_string(); for (k, v) in &versions { n = n.replace(&format!("{{{k}}}"), v); }
                if n.contains('{') { if optional || matches!(*tool, "worker") { continue; } return Err(format!("{tool} needs {w}, and the project does not say which version")); }
                let (name, file) = store.locate(&n)?; l.add(&name, [file].into_iter())?; names.push(name);
            }
            l.lists.insert(format!("tool {tool}"), names);
        }
        if let Some(v) = protoc { let (name, file) = store.locate(&format!("com.google.protobuf:protoc:{v}:{}-x86_64@exe", versions["os"]))?; l.add(&name, [file].into_iter())?; l.lists.insert("tool protoc".into(), vec![name]); }
        for x in &p.modules { l.lists.insert(format!("declared {}", x.path), vec![declared(x)]); } l.lists.insert("tools".into(), tools(p));
        Ok(l)
    }
    fn add(&mut self, name: &str, files: impl Iterator<Item = PathBuf>) -> Result<(), String> {
        for f in files { let n = f.file_name().unwrap_or_default().to_string_lossy().into_owned(); let l = self.libraries.entry(name.into()).or_default(); if l.iter().all(|x| x.0 != n) { l.push((n, sha256(&f)?)); } }
        Ok(())
    }
    /// The lock was made for certain dependencies. If the build files say something else now, the class paths may be wrong.
    pub fn fits(&self, p: &Project) -> Result<(), String> {
        let known: BTreeSet<&str> = self.lists.keys().filter_map(|k| k.strip_prefix("declared ")).collect(); let mut bad = vec![];
        for m in &p.modules { if self.list("declared", &m.path).first() != Some(&declared(m)) { bad.push(m.path.as_str()); } }
        bad.extend(known.iter().filter(|k| p.module(k).is_none())); bad.sort();
        if self.list("tools", "") != tools(p) { return Err(format!("{FILE} was made for other versions of Kotlin or KSP ({}) than the build files name ({}): run `kiln import` again", self.list("tools", "").join(", "), tools(p).join(", "))); }
        if bad.is_empty() { return Ok(()); }
        Err(format!("the dependencies of {} are not those in {FILE}. Kiln cannot resolve libraries by itself yet: change them in the Gradle files too and run `kiln import`", bad.join(", ")))
    }
}
fn tools(p: &Project) -> Vec<String> { [Some(format!("kotlin {}", p.kotlin_version)), p.ksp_version.as_ref().map(|k| format!("ksp {k}"))].into_iter().flatten().collect() }
/// A short hash of what a module declares that can change a class path.
fn declared(m: &Module) -> String {
    let mut l: Vec<String> = m.dependencies.iter().map(|d| format!("{:?} {:?} {:?} {:?} {:?} {}", d.scope, if d.bucket == Bucket::Api { "api" } else { "" }, d.configuration(), d.on, d.exclude, d.transitive)).collect();
    if let Some(d) = m.android.as_ref().and_then(|a| a.desugaring.as_ref()) { l.push(format!("desugaring {d:?}")); } if let Some(x) = &m.features.protobuf { l.push(format!("protoc {:?}", x.protoc)); }
    l.sort(); blake3::hash(l.join("\n").as_bytes()).to_hex()[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn reads_what_it_writes() {
        let mut l = Lock { variant: "demoDebug".into(), ..Default::default() }; l.libraries.insert("a:b:1".into(), vec![("b-1.jar".into(), "00".into())]); l.lists.insert("runtime :app".into(), vec![":core".into(), "a:b:1".into()]);
        let t = l.text(); let r = Lock::parse(&t).unwrap(); assert_eq!(r.text(), t); assert_eq!(r.list("runtime", ":app"), [":core", "a:b:1"]); assert!(Lock::parse("nonsense here").unwrap_err().starts_with("kiln.lock:1: "));
    }
}
