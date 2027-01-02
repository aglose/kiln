//! Run SDK lint on the selected variant without asking Gradle for a lint model.
use crate::{build::Plan, engine::{android, Engine, Res}, files::{self, err}, lint_keep::{Inputs, Job, Look}, sched::{self, Limits}, server::Out, How};
use tandoor_android::zip::{self, Archive};
use tandoor_xdl::project::{Bucket, Module, ModuleKind, On, Scope};
use std::{collections::{BTreeMap, BTreeSet}, fmt::Write, fs, ffi::OsString, path::{Path, PathBuf}, process::{Command, Stdio}, sync::Arc};

/// Runs several command lines of SDK lint in one process.
const JOBS: &str = include_str!("LintJobs.java");
/// Uses lint's own classes, so it goes along only with versions that Tandoor knows.
const MEMO: &str = include_str!("LintMemo.java");
/// What SDK lint gives a process of its own, in megabytes (`DEFAULT_JVM_OPTS` in its script).
const LINT_HEAP: usize = 1024;

/// There while the SDK's own script works on a report.
const ALONE: &str = "alone";

const REGISTRY: &str = "META-INF/services/com.android.tools.lint.client.api.IssueRegistry";

// A runtime-only AAR can publish consumer checks (e.g. AppCompat).
// Keep compile-only checks and avoid loading two versions of the same
// artifact. Local paths and project names are not Maven coordinates.
fn lint_artifacts<'a>(compile: &'a [String], runtime: impl Iterator<Item = &'a String>) -> Vec<&'a String> {
    fn key(n: &str) -> (&str, &str) {
        let (coord, classifier) = n.split_once('#').unwrap_or((n, ""));
        let id = coord.rsplit_once(':').map(|(id, _)| id)
            .filter(|id| !id.starts_with([':', '.']) && id.matches(':').count() == 1)
            .unwrap_or(coord);
        (id, classifier)
    }
    let mut seen: BTreeSet<_> = compile.iter().map(|n| key(n)).collect();
    compile.iter().chain(runtime.filter(|&n| !n.starts_with(':') && seen.insert(key(n)))).collect()
}

fn same_registry(left: &Path, right: &Path) -> Res<bool> {
    let read = |p: &Path| android(Archive::open(p).and_then(|jar| jar.read_name(REGISTRY)));
    let Some(service) = read(left)? else { return Ok(false); };
    Ok(!service.is_empty() && read(right)?.as_ref() == Some(&service))
}

/// The app's JAR for the same artifact. A multiplatform library publishes its
/// AAR as `name` in some versions and as `name-android` in others. Nothing
/// looser is safe: two unrelated libraries may name their registries alike,
/// and swapping those would silently drop one library's checks.
fn resolved_twin<'a>(resolved: &'a BTreeMap<String, PathBuf>, id: &str) -> Option<&'a PathBuf> {
    resolved.get(id).or_else(|| match id.strip_suffix("-android") {
        Some(base) => resolved.get(base),
        None => resolved.get(&format!("{id}-android")),
    })
}

pub fn run(root: &Path, module: Option<&str>, how: &How, vital: bool, out: &Out) -> Res {
    let _guard = crate::alone(root, out)?;
    let mut p = crate::load(root)?;
    crate::with_referenced_fixtures(&mut p);
    let (name, variant) = crate::choose(&p, module, how)?;
    let mut how = how.clone();
    if !vital && !p.module(&name).unwrap().lint.ignore_test_sources {
        let app = p.module(&name).unwrap();
        if app.kind == ModuleKind::AndroidApplication && app.dependencies_in(Scope::Device, &variant).next().is_some() {
            how.instrument.insert((name.clone(), variant.name.clone()));
        }
        if p.modules.iter().filter(|m| m.path == name || app.lint.check_dependencies ||
            app.android.as_ref().is_some_and(|a| a.dynamic_features.contains(&m.path)))
            .any(|m| m.dependencies.iter().any(|d| d.scope == Scope::Unit)) {
            crate::with_tests(&mut p);
        }
    }
    let lock = crate::locked(root, &mut p, &name, &variant.name, &how, out)?;
    let notes = crate::moving::warnings(&p, &lock, &variant.name)?;
    let e = Engine::open(p, lock, variant, &name, Arc::new(files::Store::open()))?;
    e.notes.lock().unwrap().extend(notes);
    let app = e.module(&name)?;
    let mode = if vital { Mode::Vital } else { Mode::Full };
    let (reports, reused) = prepare(&e, app, mode, how.offline)?.run(&e)?;
    e.finish_actions();
    let ok = reports.iter().all(|r| r["ok"] == true);
    let notes = e.notes.lock().unwrap();
    if how.json {
        out('o', &serde_json::json!({"ok":ok, "vital":vital, "reports":reports, "reused":reused, "warnings":*notes}).to_string());
    } else {
        for note in notes.iter() { out('o', &format!("warning: {note}")); }
        for r in reports { out('o', &format!("{}\n{}", r["module"].as_str().unwrap(), r["text"].as_str().unwrap())); }
    }
    if ok { Ok(()) } else { Err(String::new()) }
}

struct Prepared { tool: PathBuf, sdk: PathBuf, commands: Vec<Invocation> }

impl Prepared {
    fn run(&self, e: &Engine) -> Res<(Vec<serde_json::Value>, usize)> {
        e.run_lint(&self.tool, &self.sdk, &self.commands)
    }
}

/// Holds fatal release-build lint setup and its result so compilation runs
/// inside the main APK/bundle plan instead of a serial pre-pass.
pub struct Vital {
    app: String,
    tool: PathBuf,
    sdk: PathBuf,
    targets: Vec<String>,
    features: Vec<String>,
    extra_roots: Vec<String>,
    offline: bool,
    beside_shrink: bool,
    result: std::sync::OnceLock<Res>,
}

impl Vital {
    pub fn extra_roots(&self) -> &[String] { &self.extra_roots }
    pub fn beside_shrink(&self) -> bool { self.beside_shrink }

    pub fn check(&self, e: &Engine) -> Res {
        self.result.get_or_init(|| {
            let app = e.module(&self.app)?;
            let targets: Vec<&Module> = self.targets.iter().map(|p| e.module(p)).collect::<Res<_>>()?;
            let features: Vec<&Module> = self.features.iter().map(|p| e.module(p)).collect::<Res<_>>()?;
            let job = build_prepared(e, app, &self.tool, &self.sdk, &targets, &features, BTreeMap::new(), true, self.offline)?;
            let mut errors = vec![];
            for r in job.run(e)?.0 {
                let text = r["text"].as_str().unwrap().trim();
                if r["ok"] != true { errors.push(format!("{}: {text}", r["module"].as_str().unwrap())); }
                else if !text.is_empty() && !text.starts_with("No errors or warnings") { e.notes.lock().unwrap().insert(text.into()); }
            }
            if errors.is_empty() { Ok(()) } else { Err(format!("fatal lint checks failed:\n{}", errors.join("\n"))) }
        }).clone()
    }

    /// Propagate a fatal lint error if lint already ran, without triggering
    /// lint after an earlier compilation failure stopped the build.
    pub fn failed(&self) -> Res {
        self.result.get().cloned().unwrap_or(Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn for_test(app: &str, beside_shrink: bool) -> Self {
        Self {
            app: app.into(),
            tool: PathBuf::new(),
            sdk: PathBuf::new(),
            targets: vec![app.into()],
            features: vec![],
            extra_roots: vec![],
            offline: true,
            beside_shrink,
            result: std::sync::OnceLock::new(),
        }
    }
}

// One lint command has a separate 2 GiB JVM. Keep the serial path on
// smaller machines and when lint can start several analyses together.
fn beside_shrink(threads: usize, memory_mb: u32, commands: usize) -> bool {
    threads >= 4 && memory_mb >= 15 * 1024 && commands == 1
}

/// Predict how many invocations `plan_lint` will produce without compiling
/// custom rule modules yet. Conservative when checks might differ.
fn predicted_commands(e: &Engine, app: &Module, targets: &[&Module]) -> usize {
    if targets.len() <= 1 || app.kind != ModuleKind::AndroidApplication { return targets.len().max(1); }
    let mut checks = BTreeMap::new();
    for &m in targets {
        let Ok(set) = e.predicted_lint_checks(m) else { return targets.len(); };
        checks.insert(m.path.clone(), set);
    }
    let plan = plan_lint(&e.p.root, app, targets, &checks);
    usize::from(!plan.shared.is_empty()) + plan.separate.len()
}

pub fn before_release(e: &Engine, app: &Module, offline: bool) -> Res<Option<Vital>> {
    if !app.lint.check_release_builds || e.debuggable(app) { return Ok(None); }
    let setup = setup_lint(e, app, true, offline)?;
    let minified = e.minified(app).unwrap_or(false);
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let commands = predicted_commands(e, app, &setup.targets);
    let beside = minified && beside_shrink(e.threads.min(cpus), crate::engine::machine_memory(), commands);
    Ok(Some(Vital {
        app: app.path.clone(),
        tool: setup.tool,
        sdk: setup.sdk,
        targets: setup.targets.iter().map(|m| m.path.clone()).collect(),
        features: setup.features.iter().map(|m| m.path.clone()).collect(),
        extra_roots: setup.rule_modules.iter().map(|m| m.path.clone()).collect(),
        offline,
        beside_shrink: beside,
        result: Default::default(),
    }))
}

enum Report { Module, Combined, Test }

/// One SDK lint command line and the files it has to write.
struct Invocation { module: String, dir: PathBuf, out: PathBuf, model: PathBuf, args: Vec<OsString>, reports: Vec<PathBuf>, /// Bytes of source and resources. Only the order depends on it.
    size: u64 }

#[derive(Debug, PartialEq, Eq)]
struct LintPlan {
    /// Modules analyzed together with the app in one combined invocation (app first).
    /// When len <= 1, the app runs as a standalone module report.
    shared: Vec<String>,
    /// Modules analyzed separately, with the reasons they could not share the app's report.
    separate: Vec<(String, Vec<&'static str>)>,
}

/// Why a module cannot share the app's combined SDK lint invocation.
/// SDK lint applies one `--baseline`, one CLI severity/disable policy, one global
/// custom-rule registry, and lets the main module's `lint.xml` override libraries.
fn incompatibility(
    app: &Module,
    m: &Module,
    app_lint_xml: bool,
    m_lint_xml: bool,
    app_checks: &BTreeSet<PathBuf>,
    m_checks: &BTreeSet<PathBuf>,
) -> Vec<&'static str> {
    let mut reasons = vec![];
    let (a, l) = (&app.lint, &m.lint);
    if a.baseline.is_some() || l.baseline.is_some() {
        reasons.push("separate baseline");
    }
    if app_lint_xml || m_lint_xml || a.lint_config.is_some() || l.lint_config.is_some() {
        reasons.push("module lint.xml");
    }
    if m_checks != app_checks {
        reasons.push("different custom lint checks");
    }
    let same_set = |x: &[String], y: &[String]| {
        x.iter().map(String::as_str).collect::<BTreeSet<_>>() == y.iter().map(String::as_str).collect::<BTreeSet<_>>()
    };
    if !same_set(&l.disable, &a.disable) {
        reasons.push("different disabled checks");
    }
    if !same_set(&l.enable, &a.enable) || !same_set(&l.check_only, &a.check_only)
        || !same_set(&l.fatal, &a.fatal) || !same_set(&l.error, &a.error)
        || !same_set(&l.warning, &a.warning) || !same_set(&l.informational, &a.informational)
        || l.check_all_warnings != a.check_all_warnings || l.ignore_warnings != a.ignore_warnings {
        reasons.push("different lint policy");
    }
    if l.warnings_as_errors != a.warnings_as_errors {
        reasons.push("different warningsAsErrors");
    }
    if l.allow_errors != a.allow_errors {
        reasons.push("different allowErrors");
    }
    if (l.xml_report && !a.xml_report) || (l.sarif_report && !a.sarif_report) {
        reasons.push("module-only report format");
    }
    reasons
}

fn plan_lint(
    root: &Path,
    app: &Module,
    targets: &[&Module],
    checks: &BTreeMap<String, BTreeSet<PathBuf>>,
) -> LintPlan {
    if targets.len() <= 1 || app.kind != ModuleKind::AndroidApplication {
        return LintPlan {
            shared: vec![app.path.clone()],
            separate: targets.iter().filter(|m| m.path != app.path).map(|m| (m.path.clone(), vec![])).collect(),
        };
    }
    let has_xml = |m: &Module| root.join(&m.dir).join("lint.xml").is_file();
    let app_xml = has_xml(app);
    let empty = BTreeSet::new();
    let app_checks = checks.get(&app.path).unwrap_or(&empty);
    let mut shared = vec![app.path.clone()];
    let mut separate = vec![];
    for &m in targets {
        if m.path == app.path { continue; }
        let reasons = incompatibility(app, m, app_xml, has_xml(m), app_checks, checks.get(&m.path).unwrap_or(&empty));
        if reasons.is_empty() { shared.push(m.path.clone()); } else { separate.push((m.path.clone(), reasons)); }
    }
    LintPlan { shared, separate }
}

fn lint_tool(sdk: &Path, version: Option<&str>) -> Res<PathBuf> {
    let version = version.unwrap_or("latest");
    if version != "latest" && !version.split('.').all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit())) {
        return Err("TANDOOR_CMDLINE_TOOLS must be an SDK package version such as 24.0 or latest".into());
    }
    let tool = sdk.join("cmdline-tools").join(version).join("bin/lint");
    if !tool.is_file() {
        return Err(format!("{} is missing. Install it with sdkmanager \"cmdline-tools;{version}\"", tool.display()));
    }
    Ok(tool)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode { Full, Vital }

struct LintSetup<'a> {
    tool: PathBuf,
    sdk: PathBuf,
    targets: Vec<&'a Module>,
    features: Vec<&'a Module>,
    rule_modules: Vec<&'a Module>,
    roots: Vec<&'a Module>,
    tests: BTreeMap<&'a str, Vec<(Module, Vec<PathBuf>)>>,
}

