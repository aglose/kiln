//! Where Kiln would build something else than Gradle, as far as Gradle's own model shows it.
//!
//! Kiln does not have a word for everything Android's plugin can do. That is no harm as long as nobody finds out from a wrong app: `kiln import` lists every such place.
use crate::{compile::constant, files, lock::Lock};
use kiln_xdl::convert::{NATIVE, STATIC_TOOLS};
use kiln_xdl::project::{Features, KeepRules, Module, ModuleKind, On, Project, Variant};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, path::Path};

// Reviewed JARs only. The model emits the corresponding fingerprint only
// for a registered, inactive root tool with supported settings. Keep the
// usual diagnostics for other releases, old models and same-named plugins.
const FULLADLE: &str = "cec038896c0b27ed47885c7cc1fdde830985290f2ae41182fbd9f869ce6a88db";
const REFRESH_CORE: &str = "e9b3dab3f7558414588bf0f3cebd8dbf5446bcc1923af14d1a9aa5660de49cd9";
const REFRESH_SETTINGS: &str = "a1a31c5781ef1665356730c4a4957ae04fc0b0e9576e250599ee3e481aa93262";

// Gradle fills '_' during resolution. A missing declaration list or a
// remaining placeholder means we cannot reproduce that part of the plugin.
fn versions_resolved(model: &Value) -> bool {
    let Some(modules) = model["modules"].as_array() else { return false };
    !modules.is_empty() && modules.iter().all(|m| {
        if m["kind"] == "none" { return true; }
        let Some(declared) = m["declared"].as_object() else { return false };
        declared.values().all(|deps| deps.as_array().is_some_and(|deps| deps.iter().all(|d| {
            d["lib"].as_str().is_some_and(|lib| !lib.ends_with(":_")) || d["module"].is_string() || d["files"].is_array()
        })))
    })
}

// Conversion infers features from the short class name. Do not let a
// same-named convention plugin stand in for a compiler integration.
fn unknown_plugins(model: &Value) -> Vec<String> {
    let mut unknown = kiln_xdl::convert::unknown_plugins(model);
    for plugin in words(&model["plugins"]) {
        let Some((package, name)) = plugin.trim_end_matches("_Decorated").rsplit_once('.') else { continue };
        let expected = match name {
            "ComposeCompilerGradleSubplugin" => "org.jetbrains.kotlin.compose.compiler.gradle",
            "SerializationGradleSubplugin" => "org.jetbrains.kotlinx.serialization.gradle",
            "ParcelizeSubplugin" => "org.jetbrains.kotlin.gradle.internal",
            "MetroGradleSubplugin" => "dev.zacsweers.metro.gradle",
            "KspGradleSubplugin" => "com.google.devtools.ksp.gradle",
            "ScriptingKotlinGradleSubplugin" | "ScriptingGradleSubplugin" => "org.jetbrains.kotlin.gradle.scripting.internal",
            _ => continue,
        };
        if package != expected { unknown.push(name.into()); }
    }
    unknown
}

fn root_plugins(model: &Value) -> (Vec<String>, Vec<String>) {
    let mut unknown = unknown_plugins(model);
    let mut advice = vec![];
    let tools = &model["rootTools"];
    let plugins = words(&model["plugins"]);
    let mut recognize = |class: &str, note| {
        if plugins.contains(&class) {
            let name = class.rsplit('.').next().unwrap();
            if let Some(i) = unknown.iter().position(|u| u == name) {
                unknown.remove(i);
                advice.push(String::from(note));
            }
        }
    };
    if tools["fulladle"] == FULLADLE {
        recognize("com.osacky.flank.gradle.FulladlePlugin",
            "Fulladle 0.21.0 runs remote tests separately. Keep Gradle for Flank and Firebase Test Lab.");
    }
    if tools["refreshCore"] == REFRESH_CORE && tools["refreshSettings"] == REFRESH_SETTINGS && versions_resolved(model) {
        recognize("de.fayard.refreshVersions.core.RefreshVersionsCorePlugin",
            "refreshVersions 0.60.5 supplied dependency versions. Reimport after updating versions or version rules.");
    }
    (unknown, advice)
}

/// Takes the plugins of ktlint and detekt out of the unknown ones where the build files say all that they do. Where they do not, says why.
fn static_tools(x: &Value, path: &str, p: &Project, unknown: &mut Vec<String>, advice: &mut Vec<String>) {
    let plugins = words(&x["plugins"]);
    let mut asked = BTreeMap::new();
    for (class, tool) in STATIC_TOOLS {
        if !plugins.iter().any(|c| c.trim_end_matches("_Decorated") == class) { continue; }
        let why = asked.entry(tool).or_insert_with(|| crate::style::as_gradle(p, p.module(path), tool, &x["staticTools"][tool]).err());
        if why.is_none() { let name = class.rsplit('.').next().unwrap(); if let Some(i) = unknown.iter().position(|u| u == name) { unknown.remove(i); } }
    }
    let path = if path == ":" { "the root project" } else { path };
    advice.extend(asked.into_iter().filter_map(|(tool, why)| Some(format!("{path}: keep Gradle's {tool}, since Kiln does not check the same: {}", why?))));
}

pub fn find(model: &Value, p: &Project, lock: &Lock) -> (Vec<String>, Vec<String>) {
    let mut out = vec![]; let root = model["root"].as_str().unwrap_or(""); let mut plugins: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for name in words(&model["unverifiedFilters"]) {
        out.push(format!("Kiln cannot verify the content filters of repository {name}"));
    }
    for name in words(&model["unverifiedIvy"]) {
        out.push(format!("Kiln cannot verify the layout of Ivy repository {name}"));
    }
    let mut jars = CompilerJars { lock, known: BTreeMap::new(), cache: files::Store::open().gradle };
    let (mut unknown, mut advice) = root_plugins(model);
    let mut tools = vec![]; static_tools(model, ":", p, &mut unknown, &mut tools);
    // Android Test Orchestrator requires per-test orchestration that Kiln does not run yet.
    if p.modules.iter().any(|m| m.testing.helpers.iter().any(|h| matches!(h, On::Library(l) if l.group == "androidx.test" && l.name == "orchestrator"))) {
        advice.push("androidTestUtil declares Android Test Orchestrator. Keep Gradle for Orchestrator-managed device tests.".into());
    }
    for u in unknown { plugins.entry(u).or_default().push(":"); }
    for x in model["modules"].as_array().into_iter().flatten() {
        let path = x["path"].as_str().unwrap_or(""); let mut unknown = unknown_plugins(x); static_tools(x, path, p, &mut unknown, &mut tools); for u in unknown { plugins.entry(u).or_default().push(path); }
        let Some(m) = p.module(path) else { if x["kind"] != "none" { out.push(format!("{path}: module is missing from the build files")); } continue };
        let mut l = vec![]; settings(x, m, p, root, &mut jars, &mut l); module(x, m, p, root, model["userHome"].as_str().map(Path::new), &mut l); out.extend(l.into_iter().map(|g| format!("{path}: {g}")));
        let plugin = p.android_plugin.version();
        if let Some(v) = x["agp"].as_str().filter(|v| *v != plugin && m.kind == ModuleKind::AndroidApplication) {
            out.push(format!("Kiln follows version {plugin} of the Android plugin, and the project uses {v}"));
        }
    }
    out.extend(plugins.into_iter().map(|(n, m)| format!("the plugin {n} ({}): Kiln does not know what it does", m.join(", ")))); advice.extend(crate::moving::together(&tools)); (out, advice)
}
fn words(v: &Value) -> Vec<&str> { v.as_array().into_iter().flatten().filter_map(Value::as_str).collect() }
fn generated_asset_dir_covered(x: &Value, m: &Module, d: &Path) -> bool {
    let Some(a) = &m.android else { return false };
    let Some(name) = x["variant"].as_str() else { return false };
    let Some(v) = m.variants().into_iter().find(|v| v.name == name) else { return false };
    let ours = a.generated_assets_for(&v);
    let target = crate::files::plain(d);
    x["generatedAssets"].as_array().into_iter().flatten().any(|entry| {
        entry["dest"].as_str().is_some_and(|dest| crate::files::plain(Path::new(dest)) == target)
            && entry["name"].as_str().is_some_and(|n| ours.contains_key(n))
    })
}

fn generated(x: &Value, m: &Module, base: &Path, d: &Path) -> bool {
    let generated = base.join("build/generated");
    d.starts_with(generated.join("source/buildConfig")) && x["android"]["features"]["buildConfig"] == true
        || d.starts_with(generated.join("data_binding_base_class_source_out")) && m.features.view_binding.is_some()
        || d.starts_with(generated.join("ksp")) && x["processors"].as_array().is_some_and(|l| !l.is_empty())
        || d.starts_with(generated.join("sources/proto")) && m.features.protobuf.is_some()
        || d.starts_with(generated.join("res/google-services")) && m.features.google_services
        || generated_asset_dir_covered(x, m, d)
}

