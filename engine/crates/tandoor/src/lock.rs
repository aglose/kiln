//! `tandoor.lock`: every file from outside that a build uses, with its checksum, and the class paths in Gradle's order.
//!
//! One thing per line, so that a review shows what an update changed:
//! ```text
//! library androidx.activity:activity:1.12.0 activity-1.12.0.aar 5a0c… google
//! [runtime :app demoDebug]
//! :core:data
//! androidx.activity:activity:1.12.0
//! ```
//! Tandoor writes it when the build files ask for something else than before. Whoever has it needs to ask no repository what a library consists of.
use crate::files::Store;
use tandoor_resolve::{graph::File, model::Id, repos::{Repos, ANYWHERE}};
use tandoor_xdl::{catalog::Library, project::{AndroidPlugin, Detekt, Ktlint, Module, Project}};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet, HashSet}, fmt::Write, path::PathBuf, sync::{Arc, Mutex, Weak}};

pub const FILE: &str = "tandoor.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry { pub file: String, pub sum: String, /// The repository's name; empty if nobody knows it.
    pub from: String, /// Its address relative to the folder of the version, if that is not its name.
    pub at: Option<String> }
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Lock(Arc<Contents>);

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Contents { pub libraries: BTreeMap<String, Vec<Entry>>, /// `runtime :app demoDebug` to the names of modules and libraries in order.
    pub lists: BTreeMap<String, Vec<String>> }

impl std::ops::Deref for Lock {
    type Target = Contents;
    fn deref(&self) -> &Contents { &self.0 }
}
impl std::ops::DerefMut for Lock {
    fn deref_mut(&mut self) -> &mut Contents { Arc::make_mut(&mut self.0) }
}

/// Remember only the last text on the request thread. The running engine
/// owns the parsed lists. Dropping or editing its lock ends reuse.
#[derive(Default)]
struct LastLock { text: String, parsed: Weak<Contents> }

impl LastLock {
    fn parse(&mut self, text: String) -> Result<Lock, String> {
        if text == self.text {
            if let Some(parsed) = self.parsed.upgrade() { return Ok(Lock(parsed)); }
        }
        let lock = Lock::parse(&text)?;
        self.text = text;
        self.parsed = Arc::downgrade(&lock.0);
        Ok(lock)
    }
}
/// The name of a list. A module without Android has no variant.
pub fn key(kind: &str, module: &str, variant: &str) -> String { format!("{kind} {module} {variant}").trim_end().to_string() }

/// The tools that read only the sources. Their lists are named after what the build files ask for, so that modules may differ.
/// Nothing that builds uses them: a build neither gets their files nor changes with them.
pub fn for_sources(tool: &str) -> bool { tool.starts_with("ktlint-") || tool.starts_with("detekt-") }
/// Plugins are executable tools, separate from both the app dependencies and Tandoor's worker compilation.
pub const COMPILER_PLUGIN: &str = "compiler-plugin-";
pub fn compiler_plugin(dep: &Library) -> String { format!("{COMPILER_PLUGIN}{}", short(&[dep.to_string()])) }
pub fn local_plugin(m: &Module, id: &str) -> String {
    key("plugin", m.owner().or_else(|| m.path.strip_suffix("@androidTest")).unwrap_or(&m.path), id)
}

fn names(l: &[Library]) -> Vec<String> { l.iter().map(Library::to_string).collect() }
/// Rules for ktlint are written against its own classes, so both are one class path.
pub fn ktlint(k: &Ktlint) -> String { if k.rule_sets.is_empty() { format!("ktlint-{}", k.version) } else { format!("ktlint-{}-{}", k.version, short(&names(&k.rule_sets))) } }
pub fn detekt(d: &Detekt) -> String { format!("detekt-{}", d.version) }
/// detekt loads its plugins beside itself, and Gradle finds their class path apart from detekt's.
pub fn detekt_plugins(d: &Detekt) -> Option<String> { (!d.plugins.is_empty()).then(|| format!("detekt-plugins-{}", short(&names(&d.plugins)))) }
/// Classes to analyze against, never loaded as rules or as part of the CLI.
pub fn detekt_classpath(d: &Detekt) -> Option<String> { (!d.classpath.is_empty()).then(|| format!("detekt-classpath-{}", short(&names(&d.classpath)))) }

/// The version of the Android tools whose behaviour the steps follow; `{tools}` is how its own libraries count.
fn versions(plugin: AndroidPlugin) -> [(&'static str, &'static str); 3] {
    let tools = match plugin {
        AndroidPlugin::V9_3_2 => "32.3.2",
        AndroidPlugin::V9_3_3 => "32.3.3",
        AndroidPlugin::V9_5_3 => "32.5.3",
        AndroidPlugin::V9_6_0Alpha08 => "32.6.0-alpha08",
    };
    [("{agp}", plugin.version()), ("{tools}", tools), ("{perf}", "2.0.2")]
}
/// Pin both hosts so a lock written on macOS can build on Linux and vice versa.
fn aapt2(plugin: AndroidPlugin) -> (&'static str, [(&'static str, &'static str); 2]) {
    match plugin {
        // Google Maven publishes identical host jars for both 15703166 builds.
        AndroidPlugin::V9_3_2 | AndroidPlugin::V9_3_3 => (
            if plugin == AndroidPlugin::V9_3_2 { "9.3.2-15703166" } else { "9.3.3-15703166" }, [
            ("linux", "e772a3dae8354764f1b0793903218427f483982445207f2e4ffc8c2026755bd4"),
            ("osx", "1e35bc2ce18c3aae840be2a29659ce50d6043e907a44d98ee1cf375d044fa29c"),
        ]),
        AndroidPlugin::V9_5_3 => ("9.5.3-16666295", [
            ("linux", "fa1014cb1431622d292ef55ba870e75882ea19987bec541698b912f446a2d08f"),
            ("osx", "a43df4c45549e8a877a8d61b130ee255669eec8a36064f2fc8cd58206457f2a3"),
        ]),
        AndroidPlugin::V9_6_0Alpha08 => ("9.6.0-alpha08-16953823", [
            ("linux", "28dfb52bb58fbd7cb916ece1a3db3374b505b039a9a22a2e56944bac105e1628"),
            ("osx", "86afb71b53d8f385be9ffe66d3779d3945d2d5fc499198e3d6ddbfc692925d8a"),
        ]),
    }
}
const PROTOC: [&str; 4] = ["linux-x86_64", "linux-aarch_64", "osx-x86_64", "osx-aarch_64"];
/// The version of JaCoCo that comes with the Android tools.
const JACOCO: &str = "0.8.14";
// The Compose compiler plugin supplies a separate mapping generator starting in Kotlin 2.3.
const COMPOSE_MAPPING_ASM: &str = "9.9.1";
pub(crate) fn compose_mapping_artifact(kotlin: &str) -> String {
    format!("org.jetbrains.kotlin:compose-group-mapping:{kotlin}")
}
fn compose_mapping_parts(kotlin: &str) -> Vec<String> {
    vec![
        compose_mapping_artifact(kotlin),
        format!("org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"),
        format!("org.ow2.asm:asm:{COMPOSE_MAPPING_ASM}"),
        format!("org.ow2.asm:asm-tree:{COMPOSE_MAPPING_ASM}"),
    ]
}
fn compose_mapping(p: &Project) -> bool {
    p.modules.iter().any(|m| m.features.compose.is_some())
        && p.modules.iter().any(|m| m.android.as_ref().is_some_and(|a| a.build_types.iter().any(|b| b.minify.is_some())))
}

/// Reads layouts for data binding as Android's plugin does. The annotation processor is not here: it is a dependency of the modules.
const DATA_BINDING: &[&str] = &["androidx.databinding:databinding-compiler-common:{agp}", "androidx.databinding:databinding-common:{agp}", "com.android.databinding:baseLibrary:{agp}", "com.android.tools:annotations:{tools}", "com.google.code.gson:gson:2.11.0", "com.google.guava:guava:33.4.0-jre", "com.google.guava:failureaccess:1.0.2",
    "com.googlecode.juniversalchardet:juniversalchardet:1.0.3", "com.squareup:javapoet:1.13.0", "commons-io:commons-io:2.16.1", "org.glassfish.jaxb:jaxb-runtime:2.3.2", "org.glassfish.jaxb:txw2:2.3.2", "com.sun.istack:istack-commons-runtime:3.0.8", "org.jvnet.staxex:stax-ex:1.8.1", "com.sun.xml.fastinfoset:FastInfoset:1.2.16", "jakarta.xml.bind:jakarta.xml.bind-api:2.3.2", "jakarta.activation:jakarta.activation-api:1.2.1",
    "com.android.tools.build.jetifier:jetifier-core:1.0.0-beta10", "org.jetbrains.kotlin:kotlin-stdlib:2.2.10"];
