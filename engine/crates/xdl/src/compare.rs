//! Compares what the build files say with what Gradle knows, module by module and value by value. Nothing is passed
//! over: a value that is only on one side is a line in the result, with a reason where one is known.

use crate::convert::{internal, is_hot_reload_dev, metro_runtime, EXCLUDES, MERGES, PLUGIN_ARGUMENTS};
use crate::outside::Given;
use crate::project::{Android, Module, Metro, ModuleKind, On, Project};
use serde_json::Value as Json;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub module: String,
    /// `namespace`, or `dependency implementation`.
    pub what: String,
    /// None when only the other side has it.
    pub gradle: Option<String>,
    pub tandoor: Option<String>,
    /// Why they may differ; empty when nobody knows.
    pub reason: &'static str,
}

impl Line {
    pub fn same(&self) -> bool {
        self.gradle == self.tandoor
    }
}

struct Compare<'p> {
    p: &'p Project,
    m: &'p Module,
    out: Vec<Line>,
}

/// Every compared value of every module that is in the model or in the project.
pub fn compare(model: &Json, p: &Project) -> Vec<Line> {
    let mut out = vec![];
    let theirs: Vec<&Json> = model["modules"].as_array().into_iter().flatten().filter(|m| m["kind"].as_str().is_some_and(|k| k != "none")).collect();
    for t in &theirs {
        let path = t["path"].as_str().unwrap_or_default();
        let Some(m) = p.module(path) else {
            out.push(Line { module: path.into(), what: "module".into(), gradle: Some("exists".into()), tandoor: None, reason: "" });
            continue;
        };
        let mut c = Compare { p, m, out: vec![] };
        c.dependencies(t, model["root"].as_str().unwrap_or_default());
        c.settings(t);
        out.append(&mut c.out);
    }
    for m in p.modules.iter().filter(|m| !theirs.iter().any(|t| t["path"] == m.path.as_str())) {
        out.push(Line { module: m.path.clone(), what: "module".into(), gradle: None, tandoor: Some("exists".into()), reason: "" });
    }
    out
}

/// Compare a single module without re-comparing its already resolved class paths.
pub fn settings(t: &Json, p: &Project, m: &Module) -> Vec<Line> {
    let mut c = Compare { p, m, out: vec![] };
    c.settings(t);
    c.out
}

fn texts(v: &Json) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Json::as_str).map(String::from).collect()
}