/// `user_home` is the Java `user.home` that Gradle reported. It may differ from `$HOME`.
fn module(x: &Value, m: &Module, p: &Project, root: &str, user_home: Option<&Path>, out: &mut Vec<String>) {
    let (a, e) = (&x["android"], &x["effective"]);
    // Folders with sources in places Kiln does not look at.
    let base = Path::new(root).join(&m.dir);
    let mut all: Vec<String> = if m.android.is_some() { words(&e["sets"]).into_iter().map(String::from).collect() } else { vec!["main".into()] };
    if x["testFixtures"] == true {
        let tf_sets: Vec<String> = all.iter().enumerate().map(|(i, s)| if i == 0 { "testFixtures".into() } else { format!("testFixtures{}", kiln_xdl::project::upper(s)) }).collect();
        all.extend(tf_sets);
    }
    let sets = if m.android.is_some() { &a["sourceSets"] } else { &x["sourceSets"] };
    let mut odd = BTreeSet::new();
    for s in &all { for (kind, dirs) in sets[s.as_str()].as_object().into_iter().flatten() {
        if kind == "manifest" { if let Some(f) = dirs.as_str().filter(|f| Path::new(f).is_file() && Path::new(f) != base.join("src").join(s).join("AndroidManifest.xml")) { odd.insert(f.to_string()); } continue; }
        let usual: Vec<_> = match kind.as_str() { "jni" => vec!["jniLibs"], "java" | "kotlin" => vec!["java", "kotlin"], k => vec![k] }.iter().map(|k| base.join("src").join(s).join(k)).collect();
        for d in words(dirs) { let d = Path::new(d); let k = match kind.as_str() { "jni" => "jniLibs", "java" => "kotlin", k => k }; if m.sources.iter().filter(|x| x.0 == *s).flat_map(|x| &x.1).any(|x| x.0 == k && crate::files::plain(&base.join(&x.1)) == crate::files::plain(d)) { continue; } // Kiln runs protoc itself.
            if generated(x, m, &base, d) { continue; }
            if !usual.iter().any(|u| u == d) && (d.starts_with(base.join("build")) || holds_files(d)) { odd.insert(d.to_string_lossy().into_owned()); } }
    } }
    // The Variant API adds directories outside sourceSets, often before they exist.
    // Only skip outputs of generators that Kiln actually runs itself.
    for (kind, dirs) in x["variantSources"].as_object().into_iter().flatten() {
        let k = if kind == "java" { "kotlin" } else { kind.as_str() };
        for dir in words(dirs) {
            let d = Path::new(dir);
            if all.iter().any(|set| {
                let usual = base.join("src").join(set);
                d == usual.join(k) || k == "kotlin" && d == usual.join("java")
                    || m.sources.iter().filter(|s| s.0 == *set).flat_map(|s| &s.1)
                        .any(|(name, path)| *name == k && crate::files::plain(&base.join(path)) == crate::files::plain(d))
            }) { continue; }
            if generated(x, m, &base, d) { continue; }
            odd.insert(dir.to_string());
        }
    }
    for d in odd { out.push(format!("Gradle adds a source or generated directory that Kiln does not supply: {}", d.strip_prefix(root).unwrap_or(&d).trim_start_matches('/'))); }
    if x["conflictingSubstitutions"] == true {
        out.push("dependency substitutions have different targets across configurations".into());
    }
    if x["declared"].as_object().into_iter().flat_map(|d| d.values()).filter_map(Value::as_array)
        .flatten().any(|d| d["unsupportedArtifacts"] == true) {
        out.push("unsupported dependency artifact selection".into());
    }
    let declared = |n: &dyn Fn(&str) -> bool| x["declared"].as_object().into_iter().flatten().any(|(c, l)| n(c) && l.as_array().is_some_and(|l| !l.is_empty()));
    if declared(&|c| c == "kapt" || c.starts_with("kapt")) { out.push("kapt is not supported; many generators have a version for KSP".into()); }
    if declared(&|c| c == "annotationProcessor" || (c.ends_with("AnnotationProcessor") && !c.to_lowercase().contains("test"))) { out.push("annotation processors for Java are not supported".into()); }
    let Some(k) = &m.android else { return }; for f in ["dataBinding", "aidl", "renderScript", "prefab", "mlModelBinding"] { if a["features"][f] == true { out.push(format!("the build feature {f} is not supported")); } }
    if e.is_null() { return; }
    for (what, l) in [("splits", &e["splits"]), ("parts of an app that the store delivers separately", &e["parts"])] { let l = words(l); if !l.is_empty() { out.push(format!("{what} are not supported: {}", l.iter().map(|x| x.strip_prefix(root).unwrap_or(x)).collect::<Vec<_>>().join(", "))); } }
    for (name, ours) in [("noCompress", &k.packaging.no_compress), ("locales", &k.packaging.locales)] {
        if e[name].is_array() && words(&e[name]).into_iter().collect::<BTreeSet<_>>() != ours.iter().map(String::as_str).collect() {
            out.push(format!("{name} differ for this variant"));
        }
    }
    if e["localeConfig"] == true { out.push("generateLocaleConfig is not supported".into()); }
    // What the build files say about this variant.
    let name = x["variant"].as_str().unwrap_or(""); let Some(v) = m.variants().into_iter().find(|v| v.name == name) else { out.push(format!("the build files give it no variant {name}")); return };
    if e["abiFilters"].is_array() && words(&e["abiFilters"]).into_iter().collect::<BTreeSet<_>>()
        != k.abis_for(&v).iter().map(String::as_str).collect() {
        out.push("abiFilters differ for this variant".into());
    }
    let flavors: Vec<_> = v.flavors.iter().filter_map(|n| k.flavors.iter().find(|f| &f.name == n)).collect(); let o = &p.outside;
    let bt = k.build_types.iter().find(|b| b.name == v.build_type);
    match (&m.features.native_code, e["native"].as_array().is_some_and(|l| !l.is_empty())) {
        (Some(n), true) => { let c = &e["cmake"]; let lists = [&n.arguments, &n.c_flags, &n.cpp_flags, &n.targets, &n.abis]; if c["ndk"] != n.ndk.as_str() || c["version"].as_str().is_some_and(|v| v != n.cmake_version) || NATIVE.iter().zip(lists).any(|(w, l)| words(&c[w.0]) != *l) { out.push("CMake gets other settings from Gradle than nativeCode says".into()); } }
        (None, false) => {} _ => out.push("native code built by CMake or ndk-build is in only one of Gradle and the build files".into()) }
    variant_settings(x, m, p, &v, &base, out);
    if (a["features"]["viewBinding"] == true) != m.features.view_binding.is_some() { out.push("viewBinding is on in only one of Gradle and the build files".into()); }
    let mut same = |what: &str, gradle: Option<String>, kiln: Option<String>| if gradle.is_some() && gradle != kiln { out.push(format!("{what} is {} in Gradle and {} in the build files", gradle.unwrap(), kiln.unwrap_or("not set".into()))); };
    let (text, number) = (|v: &Value| v.as_str().map(String::from), |v: &Value| v.as_i64().map(|n| n.to_string()));
    same("minSdk", number(&e["minSdk"]), Some(flavors.iter().find_map(|f| f.min_sdk).unwrap_or(k.min_sdk).to_string()));
    if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) {
        same("targetSdk", number(&e["targetSdk"]), k.target_for(&v).map(|n| n.to_string()));
        if let Ok((id, code, ver)) = k.identity(&v, o) {
            same("applicationId", text(&e["applicationId"]), Some(id));
            if m.kind == ModuleKind::AndroidApplication {
                same("versionName", text(&e["versionName"]), ver);
                same("versionCode", number(&e["versionCode"]), code.map(|n| n.to_string()));
            }
        } else { out.push("cannot read the application version".into()); }
        if let Some(f) = e["signing"]["file"].as_str() {
            let key = k.signing_for(&v);
            let explicit = k.signing.iter().find(|s| Some(s.name.as_str()) == key);
            let actual = files::plain(Path::new(f));
            let matches = match explicit {
                Some(s) => o.text(&s.store_file).ok().map(|s| files::plain(&base.join(s))).as_deref() == Some(actual.as_path()),
                None if key == Some("debug") => match &k.debug_keystore {
                    Some(file) if a["standardDebugCredentials"] == true => files::plain(&base.join(file)) == actual,
                    None if a["standardDebugCredentials"] != false => kiln_android::sign::is_default_debug_keystore(&actual, user_home),
                    _ => false,
                },
                None => false,
            };
            if !matches {
                out.push(format!("Gradle signs with {}, and the build files do not", f.strip_prefix(root).unwrap_or(f)));
            }
        }
    }
    // Names only: a value may be a secret.
    if a["features"]["buildConfig"] == true {
        let more = flavors.iter().rev().flat_map(|f| &f.build_config).chain(bt.into_iter().flat_map(|b| &b.build_config));
        let mine: BTreeMap<_, _> = k.build_config.iter().flatten().chain(more).map(|c| (c.name.as_str(), c)).collect();
        let theirs = &e["buildConfigFields"];
        let mut odd: BTreeSet<&str> = theirs.as_object().into_iter().flatten().map(|(n, _)| n.as_str())
            .filter(|n| !mine.contains_key(n)).collect();
        for (name, c) in mine {
            let expected = &theirs[name];
            if expected[0] != c.java_type || !constant(p, c).is_ok_and(|v| expected[1] == v) {
                odd.insert(name);
            }
        }
        if !odd.is_empty() { out.push(format!("these fields of BuildConfig are not the same in Gradle and in the build files: {}", odd.into_iter().collect::<Vec<_>>().join(", "))); }
        if k.build_config.is_none() { out.push("Gradle gives it a class BuildConfig, and the build files do not".into()); }
    }
}
// The same classpath is shared by many modules. Check each file once,
// then check the feature that enables it separately for each module.
struct CompilerJars<'a> {
    lock: &'a Lock,
    cache: std::path::PathBuf,
    known: BTreeMap<String, Option<&'static str>>,
}

