//! Writes build files from what Gradle knows about a project (the JSON of `engine/import/model.init.gradle`).
//!
//! Every setting and every dependency becomes a fact: a path and a value. Then each fact goes to the most general
//! place where it is true: a default for a trait, a kind of module or a feature; a preset, for what the modules with
//! the same convention plugin share; and else the module's own file. The result says the same as the model, or a note
//! says what is left out and why.

use crate::catalog::{Catalog, Library};
use crate::diag::Diag;
use crate::edit::{element_type, rank, record, segments, Seg};
use crate::eval::{literal, Scoped};
use crate::format::lay_out;
use crate::project::{upper, ComposeResources, Kmp, Metro, FILE};
use crate::schema::{Schema, Ty};
use crate::syntax::{quote, Value};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};

pub struct Converted {
    /// Relative paths and texts, the project file first.
    pub files: Vec<(String, String)>,
    /// What the files do not say, and what a person should look at.
    pub notes: Vec<String>,
}

/// Android's own exclude patterns, which every model repeats.
pub const EXCLUDES: [&str; 32] = [
    "/META-INF/LICENSE", "/META-INF/LICENSE.txt", "/META-INF/MANIFEST.MF", "/META-INF/**/MANIFEST.MF", "/META-INF/NOTICE",
    "/META-INF/NOTICE.txt", "/META-INF/*.DSA", "/META-INF/*.EC", "/META-INF/*.SF", "/META-INF/*.RSA", "/META-INF/maven/**",
    "/META-INF/proguard/*", "/META-INF/com.android.tools/**", "/NOTICE", "/NOTICE.txt", "/LICENSE.txt", "/LICENSE",
    "**/.svn/**", "**/CVS/**", "**/SCCS/**", "**/.*/**", "**/.*", "**/*~", "**/thumbs.db", "**/picasa.ini",
    "**/about.html", "**/package.html", "**/overview.html", "**/protobuf.meta", "**/_*", "**/_*/**", "**/*.kotlin_metadata",
];
pub const MERGES: [&str; 2] = ["/META-INF/services/**", "jacoco-agent.properties"];

/// Arguments that the Android Gradle plugin adds by itself; they belong to the compile step, not to the build file.
pub(crate) const PLUGIN_ARGUMENTS: [&str; 2] = ["-Xuse-inline-scopes-numbers", "-Xallow-unstable-dependencies"];

const HOT_RELOAD_PLUGIN: &str = "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin";
const HOT_RELOAD_ARGUMENT: &str = "-P=plugin:androidx.compose.compiler.plugins.kotlin:generateFunctionKeyMetaAnnotations=true";

/// Kotlin arguments in one form, to compare them: `-name=value` in one piece, one marker for each `-opt-in`,
/// and without what goes without saying. `x` is Gradle's view of the KMP module they belong to.
pub fn kotlin_arguments(x: &Json, given: impl IntoIterator<Item = String>) -> Vec<String> {
    let release = x["versions"]["kotlin"].as_str().and_then(|v| v.rsplit_once('.')).map_or("", |v| v.0);
    let metro = x["kmp"]["metro"].is_object();
    let hot_reload = list(x, "plugins").any(|p| p == HOT_RELOAD_PLUGIN);
    let mut out: Vec<String> = vec![];
    let mut given = given.into_iter();
    while let Some(mut arg) = given.next() {
        if matches!(arg.as_str(), "-P" | "-opt-in" | "-language-version" | "-api-version" | "-jvm-default") {
            if let Some(value) = given.next() { arg = format!("{arg}={value}"); }
        }
        let each: Vec<String> = match arg.strip_prefix("-opt-in=") {
            Some(names) => names.split(',').map(|n| format!("-opt-in={n}")).collect(),
            None => vec![arg],
        };
        for arg in each {
            let implied = PLUGIN_ARGUMENTS.contains(&arg.as_str())
                || metro && Metro::order().contains(&arg)
                || hot_reload && arg == HOT_RELOAD_ARGUMENT
                || arg == "-jvm-default=enable"
                || arg.strip_prefix("-language-version=").or(arg.strip_prefix("-api-version=")) == Some(release);
            if !implied && !out.contains(&arg) { out.push(arg); }
        }
    }
    out
}

/// Whether Compose Hot Reload adds an argument to this module's compilations that Tandoor leaves out.
pub fn hot_reload_argument(x: &Json) -> bool {
    let targets = x["kmp"]["targets"].as_object().into_iter().flat_map(|t| t.values());
    list(x, "plugins").any(|p| p == HOT_RELOAD_PLUGIN)
        && targets.flat_map(|t| t["kotlin"].as_object().into_iter().flat_map(|c| c.values()))
            .any(|c| list(c, "free").any(|a| a.as_str() == HOT_RELOAD_ARGUMENT.strip_prefix("-P=")))
}

/// The compiler options of a KMP module or of one of its compilations, as Gradle has them.
pub fn gradle_kotlin_arguments(x: &Json, options: &Json) -> Vec<String> {
    let text = |key: &str, name: &str| options[key].as_str().map(|v| format!("-{name}={v}"));
    let given = list(options, "free").filter_map(Json::as_str).map(String::from)
        .chain(list(options, "optIn").filter_map(Json::as_str).map(|n| format!("-opt-in={n}")))
        .chain((options["progressive"] == true).then(|| "-progressive".into()))
        .chain(text("language", "language-version")).chain(text("api", "api-version"))
        .chain(text("jvmDefault", "jvm-default").map(|v| v.to_lowercase().replace('_', "-")));
    kotlin_arguments(x, given)
}

/// The compiler options that all compilations of a KMP module have, which is all a build file can say, and whether
/// warnings are errors in all of them. Older models only have what the build script says for the whole module.
fn common_kotlin_options(x: &Json) -> (Vec<String>, bool) {
    let k = &x["kmp"];
    let mut each: Vec<&Json> = k["targets"].as_object().into_iter().flat_map(|t| t.values())
        .flat_map(|t| t["kotlin"].as_object().into_iter().flat_map(|c| c.values())).collect();
    if each.is_empty() { each.push(&k["kotlinOptions"]); }
    let lists: Vec<Vec<String>> = each.iter().map(|o| gradle_kotlin_arguments(x, o)).collect();
    let common = lists[0].iter().filter(|a| lists.iter().all(|l| l.contains(a))).cloned().collect();
    (common, each.iter().all(|o| o["warningsAsErrors"] == true))
}

/// What only the compile steps show.
const COMPILER: [&str; 4] = ["kotlin.", "java", "compose.", "processorOptions"];

/// The end of a plugin's class name, and Tandoor's word for it. An empty word: it has no part in building the app.
const PLUGINS: [(&str, &str); 32] = [
    ("ComposeCompilerGradleSubplugin", "compose"),
    ("HiltGradlePlugin", "hilt"),
    ("RoomGradlePlugin", "room"),
    ("SerializationGradleSubplugin", "kotlinSerialization"),
    ("ParcelizeSubplugin", "parcelize"),
    ("MetroGradleSubplugin", "metro"),
    ("ProtobufPlugin", "protobuf"),
    ("GoogleServicesPlugin", "googleServices"),
    ("FirebasePerfPlugin", "firebasePerformance"),
    ("CrashlyticsPlugin", "crashlytics"),
    ("OssLicensesPlugin", "ossLicenses"),
    ("BaselineProfileConsumerPlugin", "baselineProfile"),
    ("BaselineProfileProducerPlugin", "baselineProfile"),
    ("RoborazziPlugin", "roborazzi"),
    ("BaselineProfileAppTargetPlugin", ""),
    ("BaselineProfileWrapperPlugin", ""),
    ("KspGradleSubplugin", ""),
    ("Kapt3GradleSubplugin", ""),
    ("BuildMetricsPlugin", ""),
    ("KotlinBaseApiPlugin", ""),
    ("KotlinPluginWrapper", ""),
    ("KotlinMultiplatformPluginWrapper", ""),
    ("KotlinAndroidPluginWrapper", ""),
    ("ScriptingGradleSubplugin", ""),
    ("ScriptingKotlinGradleSubplugin", ""),
    ("OsDetectorPlugin", ""),
    ("LintPlugin", ""),
    ("SpotlessPlugin", "-"),
    ("DependencyGuardPlugin", "-"),
    ("DependencyAnalysisPlugin", "-"),
    ("SortDependenciesPlugin", "-"),
    ("DokkaPlugin", "-"),
];

/// The plugins of a module that Tandoor does not know, so nobody can say what they add to an app.
pub fn unknown_plugins(m: &Json) -> Vec<String> {
    let class = |p: &str| p.trim_end_matches("_Decorated").rsplit('.').next().unwrap_or(p).to_string();
    let known = |p: &str| {
        let p = p.trim_end_matches("_Decorated");
        if !p.contains('.') { return false; }
        let name = class(p);
        if p.starts_with("org.gradle.") {
            if matches!(p, "org.gradle.api.plugins.ApplicationPlugin" |
                "org.gradle.api.distribution.plugins.DistributionBasePlugin" |
                "org.gradle.api.distribution.plugins.DistributionPlugin") {
                return m["kind"] == "jvmLibrary";
            }
            return matches!(name.as_str(), "HelpTasksPlugin" | "SoftwareReportingTasksPlugin" | "BuildInitPlugin" | "WrapperPlugin"
                | "LifecycleBasePlugin" | "BasePlugin" | "JvmEcosystemPlugin" | "ReportingBasePlugin" | "JvmToolchainsPlugin"
                | "JavaBasePlugin" | "TestSuiteBasePlugin" | "JvmTestSuitePlugin" | "JavaPlugin" | "JavaLibraryPlugin" | "JavaTestFixturesPlugin");
        }
        if p == "com.android.build.gradle.AndroidKaptPlugin" { return true; }
        if p.starts_with("com.android.build.gradle.") && matches!(name.as_str(), "VersionCheckPlugin" | "AndroidBasePlugin" | "LibraryPlugin" | "AppPlugin" | "TestPlugin" | "DynamicFeaturePlugin" | "AssetPackPlugin" | "KotlinMultiplatformAndroidPlugin") { return true; }
        if p == "app.cash.sqldelight.gradle.SqlDelightPlugin" && crate::sqldelight::model(m).is_some() { return true; }
        if p == crate::paparazzi::PLUGIN { return crate::paparazzi::importable(m).is_ok(); }
        if p == COMPOSE_PLUGIN {
            // Root plugins are listed on the build, with their settings on the root module.
            let module = list(m, "modules").find(|x| x["path"] == ":").unwrap_or(m);
            return compose_resources(module).is_some()
                || compose_resources_disabled(module)
                || compose_desktop_verified(module);
        }
        // A generic compiler integration does not by itself prove its Gradle
        // wrapper has no other effects. Recognize these standard wrappers
        // only when the selected task reports the expected implementation.
        let tool = match p {
            "org.jetbrains.kotlin.allopen.gradle.AllOpenGradleSubplugin" => Some("allopen"),
            "org.jetbrains.kotlin.noarg.gradle.NoArgGradleSubplugin" => Some("noarg"),
            _ => None,
        };
        if let Some(name) = tool {
            return list(&m["tasks"]["kotlin"], "compilerPlugins").any(|c| {
                c["wrapper"].as_str().is_some_and(|w| w.trim_end_matches("_Decorated") == p)
                    && c["id"] == format!("org.jetbrains.kotlin.{name}")
                    && c["dep"].as_str().is_some_and(|d| d.starts_with(&format!("org.jetbrains.kotlin:kotlin-{name}-compiler-plugin-embeddable:")))
            });
        }
        PLUGINS.iter().any(|x| x.0 == name)
    };
    list(m, "plugins").filter_map(Json::as_str).filter(|p| !known(p)).map(class).collect()
}

/// The plugins that run ktlint and detekt, and Tandoor's word for each. The model says whether Tandoor has words for all that they do.
pub const STATIC_TOOLS: [(&str, &str); 3] = [
    ("io.gitlab.arturbosch.detekt.DetektPlugin", "detekt"),
    ("org.jlleitschuh.gradle.ktlint.KtlintPlugin", "ktlint"),
    ("org.jlleitschuh.gradle.ktlint.KtlintBasePlugin", "ktlint"),
];

/// Why the build files cannot say what Gradle's ktlint or detekt does here. Empty: they can.
pub fn static_tool_gaps(tool: &Json) -> Vec<String> {
    let mut odd: Vec<String> = list(tool, "odd").filter_map(Json::as_str).map(Into::into).collect();
    if !tool["odd"].is_array() {
        odd.push("the model does not say what it does".into());
    } else if odd.is_empty() && !text(tool, "version").is_some_and(|v| v.starts_with("1.")) {
        odd.push(format!("Tandoor cannot run its version {}", text(tool, "version").unwrap_or_default()));
    }
    odd
}

/// Features whose libraries follow from their block: the head of the rule, the block, the start of the library that
/// shows that a module takes them, and how the libraries start that can be the feature's own.
const BRINGS: [(&str, &str, &str, &str); 4] = [
    ("Compose", "compose", "androidx.compose:compose-bom", "androidx.compose"),
    ("HiltAndroid", "hilt", "com.google.dagger:", "com.google.dagger:"),
    ("HiltJvm", "hilt", "com.google.dagger:", "com.google.dagger:"),
    ("Room", "room", "androidx.room:", "androidx.room:"),
];

/// `path` ends in a list for an element; the value is as the build file writes it.
#[derive(Clone, PartialEq, Debug)]
struct Fact {
    path: String,
    value: String,
    element: bool,
    /// For a dependency, "group:name:version".
    library: String,
}

impl Fact {
    fn one(path: impl Into<String>, value: impl Into<String>) -> Fact {
        Fact { path: path.into(), value: value.into(), element: false, library: String::new() }
    }

    fn of(path: impl Into<String>, value: impl Into<String>) -> Fact {
        Fact { path: path.into(), value: value.into(), element: true, library: String::new() }
    }

    fn feature(&self) -> bool {
        self.value == "{}" && !self.path.contains(['.', '['])
    }

    fn dependency(&self) -> bool {
        self.path.contains("ependencies.")
    }
}

struct Module {
    path: String,
    dir: String,
    /// `androidLibrary`.
    kind: String,
    /// The class names of plugins that the project writes itself.
    conventions: BTreeSet<String>,
    facts: Vec<Fact>,
    /// The model has no compiler settings of it, so a default for them cannot be checked against it.
    unknown: &'static [&'static str],
}

struct Rule {
    head: String,
    /// For a preset, what it is for.
    on: Option<String>,
    /// For a feature, its block; the facts are then relative to it.
    feature: Option<String>,
    modules: BTreeSet<usize>,
    facts: Vec<Fact>,
}

/// Build types the baseline profile plugin creates for its own tasks. Ordinary
/// imports leave them out. An explicit request must produce a real build type.
pub(crate) fn profile_build_type(name: &str) -> bool {
    matches!(name, "benchmarkRelease" | "nonMinifiedRelease")
}

pub(crate) fn selected_type(m: &Json) -> Option<&str> {
    m["effective"]["buildType"].as_str().or_else(|| m["variant"].as_str())
}

/// Normalize Gradle's single-slash `file:/<abs>` URIs to `file:///<abs>`,
/// preserving `file:///...`, `file://host/...`, and non-file schemes.
pub fn normalize_file_uri(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("file:/") {
        if !rest.starts_with('/') {
            return format!("file:///{rest}");
        }
    }
    url.to_string()
}

/// `catalog` turns libraries into their names; without one they stay "group:name:version".
pub fn convert(model: &Json, catalog: &Catalog) -> Result<Converted, String> {
    convert_with_store_files(model, catalog, &|_| None)
}

