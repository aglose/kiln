//! Where Tandoor would build something else than Gradle, as far as Gradle's own model shows it.
//!
//! Tandoor does not have a word for everything Android's plugin can do. That is no harm as long as nobody finds out from a wrong app: `tandoor import` lists every such place.
use crate::{compile::constant, files, lock::Lock};
use tandoor_xdl::convert::{NATIVE, STATIC_TOOLS};
use tandoor_xdl::project::{Features, KeepRules, Module, ModuleKind, On, Project, Variant};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, path::Path};

// Reviewed JARs only. The model emits the corresponding fingerprint only
// for a registered, inactive root tool with supported settings. Keep the
// usual diagnostics for other releases, old models and same-named plugins.
const FULLADLE: &str = "cec038896c0b27ed47885c7cc1fdde830985290f2ae41182fbd9f869ce6a88db";
const REFRESH_CORE: &str = "e9b3dab3f7558414588bf0f3cebd8dbf5446bcc1923af14d1a9aa5660de49cd9";
const REFRESH_SETTINGS: &str = "a1a31c5781ef1665356730c4a4957ae04fc0b0e9576e250599ee3e481aa93262";

// Match the complete implementation class and the bytes of its own JAR.
// The importer withholds these hashes when the selected build uses a tool
// or Kover could instrument the tests. Old models have no such evidence.
fn separate_tool(class: &str) -> Option<(&'static str, &'static str)> {
    Some(match class {
        "dev.detekt.gradle.plugin.DetektBasePlugin" | "dev.detekt.gradle.plugin.DetektPlugin" =>
            ("8bb0b04b5c8c7efaa65faeda1b989c3e7c3fc45c3f78c41b7896e8efc7eceabd",
             "Detekt 2.0.0-alpha.8 runs separately. Keep Gradle for static analysis."),
        "org.jlleitschuh.gradle.ktlint.KtlintBasePlugin" | "org.jlleitschuh.gradle.ktlint.KtlintPlugin" =>
            ("a2d27728445a0605c772387d907494397951b3b4bc5bb6ad436361e9aea6ca79",
             "ktlint-gradle 15.0.1 runs separately. Keep Gradle for style checks and formatting."),
        "org.owasp.dependencycheck.gradle.DependencyCheckPlugin" =>
            ("c752bf955698fa860301742be19e754a3d1f6dc0a69d70822f9de00773a6bc1f",
             "Dependency-Check 13.0.0 runs separately. Keep Gradle for dependency audits."),
        "com.savvasdalkitsis.module.deps.graph.ModuleDependencyGraphPlugin" =>
            ("6c5981cc5d1d1cb10fe874884d15a267e105b73b35132b68f0bdb48f60d1cae4",
             "Module Dependency Graph 0.12 runs separately. Keep Gradle for graph reports."),
        "com.google.firebase.appdistribution.gradle.AppDistributionPlugin" =>
            ("52e91e9d87cef96d9b75f6c440b1122a3ce0fe10a72c9bc61c0f5784c54cb8d8",
             "Firebase App Distribution 5.3.1 runs separately. Keep Gradle for distribution."),
        tandoor_xdl::paparazzi::KOVER_PLUGIN =>
            (tandoor_xdl::paparazzi::KOVER_JAR,
             "Kover 0.9.11 instrumentation was disabled at import. Keep Gradle for coverage."),
        "com.skydoves.compose.stability.gradle.StabilityAnalyzerGradlePlugin" =>
            ("93b9df0e8500eb929d725869fff9be993e34e4eed8bd8a2fee64dce6408b029c",
             "Compose Stability Analyzer 0.15.0 runs separately. Keep Gradle for stabilityCheck and stabilityDump."),
        "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin" =>
            ("b9555001f2dc3a0ba579a9b4cd2043e1e40f474afdb598f542b538c74be26f23",
             "Compose Hot Reload 1.2.0 runs separately. Keep Gradle for hot reload sessions."),
        _ => return None,
    })
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// Gradle applies its built-in Kotlin DSL plugin to every project with a `.gradle.kts` script.
// Its distribution JAR hash varies by Gradle release, so `model.init.gradle` verifies that the
// class comes from `<gradleHomeDir>/lib/plugins/gradle-kotlin-dsl-provider-plugins-<ver>.jar`
// and that `kotlinDslAccessorsReport` is not wired into the selected build before recording its
// SHA-256 in `inactiveTools`.
fn gradle_kotlin_dsl_plugin(class: &str) -> Option<&'static str> {
    match class {
        "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptBasePlugin"
        | "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptBasePlugin_Decorated"
        | "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptRootPlugin"
        | "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptRootPlugin_Decorated" =>
            Some("Gradle supplies the Kotlin DSL accessors report separately."),
        _ => None,
    }
}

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

// Element X 608f229d, Gradle 9.9.4. The precompiled scripts and their
// helpers share one JAR. They configure ordinary Android/JVM, Compose,
// dependency and test settings. Verify those separately as for other builds.
use tandoor_xdl::paparazzi::ELEMENT_JAR;
const ELEMENT_COMMON: &str = "Io_element_androidCommonPlugin";
fn element_convention(model: &Value, class: &str) -> bool {
    let evidence = &model["elementConventions"];
    if evidence[class] != ELEMENT_JAR || evidence[ELEMENT_COMMON] != ELEMENT_JAR ||
        !words(&model["plugins"]).contains(&ELEMENT_COMMON) { return false; }
    match class {
        ELEMENT_COMMON => true,
        "Io_element_androidRootPlugin" => model["variant"] == "fdroidDebug" && model["gradle"] == "9.9.4",
        "Io_element_androidComposeApplicationPlugin" => model["kind"] == "androidApplication",
        "Io_element_androidComposeLibraryPlugin" | "Io_element_androidLibraryPlugin" => model["kind"] == "androidLibrary",
        "Io_element_jvmLibraryPlugin" => model["kind"] == "jvmLibrary",
        _ => false,
    }
}

// Conversion infers features from the short class name. Do not let a
// same-named convention plugin stand in for a compiler integration.
fn unknown_plugins(model: &Value, advice: &mut Vec<String>) -> Vec<String> {
    let mut unknown = tandoor_xdl::convert::unknown_plugins(model);
    for plugin in words(&model["plugins"]) {
        if plugin.starts_with("Io_element_") && element_convention(model, plugin) {
            if let Some(i) = unknown.iter().position(|u| u == plugin) {
                unknown.remove(i);
                let note = "Element X fdroidDebug conventions were imported. Keep Gradle for quality checks, coverage and screenshots.";
                if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
            }
        }
        let Some((package, name)) = plugin.trim_end_matches("_Decorated").rsplit_once('.') else { continue };
        if let Some((hash, note)) = separate_tool(plugin) {
            if model["inactiveTools"][plugin] == hash {
                if let Some(i) = unknown.iter().position(|u| u == name) {
                    unknown.remove(i);
                    if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
                }
            }
        } else if let Some(note) = gradle_kotlin_dsl_plugin(plugin) {
            if model["inactiveTools"][plugin].as_str().is_some_and(is_sha256) {
                if let Some(i) = unknown.iter().position(|u| u == name) {
                    unknown.remove(i);
                    if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
                }
            }
        }
        let expected = match name {
            "ComposeCompilerGradleSubplugin" => "org.jetbrains.kotlin.compose.compiler.gradle",
            "SerializationGradleSubplugin" => "org.jetbrains.kotlinx.serialization.gradle",
            "ParcelizeSubplugin" => "org.jetbrains.kotlin.gradle.internal",
            "MetroGradleSubplugin" => "dev.zacsweers.metro.gradle",
            "Kapt3GradleSubplugin" => "org.jetbrains.kotlin.gradle.internal",
            "KspGradleSubplugin" => "com.google.devtools.ksp.gradle",
            "ScriptingKotlinGradleSubplugin" | "ScriptingGradleSubplugin" => "org.jetbrains.kotlin.gradle.scripting.internal",
            _ => continue,
        };
        if package != expected { unknown.push(name.into()); }
    }
    unknown
}

fn root_plugins(model: &Value) -> (Vec<String>, Vec<String>) {
    let mut advice = vec![];
    let mut unknown = unknown_plugins(model, &mut advice);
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
    let module = p.module(path);
    let mut asked = BTreeMap::new();
    for (class, tool) in STATIC_TOOLS {
        if !plugins.iter().any(|c| c.trim_end_matches("_Decorated") == class) { continue; }
        let name = class.rsplit('.').next().unwrap();
        let declared = module.is_some_and(|m| match tool {
            "ktlint" => m.features.ktlint.is_some(),
            "detekt" => m.features.detekt.is_some(),
            _ => false,
        });
        if !declared && !unknown.iter().any(|u| u == name) { continue; }
        let why = asked.entry(tool).or_insert_with(|| crate::style::as_gradle(p, module, tool, &x["staticTools"][tool]).err());
        if why.is_none() { if let Some(i) = unknown.iter().position(|u| u == name) { unknown.remove(i); } }
    }
    let path = if path == ":" { "the root project" } else { path };
    advice.extend(asked.into_iter().filter_map(|(tool, why)| Some(format!("{path}: keep Gradle's {tool}, since Tandoor does not check the same: {}", why?))));
}

pub fn find(model: &Value, p: &Project, lock: &Lock) -> (Vec<String>, Vec<String>) {
    let mut out = vec![]; let root = model["root"].as_str().unwrap_or(""); let mut plugins: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for name in words(&model["unverifiedFilters"]) {
        out.push(format!("Tandoor cannot verify the content filters of repository {name}"));
    }
    for name in words(&model["unverifiedIvy"]) {
        out.push(format!("Tandoor cannot verify the layout of Ivy repository {name}"));
    }
    let mut jars = CompilerJars { lock, known: BTreeMap::new(), cache: files::Store::open().gradle };
    let (mut unknown, mut advice) = root_plugins(model);
    let mut tools = vec![]; static_tools(model, ":", p, &mut unknown, &mut tools);
    // A helper dependency alone says nothing about Gradle's execution mode.
    if p.modules.iter().any(|m| !m.testing.orchestrator && crate::instrument::declares_orchestrator(m)) {
        advice.push("androidTestUtil declares Android Test Orchestrator. To request isolation explicitly, use device-test --orchestrator with the supported application runner and helper versions.".into());
    }
    for u in unknown { plugins.entry(u).or_default().push(":"); }
    // Gradle may no longer have the application, and then a library answers for the version of the Android plugin.
    let has_app = model["modules"].as_array().into_iter().flatten().filter_map(|x| p.module(x["path"].as_str()?)).any(|m| m.kind == ModuleKind::AndroidApplication);
    // Traversal records a prerequisite on the first module that reached it.
    // Only cover the exact compile edge of a verified, matching generator.
    let mut generators: BTreeSet<_> = model["modules"].as_array().into_iter().flatten().filter_map(|x| {
        let path = x["path"].as_str()?;
        let sql = tandoor_xdl::sqldelight::model(x)?;
        if p.module(path)?.features.sql_delight.as_ref()? != &sql { return None; }
        let v = tandoor_xdl::project::upper(x["variant"].as_str()?);
        Some(format!("task {path}:generate{v}{}Interface wired to {path}:compile{v}Kotlin", sql.database))
    }).collect();
    // A consuming app may reach a dependency's resource tasks first. Match
    // the producer and consumer paths exactly, wherever Gradle reported them.
    let about_modules: BTreeSet<_> = model["modules"].as_array().into_iter().flatten().filter_map(|x| {
        let path = x["path"].as_str()?;
        let (key, rows) = crate::aboutlibraries::metadata(x, p.module(path)?, lock, &p.root)?;
        if lock.list(&key) != rows { return None; }
        generators.extend(crate::aboutlibraries::edges(path, x["aboutLibraries"]["taskVariant"].as_str()?));
        Some(path)
    }).collect();
    let mut checked_agp = false;
    for x in model["modules"].as_array().into_iter().flatten() {
        let path = x["path"].as_str().unwrap_or("");
        let licensee = p.module(path).and_then(|m| crate::licensee::metadata(x, m, lock))
            .is_some_and(|(key, rows)| lock.list(&key) == rows);
        if licensee {
            let note = "Licensee 1.14.1 validated the locked metadata at import. Reimport to change dependencies, license policy or variant.";
            if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
        }
        let about_libs = about_modules.contains(path);
        if about_libs {
            let note = "AboutLibraries 15.3.0 collected the locked library index at import, including any license text it downloaded. Reimport to change dependencies, definitions, license policy or variant.";
            if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
        }
        if path != ":" {
            let mut unknown = unknown_plugins(x, &mut advice);
            if words(&x["plugins"]).contains(&tandoor_xdl::paparazzi::PLUGIN) {
                if let Err(why) = tandoor_xdl::paparazzi::importable(x) {
                    if let Some(v) = x["variant"].as_str().filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric())) {
                        let v = tandoor_xdl::project::upper(v);
                        if x["paparazziResources"] == format!("preparePaparazzi{v}Resources") {
                            if let Some(i) = unknown.iter().position(|s| s == "PaparazziPlugin") {
                                unknown.remove(i);
                                out.push(format!("{path}: test{v}UnitTest requires preparePaparazzi{v}Resources, and Tandoor cannot reproduce this use of Paparazzi, even with screenshot classes excluded: {why}"));
                            }
                        }
                    }
                } else {
                    let note = "Paparazzi 2.0.0-alpha05.1 renders in unit tests. Keep Gradle to record and verify snapshots and for Paparazzi's part of Gradle's test report.";
                    if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
                }
            }
            if licensee {
                if let Some(i) = unknown.iter().position(|s| s == "LicenseePlugin") { unknown.remove(i); }
            }
            if about_libs {
                for class in crate::aboutlibraries::PLUGINS {
                    if words(&x["plugins"]).contains(&class) {
                        let name = class.rsplit('.').next().unwrap();
                        if let Some(i) = unknown.iter().position(|s| s == name) { unknown.remove(i); }
                    }
                }
            }
            static_tools(x, path, p, &mut unknown, &mut tools);
            for u in unknown { plugins.entry(u).or_default().push(path); }
        } else if licensee {
            if let Some(mods) = plugins.get_mut("LicenseePlugin") {
                mods.retain(|p| *p != ":");
                if mods.is_empty() { plugins.remove("LicenseePlugin"); }
            }
        }
        let Some(m) = p.module(path) else { if x["kind"] != "none" { out.push(format!("{path}: module is missing from the build files")); } continue };
        let mut l = vec![];
        if m.android.as_ref().is_some_and(|a| a.licensee_asset.is_some()) && !licensee {
            l.push("Licensee asset metadata could not be verified".into());
        }
        if m.android.as_ref().is_some_and(|a| a.about_libraries_resource.is_some()) && !about_libs {
            l.push("AboutLibraries resource metadata could not be verified".into());
        }
        let licensee_edges = licensee.then(|| crate::licensee::edges(path, x["variant"].as_str().unwrap()));
        let google_edges = verified_google_services(x, m).map(|v| {
            [format!("extractDeepLinks{v}"), format!("map{v}SourceSetPaths"),
             format!("merge{v}Resources"), format!("package{v}Resources")]
                .map(|task| format!("task {path}:process{v}GoogleServices wired to {path}:{task}"))
        });
        for work in words(&x["extraWork"]) {
            if google_edges.as_ref().is_some_and(|edges| edges.iter().any(|e| e == work)) { continue; }
            if licensee_edges.as_ref().is_some_and(|edges| edges.iter().any(|e| e == work)) { continue; }
            if !generators.contains(work) { l.push(format!("Tandoor cannot verify Gradle's {work}")); }
        }
        if m.features.compiler_plugins.iter().any(|plugin| plugin.tests_only) {
            l.push("Gradle test-only compiler plugin scope could not be verified".into());
        }
        if x["kind"] == "kmpLibrary" {
            if tandoor_xdl::convert::hot_reload_argument(x) {
                let note = "Compose Hot Reload makes Gradle annotate composables with generated function keys. Tandoor leaves them out.";
                if !advice.iter().any(|a| a == note) { advice.push(note.into()); }
            }
            kmp(x, m, p, root, &mut l);
        } else {
            settings(x, m, p, root, &mut jars, &mut l);
            module(x, m, p, root, model["userHome"].as_str().map(Path::new), &mut l);
        }
        out.extend(l.into_iter().map(|g| format!("{path}: {g}")));
        let plugin = p.android_plugin.version();
        let agp_owner = if has_app { m.kind == ModuleKind::AndroidApplication } else { m.android.is_some() && !checked_agp };
        if let Some(v) = x["agp"].as_str().filter(|v| *v != plugin && agp_owner) {
            checked_agp = true;
            out.push(format!("Tandoor follows version {plugin} of the Android plugin, and the project uses {v}"));
        }
    }
    out.extend(plugins.into_iter().map(|(n, m)| format!("the plugin {n} ({}): Tandoor does not know what it does", m.join(", ")))); advice.extend(crate::moving::together(&tools)); (out, advice)
}
fn words(v: &Value) -> Vec<&str> { v.as_array().into_iter().flatten().filter_map(Value::as_str).collect() }

/// Only a complete, matching declarative task can account for a generated
/// assets folder. Extra Gradle actions and task wiring are checked separately.
fn verified_asset_dirs(x: &Value, m: &Module, p: &Project, base: &Path, out: &mut Vec<String>) -> BTreeSet<std::path::PathBuf> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CopyTask {
        name: String,
        dest: String,
        from: Vec<String>,
        into: String,
        include: Vec<String>,
        exclude: Vec<String>,
        flatten: bool,
        #[serde(default, rename = "fromProperty")]
        from_property: Option<String>,
    }
    let mut covered = BTreeSet::new();
    let Some(a) = &m.android else { return covered };
    let Some(v) = m.variants().into_iter().find(|v| x["variant"] == v.name) else { return covered };
    let mut rules = a.generated_assets_for(&v);
    let mut unmatched = BTreeSet::new();
    let main = words(&x["android"]["sourceSets"]["main"]["assets"]);
    if let Some(entries) = x.get("generatedAssets") {
        let Ok(tasks) = serde_json::from_value::<Vec<CopyTask>>(entries.clone()) else {
            out.push("generatedAssets cannot be verified from Gradle's model".into());
            return covered;
        };
        for mut task in tasks {
            let name = task.name;
            let dest = files::plain(Path::new(&task.dest));
            let matches = rules.remove(name.as_str()).is_some_and(|rule| {
                // The same files now can be another selection after the property changes.
                if rule.from_property != task.from_property {
                    return false;
                }
                let Ok(sources) = crate::package::asset_sources(p, m, rule) else { return false };
                let mut include = rule.include.clone();
                let mut exclude = rule.exclude.clone();
                include.sort();
                exclude.sort();
                task.include.sort();
                task.exclude.sort();
                sources.into_iter().eq(task.from.iter().map(|s| files::plain(&base.join(s))))
                    && rule.into == task.into.trim_end_matches('/') && rule.flatten == task.flatten
                    && include == task.include && exclude == task.exclude
            });
            if !matches || !main.iter().any(|d| files::plain(Path::new(d)) == dest) || !covered.insert(dest) {
                unmatched.insert(name);
            }
        }
    }
    unmatched.extend(rules.into_keys().map(String::from));
    if !unmatched.is_empty() {
        out.push(format!("generatedAssets differ or cannot be verified: {}", unmatched.into_iter().collect::<Vec<_>>().join(", ")));
    }
    covered
}