impl CompilerJars<'_> {
    fn supported(&mut self, paths: &Value, features: &Features, kotlin: &str) -> bool {
        let Some(paths) = paths.as_array() else { return false };
        let mut enabled = BTreeSet::new();
        for path in paths {
            let Some(path) = path.as_str() else { return false };
            if !self.known.contains_key(path) {
                let tool = self.inspect(Path::new(path), kotlin);
                self.known.insert(path.into(), tool);
            }
            let Some(tool) = self.known[path] else { return false };
            if tool != "support" && !enabled.insert(tool) { return false; }
        }
        enabled.contains("compose") == features.compose.is_some() &&
            enabled.contains("serialization") == features.kotlin_serialization &&
            enabled.contains("parcelize") == features.parcelize &&
            enabled.contains("metro") == features.metro.is_some()
    }

    fn inspect(&self, jar: &Path, kotlin: &str) -> Option<&'static str> {
        // Only the exact compiler artifacts Kiln selected can enable these
        // features. A local JAR with the same name and registrar is not enough.
        if !jar.is_file() { return None; }
        let name = jar.file_name()?.to_str()?;
        for tool in ["compose", "serialization", "parcelize", "metro"] {
            for id in self.lock.parts(tool) {
                for file in self.lock.libraries.get(id)? {
                    if file.file == name {
                        return (files::sha256(jar).ok()? == file.sum).then_some(tool);
                    }
                }
            }
        }
        // Gradle also puts runtime libraries and Kotlin's default scripting
        // plugin on this path. Some are absent from Kiln's own tool graph.
        // Require a known module from Gradle's cache, not a filename prefix.
        let canonical = jar.canonicalize().ok()?;
        let path = canonical.strip_prefix(self.cache.canonicalize().ok()?).ok()?.to_str()?;
        let fields: Vec<_> = path.split('/').collect();
        let [group, artifact, version, _, file] = fields.as_slice() else { return None };
        if *file != format!("{artifact}-{version}.jar") { return None; }
        match (*group, *artifact) {
            ("org.jetbrains.kotlin", "kotlin-stdlib" | "kotlin-stdlib-jdk7" | "kotlin-stdlib-jdk8" | "kotlin-reflect" |
                "kotlin-script-runtime" | "kotlin-daemon-embeddable" | "kotlin-compiler-embeddable" | "kotlin-build-tools-api") |
            ("org.jetbrains.kotlinx", "kotlinx-coroutines-core-jvm") | ("org.jetbrains", "annotations") |
            ("com.google.devtools.ksp", "symbol-processing-api") => {}
            ("org.jetbrains.kotlin", "kotlin-scripting-compiler-embeddable" | "kotlin-scripting-compiler-impl-embeddable" |
                "kotlin-scripting-jvm" | "kotlin-scripting-common") if *version == kotlin => {}
            _ => return None,
        }
        if let Some(entries) = self.lock.libraries.get(&format!("{group}:{artifact}:{version}")) {
            let sum = files::sha256(jar).ok()?;
            if !entries.iter().any(|e| e.file == name && e.sum == sum) { return None; }
        }
        let archive = kiln_android::zip::Archive::open(jar).ok()?;
        for e in &archive.entries {
            let Some(service) = e.name.strip_prefix("META-INF/services/org.jetbrains.kotlin.compiler.plugin.") else { continue };
            if *artifact != "kotlin-scripting-compiler-embeddable" || e.size > 4096 { return None; }
            let provider = match service {
                "CommandLineProcessor" => "ScriptingCommandLineProcessor",
                "CompilerPluginRegistrar" => "ScriptingK2CompilerPluginRegistrar",
                "ComponentRegistrar" => "ScriptingCompilerConfigurationComponentRegistrar",
                _ => return None,
            };
            let contents = String::from_utf8(archive.read(e).ok()?).ok()?;
            if contents.trim() != format!("org.jetbrains.kotlin.scripting.compiler.plugin.{provider}") { return None; }
        }
        Some("support")
    }
}