/// Allow the importer to supply the command's signing store paths, without
/// consulting process state in the converter or requesting any passwords.
pub fn convert_with_store_files(
    model: &Json, catalog: &Catalog, lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Converted, String> {
    let mut notes = vec![];
    let root = text(model, "root").unwrap_or_default();
    let all = model["modules"].as_array().ok_or("the model has no list 'modules'")?;
    let mut modules = vec![];
    let mut idle = BTreeSet::new();
    let known: BTreeMap<&str, &str> = all.iter().filter_map(|m| Some((m["path"].as_str()?, m["dir"].as_str()?))).collect();
    let project_name = text(model, "name").unwrap_or_else(|| "app".into());
    for m in all {
        if text(m, "kind").is_none_or(|k| k == "none") {
            continue;
        }
        let names = Names { catalog, dirs: &known, root: &root, project_name: &project_name, store_file: lookup };
        modules.push(names.module(m, &mut notes, &mut idle)?);
    }
    // Which library stands where in Gradle, before anything is shared.
    let places: Vec<Places> = modules.iter().map(|m| {
        let mut p = Places::new();
        for f in m.facts.iter().filter(|f| f.element && f.path.starts_with("dependencies.")) {
            p.entry(f.path.clone()).or_default().push(f.value.clone());
        }
        p
    }).collect();
    let mut rules = defaults(&mut modules);
    let first_preset = rules.len();
    presets(&mut modules, &mut rules);
    let s = Schema::tandoor();

    let mut project = String::from("project {\n");
    project += &format!("name {}\n", quote(&text(model, "name").unwrap_or_else(|| "app".into())));
    if let Some(v) = text(model, "variant").filter(|v| !v.is_empty()) {
        project += &format!("defaultVariant {}\n", quote(&v));
    }
    let list: Vec<String> = model["repositories"].as_array().into_iter().flatten().filter_map(|r| {
        let url = normalize_file_uri(&text(r, "url")?);
        if let Some(directory) = text(r, "moduleDirectory") {
            let only = list(r, "only").filter_map(Json::as_str).map(quote).collect::<Vec<_>>();
            if only.is_empty() { return None; }
            return Some(format!("{{ url {}, moduleDirectory {}, only [{}], exclusive true }}",
                quote(&url), quote(&directory), only.join(", ")));
        }
        let known = [(":google", "https://dl.google.com/dl/android/maven2"), (":mavenCentral", "https://repo.maven.apache.org/maven2"), (":gradlePluginPortal", "https://plugins.gradle.org/m2")];
        let address = known.iter().find(|k| k.1 == url.trim_end_matches('/'))
            .map_or_else(|| quote(&url), |k| k.0.to_string());
        let mut options = vec![];
        for field in ["only", "except"] {
            let values = list(r, field).filter_map(Json::as_str).map(quote).collect::<Vec<_>>();
            if !values.is_empty() { options.push(format!("{field} [{}]", values.join(", "))); }
        }
        if r["login"] == true {
            notes.push(format!("{url} needs a login; the build file takes it from the environment variables MAVEN_USER and MAVEN_PASSWORD"));
            options.push(r#"user { env "MAVEN_USER" }, password { env "MAVEN_PASSWORD" }"#.into());
        }
        Some(if options.is_empty() { address } else { format!("{{ url {address}, {} }}", options.join(", ")) })
    }).collect();
    if !list.is_empty() && list != [":google", ":mavenCentral"] {
        project += &format!("repositories [{}]\n", list.join(", "));
    }
    // What the rules did, as far as Gradle says it. A library that another one was replaced by counts as ruled, too.
    let ruled: Vec<(&str, &str, bool)> = model["rules"].as_object().into_iter().flatten().map(|(k, r)| (k.as_str(), r["to"].as_str().unwrap_or(""), r["forced"] == true)).filter(|r| r.0 != "org.jacoco:org.jacoco.agent").collect();
    let same = |r: &(&str, &str, bool)| r.1.strip_prefix(r.0).is_some_and(|v| v.starts_with(':'));
    let force: Vec<String> = ruled.iter().filter(|r| same(r) && (r.2 || !ruled.iter().any(|o| o.1 == r.1 && !same(o)))).map(|r| quote(r.1)).collect();
    let replace: Vec<String> = ruled.iter().filter(|r| !same(r) && !r.1.is_empty() && model["rules"][r.0]["scoped"] != true).map(|r| format!("{}: {}", quote(r.0), if r.1 == ":" { ":projects".to_string() } else if r.1.starts_with(':') { format!(":projects{}", r.1.replace(':', ".")) } else { quote(r.1) })).collect();
    if !force.is_empty() {
        project += &format!("force [{}]\n", force.join(", "));
    }
    if !replace.is_empty() {
        project += &format!("replace [{}]\n", replace.join(", "));
    }
    let mut tools = vec![];
    for (name, id) in [("kotlin", "org.jetbrains.kotlin"), ("ksp", "com.google.devtools.ksp")] {
        let mut seen: Vec<String> = all.iter().filter_map(|m| text(&m["versions"], name)).collect();
        seen.sort_by_key(|v| std::cmp::Reverse(all.iter().filter(|m| m["versions"][name] == **v).count()));
        let version = seen.first().map(String::as_str).or_else(|| catalog.plugins.values().find(|p| p.0.starts_with(id)).and_then(|p| p.1.as_deref()));
        match (version, catalog.version(name)) {
            (Some(v), Ok(w)) if v == w => tools.push(format!("{name} :libs.versions.{name}")),
            (Some(v), _) => tools.push(format!("{name} {}", quote(v))),
            _ if name == "ksp" && !all.iter().any(|m|
                m["declared"].as_object().is_some_and(|d| d.keys().any(|k| k.starts_with("ksp")))
                || m["kmp"]["sourceSets"].as_object().is_some_and(|s| s.values().any(|cfg| cfg["ksp"].as_array().is_some_and(|l| !l.is_empty())))
            ) => {}
            _ => notes.push(format!("the version of {name} is not in the catalog; write it in `tools`")),
        }
    }
    let build_tools: BTreeSet<String> = all.iter().filter_map(|m| text(&m["android"], "buildTools")).collect();
    if let Some(v) = build_tools.last() {
        tools.push(format!("androidBuildTools {}", quote(v)));
    }
    if let Some(v) = all.iter().find(|m| m["kind"] == "androidApplication").or_else(|| all.iter().find(|m| m["agp"].is_string())).and_then(|m| text(m, "agp")).filter(|v| v != crate::project::ANDROID_PLUGIN) {
        // For unknown plugin versions preserve the builder but keep the import gap.
        let tool = if crate::project::AndroidPlugin::parse(&v).is_some() { "androidPlugin" } else { "androidBuilder" };
        tools.push(format!("{tool} {}", quote(&v)));
    }
    project += &format!("tools {{ {} }}\n", tools.join(", "));
    let odd: Vec<_> = modules.iter().filter(|m| m.path != ":" && m.path[1..].replace(':', "/") != m.dir).collect();
    if !odd.is_empty() {
        let list: Vec<_> = odd.iter().map(|m| format!("{}: {}", quote(&m.path[1..].replace(':', ".")), quote(&m.dir))).collect();
        project += &format!("modules [{}]\n", list.join(", "));
    }
    let body = |r: &Rule| -> Result<String, String> {
        let scope = r.on.as_ref().unwrap_or(&r.head);
        let id = s.scope(scope).or_else(|| s.root(scope)).ok_or_else(|| format!("the schema has no {scope}"))?;
        let mut facts = r.facts.clone();
        let order = match r.on.as_ref().and(r.modules.first()) {
            Some(&i) => arrange(&mut facts, &places[i], &|x| brought(&rules, i, &modules[i], x, true)),
            None => vec![],
        };
        Tree::of(&facts)?.arranged(s, &Scoped::of(s, id), &|_| true, true, "", &order)
    };
    for (name, rules) in [("defaults", &rules[..first_preset]), ("presets", &rules[first_preset..])] {
        if rules.is_empty() {
            continue;
        }
        project += &format!("\n{name} [\n");
        for r in rules {
            match &r.on {
                Some(on) => project += &format!("{}: {on} {},\n", r.head, body(r)?),
                None => project += &format!("{} {},\n", r.head, body(r)?),
            }
        }
        project += "]\n";
    }
    project += "}\n";
    let tidy = |file: &str, text: &str| lay_out(file, text).map_err(|e: Diag| format!("{e}\nin the generated text:\n{text}"));
    let mut files = vec![];
    let mut root_block: Option<String> = None;
    for (i, m) in modules.iter().enumerate() {
        let preset = rules[first_preset..].iter().find(|r| r.modules.contains(&i));
        let root = s.root(&m.kind).ok_or_else(|| format!("{}: the schema has no kind {}", m.path, m.kind))?;
        // A list that a rule also adds to must add as well, not replace.
        let given: BTreeSet<String> = rules.iter().filter(|r| applies(r, i, m)).flat_map(|r| r.facts.iter().map(move |f| full(r, f))).collect();
        let shared = |p: &str| given.iter().any(|g| g == p || g.strip_prefix(p).is_some_and(|r| r.starts_with('[')));
        let mut facts = m.facts.clone();
        if !facts.iter().any(|f| f.path == "namespace") && has_android(&m.kind) {
            notes.push(format!("{}: its namespace is not in the model; write it by hand", m.path));
        }
        facts.dedup();
        let order = arrange(&mut facts, &places[i], &|x| brought(&rules, i, m, x, false));
        let text = Tree::of(&facts)?.arranged(s, &Scoped::of(s, root), &shared, false, "", &order)?;
        let body = format!("{} {text}\n", preset.map_or(&m.kind, |p| &p.head));
        if m.path == ":" {
            root_block = Some(body);
        } else {
            let file = format!("{}/{FILE}", m.dir);
            files.push((file.clone(), tidy(&file, &body)?));
        }
    }
    if let Some(body) = root_block {
        project.push('\n');
        project.push_str(&body);
    }
    files.insert(0, (FILE.to_string(), tidy(FILE, &project)?));
    if !idle.is_empty() {
        notes.push(format!("Tandoor does not run {}: they check the project and do not build it", idle.into_iter().collect::<Vec<_>>().join(", ")));
    }
    notes.sort();
    notes.dedup();
    Ok(Converted { files, notes })
}

fn text(o: &Json, key: &str) -> Option<String> {
    o.get(key)?.as_str().map(Into::into)
}

const COMPOSE_PLUGIN: &str = "org.jetbrains.compose.ComposePlugin";
/// Reviewed Compose Multiplatform Gradle plugin JARs (1.13.0 and 1.12.0).
const COMPOSE_PLUGIN_HASHES: [&str; 2] = [
    "f949a82220be5efca5c591e1eec514a399246eeb0526ff91641bad966573f776", // 1.13.0
    "f5aad07e997ee6268bd23aceeb22ac8e7b945c135045c442a65a701aeeebd437", // 1.12.0
];

fn has_compose_plugin(m: &Json) -> bool {
    list(m, "plugins").filter_map(Json::as_str).any(|p| p.trim_end_matches("_Decorated") == COMPOSE_PLUGIN)
}

fn verified_compose_hash(hash: Option<&str>) -> bool {
    hash.is_some_and(|h| COMPOSE_PLUGIN_HASHES.contains(&h))
}

/// Only reviewed 1.12.0/1.13.0 generators with verified task inputs. Other
/// versions and older models retain the unknown plugin diagnostic.
pub fn compose_resources(m: &Json) -> Option<ComposeResources> {
    let r = &m["kmp"]["composeResources"];
    if m["kind"] != "kmpLibrary" || !m["kmp"]["composeResourcesDisabled"].is_null() || !verified_compose_hash(r["plugin"].as_str()) || !has_compose_plugin(m) {
        return None;
    }
    Some(ComposeResources {
        package: text(r, "packageOfResClass").filter(|s| !s.is_empty())?,
        class_name: text(r, "nameOfResClass").filter(|s| !s.is_empty())?,
        public: r["publicResClass"].as_bool()?,
        source_directory: match r.get("sourceDirectory") {
            None => None,
            Some(dir) => Some(dir.as_str().filter(|s| ComposeResources::valid_source_directory(s))?.to_owned()),
        },
    })
}

/// Reviewed Compose Multiplatform plugin with `generateResClass = never` and no
/// `composeResources` directories.
pub fn compose_resources_disabled(m: &Json) -> bool {
    m["kind"] == "kmpLibrary"
        && has_compose_plugin(m)
        && m["kmp"]["composeResources"].is_null()
        && verified_compose_hash(m["kmp"]["composeResourcesDisabled"]["plugin"].as_str())
}

/// The settings of a Gradle test task that change what its tests see or how they are chosen.
fn test_run(at: &str, run: &Json) -> Vec<Fact> {
    let mut f = vec![];
    for field in ["includeClasses", "excludeClasses", "includeTests", "excludeTests", "includeTags", "excludeTags", "includeCategories", "excludeCategories"] {
        f.extend(list(run, field).filter_map(Json::as_str).map(|x| Fact::of(format!("{at}.{field}"), quote(x))));
    }
    if let Some(n) = run["forkEvery"].as_u64().filter(|n| *n > 0) { f.push(Fact::one(format!("{at}.forkEvery"), n.to_string())); }
    // Often half of this machine's cores. More than one says that the tests may run side by side.
    if let Some(n) = run["forks"].as_u64().filter(|n| *n > 1) { f.push(Fact::one(format!("{at}.parallelForks"), n.min(64).to_string())); }
    if run["platform"] == true { f.push(Fact::one(format!("{at}.junitPlatform"), "true")); }
    f.extend(text(run, "heap").filter(|h| h != "512m").map(|h| Fact::one(format!("{at}.heap"), quote(&h))));
    f.extend(list(run, "arguments").filter_map(Json::as_str).filter(|x| !x.starts_with("--add-opens=java.base/java.io=")).map(|x| Fact::of(format!("{at}.jvmArguments"), quote(x))));
    for (n, v) in run["properties"].as_object().into_iter().flatten().filter_map(|(n, v)| Some((n, v.as_str()?))) {
        f.push(Fact::one(format!("{at}.systemProperties[{}]", quote(n)), quote(v)));
    }
    f
}

/// Reviewed Compose Multiplatform plugin configuring a JVM desktop application.
pub fn compose_desktop_verified(m: &Json) -> bool {
    m["kind"] == "jvmLibrary"
        && has_compose_plugin(m)
        && m["desktopApplication"]["mainClass"].as_str().is_some_and(|name| !name.trim().is_empty())
        && verified_compose_hash(m["desktopApplication"]["plugin"].as_str())
}

/// Source-set membership comes from Gradle's direct edges. Preserve diamonds
/// instead of inferring a single chain from the order of directories.
pub fn kmp_parents(model: &Json) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut overrides = BTreeMap::new();
    for (set, cfg) in model["sourceSets"].as_object().into_iter().flatten() {
        if let Some(value) = cfg.get("dependsOn") {
            let parents = serde_json::from_value(value.clone()).map_err(|_| format!("invalid KMP source set parents for {set}"))?;
            overrides.insert(set.clone(), parents);
        }
    }
    Ok(overrides)
}

fn list<'j>(o: &'j Json, key: &str) -> impl Iterator<Item = &'j Json> {
    o.get(key).and_then(Json::as_array).into_iter().flatten()
}

/// The dependencies of a module by list, in Gradle's order.
type Places = BTreeMap<String, Vec<String>>;

/// The libraries that a feature brings into a module, with their lists.
fn brought(rules: &[Rule], i: usize, m: &Module, feature: &str, preset: bool) -> Vec<(String, String)> {
    let without = m.facts.iter().any(|f| f.path == format!("{feature}.addLibraries"));
    rules.iter().filter(|r| !without && r.feature.as_deref() == Some(feature) && r.modules.contains(&i) && (preset || applies(r, i, m))).flat_map(|r| &r.facts).filter(|f| f.element && f.path.starts_with("dependencies.")).map(|f| (f.path.clone(), f.value.clone())).collect()
}

/// What stands first counts first, so each feature goes before or after the block's own dependencies, as in Gradle.
/// Where it stands among them, its libraries are named there. The result is the order of the features and `dependencies`.
fn arrange(facts: &mut Vec<Fact>, places: &Places, brings: &dyn Fn(&str) -> Vec<(String, String)>) -> Vec<String> {
    let at = |p: &str, v: &str| places.get(p).and_then(|l| l.iter().position(|x| x == v));
    let own: Vec<(String, usize)> = facts.iter().filter(|f| f.element && f.path.starts_with("dependencies.")).filter_map(|f| Some((f.path.clone(), at(&f.path, &f.value)?))).collect();
    let (mut before, mut after) = (vec![], vec![]);
    for x in facts.iter().filter(|f| f.feature()).map(|f| f.path.clone()).collect::<Vec<_>>() {
        let libraries: Vec<(String, String, usize)> = brings(&x).into_iter().filter_map(|(p, v)| at(&p, &v).map(|n| (p, v, n))).collect();
        let Some(first) = libraries.iter().map(|l| (!l.0.ends_with(".implementation"), l.2)).min() else { continue };
        if libraries.iter().all(|l| own.iter().all(|o| o.0 != l.0 || l.2 < o.1)) {
            before.push((first, x));
            continue;
        }
        after.push((first, x));
        for (p, v, n) in libraries {
            // Those behind everything else can stay with the feature.
            let Some(i) = facts.iter().position(|f| f.element && f.path == p && at(&p, &f.value).is_some_and(|m| m > n)) else { continue };
            facts.insert(i, Fact::of(p, v));
        }
    }
    before.sort();
    after.sort();
    before.into_iter().map(|b| b.1).chain(["dependencies".to_string()]).chain(after.into_iter().map(|a| a.1)).collect()
}

/// The path that a rule's fact has in a module.
fn full(r: &Rule, f: &Fact) -> String {
    r.feature.as_ref().map_or_else(|| f.path.clone(), |x| format!("{x}.{}", f.path))
}

fn applies(r: &Rule, i: usize, m: &Module) -> bool {
    match (&r.feature, &r.on) {
        // Also where the module takes nothing from it: the block is there, so the rule reaches it.
        (Some(x), _) => m.facts.iter().any(|f| f.path == *x && f.feature()) && (r.head == "HiltJvm") == (r.head.starts_with("Hilt") && m.kind == "jvmLibrary"),
        _ => r.modules.contains(&i),
    }
}

// From the model to facts.

struct Names<'m> {
    catalog: &'m Catalog,
    store_file: &'m dyn Fn(&str) -> Option<String>,
    /// The folder of each module.
    dirs: &'m BTreeMap<&'m str, &'m str>,
    root: &'m str,
    project_name: &'m str,
}

// Gradle emits absolute paths. Don't normalize ambiguous spellings (even
// internal "." or repeated separators) into an apparent environment match.
fn normal_absolute(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| rest.split('/').all(|part| {
        !matches!(part, "" | "." | "..") && !part.contains('\\') && !part.contains(char::is_control)
    }))
}

/// `testDemoImplementation` as `flavors[demo].testDependencies.unit.implementation`. None for one that a plugin uses
/// for itself.
fn place(configuration: &str, flavors: &[String], types: &[String]) -> Option<Result<String, String>> {
    let (bucket, rest) = if let Some(prefix) = ["ksp", "kapt"].into_iter().find(|p| configuration.starts_with(p)) {
        let rest = &configuration[prefix.len()..];
        if !rest.is_empty() && !rest.starts_with(|c: char| c.is_uppercase()) || rest.starts_with("Plugin") {
            return None;
        }
        (prefix, rest.to_string())
    } else {
        let bucket = ["compileOnlyApi", "api", "implementation", "compileOnly", "runtimeOnly", "annotationProcessor"].into_iter().find(|b| {
            configuration == *b || configuration.strip_suffix(&upper(b)).is_some_and(|r| !r.is_empty())
        })?;
        let rest = &configuration[..configuration.len() - bucket.len()];
        // Hilt and others have configurations with such endings for themselves.
        if rest.starts_with("hilt") || rest.starts_with("jacoco") {
            return None;
        }
        (bucket, upper(rest))
    };
    let (scope, only) = if let Some(r) = rest.strip_prefix("AndroidTest") {
        ("testDependencies.device", r)
    } else if let Some(r) = rest.strip_prefix("TestFixtures") {
        ("testDependencies.fixtures", r)
    } else if let Some(r) = rest.strip_suffix("TestFixtures") {
        ("testDependencies.fixtures", r)
    } else if let Some(r) = rest.strip_prefix("Test") {
        ("testDependencies.unit", r)
    } else {
        ("dependencies", rest.as_str())
    };
    if only.is_empty() {
        return Some(Ok(format!("{scope}.{bucket}")));
    }
    for (map, names) in [("flavors", flavors), ("buildTypes", types)] {
        if let Some(n) = names.iter().find(|n| upper(n) == only) {
            return Some(Ok(format!("{map}[{n}].{scope}.{bucket}")));
        }
    }
    if types.iter().any(|t| only.ends_with(&upper(t))) && flavors.iter().any(|f| only.starts_with(&upper(f))) {
        let mut name = only.to_string();
        if let Some(first) = name.get_mut(..1) { first.make_ascii_lowercase(); }
        return Some(Ok(format!("variants[{name}].{scope}.{bucket}")));
    }
    Some(Err(format!("dependencies for '{configuration}' alone: Tandoor has them per flavor or per build type")))
}