fn data_binding(p: &Project) -> bool { p.modules.iter().any(|m| m.features.data_binding.is_some()) }
fn data_binding_parts(plugin: AndroidPlugin) -> Vec<String> { DATA_BINDING.iter().map(|n| versions(plugin).iter().fold(n.to_string(), |n, (k, v)| n.replace(k, v))).collect() }

/// What the steps need besides the project's own libraries. `{kotlin}` and the like are replaced; a tool is only there if everything in its first line has a version.
const TOOLS: &[(&str, &[&str])] = &[
    ("kotlin", &["org.jetbrains.kotlin:kotlin-build-tools-impl:{kotlin}", "org.jetbrains.kotlin:kotlin-compiler-embeddable:{kotlin}", "org.jetbrains.kotlin:kotlin-compiler-runner:{kotlin}", "org.jetbrains.kotlin:kotlin-daemon-client:{kotlin}", "org.jetbrains.kotlin:kotlin-daemon-embeddable:{kotlin}",
        "org.jetbrains.kotlin:kotlin-script-runtime:{kotlin}", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.jetbrains.kotlin:kotlin-reflect:{kotlin}", "org.jetbrains.kotlin:kotlin-build-tools-api:{kotlin}", "org.jetbrains.kotlin:kotlin-tooling-core:{kotlin}", "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.8.0", "org.jetbrains:annotations:13.0"]),
    ("worker", &["org.jetbrains.kotlin:kotlin-build-tools-api:{kotlin}", "com.google.devtools.ksp:symbol-processing-api:{ksp}?", "com.google.devtools.ksp:symbol-processing-common-deps:{ksp}?", "com.google.devtools.ksp:symbol-processing-aa-embeddable:{ksp}?", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.8.0"]),
    ("compose", &["org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable:{compose}"]),
    ("serialization", &["org.jetbrains.kotlin:kotlin-serialization-compiler-plugin-embeddable:{serialization}"]),
    ("parcelize", &["org.jetbrains.kotlin:kotlin-parcelize-compiler:{parcelize}"]),
    ("metro", &["dev.zacsweers.metro:compiler:{metro}"]),
    ("transform", &["org.ow2.asm:asm:9.9", "org.ow2.asm:asm-commons:9.9", "org.ow2.asm:asm-tree:9.9", "org.ow2.asm:asm-analysis:9.9", "com.android.tools.build:gradle-api:{agp}", "com.google.dagger:hilt-android-gradle-plugin:{hilt}?", "com.google.firebase:perf-plugin:{perf}?", "com.google.guava:guava:33.3.1-jre", "org.slf4j:slf4j-api:2.0.17", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"]),
    ("hilt", &["com.google.dagger:hilt-android-gradle-plugin:{hilt}", "org.ow2.asm:asm:9.9", "com.squareup:javapoet:1.13.0", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}", "org.slf4j:slf4j-api:2.0.17"]),
    ("jacoco", &["org.jacoco:org.jacoco.core:{jacoco}", "org.ow2.asm:asm:9.9", "org.ow2.asm:asm-commons:9.9", "org.ow2.asm:asm-tree:9.9"]),
    ("d8", &["com.android.tools.build:builder:{agp}"]),
    // The rules that every application starts with, and the compiler for profiles. Only for what is not for debugging.
    ("android", &["com.android.tools.build:gradle:{release}", "org.ow2.asm:asm:9.9", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"]),
    ("manifest", &["com.android.tools.build:manifest-merger:{tools}", "com.android.tools:common:{tools}", "com.android.tools:sdk-common:{tools}", "com.android.tools:sdklib:{tools}", "com.google.guava:guava:33.3.1-jre", "com.google.code.gson:gson:2.9.0", "org.jetbrains.kotlin:kotlin-stdlib:{kotlin}"]),
];
fn os() -> &'static str { if std::env::consts::OS == "macos" { "osx" } else { "linux" } }

impl Lock {
    pub fn from_file(text: String) -> Result<Lock, String> {
        if !crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed) {
            return Self::parse(&text);
        }
        thread_local! { static LAST: std::cell::RefCell<LastLock> = Default::default(); }
        LAST.with(|last| last.borrow_mut().parse(text))
    }

    pub fn parse(text: &str) -> Result<Lock, String> {
        let mut l = Contents::default(); let mut list: Vec<String> = vec![];
        for (i, t) in text.lines().enumerate() {
            if t.is_empty() || t.starts_with('#') { continue; }
            // Variants with the same list share it: `[compile :core:data demoDebug prodDebug]`.
            if let Some(n) = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) { let p: Vec<&str> = n.split(' ').collect(); list = if p.len() < 3 || p[0] == "tool" { vec![n.into()] } else { p[2..].iter().map(|v| key(p[0], p[1], v)).collect() }; for n in &list { l.lists.insert(n.clone(), vec![]); } continue; }
            if !list.is_empty() { for n in &list { l.lists.get_mut(n).unwrap().push(t.into()); } continue; }
            let p: Vec<&str> = t.split(' ').collect(); let ["library", n, f, s, ref more @ ..] = p[..] else { return Err(format!("{FILE}:{}: this line means nothing here. Tandoor writes the file: delete it, and the next build makes a new one", i + 1)) };
            let mut parts = n.split('#').next().unwrap().split(':').skip(1);
            if let (Some(name), Some(version)) = (parts.next(), parts.next()) {
                if version.ends_with("-SNAPSHOT") && (s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit())
                    || !matches!(more, [repo, path] if *repo != "?" && tandoor_resolve::snapshot::pinned(name, version, f, path))) {
                    return Err(format!("{FILE}:{}: {n} needs a timestamped snapshot file, repository and SHA-256 checksum. Restore the lock or remove it and run tandoor lock", i + 1));
                }
            }
            l.libraries.entry(n.into()).or_default().push(Entry { file: f.into(), sum: s.into(), from: more.first().filter(|x| **x != "?").map_or(String::new(), |x| x.to_string()), at: more.get(1).map(|x| x.to_string()) });
        }
        Ok(Lock(Arc::new(l)))
    }
    pub fn text(&self) -> String {
        let mut o = String::from("# Written by Tandoor; do not edit. Every file from outside with its checksum and where it comes from, and the class paths in order.\n");
        for (n, l) in &self.libraries { for e in l { let from = if e.from.is_empty() { "?" } else { &e.from }; let _ = writeln!(o, "library {n} {} {} {from}{}", e.file, e.sum, e.at.as_ref().map_or(String::new(), |a| format!(" {a}"))); } }
        let mut done = HashSet::new();
        for (n, l) in &self.lists {
            if !done.insert(n) { continue; } let p: Vec<&str> = n.split(' ').collect(); let mut head = n.clone();
            if p.len() == 3 && p[0] != "klib" { let start = format!("{} {} ", p[0], p[1]); for (m, _) in self.lists.range(n.clone()..).take_while(|x| x.0.starts_with(&start)).filter(|x| x.1 == l) { if done.insert(m) { head.push_str(&m[start.len() - 1..]); } } }
            let _ = writeln!(o, "\n[{head}]"); for x in l { let _ = writeln!(o, "{x}"); }
        }
        o
    }
    pub fn list(&self, key: &str) -> &[String] { self.lists.get(key).map_or(&[], Vec::as_slice) }
    /// The modules with the names of the variants that it knows (empty variant for JVM modules).
    pub fn apps(&self) -> BTreeSet<(String, String)> {
        self.lists.keys().filter_map(|k| {
            let p: Vec<&str> = k.split(' ').collect();
            if p[0] != "runtime" || p.get(1).is_none_or(|m| m.contains('@') && !m.ends_with("@jvm")) { return None; }
            match p.len() {
                2 => Some((p[1].into(), String::new())),
                3 => Some((p[1].into(), p[2].into())),
                _ => None,
            }
        }).collect()
    }

    /// Whether it has the libraries of tests, too.
    pub fn tests(&self) -> bool { self.list("made for").iter().any(|l| l.contains("@test ")) }

    /// The names of what a tool consists of on this system, in order. An empty list means that this project does not have it.
    pub fn parts(&self, tool: &str) -> impl Iterator<Item = &String> { let arch = format!("{}-{}", os(), if std::env::consts::ARCH == "aarch64" { "aarch_64" } else { "x86_64" }); self.list(&format!("tool {tool}")).iter().filter(move |n| n.split(':').nth(3).is_none_or(|c| c == os() || c == arch)) }
    pub fn tool(&self, name: &str, store: &Store) -> Result<Vec<PathBuf>, String> { self.parts(name).map(|n| self.files(n, store)).collect::<Result<Vec<_>, _>>().map(|v| v.concat()) }
    pub fn files(&self, library: &str, store: &Store) -> Result<Vec<PathBuf>, String> {
        self.libraries.get(library).ok_or_else(|| format!("{FILE} uses {library} but does not list it"))?.iter().map(|e| store.find(library, e)).collect()
    }

    /// Lock local plugin bytes, too. Their location is project-relative and may change between builds.
    pub fn pin_plugins(&mut self, p: &Project) -> Result<(), String> {
        for m in p.modules.iter().filter(|m| !m.is_synthetic()) {
            for plugin in &m.features.compiler_plugins {
                if let Some(jar) = &plugin.jar {
                    let sum = crate::files::sha256(&p.root.join(&m.dir).join(jar))?;
                    self.lists.insert(local_plugin(m, &plugin.id), vec![sum]);
                }
                if let Some(dep) = &plugin.dep {
                    let name = compiler_plugin(dep);
                    let files: Vec<_> = self.parts(&name).flat_map(|n| self.libraries.get(n).into_iter().flatten()).collect();
                    if files.is_empty() || files.iter().any(|e| !e.file.ends_with(".jar")) {
                        return Err(format!("{}: compiler plugin {dep} must resolve to JARs", m.path));
                    }
                }
            }
        }
        Ok(())
    }

    /// Adds the tools that this project needs.
    pub fn tools(&mut self, p: &Project, repos: &Repos, store: &Store) -> Result<(), String> {
        let mut v: Vec<(&str, String)> = versions(p.android_plugin).iter().filter(|x| x.0 != "{perf}" || p.modules.iter().any(|m| m.features.firebase_performance)).map(|(k, v)| (*k, v.to_string())).collect(); v.push(("{kotlin}", p.kotlin_version.clone())); v.extend(p.ksp_version.iter().map(|k| ("{ksp}", k.clone())));
        if p.modules.iter().any(|m| m.features.compose.is_some()) { v.push(("{compose}", p.kotlin_version.clone())); } if p.modules.iter().any(|m| m.features.kotlin_serialization) { v.push(("{serialization}", p.kotlin_version.clone())); }
        if p.modules.iter().any(|m| m.features.parcelize) { v.push(("{parcelize}", p.kotlin_version.clone())); }
        let metro: BTreeSet<&str> = p.modules.iter().filter_map(|m| Some(m.features.metro.as_ref()?.version.as_str())).collect(); if metro.len() > 1 { return Err(format!("the modules use different versions of Metro ({}), and all modules share one compiler", metro.into_iter().collect::<Vec<_>>().join(", "))); } v.extend(metro.iter().map(|x| ("{metro}", x.to_string())));
        let hilt = ["hilt-android", "hilt-core"].iter().find_map(|n| { let s = format!("com.google.dagger:{n}:"); self.libraries.keys().filter_map(|k| k.strip_prefix(&s)).max_by(|a, b| tandoor_resolve::version::compare(a, b)) }); v.extend(hilt.map(|h| ("{hilt}", h.to_string())));
        let has_android = p.modules.iter().any(|m| m.android.is_some());
        for (a, t) in self.apps() { if let Some(x) = p.module(&a).filter(|m| m.kind == tandoor_xdl::project::ModuleKind::AndroidApplication).and_then(|m| agent(m, &m.variants().into_iter().find(|x| x.name == t)?.build_type)) { v.retain(|x| x.0 != "{jacoco}"); v.push(("{jacoco}", x)); } }
        let users = self.apps().iter().any(|(a, t)| p.module(a).is_some_and(|m| m.kind == tandoor_xdl::project::ModuleKind::AndroidApplication && for_users(m, t))); if users { v.push(("{release}", p.android_plugin.version().into())); }
        let mut want: Vec<(String, Vec<String>)> = vec![];
        if p.modules.iter().any(|m| m.dependencies.iter().any(|d| d.bucket == tandoor_xdl::project::Bucket::Kapt)) {
            want.push(("kapt".into(), vec![format!("org.jetbrains.kotlin:kotlin-annotation-processing-embeddable:{}", p.kotlin_version)]));
        }
        let cm_artifact = compose_mapping_artifact(&p.kotlin_version);
        if users && compose_mapping(p) {
            want.push(("compose-mapping".into(), compose_mapping_parts(&p.kotlin_version)));
        }
        if data_binding(p) { want.push(("databinding".into(), data_binding_parts(p.android_plugin))); }
        for (tool, parts) in TOOLS {
            if !has_android && matches!(*tool, "d8" | "manifest") { continue; }
            if *tool == "d8" {
                let version = p.android_builder.as_deref().unwrap_or(p.android_plugin.version());
                if let Some(r8) = standalone_r8(p) {
                    // This AGP no longer bundles D8/L8 in builder. Use the
                    // standalone R8 version selected by its Gradle plugin.
                    want.push((tool.to_string(), vec![format!("com.android.tools.build:builder:{version}"),
                        r8.into()]));
                    continue;
                }
                if p.android_builder.is_some() {
                    want.push((tool.to_string(), vec![format!("com.android.tools.build:builder:{version}")]));
                    continue;
                }
            }
            let all: Vec<(String, bool)> = parts.iter().map(|w| { let (w, may) = w.strip_suffix('?').map_or((*w, false), |w| (w, true)); (v.iter().fold(w.to_string(), |n, (k, v)| n.replace(k, v)), may) }).collect();
            if all.iter().any(|(n, may)| n.contains('{') && !may) || *tool == "transform" && !v.iter().any(|x| x.0 == "{hilt}" || x.0 == "{perf}") { continue; } want.push((tool.to_string(), all.into_iter().map(|x| x.0).filter(|n| !n.contains('{')).collect()));
        }
        if let Some(x) = p.modules.iter().find_map(|m| m.features.protobuf.as_ref()) { let l = &x.protoc; let ver = l.version.as_ref().ok_or_else(|| format!("protoc ({}:{}) needs a version", l.group, l.name))?; want.push(("protoc".into(), PROTOC.iter().map(|o| format!("{}:{}:{ver}:{o}@exe", l.group, l.name)).collect())); }
        let sql = p.modules.iter().any(|m| m.features.sql_delight.is_some());
        if sql {
            want.push(("sqldelight".into(), tandoor_xdl::sqldelight::tools().map(|(name, _)| name.to_string()).collect()));
        }
        let paparazzi = p.modules.iter().any(|m| m.features.paparazzi);
        if paparazzi {
            use tandoor_xdl::paparazzi::{PLUGIN_JAR, RUNTIME};
            let mut parts = vec![PLUGIN_JAR.0.to_string()];
            parts.extend(TOOLS.iter().find(|t| t.0 == "transform").unwrap().1.iter().filter(|n| !n.ends_with('?')).map(|n| v.iter().fold(n.to_string(), |n, (k, v)| n.replace(k, v))));
            want.push(("paparazzi".into(), parts));
            if self.libraries.get(RUNTIME.0).is_some_and(|l| l.len() != 1 || l[0].sum != RUNTIME.1) { return Err(format!("Paparazzi requires the pinned JAR for {}", RUNTIME.0)); }
        }
        let new: BTreeSet<&String> = want.iter().flat_map(|w| &w.1).filter(|n| !self.libraries.contains_key(n.split('@').next().unwrap())).collect(); let got = Mutex::new(vec![]);
        tandoor_resolve::net::spread(new.into_iter().collect(), 24, |n, _| {
            let (name, ext) = n.split_once('@').unwrap_or((n, "jar")); let q: Vec<&str> = name.split(':').collect(); let file = q.get(3).map_or(format!("{}-{}.{ext}", q[1], q[2]), |c| format!("{}-{}-{c}.{ext}", q[1], q[2])); let id: Id = (q[0].into(), q[1].into());
            let f = File { name: file.as_str().into(), url: file.as_str().into(), kind: ext.into(), sha256: None, or_jar: false, may_miss: ext == "exe" || name == cm_artifact };
            got.lock().unwrap().push(repos.fetch(&id, q[2], ANYWHERE, &f, &store.dir.join("files")).map(|k| k.map(|k| (name.to_string(), Entry { file: k.name, sum: k.sum, from: k.repo.map_or(String::new(), |r| repos.list[r].name.clone()), at: k.at }))));
        });
        let mut fetched = BTreeMap::new();
        for g in got.into_inner().unwrap() { if let Some((n, e)) = g? { fetched.insert(n, e); } }
        // Omit the optional Compose mapping tool when a Kotlin compiler version does not ship it,
        // without leaving unused ASM entries behind in tandoor.lock.
        if !self.libraries.contains_key(&cm_artifact) && !fetched.contains_key(&cm_artifact) {
            want.retain(|(t, _)| t != "compose-mapping");
        }
        let needed: BTreeSet<&str> = want.iter().flat_map(|(_, l)| l.iter().map(|n| n.split('@').next().unwrap())).collect();
        for (n, e) in fetched { if needed.contains(n.as_str()) { self.libraries.insert(n, vec![e]); } }
        if sql {
            for (name, sum) in tandoor_xdl::sqldelight::tools() {
                if !self.libraries.get(name).is_some_and(|files| files.len() == 1 && files[0].sum == sum) {
                    return Err(format!("SQLDelight requires the pinned JAR for {name}"));
                }
            }
        }
        if paparazzi {
            use tandoor_xdl::paparazzi::{LAYOUTLIB_NATIVE, LAYOUTLIB_RESOURCES, LAYOUTLIB_RUNTIME, PLUGIN_JAR};
            if !self.libraries.get(PLUGIN_JAR.0).is_some_and(|l| l.len() == 1 && l[0].sum == PLUGIN_JAR.1) { return Err(format!("Paparazzi requires the pinned JAR for {}", PLUGIN_JAR.0)); }
            // Not a tool: only a test that renders gets these, and only the part for its system. The lock pins all of them.
            let google = repos.list.iter().find(|r| r.url == tandoor_resolve::repos::GOOGLE).map_or(String::new(), |r| r.name.clone());
            let native = LAYOUTLIB_NATIVE.iter().map(|(c, sum)| (format!("{LAYOUTLIB_RUNTIME}:{c}"), format!("-{c}"), *sum));
            let list: Vec<String> = native.chain([(LAYOUTLIB_RESOURCES.0.to_string(), String::new(), LAYOUTLIB_RESOURCES.1)]).map(|(name, classifier, sum)| {
                let mut w = name.split(':').skip(1);
                let file = format!("{}-{}{classifier}.jar", w.next().unwrap(), w.next().unwrap());
                self.libraries.insert(name.clone(), vec![Entry { file, sum: sum.into(), from: google.clone(), at: None }]);
                name
            }).collect();
            self.lists.insert("layoutlib".into(), list);
        }
        for (t, l) in want { let l: Vec<String> = l.into_iter().map(|n| n.split('@').next().unwrap().to_string()).filter(|n| self.libraries.contains_key(n)).collect(); if l.is_empty() { return Err(format!("no repository has {t}")); } self.lists.insert(format!("tool {t}"), l); }
        if has_android {
            let (version, binaries) = aapt2(p.android_plugin);
            let mut l = vec![]; for (o, sum) in binaries { let n = format!("com.android.tools.build:aapt2:{}:{o}", version); self.libraries.insert(n.clone(), vec![Entry { file: format!("aapt2-{}-{o}.jar", version), sum: sum.into(), from: repos.list.iter().find(|r| r.url == tandoor_resolve::repos::GOOGLE).map_or(String::new(), |r| r.name.clone()), at: None }]); l.push(n); } self.lists.insert("tool aapt2".into(), l);
        }
        Ok(())
    }
    /// Remembers for what it was made.
    pub fn note(&mut self, p: &Project) { self.lists.insert("made for".into(), std::iter::once(whole(p)).chain(p.modules.iter().map(|m| format!("{} {}", m.path, declared(m)))).collect()); }
    /// Why the class paths may be wrong: the build files say something else than when it was made. None: they are right.
    pub fn stale(&self, p: &Project) -> Option<String> {
        let l = self.list("made for"); if l.is_empty() { return Some("it does not say what it was made for".into()); } if l[0] != whole(p) { return Some("the versions of the tools, the repositories or the rules for libraries changed".into()); }
        for m in p.modules.iter().filter(|m| !m.is_synthetic()) {
            for plugin in &m.features.compiler_plugins {
                if let Some(jar) = &plugin.jar {
                    let sum = match crate::files::sha256(&p.root.join(&m.dir).join(jar)) {
                        Ok(sum) => sum,
                        Err(e) => return Some(e),
                    };
                    if self.list(&local_plugin(m, &plugin.id)) != [sum] {
                        return Some(format!("{}: compiler plugin {jar} changed", m.path));
                    }
                }
            }
        }
        // A build does not mind what there is for tests. For them, all modules with tests must be there.
        let tests = p.modules.iter().any(|m| m.tests.is_some()); if tests && !self.tests() { return Some("it has no libraries for tests yet".into()); }
        let present: HashSet<&str> = p.modules.iter().map(|m| m.path.as_str()).collect();
        let (old, new): (BTreeSet<String>, BTreeSet<String>) = (l[1..].iter().filter(|l| {
            let path = l.split(' ').next().unwrap_or("");
            tests || (!path.ends_with("@test") && (!path.ends_with("@testFixtures") || present.contains(path)))
        }).cloned().collect(), p.modules.iter().map(|m| format!("{} {}", m.path, declared(m))).collect()); let bad: BTreeSet<&str> = old.symmetric_difference(&new).map(|x| x.split(' ').next().unwrap()).collect();
        (!bad.is_empty()).then(|| { let l: Vec<&str> = bad.iter().take(5).copied().collect(); format!("the dependencies of {}{} changed", l.join(", "), if bad.len() > 5 { format!(" and {} more", bad.len() - 5) } else { String::new() }) })
    }

    #[cfg(test)]
    pub fn against(&self, m: &Value) -> (Vec<String>, Vec<String>) {
        self.against_project(m, &Project::default())
    }

    /// Where the class paths differ from what Gradle ended up with, as `import/model.init.gradle` writes it.
    ///
    /// The second list says less: these class paths of the compilers only have another order. It counts for nothing unless two libraries have the same class.
    pub fn against_project(&self, m: &Value, project: &Project) -> (Vec<String>, Vec<String>) {
        let (mut out, mut order) = (vec![], vec![]);
        for x in crate::jvm::applications(m) {
            if let Err(e) = crate::jvm::compare(self, x) { out.push(e); }
        }
        // Gradle names a project once, even when several target compilations
        // have independent class paths. Compare each with its own lock section.
        let mut paths = Vec::new();
        let mut aliases = BTreeMap::new();
        for x in m["modules"].as_array().into_iter().flatten() {
            let path = x["path"].as_str().unwrap_or("");
            let v = x["variant"].as_str().unwrap_or("");
            if let Some(targets) = x["kmp"]["targets"].as_object() {
                let variantless_android = x["plugins"].as_array().is_some_and(|p| {
                    p.iter().any(|s| s.as_str().is_some_and(|s| s.ends_with(".KotlinMultiplatformAndroidPlugin")))
                        && !p.iter().any(|s| s.as_str().is_some_and(|s| s.ends_with(".LibraryPlugin")))
                });
                for (target, cfg) in targets {
                    let native = !matches!(target.as_str(), "android" | "jvm");
                    let name = if target == "jvm" && targets.contains_key("android") { format!("{path}@jvm") } else { path.into() };
                    let mut variant = if native { target.as_str() } else if target == "android" { v } else { "" }.to_owned();
                    // AGP's variantless Android target carries the application's
                    // requested name. Use the same fallback as the solver, never
                    // a guessed lock section (even when only one is present).
                    if variantless_android && target == "android" && m["variant"] == v {
                        if let Some(module) = project.module(path) {
                            let selected: BTreeSet<_> = crate::solve::apps(project).into_iter().filter_map(|app| {
                                let requested = project.module(app)?.variants().into_iter().find(|a| a.name == v)?;
                                Some(crate::compile::variant_of(project, app, &requested, module).name)
                            }).collect();
                            if selected.len() > 1 {
                                out.push(format!("{path}: ambiguous Android KMP variant for {v}"));
                            } else if let Some(name) = selected.into_iter().next() {
                                variant = name;
                            }
                        }
                    }
                    if !cfg["compile"].is_array() || !native && !cfg["runtime"].is_array() {
                        out.push(format!("{path}: missing Gradle class path for {target}"));
                    }
                    paths.push((cfg, name.clone(), variant, native, variantless_android && target == "android"));
                    aliases.insert(format!("{path}@{target}"), path);
                }
            } else { paths.push((x, path.to_string(), v.to_owned(), false, false)); }
        }
        for (x, name, v, native, variantless_android) in paths {
            let v = v.as_str();
            let path = name.as_str();
            // Older Gradle snapshots could select a disabled flavor and
            // serialize null instead of a classpath. Empty arrays are valid.
            if x["kind"] == "androidApplication" && (!x["compile"].is_array() || !x["runtime"].is_array()) {
                out.push(format!("{path}: Gradle did not supply both compile and runtime class paths for {v}. Check that the variant is enabled"));
            }
            for (theirs, ours) in [("compile", "compile"), ("runtime", "runtime"), ("bindingRuntime", "binding"), ("processors", "processors"), ("apt", "apt"), ("kapt", "kapt"), ("desugarLib", "desugaring"),
                ("testCompile", "compile"), ("testRuntime", "runtime"), ("testProcessors", "processors"), ("testApt", "apt"), ("testKapt", "kapt"),
                ("testFixturesCompile", "compile"), ("testFixturesRuntime", "runtime"), ("testFixturesProcessors", "processors"), ("testFixturesApt", "apt"),
                ("deviceCompile", "compile"), ("deviceRuntime", "runtime"), ("deviceApt", "apt")] {
                let Some(a) = x[theirs].as_array() else { continue };
                let ours = if native && ours != "processors" { "klib" } else { ours };
                let device = theirs.starts_with("device");
                let fixtures = theirs.starts_with("testFixtures");
                let unit = theirs.starts_with("test") && !fixtures;
                let test = if device { format!("{path}@androidTest") } else if fixtures { format!("{path}@testFixtures") } else { format!("{path}@test") };
                let path = if device || fixtures || unit { &test } else { path };
                let lock_v = if variantless_android && ours == "runtime" && !self.lists.contains_key(&key(ours, path, v)) && self.lists.contains_key(&key(ours, path, "debug")) {
                    "debug"
                } else { v };
                if (native || x.get("path").is_none()) && !self.lists.contains_key(&key(ours, path, lock_v)) {
                    out.push(format!("{path}: missing {ours} {lock_v} class path in tandoor.lock"));
                }
                let none = vec![];
                let Some(mine) = self.lists.get(&key(ours, path, lock_v)).or((device || fixtures || unit || matches!(ours, "apt" | "kapt") || x["includedRoot"].is_string()).then_some(&none)) else { continue };
                // Gradle resolves the test runtime with its target. Compare only
                // what would remain after removing the target's exact components.
                let standalone_target = (theirs == "runtime" && x["kind"] == "androidTest" && x["android"]["selfInstrumenting"] != true).then(|| {
                    x["android"]["targetProjectPath"].as_str()
                        .or_else(|| x["declared"]["testedApks"].as_array().and_then(|l| l.first()).and_then(|e| e["module"].as_str()))
                        .and_then(|target| m["modules"].as_array()?.iter().find(|mod_| mod_["path"].as_str() == Some(target)))
                }).flatten();
                let supplied: HashSet<&str> = x["runtime"].as_array().filter(|_| theirs == "deviceRuntime")
                    .or_else(|| standalone_target.and_then(|t| t["runtime"].as_array()))
                    .into_iter().flatten().filter_map(|e| e["module"].as_str().or(e["lib"].as_str())).collect();
                let mut names: Vec<(u64, usize, String)> = vec![]; let mut seen = HashSet::new();
                let compare_local = ours == "kapt" || x["jvmApplication"] == true && theirs == "runtime";
                for (i, e) in a.iter().enumerate() {
                    if compare_local && e["local"] == true {
                        for f in e["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                            let root = std::path::Path::new(m["root"].as_str().unwrap_or(""));
                            let name = std::path::Path::new(f).strip_prefix(root)
                                .map_or_else(|_| f.to_string(), |p| format!("./{}", p.display()));
                            names.push((e["rank"].as_u64().unwrap_or(u64::MAX), i, name));
                        }
                        continue;
                    }
                    let name = e["module"].as_str().or(e["lib"].as_str()).unwrap_or("").to_string(); let tf = e["testFixtures"] == true;
                    if supplied.contains(name.as_str()) || !seen.insert((name.clone(), tf)) || e["module"].is_null() && e["files"].as_array().is_none_or(|f| f.is_empty()) { continue; } names.push((e["rank"].as_u64().unwrap_or(u64::MAX), i, name.clone()));
                    let file = |f: &str| f.rsplit('/').next().unwrap_or("").to_string(); let want: BTreeSet<String> = e["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(file).collect();
                    let matching = mine.iter().filter(|n| n.split('#').next() == Some(&name)).collect::<Vec<_>>();
                    if !matching.is_empty() && e["module"].is_null() {
                        let exact = matching.iter().any(|n| {
                            let entries = self.libraries.get(*n).map(Vec::as_slice).unwrap_or_default();
                            if name.ends_with("-SNAPSHOT") {
                                let Some(sums) = e["snapshotSums"].as_array() else { return false };
                                return sums.len() == entries.len() && entries.iter().all(|entry| {
                                    e["files"].as_array().into_iter().flatten().zip(sums).any(|(path, sum)| {
                                        let Some(f) = path.as_str().map(file) else { return false };
                                        (entry.file == f || entry.at.as_ref() == Some(&f)) && sum == &entry.sum
                                    })
                                });
                            }
                            entries.iter().map(|f| f.file.clone()).collect::<BTreeSet<_>>() == want
                        });
                        if !exact && name.ends_with("-SNAPSHOT") {
                            out.push(format!("{path}: the snapshot files or SHA-256 checksums for {name} differ from Gradle's"));
                            continue;
                        }
                        if !exact { let got: BTreeSet<String> = self.libraries.get(matching[0]).into_iter().flatten().map(|f| f.file.clone()).collect(); out.push(format!("{path}: Gradle takes {} from {name}, and Tandoor {}", say(&want), say(&got))); }
                    }
                }
                for e in a.iter().filter(|e| e["unresolved"].is_string()) { let s = format!("Gradle itself does not find {} ({})", e["unresolved"].as_str().unwrap(), e["why"].as_str().unwrap_or("no reason given")); if !out.contains(&s) { out.push(s); } }
                names.sort(); let me = if fixtures || ours == "kapt" { "-" } else { path.strip_suffix("@test").or_else(|| path.strip_suffix("@androidTest")).unwrap_or("-") }; // Gradle adds a module to the class path of its tests in different ways.
                let gradle: Vec<&str> = names.iter().map(|n| n.2.as_str()).filter(|n| *n != me).collect(); let tandoor: Vec<&str> = mine.iter().filter(|n| *n != me).filter(|n| compare_local || !n.starts_with("./")).map(|n| aliases.get(n).copied().unwrap_or_else(|| n.split('#').next().unwrap())).collect(); if gradle == tandoor { continue; }
                let (g, k): (BTreeSet<&str>, BTreeSet<&str>) = (gradle.iter().copied().collect(), tandoor.iter().copied().collect()); let (less, more): (Vec<&str>, Vec<&str>) = (g.difference(&k).copied().collect(), k.difference(&g).copied().collect()); let short = |l: &[&str]| l.iter().take(8).copied().collect::<Vec<_>>().join(", ") + if l.len() > 8 { " ..." } else { "" };
                let to = if less.is_empty() && more.is_empty() && ours != "kapt" && (ours != "runtime" || unit || fixtures) { &mut order } else { &mut out }; to.push(if less.is_empty() && more.is_empty() { let i = (0..gradle.len()).find(|&i| Some(&gradle[i]) != tandoor.get(i)).unwrap_or(0); format!("{path}: the {ours} class path has another order than Gradle's, from place {} on: {} instead of {}", i + 1, tandoor.get(i).unwrap_or(&"(end)"), gradle.get(i).unwrap_or(&"(end)")) } else { format!("{path}: the {ours} class path differs: only Gradle has {}; only Tandoor has {}", if less.is_empty() { "nothing".into() } else { short(&less) }, if more.is_empty() { "nothing".into() } else { short(&more) }) });
            }
        }
        (out, order)
    }
}
fn say(l: &BTreeSet<String>) -> String { if l.is_empty() { "nothing".into() } else { l.iter().cloned().collect::<Vec<_>>().join(", ") } }
/// The version of JaCoCo that measures a build type of an application, if one does.
pub fn agent(m: &Module, build_type: &str) -> Option<String> { m.features.coverage.as_ref().filter(|c| c.measured_in.is_empty() && build_type == "debug" || c.measured_in.iter().any(|b| b == build_type)).map(|c| c.jacoco.clone().unwrap_or(JACOCO.into())) }
/// Whether a variant is for users: not for debugging, or perhaps shrunk.
pub fn for_users(m: &Module, variant: &str) -> bool { m.variants().into_iter().find(|v| v.name == variant).and_then(|v| m.android.as_ref()?.build_types.iter().find(|b| b.name == v.build_type)).is_some_and(|b| !b.debuggable || b.minify.is_some()) }
fn short(l: &[String]) -> String { blake3::hash(l.join("\n").as_bytes()).to_hex()[..16].to_string() }
fn standalone_r8(p: &Project) -> Option<&'static str> {
    (p.android_builder.as_deref().unwrap_or(p.android_plugin.version()) == "9.6.0-alpha08")
        .then_some("com.android.tools:r8:9.6.0-alpha16")
}
/// What counts for all modules. A new Tandoor with other tools counts too.
fn whole(p: &Project) -> String {
    let versions = versions(p.android_plugin);
    let aapt2 = aapt2(p.android_plugin);
    let has_android = p.modules.iter().any(|m| m.android.is_some());
    let r: Vec<_> = p.repositories.iter().map(|r| (&r.at, &r.only, &r.except, r.exclusive)).collect(); let mut inputs = vec![format!("{:?} {:?} {r:?} {:?} {:?} {:?} {versions:?} {aapt2:?} {TOOLS:?}", p.kotlin_version, p.ksp_version, PROTOC, p.force, p.replace)]; inputs.extend(p.android_builder.iter().cloned());
    if !has_android { inputs.push("jvm-only".into()); }
    else if let Some(r8) = standalone_r8(p) { inputs.push(r8.into()); }
    inputs.extend(p.repositories.iter().enumerate().filter_map(|(i, r)| r.module_directory.as_ref().map(|d| format!("moduleDirectory {i} {d}"))));
    if !p.metadata_rules.is_empty() { inputs.push(format!("metadataRules {:?}", p.metadata_rules)); }
    if compose_mapping(p) { inputs.push(format!("compose-mapping {:?}", compose_mapping_parts(&p.kotlin_version))); }
    if data_binding(p) { inputs.push(format!("databinding {:?}", data_binding_parts(p.android_plugin))); }
    short(&inputs) }
/// A short hash of what a module declares that can change a class path.
fn declared(m: &Module) -> String {
    let mut l: Vec<String> = m.dependencies.iter().map(|d| format!("{:?} {} {:?} {} {:?} {}", d.scope, d.configuration(), d.on, d.test_fixtures, d.exclude, d.transitive)).collect();
    if let Some(k) = &m.kotlin.kmp {
        l.push(format!("kmp {}", k.target));
        if k.target_name != k.target { l.push(format!("kmp-name {}", k.target_name)); }
        if k.host_test { l.push("kmp-host-test".into()); }
        if k.device_test { l.push("kmp-device-test".into()); }
        if !k.framework_exports.is_empty() { l.push(format!("kmp-exports {:?}", k.framework_exports)); }
        if !k.test_modules.is_empty() { l.push(format!("kmp-test-modules {:?}", k.test_modules)); }
    }
    if m.dir != m.owner().unwrap_or(&m.path).trim_start_matches(':').replace(':', "/") { l.push(format!("directory {}", m.dir)); }
    if let Some(f) = &m.testing.fixtures { l.push(format!("fixtures {} {}", f.enabled, f.android_resources)); }
    if !m.replace.is_empty() { l.push(format!("replace {:?}", m.replace)); }
    if m.tests.is_some() && m.testing.kotlin_test_without_framework { l.push("kotlin-test without framework".into()); }
    if m.testing.separate_kapt { l.push("separate kapt".into()); }
    if m.features.strict_deps { l.push("strictDeps".into()); }
    if m.tests.is_some() && !m.testing.jvm_environments.is_empty() { l.push(format!("environments {:?}", m.testing.jvm_environments)); }
    l.extend(m.dependencies.iter().enumerate().filter_map(|(i, d)| d.artifact.as_ref().map(|a| format!("artifact {i} {a:?}"))));
    if let Some(a) = &m.android {
        if !a.dynamic_features.is_empty() { l.push(format!("features {:?}", a.dynamic_features)); }
        if m.is_feature() { l.push("feature".into()); }
        if let Some(name) = &a.licensee_asset { l.push(format!("licensee {name}")); }
        if let Some(name) = &a.about_libraries_resource { l.push(format!("aboutlibraries {name}")); }
        l.push(format!("{:?} {:?} {:?} {:?} {}", a.desugaring, a.missing_dimensions, a.flavors.iter().map(|f| (&f.name, &f.dimension)).collect::<Vec<_>>(), a.tested_app, a.self_instrumenting));
        for b in &a.build_types { l.push(format!("{} {:?} {:?} {}", b.name, b.fallbacks, agent(m, &b.name), !b.debuggable || b.minify.is_some())); }
    } else { l.push(m.java.to_string()); }
    if m.testing.orchestrator { l.push("androidx test orchestrator all variants".into()); }
    let locked_helpers: Vec<_> = m.testing.helpers.iter().filter(|h| !matches!(h, tandoor_xdl::project::On::File(_))).collect();
    if !locked_helpers.is_empty() { l.push(format!("helpers {locked_helpers:?}")); }
    if !m.lint.checks.is_empty() || m.lint.publish.is_some() { l.push(format!("lint {:?} {:?}", m.lint.checks, m.lint.publish)); }
    if m.features.sql_delight.is_some() { l.push("sqldelight 2.4.1".into()); }
    if m.features.paparazzi { l.push(format!("paparazzi {}", tandoor_xdl::paparazzi::VERSION)); }
    if let Some(k) = &m.features.ktlint { l.push(ktlint(k)); }
    if let Some(d) = &m.features.detekt { l.push(detekt(d)); l.extend(detekt_plugins(d)); l.extend(detekt_classpath(d)); }
    let f = &m.features; l.push(format!("{} {:?} {} {} {} {} {:?}", f.parcelize, f.metro.as_ref().map(|x| &x.version), f.oss_licenses, f.compose.is_some(), f.kotlin_serialization, f.firebase_performance, f.protobuf.as_ref().map(|x| &x.protoc)));
    for plugin in &f.compiler_plugins {
        l.push(format!("compiler plugin {} {:?} {:?}", plugin.id, plugin.dep, plugin.jar));
    }
    if f.data_binding.is_some() { l.push("dataBinding".into()); }
    short(&l)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_app_graphs_are_not_empty_graphs() {
        let l = Lock::default();
        let mut model = serde_json::json!({"modules":[{
            "kind":"androidApplication", "path":":app", "variant":"disabledDebug", "compile":[], "runtime":[]
        }]});
        assert!(l.against(&model).0.is_empty());
        for graph in ["compile", "runtime"] {
            model["modules"][0][graph] = Value::Null;
            assert!(l.against(&model).0[0].contains("disabledDebug"));
            model["modules"][0][graph] = serde_json::json!([]);
        }
    }

    #[test]
    fn compares_device_graphs_after_removing_only_target_runtime_components() {
        let mut l = Lock::default();
        let test = ":app@androidTest";
        l.lists.insert(key("compile", test, "debug"), vec![":app".into(), ":common".into(), ":runner".into()]);
        l.lists.insert(key("runtime", test, "debug"), vec![":runner".into()]);
        let mut model = serde_json::json!({"modules":[{
            "path":":app", "variant":"debug",
            "runtime":[{"module":":common"}],
            "deviceCompile":[{"module":":common"},{"module":":runner"}],
            "deviceRuntime":[{"module":":common"},{"module":":runner"}]
        }]});
        assert_eq!(l.against(&model), (vec![], vec![]));
        model["modules"][0]["deviceCompile"][0]["module"] = ":other".into();
        model["modules"][0]["deviceRuntime"][0]["module"] = ":extra".into();
        let (gaps, _) = l.against(&model);
        assert_eq!(gaps.len(), 2);
        assert!(gaps[0].contains(":app@androidTest") && gaps[0].contains(":other"));
        assert!(gaps[1].contains(":extra"));
    }

    #[test]
    fn compares_standalone_android_test_runtime_against_target_app() {
        let mut l = Lock::default();
        l.lists.insert(key("runtime", ":app", "debug"), vec![":common".into()]);
        l.lists.insert(key("runtime", ":bench", "debug"), vec![":runner".into()]);
        let mut model = serde_json::json!({"modules":[
            {"path":":app", "kind":"androidApplication", "variant":"debug", "compile":[], "runtime":[{"module":":common"}]},
            {"path":":bench", "kind":"androidTest", "variant":"debug",
             "android":{"targetProjectPath":":app", "selfInstrumenting":false},
             "runtime":[{"module":":common"},{"module":":runner"}]}
        ]});
        assert_eq!(l.against(&model), (vec![], vec![]));
        model["modules"][1]["android"]["selfInstrumenting"] = serde_json::json!(true);
        assert_eq!(l.against(&model).0.len(), 1);
    }

    #[test]
    fn snapshots_require_a_pin_and_match_gradles_bytes() {
        let sum = "ab".repeat(32);
        let logical = "lib-1-SNAPSHOT.jar";
        let concrete = "lib-1-20261201.010203-4.jar";
        let row = format!("library g:lib:1-SNAPSHOT {logical} {sum} local");
        for bad in [row.clone(), format!("{row} {logical}"), format!("{row} ../{concrete}"),
                    format!("{row} {concrete}").replace(&sum, "bad")] {
            assert!(Lock::parse(&bad).is_err());
        }
        let text = format!("{row} {concrete}\n[compile :app debug]\ng:lib:1-SNAPSHOT");
        let l = Lock::parse(&text).unwrap();
        let mut model = serde_json::json!({"modules":[{"path":":app","variant":"debug",
            "compile":[{"lib":"g:lib:1-SNAPSHOT","files":[logical],"snapshotSums":[sum]}]}]});
        assert_eq!(l.against(&model), (vec![], vec![]));
        model["modules"][0]["compile"][0]["files"][0] = concrete.into();
        assert_eq!(l.against(&model), (vec![], vec![]));
        model["modules"][0]["compile"][0]["snapshotSums"][0] = "different".into();
        assert!(l.against(&model).0[0].contains("SHA-256"));
    }

    #[test]
    fn reuse_requires_identical_text_and_an_unmodified_owner() {
        let mut last = LastLock::default();
        let text = "[compile :app debug]\n:core\n";
        let original = last.parse(text.into()).unwrap();
        let mut second = last.parse(text.into()).unwrap();
        assert!(Arc::ptr_eq(&original.0, &second.0));
        second.lists.clear();
        assert_eq!(last.parse(text.into()).unwrap(), original);
        drop(original);
        assert!(last.parsed.upgrade().is_none());
        let mut only = last.parse(text.into()).unwrap();
        only.lists.clear();
        assert!(last.parsed.upgrade().is_none());
        let fresh = last.parse(text.into()).unwrap();
        assert_eq!(fresh.list("compile :app debug"), [":core"]);
        assert!(last.parse("bad lock".into()).is_err());
        let changed = last.parse(text.replace(":core", ":next")).unwrap();
        assert_eq!(changed.list("compile :app debug"), [":next"]);
        assert_ne!(fresh, changed);
        assert_eq!(last.parse(text.into()).unwrap(), fresh);
    }

    #[test] fn reads_what_it_writes() {
        let mut l = Lock::default(); let e = |f: &str, from: &str, at: Option<&str>| Entry { file: f.into(), sum: "00".into(), from: from.into(), at: at.map(Into::into) }; l.libraries.insert("a:b:1".into(), vec![e("b-1.jar", "", None), e("c-1.jar", "google", Some("../c.jar"))]);
        for v in ["demoDebug", "prodDebug"] { l.lists.insert(key("runtime", ":app", v), vec![":core".into(), "a:b:1".into()]); } l.lists.insert(key("runtime", ":app", "other"), vec![]); l.lists.insert(key("compile", ":core", ""), vec!["a:b:1".into()]); l.lists.insert("tool x".into(), vec!["a:b:1".into()]);
        let t = l.text(); assert!(t.contains("[runtime :app demoDebug prodDebug]"), "{t}"); let r = Lock::parse(&t).unwrap(); assert_eq!((r.text(), &r.lists, &r.libraries), (t, &l.lists, &l.libraries)); assert_eq!(r.apps().len(), 3); assert!(Lock::parse("nonsense here").unwrap_err().starts_with("tandoor.lock:1: "));
    }
    #[test]
    fn comparison_preserves_file_provenance_and_classpath_order() {
        let text = "library a:b:1 b.jar 0123 central relative.jar\n\n[compile :lib debug release]\n:first\n:second\n";
        let lock = Lock::parse(text).unwrap();
        let split = text.replace("debug release]", "debug]\n:first\n:second\n[compile :lib release]");
        assert_eq!(lock, Lock::parse(&split).unwrap());
        for (old, new) in [("0123", "0124"), ("central", "mirror"), ("relative.jar", "other.jar"),
                           (":first\n:second", ":second\n:first"), ("debug release", "debug")] {
            assert_ne!(lock, Lock::parse(&text.replace(old, new)).unwrap());
        }
    }

    #[test] fn tools_for_this_system() { let mut l = Lock::default(); l.lists.insert("tool aapt2".into(), ["linux", "osx"].map(|o| format!("a:b:1:{o}")).into()); l.lists.insert("tool y".into(), vec!["a:c:1".into()]); assert_eq!(l.parts("aapt2").count(), 1); assert_eq!(l.parts("y").count(), 1); }

    #[test]
    fn the_library_of_data_binding_is_a_tool_only_where_it_is_used() {
        let d = std::env::temp_dir().join(format!("tandoor-lock-binding-{}", crate::files::unique()));
        let load = |feature: &str| {
            crate::files::write(&d.join("tandoor.xdl"), b"project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n").unwrap();
            crate::files::write(&d.join("lib/tandoor.xdl"), format!("androidLibrary {{\n  namespace \"a.lib\"\n  compileSdk 36\n  minSdk 24\n  {feature}\n}}\n").as_bytes()).unwrap();
            tandoor_xdl::load(&d, &[]).unwrap()
        };
        let (none, view, data) = (load(""), load("viewBinding {}"), load("dataBinding {}")); crate::files::remove(&d).unwrap();
        assert!(!data_binding(&none) && !data_binding(&view) && data_binding(&data));
        // A project without it keeps its lock.
        assert_eq!(whole(&none), whole(&view)); assert_ne!(whole(&none), whole(&data));
        let of = |p: &Project| declared(&p.modules.iter().find(|m| m.path == ":lib").unwrap().clone()); assert_ne!(of(&none), of(&data));
        let parts = data_binding_parts(data.android_plugin);
        assert_eq!(parts[0], format!("androidx.databinding:databinding-compiler-common:{}", data.android_plugin.version()));
        assert!(parts.iter().all(|p| !p.contains('{') && p.split(':').count() == 3), "{parts:?}");
    }

    #[test]
    fn compose_mapping_supports_library_only_compose_and_multiple_kotlin_versions() {
        use tandoor_xdl::{outside::Given, project::{Android, BuildType, Compose, Features, ModuleKind}};
        let module = |path: &str, kind: ModuleKind, compose: bool, minify: bool| Module {
            replace: vec![], path: path.into(), dir: path.trim_start_matches(':').into(),
            file: format!("{}/tandoor.xdl", path.trim_start_matches(':')), kind, tests: None, fixtures_of: None, preset: None,
            java: 17, kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: vec![],
            sources: vec![], testing: Default::default(), lint: Default::default(),
            android: (kind != ModuleKind::JvmLibrary).then(|| Android {
                build_types: vec![BuildType {
                    name: "release".into(), debuggable: false,
                    minify: minify.then(|| Given::Here(true)), ..Default::default()
                }],
                ..Default::default()
            }),
            features: Features {
                compose: compose.then(|| Compose {
                    stability_files: vec![], metrics: Given::Here(false), reports: Given::Here(false),
                }),
                ..Default::default()
            },
        };
        let mut p = Project {
            kotlin_version: "2.3.0".into(),
            modules: vec![
                module(":app", ModuleKind::AndroidApplication, false, true),
                module(":ui", ModuleKind::AndroidLibrary, true, false),
            ],
            ..Default::default()
        };
        assert!(compose_mapping(&p));
        assert_eq!(compose_mapping_parts(&p.kotlin_version)[0], "org.jetbrains.kotlin:compose-group-mapping:2.3.0");
        assert_eq!(compose_mapping_parts(&p.kotlin_version)[1], "org.jetbrains.kotlin:kotlin-stdlib:2.3.0");
        let w230 = whole(&p);
        p.kotlin_version = "2.4.21".into();
        assert!(compose_mapping(&p));
        assert_ne!(w230, whole(&p));
        p.modules[1].features.compose = None;
        assert!(!compose_mapping(&p));
        assert_ne!(whole(&p), {
            p.modules[1].features.compose = Some(Compose {
                stability_files: vec![], metrics: Given::Here(false), reports: Given::Here(false),
            });
            whole(&p)
        });
        p.modules[0].android.as_mut().unwrap().build_types[0].minify = None;
        assert!(!compose_mapping(&p));
    }

    #[test]
    fn compares_test_fixtures_graphs_and_owner_entries() {
        let mut l = Lock::default();
        l.lists.insert(key("compile", ":lib@testFixtures", "debug"), vec![":lib".into(), "g:api:1".into()]);
        l.lists.insert(key("runtime", ":lib@testFixtures", "debug"), vec![":lib".into(), "g:api:1".into(), "g:impl:1".into()]);
        l.lists.insert(key("compile", ":app@test", "debug"), vec![":app".into(), ":lib@testFixtures".into(), ":lib".into(), "g:api:1".into()]);
        l.libraries.insert("g:api:1".into(), vec![Entry { file: "api-1.jar".into(), sum: "00".into(), from: "".into(), at: None }]);
        l.libraries.insert("g:impl:1".into(), vec![Entry { file: "impl-1.jar".into(), sum: "00".into(), from: "".into(), at: None }]);
        let mut model = serde_json::json!({"modules":[
            {"path":":lib", "variant":"debug",
             "testFixturesCompile":[{"module":":lib"},{"lib":"g:api:1","files":["/c/api-1.jar"]}],
             "testFixturesRuntime":[{"module":":lib"},{"lib":"g:api:1","files":["/c/api-1.jar"]},{"lib":"g:impl:1","files":["/c/impl-1.jar"]}]},
            {"path":":app", "variant":"debug",
             "testCompile":[{"module":":lib@testFixtures"},{"module":":lib"},{"lib":"g:api:1","files":["/c/api-1.jar"]}]}
        ]});
        assert_eq!(l.against(&model), (vec![], vec![]));
        model["modules"][0]["testFixturesCompile"].as_array_mut().unwrap().push(serde_json::json!({"lib":"g:extra:1","files":["/c/extra-1.jar"]}));
        let (gaps, _) = l.against(&model);
        assert_eq!(gaps.len(), 1);
        assert!(gaps[0].contains(":lib@testFixtures") && gaps[0].contains("g:extra:1"), "{gaps:?}");
    }

    #[test]
    fn compares_java_apt_classpaths_for_main_tests_fixtures_and_device() {
        let mut l = Lock::default();
        l.lists.insert(key("apt", ":app", "debug"), vec![":proc".into(), "g:apt-main:1".into()]);
        l.lists.insert(key("apt", ":app@test", "debug"), vec!["g:apt-test:1".into()]);
        l.lists.insert(key("apt", ":app@testFixtures", "debug"), vec!["g:apt-tf:1".into()]);
        l.lists.insert(key("apt", ":app@androidTest", "debug"), vec!["g:apt-dev:1".into()]);
        for (coord, file) in [
            ("g:apt-main:1", "apt-main-1.jar"),
            ("g:apt-test:1", "apt-test-1.jar"),
            ("g:apt-tf:1", "apt-tf-1.jar"),
            ("g:apt-dev:1", "apt-dev-1.jar"),
        ] {
            l.libraries.insert(coord.into(), vec![Entry { file: file.into(), sum: "00".into(), from: "".into(), at: None }]);
        }
        let mut model = serde_json::json!({"modules":[{
            "path": ":app", "variant": "debug",
            "apt": [{"module": ":proc"}, {"lib": "g:apt-main:1", "files": ["/c/apt-main-1.jar"]}],
            "testApt": [{"lib": "g:apt-test:1", "files": ["/c/apt-test-1.jar"]}],
            "testFixturesApt": [{"lib": "g:apt-tf:1", "files": ["/c/apt-tf-1.jar"]}],
            "deviceApt": [{"lib": "g:apt-dev:1", "files": ["/c/apt-dev-1.jar"]}],
        }]});
        assert_eq!(l.against(&model), (vec![], vec![]));

        // Missing main apt in lock is caught even when absent from lock.lists.
        l.lists.remove(&key("apt", ":app", "debug"));
        let (gaps, _) = l.against(&model);
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(gaps[0].contains(":app") && gaps[0].contains("g:apt-main:1"), "{gaps:?}");

        // Empty apt in Gradle matches absent apt in lock.
        model["modules"][0]["apt"] = serde_json::json!([]);
        assert_eq!(l.against(&model), (vec![], vec![]));
    }

    #[test]
    fn synthetic_modules_compare_dir_against_owner_path() {
        use tandoor_xdl::project::{Android, ModuleKind};
        let mut m = Module {
            replace: vec![], path: ":greeting".into(), dir: "greeting".into(),
            file: "greeting/tandoor.xdl".into(), kind: ModuleKind::AndroidLibrary,
            tests: None, fixtures_of: None, preset: None, java: 17,
            kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: vec![],
            sources: vec![], testing: Default::default(), lint: Default::default(),
            android: Some(Android { namespace: "tandoor.example.greeting".into(), ..Default::default() }),
            features: Default::default(),
        };
        let unit = m.unit_tests();
        let fixtures = m.test_fixtures();
        // At its default directory, a synthetic module inherits its owner's default
        // path-derived directory and does not hash a spurious custom directory.
        assert_eq!(declared(&unit), declared(&m));
        assert_eq!(declared(&fixtures), declared(&m));

        // When the owner lives in a non-default directory, moving it invalidates
        // the module and its synthetic test/fixture counterparts.
        m.dir = "included/greeting".into();
        let moved_unit = m.unit_tests();
        let moved_fixtures = m.test_fixtures();
        assert_ne!(declared(&moved_unit), declared(&unit));
        assert_ne!(declared(&moved_fixtures), declared(&fixtures));
        assert_eq!(declared(&moved_unit), declared(&m));
        assert_eq!(declared(&moved_fixtures), declared(&m));
    }
}

#[test]
fn kapt_paths_are_checked_in_order_for_both_compilations() {
    let mut lock = Lock::default();
    lock.lists.insert(key("kapt", ":app", "demoDebug"), vec![":main".into()]);
    lock.lists.insert(key("kapt", ":app@test", "demoDebug"), vec![":main".into(), ":extra".into()]);
    let mut model = serde_json::json!({"modules":[{
        "path":":app", "variant":"demoDebug", "kapt":[{"module":":main"}],
        "testKapt":[{"module":":main"},{"module":":extra"}]
    }]});
    assert_eq!(lock.against(&model), (vec![], vec![]));
    model["modules"][0]["testKapt"].as_array_mut().unwrap().reverse();
    lock.lists.remove("kapt :app demoDebug");
    let (errors, warnings) = lock.against(&model);
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().any(|e| e.contains(":app@test") && e.contains("order")));
    assert!(warnings.is_empty());
}

#[test]
fn variantless_kmp_compares_the_selected_variant_and_keeps_order_and_missing_checks() {
    use crate::files::{remove, unique, write};
    let root = std::env::temp_dir().join(format!("tandoor-variantless-{}", unique()));
    write(&root.join("tandoor.xdl"), br#"project { name "test", tools { kotlin "2.5.0" } }"#).unwrap();
    write(&root.join("app/tandoor.xdl"), br#"androidApplication {
        namespace "test.app"
        applicationId "test.app"
        compileSdk 36
        minSdk 24
        buildTypes [benchmarkRelease: { fallbacks [:release] }]
        dependencies { implementation [:projects.shared] }
    }"#).unwrap();
    let load = |extra: &str| {
        write(&root.join("shared/tandoor.xdl"), format!(r#"kmpLibrary {{
            android {{ namespace "test.shared", compileSdk 36, minSdk 24 {extra} }}
        }}"#).as_bytes()).unwrap();
        tandoor_xdl::load(&root, &[]).unwrap()
    };
    let p = load("");
    let exact = load(", buildTypes [benchmarkRelease: {}]");
    write(&root.join("second/tandoor.xdl"), br#"androidApplication {
        namespace "test.second"
        applicationId "test.second"
        compileSdk 36
        minSdk 24
        buildTypes [benchmarkRelease: { fallbacks [:debug] }]
        dependencies { implementation [:projects.shared] }
    }"#).unwrap();
    let ambiguous = load("");
    remove(&root).unwrap();
    let mut model = serde_json::json!({"variant":"benchmarkRelease", "modules": [{
        "path": ":shared", "variant": "benchmarkRelease",
        "plugins": ["com.android.build.gradle.api.KotlinMultiplatformAndroidPlugin"],
        "kmp": {"targets": {"android": {
            "compile": [{"module":":one"}, {"module":":two"}], "runtime": []
        }}}
    }]});
    let mut lock = Lock::default();
    let release = key("compile", ":shared", "release");
    let benchmark = key("compile", ":shared", "benchmarkRelease");
    let deps = vec![":one".to_owned(), ":two".to_owned()];
    lock.lists.insert(key("runtime", ":shared", "debug"), vec![]);
    lock.lists.insert(key("compile", ":shared", "debug"), deps.clone());
    assert!(lock.against_project(&model, &p).0[0].contains("missing compile release"));
    lock.lists.insert(release.clone(), deps.clone());
    assert_eq!(lock.against_project(&model, &p), (vec![], vec![]));
    assert!(lock.against_project(&model, &ambiguous).0[0].contains("ambiguous Android KMP variant"));
    assert!(lock.against_project(&model, &exact).0[0].contains("missing compile benchmarkRelease"));
    lock.lists.insert(benchmark, deps);
    lock.lists.get_mut(&release).unwrap().reverse();
    assert_eq!(lock.against_project(&model, &exact), (vec![], vec![]));
    assert_eq!(lock.against_project(&model, &p).1.len(), 1);
    lock.lists.get_mut(&release).unwrap().pop();
    assert!(lock.against_project(&model, &p).0[0].contains("only Gradle has"));
    model["modules"][0]["plugins"].as_array_mut().unwrap().push("com.android.build.gradle.LibraryPlugin".into());
    assert!(lock.against_project(&model, &p).0[0].contains("missing runtime benchmarkRelease"));
}

#[test]
fn agp_9_6_0_alpha08_versions_and_variantless_kmp_android_runtime() {
    let p = AndroidPlugin::parse("9.6.0-alpha08").unwrap();
    assert_eq!(versions(p)[0], ("{agp}", "9.6.0-alpha08"));
    assert_eq!(versions(p)[1], ("{tools}", "32.6.0-alpha08"));
    let (aapt_ver, bins) = aapt2(p);
    assert_eq!(aapt_ver, "9.6.0-alpha08-16953823");
    assert_eq!(bins.len(), 2);

    // Variantless AGP 9 KMP Android libraries reuse debug runtime lock under --variant release,
    // and native KMP targets compare KSP processors under `processors`, not `klib`.
    let mut lock = Lock::default();
    lock.libraries.insert("androidx.room3:room3-compiler:3.0.3".into(), vec![Entry {
        file: "room3-compiler-3.0.3.jar".into(), sum: "00".into(), from: "google".into(), at: None,
    }]);
    lock.lists.insert(key("compile", ":db", "release"), vec![]);
    lock.lists.insert(key("runtime", ":db", "debug"), vec![]);
    lock.lists.insert(key("klib", ":db", "iosArm64"), vec![]);
    lock.lists.insert(key("processors", ":db", "iosArm64"), vec!["androidx.room3:room3-compiler:3.0.3".into()]);
    let model = serde_json::json!({"modules": [{
        "path": ":db", "variant": "release",
        "plugins": ["com.android.build.gradle.api.KotlinMultiplatformAndroidPlugin"],
        "kmp": {"targets": {
            "android": {"compile": [], "runtime": []},
            "iosArm64": {"compile": [], "processors": [{"lib": "androidx.room3:room3-compiler:3.0.3", "files": ["room3-compiler-3.0.3.jar"]}]}
        }}
    }]});
    assert_eq!(lock.against(&model), (vec![], vec![]));
}