fn shown(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

impl Compare<'_> {
    fn line(&mut self, what: &str, gradle: Option<String>, tandoor: Option<String>, reason: &'static str) {
        let reason = if gradle == tandoor { "" } else { reason };
        self.out.push(Line { module: self.m.path.clone(), what: what.into(), gradle, tandoor, reason });
    }

    /// Each value of two sets on its own.
    fn sets(&mut self, what: &str, gradle: Vec<String>, tandoor: Vec<String>, reason: impl Fn(&str, bool) -> &'static str) {
        let (a, b): (BTreeSet<_>, BTreeSet<_>) = (gradle.iter().cloned().collect(), tandoor.iter().cloned().collect());
        for v in a.union(&b) {
            let (g, k) = (a.contains(v), b.contains(v));
            self.line(what, g.then(|| v.clone()), k.then(|| v.clone()), reason(v, g));
        }
        for (list, set, gradle) in [(&gradle, &a, true), (&tandoor, &b, false)] {
            for v in set.iter().filter(|v| list.iter().filter(|x| x == v).count() > 1) {
                let twice = Some(format!("{v} (again)"));
                let reason = if gradle { "Gradle's script names it twice; once says the same" } else { "" };
                let (g, k) = if gradle { (twice, None) } else { (None, twice) };
                self.line(what, g, k, reason);
            }
        }
    }

    fn dependencies(&mut self, t: &Json, root: &str) {
        let mut theirs = vec![];
        for (c, all) in t["declared"].as_object().into_iter().flatten().filter(|c| !internal(c.0) && !is_hot_reload_dev(t, c.0)) {
            for d in all.as_array().into_iter().flatten() {
                if c == "androidTestUtil" {
                    if let Some(files) = crate::convert::device_helper_files(root, &self.m.dir, &d["files"]) {
                        theirs.extend(files.into_iter().map(|path| format!("androidTestUtil: {path}")));
                        continue;
                    }
                }
                if self.m.features.metro.is_some() && metro_runtime(c, d["lib"].as_str().unwrap_or("")) {
                    continue;
                }
                if t["testFixtures"] == true && d["module"].as_str() == Some(self.m.path.as_str())
                    && (c == "testFixturesApi" && d["testFixtures"] != true
                        || matches!(c.as_str(), "testImplementation" | "androidTestImplementation") && d["testFixtures"] == true) {
                    continue;
                }
                let on = d["module"].as_str().or(d["lib"].as_str()).map_or_else(|| d.to_string(), String::from);
                let on = if d["testFixtures"] == true { format!("testFixtures({on})") } else { on };
                let bom = if d["bom"] == true { "BOM " } else { "" };
                let mut exclude = texts(&d["exclude"]);
                exclude.sort();
                let exclude = if exclude.is_empty() { String::new() } else { format!(" without {}", exclude.join(", ")) };
                let artifact = d["artifactType"].as_str().map_or(String::new(), |e| format!("@{e}{}", d["classifier"].as_str().unwrap_or("")));
                theirs.push(format!("{c}: {bom}{on}{artifact}{exclude}"));
            }
        }
        let mut ours: Vec<String> = self.m.dependencies.iter().filter(|d| d.via != Some("metro")).map(|d| {
            let on = match &d.on {
                On::Module(m) => m.clone(),
                On::Library(l) => l.to_string(),
                On::Platform(l) => format!("BOM {l}"),
                On::File(f) => f.clone(),
            };
            let on = if d.test_fixtures { format!("testFixtures({on})") } else { on };
            let mut exclude: Vec<_> = d.exclude.iter().map(|(g, n)| n.as_ref().map_or(g.clone(), |n| format!("{g}:{n}"))).collect();
            exclude.sort();
            let exclude = if exclude.is_empty() { String::new() } else { format!(" without {}", exclude.join(", ")) };
            let artifact = d.artifact.as_ref().map_or(String::new(), |a| format!("@{}{}", a.extension, a.classifier.as_deref().unwrap_or("")));
            format!("{}: {on}{artifact}{exclude}", d.configuration())
        }).collect();
        // Gradle has configurations for these; here they are settings.
        if let Some(a) = &self.m.android {
            ours.extend(a.desugaring.iter().map(|l| format!("coreLibraryDesugaring: {l}")));
            ours.extend(a.tested_app.iter().map(|m| format!("testedApks: {m}")));
        }
        let named = |on: &On| match on { On::Module(m) | On::File(m) => m.clone(), On::Library(l) => l.to_string(), _ => String::new() };
        ours.extend(self.m.lint.checks.iter().map(|x| format!("lintChecks: {}", named(x))));
        ours.extend(self.m.testing.helpers.iter().map(|x| format!("androidTestUtil: {}", named(x))));
        ours.extend(self.m.lint.publish.iter().map(|m| format!("lintPublish: {m}")));
        ours.extend(self.m.features.baseline_profile.iter().filter_map(|b| b.from.as_ref()).map(|m| format!("baselineProfile: {m}")));
        // The standard library is on the compile classpath even where the model does not list it as declared.
        let std = format!("org.jetbrains.kotlin:kotlin-stdlib:{}", self.p.kotlin_version);
        let compiled = t["compile"].as_array().into_iter().flatten().any(|l| l["lib"] == std.as_str());
        self.sets("dependency", theirs, ours, |v, gradle| {
            if !gradle && compiled && v.ends_with(&std) { "the Kotlin plugin adds it late: it is on Gradle's compile classpath, but not among the declared" } else { "" }
        });
    }

    fn switch(&self, g: &Option<Given<bool>>) -> bool {
        g.as_ref().is_some_and(|g| self.p.outside.switch(g).unwrap_or(false))
    }

    fn settings(&mut self, t: &Json) {
        let m = self.m;
        let kind = match m.kind {
            _ if m.is_asset_pack() => "assetPack",
            _ if m.is_feature() => "dynamicFeature",
            ModuleKind::AndroidApplication => "androidApplication",
            ModuleKind::AndroidLibrary => "androidLibrary",
            ModuleKind::AndroidTest => "androidTest",
            ModuleKind::JvmLibrary => "jvmLibrary",
        };
        self.line("kind", shown(&t["kind"]), Some(kind.into()), "");
        self.line("dir", shown(&t["dir"]), Some(m.dir.clone()), "");
        if let Some(p) = &m.features.asset_pack {
            self.line("packName", shown(&t["pack"]["name"]), Some(p.name.clone()), "");
            self.line("deliveryType", shown(&t["pack"]["delivery"]), Some(p.delivery.clone()), "");
            return;
        }
        self.features(t);
        let (g, k) = (&t["android"], &m.android);
        if let (true, Some(a)) = (g.is_object(), k) {
            self.android(g, a, crate::convert::selected_type(t));
            if t["kind"] == "androidLibrary" {
                self.line("androidResources", Some((g["androidResources"] != false).to_string()), Some(a.android_resources.to_string()), "");
            }
        }
        if t["kaptOptions"].is_object() || m.kotlin.kapt.is_some() {
            let opts = &t["kaptOptions"];
            let ours = m.kotlin.kapt.clone().unwrap_or_default();
            self.line("kapt correctErrorTypes", shown(&opts["correctErrorTypes"]), Some(ours.correct_error_types.to_string()), "");
            self.line("kapt useBuildCache", shown(&opts["useBuildCache"]), Some(ours.use_build_cache.to_string()), "");
            // Values may contain secrets. Compare the entire map but only report whether it matches.
            let same = opts["arguments"] == serde_json::json!(ours.arguments);
            self.line("kapt arguments", Some("configured".into()), Some(if same { "configured" } else { "different" }.into()), "");
            // Older models only accepted Gradle's implicit --source.
            let same = t["tasks"].get("kapt").map_or(ours.javac_options.is_empty(),
                |task| task["javacOptions"] == serde_json::json!(ours.javac_options));
            self.line("kapt javacOptions", Some("configured".into()), Some(if same { "configured" } else { "different" }.into()), "");
        }
        let tasks = &t["tasks"];
        let k = &tasks["kotlin"];
        if k.is_object() {
            self.line("java source", shown(&tasks["java"]["source"]), Some(m.java.to_string()), "");
            self.line("java target", shown(&tasks["java"]["target"]), Some(m.java.to_string()), "");
            self.line("kotlin jvmTarget", shown(&k["jvmTarget"]), Some(m.java.to_string()), "");
            let ours = m.kotlin.opt_in.iter().map(|o| format!("-opt-in={o}")).chain(m.kotlin.arguments.iter().cloned()).collect();
            let ours: Vec<String> = m.features.metro.iter().flat_map(|_| Metro::order()).chain::<Vec<String>>(ours).collect();
            let theirs = texts(&k["free"]).into_iter().chain(texts(&k["optIn"]).into_iter().map(|o| format!("-opt-in={o}"))).collect();
            self.sets("kotlin argument", theirs, ours, |v, gradle| if gradle && PLUGIN_ARGUMENTS.contains(&v) { "the Android Gradle plugin adds it by itself, no build script has it; it belongs to the compile step" } else { "" });
            let root = t["dir"].as_str().unwrap_or_default();
            let theirs = texts(&k["pluginOptions"]).iter().filter_map(|o| Some(o.strip_prefix("androidx.compose.compiler.plugins.kotlin:stabilityConfigurationPath=")?.rsplit('/').next()?.to_string())).collect();
            let ours = m.features.compose.iter().flat_map(|c| c.stability_files.iter().map(|f| f.rsplit('/').next().unwrap_or(f).to_string())).collect();
            self.sets("compose stability file", theirs, ours, |_, _| "");
            let odd = |(n, v): (&str, &str)| (!Metro::usual(n, v)).then(|| format!("{n}={v}"));
            let theirs = texts(&k["pluginOptions"]).iter().filter_map(|o| odd(o.strip_prefix(Metro::PLUGIN)?.strip_prefix(':')?.split_once('=')?)).collect();
            self.sets("metro option", theirs, m.features.metro.iter().flat_map(|x| x.told().filter_map(odd)).collect(), |_, _| "");
            // What the processors are told.
            let mut ours: Vec<String> = m.processor_options.iter().map(|(k, v)| format!("{k}={v}")).collect();
            if m.features.hilt.is_some() && kind != "jvmLibrary" {
                ours.extend([
                    "dagger.fastInit=enabled".into(),
                    "dagger.hilt.android.internal.disableAndroidSuperclassValidation=true".into(),
                    format!("dagger.hilt.android.internal.projectType={}", if kind == "androidApplication" { "APP" } else { "LIBRARY" }),
                    "dagger.hilt.internal.useAggregatingRootProcessor=false".into(),
                ]);
            }
            if let Some(r) = &m.features.room {
                if r.version < 3 {
                    ours.push(format!("room.generateKotlin={}", r.generate_kotlin));
                }
                ours.extend(r.schema_directory.iter().map(|d| format!("room.internal.schemaInput={root}/{d}")));
            }
            let mut theirs: BTreeSet<String> = tasks["ksp"]["options"].as_object().into_iter().flatten().map(|(k, v)| {
                let v = v.as_str().unwrap_or_default();
                // Only the end of a path is the same on two machines.
                let v = if k == "room.internal.schemaInput" { v.rfind(&format!("/{root}/")).map_or(v, |i| &v[i + 1..]) } else { v };
                format!("{k}={v}")
            }).collect();
            for arg in texts(&tasks["java"]["args"]) {
                let Some(rest) = arg.strip_prefix("-A") else { continue };
                let (k, v) = rest.split_once('=').unwrap_or((rest, ""));
                if !k.is_empty() {
                    theirs.insert(format!("{k}={v}"));
                }
            }
            self.sets("processor option", theirs.into_iter().collect(), ours, |v, _| if v.starts_with("room.internal.schemaOutput") { "a folder for Gradle's intermediate files" } else { "" });
        } else if tasks["java"].is_object() {
            if tasks["java"]["source"].is_string() {
                self.line("java source", shown(&tasks["java"]["source"]), Some(m.java.to_string()), "");
            }
            if tasks["java"]["target"].is_string() {
                self.line("java target", shown(&tasks["java"]["target"]), Some(m.java.to_string()), "");
            }
            let theirs: Vec<String> = texts(&tasks["java"]["args"]).into_iter().filter_map(|arg| {
                let rest = arg.strip_prefix("-A")?;
                let (k, v) = rest.split_once('=').unwrap_or((rest, ""));
                (!k.is_empty()).then(|| format!("{k}={v}"))
            }).collect();
            if !theirs.is_empty() || !m.processor_options.is_empty() {
                let ours: Vec<String> = m.processor_options.iter().map(|(k, v)| format!("{k}={v}")).collect();
                self.sets("processor option", theirs, ours, |_, _| "");
            }
        }
    }

    fn features(&mut self, t: &Json) {
        let f = &self.m.features;
        // Gradle scripts apply this plugin only when its file is there. A variant that may go without is the same then.
        let without = self.m.variants().iter().any(|v| t["variant"] == v.name.as_str() && self.m.without_google_services(&self.p.root, v));
        let ours = [
            ("ComposeCompilerGradleSubplugin", f.compose.is_some()),
            // Without Android, Hilt is only a processor.
            ("HiltGradlePlugin", f.hilt.is_some() && self.m.android.is_some()),
            ("RoomGradlePlugin", f.room.is_some()),
            ("SerializationGradleSubplugin", f.kotlin_serialization),
            ("ParcelizeSubplugin", f.parcelize),
            ("MetroGradleSubplugin", f.metro.is_some()),
            ("ProtobufPlugin", f.protobuf.is_some()),
            ("GoogleServicesPlugin", f.google_services.is_some() && !without),
            ("FirebasePerfPlugin", f.firebase_performance),
            ("CrashlyticsPlugin", f.crashlytics.is_some()),
            ("OssLicensesPlugin", f.oss_licenses),
            ("BaselineProfileWrapperPlugin", f.baseline_profile.is_some()),
            ("RoborazziPlugin", f.roborazzi),
        ];
        let plugins: Vec<String> = texts(&t["plugins"]).iter().map(|p| p.trim_end_matches("_Decorated").rsplit('.').next().unwrap_or(p).to_string()).collect();
        for (plugin, on) in ours {
            self.line(&format!("feature {plugin}"), Some(plugins.iter().any(|p| p == plugin).to_string()), Some(on.to_string()), "");
        }
    }

    fn android(&mut self, g: &Json, a: &Android, selected: Option<&str>) {
        self.line("namespace", shown(&g["namespace"]), Some(a.namespace.clone()), "");
        self.line("compileSdk", shown(&g["compileSdk"]), Some(a.compile_sdk.to_string()), "");
        self.line("compileSdkMinor", g["compileSdkMinor"].as_i64().filter(|n| *n != 0).map(|n| n.to_string()), a.compile_sdk_minor.map(|n| n.to_string()), "");
        self.line("minSdk", shown(&g["minSdk"]), Some(a.min_sdk.to_string()), "");
        self.line("targetSdk", shown(&g["targetSdk"]), a.target_sdk.map(|n| n.to_string()), "");
        self.line("applicationId", shown(&g["applicationId"]), a.application_id.clone(), "");
        let code = a.version_code.as_ref().and_then(|c| self.p.outside.number(c).ok());
        self.line("versionCode", shown(&g["versionCode"]), code.map(|n| n.to_string()), "");
        self.line("versionName", shown(&g["versionName"]), a.version_name.as_ref().and_then(|v| self.p.outside.text(v).ok()), "");
        self.line("build tools", shown(&g["buildTools"]), self.p.android_build_tools.clone(), "");
        self.line("resourcePrefix", shown(&g["resourcePrefix"]), a.resource_prefix.clone(), "");
        self.line("desugaring", shown(&g["desugar"]), Some(a.desugaring.is_some().to_string()), "");
        // Their order counts: it gives the resources of a feature their numbers.
        for (name, ours) in [("dynamicFeatures", &a.dynamic_features), ("assetPacks", &a.asset_packs)] {
            self.line(name, Some(texts(&g[name]).join(" ")), Some(ours.join(" ")), "");
        }
        let on = |b: bool| b.then(|| "true".to_string());
        // Gradle has nothing where nothing was said, and that is off.
        self.line("compose", shown(&g["features"]["compose"]).filter(|v| v == "true"), on(self.m.features.compose.is_some()), "only the compiler plugin is applied; the setting of the Android plugin is off, and Tandoor has no such second switch");
        self.line("BuildConfig", shown(&g["features"]["buildConfig"]).filter(|v| v == "true"), on(a.build_config.is_some()), "");
        self.line("aidl", shown(&g["features"]["aidl"]).filter(|v| v == "true"), on(self.m.features.aidl), "");
        self.line("dataBinding", shown(&g["features"]["dataBinding"]).filter(|v| v == "true"), on(self.m.features.data_binding.is_some()), "");
        if self.m.kind == ModuleKind::AndroidTest {
            self.line("selfInstrumenting", shown(&g["selfInstrumenting"]).filter(|v| v == "true"), on(a.self_instrumenting), "");
            if let Some(target) = shown(&g["targetProjectPath"]) {
                self.line("targetProjectPath", Some(target), a.tested_app.clone(), "");
            }
        }

        let theirs: Vec<Vec<Option<String>>> = g["flavors"].as_array().into_iter().flatten().map(|f| ["name", "dimension", "idSuffix", "nameSuffix"].iter().map(|k| shown(&f[*k])).collect()).collect();
        let text = |v: Vec<Option<String>>| v.into_iter().map(|x| x.unwrap_or("-".into())).collect::<Vec<_>>().join(" ");
        let ours = a.flavors.iter().map(|f| text(vec![Some(f.name.clone()), Some(f.dimension.clone()), f.application_id_suffix.clone(), f.version_name_suffix.clone()]));
        self.sets("flavor", theirs.into_iter().map(text).collect(), ours.collect(), |_, _| "");

        let covered = |name: &str| self.m.features.coverage.as_ref().is_some_and(|c| c.measured_in.iter().any(|m| m == name));
        let row = |name: &str, debuggable: bool, minify: bool, id: Option<String>, coverage: bool| {
            format!("{name}{}{}{}{}", if debuggable { " debuggable" } else { "" }, if minify { " minify" } else { "" }, id.map(|i| format!(" {i}")).unwrap_or_default(), if coverage { " coverage" } else { "" })
        };
        let theirs = g["buildTypes"].as_array().into_iter().flatten().map(|b| {
            row(b["name"].as_str().unwrap_or_default(), b["debuggable"] == true, b["minify"] == true, shown(&b["idSuffix"]), b["coverage"] == true)
        });
        let ours = a.build_types.iter().map(|b| row(&b.name, b.debuggable, self.switch(&b.minify), b.application_id_suffix.clone(), covered(&b.name)));
        let (theirs, ours) = (theirs.collect(), ours.collect());
        let baseline = self.m.features.baseline_profile.is_some();
        let omitted = |name: &str| baseline && crate::convert::profile_build_type(name) && selected != Some(name)
            && !a.build_types.iter().any(|b| b.name == name);
        self.sets("build type", theirs, ours, |v, gradle| {
            if gradle && omitted(v.split_whitespace().next().unwrap_or_default()) { "the baseline profile plugin makes it for itself; the feature baselineProfile stands for it" } else { "" }
        });

        if let Some(types) = g["buildTypes"].as_array() {
            // The model describes one variant. A project written by hand also has the types that
            // Gradle's plugins make for the other variants, which are compared when they are selected.
            let known = selected.is_some_and(|s| types.iter().any(|b| b["name"] == s));
            for b in types {
                let Some(name) = b["name"].as_str().filter(|name| !omitted(name)) else { continue };
                let ours = a.build_types.iter().find(|bt| bt.name == name).and_then(|bt| bt.profileable);
                if baseline && crate::convert::profile_build_type(name) && selected == Some(name) || b["profileable"] == true || ours.is_some() {
                    self.line(&format!("profileable {name}"), shown(&b["profileable"]), ours.map(|v| v.to_string()),
                        if known && selected != Some(name) { "it belongs to another variant than the one this model describes" } else { "" });
                }
            }
            self.sets("pseudoLocalesEnabled",
                types.iter().filter(|b| b["pseudoLocalesEnabled"] == true).filter_map(|b| shown(&b["name"])).collect(),
                a.build_types.iter().filter(|b| b.pseudo_locales_enabled).map(|b| b.name.clone()).collect(), |_, _| "");
        }
        let p = &g["packaging"];
        let more = |own: &[&str], ours: &[String]| own.iter().map(|x| x.to_string()).chain(ours.iter().cloned()).collect::<Vec<_>>();
        self.sets("packaging exclude", texts(&p["excludes"]), more(&EXCLUDES, &a.packaging.resource_excludes), |_, _| "");
        self.sets("packaging pickFirst", texts(&p["pickFirsts"]), a.packaging.resource_pick_first.clone(), |_, _| "");
        self.sets("packaging merge", texts(&p["merges"]), more(&MERGES, &a.packaging.resource_merge), |_, _| "");
        self.line("compressed native libraries", shown(&p["legacyJni"]).filter(|v| v == "true"), on(a.packaging.compress_native), "");
        self.line("compressed dex files", shown(&p["legacyDex"]), a.packaging.compress_dex.map(|v| v.to_string()), "");
        if self.m.kind == ModuleKind::AndroidApplication {
            self.line("generateLocaleConfig", shown(&p["generateLocaleConfig"]).filter(|v| v == "true"), on(a.packaging.generate_locale_config), "");
            let density = &g["splits"]["density"];
            let ours = &a.splits.density;
            if density["enable"] == true || ours.enable {
                self.line("splits density enable", on(density["enable"] == true), on(ours.enable), "");
                self.sets("splits density include", texts(&density["include"]), ours.densities(), |_, _| "");
                self.line("splits density compatibleScreens", Some(texts(&density["compatibleScreens"]).join(" ")), Some(ours.compatible_screens.join(" ")), "");
                self.line("splits density universalApk", on(density["universalApk"] != false), on(ours.universal_apk), "");
            }
            for (axis, offsets, names) in [
                ("abi", &a.splits.abi.version_code_offsets, &a.splits.abi.version_names),
                ("density", &ours.version_code_offsets, &ours.version_names),
            ] {
                let model = &g["splits"][axis];
                for (field, values) in [("versionCodeOffsets", serde_json::json!(offsets)), ("versionNames", serde_json::json!(names))] {
                    let pairs = |map: &Json| map.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={v}")).collect();
                    self.sets(&format!("splits {axis} {field}"), pairs(&model[field]), pairs(&values), |_, _| "");
                }
            }
            if g["splits"]["abi"].is_object() || a.splits.abi.enable {
                let g_abi = &g["splits"]["abi"];
                let g_on = g_abi["enable"] == true;
                self.line("splits abi enable", on(g_on), on(a.splits.abi.enable), "");
                if g_on || a.splits.abi.enable {
                    self.sets("splits abi include", if g_on { texts(&g_abi["include"]) } else { vec![] }, a.splits.abi.abis(), |_, _| "");
                    self.line("splits abi universalApk", on(g_on && g_abi["universalApk"] == true), on(a.splits.abi.enable && a.splits.abi.universal_apk), "");
                }
            }
        }
        let b = &a.bundle;
        for (n, v) in [("splitAbi", b.split_abi), ("splitDensity", b.split_density), ("splitLanguage", b.split_language), ("archive", b.archive), ("libraries", b.libraries)] {
            self.line(&format!("bundle {n}"), shown(&g["bundle"][n]).filter(|v| v == "false"), v.filter(|v| !v).map(|v| v.to_string()), "");
        }
    }
}