/// Which of the libraries that Android's plugin adds for data binding this is, if it is one.
fn binding_part<'a>(kind: &str, configuration: &str, library: &'a str) -> Option<&'a str> {
    let part = library.strip_prefix("androidx.databinding:")?.split(':').next()?;
    let ours = match part {
        "databinding-common" | "databinding-runtime" | "databinding-adapters" | "databinding-ktx" => configuration == "api",
        "databinding-compiler" => matches!(configuration, "annotationProcessor" | "kapt") || kind == "androidLibrary" && matches!(configuration, "androidTestAnnotationProcessor" | "testAnnotationProcessor"),
        _ => false,
    };
    ours.then_some(part)
}

/// Configurations that belong to Gradle or a plugin, not to the build file.
pub(crate) fn internal(configuration: &str) -> bool {
    let starts = ["androidJacoco", "androidJdk", "androidLintTool", "kotlinBuild", "kotlinCompiler", "kotlin-extension", "kspPlugin", "kotlinKaptWorkerDependencies", "kaptClasspath_", "unified", "androidApis", "hiltAnno", "hiltComp", "protobufTools", "dokka", "sortDependencies", "assetPackFiles", "assetPackManifest"];
    starts.iter().any(|s| configuration.starts_with(s)) || configuration.ends_with("Classpath") || configuration.ends_with("ClasspathForLint") || configuration.ends_with("ReverseMetadataValues") || configuration.contains("CompilerPlugin")
}

/// Compose Hot Reload creates a `dev` compilation (`devCompileOnly`, `devImplementation`,
/// `devRuntimeOnly`) on JVM desktop modules. Never skip these on Android modules where `dev`
/// can be a product flavor.
pub(crate) fn is_hot_reload_dev(m: &Json, configuration: &str) -> bool {
    m["kind"] == "jvmLibrary"
        && matches!(configuration, "devCompileOnly" | "devImplementation" | "devRuntimeOnly" |
            "composeHotReloadMcp" | "composeHotReloadRuntime")
        && list(m, "plugins").filter_map(Json::as_str).any(|p|
            p.trim_end_matches("_Decorated") == "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin"
                && m["inactiveTools"][p] == "b9555001f2dc3a0ba579a9b4cd2043e1e40f474afdb598f542b538c74be26f23")
}

/// Only suppress Kotlin's framework selection when both resolved paths
/// contain the plain library and neither has an adapter. A missing test
/// classpath or a bare useJUnit() setting does not establish that.
pub fn kotlin_test_without_framework(m: &Json) -> bool {
    m["kind"] == "jvmLibrary" && ["testCompile", "testRuntime"].iter().all(|path| {
        let mut plain = false;
        for dep in list(m, path) {
            let Some(lib) = dep["lib"].as_str() else { continue };
            if lib.starts_with("org.jetbrains.kotlin:kotlin-test-") { return false; }
            if lib.strip_prefix("org.jetbrains.kotlin:kotlin-test:").is_some_and(|v| !v.is_empty()) {
                plain = true;
            }
        }
        plain
    })
}

/// Constants for `BuildConfig`, as `import/model.init.gradle` describes them.
fn constants(at: &str, all: &Json, f: &mut Vec<Fact>) {
    for (n, c) in all.as_object().into_iter().flatten() {
        let (ty, value) = (text(c, "type").unwrap_or_default(), c["value"].as_str());
        if ty == "String" && c["from"].is_null() && value.is_none() {
            if let Some(rule) = c["assetNames"].as_str().filter(|s| !s.is_empty()) {
                f.push(Fact::one(format!("{at}buildConfig[{n}]"), format!("{{ assetNames {} }}", quote(rule))));
                continue;
            }
            let git = match (c["git"].as_str(), &c["short"]) {
                (Some("branch"), Json::Null) => Some("{ git :branch }".to_string()),
                (Some("revision"), Json::Null) => Some("{ git :revision }".to_string()),
                (Some("revision"), n) => n.as_u64().filter(|n| (4..=40).contains(n))
                    .map(|n| format!("{{ git :revision, short {n} }}")),
                _ => None,
            };
            if let Some(expr) = git {
                f.push(Fact::one(format!("{at}buildConfig[{n}]"), expr));
                continue;
            }
        }
        let plain = value.and_then(|v| match ty.as_str() {
            "String" | "java.lang.String" => v.strip_prefix('"')?.strip_suffix('"').filter(|s| !s.contains(['"', '\\'])).map(quote),
            "boolean" => matches!(v, "true" | "false").then(|| v.to_string()),
            "int" => v.parse::<i32>().ok().map(|n| n.to_string()),
            _ => None,
        });
        let java = value.map(|v| format!("{{ type {}, value {} }}", quote(&ty), quote(v)));
        let v = match (c["from"] == "local" || value.is_none(), plain) {
            (true, Some(p)) => format!("{{ localProperty {}, otherwise {p} }}", quote(n)),
            (true, None) => format!("{{ localProperty {} }}", quote(n)),
            (false, p) => p.or(java).unwrap_or_default(),
        };
        f.push(Fact::one(format!("{at}buildConfig[{n}]"), v));
    }
}

/// Lists that CMake or `ndk-build` gets, in the model and in the build file.
pub const NATIVE: [(&str, &str); 5] = [("arguments", "arguments"), ("cFlags", "cFlags"), ("cppFlags", "cppFlags"), ("targets", "targets"), ("abiFilters", "abis")];

/// Android's plugin builds native code for the kinds of processors in `ndk { abiFilters }` too. For an app Tandoor filters what it
/// packs, but a Prefab package has whatever was built.
pub fn published_abis(m: &Json) -> Vec<&str> {
    if list(&m["android"]["prefabPackage"], "modules").next().is_none() {
        return vec![];
    }
    let (e, tool) = (&m["effective"], if m["effective"]["cmake"].is_object() { "cmake" } else { "ndkBuild" });
    let said: Vec<&str> = list(&e[tool], "abiFilters").filter_map(Json::as_str).collect();
    list(e, "abiFilters").filter_map(Json::as_str).filter(|a| !said.contains(a)).collect()
}

/// Only import prebuilt helper APKs that travel with the project. A generated
/// APK might exist on the importing machine but need a Gradle task on CI.
pub fn device_helper_files(root: &str, dir: &str, files: &Json) -> Option<Vec<String>> {
    use std::path::{Component, Path};
    let files = files.as_array().filter(|l| !l.is_empty())?;
    let root = Path::new(root);
    files.iter().map(|f| {
        let relative = Path::new(f.as_str()?).strip_prefix(root).ok()?;
        if !root.is_absolute() || relative.extension()? != "apk" || relative.components().any(|c|
            c == Component::ParentDir || c.as_os_str() == "build" || c.as_os_str() == ".tandoor") { return None; }
        let path = relative.strip_prefix(dir).map_or_else(|_|
            format!("{}{}", "../".repeat(Path::new(dir).components().count()), relative.display()),
            |p| p.display().to_string());
        Some(path)
    }).collect()
}

/// Folders of a source set outside `src/<name>`, relative to the module. Folders in `build` are made by plugins.
pub fn other_folders(root: &str, dir: &str, set: &str, kinds: &Json) -> Vec<(&'static str, String)> {
    // A sibling included build is stored relative to the main project.
    // Gradle reports absolute source paths with the parent steps removed.
    let mut base = std::path::PathBuf::from(root);
    for part in std::path::Path::new(dir).components() {
        if part == std::path::Component::ParentDir { base.pop(); } else { base.push(part); }
    }
    let mut out = vec![];
    for (theirs, ours) in [("java", "kotlin"), ("kotlin", "kotlin"), ("resources", "resources"), ("assets", "assets"), ("res", "res"), ("jni", "jniLibs"), ("aidl", "aidl")] {
        for d in list(kinds, theirs).filter_map(Json::as_str).map(std::path::Path::new) {
            let usual = base.join("src").join(set);
            let known = if ours == "kotlin" { ["java", "kotlin"].iter().any(|k| d == usual.join(k)) } else { d == usual.join(ours) };
            if known || d.starts_with(base.join("build")) {
                continue;
            }
            let (mut a, mut b) = (d.components().peekable(), base.components().peekable());
            while a.peek().is_some() && a.peek() == b.peek() {
                a.next();
                b.next();
            }
            let up: std::path::PathBuf = b.map(|_| "..").collect();
            let to = up.join(a.collect::<std::path::PathBuf>()).to_string_lossy().into_owned();
            if !out.contains(&(ours, to.clone())) {
                out.push((ours, to));
            }
        }
    }
    out
}

/// A key of a map, with quotes only if it needs them.
fn key(name: &str) -> String {
    if !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return name.into();
    }
    quote(name)
}

/// Placeholders for the manifest. One whose value stands in no build file has only its name in the model.
fn placeholders(at: &str, all: &Json, f: &mut Vec<Fact>) {
    text_map(&format!("{at}manifestPlaceholders"), all, f)
}

fn text_map(at: &str, all: &Json, f: &mut Vec<Fact>) {
    for (n, c) in all.as_object().into_iter().flatten() {
        let v = c.as_str().or_else(|| c["value"].as_str().and_then(|v| v.strip_prefix('"')?.strip_suffix('"')));
        let v = match (c["from"] == "local", v) {
            (false, Some(v)) => quote(v),
            (true, Some(v)) => format!("{{ localProperty {}, otherwise {} }}", quote(n), quote(v)),
            _ => format!("{{ localProperty {} }}", quote(n)),
        };
        f.push(Fact::one(format!("{at}[{}]", key(n)), v));
    }
}

/// What Metro's plugin for Gradle adds to each variant by its name. Tandoor does the same.
pub(crate) fn metro_runtime(configuration: &str, library: &str) -> bool {
    library.starts_with("dev.zacsweers.metro:runtime:") && configuration.ends_with("Implementation") && (configuration.contains("Debug") || configuration.contains("Release") || configuration.starts_with("debug") || configuration.starts_with("release"))
}