fn verified_google_services(x: &Value, m: &Module) -> Option<&'static str> {
    if m.features.google_services.is_none() || x["kind"] != "androidApplication"
        || !words(&x["plugins"]).contains(&"com.google.gms.googleservices.GoogleServicesPlugin") { return None; }
    match x["variant"].as_str()? {
        "debug" if x["verifiedGoogleServicesDebug"] == true => Some("Debug"),
        "release" if x["verifiedGoogleServicesRelease"] == true => Some("Release"),
        "nonMinifiedRelease" if x["verifiedGoogleServicesNonMinifiedRelease"] == true
            && x["effective"]["buildType"] == "nonMinifiedRelease"
            && x["effective"]["sets"].as_array().is_some_and(|sets|
                sets.len() == 2 && sets[0] == "main" && sets[1] == "nonMinifiedRelease") => {
            let mut types = x["android"]["buildTypes"].as_array()?.iter()
                .filter(|ty| ty["name"] == "nonMinifiedRelease");
            (types.next()?["debuggable"] == false && types.next().is_none()).then_some("NonMinifiedRelease")
        }
        _ => None,
    }
}

fn generated(x: &Value, m: &Module, base: &Path, d: &Path) -> bool {
    let generated = base.join("build/generated");
    // The JVM Compose plugin registers these roots even when no resources
    // are generated. Fail closed on any file or unexpected directory.
    if let Some(app) = &m.features.desktop_application {
        if x["desktopApplication"]["composeResourcesUnused"] == true
            && x["desktopApplication"]["mainClass"] == app.main_class
            && m.features.compose_resources.is_none()
            && tandoor_xdl::convert::compose_desktop_verified(x)
            && ["assembledResources/Main", "kotlin/commonResClass", "kotlin/mainResourceAccessors",
                "kotlin/mainResourceCollectors"].iter().any(|s|
                    d == generated.join("compose/resourceGenerator").join(s))
            && !holds_files(d) { return true; }
    }
    d.starts_with(generated.join("source/buildConfig")) && x["android"]["features"]["buildConfig"] == true
        || d.starts_with(generated.join("data_binding_base_class_source_out")) && (m.features.view_binding.is_some() || m.features.data_binding.is_some())
        || d.starts_with(generated.join("data_binding_trigger")) && m.features.data_binding.is_some()
        || d.starts_with(generated.join("aidl_source_output_dir")) && m.features.aidl
        || ["source/kapt", "source/kaptKotlin"].iter().any(|dir| d.starts_with(generated.join(dir)))
            && x["kaptOptions"].is_object()
        || d.starts_with(generated.join("ksp")) && x["processors"].as_array().is_some_and(|l| !l.is_empty())
        || (d.starts_with(generated.join("ap_generated_sources")) || d.starts_with(generated.join("sources/annotationProcessor")))
            && m.dependencies.iter().any(|d| d.bucket == tandoor_xdl::project::Bucket::AnnotationProcessor)
        || d.starts_with(generated.join("sources/proto")) && m.features.protobuf.is_some()
        || d.starts_with(generated.join("res/google-services")) && m.features.google_services.is_some()
        || x["aboutLibraries"]["taskVariant"].as_str().is_some_and(|tv| d == generated.join("aboutLibraries").join(tv).join("res"))
            && m.android.as_ref().is_some_and(|a| a.about_libraries_resource.is_some())
        || d.starts_with(generated.join("res/localeConfig")) && m.android.as_ref().is_some_and(|a| a.packaging.generate_locale_config)
}

// The resolved test graph can still contain an older transitive copy after a
// direct request disappears from an existing XDL file. Compare declarations in
// both directions in the device source set, not the resolved class path or inherited sets.
fn kmp_device_dependencies(set: &Value, m: &Module, p: &Project, root: &str, out: &mut Vec<String>) {
    use tandoor_xdl::project::{Bucket, Scope};
    for (name, bucket) in [("api", Bucket::Api), ("implementation", Bucket::Implementation),
                          ("compileOnly", Bucket::CompileOnly), ("runtimeOnly", Bucket::RuntimeOnly)] {
        let ours: Vec<_> = m.dependencies.iter().filter(|d| d.scope == Scope::Device && d.bucket == bucket
            && d.source_set.as_deref() == Some("androidDeviceTest")).collect();
        let declared = match set.get(name) {
            None => &[][..],
            Some(Value::Array(deps)) => deps.as_slice(),
            Some(_) => {
                out.push(format!("KMP androidDeviceTest {name} dependency missing or different in XDL"));
                continue;
            }
        };
        let dep_matches = |dep: &Value, d: &tandoor_xdl::project::Dependency| -> bool {
            if d.test_fixtures != (dep["testFixtures"] == true) { return false; }
            if let Some(files) = dep["files"].as_array() {
                return files.iter().any(|f| f.as_str().is_some_and(|path| {
                    let relative = Path::new(path).strip_prefix(root).unwrap_or(Path::new(path));
                    matches!(&d.on, On::File(file) if Path::new(file) == relative)
                }));
            }
            match &d.on {
                On::Module(path) => dep["module"].as_str() == Some(p.module(path).map_or(path.as_str(), Module::project_path)),
                On::Library(lib) | On::Platform(lib) => dep["lib"] == lib.to_string()
                    && (dep["bom"] == true) == matches!(&d.on, On::Platform(_)),
                On::File(_) => false,
            }
        };
        let gradle_covered = declared.iter().all(|dep| {
            if let Some(files) = dep["files"].as_array() {
                return files.iter().all(|f| f.as_str().is_some_and(|path| {
                    let relative = Path::new(path).strip_prefix(root).unwrap_or(Path::new(path));
                    ours.iter().any(|d| d.test_fixtures == (dep["testFixtures"] == true)
                        && matches!(&d.on, On::File(file) if Path::new(file) == relative))
                }));
            }
            ours.iter().any(|d| dep_matches(dep, d))
        });
        let xdl_covered = ours.iter().all(|d| declared.iter().any(|dep| dep_matches(dep, d)));
        if !gradle_covered || !xdl_covered {
            out.push(format!("KMP androidDeviceTest {name} dependency missing or different in XDL"));
        }
    }
}

/// Where the Kotlin arguments of one KMP compilation differ. A model written before Tandoor read them has only what the
/// script says for the whole module. Then `complete` is false, and what the build file says beyond that may be right.
fn kmp_arguments(x: &Value, options: &Value, m: &Module, p: &Project, complete: bool) -> Option<String> {
    let theirs = tandoor_xdl::convert::gradle_kotlin_arguments(x, options);
    let ours = tandoor_xdl::convert::kotlin_arguments(x, m.kotlin.arguments.iter().cloned().chain(m.kotlin.opt_in.iter().map(|o| format!("-opt-in={o}"))));
    // A path or the option of a plugin may be private.
    let shown = |a: &String| match a.split_once('=') { Some((name @ ("-P" | "-Xplugin" | "-Xcompiler-plugin"), _)) => name.to_string(), _ => a.clone() };
    let only = |a: &[String], b: &[String]| a.iter().filter(|x| !b.contains(x)).map(shown).collect::<Vec<_>>();
    let (mut gradle, mut tandoor) = (only(&theirs, &ours), only(&ours, &theirs));
    let strict = m.kotlin.warnings_as_errors.as_ref().map_or(Ok(false), |g| p.outside.switch(g));
    if strict != Ok(options["warningsAsErrors"] == true) {
        if options["warningsAsErrors"] == true { &mut gradle } else { &mut tandoor }.push("warningsAsErrors".into());
    }
    if !complete { tandoor.clear(); }
    let said: Vec<String> = [("Gradle", gradle), ("Tandoor", tandoor)].into_iter().filter(|x| !x.1.is_empty())
        .map(|(who, l)| format!("only {who} has {}", l.join(" "))).collect();
    (!said.is_empty()).then(|| said.join("; "))
}

/// The settings of a Gradle test task, which decide what its tests see and which of them run.
fn test_run(run: &Value, runtime: &Value, t: &tandoor_xdl::project::Testing, of: &str, check: &mut dyn FnMut(&str, bool), out: &mut Vec<String>) {
    if !run.is_object() { return; }
    let mut check = |name: &str, differs: bool| check(&format!("{of}test {name}"), differs);
    for (field, patterns) in [
        ("includeClasses", &t.include_classes), ("excludeClasses", &t.exclude_classes),
        ("includeTests", &t.include_tests), ("excludeTests", &t.exclude_tests),
        ("includeTags", &t.include_tags), ("excludeTags", &t.exclude_tags),
        ("includeCategories", &t.include_categories), ("excludeCategories", &t.exclude_categories),
    ] {
        check(field, words(&run[field]).into_iter().collect::<BTreeSet<_>>() != patterns.iter().map(String::as_str).collect());
    }
    check("heap", run["heap"].as_str().unwrap_or("512m") != t.heap.as_deref().unwrap_or("512m"));
    check("JVM arguments", words(&run["arguments"]).into_iter().filter(|a| !a.starts_with("--add-opens=java.base/java.io=")).ne(t.jvm_arguments.iter().map(String::as_str)));
    let props = run["properties"].as_object();
    check("system properties", props.map_or(0, |p| p.len()) != t.system_properties.len() || t.system_properties.iter().any(|(k,v)| run["properties"][k] != *v));
    // The last two only in newer models: the task's own actions, and settings that name a folder outside the module.
    for name in ["filters", "categories", "engines", "environmentChanged", "addedActions", "foreignPaths"] { check(name, run[name] == true); }
    // The number of parallel forks changes the time only, and often comes from the cores of the machine.
    check("forkEvery", run["forkEvery"].as_u64().unwrap_or(0) != t.fork_every as u64);
    // A KMP model has no such class path. Then the runner says so.
    if run["platform"] == true && (of.is_empty() || runtime.is_array()) && !runtime.as_array().into_iter().flatten().any(|l| l["lib"].as_str().is_some_and(|v| v.starts_with("org.junit.platform:junit-platform-launcher:"))) {
        out.push("JUnit Platform needs junit-platform-launcher on the test runtime class path".into());
    }
}

fn kmp(x: &Value, m: &Module, p: &Project, root: &str, out: &mut Vec<String>) {
    let model = &x["kmp"];
    let parents = match tandoor_xdl::convert::kmp_parents(model) {
        Ok(p) => p,
        Err(e) => { out.push(e); return; }
    };
    out.extend(words(&model["gaps"]).into_iter().map(|g| format!("unsupported {g}")));
    let mut sets = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut target_names = BTreeSet::new();
    let mut ksp_dirs = BTreeSet::new();
    let mut arguments: BTreeMap<String, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    for module in p.modules.iter().filter(|n| !n.is_synthetic()) {
        let Some(k) = module.kotlin.kmp.as_ref().filter(|k| k.project == m.path) else { continue };
        let cfg = &model["targets"][k.target];
        names.insert(k.target);
        target_names.insert(k.target_name.clone());
        sets.extend(k.sets(false));
        sets.extend(k.sets(true));
        if k.device_test {
            kmp_device_dependencies(&model["sourceSets"]["androidDeviceTest"], module, p, root, out);
            match tandoor_xdl::project::Kmp::resolve_device(&parents) {
                Ok(graph) if Some(&graph) == k.device_hierarchy.as_ref() => sets.extend(graph.sets),
                _ => out.push("KMP Android device test source set hierarchy differs".into()),
            }
        }
        if module.dependencies.iter().any(|d| d.bucket == tandoor_xdl::project::Bucket::Ksp) {
            for suffix in ["Main", "Test"] {
                let set = format!("{}{suffix}", k.target_name);
                for language in ["java", "kotlin"] {
                    ksp_dirs.insert((set.clone(), std::path::PathBuf::from(&k.target_name).join(&set).join(language)));
                }
            }
        }
        for test in [false, true] {
            match tandoor_xdl::project::Kmp::resolve_for(k.target, &k.target_name, k.host_test, test, &parents) {
                Ok(h) if h.edges == k.refines(test) && h.sets == k.sets(test) => {}
                Ok(_) => out.push(format!("KMP {} {} source set hierarchy differs", k.target, if test { "test" } else { "main" })),
                Err(e) => out.push(e),
            }
        }
        if !cfg.is_object() { out.push(format!("Gradle has no KMP target {}",k.target)); continue; }
        if let Some(each) = cfg["kotlin"].as_object() {
            for (compilation, options) in each {
                if let Some(why) = kmp_arguments(x, options, module, p, true) {
                    arguments.entry(why).or_default().entry(k.target).or_default().push(compilation);
                }
            }
        } else if let Some(why) = kmp_arguments(x, &model["kotlinOptions"], module, p, false) {
            arguments.entry(why).or_default().entry(k.target).or_default();
        }
        if matches!(k.target, "jvm" | "android") {
            // It is part of the names of internal members, and so of the bytecode.
            let ours = crate::compile::name(module);
            if cfg["moduleName"].as_str().is_some_and(|n| n != ours) {
                out.push(format!("KMP {} Kotlin module name differs", k.target));
            }
        }
        if k.target == "jvm" {
            let mut bad = vec![];
            test_run(&cfg["testRun"], &cfg["testRuntime"], &module.testing, "KMP JVM ", &mut |name, differs| if differs { bad.push(name.to_string()); }, out);
            if !bad.is_empty() { out.push(format!("differs from Gradle: {}", bad.join(", "))); }
            let expected_name = cfg["targetName"].as_str().unwrap_or("jvm");
            if k.target_name != expected_name {
                out.push(format!("KMP JVM target name differs ({} vs {expected_name})", k.target_name));
            }
        }
        if let Some(a) = &module.android {
            if cfg["androidResources"].as_bool().unwrap_or(true) != a.android_resources {
                out.push("KMP Android resource setting differs".into());
            }
            if cfg["hostTest"].as_bool().unwrap_or(false) != k.host_test {
                out.push("KMP Android hostTest setting differs".into());
            }
            if cfg["deviceTest"].as_bool().unwrap_or(false) != k.device_test {
                out.push("KMP Android deviceTest setting differs".into());
            }
            if k.device_test && cfg["deviceRunner"].as_str() != module.testing.runner.as_deref() {
                out.push("KMP Android device test runner differs".into());
            }
            if cfg["namespace"] != a.namespace || cfg["compileSdk"] != a.compile_sdk || cfg["compileSdkMinor"].as_i64().unwrap_or(0) != a.compile_sdk_minor.unwrap_or(0) || cfg["minSdk"] != a.min_sdk {
                out.push("KMP Android namespace or SDK differs".into());
            }
        }
        if cfg["java"].as_i64().is_some_and(|v| v != module.java) { out.push(format!("{} JVM target differs",k.target)); }
        let framework = cfg["framework"]["baseName"].as_str().map(|name| (name.to_owned(),cfg["framework"]["isStatic"] == true));
        if k.framework != framework { out.push(format!("{} framework settings differ", k.target)); }
        if let Some(exports) = cfg["framework"]["export"].as_array() {
            let theirs: Vec<&str> = exports.iter().filter_map(Value::as_str).collect();
            let ours: Vec<String> = k.framework_exports.iter().map(|on| match on {
                On::Module(path) => p.module(path).map_or_else(|| path.clone(), |m| m.project_path().to_string()),
                On::Library(l) => l.to_string(),
                On::Platform(l) => l.to_string(),
                On::File(f) => f.clone(),
            }).collect();
            if theirs.len() != ours.len() || theirs.iter().zip(&ours).any(|(a, b)| a != b) {
                out.push(format!("{} framework exports differ", k.target));
            }
        }
        if let Some(tms) = cfg["testModules"].as_array() {
            let theirs: BTreeSet<&str> = tms.iter().filter_map(Value::as_str).collect();
            let ours: BTreeSet<String> = k.test_modules.iter().map(|path| p.module(path).map_or_else(|| path.clone(), |m| m.project_path().to_string())).collect();
            if theirs.len() != ours.len() || theirs.iter().any(|t| !ours.contains(*t)) {
                out.push(format!("{} testModules differ", k.target));
            }
        }
    }
    for (why, places) in arguments {
        let places: Vec<String> = places.into_iter().map(|(target, l)| if l.is_empty() { target.to_string() } else { format!("{target} ({})", l.join(", ")) }).collect();
        out.push(format!("the Kotlin compiler arguments of {} differ: {why}", places.join(", ")));
    }
    for name in model["targets"].as_object().into_iter().flat_map(|t| t.keys()) {
        if !names.contains(name.as_str()) { out.push(format!("missing KMP target {name}")); }
    }
    if (x["serialization"] == true) != m.features.kotlin_serialization || (x["compose"] == true) != m.features.compose.is_some() {
        out.push("KMP compiler plugins differ".into());
    }
    if model["metro"].is_object() != m.features.metro.is_some()
        || model["metro"]["version"].as_str().is_some_and(|v| m.features.metro.as_ref().is_none_or(|o| o.version != v)) {
        out.push("KMP Metro settings differ".into());
    }
    if model["room"].is_object() != m.features.room.is_some()
        || model["room"]["schemaDirectory"].as_str().is_some_and(|d| m.features.room.as_ref().and_then(|r| r.schema_directory.as_deref()) != Some(d))
        || model["room"]["version"].as_i64().is_some_and(|v| m.features.room.as_ref().is_none_or(|r| r.version != v)) {
        out.push("KMP Room settings differ".into());
    }
    let resources = tandoor_xdl::convert::compose_resources(x);
    let disabled = tandoor_xdl::convert::compose_resources_disabled(x);
    let verified = resources.is_some() && resources == m.features.compose_resources;
    let disabled_ok = disabled && m.features.compose_resources.is_none();
    if !verified && !disabled_ok && (!model["composeResources"].is_null() || m.features.compose_resources.is_some()) {
        out.push("KMP Compose resource settings differ or could not be verified".into());
    }
    if x["versions"]["kotlin"] != p.kotlin_version { out.push("KMP Kotlin version differs".into()); }
    let base_root = if root.is_empty() { p.root.join(&m.dir) } else { files::plain(&Path::new(root).join(&m.dir)) };
    let base_proj = files::plain(&p.root.join(&m.dir));
    let matches_rel = |dir: &Path, rel: &str| {
        let d = files::plain(dir);
        d == files::plain(&base_root.join(rel)) || d == files::plain(&base_proj.join(rel))
    };
    let declared_dir = |set: &str, kind: &str, dir: &Path| {
        m.sources.iter().filter(|s| s.0 == set).flat_map(|s| &s.1)
            .any(|(k, rel)| *k == kind && matches_rel(dir, rel))
    };
    let generated_root = base_root.join("build/generated/compose/resourceGenerator/kotlin");
    let generated_proj = base_proj.join("build/generated/compose/resourceGenerator/kotlin");
    let ksp_root = base_root.join("build/generated/ksp");
    let ksp_proj = base_proj.join("build/generated/ksp");
    for (name,cfg) in model["sourceSets"].as_object().into_iter().flatten() {
        let usual = base_root.join("src").join(name).join("kotlin");
        let usual_proj = base_proj.join("src").join(name).join("kotlin");
        let used = ["api","implementation","compileOnly","runtimeOnly","ksp"].iter().any(|b| cfg[*b].is_array());
        // An inactive Hot Reload compilation belongs to the JVM target
        // only. Never treat an Android dev flavor as a tooling source set.
        let hot_reload = "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin";
        let inactive_dev = model["targets"]["jvm"].is_object()
            && name == &format!("{}Dev", model["targets"]["jvm"]["targetName"].as_str().unwrap_or("jvm"))
            && words(&x["plugins"]).contains(&hot_reload)
            && separate_tool(hot_reload).is_some_and(|(hash, _)| x["inactiveTools"][hot_reload] == hash)
            && words(&cfg["dependsOn"]).is_empty()
            && !holds_files(&usual) && !holds_files(&usual_proj);
        if !sets.contains(name) && !inactive_dev && (used || holds_files(&usual) || holds_files(&usual_proj)) {
            out.push(format!("unsupported KMP source set {name}"));
        }
        for dir in words(&cfg["dirs"]) {
            let dir_path = files::plain(Path::new(dir));
            if matches_rel(&dir_path, &format!("src/{name}/kotlin"))
                || matches_rel(&dir_path, &format!("src/{name}/java"))
                || declared_dir(name, "kotlin", &dir_path) {
                continue;
            }
            // Cover only the outputs verified for this source set, never
            // arbitrary Kotlin under build/generated or another set's output.
            if verified {
                let is_gen = |suffix: &str| dir_path == generated_root.join(suffix) || dir_path == generated_proj.join(suffix);
                if name == "commonMain" && (is_gen("commonResClass") || is_gen("commonMainResourceAccessors")) {
                    continue;
                }
                if (name == "commonMain" || name.strip_suffix("Main").is_some_and(|t| names.contains(t) || target_names.contains(t)))
                    && (is_gen(&format!("{name}ResourceCollectors")) || is_gen(&format!("{name}ResourceAccessors"))) {
                    continue;
                }
            }
            if [&ksp_root, &ksp_proj].iter().any(|base| dir_path.strip_prefix(base).is_ok_and(|rel|
                ksp_dirs.contains(&(name.clone(), rel.to_owned())))) { continue; }
            if holds_files(Path::new(dir)) { out.push(format!("custom KMP source directory {dir}")); }
        }
        for dir in words(&cfg["resourceDirs"]) {
            let dir_path = files::plain(Path::new(dir));
            if matches_rel(&dir_path, &format!("src/{name}/resources")) || declared_dir(name, "resources", &dir_path) {
                continue;
            }
            if let Some(target) = name.strip_suffix("Main").filter(|_| verified) {
                let jvm = &model["targets"]["jvm"];
                if jvm.is_object() && target == jvm["targetName"].as_str().unwrap_or("jvm")
                    && matches_rel(&dir_path, &format!("build/generated/compose/resourceGenerator/assembledResources/{name}")) {
                    continue;
                }
                if matches!(target, "iosArm64" | "iosSimulatorArm64") && model["targets"][target].is_object()
                    && matches_rel(&dir_path, &format!("build/kotlin-multiplatform-resources/aggregated-resources/{target}")) {
                    continue;
                }
            }
            if holds_files(Path::new(dir)) { out.push(format!("custom KMP resource directory {dir}")); }
        }
    }
}