/// Only report names. Arguments, properties, aliases and placeholder values can be private.
fn settings(x: &Value, m: &Module, p: &Project, root: &str, jars: &mut CompilerJars, out: &mut Vec<String>) {
    let (a, tasks, run) = (&x["android"], &x["tasks"], &x["testRun"]);
    for work in words(&x["extraWork"]) {
        out.push(format!("Kiln cannot verify Gradle's {work}"));
    }
    let mut different = BTreeSet::new();
    if x["kind"].is_string() {
        for line in kiln_xdl::compare::settings(x, p, m) {
            if line.same() || !line.reason.is_empty() { continue; }
            // App identity and the selected build type are checked after combining flavors below.
            if matches!(line.what.as_str(), "applicationId" | "versionCode" | "versionName" | "minSdk" | "targetSdk" | "build type" | "BuildConfig") { continue; }
            if line.what.starts_with("java ") && tasks["java"].is_null() { continue; }
            different.insert(line.what);
        }
    }
    let mut check = |name: &str, differs: bool| { if differs { different.insert(name.to_string()); } };
    let java = &tasks["java"]; let kt = &tasks["kotlin"];
    for (name, v) in [("java source", &java["source"]), ("java target", &java["target"]), ("kotlin jvmTarget", &kt["jvmTarget"])] {
        check(name, v.as_str().is_some_and(|v| v.trim_start_matches("1.") != m.java.to_string()));
    }
    check("Java release", !java["release"].is_null());
    check("Java compiler arguments", words(&java["args"]).iter().any(|a| !(m.android.is_some() && *a == "-XDstringConcat=inline")));
    if java["sameJdk"] == false {
        out.push(format!("Gradle uses a separate Java toolchain (JDK {}), Kiln uses JAVA_HOME", java["toolchain"]));
    }
    check("Kotlin moduleName", kt["moduleName"].as_str().is_some_and(|n| n != crate::compile::name(m)));
    check("Kotlin languageVersion", kt["language"].as_str().is_some_and(|v| Some(v) != p.kotlin_version.rsplit_once('.').map(|x| x.0)));
    check("Kotlin progressive", kt["progressive"] == true);
    check("Kotlin jvmDefault", kt["jvmDefault"].as_str().is_some_and(|v| !v.eq_ignore_ascii_case("enable")));
    check("Kotlin warningsAsErrors", kt["warningsAsErrors"].as_bool().is_some_and(|v| m.kotlin.warnings_as_errors.as_ref().map_or(Ok(false), |g| p.outside.switch(g)) != Ok(v)));
    for option in words(&kt["pluginOptions"]) {
        if let Some(o) = option.strip_prefix("androidx.compose.compiler.plugins.kotlin:") {
            check("Compose compiler options", !matches!(o, "sourceInformation=true" | "traceMarkersEnabled=true") && !o.starts_with("stabilityConfigurationPath="));
        } else if !option.starts_with("dev.zacsweers.metro.compiler:") {
            check("Kotlin compiler plugin options", true);
        }
    }
    if let Some(paths) = kt.get("pluginJars") {
        check("Kotlin compiler plugins", !jars.supported(paths, &m.features, &p.kotlin_version));
    }
    check("Kotlin compiler plugins", words(&kt["free"]).iter().any(|arg|
        *arg == "-Xplugin" || arg.starts_with("-Xplugin=") || *arg == "-Xcompiler-plugin" || arg.starts_with("-Xcompiler-plugin=")));
    let t = &m.testing;
    let declared = &x["declared"]["androidTestUtil"];
    if !declared.is_null() || !t.helpers.is_empty() {
        let expected = declared.as_array().and_then(|deps| {
            let mut helpers = vec![];
            for d in deps {
                if let Some(lib) = d["lib"].as_str() {
                    helpers.push(On::Library(kiln_xdl::catalog::Library::parse(lib)?));
                } else if let Some(module) = d["module"].as_str() {
                    helpers.push(On::Module(module.into()));
                } else {
                    let files = kiln_xdl::convert::device_helper_files(root, &m.dir, &d["files"])?;
                    if m.android.is_none() { return None; }
                    let project = p.root.canonicalize().ok()?;
                    for file in &files {
                        let resolved = project.join(&m.dir).join(file).canonicalize().ok()?;
                        let relative = resolved.strip_prefix(&project).ok()?;
                        if !resolved.is_file() || relative.iter().any(|part| part == "build" || part == ".kiln") {
                            return None;
                        }
                    }
                    helpers.extend(files.into_iter().map(On::File));
                }
            }
            Some(helpers)
        });
        match expected {
            Some(helpers) => check("androidTestUtil helpers", helpers != t.helpers),
            None => out.push("androidTestUtil files must be prebuilt APKs in the application project".into()),
        }
    }
    for (name, g, ours) in [("includeAndroidResources", &a["tests"]["resources"], t.include_android_resources),
        ("returnDefaultValues", &a["tests"]["defaults"], t.return_default_values), ("JUnit Platform", &run["platform"], t.junit_platform)] {
        check(name, g.as_bool().is_some_and(|v| v != ours));
    }
    if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest)
        || (m.kind == ModuleKind::AndroidLibrary && (x["deviceCompile"].is_array() || x["deviceRuntime"].is_array())) {
        let device = &a["tests"];
        for (flag, label) in [("runnerArguments", "testInstrumentationRunnerArguments"), ("customTestId", "testApplicationId"),
            ("customNamespace", "testNamespace"), ("flavorRunner", "flavor testInstrumentationRunner"), ("orchestrator", "Android Test Orchestrator")] {
            check(label, device[flag] == true);
        }
        if let Some(ns) = device.get("testNamespace") {
            check("testNamespace", ns.as_str() != t.test_namespace.as_deref());
        }
        check("animationsDisabled", device["noAnimations"].as_bool().is_some_and(|b| b != t.animations_disabled));
        check("testInstrumentationRunner", device["runner"].as_str().is_some_and(|r| r != t.runner.as_deref().unwrap_or("android.test.InstrumentationTestRunner")));
        if m.kind == ModuleKind::AndroidLibrary {
            check("testOptions.targetSdk", device["targetSdk"].as_i64().is_some_and(|v| Some(v) != t.target_sdk));
        }
    }
    check("testFixtures", (x["testFixtures"] == true) != t.fixtures.as_ref().is_some_and(|f| f.enabled));
    check("testFixtures androidResources", (x["testFixturesResources"] == true) != t.fixtures.as_ref().is_some_and(|f| f.android_resources));
    check("unit test JVM environment constraints", x["unsupportedTestEnvironment"] == true ||
        x["testEnvironments"].as_object().map_or(0, |e| e.len()) != t.jvm_environments.len() ||
        t.jvm_environments.iter().any(|(k,v)| x["testEnvironments"][k] != *v));
    check("unit test KSP inheritance", x["separateTestKsp"].as_bool().is_some_and(|b| b != t.separate_ksp));
    if run.is_object() {
        for (field, patterns) in [
            ("includeClasses", &t.include_classes), ("excludeClasses", &t.exclude_classes),
            ("includeTests", &t.include_tests), ("excludeTests", &t.exclude_tests),
            ("includeTags", &t.include_tags), ("excludeTags", &t.exclude_tags),
            ("includeCategories", &t.include_categories), ("excludeCategories", &t.exclude_categories),
        ] {
            check(&format!("test {field}"), words(&run[field]).into_iter().collect::<BTreeSet<_>>()
                != patterns.iter().map(String::as_str).collect());
        }
        check("test heap", run["heap"].as_str().unwrap_or("512m") != t.heap.as_deref().unwrap_or("512m"));
        check("test JVM arguments", words(&run["arguments"]).into_iter().filter(|a| !a.starts_with("--add-opens=java.base/java.io=")).ne(t.jvm_arguments.iter().map(String::as_str)));
        let props = run["properties"].as_object();
        check("test system properties", props.map_or(0, |p| p.len()) != t.system_properties.len() || t.system_properties.iter().any(|(k,v)| run["properties"][k] != *v));
        for name in ["filters", "categories", "engines", "environmentChanged"] { check(&format!("test {name}"), run[name] == true); }
        check("test forkEvery", run["forkEvery"].as_u64().unwrap_or(0) != t.fork_every as u64);
        if run["platform"] == true && !x["testRuntime"].as_array().into_iter().flatten().any(|l| l["lib"].as_str().is_some_and(|v| v.starts_with("org.junit.platform:junit-platform-launcher:"))) {
            out.push("JUnit Platform needs junit-platform-launcher on the test runtime class path".into());
        }
    }
    if let Some(k) = &m.android {
        let lint = &a["lint"];
        if lint.is_object() {
            check("lint baseline", lint["baseline"].as_str() != m.lint.baseline.as_deref());
            check("lint disable", lint["disable"].is_array() && words(&lint["disable"]).into_iter().collect::<BTreeSet<_>>() != m.lint.disable.iter().map(String::as_str).collect());
            for (name, value) in [("release", m.lint.check_release_builds), ("dependencies", m.lint.check_dependencies), ("warningsAsErrors", m.lint.warnings_as_errors), ("abortOnError", !m.lint.allow_errors)] {
                check(&format!("lint {name}"), lint[name].as_bool().is_some_and(|x| x != value));
            }
        }
        check("compileSdk", a["compileSdk"].as_i64().is_some_and(|v| v != k.compile_sdk));
        if m.kind == ModuleKind::AndroidApplication {
            check("D8/R8 builder version", p.android_builder.as_deref().zip(x["agp"].as_str()).is_some_and(|(ours, theirs)| ours != theirs));
        }
        check("desugaring", a["desugar"].as_bool().is_some_and(|v| v != k.desugaring.is_some()));
        let pack = &a["packaging"];
        for (n, ours) in [("jniExcludes", &k.packaging.native_excludes), ("jniPickFirsts", &k.packaging.native_pick_first), ("keepDebugSymbols", &k.packaging.keep_debug_symbols)] {
            check(n, pack[n].is_array() && words(&pack[n]) != *ours);
        }
        check("custom ndkPath", pack["customNdk"] == true);
        check("native packaging NDK", pack["ndk"].as_str().is_some_and(|n| Some(n) != k.packaging.ndk.as_deref()));
    }
    if !different.is_empty() { out.push(format!("these settings differ or are unsupported: {}", different.into_iter().collect::<Vec<_>>().join(", "))); }
}