impl Names<'_> {
    fn library(&self, coordinates: &str) -> String {
        let Some(l) = Library::parse(coordinates) else { return quote(coordinates) };
        let same = self.catalog.names_of(&l.group, &l.name).filter(|(_, x)| x.version == l.version).map(|x| x.0);
        same.min_by_key(|n| (n.len(), n.to_string())).map_or_else(|| quote(coordinates), |n| format!(":libs.{n}"))
    }

    fn dependency(&self, d: &Json) -> Result<String, String> {
        let fixtures = d["testFixtures"] == true;
        if let Some(m) = text(d, "module") {
            if !self.dirs.contains_key(m.as_str()) { return Err(format!("no module {m}")); }
            let name = if m == ":" { ":projects".to_string() } else { format!(":projects{}", m.replace(':', ".")) };
            if fixtures {
                let mut options = vec![];
                if d["transitive"] == false { options.push("transitive false".to_string()); }
                else {
                    let exclude: Vec<_> = list(d, "exclude").filter_map(Json::as_str).map(quote).collect();
                    if !exclude.is_empty() { options.push(format!("exclude [{}]", exclude.join(", "))); }
                }
                return Ok(if options.is_empty() { format!("{{ testFixtures {name} }}") } else { format!("{{ testFixtures {name}, {} }}", options.join(", ")) });
            }
            return Ok(if d["transitive"] == false { format!("{{ library {name}, transitive false }}") } else { name });
        }
        if d.get("files").is_some() {
            let files: Vec<_> = list(d, "files").filter_map(Json::as_str).map(|f| quote(self.relative(f))).collect();
            return Ok(format!("{{ files [{}] }}", files.join(", ")));
        }
        let lib = self.library(&text(d, "lib").ok_or_else(|| format!("an unknown kind of dependency: {d}"))?);
        if d["bom"] == true {
            return Ok(format!("{{ platform {lib} }}"));
        }
        let exclude: Vec<_> = list(d, "exclude").filter_map(Json::as_str).map(quote).collect();
        let transitive = d["transitive"] != false;
        let mut options = vec![];
        if !transitive { options.push("transitive false".to_string()); }
        else if !exclude.is_empty() { options.push(format!("exclude [{}]", exclude.join(", "))); }
        if fixtures {
            return Ok(if options.is_empty() { format!("{{ testFixtures {lib} }}") } else { format!("{{ testFixtures {lib}, {} }}", options.join(", ")) });
        }
        for key in ["artifactType", "classifier"] {
            if let Some(value) = text(d, key) { options.push(format!("{key} {}", quote(&value))); }
        }
        Ok(if options.is_empty() { lib } else { format!("{{ library {lib}, {} }}", options.join(", ")) })
    }

    /// What stands in the block `ktlint` or `detekt`.
    fn static_tool(&self, name: &str, tool: &Json) -> Vec<Fact> {
        let version = text(tool, "version").unwrap_or_default();
        let version = match self.catalog.version(name) {
            Ok(v) if v == version => format!(":libs.versions.{name}"),
            _ => quote(&version),
        };
        let mut f = vec![Fact::one(format!("{name}.version"), version)];
        for key in ["ruleSets", "plugins"] {
            f.extend(list(tool, key).filter_map(Json::as_str).map(|l| Fact::of(format!("{name}.{key}"), self.library(l))));
        }
        for key in ["config", "sources", "exclude"] {
            f.extend(list(tool, key).filter_map(Json::as_str).map(|x| Fact::of(format!("{name}.{key}"), quote(x))));
        }
        f.extend(text(tool, "baseline").map(|b| Fact::one(format!("{name}.baseline"), quote(&b))));
        for key in ["buildUponDefaultConfig", "allRules", "disableDefaultRuleSets"] {
            if tool[key] == true {
                f.push(Fact::one(format!("{name}.{key}"), "true"));
            }
        }
        f
    }

    fn relative<'p>(&self, path: &'p str) -> &'p str {
        path.strip_prefix(self.root).map_or(path, |p| p.trim_start_matches('/'))
    }

    fn module(&self, m: &Json, notes: &mut Vec<String>, idle: &mut BTreeSet<String>) -> Result<Module, String> {
        let path = text(m, "path").ok_or("a module has no path")?;
        let dir = text(m, "dir").ok_or("a module has no dir")?;
        let kind = text(m, "kind").unwrap_or_default();
        if kind == "kmpLibrary" {
            let mut facts = vec![];
            let k = &m["kmp"];
            let mut jvm_name = String::from("jvm");
            let mut android_host_test = false;
            let mut android_device_test = false;
            let proj_sym = |p: &str| if p == ":" { ":projects".to_string() } else { format!(":projects{}", p.replace(':', ".")) };
            // What a target is called unless it says otherwise.
            let default_module = text(&k["kotlinOptions"], "moduleName").or_else(|| if path == ":" { Some(self.project_name.to_string()) } else { path.rsplit(':').next().map(String::from) });
            for (name, cfg) in k["targets"].as_object().ok_or("missing KMP targets")? {
                let module_name = text(cfg, "moduleName").filter(|n| Some(n) != default_module.as_ref());
                match name.as_str() {
                    "android" => {
                        let namespace = text(cfg, "namespace").ok_or_else(|| format!("{path}: missing KMP Android namespace"))?;
                        facts.push(Fact::one("android.namespace", quote(&namespace)));
                        if cfg["androidResources"] == false {
                            facts.push(Fact::one("android.androidResources", "false"));
                        }
                        if let Some(res) = text(&m["aboutLibraries"], "resource") {
                            facts.push(Fact::one("android.aboutLibrariesResource", quote(&res)));
                        }
                        if cfg["hostTest"] == true {
                            android_host_test = true;
                            facts.push(Fact::one("android.hostTest", "true"));
                        }
                        if cfg["deviceTest"] == true {
                            android_device_test = true;
                            facts.push(Fact::one("android.deviceTest", "true"));
                            if let Some(runner) = text(cfg, "deviceRunner") {
                                facts.push(Fact::one("android.deviceRunner", quote(&runner)));
                            }
                        }
                        if let Some(minor) = cfg["compileSdkMinor"].as_i64().filter(|v| *v != 0) {
                            facts.push(Fact::one("android.compileSdkMinor", minor.to_string()));
                        }
                        for field in ["compileSdk", "minSdk"] {
                            let version = cfg[field].as_i64().ok_or_else(|| format!("{path}: missing KMP Android {field}"))?;
                            facts.push(Fact::one(format!("android.{field}"), version.to_string()));
                        }
                        if let Some(java) = cfg["java"].as_i64() { facts.push(Fact::one("java", java.to_string())); }
                        if let Some(n) = &module_name { facts.push(Fact::one("android.moduleName", quote(n))); }
                    }
                    "jvm" => {
                        let mut any = false;
                        if let Some(java) = cfg["java"].as_i64() {
                            facts.push(Fact::one("jvm.java", java.to_string()));
                            any = true;
                        }
                        if let Some(tname) = text(cfg, "targetName").filter(|n| n != "jvm") {
                            jvm_name = tname.clone();
                            facts.push(Fact::one("jvm.name", quote(&tname)));
                            any = true;
                        }
                        if let Some(n) = &module_name {
                            facts.push(Fact::one("jvm.moduleName", quote(n)));
                            any = true;
                        }
                        let tests = test_run("jvm.tests", &cfg["testRun"]);
                        any |= !tests.is_empty();
                        facts.extend(tests);
                        if !any {
                            facts.push(Fact::one("jvm", "{}"));
                        }
                    }
                    _ => {
                        let mut any = false;
                        if cfg["framework"].is_object() {
                            let framework = &cfg["framework"];
                            facts.push(Fact::one(format!("{name}.framework.baseName"), quote(&text(framework,"baseName").ok_or("missing framework name")?)));
                            facts.push(Fact::one(format!("{name}.framework.isStatic"), (framework["isStatic"] == true).to_string()));
                            for exp in list(framework, "export").filter_map(Json::as_str) {
                                let val = if exp.starts_with(':') { proj_sym(exp) } else { self.library(exp) };
                                facts.push(Fact::of(format!("{name}.framework.export"), val));
                            }
                            any = true;
                        }
                        for tm in list(cfg, "testModules").filter_map(Json::as_str) {
                            facts.push(Fact::of(format!("{name}.testModules"), proj_sym(tm)));
                            any = true;
                        }
                        for (suite_name, suite) in cfg["testSuites"].as_object().into_iter().flatten() {
                            for field in ["includeTests", "excludeTests"] {
                                for pat in list(suite, field).filter_map(Json::as_str) {
                                    facts.push(Fact::of(format!("{name}.testSuites[{}].{field}", key(suite_name)), quote(pat)));
                                }
                            }
                            if list(suite, "includeTests").next().is_none() && list(suite, "excludeTests").next().is_none() {
                                facts.push(Fact::one(format!("{name}.testSuites[{}]", key(suite_name)), "{}"));
                            }
                            any = true;
                        }
                        if !any {
                            facts.push(Fact::one(name, "{}"));
                        }
                    }
                }
            }
            for feature in ["serialization","compose"] {
                if m[feature] == true { facts.push(Fact::one(feature, "{}")); }
            }
            for file in list(k, "composeStabilityFiles").filter_map(Json::as_str) {
                facts.push(Fact::of("compose.stabilityFiles", quote(self.relative(file))));
            }
            if let Some(metro) = k["metro"].as_object() {
                if let Some(v) = metro.get("version").and_then(Json::as_str) {
                    facts.push(Fact::one("metro.version", quote(v)));
                }
                for (opt, val) in metro.get("options").and_then(Json::as_object).into_iter().flatten() {
                    if let Some(val) = val.as_str().filter(|v| !Metro::usual(opt, v)) {
                        facts.push(Fact::one(format!("metro.options[{}]", quote(opt)), quote(val)));
                    }
                }
            }
            if let Some(room) = k["room"].as_object() {
                facts.push(Fact::one("room", "{}"));
                if let Some(sd) = room.get("schemaDirectory").and_then(Json::as_str) {
                    facts.push(Fact::one("room.schemaDirectory", quote(sd)));
                }
                if let Some(ver) = room.get("version").and_then(Json::as_i64).filter(|v| *v != 2) {
                    facts.push(Fact::one("room.version", ver.to_string()));
                }
            }
            let (arguments, warnings_as_errors) = common_kotlin_options(m);
            for arg in &arguments {
                facts.push(match arg.strip_prefix("-opt-in=") {
                    Some(name) => Fact::of("kotlin.optIn", quote(name)),
                    None => Fact::of("kotlin.compilerArguments", quote(arg)),
                });
            }
            if warnings_as_errors {
                facts.push(Fact::one("kotlin.warningsAsErrors", "true"));
            }
            if let Some(ko) = k["kotlinOptions"].as_object() {
                let default_module = if path == ":" { Some(self.project_name) } else { path.rsplit(':').next() };
                if let Some(mn) = ko.get("moduleName").and_then(Json::as_str).filter(|n| Some(*n) != default_module) {
                    facts.push(Fact::one("kotlin.moduleName", quote(mn)));
                }
            }
            if let Some(res) = compose_resources(m) {
                facts.push(Fact::one("composeResources.packageOfResClass", quote(&res.package)));
                facts.push(Fact::one("composeResources.nameOfResClass", quote(&res.class_name)));
                facts.push(Fact::one("composeResources.publicResClass", res.public.to_string()));
                if let Some(dir) = res.source_directory {
                    facts.push(Fact::one("composeResources.sourceDirectory", quote(&dir)));
                }
            }
            let parents = kmp_parents(k)?;
            let mut active = BTreeSet::new();
            let mut defaults = BTreeMap::new();
            for target in k["targets"].as_object().unwrap().keys() {
                let tname = if target == "jvm" { jvm_name.as_str() } else { target.as_str() };
                for test in [false, true] {
                    active.extend(Kmp::resolve_for(target, tname, android_host_test, test, &parents)?.sets);
                    for edge in Kmp::standard_for(target, tname, android_host_test, test).windows(2) {
                        defaults.insert(edge[1].clone(), edge[0].clone());
                    }
                }
            }
            if android_device_test {
                active.extend(Kmp::resolve_device(&parents)?.sets);
                defaults.insert("androidDeviceTest".into(), "commonTest".into());
            }
            let mut base = std::path::PathBuf::from(self.root);
            for part in std::path::Path::new(&dir).components() {
                if part == std::path::Component::ParentDir { base.pop(); } else { base.push(part); }
            }
            let rel_to_base = |d: &std::path::Path| -> String {
                let (mut a, mut b) = (d.components().peekable(), base.components().peekable());
                while a.peek().is_some() && a.peek() == b.peek() { a.next(); b.next(); }
                let up: std::path::PathBuf = b.map(|_| "..").collect();
                up.join(a.collect::<std::path::PathBuf>()).to_string_lossy().into_owned()
            };
            for (set, cfg) in k["sourceSets"].as_object().into_iter().flatten() {
                if !active.contains(set) { continue; }
                let field = if Kmp::standard_set(set) { set.clone() } else { format!("customSourceSets[{}]", key(set)) };
                if let Some(names) = parents.get(set) {
                    if names.iter().ne(defaults.get(set)) {
                        facts.push(Fact::one(format!("{field}.dependsOn"), format!("[{}]", names.iter().map(|s| quote(s)).collect::<Vec<_>>().join(", "))));
                    }
                }
                for bucket in ["api","implementation","compileOnly","runtimeOnly","runtimeClasspath","ksp"] {
                    for d in list(cfg,bucket) {
                        facts.push(Fact::of(format!("{field}.{bucket}"), self.dependency(d)?));
                    }
                }
                let usual_set = base.join("src").join(set);
                let mut seen_src = BTreeSet::new();
                for d in list(cfg, "dirs").filter_map(Json::as_str).map(std::path::Path::new) {
                    if d == usual_set.join("kotlin") || d == usual_set.join("java") || d.starts_with(base.join("build")) {
                        continue;
                    }
                    let rel = rel_to_base(d);
                    if seen_src.insert(("kotlin", rel.clone())) {
                        facts.push(Fact::of(format!("sources[{}].kotlin", key(set)), quote(&rel)));
                    }
                }
                for d in list(cfg, "resourceDirs").filter_map(Json::as_str).map(std::path::Path::new) {
                    if d == usual_set.join("resources") || d.starts_with(base.join("build")) {
                        continue;
                    }
                    let rel = rel_to_base(d);
                    if seen_src.insert(("resources", rel.clone())) {
                        facts.push(Fact::of(format!("sources[{}].resources", key(set)), quote(&rel)));
                    }
                }
            }
            return Ok(Module { path, dir, kind, conventions: BTreeSet::new(), facts, unknown: &[] });
        }
        if kind == "assetPack" {
            let fact = |at: &str, key: &str| text(&m["pack"], key).map(|v| Fact::one(at, quote(&v))).ok_or_else(|| format!("{path}: Gradle does not say the {key} of the asset pack"));
            let facts = vec![fact("packName", "name")?, fact("deliveryType", "delivery")?];
            return Ok(Module { path, dir, kind, conventions: BTreeSet::new(), facts, unknown: &[] });
        }
        let a = &m["android"];
        let k = &m["tasks"]["kotlin"];
        let mut f: Vec<Fact> = vec![];
        for (key, value) in m["replacements"].as_object().into_iter().flatten() {
            if let Some(value) = value.as_str() {
                let target = if value.starts_with(':') { format!(":projects{}", value.replace(':', ".")) } else { quote(value) };
                f.push(Fact::one(format!("replace[{}]", quote(key)), target));
            }
        }
        let mut note = |t: String| notes.push(format!("{path}: {t}"));

        let mut features: BTreeSet<&str> = BTreeSet::new();
        let mut conventions = BTreeSet::new();
        for p in list(m, "plugins").filter_map(Json::as_str) {
            let class = p.trim_end_matches("_Decorated").rsplit('.').next().unwrap_or(p);
            if p == crate::sqldelight::PLUGIN && crate::sqldelight::model(m).is_some() { continue; }
            if p == crate::paparazzi::PLUGIN && crate::paparazzi::importable(m).is_ok() { features.insert("paparazzi"); continue; }
            if !p.contains('.') {
                conventions.insert(class.to_string());
            } else if !p.starts_with("org.gradle.") && !p.starts_with("com.android.") {
                match PLUGINS.iter().find(|x| x.0 == class) {
                    Some((_, "")) => {}
                    Some((_, "-")) => {
                        idle.insert(class.to_string());
                    }
                    Some((_, name)) => {
                        features.insert(name);
                    }
                    // Said below, with the reason.
                    None if STATIC_TOOLS.iter().any(|t| t.0 == p.trim_end_matches("_Decorated")) && m["staticTools"].is_object() => {}
                    None => note(format!("Tandoor has no word for the plugin {class}")),
                }
            }
        }

        // Settings.
        let mut parts = vec![];
        let mut one = |name: &str, v: Option<String>| f.extend(v.map(|v| Fact::one(name, v)));
        let quoted = |o: &Json, key: &str| text(o, key).map(|t| quote(&t));
        let number = |o: &Json, key: &str| o.get(key).and_then(Json::as_i64).map(|n| n.to_string());
        one("applicationId", quoted(a, "applicationId"));
        if kind == "androidApplication" {
            one("versionCode", number(a, "versionCode"));
            one("versionName", quoted(a, "versionName"));
            for name in ["dynamicFeatures", "assetPacks"] {
                for module in list(a, name).filter_map(Json::as_str) {
                    if !self.dirs.contains_key(module) { return Err(format!("{path}, {name}: no module {module}")); }
                    parts.push(Fact::of(name, format!(":projects{}", module.replace(':', "."))));
                }
            }
        }
        one("namespace", quoted(a, "namespace"));
        one("compileSdk", number(a, "compileSdk"));
        if a["compileSdkMinor"].as_i64().unwrap_or(0) != 0 { one("compileSdkMinor", number(a, "compileSdkMinor")); }
        one("minSdk", number(a, "minSdk"));
        one("targetSdk", number(a, "targetSdk"));
        if kind == "androidLibrary" && a["androidResources"] == false { one("androidResources", Some("false".into())); }
        // A feature has the same words for these, and no prefix.
        let prefix = text(a, "resourcePrefix").filter(|_| kind != "dynamicFeature");
        one("resourcePrefix", prefix.map(|p| if p == crate::project::prefix_from(if path == ":" { self.project_name } else { &path }) { ":fromModulePath".into() } else { quote(&p) }));
        let java = text(&m["tasks"]["java"], "target").or_else(|| text(k, "jvmTarget"));
        if let (Some(j), Some(t)) = (&java, text(k, "jvmTarget").filter(|t| Some(t) != java.as_ref())) {
            note(format!("Java is compiled for {j} and Kotlin for {t}; Tandoor has one version for both"));
        }
        if kind == "jvmLibrary" && !k.is_object() && m["tasks"]["java"].is_object() {
            one("kotlin.addStdlib", Some("false".into()));
        }
        let default_module = if path == ":" { Some(self.project_name) } else { path.rsplit(':').next() };
        one("kotlin.moduleName", text(k, "moduleName").filter(|n| Some(n.as_str()) != default_module).map(|n| quote(&n)));
        one("java", java.map(|j| j.trim_start_matches("1.").to_string()));
        f.extend(parts);
        for x in ["viewBinding", "prefab"] {
            if a["features"][x] == true {
                features.insert(x);
            }
        }
        if a["features"]["dataBinding"] == true {
            features.insert("dataBinding");
        }
        if a["features"]["aidl"] == true {
            features.insert("aidl");
        }
        text_map("resValues", &a["resourceValues"], &mut f);
        placeholders("", &a["placeholders"], &mut f);

        // Constants. What a script adds to the variants alone shows only in the end; it goes to the whole module.
        let own = ["DEBUG", "APPLICATION_ID", "LIBRARY_PACKAGE_NAME", "BUILD_TYPE", "VERSION_CODE", "VERSION_NAME"];
        let said: Vec<&Json> = std::iter::once(&a["constants"]).chain(list(a, "flavors").map(|x| &x["constants"])).chain(list(a, "buildTypes").map(|x| &x["constants"])).collect();
        if a["features"]["buildConfig"] == true {
            constants("", &a["constants"], &mut f);
            for (n, c) in a["constantsInEffect"].as_object().into_iter().flatten().filter(|(n, _)| !own.contains(&n.as_str()) && !n.starts_with("FLAVOR") && !said.iter().any(|s| s.get(n.as_str()).is_some())) {
                constants("", &serde_json::json!({ n.as_str(): c }), &mut f);
            }
            if !f.iter().any(|x| x.path.starts_with("buildConfig")) {
                f.push(Fact::one("buildConfig", "[:]"));
            }
        }

        // Tests and lint.
        let t = &a["tests"];
        if matches!(kind.as_str(), "androidApplication" | "dynamicFeature" | "androidLibrary" | "androidTest") {
            f.extend(quoted(t, "testApplicationId").map(|v| Fact::one("testing.device.applicationId", v)));
            f.extend(quoted(t, "testNamespace").map(|v| Fact::one("testing.device.namespace", v)));
            text_map("testing.device.runnerArguments", &t["runnerArguments"], &mut f);
        }
        if t["execution"] == "ANDROIDX_TEST_ORCHESTRATOR" {
            f.push(Fact::one("testing.device.orchestrator", "true"));
        }
        let runner = text(t, "runner").filter(|r| !r.starts_with("android.test."));
        f.extend(runner.map(|r| Fact::one("testing.device.runner", quote(&r))));
        for (on, path) in [(&t["resources"], "testing.unit.includeAndroidResources"), (&t["defaults"], "testing.unit.returnDefaultValues"), (&t["noAnimations"], "testing.device.animationsDisabled"), (&a["lint"]["sarif"], "lint.sarifReport"), (&a["lint"]["dependencies"], "lint.checkDependencies"), (&a["lint"]["ignoreTestSources"], "lint.ignoreTestSources"), (&a["selfInstrumenting"], "selfInstrumenting"), (&k["warningsAsErrors"], "kotlin.warningsAsErrors")] {
            if on == &true && (path != "selfInstrumenting" || kind == "androidTest") {
                f.push(Fact::one(path, "true"));
            }
        }
        let run = &m["testRun"];
        for (key, value) in m["testEnvironments"].as_object().into_iter().flatten() {
            if let Some(value) = value.as_str() {
                f.push(Fact::one(format!("testing.unit.jvmEnvironments[{}]", quote(key)), quote(value)));
            }
        }
        if kotlin_test_without_framework(m) { f.push(Fact::one("testing.unit.kotlinTestWithoutFramework", "true")); }
        if m["separateTestKapt"] == true { f.push(Fact::one("testing.unit.separateKapt", "true")); }
        if m["separateTestKsp"] == true { f.push(Fact::one("testing.unit.separateKsp", "true")); }
        if m["testFixtures"] == true {
            f.push(Fact::one("testing.fixtures", "{}"));
            if m["testFixturesResources"] == true {
                f.push(Fact::one("testing.fixtures.androidResources", "true"));
            }
        }
        f.extend(number(t, "targetSdk").map(|v| Fact::one("testing.targetSdk", v)));
        f.extend(test_run("testing.unit", run));
        for (n, d) in t["devices"].as_object().into_iter().flatten() {
            if let (Some(device), Some(level)) = (text(d, "device"), d["apiLevel"].as_i64()) {
                let image = text(d, "image").filter(|i| i != "aosp" && !i.is_empty()).map_or(String::new(), |i| format!(", image {}", quote(&i)));
                f.push(Fact::one(format!("testing.device.managedDevices[{n}]"), format!("{{ device {}, apiLevel {level}{image} }}", quote(&device))));
            }
        }
        if let Some(b) = text(&a["lint"], "baseline") { f.push(Fact::one("lint.baseline", quote(&b))); }
        if let Some(c) = text(&a["lint"], "lintConfig") { f.push(Fact::one("lint.lintConfig", quote(&c))); }
        if a["lint"]["release"] == true { f.push(Fact::one("lint.checkReleaseBuilds", "true")); }
        if a["lint"]["xml"] == true { f.push(Fact::one("lint.xmlReport", "true")); }
        if a["lint"]["warningsAsErrors"] == true { f.push(Fact::one("lint.warningsAsErrors", "true")); }
        if a["lint"]["abortOnError"] == false { f.push(Fact::one("lint.allowErrors", "true")); }
        if a["lint"]["checkAllWarnings"] == true { f.push(Fact::one("lint.checkAllWarnings", "true")); }
        if a["lint"]["ignoreWarnings"] == true { f.push(Fact::one("lint.ignoreWarnings", "true")); }
        for field in ["disable", "enable", "checkOnly", "fatal", "error", "warning", "informational"] {
            f.extend(list(&a["lint"], field).filter_map(Json::as_str).map(|x| Fact::of(format!("lint.{field}"), quote(x))));
        }
        for (d, l) in a["missing"].as_object().into_iter().flatten() {
            let names: Vec<String> = l.as_array().into_iter().flatten().filter_map(Json::as_str).map(|n| format!(":{n}")).collect();
            f.push(Fact::one(format!("missingDimensions[{d}]"), format!("[{}]", names.join(", "))));
        }
        let in_module = |p: &str| {
            let r = self.relative(p);
            if r.starts_with('/') || dir.is_empty() { return r.to_string(); }
            r.strip_prefix(&format!("{dir}/")).map_or_else(|| format!("{}{r}", "../".repeat(dir.split('/').count())), String::from)
        };
        let rules = |at: &str, x: &Json, f: &mut Vec<Fact>| {
            if kind == "androidLibrary" {
                f.extend(list(x, "consumerKeep").filter_map(Json::as_str).map(|p| Fact::of(format!("{at}consumerKeepRules"), quote(&in_module(p)))));
            } else if matches!(kind.as_str(), "androidApplication" | "dynamicFeature") {
                for p in list(x, "keep").filter_map(Json::as_str) {
                    let name = p.rsplit('/').next().unwrap_or(p);
                    f.push(Fact::of(format!("{at}keepRules"), if name.starts_with("proguard-android-optimize.txt") { ":androidOptimize".into() } else if name.starts_with("proguard-android.txt") { ":android".into() } else { quote(&in_module(p)) }));
                }
            }
        };
        rules("", a, &mut f);
        let mut keys = BTreeSet::new();

        // Settings of features, which come after the features themselves.
        let mut late: Vec<Fact> = vec![];
        // A module has only one of them.
        let (c, tool, usual) = match &m["effective"]["cmake"] {
            c if c.is_object() => (c, "cmake", "CMakeLists.txt"),
            _ => (&m["effective"]["ndkBuild"], "ndkBuild", ""),
        };
        if let Some(file) = m["effective"]["native"][0].as_str().filter(|_| c.is_object()) {
            features.insert("nativeCode");
            let file = in_module(file);
            late.extend((file != usual).then(|| Fact::one(format!("nativeCode.{tool}"), quote(&file))));
            late.extend(text(c, "ndk").map(|v| Fact::one("nativeCode.ndk", quote(&v))));
            late.extend(text(c, "version").filter(|v| v != "3.22.1").map(|v| Fact::one("nativeCode.cmakeVersion", quote(&v))));
            for (theirs, ours) in NATIVE {
                let more = if ours == "abis" { published_abis(m) } else { vec![] };
                late.extend(list(c, theirs).filter_map(Json::as_str).chain(more).map(|v| Fact::of(format!("nativeCode.{ours}"), quote(v))));
            }
            for x in list(&a["prefabPackage"], "modules") {
                let Some(name) = text(x, "name") else { continue };
                let mut parts = vec![];
                parts.extend(text(x, "headers").map(|h| format!("headers {}", quote(&in_module(&h)))));
                parts.extend(text(x, "libraryName").map(|n| format!("libraryName {}", quote(&n))));
                parts.extend((x["headerOnly"] == true).then(|| "headerOnly true".to_string()));
                let exports: Vec<String> = list(&m["effective"]["nativeOptions"], &format!("prefab.{name}.exportLibraries")).filter_map(Json::as_str).map(quote).collect();
                if !exports.is_empty() {
                    parts.push(format!("exportLibraries [{}]", exports.join(", ")));
                }
                f.push(Fact::one(format!("prefabPublishing[{}]", key(&name)), format!("{{ {} }}", parts.join(", "))));
            }
            // The package has the version of the project, and in Tandoor that is the one to publish.
            if let Some(v) = text(&a["prefabPackage"], "version").filter(|v| v != "unspecified" && list(&a["prefabPackage"], "modules").next().is_some()) {
                f.push(Fact::one("publishing.version", quote(&v)));
            }
        }

        // Sources in other places than Tandoor looks at by itself.
        let sets = if a.is_object() { &a["sourceSets"] } else { &m["sourceSets"] };
        for (set, kinds) in sets.as_object().into_iter().flatten() {
            let mut seen = BTreeSet::new();
            for (kind, dir) in other_folders(self.root, &dir, set, kinds) {
                if seen.insert((kind, dir.clone())) {
                    f.push(Fact::of(format!("sources[{}].{kind}", key(set)), quote(&dir)));
                }
            }
        }
        if a.is_object() {
            if kind == "androidApplication" {
                if let Some(asset) = text(&m["licensee"], "asset") {
                    f.push(Fact::one("licenseeAsset", quote(&asset)));
                }
            }
            if matches!(kind.as_str(), "androidApplication" | "androidLibrary") {
                if let Some(res) = text(&m["aboutLibraries"], "resource") {
                    f.push(Fact::one("aboutLibrariesResource", quote(&res)));
                }
            }
            for copy in list(m, "generatedAssets") {
                let Some(name) = text(copy, "name") else { continue };
                let mut parts = if let Some(prop) = text(copy, "fromProperty") {
                    vec![format!("fromProperty {}", quote(&prop))]
                } else {
                    let sources: Vec<String> = list(copy, "from").filter_map(Json::as_str).map(|p| quote(&in_module(p))).collect();
                    vec![format!("from [{}]", sources.join(", "))]
                };
                if let Some(into) = text(copy, "into").filter(|s| !s.is_empty()) {
                    parts.push(format!("into {}", quote(&into)));
                }
                let include: Vec<String> = list(copy, "include").filter_map(Json::as_str).map(quote).collect();
                if !include.is_empty() {
                    parts.push(format!("include [{}]", include.join(", ")));
                }
                let exclude: Vec<String> = list(copy, "exclude").filter_map(Json::as_str).map(quote).collect();
                if !exclude.is_empty() {
                    parts.push(format!("exclude [{}]", exclude.join(", ")));
                }
                if copy["flatten"] == true {
                    parts.push("flatten true".into());
                }
                f.push(Fact::one(format!("generatedAssets[{}]", key(&name)), format!("{{ {} }}", parts.join(", "))));
            }
        }

        // Flavors and build types.
        let debug_aliases: BTreeSet<&str> = list(a, "standardDebugAliases").filter_map(Json::as_str).collect();
        let signing_name = |s: String| if a["standardDebugCredentials"] == true && debug_aliases.contains(s.as_str()) { "debug".into() } else { s };
        let (mut flavors, mut types) = (vec![], vec![]);
        for x in list(a, "flavors") {
            let name = text(x, "name").unwrap_or_default();
            let at = |p: &str| format!("flavors[{name}].{p}");
            if matches!(kind.as_str(), "androidApplication" | "dynamicFeature" | "androidLibrary" | "androidTest") {
                text_map(&at("runnerArguments"), &x["runnerArguments"], &mut f);
                for field in ["testApplicationId", "testRunner"] {
                    f.extend(quoted(x, field).map(|v| Fact::one(at(field), v)));
                }
            }
            if matches!(kind.as_str(), "androidApplication" | "androidTest") {
                f.extend(quoted(x, "applicationId").map(|v| Fact::one(at("applicationId"), v)));
                f.extend(number(x, "targetSdk").map(|v| Fact::one(at("targetSdk"), v)));
                if let Some(s) = text(x, "signing").map(&signing_name) {
                    f.push(Fact::one(at("signing"), format!(":{s}")));
                    if s != "debug" { keys.insert(s); }
                }
            }
            if kind == "androidApplication" {
                f.extend(quoted(x, "versionName").map(|v| Fact::one(at("versionName"), v)));
                f.extend(number(x, "versionCode").map(|v| Fact::one(at("versionCode"), v)));
            }
            f.extend(text(x, "dimension").map(|d| Fact::one(at("dimension"), format!(":{d}"))));
            f.extend(quoted(x, "idSuffix").map(|v| Fact::one(at("applicationIdSuffix"), v)));
            f.extend(quoted(x, "nameSuffix").map(|v| Fact::one(at("versionNameSuffix"), v)));
            f.extend(number(x, "minSdk").map(|v| Fact::one(at("minSdk"), v)));
            constants(&at(""), &x["constants"], &mut f);
            f.extend(list(x, "abiFilters").filter_map(Json::as_str).map(|abi| Fact::of(at("abiFilters"), quote(abi))));
            text_map(&at("resValues"), &x["resourceValues"], &mut f);
            placeholders(&at(""), &x["placeholders"], &mut f);
            rules(&at(""), x, &mut f);
            flavors.push(name);
        }
        if features.contains("baselineProfile") && a["dexLayoutOptimization"] == true {
            f.push(Fact::one("baselineProfile.dexLayoutOptimization", "true"));
        }
        let mut measured = vec![];
        for x in list(a, "buildTypes") {
            let name = text(x, "name").unwrap_or_default();
            types.push(name.clone());
            if x["coverage"] == true {
                measured.push(format!(":{name}"));
            }
            let generated = features.contains("baselineProfile") && profile_build_type(&name);
            if generated && selected_type(m) != Some(name.as_str()) {
                continue;
            }
            let at = |p: &str| format!("buildTypes[{name}].{p}");
            if generated && kind == "androidApplication" {
                let effective = &m["effective"];
                let profileable = x["profileable"].as_bool().ok_or_else(|| format!("{path}: missing {name} profileable setting"))?;
                if effective["profileable"] != profileable || effective["testOnly"] != false {
                    return Err(format!("{path}: cannot reproduce {name} profileable or testOnly manifest settings"));
                }
                f.push(Fact::one(at("profileable"), profileable.to_string()));
                // The plugin adds release's generated profiles to benchmarkRelease
                // only. Use the merge task's inputs, never infer them from a name.
                let base = std::path::Path::new(self.root).join(&dir);
                let release = "src/release/generated/baselineProfiles";
                if list(effective, "profileDirectories").filter_map(Json::as_str).any(|d| std::path::Path::new(d) == base.join(release)) {
                    f.push(Fact::of(format!("sources[{name}].baselineProfiles"), quote(release)));
                }
            } else if kind == "androidApplication" && x["profileable"] == true {
                f.push(Fact::one(at("profileable"), "true"));
            }
            if kind == "androidApplication" {
                f.extend(quoted(x, "debugSymbolLevel").map(|v| Fact::one(at("debugSymbolLevel"), v)));
            }
            if x["pseudoLocalesEnabled"] == true { f.push(Fact::one(at("pseudoLocalesEnabled"), "true")); }
            if let Some(debuggable) = x["debuggable"].as_bool() {
                if debuggable != (name == "debug") {
                    f.push(Fact::one(at("debuggable"), debuggable.to_string()));
                }
            }
            if x["minify"] == true {
                f.push(Fact::one(at("minify"), "true"));
            }
            f.extend(quoted(x, "idSuffix").map(|v| Fact::one(at("applicationIdSuffix"), v)));
            f.extend(quoted(x, "nameSuffix").map(|v| Fact::one(at("versionNameSuffix"), v)));
            constants(&at(""), &x["constants"], &mut f);
            f.extend(list(x, "abiFilters").filter_map(Json::as_str).map(|abi| Fact::of(at("abiFilters"), quote(abi))));
            text_map(&at("resValues"), &x["resourceValues"], &mut f);
            placeholders(&at(""), &x["placeholders"], &mut f);
            rules(&at(""), x, &mut f);
            if x["shrink"] == true {
                f.push(Fact::one(at("shrinkResources"), "true"));
            }
            let fallbacks: Vec<String> = list(x, "fallbacks").filter_map(Json::as_str).map(|n| format!(":{n}")).collect();
            if !fallbacks.is_empty() {
                f.push(Fact::one(at("fallbacks"), format!("[{}]", fallbacks.join(", "))));
            }
            if matches!(kind.as_str(), "androidApplication" | "androidTest") {
                if x["unsigned"] == true {
                    f.push(Fact::one(at("unsigned"), "true"));
                }
                // An explicit debug key also takes precedence over any flavor key.
                if let Some(s) = text(x, "signing").map(&signing_name).filter(|s| s != "debug" || name != "debug"
                    || list(a, "flavors").any(|fl| fl["signing"].is_string())) {
                    f.push(Fact::one(at("signing"), format!(":{s}")));
                    if s != "debug" { keys.insert(s); }
                }
            }
            if x["resValues"].as_object().is_some_and(|o| !o.is_empty()) {
                note(format!("build type {name} has resValues; write them by hand"));
            }
        }

        if matches!(kind.as_str(), "androidApplication" | "androidTest") && a["standardDebugCredentials"] == true {
            use std::path::{Component, Path};
            let local = |file: &&str| Path::new(self.root).is_absolute() &&
                Path::new(file).strip_prefix(self.root).is_ok_and(|path| path.file_name().is_some()
                    && path.components().all(|c| matches!(c, Component::Normal(_))));
            if let Some(file) = a["keys"]["debug"].as_str().filter(local) {
                f.push(Fact::one("debugKeystore", quote(&in_module(file))));
            }
        }
        for s in keys {
            let var = |what: &str| format!("{{ env {} }}", quote(&format!("{}_{what}", s.to_uppercase())));
            let store = match a["keys"][&s].as_str() {
                None => var("STORE_FILE"),
                Some(p) if normal_absolute(self.root) && normal_absolute(p)
                    && !std::path::Path::new(p).starts_with(self.root)
                    && m["effective"]["signing"]["file"].as_str() == Some(p)
                    // A shared file alone cannot identify which config Gradle used.
                    && a["keys"].as_object().is_some_and(|keys| keys.values().filter(|v| v.as_str() == Some(p)).count() == 1)
                    && (self.store_file)(&format!("{}_STORE_FILE", s.to_uppercase())).as_deref() == Some(p)
                    => var("STORE_FILE"),
                Some(p) => quote(&in_module(p)),
            };
            f.push(Fact::one(format!("signing[{s}]"), format!("{{ storeFile {store}, storePassword {}, keyAlias {}, keyPassword {} }}", var("STORE_PASSWORD"), var("KEY_ALIAS"), var("KEY_PASSWORD"))));
            note(format!("the key {s} needs its passwords from the environment; its entry in `signing` says under which names"));
        }

        // The external Kotlin plugin adds its standard library after AGP's binding APIs.
        if list(&m["declared"], "api").filter_map(|d| d["lib"].as_str())
            .take_while(|l| !l.starts_with("org.jetbrains.kotlin:kotlin-stdlib:"))
            .any(|l| l.starts_with("androidx.databinding:"))
            && list(&m["declared"], "api").any(|d| d["lib"].as_str().is_some_and(|l| l.starts_with("org.jetbrains.kotlin:kotlin-stdlib:"))) {
            f.push(Fact::one("kotlin.stdlibAfterBinding", "true"));
        }
        // Dependencies.
        let kotlin = self.catalog.plugins.values().find(|p| p.0.starts_with("org.jetbrains.kotlin")).and_then(|p| p.1.clone()).unwrap_or_default();
        let (mut protoc, mut lite, mut for_kotlin) = (None, false, false);
        let mut deps: Vec<Fact> = vec![];
        for (c, all) in m["declared"].as_object().into_iter().flatten() {
            for d in all.as_array().into_iter().flatten() {
                let lib = text(d, "lib").unwrap_or_default();
                if c == "protobufToolsLocator_protoc" {
                    protoc = Some(self.library(&lib));
                }
                if internal(c) || is_hot_reload_dev(m, c) {
                    continue;
                }
                if c == "androidTestUtil" {
                    if let Some(files) = device_helper_files(self.root, &dir, &d["files"]) {
                        let paths = files.iter().map(|p| quote(p)).collect::<Vec<_>>().join(", ");
                        f.push(Fact::of("testing.device.helpers", format!("{{ files [{paths}] }}")));
                    } else if !lib.is_empty() {
                        f.push(Fact::of("testing.device.helpers", self.library(&lib)));
                    } else if let Some(module) = text(d, "module") {
                        if !self.dirs.contains_key(module.as_str()) { return Err(format!("{path}, androidTestUtil: no module {module}")); }
                        f.push(Fact::of("testing.device.helpers", if module == ":" { ":projects".into() } else { format!(":projects{}", module.replace(':', ".")) }));
                    } else {
                        note("androidTestUtil needs prebuilt APKs in the project".into());
                    }
                    continue;
                }
                let value = if c.starts_with("kapt") && d["files"].is_array() {
                    let files = list(d, "files").filter_map(Json::as_str).map(|f| quote(&in_module(f))).collect::<Vec<_>>();
                    format!("{{ files [{}] }}", files.join(", "))
                } else { self.dependency(d).map_err(|e| format!("{path}, {c}: {e}"))? };
                let to_module = |name: &str| (c == name).then(|| value.clone());
                if let Some(v) = to_module("coreLibraryDesugaring") {
                    f.push(Fact::one("desugaring", v));
                } else if let Some(v) = to_module("lintPublish") {
                    f.push(Fact::one("lint.publish", v));
                } else if let Some(v) = to_module("lintChecks") {
                    f.push(Fact::of("lint.checks", v));
                } else if let Some(v) = to_module("baselineProfile") {
                    f.push(Fact::one("baselineProfile.from", v));
                } else if let Some(v) = to_module("testedApks") {
                    f.push(Fact::one("app", v));
                } else if metro_runtime(c, &lib) && features.contains("metro") {
                    late.push(Fact::one("metro.version", quote(lib.rsplit(':').next().unwrap_or_default())));
                } else if c == "api" && lib.starts_with("androidx.databinding:viewbinding:") && features.contains("viewBinding") {
                    let v = lib.rsplit(':').next().unwrap_or_default();
                    if v != crate::project::ANDROID_PLUGIN {
                        late.push(Fact::one("viewBinding.version", quote(v)));
                    }
                } else if let Some(part) = binding_part(&kind, c, &lib).filter(|_| features.contains("dataBinding")) {
                    let v = lib.rsplit(':').next().unwrap_or_default();
                    // The compiler has the version of the setting. The other libraries can only have the same one.
                    if part == "databinding-compiler" && v != crate::project::ANDROID_PLUGIN && !late.iter().any(|f| f.path == "dataBinding.version") {
                        late.push(Fact::one("dataBinding.version", quote(v)));
                    }
                } else if lib == format!("org.jetbrains.kotlin:kotlin-stdlib:{kotlin}") && c == "api" {
                    // Its Gradle plugin adds it, and so does Tandoor.
                } else if m["testFixtures"] == true && d["module"].as_str() == Some(path.as_str())
                    && (c == "testFixturesApi" && d["testFixtures"] != true
                        || matches!(c.as_str(), "testImplementation" | "androidTestImplementation") && d["testFixtures"] == true) {
                    // Gradle's test-fixtures plugin wires main -> testFixtures and testFixtures -> tests implicitly.
                } else {
                    if lib.starts_with("com.google.protobuf:") {
                        lite |= lib.contains("lite");
                        for_kotlin |= lib.contains("kotlin");
                    }
                    match place(c, &flavors, &types) {
                        Some(Ok(p)) if deps.iter().any(|d| d.path == p && d.value == value) => note(format!("{value} is twice in {c}; once is enough")),
                        Some(Ok(p)) => deps.push(Fact { library: lib, ..Fact::of(p, value) }),
                        Some(Err(e)) => return Err(format!("{path}: {e}")),
                        // What ktlint and detekt consist of is no part of the module.
                        None if ["ktlint", "detekt"].iter().any(|t| c.starts_with(t) && m["staticTools"][t].is_object()) => {}
                        None => note(format!("the configuration {c} is not known: {value}")),
                    }
                }
            }
        }

        // Standalone androidTest modules may declare targetProjectPath without a testedApks configuration.
        if kind == "androidTest" && !f.iter().any(|x| x.path == "app") {
            if let Some(target) = text(a, "targetProjectPath") {
                if !self.dirs.contains_key(target.as_str()) { return Err(format!("{path}, targetProjectPath: no module {target}")); }
                f.push(Fact::one("app", if target == ":" { ":projects".into() } else { format!(":projects{}", target.replace(':', ".")) }));
            }
        }

        if features.contains("dataBinding") {
            let has = |part: &str| list(&m["declared"], "api").any(|d| text(d, "lib").is_some_and(|l| l.starts_with(&format!("androidx.databinding:{part}:"))));
            for (part, setting) in [("databinding-adapters", "addDefaultAdapters"), ("databinding-ktx", "addKtx")] {
                if !has(part) {
                    late.push(Fact::one(format!("dataBinding.{setting}"), "false"));
                }
            }
        }

        // Features with their settings.
        if kind == "jvmLibrary" && deps.iter().any(|d| d.path == "dependencies.ksp" && d.library.starts_with("com.google.dagger:hilt-compiler")) {
            features.insert("hilt");
        }
        if !measured.is_empty() {
            features.insert("coverage");
        }
        let uses_ksp = list(m, "plugins").filter_map(Json::as_str).any(|p| p.ends_with("KspGradleSubplugin"));
        if uses_ksp && !deps.iter().any(|d| d.path.ends_with(".ksp")) {
            note("it applies KSP, but has no code generator; Tandoor does not run it".into());
        }
        for name in ["ktlint", "detekt"] {
            let tool = &m["staticTools"][name];
            if !tool.is_object() {
                continue;
            }
            let odd = static_tool_gaps(tool);
            if odd.is_empty() {
                features.insert(name);
                late.extend(self.static_tool(name, tool));
            } else {
                note(format!("{name} stays with Gradle: {}", odd.join("; ")));
            }
        }
        f.extend(features.iter().map(|x| Fact::one(*x, "{}")));
        f.extend(late);
        if let Some(v) = text(a, "jacoco").filter(|v| !measured.is_empty() && v != "0.8.14") {
            f.push(Fact::one("coverage.jacoco", quote(&v)));
        }
        if !measured.is_empty() && measured != [":debug"] {
            f.push(Fact::one("coverage.measuredIn", format!("[{}]", measured.join(", "))));
        }
        // Keep JAR order and repeated options intact, including repeated keys.
        let plugins: Vec<_> = list(k, "compilerPlugins").filter_map(|plugin| {
            let id = plugin["id"].as_str()?;
            let dep = self.library(plugin["dep"].as_str()?);
            let prefix = format!("{id}:");
            let options: Vec<_> = list(k, "pluginOptions").filter_map(|o| o.as_str()?.strip_prefix(&prefix).map(quote)).collect();
            Some(format!("{{ id {}, dep {dep}, options [{}] }}", quote(id), options.join(", ")))
        }).collect();
        if !plugins.is_empty() {
            f.push(Fact::one("compilerPlugins", format!("[{}]", plugins.join(", "))));
        }
        for o in list(k, "pluginOptions").filter_map(Json::as_str) {
            if let Some(file) = o.strip_prefix("androidx.compose.compiler.plugins.kotlin:stabilityConfigurationPath=") {
                f.push(Fact::of("compose.stabilityFiles", quote(self.relative(file))));
            }
            if let Some((n, v)) = o.strip_prefix(Metro::PLUGIN).and_then(|o| o.strip_prefix(':')?.split_once('=')).filter(|(n, v)| !Metro::usual(n, v)) {
                f.push(Fact::one(format!("metro.options[{}]", quote(n)), quote(v)));
            }
        }
        if let Some(opts) = m["kaptOptions"].as_object() {
            for key in ["correctErrorTypes", "useBuildCache"] {
                if let Some(v) = opts.get(key).and_then(Json::as_bool) {
                    f.push(Fact::one(format!("kotlin.kapt.{key}"), v.to_string()));
                }
            }
            for (field, values) in [("arguments", &m["kaptOptions"]["arguments"]), ("javacOptions", &m["tasks"]["kapt"]["javacOptions"])] {
                for (name, value) in values.as_object().into_iter().flatten() {
                    if let Some(v) = value.as_str() {
                        f.push(Fact::one(format!("kotlin.kapt.{field}[{}]", quote(name)), quote(v)));
                    }
                }
            }
        }
        if list(m, "plugins").filter_map(Json::as_str).any(|p| p.trim_end_matches("_Decorated") == "androidx.room3.gradle.RoomGradlePlugin") {
            f.push(Fact::one("room.version", "3"));
        }
        if kind == "jvmLibrary" && m["desktopApplication"].is_object() {
            let da = &m["desktopApplication"];
            if let Some(mc) = text(da, "mainClass") {
                f.push(Fact::one("desktopApplication.mainClass", quote(&mc)));
            }
            for arg in list(da, "jvmArgs").filter_map(Json::as_str) {
                f.push(Fact::of("desktopApplication.jvmArgs", quote(arg)));
            }
            for field in ["packageName", "packageVersion", "description", "vendor", "appResourcesRootDir"] {
                if let Some(val) = text(da, field) {
                    f.push(Fact::one(format!("desktopApplication.{field}"), quote(&val)));
                }
            }
            for module in list(da, "modules").filter_map(Json::as_str) {
                f.push(Fact::of("desktopApplication.modules", quote(module)));
            }
            if da["macOS"].is_object() {
                for field in ["bundleID", "dockName", "appCategory", "minimumSystemVersion", "iconFile", "infoPlistExtraXml"] {
                    if let Some(val) = text(&da["macOS"], field) {
                        f.push(Fact::one(format!("desktopApplication.macOS.{field}"), quote(&val)));
                    }
                }
            }
            for plat in ["linux", "windows"] {
                if let Some(icon) = text(&da[plat], "iconFile") {
                    f.push(Fact::one(format!("desktopApplication.{plat}.iconFile"), quote(&icon)));
                }
            }
            let helpers: Vec<_> = list(da, "nativeHelpers").filter_map(|h| {
                let source = text(h, "source")?;
                let output = text(h, "output")?;
                let mut parts = vec![format!("source {}", quote(&source)), format!("output {}", quote(&output))];
                if let Some(kind) = text(h, "kind").filter(|k| k != "executable") {
                    parts.push(format!("kind {}", quote(&kind)));
                }
                if let Some(mn) = text(h, "moduleName") {
                    parts.push(format!("moduleName {}", quote(&mn)));
                }
                if let Some(os) = text(h, "targetOs").filter(|o| o != "macos") {
                    parts.push(format!("targetOs {}", quote(&os)));
                }
                if let Some(mv) = text(h, "minOsVersion") {
                    parts.push(format!("minOsVersion {}", quote(&mv)));
                }
                if h["optimize"] == false {
                    parts.push("optimize false".into());
                }
                let args: Vec<_> = list(h, "args").filter_map(Json::as_str).map(quote).collect();
                if !args.is_empty() {
                    parts.push(format!("args [{}]", args.join(", ")));
                }
                Some(format!("{{ {} }}", parts.join(", ")))
            }).collect();
            if !helpers.is_empty() {
                f.push(Fact::one("desktopApplication.nativeHelpers", format!("[{}]", helpers.join(", "))));
            }
        }
        for (name, v) in m["tasks"]["ksp"]["options"].as_object().into_iter().flatten() {
            let v = v.as_str().unwrap_or_default();
            match name.as_str() {
                "room.internal.schemaInput" => {
                    let file = self.relative(v);
                    f.push(Fact::one("room.schemaDirectory", quote(file.strip_prefix(&dir).map_or(file, |p| p.trim_start_matches('/')))));
                }
                "room.generateKotlin" if v == "false" => f.push(Fact::one("room.generateKotlin", "false")),
                n if n.starts_with("dagger.") && features.contains("hilt") || n.starts_with("room.") && features.contains("room") => {}
                n => f.push(Fact::one(format!("processorOptions[{}]", quote(n)), quote(v))),
            }
        }
        for arg in list(&m["tasks"]["java"], "args").filter_map(Json::as_str) {
            let Some(rest) = arg.strip_prefix("-A") else { continue };
            let (name, v) = rest.split_once('=').unwrap_or((rest, ""));
            if name.is_empty()
                || name.starts_with("dagger.") && features.contains("hilt")
                || name.starts_with("room.") && features.contains("room")
            {
                continue;
            }
            let path = format!("processorOptions[{}]", quote(name));
            if !f.iter().any(|x| x.path == path) {
                f.push(Fact::one(path, quote(v)));
            }
        }
        if let Some(sql) = crate::sqldelight::model(m) {
            f.push(Fact::one("sqlDelight.database", quote(&sql.database)));
            f.push(Fact::one("sqlDelight.packageName", quote(&sql.package_name)));
            if sql.verify_migrations { f.push(Fact::one("sqlDelight.verifyMigrations", "true")); }
        }
        if features.contains("protobuf") {
            match protoc {
                Some(p) => f.push(Fact::one("protobuf.protoc", p)),
                None => note("the version of protoc is not in the model; write it by hand".into()),
            }
            let said = m["tasks"]["proto"]["builtins"].as_array().filter(|l| !l.is_empty());
            if let Some(l) = said {
                lite = l.iter().any(|b| list(b, "options").any(|o| o == "lite"));
                for_kotlin = l.iter().any(|b| b["name"] == "kotlin");
            }
            f.extend([("lite", lite), ("kotlin", for_kotlin)].into_iter().filter(|x| x.1).map(|x| Fact::one(format!("protobuf.{}", x.0), "true")));
            if said.is_none() {
                note("whether protobuf generates the lite form and Kotlin is read from its library; check it".into());
            }
        }
        for arg in list(k, "free").filter_map(Json::as_str) {
            if features.contains("metro") && Metro::order().iter().any(|o| o == arg) {
                continue;
            }
            if let Some(name) = arg.strip_prefix("-opt-in=") {
                f.push(Fact::of("kotlin.optIn", quote(name)));
            } else if !PLUGIN_ARGUMENTS.contains(&arg) {
                f.push(Fact::of("kotlin.compilerArguments", quote(arg)));
            }
        }
        f.extend(list(k, "optIn").filter_map(Json::as_str).map(|n| Fact::of("kotlin.optIn", quote(n))));

        // What goes into the APK.
        let p = &a["packaging"];
        if kind == "androidApplication" {
            f.extend(quoted(p, "ndk").map(|v| Fact::one("packaging.nativeLibraries.ndk", v)));
            for (name, path) in [("noCompress", "noCompress"), ("locales", "locales")] {
                f.extend(list(p, name).filter_map(Json::as_str).map(|x| Fact::of(format!("packaging.{path}"), quote(x))));
            }
            if p["generateLocaleConfig"] == true || m["effective"]["localeConfig"] == true {
                f.push(Fact::one("packaging.generateLocaleConfig", "true"));
            }
            let density = &a["splits"]["density"];
            if density["enable"] == true {
                f.push(Fact::one("splits.density.enable", "true"));
                for key in ["include", "exclude", "compatibleScreens"] {
                    f.extend(list(density, key).filter_map(Json::as_str).map(|v| Fact::of(format!("splits.density.{key}"), quote(v))));
                }
                if density["universalApk"] == false { f.push(Fact::one("splits.density.universalApk", "false")); }
                for (name, offset) in density["versionCodeOffsets"].as_object().into_iter().flatten() {
                    if let Some(n) = offset.as_i64() { f.push(Fact::one(format!("splits.density.versionCodeOffsets[{}]", quote(name)), n.to_string())); }
                }
                text_map("splits.density.versionNames", &density["versionNames"], &mut f);
            }
            let abi_split = &a["splits"]["abi"];
            if abi_split["enable"] == true {
                f.push(Fact::one("splits.abi.enable", "true"));
                let mut abis: Vec<&str> = list(abi_split, "include").filter_map(Json::as_str).collect();
                abis.sort();
                abis.dedup();
                if abis.is_empty() && abi_split["universalApk"] == true {
                    for abi in crate::project::DEFAULT_SPLIT_ABIS {
                        f.push(Fact::of("splits.abi.exclude", quote(abi)));
                    }
                } else if abis != crate::project::DEFAULT_SPLIT_ABIS {
                    for abi in abis {
                        f.push(Fact::of("splits.abi.include", quote(abi)));
                    }
                }
                text_map("splits.abi.versionNames", &abi_split["versionNames"], &mut f);
                for (abi, offset) in abi_split["versionCodeOffsets"].as_object().into_iter().flatten() {
                    if let Some(n) = offset.as_i64() {
                        f.push(Fact::one(format!("splits.abi.versionCodeOffsets[{}]", quote(abi)), n.to_string()));
                    }
                }
                if abi_split["universalApk"] == true {
                    f.push(Fact::one("splits.abi.universalApk", "true"));
                }
            }
        }
        f.extend(list(p, "abiFilters").filter_map(Json::as_str).map(|abi| Fact::of("packaging.nativeLibraries.abiFilters", quote(abi))));
        for (key, to, own) in [("excludes", "exclude", &EXCLUDES[..]), ("pickFirsts", "pickFirst", &[]), ("merges", "merge", &MERGES)] {
            let more = list(p, key).filter_map(Json::as_str).filter(|x| !own.contains(x));
            f.extend(more.map(|x| Fact::of(format!("packaging.resources.{to}"), quote(x))));
        }
        for (key, to) in [("jniExcludes", "exclude"), ("jniPickFirsts", "pickFirst"), ("keepDebugSymbols", "keepDebugSymbols")] {
            f.extend(list(p, key).filter_map(Json::as_str).map(|x| Fact::of(format!("packaging.nativeLibraries.{to}"), quote(x))));
        }
        if p["legacyJni"] == true {
            f.push(Fact::one("packaging.nativeLibraries.compressed", "true"));
        }
        if let Some(v) = p["legacyDex"].as_bool() {
            f.push(Fact::one("packaging.dex.compressed", v.to_string()));
        }
        for n in ["splitAbi", "splitDensity", "splitLanguage", "archive", "libraries"] {
            if a["bundle"][n] == false {
                f.push(Fact::one(format!("bundle.{n}"), "false"));
            }
        }
        f.extend(deps);
        let unknown: &'static [&'static str] = match (m.get("android").is_some_and(|a| a.is_object()) || kind == "jvmLibrary", k.is_object()) {
            (true, true) => &[],
            (true, false) => &COMPILER,
            _ => &["kotlin.", "java", "compose.", "processorOptions", "compileSdk", "minSdk"],
        };
        if !unknown.is_empty() {
            note("the model has no compiler settings of it; it gets what the other modules share".into());
        }
        Ok(Module { path, dir, kind, conventions, facts: f, unknown })
    }
}