fn module(x: &Value, m: &Module, p: &Project, root: &str, user_home: Option<&Path>, out: &mut Vec<String>) {
    let (a, e) = (&x["android"], &x["effective"]);
    // Folders with sources in places Tandoor does not look at.
    let base = files::plain(&Path::new(root).join(&m.dir));
    let asset_dirs = verified_asset_dirs(x, m, p, &base, out);
    let mut all: Vec<String> = if m.android.is_some() { words(&e["sets"]).into_iter().map(String::from).collect() } else { vec!["main".into()] };
    if x["testFixtures"] == true {
        let tf_sets: Vec<String> = all.iter().enumerate().map(|(i, s)| if i == 0 { "testFixtures".into() } else { format!("testFixtures{}", tandoor_xdl::project::upper(s)) }).collect();
        all.extend(tf_sets);
    }
    if x["pack"]["instant"].is_string() { out.push("instant delivery of an asset pack is not supported".into()); }
    let sets = if m.android.is_some() { &a["sourceSets"] } else { &x["sourceSets"] };
    let mut odd = BTreeSet::new();
    for s in &all { for (kind, dirs) in sets[s.as_str()].as_object().into_iter().flatten() {
        if kind == "manifest" { if let Some(f) = dirs.as_str().filter(|f| Path::new(f).is_file() && Path::new(f) != base.join("src").join(s).join("AndroidManifest.xml")) { odd.insert(f.to_string()); } continue; }
        let usual: Vec<_> = match kind.as_str() { "jni" => vec!["jniLibs"], "java" | "kotlin" => vec!["java", "kotlin"], k => vec![k] }.iter().map(|k| base.join("src").join(s).join(k)).collect();
        for d in words(dirs) { let d = Path::new(d); let k = match kind.as_str() { "jni" => "jniLibs", "java" => "kotlin", k => k }; if m.sources.iter().filter(|x| x.0 == *s).flat_map(|x| &x.1).any(|x| x.0 == k && crate::files::plain(&base.join(&x.1)) == crate::files::plain(d)) { continue; } // Tandoor runs protoc itself.
            if generated(x, m, &base, d) || k == "assets" && asset_dirs.contains(&files::plain(d)) { continue; }
            if !usual.iter().any(|u| u == d) && (d.starts_with(base.join("build")) || holds_files(d)) { odd.insert(d.to_string_lossy().into_owned()); } }
    } }
    // The Variant API adds directories outside sourceSets, often before they exist.
    // Only skip outputs of generators that Tandoor actually runs itself.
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
            if generated(x, m, &base, d) || k == "assets" && asset_dirs.contains(&files::plain(d)) { continue; }
            if k == "res" && verified_google_services(x, m).is_some_and(|v|
                d == base.join(format!("build/generated/res/process{v}GoogleServices"))) { continue; }
            if kind == "kotlin" && m.features.sql_delight.as_ref().is_some_and(|sql| {
                x["variant"].as_str().is_some_and(|v| d == base.join("build/generated/sqldelight/code").join(&sql.database).join(v))
                    && tandoor_xdl::sqldelight::model(x).as_ref() == Some(sql)
            }) { continue; }
            odd.insert(dir.to_string());
        }
    }
    for d in odd { out.push(format!("Gradle adds a source or generated directory that Tandoor does not supply: {}", d.strip_prefix(root).unwrap_or(&d).trim_start_matches('/'))); }
    if x["conflictingSubstitutions"] == true {
        out.push("dependency substitutions have different targets across configurations".into());
    }
    if x["declared"].as_object().into_iter().flat_map(|d| d.values()).filter_map(Value::as_array)
        .flatten().any(|d| d["unsupportedArtifacts"] == true) {
        out.push("unsupported dependency artifact selection".into());
    }
    let declared = |n: &dyn Fn(&str) -> bool| x["declared"].as_object().into_iter().flatten().any(|(c, l)| n(c) && l.as_array().is_some_and(|l| !l.is_empty()));
    let has_kapt = declared(&|c| c.starts_with("kapt")) || x["kaptOptions"].is_object() ||
        words(&x["plugins"]).iter().any(|n| n.ends_with(".Kapt3GradleSubplugin") || n.ends_with(".AndroidKaptPlugin"));
    if has_kapt {
        let opts = &x["kaptOptions"];
        if !opts["arguments"].is_object() || !opts["correctErrorTypes"].is_boolean() || !opts["useBuildCache"].is_boolean()
            || !x["kapt"].is_array() || (x["testCompile"].is_array() && !x["testKapt"].is_array()) {
            out.push("Gradle did not supply the kapt processor path and options".into());
        } else if !x["unsupportedKapt"].as_array().is_some_and(Vec::is_empty)
            || opts.as_object().is_some_and(|o| o.keys().any(|k| !matches!(k.as_str(), "arguments" | "correctErrorTypes" | "useBuildCache"))) {
            let reason = if words(&x["unsupportedKapt"]).contains(&"javacOptions") { "custom javacOptions" }
                else { "options or task overrides" };
            out.push(format!("unsupported kapt {reason}"));
        }
        if x["declared"].as_object().into_iter().flatten()
            .filter(|(c, _)| c.ends_with("AnnotationProcessor") || *c == "annotationProcessor")
            .flat_map(|(_, deps)| deps.as_array().into_iter().flatten())
            .any(|d| a["features"]["dataBinding"] != true || !d["lib"].as_str().is_some_and(|l| l.starts_with("androidx.databinding:databinding-compiler:"))) {
            out.push("kapt changes how Gradle runs annotationProcessor dependencies".into());
        }
    }
    let Some(k) = &m.android else { return }; for f in ["renderScript", "mlModelBinding"] { if a["features"][f] == true { out.push(format!("the build feature {f} is not supported")); } }
    if e.is_null() { return; }
    let abi_split_modeled = a["splits"]["abi"].is_object();
    let density = &a["splits"]["density"];
    let ours = &k.splits.density;
    let values_differ = |name: &str, expected: Value| {
        let model = &density[name];
        *model != expected && !(model.is_null() && expected.as_object().is_some_and(|m| m.is_empty()))
    };
    if (density["enable"] == true) != ours.enable || ours.enable && (
        words(&density["include"]).into_iter().collect::<BTreeSet<_>>() != ours.densities().iter().map(String::as_str).collect()
        || words(&density["compatibleScreens"]) != ours.compatible_screens
        || (density["universalApk"] != false) != ours.universal_apk
        || values_differ("versionNames", serde_json::json!(ours.version_names))
        || values_differ("versionCodeOffsets", serde_json::json!(ours.version_code_offsets))
    ) { out.push("density splits differ for this variant".into()); }
    let unsupported_splits: Vec<&str> = words(&e["splits"]).into_iter().filter(|s| !(*s == "abi" && abi_split_modeled || *s == "density" && density["enable"] == true)).collect();
    if !unsupported_splits.is_empty() {
        out.push(format!("splits are not supported: {}", unsupported_splits.join(", ")));
    }
    let parts = words(&e["parts"]);
    if !parts.is_empty() {
        out.push(format!("parts of an app that the store delivers separately are not supported: {}", parts.iter().map(|x| x.strip_prefix(root).unwrap_or(x)).collect::<Vec<_>>().join(", ")));
    }
    if abi_split_modeled || k.splits.abi.enable {
        let g_abi = &a["splits"]["abi"];
        let g_on = g_abi["enable"] == true;
        let g_abis: BTreeSet<&str> = if g_on { words(&g_abi["include"]).into_iter().collect() } else { BTreeSet::new() };
        let k_abis_vec = k.splits.abi.abis();
        let k_abis: BTreeSet<&str> = k_abis_vec.iter().map(String::as_str).collect();
        let g_univ = g_on && g_abi["universalApk"] == true;
        let k_univ = k.splits.abi.enable && k.splits.abi.universal_apk;
        if g_on != k.splits.abi.enable || g_abis != k_abis || g_univ != k_univ {
            out.push("ABI splits differ for this variant".into());
        }
    }
    let unsupported = words(&e["abiSplitUnsupported"]);
    if !unsupported.is_empty() {
        let axis = if ours.enable { "APK" } else { "ABI" };
        out.push(format!("{axis} splits use unsupported options: {}", unsupported.join(", ")));
    }
    for (name, ours) in [("noCompress", &k.packaging.no_compress), ("locales", &k.packaging.locales)] {
        if e[name].is_array() && words(&e[name]).into_iter().collect::<BTreeSet<_>>() != ours.iter().map(String::as_str).collect() {
            out.push(format!("{name} differ for this variant"));
        }
    }
    if let Some(enabled) = x["android"]["dexLayoutOptimization"].as_bool() {
        if m.features.baseline_profile.as_ref().is_none_or(|profile| profile.dex_layout_optimization != enabled) {
            out.push("baselineProfile dex layout optimization differs for this variant".into());
        }
    }
    if m.is_feature() && x["deviceTests"] == true { out.push("tests on a device for a dynamic feature are not supported".into()); }
    let gradle_locale_config = e["localeConfig"] == true;
    if gradle_locale_config != k.packaging.generate_locale_config {
        out.push("generateLocaleConfig differs for this variant".into());
    }
    if gradle_locale_config {
        if let Some(why) = e["localeConfigInvalid"].as_str() {
            out.push(format!("generateLocaleConfig has invalid configuration: {why}"));
        } else if let (Some(g_loc), Some(k_loc)) = (e["defaultLocale"].as_str(), k.packaging.default_locale.as_deref()) {
            let g_norm = tandoor_android::locale::validate_locale(g_loc).ok();
            let k_norm = tandoor_android::locale::validate_locale(k_loc).ok();
            if g_norm.is_none() || g_norm != k_norm {
                out.push("defaultLocale differs for this variant".into());
            }
        }
    }
    // What the build files say about this variant.
    let name = x["variant"].as_str().unwrap_or(""); let Some(v) = m.variants().into_iter().find(|v| v.name == name) else { out.push(format!("the build files give it no variant {name}")); return };
    if (e["pseudoLocales"] == true) != k.build_types.iter().any(|b| b.name == v.build_type && b.pseudo_locales_enabled) {
        out.push("pseudoLocalesEnabled differs for this variant".into());
    }
    if k.splits.abi.enable && !k.splits.abi.accepts_filters(&k.abis_for(&v)) {
        out.push("ABI splits cannot reproduce this variant's abiFilters".into());
    }
    if e["abiFilters"].is_array() && words(&e["abiFilters"]).into_iter().collect::<BTreeSet<_>>()
        != k.abis_for(&v).iter().map(String::as_str).collect() {
        out.push("abiFilters differ for this variant".into());
    }
    let flavors: Vec<_> = v.flavors.iter().filter_map(|n| k.flavors.iter().find(|f| &f.name == n)).collect(); let o = &p.outside;
    let bt = k.build_types.iter().find(|b| b.name == v.build_type);
    match (&m.features.native_code, e["native"].as_array().is_some_and(|l| !l.is_empty())) {
        (Some(n), true) => { let (c, tool) = if n.ndk_build.is_some() { (&e["ndkBuild"], "ndk-build") } else { (&e["cmake"], "CMake") }; let lists = [&n.arguments, &n.c_flags, &n.cpp_flags, &n.targets, &n.abis]; // Both take a folder for the file with the usual name in it.
            let place = |f: &Path| { let f = files::plain(f); if ["CMakeLists.txt", "Android.mk"].iter().any(|u| f.ends_with(u)) { f.parent().unwrap().to_path_buf() } else { f } };
            if c["ndk"] != n.ndk.as_str() || place(Path::new(words(&e["native"])[0])) != place(&base.join(n.ndk_build.as_ref().unwrap_or(&n.cmake))) || c["version"].as_str().is_some_and(|v| v != n.cmake_version) || NATIVE.iter().zip(lists).any(|(w, l)| { let mut theirs = words(&c[w.0]); if w.1 == "abis" { theirs.extend(tandoor_xdl::convert::published_abis(x)); } theirs != *l }) { out.push(format!("{tool} gets other settings from Gradle than nativeCode says")); } }
        (None, false) => {} _ => out.push("native code built by CMake or ndk-build is in only one of Gradle and the build files".into()) }
    prefab_publishing(x, m, p, &base, out);
    variant_settings(x, m, p, &v, &base, out);
    for (n, ours) in [("viewBinding", m.features.view_binding.is_some()), ("dataBinding", m.features.data_binding.is_some()), ("aidl", m.features.aidl), ("prefab", m.features.prefab)] { if (a["features"][n] == true) != ours { out.push(format!("{n} is on in only one of Gradle and the build files")); } }
    if a["features"]["dataBinding"] == true {
        if a["dataBindingForTests"] == true && m.kind == ModuleKind::AndroidApplication { out.push("dataBinding.enableForTests is not supported: tests of an application cannot have layouts with data binding".into()); }
        if x["testFixturesResources"] == true { out.push("test fixtures with Android resources are not supported together with dataBinding".into()); }
        if m.is_feature() { out.push("dataBinding in a dynamic feature is not supported".into()); }
    }
    let mut same = |what: &str, gradle: Option<String>, tandoor: Option<String>| if gradle.is_some() && gradle != tandoor { out.push(format!("{what} is {} in Gradle and {} in the build files", gradle.unwrap(), tandoor.unwrap_or("not set".into()))); };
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
                    None if a["standardDebugCredentials"] != false => tandoor_android::sign::is_default_debug_keystore(&actual, user_home),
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
    let more = flavors.iter().rev().flat_map(|f| &f.build_config).chain(bt.into_iter().flat_map(|b| &b.build_config));
    let mine: BTreeMap<_, _> = k.build_config.iter().flatten().chain(more).map(|c| (c.name.as_str(), c)).collect();
    if a["features"]["buildConfig"] == true {
        let theirs = &e["buildConfigFields"];
        let mut odd: BTreeSet<&str> = theirs.as_object().into_iter().flatten().map(|(n, _)| n.as_str())
            .filter(|n| !mine.contains_key(n)).collect();
        for (name, c) in mine {
            let expected = &theirs[name];
            // An empty or coincidentally equal string must not freeze a selection that Gradle follows.
            let source = a["constantsInEffect"][name]["assetNames"].as_str();
            let wrong_rule = source.is_some_and(|rule| !matches!(&c.value,
                tandoor_xdl::project::ConstantValue::AssetNames(actual) if actual == rule));
            if wrong_rule || expected[0] != c.java_type || !constant(p, m, &v, c).is_ok_and(|v| expected[1] == v) {
                odd.insert(name);
            }
        }
        if !odd.is_empty() { out.push(format!("these fields of BuildConfig are not the same in Gradle and in the build files: {}", odd.into_iter().collect::<Vec<_>>().join(", "))); }
        if k.build_config.is_none() { out.push("Gradle gives it a class BuildConfig, and the build files do not".into()); }
    } else if mine.values().any(|c| matches!(c.value, tandoor_xdl::project::ConstantValue::AssetNames(_))) {
        out.push("cannot verify assetNames because Gradle does not report BuildConfig enabled".into());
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
    // Compare the task's actual bytes with the ordered, locked classpath,
    // including support JARs brought by generic plugins. Do not teach
    // inspect() to accept these globally: the next module may not use them.
    fn matches(&mut self, task: &Value, m: &Module, kotlin: &str, kapt: bool) -> bool {
        let plugins = &m.features.compiler_plugins;
        if plugins.is_empty() {
            return task.get("compilerPlugins").is_none() &&
                task.get("pluginJars").is_none_or(|paths| self.supported(paths, &m.features, kotlin, kapt, &[]));
        }
        if let Some(declared) = task.get("compilerPlugins") {
            let Some(declared) = declared.as_array() else { return false };
            if !declared.iter().map(|d| d["id"].as_str()).eq(plugins.iter().map(|p| Some(p.id.as_str()))) {
                return false;
            }
        }
        let mut expected = vec![];
        let mut seen = BTreeSet::new();
        for (index, plugin) in plugins.iter().enumerate() {
            let snapshot = task.get("compilerPlugins").map(|v| &v[index]["sha256"]);
            if let Some(dep) = &plugin.dep {
                let tool = crate::lock::compiler_plugin(dep);
                let mut found = false;
                let coordinate = dep.to_string();
                for part in self.lock.parts(&tool) {
                    let Some(files) = self.lock.libraries.get(part) else { return false };
                    if part == &coordinate {
                        found = files.len() == 1 && snapshot.is_none_or(|s| s == &files[0].sum);
                    }
                    if !seen.insert(part) { continue; }
                    expected.extend(files.iter().map(|f| f.sum.clone()));
                }
                if !found { return false; }
            } else {
                let [sum] = self.lock.list(&crate::lock::local_plugin(m, &plugin.id)) else { return false };
                if snapshot.is_some_and(|s| s != sum) { return false; }
                expected.push(sum.clone());
            }
        }
        self.supported(&task["pluginJars"], &m.features, kotlin, kapt, &expected)
    }

    fn supported(&mut self, paths: &Value, features: &Features, kotlin: &str, kapt: bool, extra: &[String]) -> bool {
        let Some(paths) = paths.as_array() else { return false };
        let mut enabled = BTreeSet::new();
        let mut next = 0;
        for path in paths {
            let Some(path) = path.as_str() else { return false };
            if extra.get(next).is_some_and(|sum| files::sha256(Path::new(path)).as_ref().ok() == Some(sum)) {
                next += 1;
                continue;
            }
            if !self.known.contains_key(path) {
                let tool = self.inspect(Path::new(path), kotlin);
                self.known.insert(path.into(), tool);
            }
            let Some(tool) = self.known[path] else { return false };
            // Tandoor appends generic plugins after the built-ins. Swapping
            // registrar order may change the generated classes.
            if next != 0 && tool != "support" { return false; }
            if tool != "support" && !enabled.insert(tool) { return false; }
        }
        next == extra.len() && enabled.contains("kapt") == kapt &&
            enabled.contains("compose") == features.compose.is_some() &&
            enabled.contains("serialization") == features.kotlin_serialization &&
            enabled.contains("parcelize") == features.parcelize &&
            enabled.contains("metro") == features.metro.is_some()
    }

    fn inspect(&self, jar: &Path, kotlin: &str) -> Option<&'static str> {
        // Only the exact compiler artifacts Tandoor selected can enable these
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
        // plugin on this path. Some are absent from Tandoor's own tool graph.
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
            ("org.jetbrains.kotlin", "kotlin-annotation-processing-gradle" | "kotlin-scripting-compiler-embeddable" | "kotlin-scripting-compiler-impl-embeddable" |
                "kotlin-scripting-jvm" | "kotlin-scripting-common") if *version == kotlin => {}
            _ => return None,
        }
        if let Some(entries) = self.lock.libraries.get(&format!("{group}:{artifact}:{version}")) {
            let sum = files::sha256(jar).ok()?;
            if !entries.iter().any(|e| e.file == name && e.sum == sum) { return None; }
        }
        let archive = tandoor_android::zip::Archive::open(jar).ok()?;
        let kapt = *artifact == "kotlin-annotation-processing-gradle";
        let mut providers = BTreeSet::new();
        for e in &archive.entries {
            let Some(service) = e.name.strip_prefix("META-INF/services/org.jetbrains.kotlin.compiler.plugin.") else { continue };
            if e.size > 4096 { return None; }
            if kapt {
                if !matches!(service, "CommandLineProcessor" | "CompilerPluginRegistrar" | "ComponentRegistrar") || !providers.insert(service) { return None; }
                let contents = String::from_utf8(archive.read(e).ok()?).ok()?;
                if contents.trim() != format!("org.jetbrains.kotlin.kapt.Kapt{service}") { return None; }
                continue;
            }
            if *artifact != "kotlin-scripting-compiler-embeddable" { return None; }
            let provider = match service {
                "CommandLineProcessor" => "ScriptingCommandLineProcessor",
                "CompilerPluginRegistrar" => "ScriptingK2CompilerPluginRegistrar",
                "ComponentRegistrar" => "ScriptingCompilerConfigurationComponentRegistrar",
                _ => return None,
            };
            let contents = String::from_utf8(archive.read(e).ok()?).ok()?;
            if contents.trim() != format!("org.jetbrains.kotlin.scripting.compiler.plugin.{provider}") { return None; }
        }
        if kapt {
            // Kotlin 2.3 also registered the old ComponentRegistrar. 2.4 removed it.
            return (providers.contains("CommandLineProcessor") && providers.contains("CompilerPluginRegistrar")).then_some("kapt");
        }
        Some("support")
    }
}