fn variant_settings(x: &Value, m: &Module, p: &Project, v: &Variant, base: &Path, out: &mut Vec<String>) {
    let (a, e) = (&x["android"], &x["effective"]);
    let k = m.android.as_ref().unwrap();
    let bt = k.build_types.iter().find(|b| b.name == v.build_type).unwrap();
    let find = |kind: &str, name: &str| a[kind].as_array().into_iter().flatten().find(|b| b["name"] == name);
    let b = find("buildTypes", &bt.name).unwrap_or(&Value::Null);
    let switch = |g: &Option<_>| g.as_ref().map_or(Ok(false), |g| p.outside.switch(g));
    for (n, from, ours) in [("minify", e.get("minify").unwrap_or(&b["minify"]), switch(&bt.minify)),
        ("shrinkResources", &b["shrink"], switch(&bt.shrink_resources)), ("debuggable", &b["debuggable"], Ok(bt.debuggable))] {
        if from.as_bool().is_some_and(|v| Ok(v) != ours) { out.push(format!("{n} differs for {}", v.name)); }
    }
    let layers: Vec<_> = std::iter::once(a).chain(v.flavors.iter().filter_map(|n| find("flavors", n))).chain([b]).collect();
    let expected = |key: &str| layers.iter().flat_map(|l| words(&l[key])).map(|path| crate::files::plain(Path::new(path))).collect::<Vec<_>>();
    if let Some(device) = e.get("device").filter(|d| d.is_object()) {
        if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest | ModuleKind::AndroidLibrary) {
            let t = k.device_for(v, &m.testing);
            if m.kind != ModuleKind::AndroidTest && device["testApplicationId"].as_str() != t.test_id.as_deref() { out.push("testApplicationId differs".into()); }
            let default = "android.test.InstrumentationTestRunner";
            if device["runner"].as_str().unwrap_or(default) != t.runner.as_deref().unwrap_or(default) {
                out.push("testInstrumentationRunner differs".into());
            }
            let args = device["runnerArguments"].as_object();
            if args.map_or(0, |a| a.len()) != t.runner_arguments.len() || t.runner_arguments.iter().any(|(key, source)| {
                let gradle = args.and_then(|a| a.get(key)).and_then(|c| c["value"].as_str()?.strip_prefix('"')?.strip_suffix('"'));
                gradle.is_none() || gradle != p.outside.text(source).ok().as_deref()
            }) { out.push("testInstrumentationRunnerArguments differ or cannot be verified".into()); }
        }
    }
    if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) {
        if let Some(signing) = e.get("signing") {
            if signing.is_null() != k.signing_for(v).is_none() {
                out.push(if k.signing_for(v).is_none() { "Gradle signs this variant, Kiln leaves it unsigned" }
                    else { "Gradle leaves this variant unsigned, Kiln signs it" }.into());
            }
        }
        if m.kind == ModuleKind::AndroidApplication {
            if b.get("debugSymbolLevel").is_some() && b["debugSymbolLevel"].as_str() != bt.debug_symbol_level.as_deref() {
                out.push(format!("debugSymbolLevel differs for {}", v.name));
            }
            let want = expected("keep");
            let got: Vec<_> = k.rules_for(v).collect();
            if got.len() != want.len() || got.iter().zip(&want).any(|(rule, path)| match rule {
                KeepRules::File(f) => crate::files::plain(&base.join(f)) != *path,
                KeepRules::Sdk(n) => !path.file_name().is_some_and(|f| f.to_string_lossy().starts_with(n)),
            }) { out.push(format!("keepRules differ for {}", v.name)); }
        }
        let v1 = (21..24).contains(&k.min_for(v));
        for (i, flag) in e["signing"]["schemes"].as_array().into_iter().flatten().enumerate() {
            if flag.as_bool().is_some_and(|on| on != (i == 1 || (i == 0 && v1))) {
                let schemes = if v1 { "v1 and v2" } else { "v2 only" };
                out.push(format!("v{} signing differs, Kiln signs with {schemes}", i + 1));
            }
        }
        if let Some(alias) = e["signing"]["alias"].as_str() {
            let key = k.signing_for(v).unwrap_or("debug");
            let mine = match k.signing.iter().find(|s| s.name == key) {
                Some(s) => p.outside.text(&s.key_alias).ok(),
                None => (key == "debug").then(|| "AndroidDebugKey".to_string()),
            };
            if !mine.is_some_and(|n| n.eq_ignore_ascii_case(alias)) { out.push("signing key alias differs or cannot be read".into()); }
        }
    } else if m.kind == ModuleKind::AndroidLibrary && expected("consumerKeep").into_iter().ne(k.consumer_rules_for(v).map(|f| crate::files::plain(&base.join(f)))) {
        out.push(format!("consumerKeepRules differ for {}", v.name));
    }
    let ours = k.res_values_for(v);
    if let Some(values) = e["resourceValues"].as_object() {
        let mut odd = BTreeSet::new();
        for name in ours.keys().copied().chain(values.keys().map(String::as_str)) {
            let value = values.get(name).and_then(|c| c["value"].as_str()?.strip_prefix('"')?.strip_suffix('"'));
            if value.is_none() || ours.get(name).and_then(|g| p.outside.text(g).ok()).as_deref() != value { odd.insert(name); }
        }
        if !odd.is_empty() { out.push(format!("resValues differ or cannot be verified: {}", odd.into_iter().collect::<Vec<_>>().join(", "))); }
    } else if !words(&e["resValues"]).is_empty() || !ours.is_empty() {
        out.push("cannot verify resValues without Gradle's resource generation task".into());
    }
    let mine = k.placeholders_for(v);
    let mut odd = BTreeSet::new();
    for name in words(&e["placeholders"]) { if !mine.contains_key(name) { odd.insert(name); } }
    if let Some(values) = e["placeholderValues"].as_object() {
        for name in mine.keys().copied().chain(values.keys().map(String::as_str)) {
            let value = values.get(name).and_then(|c| c.as_str().or_else(|| c["value"].as_str()?.strip_prefix('"')?.strip_suffix('"')));
            if value.is_none() || mine.get(name).and_then(|g| p.outside.text(g).ok()).as_deref() != value { odd.insert(name); }
        }
    }
    if !odd.is_empty() { out.push(format!("manifest placeholders differ or cannot be verified: {}", odd.into_iter().collect::<Vec<_>>().join(", "))); }
    let resolve_asset_path = |raw: &str| {
        let path = Path::new(raw);
        if path.is_absolute() { crate::files::plain(path) } else { crate::files::plain(&base.join(path)) }
    };
    let mut theirs_assets = BTreeMap::new();
    for entry in x["generatedAssets"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"].as_str() else { continue };
        let sources: Vec<_> = words(&entry["from"]).into_iter().map(resolve_asset_path).collect();
        let into = entry["into"].as_str().unwrap_or("").trim_end_matches('/').to_string();
        let mut inc: Vec<String> = words(&entry["include"]).into_iter().map(String::from).collect();
        inc.sort();
        let mut exc: Vec<String> = words(&entry["exclude"]).into_iter().map(String::from).collect();
        exc.sort();
        let flatten = entry["flatten"] == true;
        theirs_assets.insert(name, (sources, into, inc, exc, flatten));
    }
    let ours_assets = k.generated_assets_for(v);
    let mut odd_assets = BTreeSet::new();
    for name in theirs_assets.keys().copied().chain(ours_assets.keys().copied()) {
        let resolved = ours_assets.get(name).and_then(|rule| {
            let mut sources = vec![];
            for entry in &rule.from {
                let text = p.outside.text(entry).ok()?;
                let trimmed = text.trim();
                if trimmed.is_empty() { return None; }
                sources.push(resolve_asset_path(trimmed));
            }
            if let Some(list) = &rule.from_list {
                let text = p.outside.text(list).ok()?;
                for part in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    sources.push(resolve_asset_path(part));
                }
            }
            let mut inc = rule.include.clone();
            inc.sort();
            let mut exc = rule.exclude.clone();
            exc.sort();
            Some((sources, rule.into.trim_end_matches('/').to_string(), inc, exc, rule.flatten))
        });
        if theirs_assets.get(name) != resolved.as_ref() {
            odd_assets.insert(name);
        }
    }
    if !odd_assets.is_empty() {
        out.push(format!("generatedAssets differ or cannot be verified: {}", odd_assets.into_iter().collect::<Vec<_>>().join(", ")));
    }
}