// Sharing.

fn has_android(kind: &str) -> bool {
    kind.starts_with("android") || kind == "dynamicFeature"
}

/// Whether a rule with this head can set the path. The parts of a feature are only for modules that have it.
fn takes(head: &str, path: &str) -> bool {
    let s = Schema::tandoor();
    let name = path.split(['.', '[']).next().unwrap_or(path);
    s.scope(head).or_else(|| s.root(head)).is_some_and(|id| s.scopes[id].props.iter().any(|p| &*p.name == name))
}

/// A list of ktlint or detekt. Its order can mean something, as with settings that go over earlier ones, so only a whole one is shared.
fn whole_list(f: &Fact) -> bool {
    f.element && STATIC_TOOLS.iter().any(|t| f.path.strip_prefix(t.1).is_some_and(|p| p.starts_with('.')))
}

/// The defaults that are true for all they reach; their facts leave the modules.
fn defaults(modules: &mut [Module]) -> Vec<Rule> {
    let which = |f: &dyn Fn(&Module) -> bool| -> BTreeSet<usize> { modules.iter().enumerate().filter(|m| f(m.1)).map(|m| m.0).collect() };
    let rule = |head: &str, feature: Option<&str>, modules| Rule { head: head.into(), on: None, feature: feature.map(Into::into), modules, facts: vec![] };
    let mut rules = vec![rule("Module", None, which(&|m| m.kind != "assetPack")), rule("Android", None, which(&|m| has_android(&m.kind)))];
    for kind in ["androidApplication", "dynamicFeature", "androidLibrary", "androidTest", "jvmLibrary"] {
        rules.push(rule(kind, None, which(&|m| m.kind == kind)));
    }
    rules.retain(|r| r.modules.len() > 1);
    let kinds = rules.len();
    for (head, block, library, _) in BRINGS {
        // A module can have the compiler without the libraries; its block then says so.
        let taken = which(&|m| {
            (head != "HiltJvm" || m.kind == "jvmLibrary") && (head != "HiltAndroid" || m.kind != "jvmLibrary")
                && m.facts.iter().any(|f| f.path == block && f.feature())
                && m.facts.iter().any(|f| f.library.starts_with(library))
        });
        if !taken.is_empty() {
            rules.push(rule(head, Some(block), taken));
        }
    }

    // What all modules with a tool for the sources say about it.
    for (head, block) in [("Ktlint", "ktlint"), ("Detekt", "detekt")] {
        let with: BTreeSet<usize> = (0..modules.len()).filter(|&i| modules[i].facts.iter().any(|f| f.path == block && f.feature())).collect();
        if with.len() < 2 {
            continue;
        }
        let of = |m: &Module, path: &str| m.facts.iter().filter(|f| f.path == path).cloned().collect::<Vec<_>>();
        let mut r = rule(head, Some(block), with);
        let first = *r.modules.first().unwrap();
        for path in distinct(modules[first].facts.iter().filter(|f| f.path.starts_with(&format!("{block}."))).map(|f| f.path.clone())) {
            let said = of(&modules[first], &path);
            if r.modules.iter().all(|&i| of(&modules[i], &path) == said) {
                for &i in &r.modules {
                    modules[i].facts.retain(|f| f.path != path);
                }
                r.facts.extend(said.into_iter().map(|f| Fact { path: path[block.len() + 1..].into(), ..f }));
            }
        }
        rules.push(r);
    }

    // Values: what most have, from the general to the particular.
    for r in rules[..kinds].iter_mut() {
        let paths: Vec<String> = distinct(r.modules.iter().flat_map(|&i| modules[i].facts.iter().filter(|f| !f.element && !f.feature()).map(|f| f.path.clone())));
        for p in paths.iter().filter(|p| !matches!(p.as_str(), "namespace" | "applicationId" | "app" | "compilerPlugins")) {
            if !takes(&r.head, p) {
                continue;
            }
            let of = |m: &Module| m.facts.iter().find(|f| f.path == *p).map(|f| f.value.clone());
            let knows: Vec<&Module> = r.modules.iter().map(|&i| &modules[i]).filter(|m| !m.unknown.iter().any(|u| p.starts_with(u))).collect();
            let values: Vec<String> = knows.iter().filter_map(|m| of(m)).collect();
            if values.len() < knows.len() || values.len() < 2 {
                continue;
            }
            let best = distinct(values.iter().cloned()).into_iter().max_by_key(|v| values.iter().filter(|w| *w == v).count()).unwrap_or_default();
            if values.iter().filter(|v| **v == best).count() * 10 < values.len() * 8 {
                continue;
            }
            for &i in &r.modules {
                modules[i].facts.retain(|f| f.path != *p || f.value != best);
            }
            r.facts.push(Fact::one(p.clone(), best));
        }
    }

    // Elements of lists: each to the largest group of modules that all have it, again and again.
    let elements = distinct(modules.iter().flat_map(|m| m.facts.iter().filter(|f| f.element && !whole_list(f)).cloned()));
    for e in elements {
        let relative = |r: &Rule| r.feature.as_ref().map_or(Some(e.path.clone()), |x| match e.path.strip_prefix(&format!("{x}.")) {
            Some(p) => Some(p.to_string()),
            None => e.dependency().then(|| e.path.clone()).filter(|p| !p.starts_with("flavors")),
        });
        loop {
            let has = |i: &usize| modules[*i].facts.contains(&e);
            let best = rules.iter().enumerate().filter(|(_, r)| relative(r).is_some_and(|p| takes(&r.head, &p))).filter(|(_, r)| {
                let n = r.modules.iter().filter(|i| has(i)).count();
                let rest: Vec<_> = r.modules.iter().filter(|i| !has(i)).collect();
                // One module may differ in how it is compiled; what a module depends on has no exceptions.
                let known = rest.iter().filter(|i| !modules[***i].unknown.iter().any(|u| e.path.starts_with(u))).count();
                // What a feature brings are its own libraries, and what else Hilt's code generator needs.
                let feature = BRINGS.iter().find(|b| b.0 == r.head);
                // A default is prepended to every module's remaining declarations.
                // Only lift a shared prefix. Feature blocks are positioned by arrange().
                if feature.is_none() && e.dependency() && r.modules.iter().any(|&i|
                    modules[i].facts.iter().find(|f| f.path == e.path) != Some(&e)) {
                    return false;
                }
                if feature.is_some_and(|b| e.dependency() && !e.library.starts_with(b.3) && !(b.1 == "hilt" && e.path.ends_with(".ksp"))) {
                    return false;
                }
                // Two modules can use the same library by chance.
                let enough = feature.is_some() || n > 2 || n > 1 && !e.dependency();
                n > 0 && (known == 0 && enough || !e.dependency() && known == 1 && n >= 20)
            });
            let Some(at) = best.max_by_key(|(i, r)| (r.modules.len(), *i)).map(|b| b.0) else { break };
            let path = relative(&rules[at]).unwrap_or_default();
            rules[at].facts.push(Fact { path, ..e.clone() });
            let gone: Vec<usize> = rules[at].modules.iter().copied().collect();
            for i in gone {
                let m = &mut modules[i];
                if m.facts.contains(&e) {
                    m.facts.retain(|f| *f != e);
                } else if !m.unknown.iter().any(|u| e.path.starts_with(u)) {
                    m.facts.push(Fact::one(format!("{}.!remove", e.path), e.value.clone()));
                }
            }
        }
    }
    // Where the block is, but not what it would bring.
    for r in rules[kinds..].iter() {
        let block = r.feature.clone().unwrap_or_default();
        for (i, m) in modules.iter_mut().enumerate() {
            let reached = applies(r, i, m) && !r.modules.contains(&i);
            if reached && r.facts.iter().any(Fact::dependency) {
                m.facts.push(Fact::one(format!("{block}.addLibraries"), "false"));
                for f in r.facts.iter().filter(|f| !f.dependency()) {
                    m.facts.push(Fact::one(format!("{block}.{}.!remove", f.path), f.value.clone()));
                }
            }
        }
    }
    rules.retain(|r| !r.facts.is_empty());
    rules
}