/// The order of the resources is Gradle's own, component by component: it decides which of two equal names a picture shows.
fn paparazzi(x: &Value, m: &Module, p: &Project, lock: &Lock, out: &mut Vec<String>) {
    let theirs = tandoor_xdl::paparazzi::importable(x).is_ok();
    if theirs != m.features.paparazzi { out.push("Paparazzi differs from Gradle".into()); }
    if !theirs || !m.features.paparazzi { return; }
    let v = x["variant"].as_str().unwrap_or("");
    if let Some(why) = crate::paparazzi::unsupported(p, lock, m, v) { out.push(why); }
    let list = lock.list(&crate::lock::key("paparazzi", &m.path, v));
    let inputs = crate::paparazzi::inputs(p, lock, list);
    let modules: Vec<_> = inputs.iter().copied().filter(|n| n.starts_with(':')).collect();
    if modules != tandoor_xdl::paparazzi::resource_modules(x) {
        out.push("Paparazzi resource or asset modules differ from Gradle or are in another order".into());
    }
    let ours: Vec<_> = inputs.into_iter().filter(|n| p.module(n).is_none_or(|m| m.android.as_ref().is_some_and(|a| a.android_resources)))
        .map(|n| n.split('#').next().unwrap()).collect();
    let gradle = tandoor_xdl::paparazzi::packages(x);
    if ours != gradle {
        let i = ours.iter().zip(&gradle).take_while(|(a, b)| a == b).count();
        out.push(format!("Paparazzi sees other resources than with Gradle, from place {} on: {} instead of {}", i + 1, ours.get(i).unwrap_or(&"(end)"), gradle.get(i).unwrap_or(&"(end)")));
    }
}