fn holds_files(d: &Path) -> bool { !crate::files::list(d, &|_| true).is_empty() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiler_plugins_require_the_locked_bytes_and_the_enabled_feature() {
        let dir = std::env::temp_dir().join(files::unique());
        let name = "kotlin-parcelize-compiler-2.4.21.jar";
        let jar = dir.join(name);
        let service = "META-INF/services/org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar";
        let bytes = |code| kiln_android::zip::stored(&[
            (service.into(), b"org.jetbrains.kotlin.parcelize.ParcelizeComponentRegistrar".to_vec()),
            ("org/jetbrains/kotlin/parcelize/ParcelizeComponentRegistrar.class".into(), vec![code]),
        ]).unwrap();
        files::write(&jar, &bytes(1)).unwrap();
        let id = "org.jetbrains.kotlin:kotlin-parcelize-compiler:2.4.21";
        let sum = files::sha256(&jar).unwrap();
        let lock = Lock::parse(&format!("library {id} {name} {sum}\n[tool parcelize]\n{id}\n")).unwrap();
        let mut jars = CompilerJars { lock: &lock, cache: dir.join("cache"), known: BTreeMap::new() };
        let features = Features { parcelize: true, ..Features::default() };
        let paths = serde_json::json!([jar]);
        assert!(jars.supported(&paths, &features, "2.4.21"));
        assert!(!jars.supported(&paths, &Features::default(), "2.4.21"));
        assert!(!jars.supported(&serde_json::json!([]), &features, "2.4.21"));
        let other = dir.join("custom").join(name);
        files::write(&other, &bytes(2)).unwrap();
        assert!(!jars.supported(&serde_json::json!([other]), &features, "2.4.21"));

        let support = jars.cache.join("org.jetbrains/annotations/13.0/hash/annotations-13.0.jar");
        files::write(&support, &kiln_android::zip::stored(&[]).unwrap()).unwrap();
        assert_eq!(jars.inspect(&support, "2.4.21"), Some("support"));
        files::write(&support, &bytes(2)).unwrap();
        assert_eq!(jars.inspect(&support, "2.4.21"), None);
        files::remove(&dir).unwrap();
    }

    #[test]
    fn root_tools_require_reviewed_jars_and_resolved_versions() {
        let model = serde_json::json!({
            "plugins": ["com.osacky.flank.gradle.FulladlePlugin", "de.fayard.refreshVersions.core.RefreshVersionsCorePlugin"],
            "rootTools": {"fulladle": FULLADLE, "refreshCore": REFRESH_CORE, "refreshSettings": REFRESH_SETTINGS},
            "modules": [{"kind": "androidApplication", "declared": {"implementation": [{"lib": "a:b:1"}]}}]
        });
        let (unknown, advice) = root_plugins(&model);
        assert!(unknown.is_empty());
        assert_eq!(advice.len(), 2);
        assert!(advice[0].contains("Fulladle 0.21.0"));
        assert!(advice[1].contains("refreshVersions 0.60.5"));
        for (jar, plugin) in [("fulladle", "FulladlePlugin"), ("refreshCore", "RefreshVersionsCorePlugin"),
                              ("refreshSettings", "RefreshVersionsCorePlugin")] {
            let mut changed = model.clone();
            changed["rootTools"][jar] = "unreviewed".into();
            assert_eq!(root_plugins(&changed).0, [plugin]);
        }
        let mut changed = model.clone();
        changed["rootTools"] = Value::Null;
        assert_eq!(root_plugins(&changed).0, ["FulladlePlugin", "RefreshVersionsCorePlugin"]);
        let mut changed = model.clone();
        changed["plugins"][0] = "other.FulladlePlugin".into();
        assert_eq!(root_plugins(&changed).0, ["FulladlePlugin"]);
        let mut changed = model;
        changed["modules"][0]["declared"]["implementation"][0]["lib"] = "a:b:_".into();
        assert_eq!(root_plugins(&changed).0, ["RefreshVersionsCorePlugin"]);
        changed["modules"][0]["declared"] = Value::Null;
        assert_eq!(root_plugins(&changed).0, ["RefreshVersionsCorePlugin"]);
    }

    /// A small application as Gradle and the build file have it, with one thing changed in Gradle at a time.
    fn gaps(change: &str) -> Vec<String> { gaps_with(change, "") }

    fn gaps_with(change: &str, extra: &str) -> Vec<String> { gaps_full(change, extra, "{}") }

    /// `top` is merged into the model itself, such as `{"userHome":"..."}`.
    fn gaps_full(change: &str, extra: &str, top: &str) -> Vec<String> {
        let d = std::env::temp_dir().join(format!("kiln-gaps-{}", crate::files::unique())); let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("sources/K.kt", ""); w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n"); w("app/kiln.xdl", &format!("androidApplication {{\n  {extra}\n  applicationId \"a.b\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.b\"\n  compileSdk 36\n  minSdk 24\n  java 11\n}}\n")); w("shared/res/values/a.xml", "<resources/>");
        let mut m: Value = serde_json::from_str(r#"{"modules":[{"path":":app","variant":"debug","agp":"9.3.2","plugins":[],"declared":{},"android":{"features":{},"sourceSets":{}},"effective":{"applicationId":"a.b","versionCode":1,"versionName":"1","minSdk":24,"sets":["main","debug"],"signing":{}}}]}"#).unwrap(); m["root"] = d.to_str().unwrap().into();
        m["modules"][0]["effective"]["signing"]["file"] = kiln_android::sign::default_debug_keystore().unwrap().to_str().unwrap().into();
        fn merge(a: &mut Value, b: Value) { match (a, b) { (Value::Object(a), Value::Object(b)) => for (k, v) in b { merge(a.entry(k).or_insert(Value::Null), v) }, (a, b) => *a = b } }
        merge(&mut m["modules"][0], serde_json::from_str(&change.replace("ROOT", d.to_str().unwrap())).unwrap()); merge(&mut m, serde_json::from_str(&top.replace("ROOT", d.to_str().unwrap())).unwrap()); let p = kiln_xdl::load(&d, &[]).unwrap_or_else(|e| panic!("{e:?}")); let r = find(&m, &p, &Lock::default()).0; crate::files::remove(&d).unwrap(); r
    }
    #[test]
    fn ktlint_and_detekt_are_known_only_where_kiln_checks_the_same() {
        let ours = r#"ktlint { version "1.7.1", ruleSets ["a:rules:1"] }
  detekt { version "1.23.8", plugins ["a:b:1"], config ["detekt.yml"], buildUponDefaultConfig true }"#;
        let theirs = r#"{"plugins":["io.gitlab.arturbosch.detekt.DetektPlugin","org.jlleitschuh.gradle.ktlint.KtlintPlugin_Decorated","org.jlleitschuh.gradle.ktlint.KtlintBasePlugin"],
            "staticTools":{"ktlint":{"odd":[],"version":"1.7.1","ruleSets":["a:rules:1"],"exclude":[],"files":["app/src/main/java/A.kt"]},
            "detekt":{"odd":[],"version":"1.23.8","plugins":["a:b:1"],"config":["detekt.yml"],"exclude":[],"files":["app/src/main/java/A.kt"],"buildUponDefaultConfig":true}}}"#;
        let of = |change: &str, extra: &str| gaps_with(change, extra).into_iter().filter(|g| g.starts_with("the plugin")).collect::<Vec<_>>();
        let unknown = |names: &[&str]| names.iter().map(|n| format!("the plugin {n} (:app): Kiln does not know what it does")).collect::<Vec<_>>();
        let (detekt, ktlint) = (unknown(&["DetektPlugin"]), unknown(&["KtlintBasePlugin", "KtlintPlugin"]));
        // The files do not exist here, so Kiln reads none of them: that alone keeps both.
        assert_eq!(of(theirs, ours), [&detekt[..], &ktlint].concat());
        let theirs = theirs.replace(r#""app/src/main/java/A.kt""#, r#""sources/K.kt""#);
        let ours = ours.replace("ktlint {", r#"ktlint { sources ["../sources"], scripts false,"#).replace("detekt {", r#"detekt { sources ["../sources"],"#);
        assert_eq!(of(&theirs, &ours), Vec::<String>::new());
        // Any difference keeps the plugin of that tool a gap, and only that one.
        for (a, b, left) in [
            ("1.7.1", "1.8.0", &ktlint), ("a:rules:1", "a:rules:2", &ktlint), (r#"{"odd":[],"version":"1.7.1""#, r#"{"odd":["it does not fail"],"version":"1.7.1""#, &ktlint),
            (r#"{"odd":[],"version":"1.7.1""#, r#"{"version":"1.7.1""#, &ktlint), (r#""version":"1.7.1""#, r#""baseline":"b.xml","version":"1.7.1""#, &ktlint),
            ("1.23.8", "1.23.7", &detekt), ("a:b:1", "a:b:2", &detekt), (r#""config":["detekt.yml"]"#, r#""config":[]"#, &detekt),
            (r#""buildUponDefaultConfig":true"#, r#""buildUponDefaultConfig":false"#, &detekt), (r#""buildUponDefaultConfig":true"#, r#""buildUponDefaultConfig":true,"allRules":true"#, &detekt),
            (r#"{"odd":[],"version":"1.23.8""#, r#"{"odd":["it has a task"],"version":"1.23.8""#, &detekt),
            (r#""config":["detekt.yml"],"exclude":[]"#, r#""config":["detekt.yml"],"exclude":["x/**"]"#, &detekt),
        ] {
            assert!(theirs.contains(a), "{a}");
            assert_eq!(of(&theirs.replacen(a, b, 1), &ours), *left, "{a} -> {b}");
        }
        assert_eq!(of(&theirs, ""), [&detekt[..], &ktlint].concat());
        // The same name from somebody else is another plugin.
        assert_eq!(of(&theirs.replace("io.gitlab.arturbosch.detekt.DetektPlugin", "other.DetektPlugin"), &ours), detekt);
        // In the root project the plugin often only carries the version for the others.
        let root = |files: &str| format!(r#"{{"plugins":["io.gitlab.arturbosch.detekt.DetektPlugin"],"staticTools":{{"detekt":{{"odd":[],"version":"1.23.8","files":[{files}]}}}}}}"#);
        assert!(gaps_full("{}", "", &root("")).iter().all(|g| !g.contains("Detekt")));
        assert!(gaps_full("{}", "", &root(r#""src/main/kotlin/A.kt""#)).contains(&"the plugin DetektPlugin (:): Kiln does not know what it does".to_string()));
    }

    #[test]
    fn debug_credentials_and_file_must_both_agree() {
        let model = r#"{"android":{"standardDebugCredentials":true},"effective":{"signing":{"file":"ROOT/team/.android/debug.keystore","alias":"AndroidDebugKey"}}}"#;
        let key = r#"debugKeystore "../team/.android/debug.keystore""#;
        assert!(gaps_with(model, key).is_empty());
        assert!(gaps(model)[0].contains("signs with"));
        assert!(gaps_with(&model.replace("true", "false"), key)[0].contains("signs with"));
        assert!(gaps_with(&model.replace("true", "null"), key)[0].contains("signs with"));
        assert!(gaps_with(&model.replace("AndroidDebugKey", "other"), key)[0].contains("alias"));

        // AGP's XDG default debug keystore ($HOME/.config/.android/debug.keystore) matches without
        // requiring `debugKeystore` in XDL, while standardDebugCredentials=false is still rejected.
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let has_override = ["ANDROID_USER_HOME", "ANDROID_PREFS_ROOT", "ANDROID_SDK_HOME", "TEST_TMPDIR"]
                .iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
            if !has_override {
                let xdg = Path::new(&home).join(".config/.android/debug.keystore");
                let xdg_model = format!(r#"{{"android":{{"standardDebugCredentials":true}},"effective":{{"signing":{{"file":"{}","alias":"AndroidDebugKey"}}}}}}"#, xdg.display());
                assert!(gaps(&xdg_model).is_empty(), "{:?}", gaps(&xdg_model));
                assert!(gaps(&xdg_model.replace("true", "false"))[0].contains("signs with"));
            }
        }
    }

    #[test]
    fn java_user_home_debug_keystore_matches_when_home_differs() {
        // duckduckgo_release.py points HOME at an empty folder, while Java's user.home (and so
        // `${user.home}/.android/debug.keystore` in a build script) stays the real home.
        let has_override = ["ANDROID_USER_HOME", "ANDROID_PREFS_ROOT", "ANDROID_SDK_HOME", "TEST_TMPDIR"]
            .iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
        if has_override { return; }
        let user_home = std::env::temp_dir().join(format!("kiln-user-home-{}", crate::files::unique()));
        let file = user_home.join(".android/debug.keystore");
        let model = format!(r#"{{"android":{{"standardDebugCredentials":true}},"effective":{{"signing":{{"file":"{}","alias":"AndroidDebugKey"}}}}}}"#, file.display());
        let top = format!(r#"{{"userHome":"{}"}}"#, user_home.display());
        assert!(gaps_full(&model, "", &top).is_empty(), "{:?}", gaps_full(&model, "", &top));
        // Without the reported user.home, or with nonstandard credentials, it is still a gap.
        assert!(gaps(&model)[0].contains("signs with"));
        assert!(gaps_full(&model.replace("true", "false"), "", &top)[0].contains("signs with"));
        // A keystore inside the project never counts as the default, even when user.home is the project.
        let local = r#"{"android":{"standardDebugCredentials":true},"effective":{"signing":{"file":"ROOT/app/debug.keystore","alias":"AndroidDebugKey"}}}"#;
        assert!(gaps_full(local, "", &top)[0].contains("signs with"));
        assert!(gaps_full(local, "", r#"{"userHome":"ROOT"}"#)[0].contains("signs with"));
    }
    #[test]
    fn unreadable_build_config_inputs_never_match_an_empty_string() {
        let model = r#"{"android":{"features":{"buildConfig":true}},"effective":{"buildConfigFields":{"FIELD":["String","\"\""]}}}"#;
        for value in [r#"{ localProperty "missing" }"#, "{ git :branch }", "{ git :revision, short 8 }"] {
            let result = gaps_with(model, &format!("buildConfig [FIELD: {value}]"));
            assert_eq!(result.len(), 1, "{result:?}");
            assert!(result[0].ends_with("BuildConfig are not the same in Gradle and in the build files: FIELD"));
        }
        assert!(gaps_with(model, r#"buildConfig [FIELD: ""]"#).is_empty());
    }
    #[test]
    fn import_rejects_unresolved_device_helpers() {
        for dep in [r#"{"lib":"androidx.test:orchestrator:1.5.0"}"#, r#"{"module":":other"}"#,
                    r#"{"files":null}"#, r#"{"files":["ROOT/app/missing.apk"]}"#,
                    r#"{"files":["ROOT/app/build/outputs/debug.apk"]}"#, r#"{"files":["ROOT/shared/res/values/a.xml"]}"#] {
            let change = format!(r#"{{"declared":{{"androidTestUtil":[{dep}]}}}}"#);
            assert!(gaps(&change).iter().any(|g| g.contains("androidTestUtil")), "{dep}");
        }
    }

    #[test]
    fn orchestrator_keeps_advisory_while_regular_maven_and_project_helpers_do_not() {
        let d = std::env::temp_dir().join(format!("kiln-gaps-helpers-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("helper/kiln.xdl", "androidApplication {\n  applicationId \"a.helper\"\n  namespace \"a.helper\"\n}\n");
        let check_advice = |helpers: &str| {
            w("app/kiln.xdl", &format!("androidApplication {{\n  applicationId \"a.app\"\n  namespace \"a.app\"\n  testing {{ device {{ helpers [{helpers}] }} }}\n}}\n"));
            let p = kiln_xdl::load(&d, &[]).unwrap();
            let model = serde_json::json!({"root": d.to_str().unwrap(), "modules": []});
            find(&model, &p, &Lock::default()).1
        };
        assert!(check_advice(r#""com.example:helper:1.0", :projects.helper"#).is_empty());
        let adv = check_advice(r#""androidx.test:orchestrator:1.5.0""#);
        assert_eq!(adv.len(), 1);
        assert!(adv[0].starts_with("androidTestUtil"), "{adv:?}");
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn standalone_android_test_module_gaps_are_checked() {
        let d = std::env::temp_dir().join(format!("kiln-gaps-standalone-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("app/kiln.xdl", "androidApplication {\n  applicationId \"a.app\"\n  namespace \"a.app\"\n}\n");
        w("bench/kiln.xdl", "androidTest {\n  app :projects.app\n  namespace \"a.bench\"\n  targetSdk 36\n  testing { device { runner \"androidx.test.runner.AndroidJUnitRunner\" } }\n}\n");
        let p = kiln_xdl::load(&d, &[]).unwrap();
        let mut m = serde_json::json!({"root": d.to_str().unwrap(), "modules": [{
            "path": ":bench", "kind": "androidTest", "dir": "bench", "variant": "debug", "plugins": [], "declared": {},
            "android": {"namespace": "a.bench", "compileSdk": 36, "minSdk": 24, "targetSdk": 36, "desugar": false,
                "targetProjectPath": ":app", "features": {}, "sourceSets": {},
                "tests": {"runner": "androidx.test.runner.AndroidJUnitRunner"}},
            "effective": {"applicationId": "a.bench", "minSdk": 24, "targetSdk": 36, "sets": ["main", "debug"],
                "signing": {"file": kiln_android::sign::default_debug_keystore().unwrap().to_str().unwrap()},
                "device": {"runner": "androidx.test.runner.AndroidJUnitRunner", "runnerArguments": {}}}
        }]});
        let baseline = find(&m, &p, &Lock::default()).0.join("\n");
        for field in ["selfInstrumenting", "applicationId", "targetSdk", "targetProjectPath", "runner"] {
            assert!(!baseline.contains(field), "unexpected {field} in {baseline}");
        }
        m["modules"][0]["android"]["selfInstrumenting"] = serde_json::json!(true);
        assert!(find(&m, &p, &Lock::default()).0.iter().any(|g| g.contains("selfInstrumenting")));
        m["modules"][0]["android"]["selfInstrumenting"] = serde_json::json!(false);
        m["modules"][0]["effective"]["applicationId"] = serde_json::json!("a.other");
        assert!(find(&m, &p, &Lock::default()).0.iter().any(|g| g.contains("applicationId")));
        m["modules"][0]["effective"]["applicationId"] = serde_json::json!("a.bench");
        m["modules"][0]["effective"]["targetSdk"] = serde_json::json!(35);
        assert!(find(&m, &p, &Lock::default()).0.iter().any(|g| g.contains("targetSdk")));
        crate::files::remove(&d).unwrap();
    }
    #[test] fn nothing_is_dropped_in_silence() {
        assert!(gaps("{}").is_empty(), "{:?}", gaps("{}"));
        for (change, word) in [(r#"{"effective":{"applicationId":"a.pro"}}"#, "applicationId"), (r#"{"effective":{"versionName":"9"}}"#, "versionName"), (r#"{"effective":{"minSdk":28}}"#, "minSdk"), (r#"{"effective":{"signing":{"file":"/x/team.jks"}}}"#, "signs"), (r#"{"effective":{"native":["/x/CMakeLists.txt"]}}"#, "CMake"), (r#"{"effective":{"abiFilters":["arm64-v8a"]}}"#, "abiFilters"),
            (r#"{"effective":{"noCompress":["onnx"]}}"#, "noCompress"), (r#"{"effective":{"parts":[":maps"]}}"#, "delivers separately are not supported: :maps"), (r#"{"effective":{"placeholders":["key"]}}"#, "placeholders"), (r#"{"effective":{"resValues":["key"]}}"#, "resValues"), (r#"{"android":{"features":{"viewBinding":true}}}"#, "viewBinding"), (r#"{"android":{"features":{"buildConfig":true}}}"#, "BuildConfig"), (r#"{"android":{"sourceSets":{"main":{"res":["ROOT/shared/res"]}}}}"#, "shared/res"),
            (r#"{"plugins":["com.acme.MagicPlugin_Decorated"]}"#, "MagicPlugin"), (r#"{"declared":{"kapt":[{"lib":"a:b:1"}]}}"#, "kapt"), (r#"{"agp":"8.0.0"}"#, "8.0.0")] { let g = gaps(change); assert!(g.len() == 1 && g[0].contains(word), "{change}: {g:?}"); }
    }
    #[test]
    fn compare_settings_without_printing_their_values() {
        for (change, name) in [
            (r#"{"conflictingSubstitutions":true}"#, "different targets"),
            (r#"{"declared":{"implementation":[{"lib":"a:b:1","unsupportedArtifacts":true}]}}"#, "artifact selection"),
            (r#"{"variantSources":{"assets":["ROOT/app/build/generated/extra"]}}"#, "generated/extra"),
            (r#"{"extraWork":["added actions on :app:compileDebugKotlin"]}"#, "compileDebugKotlin"),
            (r#"{"extraWork":["task :app:rewrite wired to :app:dexBuilderDebug"]}"#, ":app:rewrite"),
            (r#"{"effective":{"device":{"runnerArguments":{"key":{"value":"PRIVATE"}}}}}"#, "testInstrumentationRunnerArguments"),
            (r#"{"effective":{"device":{"testApplicationId":"PRIVATE"}}}"#, "testApplicationId"),
            (r#"{"android":{"tests":{"testNamespace":"PRIVATE"}}}"#, "testNamespace"),
            (r#"{"android":{"tests":{"runnerArguments":true}}}"#, "testInstrumentationRunnerArguments"),
            (r#"{"android":{"tests":{"customTestId":true}}}"#, "testApplicationId"),
            (r#"{"android":{"tests":{"customNamespace":true}}}"#, "testNamespace"),
            (r#"{"android":{"tests":{"runner":"PRIVATE"}}}"#, "testInstrumentationRunner"),
            (r#"{"android":{"lint":{"baseline":"PRIVATE"}}}"#, "lint baseline"),
            (r#"{"plugins":["ConventionPlugin_Decorated"]}"#, "ConventionPlugin"),
            (r#"{"plugins":["com.android.custom.Extra"]}"#, "Extra"),
            (r#"{"android":{"compileSdk":35}}"#, "compileSdk"),
            (r#"{"android":{"keep":["ROOT/app/keep.pro"]}}"#, "keepRules"),
            (r#"{"android":{"buildTypes":[{"name":"debug","shrink":true}]}}"#, "shrinkResources"),
            (r#"{"android":{"packaging":{"jniExcludes":["**/a.so"]}}}"#, "jniExcludes"),
            (r#"{"effective":{"minify":true}}"#, "minify"),
            (r#"{"effective":{"resourceValues":{"string/label":{"value":"PRIVATE"}}}}"#, "string/label"),
            (r#"{"effective":{"resValues":["string/label"]}}"#, "resValues"),
            (r#"{"effective":{"placeholderValues":{"host":"PRIVATE"}}}"#, "host"),
            (r#"{"effective":{"signing":{"alias":"PRIVATE","schemes":[null,false]}}}"#, "alias"),
            (r#"{"tasks":{"java":{"args":["PRIVATE"]}}}"#, "compiler arguments"),
            (r#"{"tasks":{"kotlin":{"progressive":true}}}"#, "progressive"),
            (r#"{"plugins":["custom.ParcelizeSubplugin_Decorated"]}"#, "ParcelizeSubplugin"),
            (r#"{"tasks":{"kotlin":{"pluginJars":["PRIVATE/annotations-13.0.jar"]}}}"#, "Kotlin compiler plugins"),
            (r#"{"tasks":{"kotlin":{"pluginJars":null}}}"#, "Kotlin compiler plugins"),
            (r#"{"tasks":{"kotlin":{"free":["-Xplugin=PRIVATE"]}}}"#, "Kotlin compiler plugins"),
            (r#"{"testRun":{"environmentChanged":true}}"#, "environmentChanged"),
            (r#"{"testRun":{"filters":true}}"#, "filters"),
            (r#"{"testRun":{"categories":true}}"#, "categories"),
            (r#"{"testRun":{"engines":true}}"#, "engines"),
            (r#"{"testRun":{"includeTests":["PRIVATE"]}}"#, "test includeTests"),
            (r#"{"testRun":{"excludeTests":["PRIVATE"]}}"#, "test excludeTests"),
            (r#"{"testRun":{"includeTags":["PRIVATE"]}}"#, "test includeTags"),
            (r#"{"testRun":{"excludeTags":["PRIVATE"]}}"#, "test excludeTags"),
            (r#"{"testRun":{"includeCategories":["PRIVATE"]}}"#, "test includeCategories"),
            (r#"{"testRun":{"excludeCategories":["PRIVATE"]}}"#, "test excludeCategories"),
            (r#"{"testFixtures":true}"#, "testFixtures"),
            (r#"{"testFixtures":true,"testFixturesResources":true}"#, "testFixtures androidResources"),
            (r#"{"testRun":{"forkEvery":10}}"#, "forkEvery"),
        ] {
            let r = gaps(change).join("\n");
            assert!(r.contains(name) && !r.contains("PRIVATE"), "{change}: {r}");
        }
    }

    #[test]
    fn declarative_generated_assets_are_verified_strictly() {
        let d = std::env::temp_dir().join(format!("kiln-gaps-assets-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/patches/a.json", "{}");
        let base_xdl = |extra: &str| format!(
            "androidApplication {{\n  applicationId \"a.b\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.b\"\n  compileSdk 36\n  minSdk 24\n  java 11\n{extra}}}\n"
        );
        let dest = d.join("app/build/generated/assets/configPatches");
        let src = d.join("app/patches/a.json");
        let model = |extra_work: Vec<&str>, include_verified: bool| {
            let mut m = serde_json::json!({
                "root": d.to_str().unwrap(),
                "modules": [{
                    "path": ":app",
                    "variant": "debug",
                    "agp": "9.3.2",
                    "plugins": [],
                    "declared": {},
                    "extraWork": extra_work,
                    "android": {"features": {}, "sourceSets": {"main": {"assets": [dest.to_str().unwrap()]}}},
                    "variantSources": {"assets": [dest.to_str().unwrap()]},
                    "effective": {"applicationId": "a.b", "versionCode": 1, "versionName": "1", "minSdk": 24, "sets": ["main", "debug"], "signing": {"file": kiln_android::sign::default_debug_keystore().unwrap().to_str().unwrap()}}
                }]
            });
            if include_verified {
                m["modules"][0]["generatedAssets"] = serde_json::json!([{
                    "name": "copyConfigPatches",
                    "dest": dest.to_str().unwrap(),
                    "from": [src.to_str().unwrap()],
                    "into": "",
                    "include": [],
                    "exclude": [],
                    "flatten": false
                }]);
            }
            m
        };

        // Verified declarative Copy matching kiln.xdl passes with zero gaps.
        w("app/kiln.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/a.json\"] }]\n"));
        let p = kiln_xdl::load(&d, &[]).unwrap();
        assert!(find(&model(vec![], true), &p, &Lock::default()).0.is_empty());

        // Mismatched source path in kiln.xdl is rejected.
        w("app/kiln.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/other.json\"] }]\n"));
        let p = kiln_xdl::load(&d, &[]).unwrap();
        let g = find(&model(vec![], true), &p, &Lock::default()).0;
        assert!(g.iter().any(|x| x.contains("generatedAssets differ or cannot be verified: copyConfigPatches")), "{g:?}");

        // Unverified imperative task stays blocked even if kiln.xdl declares generatedAssets.
        w("app/kiln.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/a.json\"] }]\n"));
        let p = kiln_xdl::load(&d, &[]).unwrap();
        let g = find(&model(vec!["added actions on :app:copyConfigPatches"], false), &p, &Lock::default()).0;
        assert!(g.iter().any(|x| x.contains("added actions on :app:copyConfigPatches")), "{g:?}");
        assert!(g.iter().any(|x| x.contains("Gradle adds a source or generated directory")), "{g:?}");

        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn standalone_android_test_release_with_standard_debug_key_matches_and_rejects_mismatched_alias() {
        let d = std::env::temp_dir().join(format!("kiln-gaps-bench-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("kiln.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/kiln.xdl", "androidApplication {\n  applicationId \"a.app\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.app\"\n  compileSdk 36\n  minSdk 24\n  java 11\n}\n");
        w("bench/kiln.xdl", "androidTest {\n  app :projects.app\n  selfInstrumenting true\n  namespace \"a.bench\"\n  compileSdk 36\n  minSdk 26\n  targetSdk 36\n  java 11\n  buildTypes [release: { signing :debug }]\n}\n");
        let p = kiln_xdl::load(&d, &[]).unwrap();
        let debug_ks = kiln_android::sign::default_debug_keystore().unwrap();
        let make_model = |alias: &str| serde_json::json!({
            "root": d.to_str().unwrap(),
            "modules": [{
                "path": ":bench",
                "dir": "bench",
                "variant": "release",
                "plugins": [],
                "declared": {},
                "android": {
                    "namespace": "a.bench",
                    "compileSdk": 36,
                    "minSdk": 26,
                    "targetSdk": 36,
                    "desugar": false,
                    "targetProjectPath": ":app",
                    "selfInstrumenting": true,
                    "standardDebugCredentials": true,
                    "features": {},
                    "sourceSets": {},
                    "buildTypes": [{"name": "release", "debuggable": false, "minify": false, "signing": "debugKey"}]
                },
                "effective": {
                    "applicationId": "a.bench",
                    "minSdk": 26,
                    "targetSdk": 36,
                    "sets": ["main", "release"],
                    "signing": {"file": debug_ks.to_str().unwrap(), "alias": alias}
                }
            }]
        });
        let ok = find(&make_model("androiddebugkey"), &p, &Lock::default()).0;
        assert!(ok.is_empty(), "{ok:?}");
        let bad = find(&make_model("releaseKey"), &p, &Lock::default()).0;
        assert!(bad.iter().any(|x| x.contains("signing key alias differs or cannot be read")), "{bad:?}");
        crate::files::remove(&d).unwrap();
    }
}