/// What the modules with one of the project's own plugins share, when that is more than one thing.
fn presets(modules: &mut [Module], rules: &mut Vec<Rule>) {
    let mut left: BTreeSet<usize> = (0..modules.len()).collect();
    loop {
        let names = distinct(modules.iter().flat_map(|m| m.conventions.iter().cloned()));
        let candidates = names.iter().filter_map(|c| {
            let with: BTreeSet<usize> = left.iter().copied().filter(|&i| modules[i].conventions.contains(c)).collect();
            let first = &modules[*with.first()?];
            if with.len() < 2 || with.iter().any(|&i| modules[i].kind != first.kind) || with.len() == modules.iter().filter(|m| m.kind == first.kind).count() {
                return None;
            }
            let own = |f: &&Fact| !matches!(f.path.as_str(), "namespace" | "applicationId") && !f.path.contains('!');
            let list = |m: &Module, path: &str| m.facts.iter().filter(|f| f.path == path).cloned().collect::<Vec<_>>();
            let same = |f: &&Fact| with.iter().all(|&i| if whole_list(f) || f.dependency() { list(&modules[i], &f.path) == list(first, &f.path) } else { modules[i].facts.contains(f) });
            let shared: Vec<Fact> = first.facts.iter().filter(own).filter(same).cloned().collect();
            (shared.len() > 1).then(|| (c.clone(), with, shared))
        });
        let Some((name, with, facts)) = candidates.max_by_key(|c| (c.1.len() * c.2.len(), std::cmp::Reverse(c.0.clone()))) else { return };
        for &i in &with {
            modules[i].facts.retain(|f| !facts.contains(f));
            left.remove(&i);
        }
        let short = name.trim_start_matches("Android").trim_end_matches("Plugin").trim_end_matches("Convention");
        let mut c = short.chars();
        let head = c.next().map_or(String::new(), |f| f.to_lowercase().chain(c).collect());
        rules.push(Rule { head, on: Some(modules[*with.first().unwrap()].kind.clone()), feature: None, modules: with, facts });
    }
}