/// Only report names. Arguments, properties, aliases and placeholder values can be private.
fn settings(x: &Value, m: &Module, p: &Project, root: &str, jars: &mut CompilerJars, out: &mut Vec<String>) {
    let (a, tasks, run) = (&x["android"], &x["tasks"], &x["testRun"]);
    if tandoor_xdl::sqldelight::model(x) != m.features.sql_delight {
        out.push("SQLDelight interface generation differs from Gradle".into());
    }
    paparazzi(x, m, p, jars.lock, out);
    let mut different = BTreeSet::new();
    if x["kind"].is_string() {
        for line in tandoor_xdl::compare::settings(x, p, m) {
            if line.same() || !line.reason.is_empty() { continue; }
            // App identity and the selected build type are checked after combining flavors below.
            if matches!(line.what.as_str(), "applicationId" | "versionCode" | "versionName" | "minSdk" | "targetSdk" | "build type" | "BuildConfig" | "aidl"
                | "generateLocaleConfig" | "splits abi enable" | "splits abi include" | "splits abi universalApk") { continue; }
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
    let java_args = words(&java["args"]);
    check("Java compiler arguments", java_args.iter().any(|a| !(m.android.is_some() && *a == "-XDstringConcat=inline") && !a.starts_with("-A") && !(*a == "-proc:none" && x["kaptOptions"].is_object())));
    let java_opts: BTreeMap<&str, &str> = java_args.iter()
        .filter_map(|a| a.strip_prefix("-A"))
        .filter(|rest| !rest.is_empty())
        .map(|rest| rest.split_once('=').unwrap_or((rest, "")))
        .filter(|(k, _)| !(k.starts_with("dagger.") && m.features.hilt.is_some() || k.starts_with("room.") && m.features.room.is_some()))
        .collect();
    if !java_opts.is_empty() {
        let ours: BTreeMap<&str, &str> = m.processor_options.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        check("Java annotation processor options", java_opts.iter().any(|(k, v)| ours.get(k) != Some(v)));
    }
    if java["sameJdk"] == false {
        out.push(format!("Gradle uses a separate Java toolchain (JDK {}), Tandoor uses JAVA_HOME", java["toolchain"]));
    }
    check("Kotlin moduleName", kt["moduleName"].as_str().is_some_and(|n| n != crate::compile::name(m)));
    check("Kotlin languageVersion", kt["language"].as_str().is_some_and(|v| Some(v) != p.kotlin_version.rsplit_once('.').map(|x| x.0)));
    check("Kotlin progressive", kt["progressive"] == true);
    check("Kotlin jvmDefault", kt["jvmDefault"].as_str().is_some_and(|v| !v.eq_ignore_ascii_case("enable")));
    check("Kotlin warningsAsErrors", kt["warningsAsErrors"].as_bool().is_some_and(|v| m.kotlin.warnings_as_errors.as_ref().map_or(Ok(false), |g| p.outside.switch(g)) != Ok(v)));
    let mut expected = m.features.compiler_plugins.iter().flat_map(|p| p.options.iter().map(|o| format!("{}:{o}", p.id)));
    if !m.features.compiler_plugins.is_empty() {
        check("Kotlin compiler plugin options", kt["pluginOptions"].as_array().is_none_or(|a| a.iter().any(|o| !o.is_string())));
    }
    // Gradle has its own folder for an output, so only its name counts.
    let mut folders: Vec<_> = m.features.compiler_plugins.iter().flat_map(|p| p.outputs.iter().flatten().map(|o| format!("{}:{o}=", p.id))).collect();
    for option in words(&kt["pluginOptions"]) {
        if let Some(i) = folders.iter().position(|f| option.starts_with(f.as_str())) { folders.remove(i); continue; }
        if let Some(o) = option.strip_prefix("androidx.compose.compiler.plugins.kotlin:") {
            check("Compose compiler options", !matches!(o, "sourceInformation=true" | "traceMarkersEnabled=true") && !o.starts_with("stabilityConfigurationPath="));
        } else if !option.starts_with("dev.zacsweers.metro.compiler:") {
            check("Kotlin compiler plugin options", expected.next().as_deref() != Some(option));
        }
    }
    check("Kotlin compiler plugin options", expected.next().is_some() || !folders.is_empty());
    check("Kotlin compiler plugins", !jars.matches(kt, m, &p.kotlin_version, x["kaptOptions"].is_object()));
    check("Kotlin compiler plugins", words(&kt["free"]).iter().any(|arg|
        *arg == "-Xplugin" || arg.starts_with("-Xplugin=") || *arg == "-Xcompiler-plugin" || arg.starts_with("-Xcompiler-plugin=")));
    let t = &m.testing;
    let declared = &x["declared"]["androidTestUtil"];
    if !declared.is_null() || !t.helpers.is_empty() {
        let expected = declared.as_array().and_then(|deps| {
            let mut helpers = vec![];
            for d in deps {
                if let Some(lib) = d["lib"].as_str() {
                    helpers.push(On::Library(tandoor_xdl::catalog::Library::parse(lib)?));
                } else if let Some(module) = d["module"].as_str() {
                    helpers.push(On::Module(module.into()));
                } else {
                    let files = tandoor_xdl::convert::device_helper_files(root, &m.dir, &d["files"])?;
                    if m.android.is_none() { return None; }
                    let project = p.root.canonicalize().ok()?;
                    for file in &files {
                        let resolved = project.join(&m.dir).join(file).canonicalize().ok()?;
                        let relative = resolved.strip_prefix(&project).ok()?;
                        if !resolved.is_file() || relative.iter().any(|part| part == "build" || part == ".tandoor") {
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
    // Older models only flagged some Orchestrator modes and cannot prove
    // which pair was resolved. Never infer execution from a helper alone.
    let device = &a["tests"];
    let execution = device.get("execution");
    let isolated = device["execution"] == "ANDROIDX_TEST_ORCHESTRATOR";
    check("testOptions.execution (Android Test Orchestrator)", device["orchestrator"] == true
        || execution.is_some_and(|e| e != "HOST" && !isolated) || isolated != t.orchestrator);
    if isolated {
        if let Err(why) = crate::instrument::check_import(m, x["variant"].as_str().unwrap_or(""), jars.lock, &device["helperApks"]) {
            out.push(format!("Android Test Orchestrator: {why}"));
        }
    } else if crate::instrument::declares_orchestrator(m) {
        if let Err(why) = crate::instrument::check_helper_versions(m) { out.push(why); }
    }
    if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest)
        || (m.kind == ModuleKind::AndroidLibrary && (x["deviceCompile"].is_array() || x["deviceRuntime"].is_array())) {
        let device = &a["tests"];
        for (flag, label) in [("runnerArguments", "testInstrumentationRunnerArguments"), ("customTestId", "testApplicationId"),
            ("customNamespace", "testNamespace"), ("flavorRunner", "flavor testInstrumentationRunner")] {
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
    check("Kotlin test framework selection", tandoor_xdl::convert::kotlin_test_without_framework(x) != t.kotlin_test_without_framework);
    check("unit test kapt inheritance", x["separateTestKapt"].as_bool().is_some_and(|b| b != t.separate_kapt));
    check("unit test KSP inheritance", x["separateTestKsp"].as_bool().is_some_and(|b| b != t.separate_ksp));
    test_run(run, &x["testRuntime"], t, "", &mut check, out);
    if let Some(k) = &m.android {
        let lint = &a["lint"];
        if lint.is_object() {
            check("lint baseline", lint["baseline"].as_str() != m.lint.baseline.as_deref());
            check("lint lintConfig", lint["lintConfig"].as_str() != m.lint.lint_config.as_deref());
            for (field, ours) in [
                ("disable", &m.lint.disable), ("enable", &m.lint.enable), ("checkOnly", &m.lint.check_only),
                ("fatal", &m.lint.fatal), ("error", &m.lint.error), ("warning", &m.lint.warning),
                ("informational", &m.lint.informational),
            ] {
                let malformed = !lint[field].is_null() && !lint[field].as_array().is_some_and(|ids| ids.iter().all(Value::is_string));
                check(&format!("lint {field}"), malformed
                    || words(&lint[field]).into_iter().collect::<BTreeSet<_>>() != ours.iter().map(String::as_str).collect());
            }
            for (name, value) in [
                ("release", m.lint.check_release_builds), ("dependencies", m.lint.check_dependencies),
                ("warningsAsErrors", m.lint.warnings_as_errors), ("abortOnError", !m.lint.allow_errors),
                ("ignoreTestSources", m.lint.ignore_test_sources), ("checkAllWarnings", m.lint.check_all_warnings),
                ("ignoreWarnings", m.lint.ignore_warnings),
            ] {
                // A missing flag has the same default as a fresh conversion.
                check(&format!("lint {name}"), if lint[name].is_null() { value != (name == "abortOnError") }
                    else { lint[name].as_bool() != Some(value) });
            }
        }
        check("compileSdkMinor", a["compileSdkMinor"].as_i64().unwrap_or(0) != k.compile_sdk_minor.unwrap_or(0));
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
/// The Prefab package that a library puts into its AAR.
fn prefab_publishing(x: &Value, m: &Module, p: &Project, base: &Path, out: &mut Vec<String>) {
    let (a, e, ours) = (&x["android"], &x["effective"], crate::prefab::published(m)); let package = &a["prefabPackage"];
    let theirs: Vec<&Value> = package["modules"].as_array().into_iter().flatten().collect();
    let export = |name: &str| format!("prefab.{name}.exportLibraries");
    // The other experimental settings of the native build change it in ways that nobody has looked at.
    let odd: Vec<&str> = e["nativeOptions"].as_object().into_iter().flatten().filter(|(k, v)| !k.strip_prefix("prefab.").and_then(|r| r.strip_suffix(".exportLibraries"))
        .is_some_and(|n| v.is_array() && (package.is_null() || theirs.iter().any(|t| t["name"] == n)))).map(|o| o.0.as_str()).collect();
    if !odd.is_empty() { out.push(format!("experimental properties of the native build are not supported: {}", odd.join(", "))); }
    if a["features"]["prefabPublishing"] == true && !package["modules"].is_array() { out.push("Gradle did not supply what prefabPublishing publishes".into()); return; }
    if theirs.is_empty() && ours.is_empty() { return; }
    if words(&e["native"]).is_empty() { out.push("prefabPublishing without native code publishes nothing in Gradle, and Tandoor does not have it".into()); return; }
    if theirs.is_empty() || ours.is_empty() { out.push("prefabPublishing is in only one of Gradle and the build files".into()); return; }
    if package["name"].as_str() != Some(&crate::publish::default_artifact(p, m)) { out.push(format!("Gradle names the Prefab package {}, and Tandoor {}", package["name"], crate::publish::default_artifact(p, m))); }
    let version = package["version"].as_str().unwrap_or("unspecified"); let mine = p.publishing(&m.path).and_then(|x| x.version.as_deref()); let cut = tandoor_android::prefab::package_version;
    if version != "unspecified" && cut(version).is_none() { out.push(format!("a Prefab package cannot have the version {version}")); }
    else if cut(version) != mine.and_then(cut) { out.push(format!("the Prefab package has the version {version} in Gradle and {} in the build files", mine.unwrap_or("none"))); }
    let names = |l: Vec<&str>| l.into_iter().map(String::from).collect::<BTreeSet<_>>();
    let (g, k) = (names(theirs.iter().filter_map(|t| t["name"].as_str()).collect()), names(ours.iter().map(|o| o.name.as_str()).collect()));
    if g != k { out.push(format!("prefabPublishing has other modules in Gradle: {}", g.symmetric_difference(&k).cloned().collect::<Vec<_>>().join(", "))); }
    for t in &theirs {
        let Some(o) = ours.iter().find(|o| t["name"] == o.name.as_str()) else { continue }; let mut other = vec![];
        if t["headers"].as_str().map(|h| files::plain(Path::new(h))) != o.headers.as_ref().map(|h| files::plain(&base.join(h))) { other.push("headers"); }
        if t["libraryName"].as_str() != o.library_name.as_deref() { other.push("libraryName"); }
        if (t["headerOnly"] == true) != o.header_only { other.push("headerOnly"); }
        if words(&e["nativeOptions"][export(&o.name)]) != o.export_libraries { other.push("exportLibraries"); }
        if !other.is_empty() { out.push(format!("prefabPublishing {} differs in {}", o.name, other.join(", "))); }
    }
}

/// The plugin copies some release inputs into its synthetic build types, but
/// not all of them. Verify the selected task's inputs instead of assuming that
/// all release files apply, or that a debug keystore implies a debug build.
fn profile_variant(m: &Module, v: &Variant, base: &Path, b: &Value, e: &Value, out: &mut Vec<String>) {
    let a = m.android.as_ref().unwrap();
    let bt = a.build_types.iter().find(|b| b.name == v.build_type).unwrap();
    if e["buildType"] != v.build_type || !v.flavors.is_empty() || words(&e["sets"]) != ["main", &v.build_type] {
        out.push("cannot verify the baseline profile variant source sets".into());
    }
    if b["profileable"].as_bool().is_none() || bt.profileable != b["profileable"].as_bool() || e["profileable"] != b["profileable"] {
        out.push(format!("profileable differs or is unknown for {}", v.name));
    }
    if e["testOnly"] != false { out.push(format!("testOnly is enabled or unknown for {}", v.name)); }
    if !b["debuggable"].is_boolean() || !b["shrink"].is_boolean() || !b["minify"].is_boolean() || e["minify"] != b["minify"] {
        out.push("cannot verify debug, minification and resource shrinking settings".into());
    }
    if !b["fallbacks"].as_array().is_some_and(|values| values.iter().map(Value::as_str).eq(bt.fallbacks.iter().map(|f| Some(f.as_str())))) {
        out.push(format!("matchingFallbacks differ or are unknown for {}", v.name));
    }
    let signing = &e["signing"];
    if !signing["file"].is_string() || !signing["alias"].is_string()
        || !signing["schemes"].as_array().is_some_and(|s| s.len() == 4 && s.iter().all(|v| v.is_null() || v.is_boolean())) {
        out.push(format!("cannot verify signing for {}", v.name));
    }

    // AGP lists conventional files even when they do not exist. Only files
    // that participate in this merge can change the manifest.
    let paths = |field: &str| e[field].as_array()?.iter().map(|v| v.as_str().map(Path::new)).collect::<Option<Vec<_>>>();
    let src = base.join("src");
    let overlay = src.join(&v.name).join("AndroidManifest.xml");
    if !paths("manifestOverlays").is_some_and(|paths| paths.into_iter().filter(|p| p.is_file()).eq(std::iter::once(overlay.as_path()).filter(|p| p.is_file()))) {
        out.push(format!("manifest overlays differ or are unknown for {}", v.name));
    }
    let sets = ["main", v.name.as_str()];
    let mut expected = vec![];
    for set in sets {
        expected.push(src.join(set).join("baselineProfiles"));
        for (_, dir) in m.sources.iter().filter(|(name, _)| name == set).flat_map(|(_, dirs)| dirs).filter(|(kind, _)| *kind == "baselineProfiles") {
            expected.push(files::plain(&base.join(dir)));
        }
    }
    for set in sets {
        let dir = src.join(set).join("generated/baselineProfiles");
        if holds_files(&dir) { expected.push(dir); }
    }
    if !paths("profileDirectories").is_some_and(|paths| paths == expected) {
        out.push(format!("baseline profile directories differ or are unknown for {}", v.name));
    }
}

fn variant_settings(x: &Value, m: &Module, p: &Project, v: &Variant, base: &Path, out: &mut Vec<String>) {
    let (a, e) = (&x["android"], &x["effective"]);
    let k = m.android.as_ref().unwrap();
    let bt = k.build_types.iter().find(|b| b.name == v.build_type).unwrap();
    let find = |kind: &str, name: &str| a[kind].as_array().into_iter().flatten().find(|b| b["name"] == name);
    let b = find("buildTypes", &bt.name).unwrap_or(&Value::Null);
    if m.kind == ModuleKind::AndroidApplication {
        if m.features.baseline_profile.is_some() && matches!(bt.name.as_str(), "benchmarkRelease" | "nonMinifiedRelease") {
            profile_variant(m, v, base, b, e, out);
        } else if e["profileable"].as_bool().is_some_and(|value| value != bt.profileable.unwrap_or(false)) {
            out.push(format!("profileable differs for {}", v.name));
        }
    }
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
    let keep_differs = || {
        let want = expected("keep");
        let got: Vec<_> = k.rules_for(v).collect();
        got.len() != want.len() || got.iter().zip(&want).any(|(rule, path)| match rule {
            KeepRules::File(f) => crate::files::plain(&base.join(f)) != *path,
            KeepRules::Sdk(n) => !path.file_name().is_some_and(|f| f.to_string_lossy().starts_with(n)),
        })
    };
    if m.is_feature() {
        if keep_differs() { out.push(format!("keepRules differ for {}", v.name)); }
    } else if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) {
        if let Some(signing) = e.get("signing") {
            if signing.is_null() != k.signing_for(v).is_none() {
                out.push(if k.signing_for(v).is_none() { "Gradle signs this variant, Tandoor leaves it unsigned" }
                    else { "Gradle leaves this variant unsigned, Tandoor signs it" }.into());
            }
        }
        if m.kind == ModuleKind::AndroidApplication {
            if b.get("debugSymbolLevel").is_some() && b["debugSymbolLevel"].as_str() != bt.debug_symbol_level.as_deref() {
                out.push(format!("debugSymbolLevel differs for {}", v.name));
            }
            if keep_differs() { out.push(format!("keepRules differ for {}", v.name)); }
        }
        let v1 = (21..24).contains(&k.min_for(v));
        for (i, flag) in e["signing"]["schemes"].as_array().into_iter().flatten().enumerate() {
            if flag.as_bool().is_some_and(|on| on != (i == 1 || (i == 0 && v1))) {
                let schemes = if v1 { "v1 and v2" } else { "v2 only" };
                out.push(format!("v{} signing differs, Tandoor signs with {schemes}", i + 1));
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
}

fn holds_files(d: &Path) -> bool { !crate::files::list(d, &|_| true).is_empty() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kmp_device_test_needs_the_direct_request_in_the_right_set_and_bucket() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        files::write(&dir.join("tandoor.xdl"), br#"project {
            name "demo"
            tools { kotlin "2.4.21", androidPlugin "9.6.0-alpha08" }
        }"#).unwrap();
        files::write(&dir.join("core/tandoor.xdl"), br#"kmpLibrary {
            android { namespace "a.core", compileSdk 37, minSdk 33, hostTest true, deviceTest true }
            commonTest { implementation ["a:inherited:1"] }
            androidHostTest { implementation ["a:host:1"] }
            androidDeviceTest { implementation ["a:device:2"] }
        }"#).unwrap();
        let p = tandoor_xdl::load(&dir, &[]).unwrap();
        let check = |set: Value| {
            let mut gaps = vec![];
            kmp_device_dependencies(&set, p.module(":core").unwrap(), &p, dir.to_str().unwrap(), &mut gaps);
            gaps
        };
        assert!(check(serde_json::json!({"implementation":[{"lib":"a:device:2"}]})).is_empty());
        for lib in ["a:new:1", "a:device:3", "a:inherited:1", "a:host:1"] {
            let gaps = check(serde_json::json!({"implementation":[{"lib":"a:device:2"},{"lib":lib}]}));
            assert_eq!(gaps, ["KMP androidDeviceTest implementation dependency missing or different in XDL"]);
        }
        assert!(!check(serde_json::json!({"runtimeOnly":[{"lib":"a:device:2"}]})).is_empty());
        assert!(!check(serde_json::json!({"implementation":[{"lib":"a:device:2","bom":true}]})).is_empty());
        // Removing a dependency in Gradle while it remains in XDL must also fail closed.
        assert_eq!(check(serde_json::json!({})), ["KMP androidDeviceTest implementation dependency missing or different in XDL"]);
        files::remove(&dir).unwrap();
    }
    #[test]
    fn kmp_kotlin_arguments_must_match_for_each_compilation() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        let check = |kotlin: &str, edit: &dyn Fn(&mut Value)| {
            files::write(&dir.join("tandoor.xdl"), br#"project { name "demo", tools { kotlin "2.4.21", androidPlugin "9.6.0-alpha08" } }"#).unwrap();
            files::write(&dir.join("core/tandoor.xdl"), format!("kmpLibrary {{\n android {{ namespace \"a.core\", compileSdk 37, minSdk 33, hostTest true }}\n jvm {{}}\n {kotlin}\n}}").as_bytes()).unwrap();
            let p = tandoor_xdl::load(&dir, &[]).unwrap();
            let same = serde_json::json!({"free": ["-Xfoo", "-P", "plugin:a.b:c=1", "-opt-in=a.B,a.C"], "optIn": ["a.D"], "progressive": true,
                "language": "2.4", "api": "2.3", "jvmDefault": "NO_COMPATIBILITY"});
            let mut x = serde_json::json!({"versions": {"kotlin": "2.4.21"}, "plugins": [], "kmp": {"targets": {
                "android": {"kotlin": {"main": same, "hostTest": same}}, "jvm": {"kotlin": {"main": same, "test": same}}}, "sourceSets": {}, "gaps": []}});
            edit(&mut x);
            let mut gaps = vec![];
            kmp(&x, p.module(":core").unwrap(), &p, dir.to_str().unwrap(), &mut gaps);
            gaps.retain(|g| g.contains("compiler arguments")); gaps
        };
        let ours = r#"kotlin { compilerArguments ["-Xfoo", "-P=plugin:a.b:c=1", "-progressive", "-api-version", "2.3", "-jvm-default=no-compatibility"], optIn ["a.D", "a.C", "a.B"] }"#;
        let none: &[&str] = &[];
        assert_eq!(check(ours, &|_| {}), none);
        // For every compilation, whether the module, a target or a single task asked for it.
        let everywhere = |x: &mut Value| for (t, c) in [("android", "main"), ("android", "hostTest"), ("jvm", "main"), ("jvm", "test")] {
            x["kmp"]["targets"][t]["kotlin"][c]["free"].as_array_mut().unwrap().push("-Xcontext-parameters".into());
        };
        assert_eq!(check(ours, &everywhere), ["the Kotlin compiler arguments of android (main, hostTest), jvm (main, test) differ: only Gradle has -Xcontext-parameters"]);
        let of = |key: &'static str, value: Value| move |x: &mut Value| x["kmp"]["targets"]["android"]["kotlin"]["main"][key] = value.clone();
        for (key, value, why) in [
            ("optIn", serde_json::json!(["a.D", "a.E"]), "only Gradle has -opt-in=a.E"),
            ("optIn", serde_json::json!([]), "only Tandoor has -opt-in=a.D"),
            ("progressive", false.into(), "only Tandoor has -progressive"),
            ("language", "2.2".into(), "only Gradle has -language-version=2.2"),
            ("api", Value::Null, "only Tandoor has -api-version=2.3"),
            ("jvmDefault", "disable".into(), "only Gradle has -jvm-default=disable; only Tandoor has -jvm-default=no-compatibility"),
            ("warningsAsErrors", true.into(), "only Gradle has warningsAsErrors"),
        ] {
            assert_eq!(check(ours, &of(key, value)), [format!("the Kotlin compiler arguments of android (main) differ: {why}")]);
        }
        // Not what may be private.
        let secret = check(ours, &of("free", serde_json::json!(["-Xfoo", "-P", "plugin:a.b:c=SECRET", "-opt-in=a.B,a.C"])));
        assert_eq!(secret, ["the Kotlin compiler arguments of android (main) differ: only Gradle has -P; only Tandoor has -P"]);

        // What plugins add by themselves, and only if they are there.
        let added = |x: &mut Value| x["kmp"]["targets"]["android"]["kotlin"]["main"]["free"].as_array_mut().unwrap().extend(
            ["-P", "plugin:androidx.compose.compiler.plugins.kotlin:generateFunctionKeyMetaAnnotations=true"].map(Value::from)
                .into_iter().chain(tandoor_xdl::project::Metro::order().map(Value::from)));
        assert_eq!(check(ours, &added).len(), 1);
        assert_eq!(check(ours, &|x| { added(x); x["kmp"]["metro"] = serde_json::json!({});
            x["plugins"] = serde_json::json!(["org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin"]); }), none);

        // An older model only has what is said for the whole module, so more in the build file may be right.
        let old = |options: Value| move |x: &mut Value| {
            for t in ["android", "jvm"] { x["kmp"]["targets"][t].as_object_mut().unwrap().remove("kotlin"); }
            x["kmp"]["kotlinOptions"] = options.clone();
        };
        assert_eq!(check(ours, &old(serde_json::json!({"free": ["-Xfoo"]}))), none);
        assert_eq!(check(ours, &old(Value::Null)), none);
        assert_eq!(check(ours, &old(serde_json::json!({"free": ["-Xbar"]}))), ["the Kotlin compiler arguments of android, jvm differ: only Gradle has -Xbar"]);
        files::remove(&dir).unwrap();
    }
    #[test]
    fn kmp_module_names_must_match_for_each_target() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        files::write(&dir.join("tandoor.xdl"), br#"project {
            name "demo"
            tools { kotlin "2.4.21", androidPlugin "9.6.0-alpha08" }
        }"#).unwrap();
        files::write(&dir.join("core/tandoor.xdl"), br#"kmpLibrary {
            android { namespace "a.core", compileSdk 37, minSdk 33, moduleName "demo:core" }
            jvm {}
        }"#).unwrap();
        let p = tandoor_xdl::load(&dir, &[]).unwrap();
        let check = |android: &str, jvm: &str| {
            let mut gaps = vec![];
            let model = serde_json::json!({"kmp": {"targets": {"android": {"moduleName": android}, "jvm": {"moduleName": jvm}}, "sourceSets": {}, "gaps": []}});
            kmp(&model, p.module(":core").unwrap(), &p, dir.to_str().unwrap(), &mut gaps);
            gaps.retain(|g| g.contains("module name")); gaps
        };
        assert!(check("demo:core", "core").is_empty());
        assert_eq!(check("core", "core"), ["KMP android Kotlin module name differs"]);
        assert_eq!(check("demo:core", "demo:core"), ["KMP jvm Kotlin module name differs"]);
        files::remove(&dir).unwrap();
    }
    #[test]
    fn element_requires_reviewed_common_and_matching_module() {
        let library = "Io_element_androidComposeLibraryPlugin";
        let mut m = serde_json::json!({
            "kind": "androidLibrary", "plugins": [ELEMENT_COMMON, library, "app.cash.paparazzi.gradle.PaparazziPlugin"],
            "elementConventions": {(ELEMENT_COMMON): ELEMENT_JAR, (library): ELEMENT_JAR}
        });
        let mut advice = vec![];
        assert_eq!(unknown_plugins(&m, &mut advice), ["PaparazziPlugin"]);
        assert_eq!(advice.len(), 1);
        m["kind"] = "jvmLibrary".into();
        assert_eq!(unknown_plugins(&m, &mut vec![]), [library, "PaparazziPlugin"]);
        m["kind"] = "androidLibrary".into();
        for bad in [Value::Null, "other".into()] {
            m["elementConventions"][ELEMENT_COMMON] = bad;
            assert_eq!(unknown_plugins(&m, &mut vec![]), [ELEMENT_COMMON, library, "PaparazziPlugin"]);
        }
    }

    #[test]
    fn unverified_paparazzi_stays_blocking_with_or_without_a_resource_task() {
        let observed = gaps(r#"{"plugins":["app.cash.paparazzi.gradle.PaparazziPlugin"],"paparazziResources":"preparePaparazziDebugResources"}"#);
        assert_eq!(observed, [":app: testDebugUnitTest requires preparePaparazziDebugResources, and Tandoor cannot reproduce this use of Paparazzi, even with screenshot classes excluded: only Android libraries are supported"]);
        for missing in [
            r#"{"plugins":["app.cash.paparazzi.gradle.PaparazziPlugin"]}"#,
            r#"{"plugins":["app.cash.paparazzi.gradle.PaparazziPlugin"],"paparazziResources":"preparePaparazziReleaseResources"}"#,
            r#"{"plugins":["other.PaparazziPlugin"],"paparazziResources":"preparePaparazziDebugResources"}"#,
        ] {
            assert_eq!(gaps(missing), ["the plugin PaparazziPlugin (:app): Tandoor does not know what it does"]);
        }
    }

    #[test]
    fn compiler_plugin_wrappers_require_matching_gradle_evidence() {
        let wrapper = "org.jetbrains.kotlin.allopen.gradle.AllOpenGradleSubplugin";
        let mut module = serde_json::json!({
            "plugins": [wrapper],
            "tasks": {"kotlin": {"compilerPlugins": [{
                "wrapper": wrapper,
                "id": "org.jetbrains.kotlin.allopen",
                "dep": "org.jetbrains.kotlin:kotlin-allopen-compiler-plugin-embeddable:2.3.0"
            }]}}
        });
        assert!(unknown_plugins(&module, &mut vec![]).is_empty());
        for field in ["id", "dep", "wrapper"] {
            let mut wrong = module.clone();
            wrong["tasks"]["kotlin"]["compilerPlugins"][0][field] = "unrelated".into();
            assert_eq!(unknown_plugins(&wrong, &mut vec![]), ["AllOpenGradleSubplugin"]);
        }
        module["plugins"][0] = "other.AllOpenGradleSubplugin".into();
        assert_eq!(unknown_plugins(&module, &mut vec![]), ["AllOpenGradleSubplugin"]);
    }

    #[test]
    fn compiler_plugin_options_are_ordered_and_redacted() {
        let ours = r#"compilerPlugins [{ id "example", jar "a.jar", options ["a=PRIVATE", "a=second"] }]"#;
        let check = |options: Value| {
            let task = serde_json::json!({"tasks": {"kotlin": {"pluginOptions": options}}});
            let gaps = gaps_with(&task.to_string(), ours);
            assert!(!gaps.iter().any(|g| g.contains("PRIVATE")));
            gaps.iter().any(|g| g.contains("Kotlin compiler plugin options"))
        };
        assert!(!check(serde_json::json!(["example:a=PRIVATE", "example:a=second"])));
        assert!(check(serde_json::json!(["example:a=second", "example:a=PRIVATE"])));
        assert!(check(serde_json::json!(["example:a=PRIVATE"])));
        assert!(check(Value::Null));
    }

    #[test]
    fn compiler_plugins_require_the_locked_bytes_and_the_enabled_feature() {
        let dir = std::env::temp_dir().join(files::unique());
        let name = "kotlin-parcelize-compiler-2.4.21.jar";
        let jar = dir.join(name);
        let service = "META-INF/services/org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar";
        let bytes = |code| tandoor_android::zip::stored(&[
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
        assert!(jars.supported(&paths, &features, "2.4.21", false, &[]));
        assert!(!jars.supported(&paths, &Features::default(), "2.4.21", false, &[]));
        assert!(!jars.supported(&serde_json::json!([]), &features, "2.4.21", false, &[]));
        let other = dir.join("custom").join(name);
        files::write(&other, &bytes(2)).unwrap();
        assert!(!jars.supported(&serde_json::json!([other]), &features, "2.4.21", false, &[]));
        let extra = [files::sha256(&other).unwrap()];
        assert!(jars.supported(&serde_json::json!([jar, other]), &features, "2.4.21", false, &extra));
        assert!(!jars.supported(&serde_json::json!([other, jar]), &features, "2.4.21", false, &extra));

        let support = jars.cache.join("org.jetbrains/annotations/13.0/hash/annotations-13.0.jar");
        files::write(&support, &tandoor_android::zip::stored(&[]).unwrap()).unwrap();
        assert_eq!(jars.inspect(&support, "2.4.21"), Some("support"));
        files::write(&support, &bytes(2)).unwrap();
        assert_eq!(jars.inspect(&support, "2.4.21"), None);
        files::remove(&dir).unwrap();
    }

    #[test]
    fn separate_tools_need_evidence_for_each_class_and_project() {
        let detekt = "dev.detekt.gradle.plugin.DetektPlugin";
        let base = "dev.detekt.gradle.plugin.DetektBasePlugin";
        let hash = separate_tool(detekt).unwrap().0;
        let mut model = serde_json::json!({
            "plugins": [detekt, base, "other.DetektPlugin"],
            "inactiveTools": {(detekt): hash, (base): hash, "other.DetektPlugin": hash},
        });
        let mut advice = vec![];
        assert_eq!(unknown_plugins(&model, &mut advice), ["DetektPlugin"]);
        assert_eq!(advice.len(), 1);
        model["inactiveTools"][base] = "another jar".into();
        assert_eq!(unknown_plugins(&model, &mut advice), ["DetektBasePlugin", "DetektPlugin"]);
        model["inactiveTools"] = Value::Null;
        assert_eq!(unknown_plugins(&model, &mut advice), ["DetektPlugin", "DetektBasePlugin", "DetektPlugin"]);
        assert_eq!(advice.len(), 1);
        let class = "kotlinx.kover.gradle.plugin.KoverGradlePlugin";
        let mut project = serde_json::json!({"plugins": [class], "inactiveTools": {(class): hash}});
        assert_eq!(root_plugins(&project).0, ["KoverGradlePlugin"]);
        project["inactiveTools"][class] = separate_tool(class).unwrap().0.into();
        assert!(root_plugins(&project).0.is_empty());
        assert!(root_plugins(&project).1[0].contains("instrumentation was disabled"));
    }

    #[test]
    fn gradle_kotlin_dsl_plugin_requires_verified_gradle_class_and_inactive_evidence() {
        let base = "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptBasePlugin_Decorated";
        let root_plugin = "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptRootPlugin_Decorated";
        // Accepts valid SHA-256 digests from any Gradle distribution (e.g. 9.9.4, 9.3.1, 8.14.2).
        for hash in [
            "eed2e98eb7114ed2117dbaeeed353358f9562c5ffefed4ca753c2bfeae1889c9",
            "5c27653f9ea5065944f39c9e84be4b73bfd7d9d7253bb403150333f0435de389",
            "10bda550b09cd69f8cba1b1f82ab340aa2743562d1b59a4642c84807de6f0cb0",
        ] {
            let model = serde_json::json!({
                "plugins": [base, root_plugin],
                "inactiveTools": {(base): hash, (root_plugin): hash},
            });
            let (unknown, advice) = root_plugins(&model);
            assert!(unknown.is_empty(), "{hash}: {unknown:?}");
            assert_eq!(advice, ["Gradle supplies the Kotlin DSL accessors report separately."]);
        }
        // Rejects missing or malformed evidence (e.g. when kotlinDslAccessorsReport is wired or model is old).
        let no_evidence = serde_json::json!({"plugins": [base]});
        assert_eq!(root_plugins(&no_evidence).0, ["KotlinScriptBasePlugin"]);
        let bad_hash = serde_json::json!({"plugins": [base], "inactiveTools": {(base): "not-a-sha256"}});
        assert_eq!(root_plugins(&bad_hash).0, ["KotlinScriptBasePlugin"]);

        // Never accepts user or spoofed plugins with the same simple name or another package.
        let valid_sha = "eed2e98eb7114ed2117dbaeeed353358f9562c5ffefed4ca753c2bfeae1889c9";
        for spoof in [
            "com.acme.KotlinScriptBasePlugin",
            "com.acme.KotlinScriptBasePlugin_Decorated",
            "org.gradle.kotlin.dsl.plugins.base.KotlinScriptBasePlugin",
            "org.gradle.custom.KotlinScriptBasePlugin_Decorated",
            "KotlinScriptBasePlugin",
        ] {
            let model = serde_json::json!({
                "plugins": [spoof],
                "inactiveTools": {(spoof): valid_sha},
            });
            assert_eq!(root_plugins(&model).0, ["KotlinScriptBasePlugin"], "{spoof}");
        }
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
        let d = std::env::temp_dir().join(format!("tandoor-gaps-{}", crate::files::unique())); let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("sources/K.kt", ""); w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n"); w("app/tandoor.xdl", &format!("androidApplication {{\n  {extra}\n  applicationId \"a.b\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.b\"\n  compileSdk 36\n  minSdk 24\n  java 11\n}}\n")); w("shared/res/values/a.xml", "<resources/>");
        let mut m: Value = serde_json::from_str(r#"{"modules":[{"path":":app","variant":"debug","agp":"9.3.2","plugins":[],"declared":{},"android":{"features":{},"sourceSets":{}},"effective":{"applicationId":"a.b","versionCode":1,"versionName":"1","minSdk":24,"sets":["main","debug"],"signing":{}}}]}"#).unwrap(); m["root"] = d.to_str().unwrap().into();
        m["modules"][0]["effective"]["signing"]["file"] = tandoor_android::sign::default_debug_keystore().unwrap().to_str().unwrap().into();
        fn merge(a: &mut Value, b: Value) { match (a, b) { (Value::Object(a), Value::Object(b)) => for (k, v) in b { merge(a.entry(k).or_insert(Value::Null), v) }, (a, b) => *a = b } }
        merge(&mut m["modules"][0], serde_json::from_str(&change.replace("ROOT", d.to_str().unwrap())).unwrap()); merge(&mut m, serde_json::from_str(&top.replace("ROOT", d.to_str().unwrap())).unwrap()); let p = tandoor_xdl::load(&d, &[]).unwrap_or_else(|e| panic!("{e:?}")); let r = find(&m, &p, &Lock::default()).0; crate::files::remove(&d).unwrap(); r
    }
    #[test]
    fn benchmark_requires_effective_manifest_signing_and_profile_inputs() {
        let ours = r#"baselineProfile {}
  buildTypes [benchmarkRelease: { profileable true, minify true, shrinkResources true, signing :debug, fallbacks [:release] }]
  sources [benchmarkRelease: { baselineProfiles ["src/release/generated/baselineProfiles"] }]"#;
        let model = serde_json::json!({
            "variant": "benchmarkRelease",
            "android": {"standardDebugCredentials": true, "buildTypes": [
                {"name": "benchmarkRelease", "profileable": true, "debuggable": false, "minify": true, "shrink": true, "fallbacks": ["release"]}
            ]},
            "effective": {"buildType": "benchmarkRelease", "sets": ["main", "benchmarkRelease"], "minify": true,
                "profileable": true, "testOnly": false, "signing": {"alias": "AndroidDebugKey", "schemes": [null,null,null,null]},
                "manifestOverlays": ["ROOT/app/src/release/AndroidManifest.xml"],
                "profileDirectories": ["ROOT/app/src/main/baselineProfiles", "ROOT/app/src/benchmarkRelease/baselineProfiles",
                    "ROOT/app/src/release/generated/baselineProfiles"]}
        });
        let check = |m: &Value| gaps_with(&m.to_string(), ours);
        assert!(check(&model).is_empty(), "{:?}", check(&model));
        for (key, value, reason) in [
            ("profileable", Value::Null, "profileable"), ("profileable", Value::Bool(false), "profileable"),
            ("testOnly", Value::Bool(true), "testOnly"), ("signing", Value::Null, "signing"),
            ("manifestOverlays", serde_json::json!(["ROOT/sources/K.kt"]), "manifest overlays"),
            ("profileDirectories", serde_json::json!([]), "profile directories"),
        ] {
            let mut bad = model.clone();
            bad["effective"][key] = value;
            assert!(check(&bad).iter().any(|line| line.contains(reason)), "{key}: {:?}", check(&bad));
        }
        let mut bad = model;
        bad["android"]["buildTypes"][0]["fallbacks"] = serde_json::json!(["debug", "release"]);
        assert!(check(&bad).iter().any(|line| line.contains("matchingFallbacks")));
    }

    #[test]
    fn profileable_is_compared_for_the_selected_build_type_only() {
        let gradle = |variant: &str, debug: bool| serde_json::json!({
            "variant": variant, "kind": "androidApplication",
            "android": {"standardDebugCredentials": true, "buildTypes": [
                {"name": "debug", "profileable": debug, "debuggable": true},
                {"name": "release", "profileable": false},
                {"name": "benchmarkRelease", "profileable": true, "fallbacks": ["release"]},
                {"name": "nonMinifiedRelease", "profileable": true, "fallbacks": ["release"]},
                {"name": "staging", "profileable": true},
            ]},
            "effective": {"buildType": variant, "sets": ["main", variant], "profileable": if variant == "debug" { debug } else { true }}
        });
        let found = |model: &Value, ours: &str| gaps_with(&model.to_string(), ours).into_iter()
            .filter(|l| l.contains("profileable")).collect::<Vec<_>>().join("; ");
        let ours = "baselineProfile {}
  buildTypes [benchmarkRelease: { like :release }, nonMinifiedRelease: { like :release, profileable false }, staging: { like :release }]";
        assert_eq!(found(&gradle("debug", false), ours), "");
        // The selected type is still compared, both what its script says and what its manifest got.
        assert!(found(&gradle("debug", true), ours).contains("profileable debug"));
        for variant in ["benchmarkRelease", "nonMinifiedRelease", "staging"] {
            let gaps = found(&gradle(variant, false), ours);
            assert!(gaps.contains(&format!("profileable {variant}")) && gaps.contains(&format!("for {variant}")), "{gaps}");
            assert!(!["benchmarkRelease", "nonMinifiedRelease", "staging"].iter()
                .any(|other| *other != variant && gaps.contains(other)), "{gaps}");
        }
        // An old model that does not name its build type hides nothing.
        let mut old = gradle("debug", false);
        old["effective"]["buildType"] = Value::Null;
        old["variant"] = "demoDebug".into();
        let p = "baselineProfile {}
  flavors [demo: { dimension :tier }]
  buildTypes [staging: { like :release }]";
        assert!(found(&old, p).contains("profileable staging"));
    }

    #[test]
    fn desktop_compose_only_accepts_verified_empty_generator_roots() {
        let root = std::env::temp_dir().join(format!("tandoor-desktop-{}", crate::files::unique()));
        let base = root.join("app");
        crate::files::write(&root.join("tandoor.xdl"), br#"project { name "x", tools { kotlin "2.4.21" } }"#).unwrap();
        crate::files::write(&base.join("tandoor.xdl"), br#"jvmLibrary { java 21, desktopApplication { mainClass "sample.Main" } }"#).unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let module = p.module(":app").unwrap();
        let mut x = serde_json::json!({"kind":"jvmLibrary", "plugins":["org.jetbrains.compose.ComposePlugin"],
            "desktopApplication":{"mainClass":"sample.Main", "composeResourcesUnused":true,
                "plugin":"f5aad07e997ee6268bd23aceeb22ac8e7b945c135045c442a65a701aeeebd437"}});
        let dir = base.join("build/generated/compose/resourceGenerator/kotlin/commonResClass");
        assert!(generated(&x, module, &base, &dir));
        assert!(!generated(&x, module, &base, &dir.join("nested")));
        crate::files::write(&dir.join("Extra.kt"), b"class Extra").unwrap();
        assert!(!generated(&x, module, &base, &dir));
        crate::files::remove(&dir).unwrap();
        x["desktopApplication"]["plugin"] = "unknown".into();
        assert!(!generated(&x, module, &base, &dir));
        crate::files::remove(&root).unwrap();
    }

    #[test]
    fn ktlint_and_detekt_are_known_only_where_tandoor_checks_the_same() {
        let ours = r#"ktlint { version "1.7.1", ruleSets ["a:rules:1"] }
  detekt { version "1.23.8", plugins ["a:b:1"], config ["detekt.yml"], buildUponDefaultConfig true }"#;
        let theirs = r#"{"plugins":["io.gitlab.arturbosch.detekt.DetektPlugin","org.jlleitschuh.gradle.ktlint.KtlintPlugin_Decorated","org.jlleitschuh.gradle.ktlint.KtlintBasePlugin"],
            "staticTools":{"ktlint":{"odd":[],"version":"1.7.1","ruleSets":["a:rules:1"],"exclude":[],"files":["app/src/main/java/A.kt"]},
            "detekt":{"odd":[],"version":"1.23.8","plugins":["a:b:1"],"config":["detekt.yml"],"exclude":[],"files":["app/src/main/java/A.kt"],"buildUponDefaultConfig":true}}}"#;
        let of = |change: &str, extra: &str| gaps_with(change, extra).into_iter().filter(|g| g.starts_with("the plugin")).collect::<Vec<_>>();
        let unknown = |names: &[&str]| names.iter().map(|n| format!("the plugin {n} (:app): Tandoor does not know what it does")).collect::<Vec<_>>();
        let (detekt, ktlint) = (unknown(&["DetektPlugin"]), unknown(&["KtlintBasePlugin", "KtlintPlugin"]));
        // The files do not exist here, so Tandoor reads none of them: that alone keeps both.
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
        assert!(gaps_full("{}", "", &root(r#""src/main/kotlin/A.kt""#)).contains(&"the plugin DetektPlugin (:): Tandoor does not know what it does".to_string()));
    }

    #[test]
    fn inactive_separate_ktlint_does_not_emit_duplicate_static_tool_advice() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-ktlint-sep-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/tandoor.xdl", "androidApplication {\n  applicationId \"a.app\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.app\"\n  compileSdk 36\n  minSdk 24\n  java 17\n}\n");
        w("base/tandoor.xdl", "jvmLibrary {\n  java 17\n}\n");
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        let hash = "a2d27728445a0605c772387d907494397951b3b4bc5bb6ad436361e9aea6ca79";
        let ktlint_odd = serde_json::json!({"odd": ["android is on"], "version": "1.7.1", "files": []});
        let model = serde_json::json!({
            "root": d.to_str().unwrap(),
            "plugins": ["org.jlleitschuh.gradle.ktlint.KtlintPlugin"],
            "inactiveTools": {"org.jlleitschuh.gradle.ktlint.KtlintPlugin": hash},
            "staticTools": {"ktlint": ktlint_odd},
            "modules": [
                {
                    "path": ":app", "dir": "app", "variant": "debug",
                    "plugins": ["org.jlleitschuh.gradle.ktlint.KtlintPlugin", "org.jlleitschuh.gradle.ktlint.KtlintBasePlugin"],
                    "inactiveTools": {
                        "org.jlleitschuh.gradle.ktlint.KtlintPlugin": hash,
                        "org.jlleitschuh.gradle.ktlint.KtlintBasePlugin": hash
                    },
                    "staticTools": {"ktlint": ktlint_odd},
                    "android": {"features": {}, "sourceSets": {}}
                },
                {
                    "path": ":base", "dir": "base", "variant": "",
                    "plugins": ["org.jlleitschuh.gradle.ktlint.KtlintBasePlugin"],
                    "inactiveTools": {"org.jlleitschuh.gradle.ktlint.KtlintBasePlugin": hash},
                    "sourceSets": {}
                }
            ]
        });
        let (gaps, advice) = find(&model, &p, &Lock::default());
        assert!(gaps.is_empty(), "{gaps:?}");
        assert_eq!(advice, ["ktlint-gradle 15.0.1 runs separately. Keep Gradle for style checks and formatting."]);

        // If a module explicitly declares ktlint {} in XDL, static_tools still verifies it.
        w("base/tandoor.xdl", "jvmLibrary {\n  java 17\n  ktlint { version \"1.7.1\" }\n}\n");
        let p_declared = tandoor_xdl::load(&d, &[]).unwrap();
        let (_, advice_declared) = find(&model, &p_declared, &Lock::default());
        assert!(advice_declared.iter().any(|a| a.contains(":base: keep Gradle's ktlint")), "{advice_declared:?}");
        crate::files::remove(&d).unwrap();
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
        let user_home = std::env::temp_dir().join(format!("tandoor-user-home-{}", crate::files::unique()));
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
        let d = std::env::temp_dir().join(format!("tandoor-gaps-helpers-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("helper/tandoor.xdl", "androidApplication {\n  applicationId \"a.helper\"\n  namespace \"a.helper\"\n}\n");
        let check_advice = |helpers: &str| {
            w("app/tandoor.xdl", &format!("androidApplication {{\n  applicationId \"a.app\"\n  namespace \"a.app\"\n  testing {{ device {{ helpers [{helpers}] }} }}\n}}\n"));
            let p = tandoor_xdl::load(&d, &[]).unwrap();
            let model = serde_json::json!({"root": d.to_str().unwrap(), "modules": []});
            find(&model, &p, &Lock::default()).1
        };
        assert!(check_advice(r#""com.example:helper:1.0", :projects.helper"#).is_empty());
        let adv = check_advice(r#""androidx.test:orchestrator:1.5.0""#);
        assert_eq!(adv.len(), 1);
        assert!(adv[0].starts_with("androidTestUtil"), "{adv:?}");
        assert!(adv[0].contains("--orchestrator"));
        assert!(gaps(r#"{"android":{"tests":{"orchestrator":true}}}"#)
            .iter().any(|gap| gap.contains("Android Test Orchestrator")));
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn execution_must_be_recognized_and_preserved_in_both_directions() {
        for mode in ["ANDROID_TEST_ORCHESTRATOR", "CUSTOM", "ANDROIDX_TEST_ORCHESTRATOR"] {
            let model = serde_json::json!({"android":{"tests":{"execution":mode}}});
            assert!(gaps(&model.to_string()).iter().any(|g| g.contains("testOptions.execution")), "{mode}");
        }
        let ours = "testing { device { orchestrator true } }";
        assert!(gaps_with(r#"{"android":{"tests":{"execution":"HOST"}}}"#, ours)
            .iter().any(|g| g.contains("testOptions.execution")));
        assert!(gaps_with(r#"{"android":{"tests":{"execution":"ANDROIDX_TEST_ORCHESTRATOR"}}}"#, ours)
            .iter().any(|g| g.contains("Android Test Orchestrator")));
        let custom = r#"testing { device { helpers ["androidx.test:orchestrator:1.4.2"] } }"#;
        assert!(gaps_with(r#"{"android":{"tests":{"execution":"HOST"}}}"#, custom)
            .iter().any(|g| g.contains("requires androidx.test:orchestrator:1.5.0")));
    }

    #[test]
    fn standalone_android_test_module_gaps_are_checked() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-standalone-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("app/tandoor.xdl", "androidApplication {\n  applicationId \"a.app\"\n  namespace \"a.app\"\n}\n");
        w("bench/tandoor.xdl", "androidTest {\n  app :projects.app\n  namespace \"a.bench\"\n  targetSdk 36\n  testing { device { runner \"androidx.test.runner.AndroidJUnitRunner\" } }\n}\n");
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        let mut m = serde_json::json!({"root": d.to_str().unwrap(), "modules": [{
            "path": ":bench", "kind": "androidTest", "dir": "bench", "variant": "debug", "plugins": [], "declared": {},
            "android": {"namespace": "a.bench", "compileSdk": 36, "minSdk": 24, "targetSdk": 36, "desugar": false,
                "targetProjectPath": ":app", "features": {}, "sourceSets": {},
                "tests": {"runner": "androidx.test.runner.AndroidJUnitRunner"}},
            "effective": {"applicationId": "a.bench", "minSdk": 24, "targetSdk": 36, "sets": ["main", "debug"],
                "signing": {"file": tandoor_android::sign::default_debug_keystore().unwrap().to_str().unwrap()},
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
    #[test]
    fn dynamic_features_and_asset_packs_must_be_the_same() {
        let with = |more: &str| gaps(&format!(r#"{{"kind":"androidApplication","android":{{{more}}}}}"#)).join("\n");
        let plain = with("");
        assert!(!plain.contains("dynamicFeatures") && !plain.contains("assetPacks"), "{plain}");
        assert!(with(r#""dynamicFeatures":[":maps"]"#).contains("dynamicFeatures"));
        assert!(with(r#""assetPacks":[":levels"]"#).contains("assetPacks"));
        assert!(gaps(r#"{"pack":{"instant":"on-demand"}}"#).join("").contains("instant delivery"));
    }
    #[test]
    fn data_binding_is_supported_except_for_some_tests() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-binding-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("lib/tandoor.xdl", "androidLibrary {\n  namespace \"a.lib\"\n  dataBinding {}\n}\n");
        w("app/tandoor.xdl", "androidApplication {\n  applicationId \"a.app\"\n  namespace \"a.app\"\n  dataBinding {}\n}\n");
        let p = tandoor_xdl::load(&d, &[]).unwrap(); let root = d.to_str().unwrap();
        let module = |name: &str, kind: &str| serde_json::json!({
            "path": format!(":{name}"), "kind": kind, "dir": name, "variant": "debug", "plugins": [], "declared": {},
            "android": {"namespace": format!("a.{name}"), "features": {"dataBinding": true}, "sourceSets": {}},
            "variantSources": {"java": [format!("{root}/{name}/build/generated/data_binding_base_class_source_out/debug/out"), format!("{root}/{name}/build/generated/data_binding_trigger/debug")]},
            "effective": {"sets": ["main", "debug"]},
        });
        let mut m = serde_json::json!({"root": root, "modules": [module("lib", "androidLibrary"), module("app", "androidApplication")]});
        let about = |m: &Value| find(m, &p, &Lock::default()).0.into_iter().filter(|g| g.contains("ata_binding") || g.contains("dataBinding")).collect::<Vec<_>>();
        assert!(about(&m).is_empty(), "{:?}", about(&m));
        // For a library AGP always has it in tests, for an application only with this setting.
        for i in 0..2 { m["modules"][i]["android"]["dataBindingForTests"] = serde_json::json!(true); }
        assert!(about(&m).len() == 1 && about(&m)[0].contains("enableForTests"), "{:?}", about(&m));
        m["modules"][1]["android"]["dataBindingForTests"] = serde_json::json!(false);
        m["modules"][0]["testFixturesResources"] = serde_json::json!(true);
        assert!(about(&m).len() == 1 && about(&m)[0].contains("test fixtures"), "{:?}", about(&m));
        crate::files::remove(&d).unwrap();
    }
    #[test] fn nothing_is_dropped_in_silence() {
        assert!(gaps("{}").is_empty(), "{:?}", gaps("{}"));
        for (change, word) in [(r#"{"effective":{"applicationId":"a.pro"}}"#, "applicationId"), (r#"{"effective":{"versionName":"9"}}"#, "versionName"), (r#"{"effective":{"minSdk":28}}"#, "minSdk"), (r#"{"effective":{"signing":{"file":"/x/team.jks"}}}"#, "signs"), (r#"{"effective":{"native":["/x/CMakeLists.txt"]}}"#, "CMake"), (r#"{"effective":{"abiFilters":["arm64-v8a"]}}"#, "abiFilters"),
            (r#"{"effective":{"noCompress":["onnx"]}}"#, "noCompress"), (r#"{"effective":{"parts":[":maps"]}}"#, "delivers separately are not supported: :maps"), (r#"{"effective":{"placeholders":["key"]}}"#, "placeholders"), (r#"{"effective":{"resValues":["key"]}}"#, "resValues"), (r#"{"android":{"features":{"viewBinding":true}}}"#, "viewBinding"), (r#"{"android":{"features":{"dataBinding":true}}}"#, "dataBinding is on in only one"), (r#"{"android":{"features":{"buildConfig":true}}}"#, "BuildConfig"), (r#"{"android":{"sourceSets":{"main":{"res":["ROOT/shared/res"]}}}}"#, "shared/res"),
            (r#"{"plugins":["com.acme.MagicPlugin_Decorated"]}"#, "MagicPlugin"), (r#"{"declared":{"kapt":[{"lib":"a:b:1"}]}}"#, "kapt"), (r#"{"agp":"8.0.0"}"#, "8.0.0")] { let g = gaps(change); assert!(g.len() == 1 && g[0].contains(word), "{change}: {g:?}"); }
    }
    #[test]
    fn native_builds_are_compared_with_their_own_tool() {
        let model = |tool: &str, file: &str, more: &str| format!(r#"{{"effective":{{"native":["ROOT/app/{file}"],"{tool}":{{"ndk":"30.0.1","arguments":["A=1"],"cFlags":[],"cppFlags":[],"targets":[],"abiFilters":["x86"]{more}}}}}}}"#);
        let ndk = r#"nativeCode { ndkBuild "jni/Android.mk", ndk "30.0.1", arguments ["A=1"], abis ["x86"] }"#;
        let cmake = r#"nativeCode { cmake "cpp", ndk "30.0.1", arguments ["A=1"], abis ["x86"] }"#;
        let (ours, theirs) = (model("ndkBuild", "jni/Android.mk", ""), model("cmake", "cpp/CMakeLists.txt", r#","version":"3.22.1""#));
        assert!(gaps_with(&ours, ndk).is_empty(), "{:?}", gaps_with(&ours, ndk)); assert!(gaps_with(&theirs, cmake).is_empty(), "{:?}", gaps_with(&theirs, cmake));
        // Another tool, file, flag or version of the NDK, and models from before Tandoor knew ndk-build.
        for (m, x, tool) in [(&theirs, ndk, "ndk-build"), (&ours, cmake, "CMake"), (&ours.replace("jni/", "other/"), ndk, "ndk-build"), (&ours.replace("A=1", "A=2"), ndk, "ndk-build"), (&ours.replace("30.0.1", "29.0.1"), ndk, "ndk-build"), (&r#"{"effective":{"native":["ROOT/app/jni/Android.mk"]}}"#.to_string(), ndk, "ndk-build"), (&theirs.replace("3.22.1", "4.0"), cmake, "CMake")] {
            let g = gaps_with(m, x); assert!(g.len() == 1 && g[0].starts_with(&format!(":app: {tool} gets other settings")), "{m}: {g:?}");
        }
        assert!(gaps(&ours)[0].contains("only one of Gradle"));
        let on = r#"{"android":{"features":{"prefab":true}}}"#; assert!(gaps_with(on, "prefab {}").is_empty()); assert_eq!(gaps(on), [":app: prefab is on in only one of Gradle and the build files"]); assert_eq!(gaps_with("{}", "prefab {}"), gaps(on));
    }
    #[test]
    fn a_published_prefab_package_must_be_the_same() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-{}", crate::files::unique())); let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        let ours = r#"androidLibrary {
  namespace "a.b"
  compileSdk 36
  minSdk 24
  java 11
  publishing { version "1.2-SNAPSHOT" }
  nativeCode { cmake "cpp", ndk "30.0.1", abis ["x86", "x86_64"] }
  prefabPublishing [one: { headers "cpp/include", libraryName "libuno", exportLibraries ["-llog", ":head"] }, head: { headers "head", headerOnly true }]
}
"#;
        let theirs = serde_json::json!({"root": d.to_str().unwrap(), "modules": [{"path": ":mine", "variant": "debug", "agp": "9.3.2", "plugins": [], "declared": {},
            "android": {"sourceSets": {}, "features": {"prefabPublishing": true}, "prefabPackage": {"name": "mine", "version": "1.2.0-rc", "modules": [
                {"name": "head", "headers": d.join("mine/head"), "libraryName": null, "headerOnly": true}, {"name": "one", "headers": d.join("mine/cpp/include"), "libraryName": "libuno", "headerOnly": false}]}},
            "effective": {"minSdk": 24, "sets": ["main", "debug"], "native": [d.join("mine/cpp/CMakeLists.txt")], "cmake": {"ndk": "30.0.1", "version": "3.22.1", "abiFilters": ["x86"]}, "abiFilters": [],
                "nativeOptions": {"prefab.one.exportLibraries": ["-llog", ":head"]}}}]});
        let gaps = |model: &Value, text: &str| { w("mine/tandoor.xdl", text); let p = tandoor_xdl::load(&d, &[]).unwrap_or_else(|e| panic!("{e:?}")); find(model, &p, &Lock::default()).0 };
        let with = |at: &str, v: Value| { let mut m = theirs.clone(); *m.pointer_mut(&format!("/modules/0/{at}")).unwrap() = v; m };
        // The version is cut to 1.2 and 1.2.0, and the package is for one kind of processor more.
        let g = gaps(&theirs, ours); assert!(g.len() == 2 && g[0].contains("CMake gets other settings") && g[1].contains("the version 1.2.0-rc in Gradle and 1.2-SNAPSHOT"), "{g:?}");
        let theirs = { let mut m = with("android/prefabPackage/version", "1.2".into()); m["modules"][0]["effective"]["cmake"]["abiFilters"] = serde_json::json!(["x86", "x86_64"]); m };
        let with = |at: &str, v: Value| { let mut m = theirs.clone(); *m.pointer_mut(&format!("/modules/0/{at}")).unwrap() = v; m };
        assert!(gaps(&theirs, ours).is_empty(), "{:?}", gaps(&theirs, ours));
        let none = ours.lines().filter(|l| !l.contains("prefabPublishing")).collect::<Vec<_>>().join("\n");
        for (model, text, word) in [
            (with("android/prefabPackage/name", "other".into()), ours, "names the Prefab package"),
            (with("android/prefabPackage/modules/0/name", "two".into()), ours, "other modules in Gradle: head, two"),
            (with("android/prefabPackage/modules/1/headers", Value::Null), ours, "one differs in headers"),
            (with("android/prefabPackage/modules/1/libraryName", Value::Null), ours, "one differs in libraryName"),
            (with("android/prefabPackage/modules/0/headerOnly", false.into()), ours, "head differs in headerOnly"),
            (with("effective/nativeOptions", Value::Null), ours, "one differs in exportLibraries"),
            (with("effective/nativeOptions", serde_json::json!({"prefab.one.exportLibraries": ["-llog", ":head"], "ninja.path": "x"})), ours, "not supported: ninja.path"),
            (with("android/prefabPackage", Value::Null), ours, "did not supply"),
            (theirs.clone(), &none, "in only one of Gradle"),
        ] { let g = gaps(&model, text); assert!(g.len() == 1 && g[0].contains(word), "{word}: {g:?}"); }
        let g = gaps(&with("effective/native", serde_json::json!([])), &none.lines().filter(|l| !l.contains("nativeCode")).collect::<Vec<_>>().join("\n")); assert!(g.len() == 1 && g[0].contains("publishes nothing"), "{g:?}");
        crate::files::remove(&d).unwrap();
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
    fn abi_splits_and_locale_config_gaps_are_checked_strictly() {
        // Matching ABI splits + universalApk produces zero gaps.
        let abi_model = r#"{"android":{"splits":{"abi":{"enable":true,"include":["arm64-v8a","x86_64"],"universalApk":true},"density":false}},"effective":{"splits":["abi"]}}"#;
        let abi_xdl = r#"splits { abi { enable true, include ["arm64-v8a", "x86_64"], universalApk true } }"#;
        assert!(gaps_with(abi_model, abi_xdl).is_empty(), "{:?}", gaps_with(abi_model, abi_xdl));

        // Missing splits in XDL or mismatched ABI list or mismatched universalApk is reported.
        assert!(gaps(abi_model).iter().any(|g| g.contains("ABI splits differ")));
        let wrong_abi = r#"splits { abi { enable true, include ["arm64-v8a"], universalApk true } }"#;
        assert!(gaps_with(abi_model, wrong_abi).iter().any(|g| g.contains("ABI splits differ")));
        let no_univ = r#"splits { abi { enable true, include ["arm64-v8a", "x86_64"] } }"#;
        assert!(gaps_with(abi_model, no_univ).iter().any(|g| g.contains("ABI splits differ")));

        let density = r#"{"android":{"splits":{"density":{"enable":true,"include":["mdpi"],"compatibleScreens":["small"],"versionNames":{"mdpi":"one"}}}},"effective":{"splits":["density"],"pseudoLocales":true}}"#;
        let split = r#"splits { density { enable true, include ["mdpi"], compatibleScreens ["small"], versionNames ["mdpi":"one"] } }
            buildTypes [debug: { pseudoLocalesEnabled true }]"#;
        assert!(gaps_with(density, split).is_empty(), "{:?}", gaps_with(density, split));
        for edit in ["one", "small"] {
            let wrong = density.replace(edit, "other");
            assert!(gaps_with(&wrong, split).iter().any(|g| g.contains("density splits differ")));
        }

        // Legacy snapshots with only a boolean cannot describe the generated outputs.
        let density_model = r#"{"android":{"splits":{"abi":{"enable":false,"include":[],"universalApk":false},"density":true}},"effective":{"splits":["density"]}}"#;
        assert!(gaps(density_model).iter().any(|g| g.contains("splits are not supported: density")));
        let both_model = r#"{"android":{"splits":{"abi":{"enable":true,"include":["arm64-v8a"],"universalApk":false},"density":true}},"effective":{"splits":["abi","density"]}}"#;
        let both_gaps = gaps_with(both_model, r#"splits { abi { enable true, include ["arm64-v8a"] } }"#);
        assert!(both_gaps.iter().any(|g| g.contains("splits are not supported: density")), "{both_gaps:?}");
        assert!(gaps(r#"{"effective":{"splits":["abi"]}}"#).iter().any(|g| g.contains("splits are not supported: abi")));

        // Unsupported per-ABI versionCode overrides are reported rather than silently ignored.
        let per_abi_vc = r#"{"android":{"splits":{"abi":{"enable":true,"include":["arm64-v8a"],"universalApk":true},"density":false}},"effective":{"splits":["abi"],"abiSplitUnsupported":["per-ABI versionCode"]}}"#;
        assert!(gaps_with(per_abi_vc, r#"splits { abi { enable true, include ["arm64-v8a"], universalApk true } }"#)
            .iter().any(|g| g.contains("per-ABI versionCode")));

        // generateLocaleConfig matches cleanly when enabled on both sides and covers AGP's generated dir.
        let loc_model = r#"{"android":{"packaging":{"generateLocaleConfig":true}},"variantSources":{"res":["ROOT/app/build/generated/res/localeConfig/debug"]},"effective":{"localeConfig":true,"defaultLocale":"en-US"}}"#;
        assert!(gaps_with(loc_model, r#"packaging { generateLocaleConfig true }"#).is_empty());
        assert!(gaps_with(loc_model, r#"packaging { generateLocaleConfig true, defaultLocale "en-US" }"#).is_empty());
        assert!(gaps_with(loc_model, r#"packaging { generateLocaleConfig true, defaultLocale "fr" }"#)
            .iter().any(|g| g.contains("defaultLocale differs")));
        assert!(gaps(loc_model).iter().any(|g| g.contains("generateLocaleConfig differs")));

        // Report invalid resources.properties and a missing pseudoLocalesEnabled setting.
        let bad_loc = r#"{"android":{"packaging":{"generateLocaleConfig":true}},"effective":{"localeConfig":true,"localeConfigInvalid":"conflicting resources.properties"}}"#;
        assert!(gaps_with(bad_loc, r#"packaging { generateLocaleConfig true }"#)
            .iter().any(|g| g.contains("conflicting resources.properties")));
        let pseudo = r#"{"android":{"packaging":{"generateLocaleConfig":true}},"effective":{"localeConfig":true,"pseudoLocales":true}}"#;
        assert!(gaps_with(pseudo, r#"packaging { generateLocaleConfig true }"#)
            .iter().any(|g| g.contains("pseudoLocalesEnabled")));
    }

    #[test]
    fn declarative_generated_assets_are_verified_strictly() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-assets-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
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
                    "effective": {"applicationId": "a.b", "versionCode": 1, "versionName": "1", "minSdk": 24, "sets": ["main", "debug"], "signing": {"file": tandoor_android::sign::default_debug_keystore().unwrap().to_str().unwrap()}}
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

        // Verified declarative Copy matching tandoor.xdl passes with zero gaps.
        w("app/tandoor.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/a.json\"] }]\n"));
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        assert!(find(&model(vec![], true), &p, &Lock::default()).0.is_empty());

        // Mismatched source path in tandoor.xdl is rejected.
        w("app/tandoor.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/other.json\"] }]\n"));
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        let g = find(&model(vec![], true), &p, &Lock::default()).0;
        assert!(g.iter().any(|x| x.contains("generatedAssets differ or cannot be verified: copyConfigPatches")), "{g:?}");

        // Unverified imperative task stays blocked even if tandoor.xdl declares generatedAssets.
        w("app/tandoor.xdl", &base_xdl("  generatedAssets [copyConfigPatches: { from [\"patches/a.json\"] }]\n"));
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        let g = find(&model(vec!["added actions on :app:copyConfigPatches"], false), &p, &Lock::default()).0;
        assert!(g.iter().any(|x| x.contains("added actions on :app:copyConfigPatches")), "{g:?}");
        assert!(g.iter().any(|x| x.contains("Gradle adds a source or generated directory")), "{g:?}");

        // Equal filenames alone are insufficient. Both ordered inputs and
        // the exact Java string must match the selected variant.
        w("app/patches/b.json", "{}");
        w("local.properties", "selection=b.json,a.json");
        w("app/tandoor.xdl", &base_xdl(r#"
          generatedAssets [copyConfigPatches: { sourceDir "patches", fromList { localProperty "selection" } }]
          buildConfig [FILES: { assetNames "copyConfigPatches" }]
        "#));
        let mut ordered = model(vec![], true);
        let module = &mut ordered["modules"][0];
        module["android"]["features"]["buildConfig"] = true.into();
        module["effective"]["buildConfigFields"] = serde_json::json!({"FILES": ["String", "\"b.json,a.json\""]});
        module["generatedAssets"][0]["from"] = serde_json::json!([d.join("app/patches/b.json"), src]);
        let check = |model: &Value| {
            let p = tandoor_xdl::load(&d, &[]).unwrap();
            find(model, &p, &Lock::default()).0.join("\n")
        };
        assert_eq!(check(&ordered), "");
        let mut wrong = ordered.clone();
        wrong["modules"][0]["generatedAssets"][0]["from"].as_array_mut().unwrap().reverse();
        let errors = check(&wrong);
        assert!(errors.contains("generatedAssets differ") && errors.contains("generated directory"), "{errors}");
        let mut wrong = ordered.clone();
        wrong["modules"][0]["effective"]["buildConfigFields"]["FILES"][1] = "\"a.json,b.json\"".into();
        assert!(check(&wrong).contains("BuildConfig"));
        wrong["modules"][0]["android"]["features"]["buildConfig"] = false.into();
        assert!(check(&wrong).contains("cannot verify assetNames"));
        for bad in [serde_json::json!([null]), serde_json::json!("b.json"), Value::Null] {
            let mut wrong = ordered.clone();
            wrong["modules"][0]["generatedAssets"][0]["from"] = bad;
            assert!(check(&wrong).contains("generatedAssets cannot be verified"));
        }
        let mut wrong = ordered.clone();
        wrong["modules"][0]["extraWork"] = serde_json::json!(["added actions on :app:copyConfigPatches",
            "task :app:copyConfigPatches wired to :app:preBuild"]);
        let errors = check(&wrong);
        assert!(errors.contains("added actions") && errors.contains("wired to"), "{errors}");
        w("local.properties", "selection=");
        ordered["modules"][0]["generatedAssets"][0]["from"] = serde_json::json!([]);
        ordered["modules"][0]["effective"]["buildConfigFields"]["FILES"][1] = "\"\"".into();
        assert_eq!(check(&ordered), "");
        w("local.properties", "selection=PRIVATE");
        let errors = check(&model(vec![], false));
        assert!(errors.contains("generatedAssets differ") && !errors.contains("PRIVATE"), "{errors}");

        // An imperative generator is matched only by the property it reads, not by the same files.
        w("app/local.properties", &format!("selection={}", src.display()));
        w("app/tandoor.xdl", &base_xdl(r#"generatedAssets [copyConfigPatches: { fromProperty "selection" }]"#));
        let mut follows = model(vec![], true);
        assert!(check(&follows).contains("generatedAssets differ"));
        follows["modules"][0]["generatedAssets"][0]["fromProperty"] = "selection".into();
        assert_eq!(check(&follows), "");
        for other in [r#"fromProperty "another""#, r#"from ["patches/a.json"]"#] {
            w("app/tandoor.xdl", &base_xdl(&format!("generatedAssets [copyConfigPatches: {{ {other} }}]\n")));
            assert!(check(&follows).contains("generatedAssets differ"), "{other}");
        }

        let module = &mut follows["modules"][0];
        module["android"]["features"]["buildConfig"] = true.into();
        module["android"]["constantsInEffect"] = serde_json::json!({"FILES": {"assetNames": "copyConfigPatches"}});
        module["effective"]["buildConfigFields"] = serde_json::json!({"FILES": ["String", "\"a.json\""]});
        let field = |value: &str| {
            w("app/tandoor.xdl", &base_xdl(&format!(r#"
              generatedAssets [copyConfigPatches: {{ fromProperty "selection" }}]
              buildConfig [FILES: {value}]
            "#)));
            check(&follows)
        };
        assert_eq!(field(r#"{ assetNames "copyConfigPatches" }"#), "");
        assert!(field(r#""a.json""#).contains("BuildConfig"));

        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn standalone_android_test_release_with_standard_debug_key_matches_and_rejects_mismatched_alias() {
        let d = std::env::temp_dir().join(format!("tandoor-gaps-bench-{}", crate::files::unique()));
        let w = |f: &str, t: &str| crate::files::write(&d.join(f), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/tandoor.xdl", "androidApplication {\n  applicationId \"a.app\"\n  versionCode 1\n  versionName \"1\"\n  namespace \"a.app\"\n  compileSdk 36\n  minSdk 24\n  java 11\n}\n");
        w("bench/tandoor.xdl", "androidTest {\n  app :projects.app\n  selfInstrumenting true\n  namespace \"a.bench\"\n  compileSdk 36\n  minSdk 26\n  targetSdk 36\n  java 11\n  buildTypes [release: { signing :debug }]\n}\n");
        let p = tandoor_xdl::load(&d, &[]).unwrap();
        let debug_ks = tandoor_android::sign::default_debug_keystore().unwrap();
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

    #[test]
    fn kapt_import_requires_verified_options_and_test_path() {
        let mut model = serde_json::json!({
            "kaptOptions": {"arguments":{"a.b":"PRIVATE"}, "correctErrorTypes":true, "useBuildCache":true},
            "unsupportedKapt":[], "kapt":[], "testKapt":[], "testCompile":[],
            "tasks":{"java":{"args":["-proc:none"]}},
            "variantSources":{"java":["ROOT/app/build/generated/source/kapt/debug"]}
        });
        let xdl = r#"kotlin { kapt { arguments ["a.b": "PRIVATE"], correctErrorTypes true } }"#;
        assert!(gaps_with(&model.to_string(), xdl).is_empty());
        model["unsupportedKapt"] = serde_json::json!(["javacOptions"]);
        model["testKapt"] = Value::Null;
        let errors = gaps_with(&model.to_string(), xdl);
        assert!(errors.iter().any(|s| s.contains("kapt processor path")));
        model["testKapt"] = serde_json::json!([]);
        let errors = gaps_with(&model.to_string(), xdl);
        assert!(errors.iter().any(|s| s.contains("javacOptions")));
        assert!(!format!("{errors:?}").contains("PRIVATE"));
    }

    #[test]
    fn aidl_and_java_apt_are_verified_and_incomplete_kapt_models_fail_closed() {
        // AIDL mismatch is reported; matching aidl {} and generated aidl_source_output_dir pass cleanly.
        let aidl_model = r#"{"android":{"features":{"aidl":true}},"variantSources":{"java":["ROOT/app/build/generated/aidl_source_output_dir/debug/out"]}}"#;
        let g = gaps(aidl_model);
        assert!(g.iter().any(|x| x.contains("aidl is on in only one")), "{g:?}");
        assert!(g.iter().any(|x| x.contains("aidl_source_output_dir")), "{g:?}");
        assert!(gaps_with(aidl_model, "aidl {}").is_empty(), "{:?}", gaps_with(aidl_model, "aidl {}"));

        // Java annotationProcessor and testAnnotationProcessor are not blocked, generated ap dirs are accepted,
        // and -A options are checked without leaking private values.
        let apt_model = r#"{"declared":{"annotationProcessor":[{"lib":"com.example:p:1"}],"testAnnotationProcessor":[{"lib":"com.example:tp:1"}]},"variantSources":{"java":["ROOT/app/build/generated/ap_generated_sources/debug/out"]},"tasks":{"java":{"args":["-XDstringConcat=inline","-Amy.opt=PRIVATE"]}}}"#;
        let apt_xdl = r#"dependencies { annotationProcessor ["com.example:p:1"] } testDependencies { unit { annotationProcessor ["com.example:tp:1"] } }"#;
        let g = gaps_with(apt_model, apt_xdl);
        assert_eq!(g.len(), 1, "{g:?}");
        assert!(g[0].contains("Java annotation processor options") && !g[0].contains("PRIVATE"), "{g:?}");
        let apt_with_opts = format!(r#"{apt_xdl} processorOptions ["my.opt": "PRIVATE"]"#);
        assert!(gaps_with(apt_model, &apt_with_opts).is_empty(), "{:?}", gaps_with(apt_model, &apt_with_opts));

        // Older snapshots lack the effective kapt class paths and options.
        for cfg in ["kapt", "kaptDebug", "kaptTest"] {
            let m = format!(r#"{{"declared":{{"{cfg}":[{{"lib":"com.example:k:1"}}]}}}}"#);
            let g = gaps(&m);
            assert!(g.iter().any(|x| x.contains("kapt processor path")), "{cfg}: {g:?}");
        }
    }

    #[test]
    fn google_services_non_minified_release_requires_its_own_non_debug_proof() {
        let model = serde_json::json!({
            "kind": "androidApplication", "variant": "nonMinifiedRelease",
            "plugins": ["com.google.gms.googleservices.GoogleServicesPlugin"],
            "android": {"buildTypes": [{"name": "nonMinifiedRelease", "debuggable": false}]},
            "effective": {"buildType": "nonMinifiedRelease", "sets": ["main", "nonMinifiedRelease"]},
            "verifiedGoogleServicesNonMinifiedRelease": true,
            "variantSources": {"res": ["ROOT/app/build/generated/res/processNonMinifiedReleaseGoogleServices"]},
            "extraWork": [
                "task :app:processNonMinifiedReleaseGoogleServices wired to :app:extractDeepLinksNonMinifiedRelease",
                "task :app:processNonMinifiedReleaseGoogleServices wired to :app:mapNonMinifiedReleaseSourceSetPaths",
                "task :app:processNonMinifiedReleaseGoogleServices wired to :app:mergeNonMinifiedReleaseResources",
                "task :app:processNonMinifiedReleaseGoogleServices wired to :app:packageNonMinifiedReleaseResources"
            ]
        });
        let gaps = |value: &Value, feature| gaps_with(&value.to_string(), feature).into_iter()
            .filter(|g| g.contains("GoogleServices")).collect::<Vec<_>>();
        let feature = "googleServices {}\n  buildTypes [nonMinifiedRelease: { debuggable false }]";
        let accepted = gaps(&model, feature);
        assert!(accepted.is_empty(), "{accepted:?}");
        assert!(!gaps(&model, "").is_empty());
        for (pointer, value) in [
            ("/verifiedGoogleServicesNonMinifiedRelease", "true".into()),
            ("/kind", "androidLibrary".into()), ("/plugins", serde_json::json!([])),
            ("/variant", "benchmarkRelease".into()), ("/effective/buildType", "release".into()),
            ("/effective/sets", serde_json::json!(["main", "demo", "nonMinifiedRelease"])),
            ("/android/buildTypes/0/debuggable", true.into()),
            ("/android/buildTypes/0/debuggable", Value::Null),
        ] {
            let mut bad = model.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            let blocked = gaps(&bad, feature);
            assert!(blocked.iter().any(|g| g.contains("wired to")), "{pointer}: {blocked:?}");
            assert!(blocked.iter().any(|g| g.contains("generated/res/")), "{pointer}: {blocked:?}");
        }
        let mut bad = model.clone();
        bad.as_object_mut().unwrap().remove("verifiedGoogleServicesNonMinifiedRelease");
        bad["verifiedGoogleServicesRelease"] = true.into();
        assert!(!gaps(&bad, feature).is_empty());
        let mut bad = model;
        bad["extraWork"] = serde_json::json!(["task :app:processNonMinifiedReleaseGoogleServices wired to :app:mergeReleaseResources"]);
        bad["variantSources"]["res"] = serde_json::json!(["ROOT/app/build/generated/res/processReleaseGoogleServices"]);
        let blocked = gaps(&bad, feature);
        assert!(blocked.iter().any(|g| g.contains("mergeReleaseResources")));
        assert!(blocked.iter().any(|g| g.contains("generated/res/processReleaseGoogleServices")));
    }

    #[test]
    fn google_services_without_a_file_equal_a_plugin_that_gradle_did_not_apply() {
        let model = |variant: &str, applied: bool| serde_json::json!({
            "kind": "androidApplication", "variant": variant, "effective": {"buildType": variant, "sets": ["main", variant]},
            "plugins": if applied { vec!["com.google.gms.googleservices.GoogleServicesPlugin"] } else { vec![] },
        }).to_string();
        let differs = |variant: &str, applied: bool, feature: &str| gaps_with(&model(variant, applied), feature).iter()
            .any(|g| g.contains("feature GoogleServicesPlugin"));
        let optional = "googleServices { optionalIn [:debug] }";
        assert!(!differs("debug", false, optional));
        assert!(differs("debug", true, optional));
        assert!(differs("release", false, optional));
        assert!(!differs("release", true, optional));
        assert!(differs("debug", false, "googleServices {}"));
        assert!(!differs("debug", true, "googleServices {}"));
    }

    #[test]
    fn google_services_debug_requires_matching_proof_edges_and_output() {
        let debug = serde_json::json!({
            "kind": "androidApplication", "variant": "debug",
            "plugins": ["com.google.gms.googleservices.GoogleServicesPlugin"],
            "verifiedGoogleServicesDebug": true,
            "variantSources": {"res": ["ROOT/app/build/generated/res/processDebugGoogleServices"]},
            "extraWork": [
                "task :app:processDebugGoogleServices wired to :app:extractDeepLinksDebug",
                "task :app:processDebugGoogleServices wired to :app:mapDebugSourceSetPaths",
                "task :app:processDebugGoogleServices wired to :app:mergeDebugResources",
                "task :app:processDebugGoogleServices wired to :app:packageDebugResources"
            ]
        });
        let blocked = |model: &Value, feature| gaps_with(&model.to_string(), feature).into_iter()
            .filter(|g| g.contains("GoogleServices")).collect::<Vec<_>>();
        let feature = "googleServices {}";
        assert!(blocked(&debug, feature).is_empty());
        let check_rejected = |model: &Value, feature| {
            let gaps = blocked(model, feature);
            assert!(gaps.iter().any(|g| g.contains("processDebugGoogleServices wired to")), "{gaps:?}");
            assert!(gaps.iter().any(|g| g.contains("generated/res/processDebugGoogleServices")), "{gaps:?}");
        };
        check_rejected(&debug, "");
        let mut release_only = debug.clone();
        release_only.as_object_mut().unwrap().remove("verifiedGoogleServicesDebug");
        release_only["verifiedGoogleServicesRelease"] = true.into();
        check_rejected(&release_only, feature);
        for (field, value) in [
            ("verifiedGoogleServicesDebug", false.into()), ("verifiedGoogleServicesDebug", "true".into()),
            ("kind", "androidLibrary".into()), ("plugins", serde_json::json!([])),
            ("variant", "demoDebug".into()), ("variant", "release".into()),
        ] {
            let mut model = debug.clone();
            model[field] = value;
            check_rejected(&model, feature);
        }
        for edge in [
            "task :app:processDebugGoogleServices wired to :app:compileDebugKotlin",
            "task :app:processDebugGoogleServices wired to :app:mergeReleaseResources",
            "task :app:processReleaseGoogleServices wired to :app:mergeReleaseResources",
            "task :app:processDebugGoogleServices wired to :other:mergeDebugResources",
            "task :other:processDebugGoogleServices wired to :app:mergeDebugResources",
        ] {
            let mut model = debug.clone();
            model["extraWork"] = serde_json::json!([edge]);
            assert!(blocked(&model, feature).iter().any(|g| g.contains(edge)), "{edge}");
        }
        for (kind, dir) in [("assets", "processDebugGoogleServices"), ("res", "processDebugGoogleServices/extra"),
            ("res", "processReleaseGoogleServices")] {
            let mut model = debug.clone();
            model["variantSources"] = serde_json::json!({(kind): [format!("ROOT/app/build/generated/res/{dir}")]});
            assert!(blocked(&model, feature).iter().any(|g| g.contains(dir)), "{kind} {dir}");
        }
    }

    #[test]
    fn stability_analyzer_hot_reload_and_google_services_edges() {
        let sa = "com.skydoves.compose.stability.gradle.StabilityAnalyzerGradlePlugin";
        let hr = "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin";
        let sa_hash = separate_tool(sa).unwrap().0;
        let hr_hash = separate_tool(hr).unwrap().0;
        let mut model = serde_json::json!({
            "plugins": [sa, hr],
            "inactiveTools": {(sa): sa_hash, (hr): hr_hash},
        });
        let mut advice = vec![];
        assert!(unknown_plugins(&model, &mut advice).is_empty());
        assert_eq!(advice.len(), 2);
        assert!(advice[0].contains("Compose Stability Analyzer 0.15.0"));
        assert!(advice[1].contains("Compose Hot Reload 1.2.0"));
        // Reject unreviewed 1.3.0 hot-reload hash.
        model["inactiveTools"][hr] = "abb183dc8ac26d6576bdc4c0e658ef3d33b09c861909fa07b0ef518b7da45611".into();
        assert_eq!(unknown_plugins(&model, &mut vec![]), ["ComposeHotReloadPlugin"]);

        // A task name and the feature alone cannot prove the task actions are safe.
        let gs = r#"{"plugins":["com.google.gms.googleservices.GoogleServicesPlugin"],"extraWork":["task :app:processDebugGoogleServices wired to :app:extractDeepLinksDebug","task :app:processDebugGoogleServices wired to :app:mapDebugSourceSetPaths","task :app:processDebugGoogleServices wired to :app:mergeDebugResources","task :app:processDebugGoogleServices wired to :app:packageDebugResources"]}"#;
        assert!(gaps_with(gs, "googleServices {}").iter().any(|g| g.contains("processDebugGoogleServices")));
        assert!(gaps(gs).iter().any(|g| g.contains("processDebugGoogleServices")));
        let mut release: Value = serde_json::from_str(&gs.replace("Debug", "Release")).unwrap();
        release["kind"] = "androidApplication".into();
        release["variant"] = "release".into();
        let blocked = |model: &Value, feature| gaps_with(&model.to_string(), feature).iter().any(|g| g.contains("processReleaseGoogleServices"));
        assert!(blocked(&release, "googleServices {}"));
        release["verifiedGoogleServicesRelease"] = true.into();
        assert!(!blocked(&release, "googleServices {}"));
        assert!(blocked(&release, ""));
        // Verified Google Services 4.6.0 release resource output directory is accepted only when verified.
        release["variantSources"] = serde_json::json!({"res": ["ROOT/app/build/generated/res/processReleaseGoogleServices"]});
        let has_res_gap = |model: &Value, feature| gaps_with(&model.to_string(), feature).iter()
            .any(|g| g.contains("generated/res/processReleaseGoogleServices"));
        assert!(!has_res_gap(&release, "googleServices {}"));
        assert!(has_res_gap(&release, ""));
        let mut unverified_res = release.clone();
        unverified_res["verifiedGoogleServicesRelease"] = false.into();
        assert!(has_res_gap(&unverified_res, "googleServices {}"));
        let mut wrong_kind = release.clone();
        wrong_kind["variantSources"] = serde_json::json!({"assets": ["ROOT/app/build/generated/res/processReleaseGoogleServices"]});
        assert!(has_res_gap(&wrong_kind, "googleServices {}"));
        let mut nested_res = release.clone();
        nested_res["variantSources"] = serde_json::json!({"res": ["ROOT/app/build/generated/res/processReleaseGoogleServices/extra"]});
        assert!(has_res_gap(&nested_res, "googleServices {}"));
        release["extraWork"].as_array_mut().unwrap().push("task :app:processReleaseGoogleServices wired to :app:compileReleaseKotlin".into());
        assert!(blocked(&release, "googleServices {}"));
    }

    #[test]
    fn lint_policy_settings_fail_closed_on_drift() {
        let model = r#"{"android":{"lint":{"baseline":"lint-baseline.xml","lintConfig":"custom-lint.xml","ignoreTestSources":true,"checkAllWarnings":true,"ignoreWarnings":false,"disable":["A"],"enable":["B"],"checkOnly":["C"],"fatal":["D"],"error":["E"],"warning":["F"],"informational":["G"]}}}"#;
        let xdl = r#"lint { baseline "lint-baseline.xml", lintConfig "custom-lint.xml", ignoreTestSources true, checkAllWarnings true, disable ["A"], enable ["B"], checkOnly ["C"], fatal ["D"], error ["E"], warning ["F"], informational ["G"] }"#;
        assert!(gaps_with(model, xdl).is_empty(), "{:?}", gaps_with(model, xdl));
        for malformed in [r#"{"ignoreWarnings":"false"}"#, r#"{"enable":[42]}"#, r#"{"error":"E"}"#] {
            let change = format!(r#"{{"android":{{"lint":{malformed}}}}}"#);
            assert!(gaps_with(&change, "").iter().any(|g| g.contains("lint ")));
        }
        assert!(gaps_with(r#"{"android":{"lint":{}}}"#, "lint { ignoreWarnings true }").iter().any(|g| g.contains("lint ignoreWarnings")));
        for drop_piece in [
            r#"ignoreTestSources true, "#,
            r#"lintConfig "custom-lint.xml", "#,
            r#"checkAllWarnings true, "#,
            r#"enable ["B"], "#,
            r#"checkOnly ["C"], "#,
            r#"fatal ["D"], "#,
            r#"error ["E"], "#,
            r#"warning ["F"], "#,
            r#"informational ["G"]"#,
        ] {
            let drifted = xdl.replace(drop_piece, "");
            let found = gaps_with(model, &drifted);
            assert!(found.iter().any(|g| g.contains("lint ")), "{drop_piece}: {found:?}");
        }
    }
}