/// Resolve tool, targets, custom rule modules, and fetch all lint artifacts
/// before compilation starts.
fn setup_lint<'a>(e: &'a Engine, app: &'a Module, vital: bool, offline: bool) -> Res<LintSetup<'a>> {
    let sdk = e.sdk_root_without_ndk()?;
    let version = std::env::var_os("TANDOOR_CMDLINE_TOOLS");
    let tool = lint_tool(&sdk, version.as_ref().map(|v| v.to_str().unwrap_or_default()))?;
    // Features are part of the application even without checkDependencies.
    // Their private libraries, like the base's, are compiled in either case.
    let (mut used, _) = e.parts(app)?;
    let features = e.features(app)?;
    let mut targets = vec![app];
    targets.extend(&features);
    for feature in &features { used.extend(e.parts(feature)?.0); }
    if app.lint.check_dependencies {
        let mut seen = BTreeSet::new();
        targets.extend(used.iter().copied().filter(|m| seen.insert(&m.path)));
    }
    let mut rules = BTreeSet::new();
    for m in &targets {
        for c in &m.lint.checks {
            if let On::Module(n) = c { rules.insert(n.as_str()); }
            if let On::Platform(_) = c { return Err(format!("{}: a platform cannot provide lint checks", m.path)); }
        }
    }
    for m in &used { if let Some(n) = &m.lint.publish { rules.insert(n); } }
    let mut rule_modules = vec![];
    let mut roots = vec![app];
    for n in rules {
        let m = e.module(n)?;
        if m.kind != ModuleKind::JvmLibrary { return Err(format!("{n}: lint checks need a JVM library")); }
        rule_modules.push(m);
        roots.push(m);
    }
    // SDK lint resolves classes across modules in a single descriptor.
    // Analyze test dependencies separately so they cannot change the
    // meaning of production sources, or of the other test set.
    let mut tests = BTreeMap::new();
    if !vital && !app.lint.ignore_test_sources {
        for &m in &targets {
            if m.lint.ignore_test_sources { continue; }
            let v = e.variant(m);
            if m.dependencies_in(Scope::Unit, &v).next().is_some() {
                if let Some(t) = e.p.module(&format!("{}@test", m.path)) {
                    let files = e.written(t);
                    if !files.is_empty() { tests.entry(m.path.as_str()).or_insert_with(Vec::new).push((t.clone(), files)); }
                }
            }
            if m.path == app.path && m.kind == ModuleKind::AndroidApplication &&
                m.dependencies_in(Scope::Device, &v).next().is_some() {
                let mut t = m.clone();
                t.path.push_str("@androidTest");
                t.android.as_mut().unwrap().tested_app = Some(m.path.clone());
                let files = e.written(&t);
                if !files.is_empty() { tests.entry(m.path.as_str()).or_insert_with(Vec::new).push((t, files)); }
            }
        }
    }
    let mut test_libraries = BTreeSet::new();
    let mut projects = BTreeSet::new();
    for (t, _) in tests.values().flatten() {
        for n in e.libs("compile", t) {
            if n.starts_with(':') { projects.insert(n); }
            else if !n.starts_with("./") { test_libraries.insert(n.as_str()); }
        }
    }
    for n in projects { roots.push(e.module(n)?); }
    crate::solve::fetch(&e.p, &e.lock, test_libraries.into_iter(), &e.store, offline)?;
    e.fetch(&roots, offline)?;
    let lint_inputs = targets.iter().flat_map(|m| {
        let artifacts = e.lint_inputs(m);
        e.libs("lint", m).iter().chain(artifacts.into_iter().filter(|n| !n.starts_with([':', '.']))).map(String::as_str)
    });
    crate::solve::fetch(&e.p, &e.lock, lint_inputs, &e.store, offline)?;
    roots.extend(&features);
    roots.extend(used);
    Ok(LintSetup { tool, sdk, targets, features, rule_modules, roots, tests })
}

/// Build all classes and manifests that lint needs before scheduling its checks.
fn prepare(e: &Engine, app: &Module, mode: Mode, offline: bool) -> Res<Prepared> {
    let vital = mode != Mode::Full;
    let setup = setup_lint(e, app, vital, offline)?;
    e.prepare_lint(app, &setup.roots, mode)?;
    build_prepared(e, app, &setup.tool, &setup.sdk, &setup.targets, &setup.features, setup.tests, vital, offline)
}