fn distinct<T: PartialEq>(all: impl Iterator<Item = T>) -> Vec<T> {
    all.fold(vec![], |mut out, x| {
        if !out.contains(&x) {
            out.push(x);
        }
        out
    })
}

// From facts to text.

enum Tree {
    Leaf(String),
    /// Elements, and what is taken out of the inherited ones.
    List(Vec<String>, Vec<String>),
    Block(Vec<(String, Tree)>),
    Map(Vec<(Value, Tree)>),
}

impl Tree {
    fn of(facts: &[Fact]) -> Result<Tree, String> {
        let mut root = Tree::Block(vec![]);
        for f in facts {
            let (path, remove) = f.path.strip_suffix(".!remove").map_or((f.path.as_str(), false), |p| (p, true));
            root.put(&segments(path)?, f, remove).map_err(|()| format!("{} is both a value and a block", f.path))?;
        }
        Ok(root)
    }

    fn put(&mut self, segs: &[Seg], f: &Fact, remove: bool) -> Result<(), ()> {
        let Some((seg, rest)) = segs.split_first() else {
            match self {
                Tree::List(add, gone) if f.element || remove => if remove { gone } else { add }.push(f.value.clone()),
                // `hilt {}` and what is in it.
                Tree::Block(_) | Tree::Map(_) if matches!(f.value.as_str(), "{}" | "[:]") => {}
                _ => return Err(()),
            }
            return Ok(());
        };
        let new = || match rest.first() {
            Some(Seg::Name(_)) => Tree::Block(vec![]),
            Some(_) => Tree::Map(vec![]),
            None if f.element || remove => Tree::List(vec![], vec![]),
            None if f.value == "{}" => Tree::Block(vec![]),
            None => Tree::Leaf(f.value.clone()),
        };
        let leaf = rest.is_empty() && !f.element && !remove && f.value != "{}";
        let child = match (self, seg) {
            (Tree::Block(all), Seg::Name(n)) => match all.iter().position(|x| x.0 == *n) {
                Some(i) => &mut all[i].1,
                None => {
                    all.push((n.clone(), new()));
                    if leaf {
                        return Ok(());
                    }
                    &mut all.last_mut().unwrap().1
                }
            },
            (Tree::Map(all), Seg::Key(k)) => match all.iter().position(|x| x.0.same(k)) {
                Some(i) => &mut all[i].1,
                None => {
                    all.push((k.clone(), new()));
                    if leaf {
                        return Ok(());
                    }
                    &mut all.last_mut().unwrap().1
                }
            },
            _ => return Err(()),
        };
        child.put(rest, f, remove)
    }

    /// `shared(path)`: another rule also has the list or the map there, so this one adds to it.
    fn block(&self, s: &'static Schema, scope: &Scoped<'static>, shared: &dyn Fn(&str) -> bool, rule: bool, path: &str) -> Result<String, String> {
        self.arranged(s, scope, shared, rule, path, &[])
    }

    /// Those in `order` take the places of each other so that they stand in this order.
    fn arranged(&self, s: &'static Schema, scope: &Scoped<'static>, shared: &dyn Fn(&str) -> bool, rule: bool, path: &str, order: &[String]) -> Result<String, String> {
        let Tree::Block(props) = self else { return Err(format!("{path} is not a block")) };
        let mut props: Vec<_> = props.iter().map(|(n, t)| rank(s, scope, n).map(|r| (r, n, t)).ok_or(format!("{} has no {n}", if path.is_empty() { "the module" } else { path }))).collect::<Result<_, _>>()?;
        props.sort_by_key(|p| p.0);
        let slots: Vec<usize> = (0..props.len()).filter(|&i| order.contains(props[i].1)).collect();
        let mut moved: Vec<_> = slots.iter().map(|&i| (props[i].1, props[i].2)).collect();
        moved.sort_by_key(|m| order.iter().position(|o| o == m.0));
        for (&i, (n, t)) in slots.iter().zip(moved) {
            props[i] = (props[i].0, n, t);
        }
        let top = path.is_empty();
        let mut out = vec![];
        let mut group = 0;
        for (r, name, t) in props {
            let here = if top { name.clone() } else { format!("{path}.{name}") };
            let ty = scope.props.iter().find(|p| *p.name == **name).map(|p| &p.ty);
            let inner = match ty {
                Some(ty) => record(s, ty, None),
                None => scope.exts.iter().find(|e| &*s.scopes[**e].block == name).map(|e| Scoped::of(s, *e)),
            };
            // The settings, the features and the rest stand apart.
            let gap = if top && !rule && r / 1000 != std::mem::replace(&mut group, r / 1000) && !out.is_empty() { "\n" } else { "" };
            out.push(format!("{gap}{name} {}", t.value(s, ty, inner, shared, rule, &here)?));
        }
        if out.is_empty() {
            return Ok("{}".into());
        }
        // What a module uses is read and changed most, so each list has its line.
        let open = top && !rule || out.len() > 1 && (top || path.ends_with("ependencies"));
        Ok(if open { format!("{{\n{}\n}}", out.join("\n")) } else { format!("{{ {} }}", out.join(", ")) })
    }

    fn value(&self, s: &'static Schema, ty: Option<&'static Ty>, scope: Option<Scoped<'static>>, shared: &dyn Fn(&str) -> bool, rule: bool, path: &str) -> Result<String, String> {
        Ok(match self {
            Tree::Leaf(v) => v.clone(),
            Tree::List(add, gone) => {
                let mut ops = vec![];
                if !gone.is_empty() {
                    ops.push(format!("remove [{}]", gone.join(", ")));
                }
                if !add.is_empty() {
                    ops.push(format!("append [{}]", add.join(", ")));
                }
                if gone.is_empty() && !shared(path) { format!("[{}]", add.join(", ")) } else { format!("{{ {} }}", ops.join(", ")) }
            }
            Tree::Block(_) => self.block(s, &scope.ok_or_else(|| format!("{path} is not a block"))?, shared, rule, path)?,
            Tree::Map(all) => {
                let ty = ty.and_then(|t| element_type(s, t));
                let entries = all.iter().map(|(k, t)| {
                    let inner = ty.and_then(|t| record(s, t, None));
                    Ok(format!("{}: {}", literal(k), t.value(s, ty, inner, shared, rule, &format!("{path}[{}]", literal(k)))?))
                });
                let entries = entries.collect::<Result<Vec<_>, String>>()?.join(", ");
                if shared(path) { format!("{{ put [{entries}] }}") } else { format!("[{entries}]") }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compare::compare, project::{Evaluated, Sources}};
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn defaults_do_not_move_a_common_suffix_before_module_dependencies() {
        let modules = ["one", "two", "three"].map(|name| json!({
            "kind": "jvmLibrary", "path": format!(":{name}"), "dir": name,
            "versions": {"kotlin": "2.3.0"},
            "declared": {"api": [{"lib":"g:first:1"}, {"lib":format!("g:{name}:1")}, {"lib":"g:last:1"}]}
        }));
        let done = convert(&json!({"modules":modules}), &Catalog::default()).unwrap();
        let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").into(), t.clone())).collect();
        let s = Sources::parse(Path::new("."), done.files[0].1.clone(), None, files).unwrap();
        let p = Evaluated::new(&s).project().unwrap();
        for m in &p.modules {
            let order: Vec<_> = m.dependencies.iter().filter_map(|d| match &d.on {
                crate::project::On::Library(l) if l.group == "g" => Some(l.name.as_str()),
                _ => None,
            }).collect();
            assert_eq!(order, ["first", m.dir.as_str(), "last"]);
        }
    }

    #[test]
    fn baseline_plugin_only_imports_the_requested_generated_build_type() {
        let mut model = json!({
            "name": "demo", "root": "/p", "variant": "debug",
            "modules": [{
                "path": ":app", "dir": "app", "kind": "androidApplication", "variant": "debug",
                "plugins": ["androidx.baselineprofile.gradle.consumer.BaselineProfileConsumerPlugin"],
                "versions": {"kotlin": "2.3.0"}, "declared": {},
                "android": {
                    "namespace": "a.app", "applicationId": "a.app", "compileSdk": 36, "minSdk": 24, "targetSdk": 36,
                    "versionCode": 1, "versionName": "1", "features": {}, "flavors": [], "packaging": {},
                    "buildTypes": [
                        {"name": "debug", "debuggable": true, "profileable": false},
                        {"name": "release", "minify": true, "profileable": false},
                        {"name": "benchmarkRelease", "minify": true, "shrink": true, "profileable": true,
                         "signing": "debug", "fallbacks": ["release"]},
                        {"name": "nonMinifiedRelease", "minify": false, "profileable": false,
                         "signing": "debug", "fallbacks": ["release"]}
                    ],
                    "sourceSets": {"benchmarkRelease": {"res": ["/p/app/src/release/res"]}}
                },
                "effective": {"buildType": "debug", "profileable": false},
                "tasks": {"java": {"source": "17", "target": "17"}}
            }]
        });
        let read = |model: &Json| {
            let done = convert(model, &Catalog::default()).unwrap();
            let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
            let s = Sources::parse(Path::new("."), done.files[0].1.clone(), None, files).unwrap();
            Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]))
        };
        let debug = read(&model);
        let types = &debug.module(":app").unwrap().android.as_ref().unwrap().build_types;
        assert_eq!(types.len(), 2);
        assert!(types.iter().all(|b| b.profileable.is_none()));
        assert!(compare(&model, &debug).iter().filter(|l| l.what == "build type" && !l.same()).all(|l| !l.reason.is_empty()));

        for (name, enabled) in [("benchmarkRelease", true), ("nonMinifiedRelease", false)] {
            model["variant"] = json!(name);
            model["modules"][0]["variant"] = json!(name);
            let mut dirs = vec!["/p/app/src/main/baselineProfiles".into(), format!("/p/app/src/{name}/baselineProfiles")];
            if enabled { dirs.push("/p/app/src/release/generated/baselineProfiles".into()); }
            model["modules"][0]["effective"] = json!({"buildType": name, "profileable": enabled, "testOnly": false, "profileDirectories": dirs});
            let p = read(&model);
            let app = p.module(":app").unwrap();
            let types = &app.android.as_ref().unwrap().build_types;
            assert_eq!(types.len(), 3);
            let b = types.iter().find(|b| b.name == name).unwrap();
            assert_eq!(b.profileable, Some(enabled));
            assert_eq!(b.signing.as_deref(), Some("debug"));
            assert_eq!(b.fallbacks, ["release"]);
            assert_eq!(b.minify.is_some(), enabled);
            assert_eq!(b.shrink_resources.is_some(), enabled);
            let sources = &app.sources.iter().find(|s| s.0 == "benchmarkRelease").unwrap().1;
            assert!(sources.contains(&("res".into(), "src/release/res".into())));
            assert_eq!(sources.contains(&("baselineProfiles".into(), "src/release/generated/baselineProfiles".into())), enabled);
            assert!(compare(&model, &p).iter().all(|l| l.what != format!("profileable {name}") || l.same()));
            assert!(compare(&model, &debug).iter().any(|l| l.what == "build type" && !l.same() && l.reason.is_empty()));
            for (key, value) in [("profileable", Json::Null), ("profileable", json!(!enabled)), ("testOnly", json!(true))] {
                let mut bad = model.clone();
                bad["modules"][0]["effective"][key] = value;
                assert!(convert(&bad, &Catalog::default()).is_err());
            }
        }
    }

    #[test]
    fn splits_abi_and_locale_config_round_trip_and_compare() {
        let model = json!({
            "root": "/p", "name": "demo", "variant": "debug", "repositories": [], "rules": {},
            "modules": [{
                "path": ":app", "dir": "app", "kind": "androidApplication", "plugins": [], "declared": {},
                "versions": {"kotlin": "2.3.0"},
                "android": {
                    "namespace": "ex.app", "applicationId": "ex.app", "compileSdk": 36, "minSdk": 24, "targetSdk": 36,
                    "versionCode": 1, "versionName": "1.0", "desugar": false, "features": {},
                    "flavors": [], "buildTypes": [{"name": "debug", "debuggable": true, "minify": false, "coverage": false}],
                    "packaging": {"excludes": [], "pickFirsts": [], "merges": [], "generateLocaleConfig": true},
                    "splits": {"abi": {"enable": true, "include": ["arm64-v8a", "x86_64"], "universalApk": true, "versionCodeOffsets": {"arm64-v8a": 2}, "versionNames": {"x86_64":"Intel"}},
                               "density": {"enable":true, "include":["mdpi","xxhdpi"], "compatibleScreens":["large"],
                                           "versionCodeOffsets":{"mdpi":4}, "versionNames":{"xxhdpi":"Large"}}}
                },
                "effective": {"splits": ["abi", "density"], "localeConfig": true},
                "tasks": {"java": {"source": "17", "target": "17"}, "kotlin": {"free": [], "jvmTarget": "17", "optIn": [], "pluginOptions": []}}
            }]
        });
        let done = convert(&model, &Catalog::default()).unwrap();
        let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
        let s = Sources::parse(Path::new("."), done.files[0].1.clone(), None, files).unwrap();
        let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
        let a = p.module(":app").unwrap().android.as_ref().unwrap();
        assert!(a.packaging.generate_locale_config);
        assert!(a.splits.abi.enable);
        assert!(a.splits.abi.universal_apk);
        assert_eq!(a.splits.abi.abis(), ["arm64-v8a", "x86_64"]);
        assert_eq!(a.splits.abi.version_code_offsets["arm64-v8a"], 2);
        assert_eq!(a.splits.abi.version_names["x86_64"], "Intel");
        assert_eq!(a.splits.density.densities(), ["mdpi", "xxhdpi"]);
        assert_eq!(a.splits.density.compatible_screens, ["large"]);
        assert_eq!(a.splits.density.version_code_offsets["mdpi"], 4);
        assert_eq!(a.splits.density.version_names["xxhdpi"], "Large");
        assert!(a.splits.density.universal_apk);
        let diffs: Vec<_> = compare(&model, &p).into_iter()
            .filter(|l| (l.what == "generateLocaleConfig" || l.what.starts_with("splits ")) && !l.same())
            .collect();
        assert!(diffs.is_empty(), "{diffs:#?}");
    }

    #[test]
    fn file_repository_uris_normalize_single_slash_and_preserve_authority_and_triple_slash() {
        assert_eq!(normalize_file_uri("file:/tmp/m2"), "file:///tmp/m2");
        assert_eq!(normalize_file_uri("file:/tmp/m2/"), "file:///tmp/m2/");
        assert_eq!(normalize_file_uri("file:/"), "file:///");
        assert_eq!(normalize_file_uri("file:///tmp/m2"), "file:///tmp/m2");
        assert_eq!(normalize_file_uri("file://host/share/m2"), "file://host/share/m2");
        assert_eq!(normalize_file_uri("file://localhost/tmp/m2"), "file://localhost/tmp/m2");
        assert_eq!(normalize_file_uri("https://repo.example/m2"), "https://repo.example/m2");
        assert_eq!(normalize_file_uri("file:relative/m2"), "file:relative/m2");

        let model = json!({
            "root": "/p", "name": "demo", "variant": "", "rules": {},
            "repositories": [
                {"url": "file:/tmp/local-maven"},
                {"url": "file:/tmp/local-ivy", "moduleDirectory": "sdk-[revision]", "only": ["a:b:1"]},
                {"url": "file:///already/normalized"},
                {"url": "file://fileserver/maven/repo"},
                {"url": "https://repo.maven.apache.org/maven2"}
            ],
            "modules": [{
                "path": ":lib", "dir": "lib", "kind": "jvmLibrary", "plugins": [], "declared": {},
                "versions": {"kotlin": "2.3.0"},
                "tasks": {"java": {"source": "17", "target": "17"}, "kotlin": {"free": [], "jvmTarget": "17", "optIn": [], "pluginOptions": []}}
            }]
        });
        let done = convert(&model, &Catalog::default()).unwrap();
        let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
        let s = Sources::parse(Path::new("."), done.files[0].1.clone(), None, files).unwrap();
        let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
        let urls: Vec<_> = p.repositories.iter().map(|r| match &r.at {
            crate::project::Address::Url(u) => u.as_str(),
            crate::project::Address::MavenCentral => ":mavenCentral",
            _ => "other",
        }).collect();
        assert_eq!(urls, [
            "file:///tmp/local-maven",
            "file:///tmp/local-ivy",
            "file:///already/normalized",
            "file://fileserver/maven/repo",
            ":mavenCentral",
        ]);
    }

    #[test]
    fn plain_kotlin_test_requires_both_resolved_jvm_test_classpaths() {
        let plain = serde_json::json!({"lib": "org.jetbrains.kotlin:kotlin-test:2.4.21"});
        let mut m = serde_json::json!({"kind": "jvmLibrary", "testCompile": [plain], "testRuntime": [plain]});
        assert!(kotlin_test_without_framework(&m));
        for field in ["testCompile", "testRuntime"] {
            for adapter in ["junit", "junit5", "testng"] {
                m[field] = serde_json::json!([plain, {"lib": format!("org.jetbrains.kotlin:kotlin-test-{adapter}:2.4.21")}]);
                assert!(!kotlin_test_without_framework(&m));
            }
            m[field] = Json::Null;
            assert!(!kotlin_test_without_framework(&m));
            m[field] = serde_json::json!([plain]);
        }
        m["kind"] = "androidLibrary".into();
        assert!(!kotlin_test_without_framework(&m));
    }

    #[test]
    fn only_verified_jvm_hot_reload_configurations_are_ignored() {
        let plugin = "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin";
        let mut m = serde_json::json!({
            "kind":"jvmLibrary", "plugins":[plugin],
            "inactiveTools":{(plugin):"b9555001f2dc3a0ba579a9b4cd2043e1e40f474afdb598f542b538c74be26f23"}
        });
        for name in ["devCompileOnly", "devImplementation", "devRuntimeOnly", "composeHotReloadMcp", "composeHotReloadRuntime"] {
            assert!(is_hot_reload_dev(&m, name));
        }
        assert!(!is_hot_reload_dev(&m, "composeHotReloadImplementation"));
        assert!(!internal("composeHotReloadImplementation"));
        m["kind"] = "androidApplication".into();
        assert!(!is_hot_reload_dev(&m, "devImplementation"));
        m["kind"] = "jvmLibrary".into();
        m["inactiveTools"][plugin] = "unverified".into();
        assert!(!is_hot_reload_dev(&m, "devCompileOnly"));
        m["plugins"] = serde_json::json!(["org.gradle.thirdparty.ApplicationPlugin"]);
        assert_eq!(unknown_plugins(&m), ["ApplicationPlugin"]);
    }

    #[test]
    fn compose_resource_directory_survives_import_and_is_part_of_model_equality() {
        let mut model = serde_json::json!({
            "name": "demo", "root": "/tmp/demo", "modules": [{
                "path": ":shared", "dir": "shared", "kind": "kmpLibrary", "plugins": [COMPOSE_PLUGIN],
                "versions": {"kotlin": "2.4.21"},
                "kmp": {"targets": {"jvm": {"java": 17}}, "composeResources": {
                    "plugin": COMPOSE_PLUGIN_HASHES[0], "packageOfResClass": "demo.resources",
                    "nameOfResClass": "Res", "publicResClass": false
                }}
            }]
        });
        let default = compose_resources(&model["modules"][0]).unwrap();
        assert_eq!(default.source_directory, None);
        model["modules"][0]["kmp"]["composeResources"]["sourceDirectory"] = Json::from("assets/common data");
        let done = convert(&model, &Catalog::default()).unwrap();
        let files = vec![("shared".into(), done.files[1].1.clone())];
        let sources = Sources::parse(Path::new("/tmp/demo"), done.files[0].1.clone(), None, files).unwrap();
        let p = Evaluated::new(&sources).project().unwrap();
        let settings = p.module(":shared").unwrap().features.compose_resources.as_ref().unwrap();
        assert_eq!(settings.source_directory.as_deref(), Some("assets/common data"));
        assert_ne!(settings, &default);
        assert_eq!(Some(settings), compose_resources(&model["modules"][0]).as_ref());
        for invalid in [Json::Null, Json::from(42), Json::from("../escape"), Json::from(r"src\other"),
                        Json::from("build/generated"), Json::from("src/\nassets")] {
            model["modules"][0]["kmp"]["composeResources"]["sourceDirectory"] = invalid;
            assert!(compose_resources(&model["modules"][0]).is_none());
            assert!(!unknown_plugins(&model["modules"][0]).is_empty());
        }
    }

    #[test]
    fn kmp_options_of_all_compilations_become_build_file_arguments() {
        let of = |free: &[&str], opt_in: &[&str], strict: bool| serde_json::json!({"free": free, "optIn": opt_in, "warningsAsErrors": strict});
        let x = serde_json::json!({"versions": {"kotlin": "2.4.21"}, "kmp": {
            "kotlinOptions": {"free": ["-Xmodule"]},
            "targets": {"android": {"kotlin": {"main": of(&["-Xmodule", "-Xandroid", "-Xmain"], &["a.B"], true), "hostTest": of(&["-Xmodule", "-Xandroid"], &["a.B"], true)}}}}});
        assert_eq!(common_kotlin_options(&x), (vec!["-Xmodule".into(), "-Xandroid".into(), "-opt-in=a.B".into()], true));
        // A build file has no words for a single target, so this is left for the comparison to report.
        let mut two = x.clone();
        two["kmp"]["targets"]["iosArm64"] = serde_json::json!({"kotlin": {"main": of(&["-Xmodule"], &[], false)}});
        assert_eq!(common_kotlin_options(&two), (vec!["-Xmodule".into()], false));
        let mut old = x;
        old["kmp"]["targets"] = serde_json::json!({"android": {}});
        assert_eq!(common_kotlin_options(&old), (vec!["-Xmodule".into()], false));
    }

    #[test]
    fn converts_agp_96_compose_112_hot_reload_and_kmp_extensions() {
        let model = serde_json::json!({
            "name": "demo", "root": "/tmp/demo", "variant": "debug",
            "modules": [
                {
                    "path": ":app", "dir": "app", "kind": "androidApplication", "agp": "9.6.0-alpha08",
                    "plugins": ["com.android.build.gradle.AppPlugin", "androidx.baselineprofile.gradle.consumer.BaselineProfileConsumerPlugin"],
                    "versions": {"kotlin": "2.4.21"},
                    "android": {"dexLayoutOptimization": true, "namespace": "a.app", "applicationId": "a.app", "lint": {"ignoreTestSources": true, "lintConfig": "lint-rules.xml", "checkAllWarnings": true, "enable": ["StopShip"], "error": ["NewApi"], "fatal": ["MissingTranslation"], "warning": ["HardcodedText"], "informational": ["UnusedResources"], "checkOnly": ["NewApi"]}, "compileSdk": 37, "minSdk": 33, "targetSdk": 37, "features": {}, "buildTypes": [{"name": "debug", "debuggable": true}], "flavors": [], "packaging": {}, "tests": {}},
                    "declared": {"implementation": [{"module": ":shared"}]},
                    "tasks": {"java": {"source": "11", "target": "11"}, "kotlin": {"free": [], "jvmTarget": "11", "optIn": [], "pluginOptions": []}}
                },
                {
                    "path": ":shared", "dir": "shared", "kind": "kmpLibrary", "agp": "9.6.0-alpha08",
                    "plugins": [
                        "org.jetbrains.kotlin.gradle.plugin.KotlinMultiplatformPluginWrapper",
                        "com.android.build.gradle.api.KotlinMultiplatformAndroidPlugin",
                        "org.jetbrains.compose.ComposePlugin_Decorated",
                        "androidx.room3.gradle.RoomGradlePlugin"
                    ],
                    "versions": {"kotlin": "2.4.21", "ksp": "2.3.14"},
                    "compose": true,
                    "kmp": {
                        "targets": {
                            "android": {"namespace": "a.shared", "compileSdk": 37, "minSdk": 33, "java": 11, "moduleName": "demo:shared", "hostTest": true, "deviceTest": true, "deviceRunner": "sample.CustomRunner"},
                            "jvm": {"targetName": "desktop", "java": 11, "moduleName": "shared"}
                        },
                        "room": {"schemaDirectory": "schemas", "version": 3},
                        "composeResourcesDisabled": {"plugin": "f5aad07e997ee6268bd23aceeb22ac8e7b945c135045c442a65a701aeeebd437"},
                        "sourceSets": {
                            "commonMain": {"dirs": ["/tmp/demo/shared/src/commonMain/kotlin"], "dependsOn": []},
                            "commonTest": {"dirs": ["/tmp/demo/shared/src/commonTest/kotlin"], "dependsOn": []},
                            "androidMain": {"dirs": ["/tmp/demo/shared/src/androidMain/kotlin"], "dependsOn": ["commonMain"], "runtimeClasspath": [{"lib":"a:tooling:1"}], "ksp": [{"lib": "androidx.room3:room3-compiler:3.0.3"}]},
                            "androidHostTest": {"dirs": ["/tmp/demo/shared/src/androidHostTest/kotlin"], "dependsOn": ["commonTest"]},
                            "androidDeviceTest": {"dirs": ["/tmp/demo/shared/src/androidDeviceTest/kotlin"], "resourceDirs": ["/tmp/demo/database/schemas"], "dependsOn": ["commonTest"]},
                            "desktopMain": {"dirs": ["/tmp/demo/shared/src/desktopMain/kotlin", "/tmp/demo/shared/src/skiaMain/kotlin"], "dependsOn": ["commonMain"], "ksp": [{"lib": "androidx.room3:room3-compiler:3.0.3"}]},
                            "desktopTest": {"dirs": ["/tmp/demo/shared/src/desktopTest/kotlin"], "dependsOn": ["commonTest"]}
                        }
                    }
                },
                {
                    "path": ":desktopApp", "dir": "desktopApp", "kind": "jvmLibrary",
                    "plugins": [
                        "org.jetbrains.kotlin.gradle.plugin.KotlinPluginWrapper",
                        "org.jetbrains.compose.ComposePlugin_Decorated",
                        "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin",
                        "org.gradle.api.plugins.ApplicationPlugin",
                        "org.gradle.api.distribution.plugins.DistributionPlugin"
                    ],
                    "versions": {"kotlin": "2.4.21"},
                    "inactiveTools": {
                        "org.jetbrains.compose.reload.gradle.ComposeHotReloadPlugin": "b9555001f2dc3a0ba579a9b4cd2043e1e40f474afdb598f542b538c74be26f23"
                    },
                    "desktopApplication": {
                        "plugin": "f5aad07e997ee6268bd23aceeb22ac8e7b945c135045c442a65a701aeeebd437",
                        "mainClass": "a.desktop.MainKt",
                        "jvmArgs": ["-Xmx2g"]
                    },
                    "declared": {
                        "implementation": [{"module": ":shared"}],
                        "devCompileOnly": [{"files": ["/tmp/demo/desktopApp/build/classes"]}],
                        "devImplementation": [{"lib": "org.jetbrains.compose.hot-reload:hot-reload-runtime-api:1.2.0"}],
                        "composeHotReloadRuntime": [{"lib": "org.jetbrains.compose.hot-reload:hot-reload-runtime-jvm:1.2.0"}]
                    },
                    "tasks": {"java": {"source": "21", "target": "21"}, "kotlin": {"free": [], "jvmTarget": "21", "optIn": [], "pluginOptions": []}}
                }
            ]
        });
        assert!(unknown_plugins(&model["modules"][1]).is_empty(), "{:?}", unknown_plugins(&model["modules"][1]));
        assert_eq!(unknown_plugins(&model["modules"][2]), ["ComposeHotReloadPlugin"]);
        let done = convert(&model, &Catalog::default()).unwrap();
        assert!(done.files[0].1.contains("androidPlugin \"9.6.0-alpha08\""), "{}", done.files[0].1);
        assert!(done.files[0].1.contains("ksp \"2.3.14\""), "{}", done.files[0].1);
        let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
        let s = Sources::parse(Path::new("/tmp/demo"), done.files[0].1.clone(), None, files).unwrap();
        let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(p.android_plugin, crate::project::AndroidPlugin::V9_6_0Alpha08);
        assert!(p.module(":app").unwrap().features.baseline_profile.as_ref().unwrap().dex_layout_optimization);
        assert!(p.module(":app").unwrap().lint.ignore_test_sources);
        assert_eq!(p.module(":app").unwrap().lint.lint_config.as_deref(), Some("lint-rules.xml"));
        assert!(p.module(":app").unwrap().lint.check_all_warnings);
        assert_eq!(p.module(":app").unwrap().lint.enable, ["StopShip"]);
        assert_eq!(p.module(":app").unwrap().lint.error, ["NewApi"]);
        assert_eq!(p.module(":app").unwrap().lint.fatal, ["MissingTranslation"]);
        assert_eq!(p.module(":app").unwrap().lint.warning, ["HardcodedText"]);
        assert_eq!(p.module(":app").unwrap().lint.informational, ["UnusedResources"]);
        assert_eq!(p.module(":app").unwrap().lint.check_only, ["NewApi"]);
        assert_eq!(p.module(":shared").unwrap().testing.runner.as_deref(), Some("sample.CustomRunner"));
        assert!(p.module(":shared@jvm").unwrap().testing.runner.is_none());
        assert!(!p.module(":shared").unwrap().lint.ignore_test_sources);
        assert_eq!(p.ksp_version.as_deref(), Some("2.3.14"));
        assert!(p.module(":shared").unwrap().dependencies.iter().any(|d| d.bucket == crate::project::Bucket::RuntimeClasspath));
        // Each target keeps the name that Gradle compiles it with; the default is not written down.
        assert_eq!(p.module(":shared").unwrap().kotlin.module_name.as_deref(), Some("demo:shared"));
        assert_eq!(p.module(":shared@jvm").unwrap().kotlin.module_name, None);
        let desktop = p.module(":desktopApp").unwrap();
        assert_eq!(desktop.features.desktop_application.as_ref().unwrap().main_class, "a.desktop.MainKt");
        assert!(desktop.dependencies.iter().any(|d| d.on == crate::project::On::Module(":shared@jvm".into())));
    }
}