fn build_prepared<'a>(
    e: &'a Engine,
    app: &'a Module,
    tool: &Path,
    sdk: &Path,
    targets: &[&'a Module],
    features: &[&'a Module],
    mut tests: BTreeMap<&'a str, Vec<(Module, Vec<PathBuf>)>>,
    vital: bool,
    offline: bool,
) -> Res<Prepared> {
    let mut checks = BTreeMap::new();
    for &m in targets { checks.insert(m.path.clone(), e.lint_checks(m)?); }
    // Lint loads each registry once in an aggregate app analysis. An
    // isolated library may otherwise load an older, incompatible copy from
    // its own compile graph. Use the app's resolved AAR for that registry.
    if app.kind == ModuleKind::AndroidApplication && app.lint.check_dependencies {
        let rules = |m: &Module, checks: &BTreeSet<PathBuf>| {
            let mut by_artifact = BTreeMap::new();
            for n in e.lint_inputs(m) {
                let Some((id, _)) = n.rsplit_once(':') else { continue; };
                if id.starts_with(':') || id.starts_with("./") || id.matches(':').count() != 1 { continue; }
                let file = e.dir.join("lint-checks").join(format!("{}.jar", e.sum(n)));
                if let Ok(jar) = file.canonicalize() {
                    if checks.contains(&jar) { by_artifact.insert(id.to_owned(), jar); }
                }
            }
            by_artifact
        };
        let resolved = rules(app, &checks[&app.path]);
        for &m in targets {
            if m.path == app.path { continue; }
            let local = checks.get_mut(&m.path).unwrap();
            for (id, jar) in rules(m, local) {
                let Some(preferred) = resolved_twin(&resolved, &id) else { continue; };
                if preferred != &jar && same_registry(&jar, preferred)? {
                    local.remove(&jar);
                    local.insert(preferred.clone());
                }
            }
        }
    }
    // Lint needs the whole app to see base resources used only by a feature.
    // Partition targets so compatible features and libraries share the
    // app's combined invocation while modules with incompatible baselines,
    // lint.xml, custom rules or CLI policies run in isolated reports.
    let plan = plan_lint(&e.p.root, app, targets, &checks);
    let combined = plan.shared.len() > 1;
    let shared_set: BTreeSet<&str> = plan.shared.iter().map(String::as_str).collect();
    let linked: BTreeSet<&str> = if combined { shared_set.clone() } else { BTreeSet::new() };
    if !plan.separate.is_empty() && app.kind == ModuleKind::AndroidApplication {
        if !app.lint.disable.iter().any(|id| id == "UnusedResources") {
            for feature in features.iter().filter(|f| !shared_set.contains(f.path.as_str())) {
                e.notes.lock().unwrap().insert(format!("{}: UnusedResources may flag resources used only by {} because lint ran separately", app.path, feature.path));
            }
        }
        // Gradle reports these with the app. An isolated library cannot see its users.
        if app.lint.check_dependencies && !vital && !app.lint.disable.iter().any(|id| id == "UnusedResources")
            && targets.iter().any(|m| m.kind == ModuleKind::AndroidLibrary && !m.is_feature() && !shared_set.contains(m.path.as_str())) {
            e.notes.lock().unwrap().insert(format!("{}: UnusedResources is not checked in libraries that lint ran separately", app.path));
        }
        let mut by_reason: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for (path, reasons) in &plan.separate {
            if !reasons.is_empty() { by_reason.entry(reasons.join(", ")).or_default().push(path.as_str()); }
        }
        for (why, mods) in by_reason {
            let note = if mods.len() <= 4 {
                format!("{}: lint ran separately from {} ({why})", mods.join(", "), app.path)
            } else {
                format!("{}: lint ran separately for {} dependent modules ({why})", app.path, mods.len())
            };
            e.notes.lock().unwrap().insert(note);
        }
    }
    let baselines = dependency_baselines(&e.p.root, app, targets)?;
    let mut production = String::new();
    let mut invocations = vec![];
    for &m in targets {
        let mut sources = if app.lint.ignore_test_sources || m.lint.ignore_test_sources { BTreeSet::new() } else { e.test_sources(m) };
        let separate = tests.remove(m.path.as_str()).unwrap_or_default();
        for (_, files) in &separate {
            for f in files { sources.remove(f); }
        }
        let in_combined = combined && shared_set.contains(m.path.as_str());
        let mod_checks = &checks[&m.path];
        let empty = BTreeSet::new();
        let xml = e.lint_module(m, m, sources, mod_checks, if in_combined { &linked } else { &empty })?;
        if in_combined {
            production.push_str(&xml);
            if m.path != app.path {
                // A previous isolated run may have left separate reports.
                let out = e.at(&m.path).join(if vital { "lint-vital" } else { "lint" });
                for file in ["project.xml", "results.xml", "results.sarif"] { files::remove(&out.join(file))?; }
            }
        } else {
            invocations.push(e.lint_invocation(m, &xml, Report::Module, baselines.get(&m.path), sdk, vital, offline)?);
        }
        for (t, files) in separate {
            let xml = e.lint_module(&t, m, files.into_iter().collect(), mod_checks, &BTreeSet::new())?;
            invocations.push(e.lint_invocation(&t, &xml, Report::Test, None, sdk, false, offline)?);
        }
    }
    if combined { invocations.insert(0, e.lint_invocation(app, &production, Report::Combined, None, sdk, vital, offline)?); }
    Ok(Prepared { tool: tool.to_path_buf(), sdk: sdk.to_path_buf(), commands: invocations })
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;").replace('\n', "&#10;").replace('\r', "&#13;").replace('\t', "&#9;")
}

// SDK lint's project descriptor has no namespace field. It resolves relative
// source component names against the merged package (the installed application
// ID). Give lint a private view of that attribute without changing the manifest
// packaged in the APK, the original source paths or expanded placeholders.
fn lint_manifest(manifest: &Path, namespace: &str) -> Res<PathBuf> {
    let mut text = fs::read_to_string(manifest).map_err(err(manifest))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let Some(package) = doc.root_element().attribute_node("package") else { return Ok(manifest.to_owned()); };
    if package.value() == namespace { return Ok(manifest.to_owned()); }
    text.replace_range(package.range_value(), &escape(namespace));
    let file = manifest.with_file_name("lint-manifest").join("AndroidManifest.xml");
    files::put(&file, text.as_bytes())?;
    Ok(file)
}

// Isolated library reports still need an application root for target-SDK
// severity and application-only detectors. Keep the app's own components,
// resources and backup policy out of the library's report.
fn consumer_manifest(text: &str) -> Res<String> {
    const ANDROID: &str = "http://schemas.android.com/apk/res/android";
    let doc = roxmltree::Document::parse(text).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    let package = escape(root.attribute("package").ok_or("missing app package")?);
    let mut out = format!(r#"<manifest xmlns:android="{ANDROID}" package="{package}">"#);
    for node in root.children().filter(|n| n.is_element()) {
        if node.has_tag_name("uses-sdk") {
            out.push_str("<uses-sdk");
            for key in ["minSdkVersion", "targetSdkVersion", "maxSdkVersion"] {
                if let Some(value) = node.attribute((ANDROID, key)) {
                    write!(out, r#" android:{key}="{}""#, escape(value)).unwrap();
                }
            }
            out.push_str("/>");
        } else if node.has_tag_name("uses-permission") && node.attributes().len() == 1 {
            if let Some(name) = node.attribute((ANDROID, "name")).filter(|v| !v.is_empty() && !v.contains('$')) {
                write!(out, r#"<uses-permission android:name="{}"/>"#, escape(name)).unwrap();
            }
        }
    }
    out.push_str("</manifest>");
    Ok(out)
}

// An isolated library otherwise sees only its own manifest. Include the
// consuming app's unconditional permissions and targetSdkVersion (when absent on
// the library) so nested isolated modules match consumer-rooted lint checks.
// Never treat SDK-limited, flag-bearing or placeholder values as unconditional.
fn lint_library_manifest(manifest: &Path, app: &Path) -> Res<PathBuf> {
    const ANDROID: &str = "http://schemas.android.com/apk/res/android";
    let text = fs::read_to_string(app).map_err(err(app))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("{}: {e}", app.display()))?;
    let mut names = BTreeSet::new();
    let mut app_target_sdk = None;
    for node in doc.root_element().children().filter(|n| n.is_element()) {
        if node.has_tag_name("uses-permission") && node.attributes().len() == 1 {
            if let Some(name) = node.attribute((ANDROID, "name")) {
                if !name.is_empty() && !name.contains('$') { names.insert(name); }
            }
        } else if node.has_tag_name("uses-sdk") && app_target_sdk.is_none() {
            if let Some(sdk) = node.attribute((ANDROID, "targetSdkVersion")) {
                if !sdk.is_empty() && !sdk.contains('$') { app_target_sdk = Some(sdk); }
            }
        }
    }
    if names.is_empty() && app_target_sdk.is_none() { return Ok(manifest.to_owned()); }
    let mut merged = fs::read_to_string(manifest).map_err(err(manifest))?;
    let library = roxmltree::Document::parse(&merged).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let root = library.root_element();
    let mut uses_sdk = None;
    let mut has_target_sdk = false;
    for node in root.children().filter(|n| n.is_element()) {
        if node.has_tag_name("uses-permission") {
            if let Some(name) = node.attribute((ANDROID, "name")) { names.remove(name); }
        } else if node.has_tag_name("uses-sdk") {
            if node.attribute((ANDROID, "targetSdkVersion")).is_some() { has_target_sdk = true; }
            if uses_sdk.is_some() { return Err("multiple uses-sdk elements in library manifest".into()); }
            uses_sdk = Some(node);
        }
    }
    let inject_target = app_target_sdk.filter(|_| !has_target_sdk);
    if names.is_empty() && inject_target.is_none() { return Ok(manifest.to_owned()); }
    let mut extra = String::new();
    for name in names {
        writeln!(extra, r#"<uses-permission xmlns:android="{ANDROID}" android:name="{}"/>"#, escape(name)).unwrap();
    }
    let mut target_in_existing = None;
    if let Some(target) = inject_target {
        if let Some(node) = uses_sdk {
            // Insert at the tag name, even when an attribute value contains '>'.
            let start = node.range().start;
            if !merged[start..].starts_with("<uses-sdk") { return Err("unexpected uses-sdk tag".into()); }
            let (prefix, ns) = match node.lookup_prefix(ANDROID) {
                Some(prefix) => (prefix, String::new()),
                None if node.lookup_namespace_uri(Some("android")).is_none() =>
                    ("android", format!(r#" xmlns:android="{ANDROID}""#)),
                None => return Err("unexpected android namespace in library manifest".into()),
            };
            target_in_existing = Some((start + "<uses-sdk".len(), format!(r#"{ns} {prefix}:targetSdkVersion="{}""#, escape(target))));
        } else {
            writeln!(extra, r#"<uses-sdk xmlns:android="{ANDROID}" android:targetSdkVersion="{}"/>"#, escape(target)).unwrap();
        }
    }
    let end = root.range().end;
    if !extra.is_empty() {
        if merged[..end].ends_with("/>") {
            merged.replace_range(end - 2..end, &format!(">{extra}</manifest>"));
        } else {
            let close = merged[..end].rfind("</manifest").ok_or("missing closing manifest tag")?;
            merged.insert_str(close, &extra);
        }
    }
    if let Some((pos, attr)) = target_in_existing {
        merged.insert_str(pos, &attr);
    }
    let file = manifest.with_file_name("lint-manifest").join("AndroidManifest.xml");
    files::put(&file, merged.as_bytes())?;
    Ok(file)
}

// An AGP checkDependencies baseline stores library locations relative to
// each module. Replaying the complete file in every isolated invocation can
// suppress a new finding in another library with the same source path.
// Project only unambiguous source entries (single or multi-location within one
// module) and let SDK lint match their IDs, messages and locations. A module's
// explicit baseline always takes priority.
fn dependency_baselines(root: &Path, app: &Module, targets: &[&Module]) -> Res<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let Some(file) = &app.lint.baseline else { return Ok(result); };
    if !app.lint.check_dependencies || targets.len() < 2 { return Ok(result); }
    let file = root.join(&app.dir).join(file);
    let text = fs::read_to_string(&file).map_err(err(&file))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let issues = doc.root_element();
    if !issues.has_tag_name("issues") || issues.attribute("format") != Some("6")
        || issues.attribute("client") != Some("gradle") || issues.attribute("dependencies") != Some("true") { return Ok(result); }
    let Ok(base) = root.canonicalize() else { return Ok(result); };
    let mut entries = BTreeMap::<&str, Vec<String>>::new();
    for issue in issues.children().filter(|n| n.has_tag_name("issue")) {
        let loc_nodes: Vec<_> = issue.children().filter(|n| n.has_tag_name("location")).collect();
        if loc_nodes.is_empty() { continue; }
        let attrs: Vec<_> = loc_nodes.iter().filter_map(|n| n.attribute_node("file")).collect();
        if attrs.len() != loc_nodes.len() { continue; }
        let any_parent = attrs.iter().any(|a| Path::new(a.value()).starts_with(".."));
        let all_parent = attrs.iter().all(|a| Path::new(a.value()).starts_with(".."));
        if any_parent && !all_parent { continue; }
        if all_parent {
            // Some Gradle findings name a sibling's source relative to the app.
            // Require every location to resolve unambiguously into the same
            // target module's src tree. Never reinterpret traversal within src.
            let mut owner: Option<&Module> = None;
            let mut rewrites: Vec<(std::ops::Range<usize>, String)> = vec![];
            let mut valid = true;
            for attr in &attrs {
                let mut relative = PathBuf::from(&app.dir);
                let mut rest = Path::new(attr.value());
                while let Ok(tail) = rest.strip_prefix("..") {
                    if !relative.pop() { break; }
                    rest = tail;
                }
                if !rest.components().all(|c| matches!(c, std::path::Component::Normal(_))) { valid = false; break; }
                relative.push(rest);
                let mut owners = targets.iter().filter_map(|m| {
                    let local = relative.strip_prefix(&m.dir).ok()?;
                    local.starts_with("src").then_some((*m, local.to_path_buf()))
                });
                let Some((found, local)) = owners.next() else { valid = false; break; };
                if owners.next().is_some() || found.path == app.path || found.lint.baseline.is_some() { valid = false; break; }
                if let Some(prev) = owner {
                    if prev.path != found.path { valid = false; break; }
                } else {
                    owner = Some(found);
                }
                let Ok(source) = root.join(&relative).canonicalize() else { valid = false; break; };
                if source != base.join(&relative) || !source.is_file() { valid = false; break; }
                rewrites.push((attr.range_value(), escape(&local.to_string_lossy()).replace('\'', "&apos;")));
            }
            let (Some(owner), true) = (owner, valid) else { continue; };
            let mut entry = text[issue.range()].to_owned();
            let start = issue.range().start;
            rewrites.sort_by(|a, b| b.0.start.cmp(&a.0.start));
            for (span, local) in rewrites {
                entry.replace_range(span.start - start..span.end - start, &local);
            }
            entries.entry(&owner.path).or_default().push(entry);
            continue;
        }
        // AGP also emits module-local build script findings. A script
        // basename alone cannot identify its owner, even if only one of
        // the targets still uses that particular Gradle DSL.
        let script = attrs.len() == 1 && matches!(attrs[0].value(), "build.gradle" | "build.gradle.kts");
        let paths_ok = attrs.iter().all(|a| {
            let p = Path::new(a.value());
            (p.starts_with("src") || script) && p.components().all(|c| matches!(c, std::path::Component::Normal(_)))
        });
        if !paths_ok { continue; }
        let mut owners: Vec<_> = targets.iter()
            .filter(|m| attrs.iter().all(|a| root.join(&m.dir).join(a.value()).is_file()))
            .collect();
        if owners.len() > 1 || script {
            // Many modules have src/main/AndroidManifest.xml. A literal
            // source line can distinguish them. Any uncertainty fails open
            // for diagnostics: keep the finding visible.
            let Some(line) = issue.attribute("errorLine1").filter(|l| !l.trim().is_empty()) else { continue; };
            let primary = attrs[0].value();
            let mut matched = vec![];
            for owner in &owners {
                let source = root.join(&owner.dir).join(primary);
                let Ok(contents) = fs::read_to_string(&source) else { matched.clear(); break; };
                if contents.lines().any(|l| l == line) { matched.push(*owner); }
            }
            owners = matched;
        }
        let [owner] = owners.as_slice() else { continue; };
        if owner.path == app.path || owner.lint.baseline.is_some() { continue; }
        // As for sibling locations, never replay a baseline through a symlink.
        if !attrs.iter().all(|a| {
            let source = base.join(&owner.dir).join(a.value());
            source.canonicalize().is_ok_and(|path| path == source && path.starts_with(&base))
        }) { continue; }
        entries.entry(&owner.path).or_default().push(text[issue.range()].to_owned());
    }
    for (module, entries) in entries {
        let mut xml = String::from("<issues format=\"6\">\n");
        for entry in entries { xml.push_str(&entry); xml.push('\n'); }
        xml.push_str("</issues>\n");
        result.insert(module.to_owned(), xml);
    }
    Ok(result)
}

fn inherit_root_policy(m: &Module, report: &Report, root: &Module) -> bool {
    root.kind == ModuleKind::AndroidApplication && root.lint.check_dependencies
        && m.path != root.path && matches!(report, Report::Module)
}

/// What one SDK lint invocation is told, after combining a dependency's own
/// settings with those of the app that reports it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Policy {
    disable: Vec<String>,
    enable: Vec<String>,
    check_only: Vec<String>,
    /// In the order fatal, error, warning, informational.
    severity: [Vec<String>; 4],
    allow_errors: bool,
    warnings_as_errors: bool,
    check_all_warnings: bool,
    ignore_warnings: bool,
}

impl Policy {
    /// Within one module AGP lets an explicit severity win over `disable`.
    fn of(m: &Module) -> Res<Policy> {
        let l = &m.lint;
        let severity = [&l.fatal, &l.error, &l.warning, &l.informational].map(Clone::clone);
        let mut seen = BTreeSet::new();
        for list in &severity {
            for id in list.iter().collect::<BTreeSet<_>>() {
                if !seen.insert(id) { return Err(format!("{}: lint {id} has more than one severity", m.path)); }
            }
        }
        Ok(Policy {
            disable: l.disable.iter().filter(|id| !seen.contains(id)).cloned().collect(),
            enable: l.enable.clone(), check_only: l.check_only.clone(),
            allow_errors: l.allow_errors, warnings_as_errors: l.warnings_as_errors,
            check_all_warnings: l.check_all_warnings, ignore_warnings: l.ignore_warnings, severity,
        })
    }

    /// AGP analyzes a dependency with the dependency's settings and reports it
    /// with the app's. So the app can hide or reclassify a finding, but cannot
    /// start a check there, and a check that only the dependency enables stays
    /// hidden. `own_xml` holds what the dependency's own lint.xml classifies:
    /// the app can hide that, but not reclassify it. `own_config` holds the same for its
    /// lintConfig, which the app does override in Gradle but not in SDK lint.
    /// Combinations that one SDK invocation cannot express are errors, never
    /// guesses. One excess remains: SDK lint cannot be told a severity without
    /// also enabling a check that is off by default.
    fn reported_by(mut self, m: &Module, app: &Module, own_xml: &BTreeSet<String>, own_config: &BTreeSet<String>, app_config: bool) -> Res<Policy> {
        let refuse = |own: &str, theirs: &str| Err(format!(
            "{}: lint cannot combine its {own} with {theirs} of {}; use the same lint settings in both", m.path, app.path));
        let mut a = Policy::of(app)?;
        if a.severity.iter().any(|l| !l.is_empty()) && own_xml.contains("all") { return refuse("lint.xml rule for all checks", "the check severities"); }
        for list in &mut a.severity { list.retain(|id| !own_xml.contains(id)); }
        if a.severity.iter().flatten().chain(&a.disable).any(|id| own_config.contains(id) || own_config.contains("all")) {
            return refuse("lintConfig", "the check settings");
        }
        let own_severity = self.severity.iter().any(|l| !l.is_empty());
        if app_config && m.lint.lint_config.is_some() { return refuse("lintConfig", "the lint configuration file"); }
        if app_config && own_severity { return refuse("check severities", "the lint configuration file"); }
        if app_config && self.warnings_as_errors && !a.warnings_as_errors { return refuse("warningsAsErrors", "the lint configuration file"); }
        if a.ignore_warnings {
            if m.lint.lint_config.is_some() { return refuse("lintConfig", "ignoreWarnings"); }
            // The app sees the default severity, whatever the library raised it to.
            self.severity[0].clear();
            self.severity[1].clear();
            self.warnings_as_errors = false;
        }
        if self.warnings_as_errors && !a.warnings_as_errors && !a.severity[2].is_empty() {
            return refuse("warningsAsErrors", "the warning severities");
        }
        for list in &mut a.severity { list.retain(|id| !self.disable.contains(id)); }
        let overridden: BTreeSet<&String> = a.severity.iter().flatten().chain(&a.disable).collect();
        for list in &mut self.severity { list.retain(|id| !overridden.contains(id)); }
        for (own, theirs) in self.severity.iter_mut().zip(&a.severity) { own.extend(theirs.iter().cloned()); }
        if self.check_all_warnings && !a.check_all_warnings {
            self.enable.extend(a.enable.iter().filter(|id| !self.enable.contains(id)).cloned().collect::<Vec<_>>());
            self.check_all_warnings = false;
        }
        self.enable.retain(|id| !a.disable.contains(id) && (a.check_all_warnings
            || a.enable.iter().chain(a.severity.iter().flatten()).chain(&a.check_only).any(|x| x == id)));
        for id in a.disable { if !self.disable.contains(&id) { self.disable.push(id); } }
        // Names may be categories. Only a plain subset has a certain intersection.
        if self.check_only.is_empty() || !a.check_only.is_empty() && a.check_only.iter().all(|id| self.check_only.contains(id)) {
            self.check_only = a.check_only;
        } else if !a.check_only.is_empty() && !self.check_only.iter().all(|id| a.check_only.contains(id)) {
            return refuse("checkOnly", "the checkOnly list");
        }
        self.allow_errors = a.allow_errors;
        self.warnings_as_errors |= a.warnings_as_errors;
        self.ignore_warnings |= a.ignore_warnings;
        // The app may name a check from a registry that this library does not
        // load. SDK lint reports such a name against the library, and with
        // warningsAsErrors that fails it. AGP reports only the app's unknown
        // names, and only against the app.
        if !self.disable.iter().any(|id| id == "UnknownIssueId") { self.disable.push("UnknownIssueId".into()); }
        Ok(self)
    }
}

/// The checks whose severity a lint.xml file sets.
fn configured_checks(file: &Path) -> Res<BTreeSet<String>> {
    if !file.is_file() { return Ok(BTreeSet::new()); }
    let text = fs::read_to_string(file).map_err(err(file))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(doc.root_element().children().filter(|n| n.has_tag_name("issue") && n.has_attribute("severity"))
        .flat_map(|n| n.attribute("id").unwrap_or_default().split(',')).map(|id| id.trim().to_owned()).collect())
}

fn disabled_checks(m: &Module, report: &Report, manifest_versioned: bool, policy: &Policy) -> Vec<String> {
    let mut disabled = policy.disable.clone();
    if !matches!(report, Report::Test) && (m.kind == ModuleKind::AndroidApplication || m.is_feature()) && manifest_versioned
        && !disabled.iter().any(|s| s == "MissingVersion") {
        disabled.push("MissingVersion".into());
    }
    // AGP's UnusedResourceDetector skips libraries by default (skip-libraries = true)
    // because an isolated library run cannot see consuming apps. Older SDK cmdline-tools
    // lint binaries do not skip libraries in global analysis mode.
    if matches!(report, Report::Module) && m.kind == ModuleKind::AndroidLibrary && !m.is_feature()
        && !disabled.iter().any(|s| s == "UnusedResources") {
        disabled.push("UnusedResources".into());
    }
    disabled
}

// Standalone lint checks the source manifest for both fields. Tandoor injects
// them at merge time. Leave the SDK check enabled if either is absent.
fn versioned(manifest: &str) -> bool {
    let Ok(doc) = roxmltree::Document::parse(manifest) else { return false };
    let root = doc.root_element();
    root.has_tag_name("manifest") && ["versionCode", "versionName"].iter().all(|key| {
        root.attribute(("http://schemas.android.com/apk/res/android", *key)).is_some_and(|v| !v.trim().is_empty())
    })
}

/// SDK lint treats the plugin's values XML as app source even when it is
/// marked generated. Only supply literal lookups of generated strings. AGP
/// still reports unused hand-written strings named by AAR keep rules.
fn keep_declaration(path: &Path, generated: &BTreeSet<String>, authored: &BTreeSet<String>) -> Res<bool> {
    if path.extension().is_none_or(|e| e != "xml") { return Ok(false); }
    let bytes = fs::read(path).map_err(err(path))?;
    let Ok(text) = std::str::from_utf8(&bytes) else { return Ok(false) };
    let Ok(xml) = roxmltree::Document::parse(text) else { return Ok(false) };
    let root = xml.root_element();
    if !root.has_tag_name("resources") || root.attributes().len() != 1
        || root.children().any(|n| n.is_element() || n.is_text() && !n.text().unwrap_or_default().trim().is_empty()) {
        return Ok(false);
    }
    let Some(keep) = root.attribute(("http://schemas.android.com/tools", "keep")) else { return Ok(false) };
    let mut found = false;
    for value in keep.split(',') {
        let Some(name) = value.trim().strip_prefix("@string/") else { return Ok(false) };
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || authored.contains(name) {
            return Ok(false);
        }
        // A plugin can omit optional values for this variant.
        found |= generated.contains(name);
    }
    Ok(found)
}

fn value_names(path: &Path, names: &mut BTreeSet<String>) -> Res<bool> {
    let bytes = fs::read(path).map_err(err(path))?;
    let Ok(text) = std::str::from_utf8(&bytes) else { return Ok(false) };
    let Ok(xml) = roxmltree::Document::parse(text) else { return Ok(false) };
    for name in xml.root_element().children().filter_map(|n| n.attribute("name")) {
        // Also cover <item type="string">, overlays and qualified values.
        names.insert(name.replace('.', "_"));
    }
    Ok(true)
}

/// Android overlays raw resources by name, even when their extensions differ.
/// Record the strongest definition first. Project files shadow weaker AARs but
/// already belong to their own descriptors.
fn raw_layer(owners: &mut BTreeMap<String, Option<PathBuf>>, path: PathBuf, aar: bool) {
    if path.parent().and_then(Path::file_name).is_none_or(|n| n != "raw") { return; }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
    owners.entry(name.split('.').next().unwrap().to_owned()).or_insert_with(|| aar.then_some(path));
}

impl Engine {
    fn lint_keeps(&self, app: &Module) -> Res<Vec<PathBuf>> {
        let values = self.at(&app.path).join("generated-res/google-services/values/values.xml");
        if !values.is_file() { return Ok(vec![]); }
        let mut generated = BTreeSet::new();
        let mut authored = BTreeSet::new();
        let mut owners = BTreeMap::new();
        // Same layers as the resource link, in descending order of precedence.
        for n in std::iter::once(app.path.as_str()).chain(self.own_libs("manifests", app)) {
            if n.starts_with(':') {
                let m = self.module(n)?;
                if m.android.is_none() || (m.fixtures_of.is_some() && !m.fixtures_android_resources()) { continue; }
                let inputs = self.rec(&format!("{n} resources")).ok_or_else(|| format!("{n}: missing resource inputs"))?;
                for path in inputs.files.into_keys().map(PathBuf::from) {
                    if path == values {
                        if !value_names(&path, &mut generated)? { return Ok(vec![]); }
                    } else if n == app.path && path.parent().and_then(Path::file_name).and_then(|s| s.to_str())
                        .is_some_and(|s| s == "values" || s.starts_with("values-")) {
                        if !value_names(&path, &mut authored)? { return Ok(vec![]); }
                    }
                    raw_layer(&mut owners, path, false);
                }
            } else if let Some(res) = self.library(n)?.1.as_ref().and_then(|a| a.res.as_ref()) {
                for path in files::list(&res.join("raw"), &|_| true) { raw_layer(&mut owners, path, true); }
            }
        }
        let mut keeps = vec![];
        for file in owners.into_values().flatten() {
            if keep_declaration(&file, &generated, &authored)? { keeps.push(file); }
        }
        Ok(keeps)
    }

    fn lint_inputs(&self, m: &Module) -> Vec<&String> {
        let runtime = self.libs("runtime", m).iter().filter(|n| {
            if n.starts_with("./") { return n.ends_with(".aar"); }
            self.lock.libraries.get(*n).is_some_and(|entries| entries.iter().any(|e| e.file.ends_with(".aar")))
        });
        lint_artifacts(self.libs("compile", m), runtime)
    }

    // No packaging, dexing, signing or shrinking. Lint must work before a release key is available.
    fn prepare_lint(&self, app: &Module, roots: &[&Module], mode: Mode) -> Res {
        let all = self.needed(roots)?;
        let manifests: BTreeSet<_> = self.parts(app)?.0.iter().filter(|m| m.fixtures_of.is_none() || m.fixtures_android_resources()).map(|m| m.path.as_str()).collect();
        let mut plan = Plan::default();
        self.compile_steps(&mut plan, &all, &manifests)?;
        plan.add(self, format!("{} manifest", app.path), manifests.iter().map(|n| format!("{n} manifest")),
            0.5, 50, || self.manifest(app));
        match mode {
            Mode::Full => self.plan_compiler(&plan),
            Mode::Vital => {}
        }
        let result = sched::run(&plan.steps, &Limits::new(self.threads, 2600), false, |i| if unread(&plan.steps[i].name) { Ok(()) } else { (plan.run[i])() });
        if mode != Mode::Vital { self.finish_compiler_plan(); }
        let moved = self.drop_moved();
        self.save()?;
        if !moved.is_empty() { return Err("sources changed during compilation. Run lint again".into()); }
        match result {
            Ok(_) => Ok(()),
            Err(sched::Error::Cycle(c)) => Err(format!("lint dependencies form a cycle: {}", c.join(", "))),
            Err(sched::Error::Failed(l)) => Err(l.into_iter().map(|(i, s)| format!("{}: {s}", plan.steps[i].name)).collect::<Vec<_>>().join("\n")),
        }
    }

    fn lint_jar(&self, name: &str) -> Res<PathBuf> {
        let m = self.module(name)?;
        let jar = self.at(name).join("lint-checks.jar");
        let mut entries = BTreeMap::new();
        for dir in self.class_folders(m).into_iter().chain(self.folders(m, "resources")) {
            for f in files::list(&dir, &|_| true) {
                let key = files::below(&f, &dir);
                if entries.insert(key.clone(), fs::read(&f).map_err(err(&f))?).is_some() {
                    return Err(format!("{name}: duplicate lint jar entry {key}"));
                }
            }
        }
        if !entries.contains_key("META-INF/services/com.android.tools.lint.client.api.IssueRegistry") {
            return Err(format!("{name}: missing IssueRegistry service in src/main/resources/META-INF/services"));
        }
        files::put(&jar, &android(zip::stored(&entries.into_iter().collect::<Vec<_>>()))?)?;
        Ok(jar)
    }

    fn predicted_lint_checks(&self, m: &Module) -> Res<BTreeSet<PathBuf>> {
        let mut jars = BTreeSet::new();
        for c in &m.lint.checks {
            match c {
                On::File(f) => { jars.insert(self.p.root.join(&m.dir).join(f)); }
                On::Module(n) => { jars.insert(self.at(n).join("lint-checks.jar")); }
                On::Library(_) if self.libs("lint", m).is_empty() => return Err(format!("{}: missing lint checks in tandoor.lock", m.path)),
                _ => {}
            }
        }
        for n in self.libs("lint", m) { jars.extend(self.lock.files(n, &self.store)?); }
        for n in self.lint_inputs(m) {
            if n.starts_with(':') {
                if let Some(p) = &self.module(n)?.lint.publish { jars.insert(self.at(p).join("lint-checks.jar")); }
                continue;
            }
            let paths = if let Some(f) = n.strip_prefix("./") { vec![self.p.root.join(f)] } else { self.lock.files(n, &self.store)? };
            for f in paths.iter().filter(|f| f.extension().is_some_and(|x| x == "aar")) {
                let zip = android(Archive::open(f))?;
                if zip.find("lint.jar").is_some() {
                    jars.insert(self.dir.join("lint-checks").join(format!("{}.jar", self.sum(n))));
                }
            }
        }
        Ok(jars)
    }

    fn lint_checks(&self, m: &Module) -> Res<BTreeSet<PathBuf>> {
        let mut jars = BTreeSet::new();
        for c in &m.lint.checks {
            match c {
                On::File(f) => { jars.insert(self.p.root.join(&m.dir).join(f)); }
                On::Module(n) => { jars.insert(self.lint_jar(n)?); }
                On::Library(_) if self.libs("lint", m).is_empty() => return Err(format!("{}: missing lint checks in tandoor.lock", m.path)),
                _ => {}
            }
        }
        for n in self.libs("lint", m) { jars.extend(self.lock.files(n, &self.store)?); }
        // An AAR can carry rules only for consumers. Extract these separately so existing
        // cached library directories stay usable. Never add lint.jar to the app's class path.
        for n in self.lint_inputs(m) {
            if n.starts_with(':') {
                if let Some(p) = &self.module(n)?.lint.publish { jars.insert(self.lint_jar(p)?); }
                continue;
            }
            let paths = if let Some(f) = n.strip_prefix("./") { vec![self.p.root.join(f)] } else { self.lock.files(n, &self.store)? };
            for f in paths.iter().filter(|f| f.extension().is_some_and(|x| x == "aar")) {
                let zip = android(Archive::open(f))?;
                if let Some(e) = zip.find("lint.jar") {
                    let jar = self.dir.join("lint-checks").join(format!("{}.jar", self.sum(n)));
                    files::put(&jar, &android(zip.read(e))?)?;
                    jars.insert(jar);
                }
            }
        }
        let mut normalized = BTreeSet::new();
        for jar in jars {
            if !jar.is_file() || !jar.extension().is_some_and(|x| x == "jar") {
                return Err(format!("lint needs a JAR file: {}", jar.display()));
            }
            normalized.insert(fs::canonicalize(&jar).unwrap_or(jar));
        }
        Ok(normalized)
    }

    /// Nearest linked module dependencies, walking through any intermediate
    /// modules that were split into separate lint reports.
    fn linked_deps(&self, m: &Module, linked: &BTreeSet<&str>) -> BTreeSet<String> {
        let mut deps = BTreeSet::new();
        let mut seen = BTreeSet::from([m.path.clone()]);
        let mut stack = vec![m.path.clone()];
        while let Some(path) = stack.pop() {
            let Ok(cur) = self.module(&path) else { continue };
            let v = self.variant(cur);
            // SDK lint walks from the app to libraries. Reverse only the
            // feature -> base edge here, leaving the compile class path intact.
            let base = self.base_of(cur);
            let modules = cur.dependencies_in(Scope::Main, &v).filter_map(|d| match &d.on {
                On::Module(n) if matches!(d.bucket, Bucket::Api | Bucket::Implementation | Bucket::RuntimeOnly)
                    && base.is_none_or(|b| b.path != *n) => Some(n),
                _ => None,
            });
            for n in modules.chain(cur.android.iter().flat_map(|a| &a.dynamic_features)) {
                if !seen.insert(n.clone()) { continue; }
                if linked.contains(n.as_str()) {
                    deps.insert(n.clone());
                } else {
                    stack.push(n.clone());
                }
            }
        }
        deps
    }

    fn lint_module(&self, m: &Module, parent: &Module, tests: BTreeSet<PathBuf>, checks: &BTreeSet<PathBuf>, linked: &BTreeSet<&str>) -> Res<String> {
        let test = m.path != parent.path;
        let dir = self.p.root.join(&m.dir);
        let at = self.at(&m.path);
        let path = |p: &Path| escape(&p.to_string_lossy());
        let mut xml = String::new();
        // An isolated feature is itself the report root. Marking it as a
        // library would skip UnusedResources on recent SDKs.
        let app = m.kind == ModuleKind::AndroidApplication || (m.is_feature() && linked.is_empty());
        let library = test || !app;
        write!(xml, "<module name=\"{}\" dir=\"{}\" android=\"{}\" library=\"{}\"", escape(&m.path), path(&dir), m.android.is_some(), library).unwrap();
        if test { xml.push_str(r#" test="true""#); }
        if let Some(a) = &m.android { write!(xml, " compile-sdk-version=\"{}\"", a.compile_sdk).unwrap(); }
        xml.push_str(">\n");
        let mut item = |kind: &str, f: &Path| {
            let attr = if f.is_dir() { "dir" } else { "file" };
            writeln!(xml, "<{kind} {attr}=\"{}\"/>", path(f)).unwrap();
        };
        for f in tests { item(r#"src test="true""#, &f); }
        if !test {
            for f in self.written(m) { item("src", &f); }
            for folder in ["generated", "ksp"] {
                for f in files::list(&at.join(folder), &|n| n.ends_with(".java") || n.ends_with(".kt")) {
                    item(r#"src generated="true""#, &f);
                }
            }
            // A directory alone silently omits layout checks on some SDK versions.
            for d in self.folders(m, "res") {
                let resources = files::list(&d, &|_| true);
                // Translation checks need the resource root to correlate locales.
                // Keep individual layout inputs for SDKs that skip directory-only
                // layouts, but do not feed values XML twice (duplicate findings).
                let values = |f: &Path| f.parent().and_then(Path::file_name)
                    .and_then(|n| n.to_str()).is_some_and(|n| n == "values" || n.starts_with("values-"));
                let grouped = m.kotlin.kmp.is_some() && resources.iter().any(|f| values(f));
                if grouped { item("resource", &d); }
                for f in resources {
                    if !grouped || !values(&f) { item("resource", &f); }
                }
            }
            if m.kind == ModuleKind::AndroidApplication && m.features.google_services.is_some() && linked.is_empty() {
                for f in self.lint_keeps(m)? { item("resource", &f); }
            }
            let generated = at.join("generated-res/resValues/values/gradleResValues.xml");
            if generated.is_file() { item(r#"resource generated="true""#, &generated); }
            if m.features.google_services.is_some() {
                for f in files::list(&at.join("generated-res/google-services"), &|n| n.ends_with(".xml")) {
                    item(r#"resource generated="true""#, &f);
                }
            }
            if m.android.is_some() && (m.fixtures_of.is_none() || m.fixtures_android_resources()) {
                for set in self.sets(m) {
                    let file = dir.join("src").join(set).join("AndroidManifest.xml");
                    if file.is_file() { item("manifest", &file); }
                }
                let manifest = at.join("AndroidManifest.xml");
                let manifest = if m.kind == ModuleKind::AndroidApplication {
                    lint_manifest(&manifest, &m.android.as_ref().unwrap().namespace)?
                } else if linked.is_empty() && m.kind == ModuleKind::AndroidLibrary && !m.is_feature()
                    && self.module(&self.app)?.kind == ModuleKind::AndroidApplication && self.module(&self.app)?.lint.check_dependencies {
                    lint_library_manifest(&manifest, &self.at(&self.app).join("AndroidManifest.xml"))?
                } else { manifest };
                item("merged-manifest", &manifest);
            }
            for d in self.class_folders(m) { item("classes", &d); }
        }
        for j in self.class_path(m, "compile")?.jars { item("classpath", &j); }
        for jar in checks { item("lint-checks", jar); }
        if !linked.is_empty() {
            for dep in self.linked_deps(m, linked) { writeln!(xml, "<dep module=\"{}\"/>", escape(&dep)).unwrap(); }
        }
        xml.push_str("</module>\n");
        Ok(xml)
    }

    fn lint_invocation(&self, m: &Module, modules: &str, report: Report, dependency_baseline: Option<&String>, sdk: &Path, vital: bool, offline: bool) -> Res<Invocation> {
        let dir = self.p.root.join(&m.dir);
        let at = self.at(&m.path);
        let out = at.join(if vital { "lint-vital" } else { "lint" });
        let model = out.join("project.xml");
        let path = |p: &Path| escape(&p.to_string_lossy());
        let root = self.module(&self.app)?;
        let mut consumer = String::new();
        // SDK lint applies a root lint.xml to every module. Keep a library
        // isolated when either side has its own file-based policy.
        // SDK 24.0 recurses in ConfigurationHierarchy when a separate
        // library has an intermediate directory below the project root.
        // Such modules retain the standalone permission projection.
        if matches!(report, Report::Module) && root.lint.check_dependencies
            && Path::new(&m.dir).components().count() == 1 && Path::new(&root.dir).components().count() == 1
            && !self.p.root.join(&root.dir).join("lint.xml").is_file() && !dir.join("lint.xml").is_file()
            && root.kind == ModuleKind::AndroidApplication && m.kind == ModuleKind::AndroidLibrary && !m.is_feature() {
            let manifest = self.at(&root.path).join("AndroidManifest.xml");
            let projected = consumer_manifest(&fs::read_to_string(&manifest).map_err(err(&manifest))?)?;
            let file = out.join("consumer.xml");
            files::put(&file, projected.as_bytes())?;
            let sdk = root.android.as_ref().unwrap().compile_sdk;
            writeln!(consumer, r#"<module name="{}" dir="{}" android="true" library="false" compile-sdk-version="{sdk}"><merged-manifest file="{}"/><dep module="{}"/></module>"#,
                escape(&root.path), path(&self.p.root.join(&root.dir)), path(&file), escape(&m.path)).unwrap();
        }
        // Without a client here lint names itself "", and that name counts for the whole JVM: a report written beside
        // this one would say `Android Lint (in )`, or not, depending on the moment.
        let xml = format!("<project client=\"cli\">\n<root dir=\"{}\"/>\n<sdk dir=\"{}\"/>\n{consumer}{modules}</project>\n", path(&self.p.root), path(sdk));
        files::put(&model, xml.as_bytes())?;
        // Only collects the arguments. `run_lint` decides which process gets them.
        let mut cmd = Command::new("lint");
        cmd.args(["--quiet", "--text", "stdout", "--sdk-home"]).arg(sdk).arg("--project").arg(&model);
        let l = &m.lint;
        // Lint otherwise prints library paths relative to each possibly
        // different module, making an aggregate report ambiguous.
        let root_lint = &root.lint;
        let inherit = inherit_root_policy(m, &report, root);
        let aggregate_xml = !matches!(report, Report::Test) && root_lint.check_dependencies && root_lint.xml_report;
        if matches!(report, Report::Combined) || aggregate_xml { cmd.arg("--fullpath"); }
        if offline { cmd.arg("--offline"); }
        if vital { cmd.arg("--fatalOnly"); }
        let app_config = root_lint.lint_config.as_ref().map(|f| self.p.root.join(&root.dir).join(f))
            .or_else(|| Some(self.p.root.join(&root.dir).join("lint.xml")).filter(|f| f.is_file()));
        let mut policy = Policy::of(m)?;
        if inherit {
            if root_lint.lint_config.is_some() && self.p.root.join(&root.dir).join("lint.xml").is_file() {
                return Err(format!("{}: lint cannot combine lintConfig and lint.xml for {}; keep one", root.path, m.path));
            }
            let own_config = l.lint_config.as_ref().map(|f| configured_checks(&dir.join(f))).transpose()?.unwrap_or_default();
            policy = policy.reported_by(m, root, &configured_checks(&dir.join("lint.xml"))?, &own_config, app_config.is_some())?;
        }
        if !policy.allow_errors { cmd.arg("--exitcode"); }
        if policy.warnings_as_errors { cmd.arg("-Werror"); }
        if policy.check_all_warnings { cmd.arg("-Wall"); }
        if policy.ignore_warnings { cmd.arg("--nowarn"); }
        let manifest_versioned = if !matches!(report, Report::Test) && (m.kind == ModuleKind::AndroidApplication || m.is_feature()) {
            let manifest = at.join("AndroidManifest.xml");
            versioned(&fs::read_to_string(&manifest).map_err(err(&manifest))?)
        } else {
            false
        };
        let disabled = disabled_checks(m, &report, manifest_versioned, &policy);
        if !disabled.is_empty() { cmd.arg("--disable").arg(disabled.join(",")); }
        let [fatal, error, warning, info] = &policy.severity;
        for (flag, ids) in [("--enable", &policy.enable), ("--check", &policy.check_only),
            ("--fatal", fatal), ("--error", error), ("--warning", warning), ("--info", info)] {
            if !ids.is_empty() { cmd.arg(flag).arg(ids.join(",")); }
        }
        let config_file = l.lint_config.as_ref().map(|f| dir.join(f)).or(app_config.filter(|_| inherit));
        if let Some(file) = config_file {
            if !file.is_file() { return Err(format!("lint config is missing: {}", file.display())); }
            cmd.arg("--config").arg(file);
        }
        if let Some(f) = &l.baseline {
            let file = dir.join(f);
            if !file.is_file() { return Err(format!("lint baseline is missing: {}", file.display())); }
            cmd.arg("--baseline").arg(file);
        } else if let Some(xml) = dependency_baseline {
            let file = out.join("dependency-baseline.xml");
            files::put(&file, xml.as_bytes())?;
            cmd.arg("--baseline").arg(file);
        }
        let mut reports = vec![];
        for (enabled, format) in [(l.xml_report || aggregate_xml, "xml"), (l.sarif_report, "sarif")] {
            let file = out.join(format!("results.{format}"));
            if enabled { cmd.arg(format!("--{format}")).arg(&file); reports.push(file); } else { files::remove(&file)?; }
        }
        let args = cmd.get_args().map(OsString::from).collect();
        Ok(Invocation { module: m.path.clone(), dir, out, model, args, reports, size: descriptor_size(modules) })
    }

    /// What lint said before counts again if nothing it can see has changed. Every other command line gets the same
    /// `Main` of SDK lint, whichever process it runs in. Results are in the order of `all`.
    fn run_lint(&self, tool: &Path, sdk: &Path, all: &[Invocation]) -> Res<(Vec<serde_json::Value>, usize)> {
        let jobs: Vec<Job> = all.iter().map(|i| Job { out: &i.out, descriptor: &i.model, reports: &i.reports,
            args: i.args.iter().map(|a| a.to_string_lossy().into_owned()).collect() }).collect();
        let look = Look::new(self);
        let inputs = look.at(&jobs, tool, sdk);
        let mut done: Vec<Option<(bool, String)>> = vec![];
        for (i, (job, inputs)) in all.iter().zip(jobs.iter().zip(&inputs)) {
            let known = inputs.as_ref().ok().map_or(Ok(None), |t| self.kept_lint(&format!("{} lint", i.module), job, t))?;
            if known.is_none() { self.forget_lint(job)?; }
            done.push(known);
        }
        let run: Vec<usize> = (0..all.len()).filter(|&i| done[i].is_none()).collect();
        let reused = all.len() - run.len();
        if !run.is_empty() {
            // The SDK's script does not notice that a Tandoor before this one was killed, and may still write a report.
            let shared: BTreeSet<usize> = run.iter().copied().filter(|&i| all[i].out.join(ALONE).exists()).collect();
            for &i in &shared { files::remove(&all[i].out.join(ALONE))?; }
            let new = self.analyze_now(tool, &run.iter().map(|&i| &all[i]).collect::<Vec<_>>())?;
            // An edit while lint was at work: what it said may belong to neither state.
            let after = look.at(&jobs, tool, sdk);
            let still = look.still();
            for (&i, (ok, text, whole)) in run.iter().zip(new) {
                if whole && still && !shared.contains(&i) && matches!((&inputs[i], &after[i]), (Ok(a), Ok(b)) if a == b) {
                    self.keep_lint(&format!("{} lint", all[i].module), &jobs[i], after[i].as_ref().unwrap(), ok, &text)?;
                }
                done[i] = Some((ok, text));
            }
        }
        self.explain_unkept(all, &inputs);
        let reports = all.iter().zip(done).map(|(i, done)| {
            let (ok, text) = done.unwrap();
            let files: Vec<_> = i.reports.iter().filter(|p| p.is_file()).collect();
            serde_json::json!({"module":i.module, "ok":ok, "text":text, "files":files})
        }).collect();
        Ok((reports, reused))
    }

    /// Says why some reports are made anew each time.
    fn explain_unkept(&self, all: &[Invocation], inputs: &[Inputs]) {
        let mut by_reason: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (i, inputs) in all.iter().zip(inputs) {
            if let Err(why) = inputs { by_reason.entry(why).or_default().push(&i.module); }
        }
        for (why, modules) in by_reason {
            let who = if modules.len() <= 4 { modules.join(", ") } else { format!("{} modules", modules.len()) };
            self.notes.lock().unwrap().insert(format!("{who}: lint runs each time, because {why}"));
        }
    }

    /// Whether lint found nothing that fails, what it said, and whether that is all there was to say.
    fn analyze_now(&self, tool: &Path, all: &[&Invocation]) -> Res<Vec<(bool, String, bool)>> {
        let mut done = self.lint_together(tool, all);
        let again = done.iter().filter(|r| r.is_none()).count();
        if again > 0 {
            self.notes.lock().unwrap().insert(format!("lint ran again in a process of its own for {again} of {} modules, which takes longer. {} may say why",
                all.len(), self.dir.join("lint-jobs.log").display()));
        }
        done.resize_with(all.len(), || None);
        all.iter().zip(done).map(|(i, done)| {
            // Nobody counts what broke down in the script's process, so its result is good for this time only.
            let (ok, text, whole) = match done { Some(r) => r, None => { let (ok, text) = self.lint_alone(tool, i)?; (ok, text, false) } };
            if ok && i.reports.iter().any(|p| !p.is_file()) { return Err(format!("{}: lint did not write its report: {text}", i.module)); }
            Ok((ok, text, whole))
        }).collect()
    }

    fn lint_alone(&self, tool: &Path, i: &Invocation) -> Res<(bool, String)> {
        for f in &i.reports { files::remove(f)?; }
        let at_work = i.out.join(ALONE);
        files::write(&at_work, b"")?;
        let r = Command::new(tool).current_dir(&i.dir).env("JAVA_HOME", &self.java).args(&i.args)
            .output().map_err(|e| format!("cannot run {}: {e}", tool.display()))?;
        files::remove(&at_work)?;
        Ok((r.status.success(), format!("{}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr))))
    }

    /// Most of a module's time goes into starting lint and its Kotlin compiler. In one process they start once, and
    /// several modules run side by side. `None` for whatever did not come to a regular end here, for any reason, also
    /// if a check broke down: that is looked at again in a process of its own.
    fn lint_together(&self, tool: &Path, all: &[&Invocation]) -> Vec<Option<(bool, String, bool)>> {
        let at_once = lint_at_once(self.threads, crate::engine::machine_memory(), all.len());
        let Some(home) = tool.parent().and_then(Path::parent) else { return vec![] };
        let jar = home.join("lib/lint-classpath.jar");
        // These hold options for the shell script to take apart.
        let options = ["JAVA_OPTS", "LINT_OPTS"].map(|v| std::env::var(v).unwrap_or_default()).join(" ");
        if !jar.is_file() || options.contains(['"', '\'', '\\', '$', '`']) { return vec![]; }
        // Java reads these two by itself.
        let known = ["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS"].iter().fold(options.clone(), |all, v| format!("{all} {}", std::env::var(v).unwrap_or_default()));
        let start = || -> Res<Vec<PathBuf>> {
            let launcher = self.dir.join("LintJobs.java");
            files::put(&launcher, [JOBS, if crate::lint_keep::known(home) { MEMO } else { "" }].concat().as_bytes())?;
            let mut jobs = vec![];
            for i in all {
                let job = i.out.join("arguments");
                for end in ["text", "code"] { files::remove(&job.with_extension(end))?; }
                let lines: Option<Vec<&str>> = i.args.iter().map(|a| a.to_str().filter(|a| !a.contains(['\n', '\r']))).collect();
                files::write(&job, lines.ok_or("an argument is not plain text")?.join("\n").as_bytes())?;
                jobs.push(job);
            }
            // The longest first, or the last one runs alone.
            let mut order: Vec<usize> = (0..all.len()).collect();
            order.sort_by_key(|&i| std::cmp::Reverse(all[i].size));
            let mut home_option = OsString::from("-Dcom.android.tools.lint.bindir=");
            home_option.push(home);
            let r = Command::new(self.java.join("bin/java")).current_dir(&self.p.root).env("JAVA_HOME", &self.java)
                .arg(format!("-Xmx{}m", LINT_HEAP * (at_once + 1)))
                // Lint handles this error by leaving out checks. In a process of its own it may have enough.
                .arg("-XX:+ExitOnOutOfMemoryError")
                // Checks also fail when no room is left for compiled code.
                .arg("-XX:ReservedCodeCacheSize=512m").args(lint_tuning(&known, at_once)).arg(home_option)
                .args(options.split_whitespace()).arg("-cp").arg(&jar).arg(&launcher).arg(at_once.to_string()).args(order.iter().map(|&i| &jobs[i]))
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().and_then(|mut child| {
                    // Closed when lint has ended, or when this process has: then lint ends as well.
                    let _open = child.stdin.take();
                    child.wait_with_output()
                }).map_err(|e| e.to_string())?;
            files::write(&self.dir.join("lint-jobs.log"), &[r.stdout, r.stderr].concat())?;
            Ok(jobs)
        };
        let Ok(jobs) = start() else { return vec![] };
        jobs.iter().map(|job| {
            let code = fs::read_to_string(job.with_extension("code")).ok()?;
            let text = String::from_utf8_lossy(&fs::read(job.with_extension("text")).ok()?).into_owned();
            // 0: nothing wrong, 1: findings that fail. The others say that lint could not work with what it was given.
            let (code, once) = code.strip_suffix(" once").map_or((code.as_str(), false), |c| (c, true));
            matches!(code, "0" | "1").then(|| (code == "0", text, !once))
        }).collect()
    }
}

/// Steps whose results lint never sees: native code, which may take minutes, and generated assets.
/// A step that the build file declares may be called the same, but its name has one more word.
fn unread(step: &str) -> bool {
    step.split_once(' ').is_some_and(|(_, kind)| matches!(kind, "native" | "prefab" | "assets"))
}

/// About two fifths of the processor time of a shared lint process went into Java's thorough compiler and the default garbage
/// collector's work in the background. Methods now have to be called four times as often before the thorough compiler
/// takes them. Without it lint is faster on a few files, but far slower on large modules. And each time a sixth of the room
/// for compiled code had been filled, Java collected the whole heap, though little of that code is ever done with. Now it
/// waits until the room gets scarce. `options` are the user's: Java refuses to start with a second collector.
fn lint_tuning(options: &str, at_once: usize) -> Vec<&'static str> {
    let mut o = vec!["-XX:Tier4InvocationThreshold=20000", "-XX:Tier4MinInvocationThreshold=2400",
        "-XX:Tier4CompileThreshold=60000", "-XX:Tier4BackEdgeThreshold=160000", "-XX:SweeperThreshold=100"];
    // With three reports competing for CPU, compiling larger hot methods into
    // their callers costs more than lint saves. Keep explicit JVM settings.
    if at_once >= 3 && !options.contains("-XX:FreqInlineSize=") { o.push("-XX:FreqInlineSize=70"); }
    // Large parallel lint runs benefit on Linux hosts that let the JVM request huge pages.
    // Leave the JVM alone for smaller runs and when the kernel policy is absent or disabled.
    if cfg!(target_os = "linux") && at_once >= 3 {
        // HotSpot also reads _JAVA_OPTIONS after the command line. Respect page sizes there too.
        let inherited = std::env::var("_JAVA_OPTIONS").unwrap_or_default();
        if lint_huge_pages(options, &inherited, Path::new("/sys/kernel/mm/transparent_hugepage/enabled")) {
            o.push("-XX:+UseTransparentHugePages");
        }
    }
    if !options.split_whitespace().any(|x| x.starts_with("-XX:+Use") && x.ends_with("GC")) { o.push("-XX:+UseParallelGC"); }
    o
}

fn lint_huge_pages(options: &str, inherited: &str, policy: &Path) -> bool {
    let settings = ["UseTransparentHugePages", "UseLargePages", "LargePageSizeInBytes", "UseHugeTLBFS", "UseSHM"];
    !settings.iter().any(|flag| options.contains(flag) || inherited.contains(flag))
        && fs::read_to_string(policy).is_ok_and(|s| s.split_whitespace().any(|word| word == "[madvise]"))
}

/// How many modules one lint process looks at side by side. Each may need as much heap as lint has alone, and every
/// further one gains less: on four cores a third hardly saves time.
fn lint_at_once(threads: usize, memory_mb: u32, modules: usize) -> usize {
    threads.min(memory_mb as usize / (4 * LINT_HEAP)).min(modules).clamp(1, 4)
}

/// How much source a descriptor names. A file that is gone counts nothing: lint will say so.
fn descriptor_size(modules: &str) -> u64 {
    let text = format!("<project>{modules}</project>");
    let Ok(doc) = roxmltree::Document::parse(&text) else { return 0 };
    let named = doc.descendants().filter(|n| n.has_tag_name("src") || n.has_tag_name("resource"));
    let files = named.filter_map(|n| n.attribute("file").or(n.attribute("dir")).map(Path::new))
        .flat_map(|p| if p.is_dir() { files::list(p, &|_| true) } else { vec![p.into()] });
    files.filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::versioned;

    #[test]
    fn one_fatal_report_can_share_a_large_runner_with_r8() {
        use super::beside_shrink;
        assert!(beside_shrink(4, 15_701, 1));
        assert!(!beside_shrink(2, 15_701, 1));
        assert!(!beside_shrink(4, 8192, 1));
        assert!(!beside_shrink(4, 15_701, 2));
    }

    #[test]
    fn only_native_code_and_assets_are_left_out() {
        for step in [":a native", ":a:b prefab", ":a assets"] { assert!(super::unread(step), "{step}"); }
        for step in [":a kotlin", ":a javac", ":a generate", ":a manifest", ":native kotlin", ":a step assets", ":a step native"] {
            assert!(!super::unread(step), "{step}");
        }
    }

    #[test]
    fn hot_inlining_limit_is_only_for_parallel_reports_with_room() {
        let limited = |threads, memory, jobs, options| {
            super::lint_tuning(options, super::lint_at_once(threads, memory, jobs)).contains(&"-XX:FreqInlineSize=70")
        };
        assert!(limited(4, 15 * 1024, 17, ""));
        assert!(!limited(4, 15 * 1024, 17, "-Xmx4g -XX:FreqInlineSize=200"));
        assert!(!limited(2, 15 * 1024, 17, ""));
        assert!(!limited(4, 8 * 1024, 17, ""));
        assert!(!limited(4, 15 * 1024, 1, ""));
    }

    #[test]
    fn huge_pages_require_kernel_support_and_no_explicit_page_settings() {
        let file = std::env::temp_dir().join(crate::files::unique());
        assert!(!super::lint_huge_pages("", "", &file));
        for value in ["always madvise [never]", "[always] madvise never", "unknown"] {
            std::fs::write(&file, value).unwrap();
            assert!(!super::lint_huge_pages("", "", &file));
        }
        std::fs::write(&file, "always [madvise] never\n").unwrap();
        assert!(super::lint_huge_pages("-Xmx4g", "-Duser.language=en", &file));
        for flag in ["-XX:-UseTransparentHugePages", "-XX:+UseTransparentHugePages", "-XX:-UseLargePages",
                     "-XX:+UseLargePages", "-XX:LargePageSizeInBytes=2m", "-XX:+UseHugeTLBFS", "-XX:+UseSHM"] {
            assert!(!super::lint_huge_pages(flag, "", &file), "{flag}");
            assert!(!super::lint_huge_pages("", flag, &file), "{flag}");
        }
        std::fs::remove_file(file).unwrap();
        for (threads, memory, jobs) in [(2, 15 * 1024, 17), (4, 8 * 1024, 17), (4, 15 * 1024, 1)] {
            let options = super::lint_tuning("", super::lint_at_once(threads, memory, jobs));
            assert!(!options.contains(&"-XX:+UseTransparentHugePages"));
        }
    }

    #[test]
    fn the_users_garbage_collector_is_the_only_one() {
        let collector = |options| super::lint_tuning(options, 3).contains(&"-XX:+UseParallelGC");
        assert!(collector("") && collector("-Xmx4g -XX:+UseStringDeduplication"));
        assert!(!collector("-Xmx4g -XX:+UseG1GC") && !collector("-XX:+UseZGC"));
    }

    #[test]
    fn only_packaged_library_keep_files_reach_the_app() {
        use super::{keep_declaration, raw_layer};
        let dir = std::env::temp_dir().join(crate::files::unique());
        let keep = dir.join("aar/res/raw/lookup.xml");
        crate::files::write(&keep, br#"<resources xmlns:t="http://schemas.android.com/tools" t:keep="@string/looked_up"/>"#).unwrap();
        let generated = ["looked_up".to_owned()].into_iter().collect();
        let mut authored = std::collections::BTreeSet::new();
        let values = dir.join("values-fr/values.xml");
        crate::files::write(&values, br#"<resources><item type="string" name="written.by.hand">Hi</item></resources>"#).unwrap();
        assert!(super::value_names(&values, &mut authored).unwrap());
        assert!(keep_declaration(&keep, &generated, &authored).unwrap());
        assert!(!keep_declaration(&keep, &generated, &generated).unwrap());
        for list in ["@string/written_by_hand", "@string/looked_up,@string/written_by_hand", "@string/*",
                     "@string/looked_up,@drawable/icon", "@string/absent"] {
            let text = format!(r#"<resources xmlns:t="http://schemas.android.com/tools" t:keep="{list}"/>"#);
            crate::files::write(&keep, text.as_bytes()).unwrap();
            assert!(!keep_declaration(&keep, &generated, &authored).unwrap(), "{list}");
        }
        for text in [b"<resources keep='something'/>".as_slice(), b"<resources xmlns:t='other' t:keep='@string/looked_up'/>",
                     b"<data xmlns:t='http://schemas.android.com/tools' t:keep='something'/>", b"\xff"] {
            let file = dir.join("aar/res/raw/other.xml");
            crate::files::write(&file, text).unwrap();
            assert!(!keep_declaration(&file, &generated, &authored).unwrap());
        }
        for project in [true, false] {
            let mut owners = std::collections::BTreeMap::new();
            let stronger = dir.join("strong/res/raw/lookup.json");
            raw_layer(&mut owners, stronger.clone(), !project);
            raw_layer(&mut owners, keep.clone(), true);
            raw_layer(&mut owners, dir.join("aar/res/xml/different.xml"), true);
            assert_eq!(owners.len(), 1);
            assert_eq!(owners["lookup"], (!project).then_some(stronger));
        }
        crate::files::remove(&dir).unwrap();
    }

    #[test]
    fn runtime_aar_checks_supplement_compile_checks_without_reloading_versions() {
        let compile = [":lib", "a:b:1", "./other.aar", "a:compile:1"].map(String::from);
        let runtime = [":runtime", "a:b:2", "./other.aar", "a:runtime:1", "./custom.aar"].map(String::from);
        let inputs = super::lint_artifacts(&compile, runtime.iter());
        assert_eq!(inputs, vec![&compile[0], &compile[1], &compile[2], &compile[3], &runtime[3], &runtime[4]]);
    }

    #[test]
    fn aggregate_lint_requires_matching_registry_services() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        let jar = |name: &str, key: &str, value: &[u8]| {
            let path = dir.join(name);
            let bytes = super::zip::stored(&[(key.into(), value.to_vec())]).unwrap();
            crate::files::write(&path, &bytes).unwrap();
            path
        };
        let local = jar("local.jar", super::REGISTRY, b"example.Registry");
        assert!(super::same_registry(&local, &jar("app.jar", super::REGISTRY, b"example.Registry")).unwrap());
        assert!(!super::same_registry(&local, &jar("other.jar", super::REGISTRY, b"other.Registry")).unwrap());
        assert!(!super::same_registry(&local, &jar("none.jar", "empty", b"")).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_component_namespace_never_changes_the_packaged_manifest() {
        let root = std::env::temp_dir().join(crate::files::unique());
        let file = root.join("AndroidManifest.xml");
        let original = r#"<manifest package='demo.debug'><provider authorities="demo.debug.data"/></manifest>"#;
        crate::files::write(&file, original.as_bytes()).unwrap();
        let projected = super::lint_manifest(&file, "demo").unwrap();
        assert_eq!(std::fs::read_to_string(projected).unwrap(), original.replacen("demo.debug", "demo", 1));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        assert_eq!(super::lint_manifest(&file, "demo.debug").unwrap(), file);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lint_consumer_keeps_sdk_and_permissions_without_replaying_app_findings() {
        let xml = super::consumer_manifest(r#"<manifest package="a.b" xmlns:a="http://schemas.android.com/apk/res/android">
            <uses-sdk a:minSdkVersion="23" a:targetSdkVersion="36"/>
            <uses-permission a:name="granted"/>
            <uses-permission a:name="limited" a:maxSdkVersion="28"/>
            <application a:allowBackup="true"/>
        </manifest>"#).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(doc.root_element().attribute("package"), Some("a.b"));
        assert!(xml.contains("targetSdkVersion=\"36\""));
        assert!(xml.contains("granted"));
        assert!(!xml.contains("limited") && !xml.contains("application"));
    }

    #[test]
    fn isolated_libraries_inherit_only_unconditional_application_permissions() {
        let root = std::env::temp_dir().join(crate::files::unique());
        let app = root.join("app/AndroidManifest.xml");
        let lib = root.join("lib/AndroidManifest.xml");
        crate::files::write(&app, br#"<manifest xmlns:a="http://schemas.android.com/apk/res/android">
            <uses-sdk a:minSdkVersion="24" a:targetSdkVersion="37"/>
            <uses-permission a:name="granted"/>
            <uses-permission a:name="limited" a:maxSdkVersion="28"/>
            <uses-permission-sdk-23 a:name="versioned"/>
            <uses-permission a:name="${unknown}"/>
        </manifest>"#).unwrap();
        for original in [
            "<manifest/>",
            "<manifest><application/></manifest>",
            r#"<manifest><uses-sdk data="a>b"></uses-sdk></manifest>"#,
            r#"<manifest><uses-sdk xmlns:a="http://schemas.android.com/apk/res/android" a:minSdkVersion="26"/></manifest>"#,
            r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"><uses-sdk android:minSdkVersion="26"/><application/></manifest>"#,
        ] {
            crate::files::write(&lib, original.as_bytes()).unwrap();
            let projected = super::lint_library_manifest(&lib, &app).unwrap();
            let text = std::fs::read_to_string(projected).unwrap();
            let doc = roxmltree::Document::parse(&text).unwrap();
            let names: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("uses-permission"))
                .filter_map(|n| n.attribute(("http://schemas.android.com/apk/res/android", "name"))).collect();
            assert_eq!(names, ["granted"]);
            let target_sdks: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("uses-sdk"))
                .filter_map(|n| n.attribute(("http://schemas.android.com/apk/res/android", "targetSdkVersion"))).collect();
            assert_eq!(target_sdks, ["37"]);
            assert_eq!(std::fs::read_to_string(&lib).unwrap(), original);
        }
        // Existing library targetSdkVersion is preserved, never overwritten.
        let own_target = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"><uses-sdk android:minSdkVersion="26" android:targetSdkVersion="35"/></manifest>"#;
        crate::files::write(&lib, own_target.as_bytes()).unwrap();
        let projected = super::lint_library_manifest(&lib, &app).unwrap();
        let text = std::fs::read_to_string(projected).unwrap();
        let doc = roxmltree::Document::parse(&text).unwrap();
        let target_sdks: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("uses-sdk"))
            .filter_map(|n| n.attribute(("http://schemas.android.com/apk/res/android", "targetSdkVersion"))).collect();
        assert_eq!(target_sdks, ["35"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selects_the_pinned_sdk_lint_without_falling_back() {
        let sdk = std::env::temp_dir().join(crate::files::unique());
        let install = |version: &str| {
            let file = sdk.join("cmdline-tools").join(version).join("bin/lint");
            crate::files::write(&file, b"fixture").unwrap();
            file
        };
        let latest = install("latest");
        assert_eq!(super::lint_tool(&sdk, None).unwrap(), latest);
        assert!(super::lint_tool(&sdk, Some("24.0")).unwrap_err().contains("cmdline-tools;24.0"));
        let pinned = install("24.0");
        assert_eq!(super::lint_tool(&sdk, Some("24.0")).unwrap(), pinned);
        for invalid in ["", "..", "24..0", "../latest", "/tmp"] {
            assert!(super::lint_tool(&sdk, Some(invalid)).unwrap_err().contains("TANDOOR_CMDLINE_TOOLS"));
        }
        std::fs::remove_dir_all(sdk).unwrap();
    }

    #[test]
    fn missing_version_requires_both_attributes_on_the_manifest() {
        let xml = |attrs: &str| format!(r#"<manifest xmlns:a="http://schemas.android.com/apk/res/android" {attrs}/>"#);
        assert!(versioned(&xml(r#"a:versionName="1.0" a:versionCode="1""#)));
        for attrs in ["", r#"a:versionCode="2""#, r#"a:versionName="1""#,
            r#"a:versionCode="2" a:versionName=" ""#, r#"versionCode="2" versionName="1""#] {
            assert!(!versioned(&xml(attrs)));
        }
        assert!(!versioned("<manifest"));
    }

    #[test]
    fn one_lint_process_stays_within_threads_memory_and_modules() {
        use super::lint_at_once;
        // A runner with 16 GB, two and four threads. Its kernel keeps some of the memory.
        assert_eq!(lint_at_once(2, 15_990, 17), 2);
        assert_eq!(lint_at_once(4, 15_990, 17), 3);
        assert_eq!(lint_at_once(12, 65_536, 17), 4);
        assert_eq!(lint_at_once(12, 65_536, 2), 2);
        assert_eq!(lint_at_once(8, 2_048, 17), 1);
        assert_eq!(lint_at_once(0, 65_536, 0), 1);
    }

    #[test]
    fn lint_starts_with_the_module_that_has_most_source() {
        use super::descriptor_size;
        let dir = std::env::temp_dir().join(format!("tandoor-lint-size-{}", crate::files::unique()));
        crate::files::write(&dir.join("a & b.kt"), b"12345").unwrap();
        crate::files::write(&dir.join("res/values/x.xml"), b"123").unwrap();
        let at = super::escape(&dir.to_string_lossy());
        let xml = format!(r#"<module name=":m"><src test="true" file="{at}/a &amp; b.kt"/><resource dir="{at}/res"/><src file="{at}/gone"/><classpath file="{at}/a &amp; b.kt"/></module>"#);
        assert_eq!(descriptor_size(&xml), 8);
        assert_eq!(descriptor_size("<module"), 0);
        crate::files::remove(&dir).unwrap();
    }

    #[test]
    fn isolated_library_lint_disables_unused_resources_without_affecting_combined_reports() {
        use super::{disabled_checks, inherit_root_policy, Policy, Report};
        use tandoor_xdl::project::{Lint, Module, ModuleKind};

        let disabled = |m: &Module, report: &Report, versioned: bool, root: &Module| {
            let mut policy = Policy::of(m).unwrap();
            if inherit_root_policy(m, report, root) { policy = policy.reported_by(m, root, &Default::default(), &Default::default(), false).unwrap(); }
            disabled_checks(m, report, versioned, &policy)
        };

        let make = |kind: ModuleKind, disable: Vec<String>| Module {
            replace: vec![], path: ":m".into(), dir: "m".into(), file: "m/tandoor.xdl".into(),
            kind, tests: None, fixtures_of: None, preset: None, java: 17, kotlin: Default::default(),
            steps: vec![], processor_options: vec![], dependencies: vec![], sources: vec![], testing: Default::default(),
            lint: Lint { disable, ..Default::default() }, android: None, features: Default::default(),
        };
        let lib = make(ModuleKind::AndroidLibrary, vec!["HardcodedText".into()]);
        assert_eq!(disabled(&lib, &Report::Module, false, &lib), ["HardcodedText", "UnusedResources"]);
        // Does not duplicate when already disabled.
        let lib_dup = make(ModuleKind::AndroidLibrary, vec!["UnusedResources".into()]);
        assert_eq!(disabled(&lib_dup, &Report::Module, false, &lib_dup), ["UnusedResources"]);
        // Combined app reports keep UnusedResources enabled so cross-module resource use is checked.
        let app = make(ModuleKind::AndroidApplication, vec![]);
        assert_eq!(disabled(&app, &Report::Combined, true, &app), ["MissingVersion"]);
        assert_eq!(disabled(&app, &Report::Module, false, &app), Vec::<String>::new());
        let mut consumer = make(ModuleKind::AndroidApplication, vec!["GradleVersion".into(), "MissingPermission".into()]);
        consumer.path = ":consumer".into();
        consumer.lint.check_dependencies = true;
        assert_eq!(disabled(&lib, &Report::Module, false, &consumer),
            ["HardcodedText", "GradleVersion", "MissingPermission", "UnknownIssueId", "UnusedResources"]);
        consumer.lint.check_dependencies = false;
        assert_eq!(disabled(&lib, &Report::Module, false, &consumer), ["HardcodedText", "UnusedResources"]);
        // Test-only reports do not add MissingVersion or UnusedResources.
        assert_eq!(disabled(&lib, &Report::Test, false, &lib), ["HardcodedText"]);
        assert_eq!(disabled(&app, &Report::Test, true, &app), Vec::<String>::new());
    }

    #[test]
    fn mixed_module_lint_plan_partitions_compatible_and_incompatible_libraries() {
        use super::{plan_lint, LintPlan};
        use tandoor_xdl::project::{Lint, Module, ModuleKind};
        use std::collections::{BTreeMap, BTreeSet};
        use std::path::PathBuf;

        let root = std::env::temp_dir().join(crate::files::unique());
        std::fs::create_dir_all(&root).unwrap();
        let make = |path: &str, kind: ModuleKind, lint: Lint| Module {
            replace: vec![], path: path.into(), dir: path.trim_start_matches(':').into(),
            file: format!("{}/tandoor.xdl", path.trim_start_matches(':')), kind, tests: None, fixtures_of: None, preset: None,
            java: 17, kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: vec![],
            sources: vec![], testing: Default::default(), lint, android: None, features: Default::default(),
        };

        // App enables xmlReport and disables [A, B]; :compat leaves xmlReport false and disables [B, A].
        // :baselined has its own baseline; :custom has its own rule jar; :strict enables warningsAsErrors;
        // :sarif requests sarifReport that :app did not enable; :xmlcfg has its own lint.xml.
        let app = make(":app", ModuleKind::AndroidApplication, Lint {
            check_dependencies: true, xml_report: true, disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        let compat = make(":compat", ModuleKind::AndroidLibrary, Lint {
            disable: vec!["B".into(), "A".into(), "A".into()], ..Default::default()
        });
        let baselined = make(":baselined", ModuleKind::AndroidLibrary, Lint {
            baseline: Some("baseline.xml".into()), disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        let custom = make(":custom", ModuleKind::AndroidLibrary, Lint {
            disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        let strict = make(":strict", ModuleKind::AndroidLibrary, Lint {
            warnings_as_errors: true, disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        let sarif = make(":sarif", ModuleKind::AndroidLibrary, Lint {
            sarif_report: true, disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        let xmlcfg = make(":xmlcfg", ModuleKind::AndroidLibrary, Lint {
            disable: vec!["A".into(), "B".into()], ..Default::default()
        });
        crate::files::write(&root.join("xmlcfg/lint.xml"), b"<lint/>").unwrap();

        let shared_rule = PathBuf::from("/tmp/shared-rules.jar");
        let extra_rule = PathBuf::from("/tmp/extra-rules.jar");
        let mut checks: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
        for m in [&app, &compat, &baselined, &strict, &sarif, &xmlcfg] {
            checks.insert(m.path.clone(), BTreeSet::from([shared_rule.clone()]));
        }
        checks.insert(":custom".into(), BTreeSet::from([shared_rule.clone(), extra_rule]));

        let targets = vec![&app, &compat, &baselined, &custom, &strict, &sarif, &xmlcfg];
        let plan = plan_lint(&root, &app, &targets, &checks);
        assert_eq!(plan, LintPlan {
            shared: vec![":app".into(), ":compat".into()],
            separate: vec![
                (":baselined".into(), vec!["separate baseline"]),
                (":custom".into(), vec!["different custom lint checks"]),
                (":strict".into(), vec!["different warningsAsErrors"]),
                (":sarif".into(), vec!["module-only report format"]),
                (":xmlcfg".into(), vec!["module lint.xml"]),
            ],
        });

        // If :app itself has a baseline or lint.xml, no library may share its invocation.
        let mut app_with_baseline = app.clone();
        app_with_baseline.lint.baseline = Some("app-baseline.xml".into());
        let plan = plan_lint(&root, &app_with_baseline, &[&app_with_baseline, &compat], &checks);
        assert_eq!(plan, LintPlan {
            shared: vec![":app".into()],
            separate: vec![(":compat".into(), vec!["separate baseline"])],
        });

        let file = root.join("app/app-baseline.xml");
        let xml = r#"<issues format="6" client="gradle" dependencies="true">
            <issue id="UnsafeOptInUsageError" message="must opt in"><location file="src/OnlyHere.kt"/></issue>
            <issue id="MissingClass" errorLine1="exact component"><location file="src/AndroidManifest.xml"/></issue>
            <issue id="SharedPath"><location file="src/AndroidManifest.xml"/></issue>
            <issue id="SharedText" errorLine1="shared"><location file="src/AndroidManifest.xml"/></issue>
            <issue id="WrongModule"><location file="src/Other.kt"/></issue>
            <issue id="ManySame"><location file="src/OnlyHere.kt" line="1"/><location file="src/AndroidManifest.xml" line="2"/></issue>
            <issue id="ManySibling"><location file="../compat/src/OnlyHere.kt" line="1"/><location file="../compat/src/AndroidManifest.xml" line="2"/></issue>
            <issue id="ManyCross"><location file="../compat/src/OnlyHere.kt"/><location file="../strict/src/AndroidManifest.xml"/></issue>
            <issue id="Many"><location file="src/OnlyHere.kt"/><location file="src/Other.kt"/></issue>
            <issue id="Traversal"><location file="src/../src/OnlyHere.kt"/></issue>
            <issue id="Sibling"><location file="../compat/src/AndroidManifest.xml" line="2"/></issue>
            <issue id="TooFar"><location file="../../compat/src/OnlyHere.kt"/></issue>
            <issue id="Indirect"><location file="../strict/../compat/src/OnlyHere.kt"/></issue>
            <issue id="ExplicitBaseline"><location file="../baselined/src/Other.kt"/></issue>
            <issue id="Script" errorLine1="unique call"><location file="build.gradle.kts"/></issue>
            <issue id="AmbiguousScript" errorLine1="common"><location file="build.gradle.kts"/></issue>
            <issue id="UnknownScript"><location file="build.gradle.kts"/></issue>
        </issues>"#;
        crate::files::write(&file, xml.as_bytes()).unwrap();
        crate::files::write(&root.join("compat/src/OnlyHere.kt"), b"").unwrap();
        crate::files::write(&root.join("compat/src/AndroidManifest.xml"), b"shared\nexact component").unwrap();
        crate::files::write(&root.join("strict/src/AndroidManifest.xml"), b"shared").unwrap();
        crate::files::write(&root.join("compat/build.gradle.kts"), b"common\nunique call").unwrap();
        crate::files::write(&root.join("strict/build.gradle.kts"), b"common").unwrap();
        crate::files::write(&root.join("baselined/src/Other.kt"), b"").unwrap();
        let projected = super::dependency_baselines(&root, &app_with_baseline, &targets).unwrap();
        assert_eq!(projected.len(), 1);
        let doc = roxmltree::Document::parse(&projected[":compat"]).unwrap();
        let ids: Vec<_> = doc.descendants().filter_map(|n| n.attribute("id")).collect();
        assert_eq!(ids, ["UnsafeOptInUsageError", "MissingClass", "ManySame", "ManySibling", "Sibling", "Script"]);
        let sibling = doc.descendants().find(|n| n.attribute("id") == Some("Sibling")).unwrap();
        let location = sibling.first_element_child().unwrap();
        assert_eq!(location.attribute("file"), Some("src/AndroidManifest.xml"));
        assert_eq!(location.attribute("line"), Some("2"));
        let many_sibling = doc.descendants().find(|n| n.attribute("id") == Some("ManySibling")).unwrap();
        let many_files: Vec<_> = many_sibling.children().filter_map(|n| n.attribute("file")).collect();
        assert_eq!(many_files, ["src/OnlyHere.kt", "src/AndroidManifest.xml"]);
        crate::files::write(&file, xml.replace("true", "false").as_bytes()).unwrap();
        assert!(super::dependency_baselines(&root, &app_with_baseline, &targets).unwrap().is_empty());

        crate::files::write(&root.join("app/lint.xml"), b"<lint/>").unwrap();
        let plan = plan_lint(&root, &app, &[&app, &compat], &checks);
        assert_eq!(plan, LintPlan {
            shared: vec![":app".into()],
            separate: vec![(":compat".into(), vec!["module lint.xml"])],
        });

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn linked_deps_bridges_over_isolated_intermediate_modules() {
        use crate::{engine::Engine, files::Store, lock::Lock};
        use tandoor_xdl::project::{Bucket, Dependency, Module, ModuleKind, On, Place, Project, Scope, Variant};
        use std::{collections::BTreeSet, sync::Arc};

        let root = std::env::temp_dir().join(crate::files::unique());
        std::fs::create_dir_all(&root).unwrap();
        let dep = |target: &str| Dependency {
            source_set: None, scope: Scope::Main, bucket: Bucket::Implementation, only: None,
            on: On::Module(target.into()), test_fixtures: false, exclude: vec![], transitive: true, artifact: None,
            from: Place { file: Arc::from("tandoor.xdl"), line: 1, order: (0, 0) }, via: None,
        };
        let make = |path: &str, kind: ModuleKind, deps: Vec<Dependency>| Module {
            replace: vec![], path: path.into(), dir: path.trim_start_matches(':').into(),
            file: format!("{}/tandoor.xdl", path.trim_start_matches(':')), kind, tests: None, fixtures_of: None, preset: None,
            java: 17, kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: deps,
            sources: vec![], testing: Default::default(), lint: Default::default(), android: None, features: Default::default(),
        };
        let mut modules = vec![
            make(":app", ModuleKind::AndroidApplication, vec![dep(":mid")]),
            make(":mid", ModuleKind::AndroidLibrary, vec![dep(":leaf")]),
            make(":leaf", ModuleKind::AndroidLibrary, vec![]),
        ];
        modules.sort_by(|a, b| a.path.cmp(&b.path));
        let p = Project { root: root.clone(), kotlin_version: "2.3.0".into(), modules, ..Default::default() };
        let v = Variant { name: "debug".into(), flavors: vec![], build_type: "debug".into() };
        let e = Engine::open(p, Lock::default(), v, ":app", Arc::new(Store::open())).unwrap();
        let app = e.module(":app").unwrap();
        let mid = e.module(":mid").unwrap();

        // When all three are linked, direct edges are preserved.
        let all = BTreeSet::from([":app", ":mid", ":leaf"]);
        assert_eq!(e.linked_deps(app, &all), BTreeSet::from([":mid".to_string()]));
        assert_eq!(e.linked_deps(mid, &all), BTreeSet::from([":leaf".to_string()]));

        // When :mid is split out into a separate report, :app bridges directly to :leaf.
        let bridged = BTreeSet::from([":app", ":leaf"]);
        assert_eq!(e.linked_deps(app, &bridged), BTreeSet::from([":leaf".to_string()]));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dependency_policy_matches_what_agp_reports_under_check_dependencies() {
        use super::{incompatibility, Policy};
        use tandoor_xdl::project::{Lint, Module, ModuleKind};
        use std::collections::BTreeSet;

        let make = |path: &str, kind: ModuleKind, lint: Lint| Module {
            replace: vec![], path: path.into(), dir: path.trim_start_matches(':').into(),
            file: format!("{}/tandoor.xdl", path.trim_start_matches(':')), kind, tests: None, fixtures_of: None, preset: None,
            java: 17, kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: vec![],
            sources: vec![], testing: Default::default(), lint, android: None, features: Default::default(),
        };
        let ids = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let try_with = |own: Lint, theirs: Lint, xml: &str, config: bool| {
            let lib = make(":lib", ModuleKind::AndroidLibrary, own);
            let app = make(":app", ModuleKind::AndroidApplication, Lint { check_dependencies: true, ..theirs });
            Policy::of(&lib).unwrap().reported_by(&lib, &app, &ids(xml).into_iter().collect(), &Default::default(), config)
        };
        let with = |own, theirs| try_with(own, theirs, "", false).unwrap();
        let none = Lint::default;

        // The app hides and reclassifies findings, but never starts a check.
        let p = with(none(), Lint { enable: ids("X"), check_all_warnings: true, disable: ids("D"), ..none() });
        assert_eq!(p, Policy { disable: ids("D UnknownIssueId"), ..Default::default() });
        // A check enabled by the library alone stays hidden.
        for (own, theirs, enable, all) in [("X", "", "", false), ("X", "X Y", "X", false), ("X", "", "X", true)] {
            let p = with(Lint { enable: ids(own), ..none() }, Lint { enable: ids(theirs), check_all_warnings: all, ..none() });
            assert_eq!((p.enable, p.check_all_warnings), (ids(enable), false));
        }
        let p = with(Lint { check_all_warnings: true, ..none() }, Lint { enable: ids("X"), ..none() });
        assert_eq!((p.enable, p.check_all_warnings), (ids("X"), false));
        let p = with(Lint { error: ids("D E"), enable: ids("D"), disable: ids("O"), ..none() },
            Lint { disable: ids("D"), warning: ids("E"), fatal: ids("O"), ..none() });
        assert_eq!((p.disable, p.enable, p.severity), (ids("O D UnknownIssueId"), vec![], [vec![], vec![], ids("E"), vec![]]));
        // In one module an explicit severity wins over disable.
        assert_eq!(with(none(), Lint { disable: ids("D"), error: ids("D"), ..none() }).disable, ids("UnknownIssueId"));
        // Both sides limit the checks.
        let only = |s: &str| Lint { check_only: ids(s), ..none() };
        for (own, theirs, both) in [("", "A", "A"), ("A", "", "A"), ("A B", "B", "B"), ("A", "B A", "A")] {
            assert_eq!(with(only(own), only(theirs)).check_only, ids(both));
        }
        assert!(try_with(only("A"), only("B"), "", false).is_err());
        // The app alone decides if errors fail its report.
        assert!(!with(Lint { allow_errors: true, ..none() }, none()).allow_errors);
        assert!(with(none(), Lint { allow_errors: true, ..none() }).allow_errors);
        // ignoreWarnings goes by the severity the app sees.
        let p = with(Lint { error: ids("E"), warning: ids("W"), warnings_as_errors: true, ..none() }, Lint { ignore_warnings: true, ..none() });
        assert_eq!((p.warnings_as_errors, p.ignore_warnings, p.severity), (false, true, [vec![], vec![], ids("W"), vec![]]));
        assert!(with(none(), Lint { warnings_as_errors: true, ..none() }).warnings_as_errors);
        // A library's own lint.xml keeps its severity, but the app can hide the check.
        let p = try_with(none(), Lint { disable: ids("D X"), error: ids("E Y"), ..none() }, "X Y", false).unwrap();
        assert_eq!((p.disable, p.severity), (ids("D X UnknownIssueId"), [vec![], ids("E"), vec![], vec![]]));
        // One SDK invocation cannot express these.
        let lib = make(":lib", ModuleKind::AndroidLibrary, none());
        for theirs in [Lint { disable: ids("C"), ..none() }, Lint { error: ids("C"), ..none() }] {
            let app = make(":app", ModuleKind::AndroidApplication, theirs);
            assert!(Policy::of(&lib).unwrap().reported_by(&lib, &app, &BTreeSet::new(), &ids("C").into_iter().collect(), false).is_err());
        }
        assert!(try_with(none(), Lint { error: ids("D"), ..none() }, "all", false).is_err());
        assert!(try_with(Lint { error: ids("E"), ..none() }, none(), "", true).is_err());
        assert!(try_with(Lint { lint_config: Some("l.xml".into()), ..none() }, none(), "", true).is_err());
        assert!(try_with(Lint { warnings_as_errors: true, ..none() }, Lint { warning: ids("W"), ..none() }, "", false).is_err());
        assert!(Policy::of(&make(":lib", ModuleKind::AndroidLibrary, Lint { error: ids("E"), fatal: ids("E"), ..none() })).is_err());

        let app = make(":app", ModuleKind::AndroidApplication, Lint { error: ids("E"), lint_config: Some("r.xml".into()), ..none() });
        let lib = make(":lib", ModuleKind::AndroidLibrary, none());
        assert_eq!(incompatibility(&app, &lib, false, false, &BTreeSet::new(), &BTreeSet::new()), ["module lint.xml", "different lint policy"]);
    }

    #[test]
    fn lint_xml_names_only_the_checks_it_classifies() {
        let file = std::env::temp_dir().join(crate::files::unique()).join("lint.xml");
        assert!(super::configured_checks(&file).unwrap().is_empty());
        crate::files::write(&file, br#"<lint><issue id="A, B" severity="error"/><issue id="C"><ignore path="x"/></issue></lint>"#).unwrap();
        assert_eq!(super::configured_checks(&file).unwrap().into_iter().collect::<Vec<_>>(), ["A", "B"]);
        crate::files::write(&file, b"<lint>").unwrap();
        assert!(super::configured_checks(&file).is_err());
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn registries_align_only_across_names_of_one_artifact() {
        let resolved = [("g:a", "a.jar"), ("g:b-android", "b.jar")].map(|(k, v)| (k.to_owned(), v.into())).into();
        let twin = |id: &str| super::resolved_twin(&resolved, id).and_then(|p| p.to_str());
        assert_eq!([twin("g:a"), twin("g:a-android"), twin("g:b"), twin("g:c"), twin("h:a")],
            [Some("a.jar"), Some("a.jar"), Some("b.jar"), None, None]);
    }
}
