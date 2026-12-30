//! Android instrumentation tests: application `src/androidTest`, self-instrumenting
//! library `src/androidTest`, and standalone `com.android.test` modules, with local,
//! Maven, and project helper APKs.
use crate::{engine::{Engine, Res}, files, lock::{key, Lock}, server::Out, How};
use tandoor_xdl::project::{Bucket, Features, Module, ModuleKind, On, Project, Scope, Variant};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, process::Command, sync::Arc};

mod batch;
mod profiles;

/// Synthetic `@androidTest` module of an application or library.
pub fn target(m: &Module) -> Option<&str> {
    if m.kind != ModuleKind::AndroidApplication { return None; }
    m.android.as_ref()?.tested_app.as_deref()
}

/// True for any instrumentation APK: synthetic `@androidTest` or standalone `androidTest`.
pub fn is_instrumented(m: &Module) -> bool {
    m.kind == ModuleKind::AndroidTest || target(m).is_some()
}

/// Package name targeted by `<instrumentation android:targetPackage="..."/>`.
/// Self-instrumenting modules (library tests and standalone `selfInstrumenting`)
/// target their own APK; other tests target their tested application's package.
pub fn target_package(e: &Engine, m: &Module) -> Res<String> {
    let a = e.a(m)?;
    if a.self_instrumenting { return Ok(e.app_id(m)?.0); }
    let tested = a.tested_app.as_deref().ok_or("instrumentation module has no tested app")?;
    Ok(e.app_id(e.module(tested)?)?.0)
}

pub fn runner(m: &Module) -> Res<&str> {
    let name = m.testing.runner.as_deref().ok_or("set testing.device.runner and include its library in testDependencies.device")?;
    if !valid_name(name) { return Err("invalid instrumentation runner".into()); }
    Ok(name)
}

fn is_orchestrator(l: &tandoor_xdl::catalog::Library) -> bool {
    l.group == "androidx.test" && l.name == "orchestrator"
}

// ShellMain runs with the device shell's privileges. Only run reviewed
// Google Maven pairs, even when a custom repository or local cache supplies them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OrchestrationPair {
    orchestrator: (&'static str, &'static str, &'static str, &'static str),
    services: (&'static str, &'static str, &'static str, &'static str),
}

impl OrchestrationPair {
    fn apks(self) -> [(&'static str, &'static str, &'static str, &'static str); 2] {
        [self.orchestrator, self.services]
    }
}

const ORCHESTRATION_PAIRS: [OrchestrationPair; 2] = [
    OrchestrationPair {
        orchestrator: ("androidx.test:orchestrator:1.5.0", "orchestrator-1.5.0.apk", "androidx.test.orchestrator",
            "3c5d4cbbfcf7cc3347022639e66a3cfc233e8b770643f611d12e39463d4c8b88"),
        services: ("androidx.test.services:test-services:1.5.0", "test-services-1.5.0.apk", "androidx.test.services",
            "69893d87f3682a2abf95757bfa57c062a491d34f316cb55dc99a022e9c1dbbbe"),
    },
    OrchestrationPair {
        orchestrator: ("androidx.test:orchestrator:1.6.1", "orchestrator-1.6.1.apk", "androidx.test.orchestrator",
            "0a8aa1f18da0613d863be7be26e2a5c8de2f6892660b86577848a122ff7df6c5"),
        services: ("androidx.test.services:test-services:1.6.0", "test-services-1.6.0.apk", "androidx.test.services",
            "3369693a0d79965888e674f0d05a3474d647ff46c4a62a5c8ea410a0126a20bf"),
    },
];

fn pair_for_orchestrator(coord: &str) -> Option<OrchestrationPair> {
    ORCHESTRATION_PAIRS.into_iter().find(|p| p.orchestrator.0 == coord)
}

fn supported_orchestrators() -> String {
    ORCHESTRATION_PAIRS.iter().map(|p| p.orchestrator.0).collect::<Vec<_>>().join(" or ")
}

fn supported_services() -> String {
    ORCHESTRATION_PAIRS.iter().map(|p| p.services.0).collect::<Vec<_>>().join(" or ")
}

pub(crate) fn declares_orchestrator(m: &Module) -> bool {
    m.testing.helpers.iter().any(|h| matches!(h, On::Library(l) if is_orchestrator(l)))
}

pub(crate) fn check_helper_versions(m: &Module) -> Res {
    let mut selected: Option<OrchestrationPair> = None;
    for h in &m.testing.helpers {
        let On::Library(l) = h else { continue };
        if is_orchestrator(l) {
            let coord = l.to_string();
            let pair = pair_for_orchestrator(&coord)
                .ok_or_else(|| format!("Android Test Orchestrator requires {}", supported_orchestrators()))?;
            if selected.is_some_and(|prev| prev != pair) {
                return Err(format!("Android Test Orchestrator requires a single consistent version ({})", supported_orchestrators()));
            }
            selected = Some(pair);
        }
    }
    for h in &m.testing.helpers {
        let On::Library(l) = h else { continue };
        if l.group == "androidx.test.services" && l.name == "test-services" {
            let coord = l.to_string();
            if let Some(pair) = selected {
                if coord != pair.services.0 {
                    return Err(format!("Android Test Orchestrator {} requires {}", pair.orchestrator.0, pair.services.0));
                }
            } else if !ORCHESTRATION_PAIRS.iter().any(|p| p.services.0 == coord) {
                return Err(format!("Android Test Orchestrator requires {}", supported_services()));
            }
        }
    }
    Ok(())
}

fn check_execution(enabled: bool, kind: ModuleKind, test: &Module) -> Res {
    let mut declared = test.testing.helpers.iter().filter_map(|h| match h {
        On::Library(l) if is_orchestrator(l) => Some(l),
        _ => None,
    });
    let helper = declared.next();
    if !enabled {
        if helper.is_some() {
            return Err("Android Test Orchestrator is declared. Use device-test --orchestrator for isolated execution or remove the helper".into());
        }
        return Ok(());
    }
    if kind != ModuleKind::AndroidApplication || runner(test)? != "androidx.test.runner.AndroidJUnitRunner" {
        return Err("--orchestrator requires application androidTest with androidx.test.runner.AndroidJUnitRunner".into());
    }
    if helper.is_none() || declared.next().is_some() {
        return Err(format!("--orchestrator requires exactly one {} in testing.device.helpers", supported_orchestrators()));
    }
    check_helper_versions(test)?;
    for (key, _) in &test.testing.runner_arguments {
        if matches!(key.as_str(), "targetInstrumentation" | "isolated" | "orchestratorInstrumentationArgs" | "listTestsForOrchestrator"
            | "orchestratorService" | "orchestratorDebug" | "debugOrchestrator" | "log" | "debug" | "count"
            | "coverage" | "coverageFile" | "coverageFilePath" | "coveragePath") {
            return Err(format!("--orchestrator does not support runner argument {key}"));
        }
    }
    Ok(())
}

fn check_orchestration_lock(lock: &Lock, helpers: &[String], enabled: bool) -> Res<Option<OrchestrationPair>> {
    let mut orch_matches = helpers.iter().filter(|id| id.strip_prefix("androidx.test:orchestrator").is_some_and(|rest| rest.starts_with(':')));
    if !enabled {
        if orch_matches.next().is_some() {
            return Err("unexpected Android Test Orchestrator in locked helpers. Declare it directly and use --orchestrator".into());
        }
        return Ok(None);
    }
    let Some(orch_id) = orch_matches.next() else {
        return Err(format!("--orchestrator requires exactly one verified {} APK in this variant's locked helpers", supported_orchestrators()));
    };
    if orch_matches.next().is_some() {
        return Err(format!("--orchestrator requires exactly one verified {} APK in this variant's locked helpers", supported_orchestrators()));
    }
    let pair = pair_for_orchestrator(orch_id)
        .ok_or_else(|| format!("--orchestrator requires exactly one verified {} APK in this variant's locked helpers", supported_orchestrators()))?;
    for (coord, file, _, digest) in pair.apks() {
        let prefix = coord.rsplit_once(':').unwrap().0;
        let mut matches = helpers.iter().filter(|id| id.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(':')));
        if matches.next().is_none_or(|id| id != coord) || matches.next().is_some()
            || !matches!(lock.libraries.get(coord).map(Vec::as_slice), Some([e]) if e.file == file && e.sum == digest) {
            return Err(format!("--orchestrator requires exactly one verified {coord} APK in this variant's locked helpers"));
        }
    }
    Ok(Some(pair))
}

/// Use the same runner and lock checks at import and execution, including
/// flavor overrides. Verify Gradle's resolved pair independently of our lock.
pub(crate) fn check_import(m: &Module, variant: &str, lock: &Lock, apks: &serde_json::Value) -> Res {
    let v = m.variants().into_iter().find(|v| v.name == variant).ok_or("missing Orchestrator variant")?;
    check_execution(true, m.kind, &tests(m, &v)?)?;
    let helpers = lock.list(&key("helpers", &format!("{}@androidTest", m.path), variant));
    let pair = check_orchestration_lock(lock, helpers, true)?
        .ok_or_else(|| format!("missing verified {} APK", supported_orchestrators()))?;
    for (coord, file, _, digest) in pair.apks() {
        let prefix = coord.rsplit_once(':').unwrap().0;
        let mut entries = apks.as_array().into_iter().flatten().filter(|a|
            a["lib"].as_str().and_then(|id| id.rsplit_once(':')).is_some_and(|(name, _)| name == prefix));
        if entries.next().is_none_or(|a| a["lib"] != coord || a["file"] != file || a["sha256"] != digest)
            || entries.next().is_some() {
            return Err(format!("Gradle did not supply exactly one verified {coord} APK"));
        }
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    name.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')))
}

pub fn manifest(package: &str, runner: &str) -> Res<String> {
    if !valid_name(package) || !valid_name(runner) { return Err("invalid instrumentation target or runner".into()); }
    Ok(format!(r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application android:debuggable="true" android:testOnly="true"/>
    <instrumentation android:name="{runner}" android:targetPackage="{package}"/>
</manifest>
"#))
}

// adb shell joins its arguments with spaces before passing them to the
// device shell. Quote each token, including embedded apostrophes.
fn shell_word(value: &str) -> Res<String> {
    if value.contains('\0') { return Err("invalid NUL in instrumentation argument".into()); }
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

fn instrument_args<'a>(component: &'a str, extras: &'a [(String, String)], selector: Option<&'a str>,
                       animations_disabled: bool, orchestrate: bool) -> Vec<&'a str> {
    let mut args = vec!["shell"];
    if orchestrate {
        args.extend(["CLASSPATH=$(pm path androidx.test.services)", "app_process", "/",
            "androidx.test.services.shellexecutor.ShellMain"]);
    }
    args.extend(["am", "instrument", "-w", "-r"]);
    if animations_disabled { args.push("--no-window-animation"); }
    for (key, value) in extras { args.extend(["-e", key, value]); }
    if let Some(selector) = selector { args.extend(["-e", "class", selector]); }
    if orchestrate {
        args.extend(["-e", "targetInstrumentation", component, "-e", "isolated", "true",
            "androidx.test.orchestrator/.AndroidTestOrchestrator"]);
    } else {
        args.push(component);
    }
    args
}

fn install_queryable(adb: &crate::device::Adb, apk: &Path) -> Res {
    let file = apk.to_str().ok_or("APK path is not UTF-8")?;
    let log = adb.run(&["install", "--force-queryable", "-r", "-t", file], "install")?;
    if !log.lines().any(|line| line.trim() == "Success") {
        return Err(format!("adb did not install {file}: {}", log.trim()));
    }
    Ok(())
}

/// Select the variant of a related Android module (tested app or project helper)
/// corresponding to `owner`'s variant `owner_v`, refusing unresolved flavor gaps.
pub fn select_variant(p: &Project, owner: &str, owner_v: &Variant, related: &Module) -> Res<Variant> {
    let chosen = crate::compile::variant_of(p, owner, owner_v, related);
    let available = related.variants();
    if available.iter().any(|v| v.name == chosen.name) {
        return Ok(chosen);
    }
    let names: Vec<&str> = available.iter().map(|v| v.name.as_str()).collect();
    Err(format!("{owner}: cannot select variant {} of {} (available: {}). Set missingDimensions or buildTypes.fallbacks",
        chosen.name, related.path, names.join(", ")))
}

fn tests(m: &Module, variant: &Variant) -> Res<Module> {
    let mut t = m.clone();
    t.path.push_str("@androidTest");
    if let Some(k) = &mut t.kotlin.kmp { k.use_device_test_hierarchy(); }
    let is_lib = m.kind == ModuleKind::AndroidLibrary;
    t.kind = ModuleKind::AndroidApplication;
    let a = t.android.as_mut().ok_or("device tests need an Android module")?;
    a.tested_app = Some(m.path.clone());
    a.self_instrumenting = is_lib;
    if is_lib {
        // Libraries omit defaultConfig.targetSdk on modern AGP; fall back to
        // testing.targetSdk, then compileSdk so Android 14+ accepts the APK.
        a.target_sdk = m.testing.target_sdk.or(a.target_sdk).or(Some(a.compile_sdk));
    }
    t.testing = a.device_for(variant, &m.testing);
    let namespace = t.testing.test_namespace.clone().unwrap_or_else(|| format!("{}.test", a.namespace));
    if namespace == a.namespace || !valid_name(&namespace) { return Err("invalid or conflicting test namespace".into()); }
    // Generate the enabled BuildConfig with the same variant fields in the
    // test namespace. Engine::app_id supplies the test ID and omits versions.
    a.namespace = namespace;
    t.kotlin.module_name = Some(format!("{}_androidTest", crate::compile::name(m)));
    t.dependencies.retain(|d| d.scope == Scope::Device);
    t.features = Features { compose: m.features.compose.clone(), kotlin_serialization: m.features.kotlin_serialization,
        parcelize: m.features.parcelize, metro: m.features.metro.clone(),
        compiler_plugins: m.features.compiler_plugins.clone(), ..Default::default() };
    Ok(t)
}

pub fn in_lock(p: &Project, lock: &Lock, module: &str, variant: &str) -> bool {
    let Some(m) = p.module(module) else { return false };
    let Some(v) = m.variants().into_iter().find(|v| v.name == variant) else { return false };
    let test_path = match m.kind {
        ModuleKind::AndroidApplication => {
            if !lock.apps().contains(&(module.into(), variant.into())) { return false; }
            let test = format!("{module}@androidTest");
            if lock.list(&key("compile", &test, variant)).first().is_none_or(|n| n != module) { return false; }
            test
        }
        ModuleKind::AndroidLibrary => {
            let test = format!("{module}@androidTest");
            if !lock.list(&key("compile", &test, variant)).iter().any(|n| n == module)
                || !lock.list(&key("runtime", &test, variant)).iter().any(|n| n == module) {
                return false;
            }
            test
        }
        ModuleKind::AndroidTest => {
            let Some(tested) = m.android.as_ref().and_then(|a| a.tested_app.as_deref()) else { return false };
            let Some(app) = p.module(tested) else { return false };
            let Ok(app_v) = select_variant(p, module, &v, app) else { return false };
            if !lock.apps().contains(&(tested.into(), app_v.name)) { return false; }
            if !lock.lists.contains_key(&key("runtime", module, variant)) { return false; }
            module.to_string()
        }
        ModuleKind::JvmLibrary => return false,
    };
    if m.testing.helpers.iter().any(|h| matches!(h, On::Library(_)))
        && lock.list(&key("helpers", &test_path, variant)).is_empty() {
        return false;
    }
    for helper in &m.testing.helpers {
        if let On::Module(h) = helper {
            let Some(hm) = p.module(h) else { return false };
            let Ok(hv) = select_variant(p, module, &v, hm) else { return false };
            if !lock.apps().contains(&(h.clone(), hv.name)) { return false; }
        }
    }
    true
}

/// Device-test targets already present in `lock` that still exist in `p`.
pub fn locked_targets(lock: &Lock, p: &Project) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for k in lock.lists.keys() {
        let parts: Vec<&str> = k.split(' ').collect();
        if parts.len() != 3 { continue; }
        if parts[0] == "compile" {
            if let Some(base) = parts[1].strip_suffix("@androidTest") {
                if p.module(base).is_some_and(|m| m.variants().iter().any(|v| v.name == parts[2])) {
                    out.insert((base.into(), parts[2].into()));
                }
            }
        } else if parts[0] == "runtime" && !parts[1].contains('@') {
            if p.module(parts[1]).is_some_and(|m| m.kind == ModuleKind::AndroidTest && m.variants().iter().any(|v| v.name == parts[2])) {
                out.insert((parts[1].into(), parts[2].into()));
            }
        }
    }
    out
}

/// Do not put a second copy of a target class, resource or manifest in the test APK.
pub fn split(lock: &mut Lock, app: &str, variant: &str) -> Res {
    let test = format!("{app}@androidTest");
    strip_target_runtime(lock, &test, variant, app, variant)?;
    let mut compile = vec![app.to_string()];
    let mut seen = BTreeSet::from([app.to_string()]);
    // The test compiler resolves the target dependencies together with the
    // runner. Prepending the target graph would reintroduce older versions.
    for n in lock.list(&key("compile", &test, variant)).iter()
        .chain(lock.list(&key("compile", app, variant)).iter().filter(|n| n.starts_with("./"))) {
        if seen.insert(n.clone()) { compile.push(n.clone()); }
    }
    lock.lists.insert(key("compile", &test, variant), compile);
    Ok(())
}

/// Non-self-instrumenting standalone `com.android.test` modules share the target
/// app's ClassLoader at runtime and must not package duplicate or conflicting copies.
pub fn split_standalone(lock: &mut Lock, test: &str, test_variant: &str, app: &str, app_variant: &str) -> Res {
    strip_target_runtime(lock, test, test_variant, app, app_variant)
}

fn strip_target_runtime(lock: &mut Lock, test: &str, test_variant: &str, app: &str, app_variant: &str) -> Res {
    let runtime = lock.list(&key("runtime", app, app_variant));
    let mut supplied = runtime.iter().cloned().collect::<BTreeSet<_>>();
    supplied.insert(app.into());
    let id = |n: &str| n.split_once(':').and_then(|(group, tail)| {
        let (name, _) = tail.split_once(':')?;
        Some(format!("{group}:{name}"))
    });
    let coordinates: BTreeSet<_> = runtime.iter().filter(|n| !n.starts_with([':', '.'])).filter_map(|n| id(n)).collect();
    for n in lock.list(&key("runtime", test, test_variant)) {
        if !supplied.contains(n) && !n.starts_with([':', '.']) && id(n).is_some_and(|x| coordinates.contains(&x)) {
            return Err(format!("{test}: device tests select {n} but {app} packages another version. Align the dependencies"));
        }
    }
    for kind in ["runtime", "manifests"] {
        if let Some(list) = lock.lists.get_mut(&key(kind, test, test_variant)) { list.retain(|n| !supplied.contains(n)); }
    }
    Ok(())
}

/// Library instrumentation APKs are self-instrumenting and package the library itself
/// alongside all of its runtime dependencies, manifests and resources.
pub fn prepare_library(lock: &mut Lock, lib: &str, variant: &str) -> Res {
    let test = format!("{lib}@androidTest");
    for kind in ["compile", "runtime", "manifests"] {
        let k = key(kind, &test, variant);
        let existing = lock.list(&k);
        if kind != "compile" && existing.iter().any(|n| n == lib) { continue; }
        let mut items = vec![lib.to_string()];
        let mut seen = BTreeSet::from([lib.to_string()]);
        for n in existing {
            if seen.insert(n.clone()) { items.push(n.clone()); }
        }
        lock.lists.insert(k, items);
    }
    Ok(())
}

// Inspect the whole list before changing the device. An install with -r could
// otherwise silently replace the target, runner, or an earlier helper.
fn check_helpers(aapt: &Path, helpers: &[PathBuf], app: Option<&str>, test: &str, privileged: &BTreeMap<PathBuf, &str>) -> Res {
    let mut packages = BTreeSet::new();
    for apk in helpers {
        let result = Command::new(aapt).args(["dump", "packagename"]).arg(apk).output().map_err(files::err(aapt))?;
        let package = String::from_utf8_lossy(&result.stdout).trim().to_owned();
        if !result.status.success() || !valid_name(&package) {
            return Err(format!("helper APK {}: cannot read APK package name: {}", apk.display(), String::from_utf8_lossy(&result.stderr).trim()));
        }
        if privileged.get(apk).is_some_and(|expected| package != *expected)
            || (package == "androidx.test.orchestrator" && !privileged.contains_key(apk)) {
            return Err(format!("helper APK {}: unexpected Android Test Orchestrator package {package}. Use the locked Maven pair with --orchestrator", apk.display()));
        }
        if app.is_some_and(|a| package == a) || package == test || !packages.insert(package.clone()) {
            return Err(format!("helper APK {}: package {package} conflicts with the app, test APK or another helper", apk.display()));
        }
    }
    Ok(())
}

fn choose_target(p: &Project, module: Option<&str>, how: &How) -> Res<(String, Variant)> {
    let pick_variant = |path: String| -> Res<(String, Variant)> {
        let m = p.module(&path).ok_or_else(|| format!("there is no module {path}"))?;
        let all = m.variants();
        let v = match how.variant.as_ref().or(p.default_variant.as_ref().filter(|d| all.iter().any(|v| v.name == **d))) {
            Some(n) => all.iter().find(|v| v.name == *n)
                .ok_or_else(|| format!("{path} has no variant {n}. There are: {}", all.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", ")))?,
            None => all.first().ok_or_else(|| format!("{path} has no variants"))?,
        };
        Ok((path, v.clone()))
    };
    if let Some(m) = module { return pick_variant(m.to_string()); }
    let apps = crate::solve::apps(p);
    let selected = match &apps[..] {
        [x] => x.to_string(),
        l if l.contains(&":app") => ":app".into(),
        [] => {
            let tests: Vec<&str> = p.modules.iter().filter(|m| m.kind == ModuleKind::AndroidTest).map(|m| m.path.as_str()).collect();
            let libs: Vec<&str> = p.modules.iter().filter(|m| m.kind == ModuleKind::AndroidLibrary && !m.is_synthetic()).map(|m| m.path.as_str()).collect();
            match (&tests[..], &libs[..]) {
                ([x], _) => (*x).to_string(),
                ([], [x]) => (*x).to_string(),
                ([], []) => return Err("this project has no Android module for device-test".into()),
                _ => {
                    let all: Vec<&str> = tests.into_iter().chain(libs).collect();
                    return Err(format!("which module? There are: {}", all.join(", ")));
                }
            }
        }
        _ => return Err(format!("which application? There are: {}", apps.join(", "))),
    };
    pick_variant(selected)
}

fn build_apk(e: &Engine, path: &str) -> Res<PathBuf> {
    e.build(path, false)
        .map(|b| b.file)
        .map_err(|failures| failures.into_iter().map(|(step, msg)| format!("{step}: {msg}")).collect::<Vec<_>>().join("\n"))
}

#[derive(Clone, Copy)]
pub struct ProfileOutput<'a> { pub dest: &'a Path, pub keep_inputs: bool }

pub fn run(root: &Path, modules: &[&str], how: &How, only: &[String], extra_helpers: &[PathBuf], profile: Option<ProfileOutput<'_>>, assemble: bool, orchestrate: bool, out: &Out) -> Res {
    for pattern in only {
        let (class, method) = pattern.split_once('#').map_or((pattern.as_str(), None), |(c,m)| (c, Some(m)));
        if !valid_name(class) || method.is_some_and(|m| !valid_name(m) || m.contains('.')) {
            return Err("--only needs a fully qualified class or Class#method".into());
        }
    }
    let _guard = crate::alone(root, out)?;
    // Keep the project locked until the last module finishes. A failed assembly
    // must never leave a partial JSON result on stdout.
    let mut builds = batch::Builds::new(modules.len() > 1);
    if modules.len() > 1 {
        let requests = modules.iter().map(|m| {
            prepare(root, Some(*m), how, only, extra_helpers, profile, assemble, orchestrate, out, &mut builds)
                .map_err(|error| format!("{m}: {error}"))
        }).collect::<Res<Vec<_>>>()?;
        builds.run()?;
        let reports = requests.into_iter().zip(modules).map(|(request, m)| {
            finish(request, &builds, how, only, profile, assemble, out).map_err(|error| format!("{m}: {error}"))
        }).collect::<Res<Vec<_>>>()?;
        if how.json { out('o', &serde_json::Value::Array(reports).to_string()); }
        return Ok(());
    }
    let request = prepare(root, modules.first().copied(), how, only, extra_helpers, profile, assemble, orchestrate, out, &mut builds)?;
    let report = finish(request, &builds, how, only, profile, assemble, out)?;
    if how.json { out('o', &report.to_string()); }
    if report["ok"] == true { Ok(()) } else { Err(String::new()) }
}

struct Request {
    jobs: std::ops::Range<usize>,
    test_path: String, test_id: String, target_app_id: Option<String>,
    test_apk: PathBuf, target_apk: Option<PathBuf>,
    helpers: Vec<PathBuf>, privileged: BTreeMap<PathBuf, &'static str>, orchestrate: bool,
}

fn prepare(root: &Path, module: Option<&str>, how: &How, only: &[String], extra_helpers: &[PathBuf], profile: Option<ProfileOutput<'_>>, assemble: bool, orchestrate: bool, out: &Out, builds: &mut batch::Builds) -> Res<Request> {
    let first = builds.len();
    let mut p = crate::load(root)?;
    crate::with_referenced_fixtures(&mut p);
    let (name, variant) = choose_target(&p, module, how)?;
    let m = p.module(&name).ok_or("missing target")?;
    if m.kind == ModuleKind::JvmLibrary {
        return Err("device-test needs an Android application, library, or androidTest module".into());
    }
    let kind = m.kind;
    let declared_helpers = m.testing.helpers.clone();
    let module_dir = m.dir.clone();

    let mut tested_standalone: Option<(String, Variant, bool)> = None;
    let test_mod = match kind {
        ModuleKind::AndroidApplication | ModuleKind::AndroidLibrary => {
            if m.dependencies_in(Scope::Device, &variant).any(|d| d.bucket == Bucket::Ksp) {
                return Err("device-test cannot run device-test annotation processors".into());
            }
            tests(m, &variant)?
        }
        ModuleKind::AndroidTest => {
            let a = m.android.as_ref().ok_or("androidTest module needs Android configuration")?;
            let app_path = a.tested_app.clone().ok_or("androidTest module needs `app :projects.<name>`")?;
            let app_mod = p.module(&app_path).ok_or_else(|| format!("tested app {app_path} does not exist"))?;
            if app_mod.kind != ModuleKind::AndroidApplication {
                return Err(format!("tested app {app_path} must be an androidApplication"));
            }
            let app_v = select_variant(&p, &name, &variant, app_mod)?;
            tested_standalone = Some((app_path, app_v, a.self_instrumenting));
            let mut t = m.clone();
            t.testing = a.device_for(&variant, &m.testing);
            t
        }
        ModuleKind::JvmLibrary => unreachable!(),
    };
    runner(&test_mod)?;
    let orchestrate = orchestrate || test_mod.testing.orchestrator;
    check_execution(orchestrate, kind, &test_mod)?;
    if let Some(ProfileOutput { dest, .. }) = profile {
        if !matches!(tested_standalone, Some((_, _, true))) || orchestrate || assemble {
            return Err("--profile-output requires a self-instrumenting androidTest run without Orchestrator".into());
        }
        profiles::validate(dest, only, test_mod.testing.runner_arguments.iter().map(|(k, _)| k.as_str()))?;
    }

    // Validate project helper declarations before locking or building.
    let mut project_helper_variants: BTreeMap<String, Variant> = BTreeMap::new();
    for helper in &declared_helpers {
        match helper {
            On::Module(h) => {
                if h == &name || tested_standalone.as_ref().is_some_and(|(a, _, _)| a == h) {
                    return Err(format!("helper module {h} conflicts with the target or test module"));
                }
                let hm = p.module(h).ok_or_else(|| format!("unknown helper module {h}"))?;
                if hm.kind != ModuleKind::AndroidApplication {
                    return Err(format!("helper module {h} must be an androidApplication"));
                }
                let hv = select_variant(&p, &name, &variant, hm)?;
                project_helper_variants.entry(h.clone()).or_insert(hv);
            }
            _ => {}
        }
    }

    // Validate prebuilt local helper files and command-line --helper-apk files when running on a device.
    let mut local_file_helpers = vec![];
    let mut cli_helpers = extra_helpers.to_vec();
    if !assemble {
        for helper in &declared_helpers {
            if let On::File(file) = helper {
                let path = root.join(&module_dir).join(file);
                if path.extension().is_none_or(|s| s != "apk") || !path.is_file() {
                    return Err(format!("testing.device.helpers or --helper-apk needs an existing .apk file: {}", path.display()));
                }
                local_file_helpers.push(std::path::absolute(&path).map_err(files::err(&path))?);
            }
        }
        for path in &mut cli_helpers {
            if path.extension().is_none_or(|s| s != "apk") || !path.is_file() {
                return Err(format!("testing.device.helpers or --helper-apk needs an existing .apk file: {}", path.display()));
            }
            *path = std::path::absolute(&*path).map_err(files::err(path))?;
        }
    }

    let test_path = test_mod.path.clone();
    let how = How { instrument: BTreeSet::from([(name.clone(), variant.name.clone())]), ..how.clone() };
    let lock = crate::locked(root, &mut p, &name, &variant.name, &how, out)?;
    let helper_key = key("helpers", &test_path, &variant.name);
    let orchestration_pair = check_orchestration_lock(&lock, lock.list(&helper_key), orchestrate)?;
    let notes = crate::moving::warnings(&p, &lock, &variant.name)?;
    let store = Arc::new(files::Store::open());
    let mut all_warnings: BTreeSet<String> = notes.into_iter().collect();

    // Build project helper APKs in their own variant engines so variant_of and desugaring stay isolated.
    let mut built_project_helpers: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (h, hv) in &project_helper_variants {
        let mut hp = crate::load(root)?;
        crate::with_referenced_fixtures(&mut hp);
        let he = builds.open(hp, lock.clone(), hv.clone(), h, store.clone())?;
        let hm = he.module(h)?;
        if he.unsigned(hm) { return Err(format!("helper module {h} needs a signed variant")); }
        if he.min_sdk(hm) < 21 { return Err(format!("helper module {h} needs minSdk 21 or newer")); }
        he.fetch(&[hm], how.offline)?;
        let built = builds.related(he, h, &mut all_warnings)?;
        built_project_helpers.insert(h.clone(), built);
    }

    // Build the tested app APK for a standalone androidTest module.
    let mut target_apk: Option<PathBuf> = None;
    let mut target_app_id: Option<String> = None;
    if let Some((app_path, app_v, self_instrumenting)) = &tested_standalone {
        let mut ap = crate::load(root)?;
        crate::with_referenced_fixtures(&mut ap);
        let ae = builds.open(ap, lock.clone(), app_v.clone(), app_path, store.clone())?;
        let app_mod = ae.module(app_path)?;
        if ae.unsigned(app_mod) { return Err(format!("tested app {app_path} needs a signed variant")); }
        if ae.min_sdk(app_mod) < 21 { return Err(format!("tested app {app_path} needs minSdk 21 or newer")); }
        if !self_instrumenting && (!ae.debuggable(app_mod) || ae.minified(app_mod)?) {
            return Err("device-test needs an unminified, debuggable tested app variant (or selfInstrumenting true)".into());
        }
        ae.fetch(&[app_mod], how.offline)?;
        target_app_id = Some(ae.app_id(app_mod)?.0);
        target_apk = Some(builds.related(ae, app_path, &mut all_warnings)?);
    }

    // Prepare project modules for the main instrumentation engine.
    match kind {
        ModuleKind::AndroidApplication | ModuleKind::AndroidLibrary => {
            if p.module(&test_path).is_some() { return Err(format!("module path {test_path} is reserved for device tests")); }
            p.modules.push(test_mod);
            p.modules.sort_by(|x, y| x.path.cmp(&y.path));
        }
        ModuleKind::AndroidTest => {
            if let Some(slot) = p.modules.iter_mut().find(|x| x.path == name) {
                slot.testing = test_mod.testing;
            }
        }
        ModuleKind::JvmLibrary => unreachable!(),
    }

    let e = builds.open(p, lock, variant, &name, store.clone())?;
    e.notes.lock().unwrap().extend(all_warnings);
    let t = e.module(&test_path)?;
    if kind == ModuleKind::AndroidApplication {
        let app = e.module(&name)?;
        if e.unsigned(app) { return Err("device-test needs a signed application variant".into()); }
        if !e.debuggable(app) || e.minified(app)? || e.min_sdk(app) < 21 {
            return Err("device-test needs an unminified, debuggable variant with minSdk 21 or newer".into());
        }
        target_app_id = Some(e.app_id(app)?.0);
    } else {
        if e.unsigned(t) { return Err("device-test needs a signed test variant".into()); }
        if !e.debuggable(t) || e.minified(t)? || e.min_sdk(t) < 21 {
            return Err("device-test needs an unminified, debuggable variant with minSdk 21 or newer".into());
        }
    }

    if !assemble {
        let results = e.at(&test_path).join("results");
        files::remove(&results.join("TEST-instrumentation.xml"))?;
        files::remove(&results.join("instrumentation.txt"))?;
    }
    if e.written(t).is_empty() {
        return Err(if kind == ModuleKind::AndroidTest {
            format!("{name}: no Java or Kotlin sources for {}", e.v.name)
        } else {
            format!("{name}: no androidTest Java or Kotlin sources for {}", e.v.name)
        });
    }
    let test_id = e.app_id(t)?.0;
    runner(t)?;
    if !valid_name(&test_id) { return Err("invalid test applicationId".into()); }
    if target_app_id.as_deref() == Some(test_id.as_str()) {
        return Err("the test APK must have its own applicationId".into());
    }

    let mut apks = vec![];
    if kind == ModuleKind::AndroidApplication {
        let app = e.module(&name)?;
        e.fetch(&[app, t], how.offline)?;
        target_apk = Some(builds.apk(&e, &name)?);
        apks.push(name);
    } else {
        e.fetch(&[t], how.offline)?;
    }
    let test_apk = builds.apk(&e, &test_path)?;
    apks.push(test_path.clone());

    // Resolve Maven helper APK files from the lock after fetch has ensured they are on disk.
    let mut maven_helper_apks = vec![];
    let mut privileged = BTreeMap::new();
    for coord in e.lock.list(&helper_key) {
        let files = e.lock.files(coord, &store)?;
        if files.is_empty() || !files.iter().all(|f| f.extension().is_some_and(|ext| ext == "apk") && f.is_file()) {
            return Err(format!("helper dependency {coord} did not resolve to an .apk file"));
        }
        if let Some(pair) = orchestration_pair {
            if let Some((_, _, package, digest)) = pair.apks().into_iter().find(|(id, ..)| coord == id) {
                if files::sha256(&files[0])? != digest { return Err(format!("checksum mismatch for {coord}")); }
                privileged.insert(files[0].clone(), package);
            }
        }
        maven_helper_apks.extend(files);
    }

    // Assemble final helper list in declared order (local files when running on a device,
    // Maven APKs at the first library helper, project APKs), followed by --helper-apk.
    let mut helpers = vec![];
    let mut local_iter = local_file_helpers.into_iter();
    let mut added_maven = false;
    for helper in &declared_helpers {
        match helper {
            On::File(_) => {
                if let Some(path) = local_iter.next() { helpers.push(path); }
            }
            On::Library(_) => {
                if !added_maven {
                    helpers.extend(maven_helper_apks.iter().cloned());
                    added_maven = true;
                }
            }
            On::Module(h) => {
                if let Some(path) = built_project_helpers.get(h) { helpers.push(path.clone()); }
            }
            On::Platform(_) => {}
        }
    }
    helpers.extend(cli_helpers);

    builds.push(e, apks);
    Ok(Request { jobs: first..builds.len(), test_path, test_id, target_app_id, test_apk, target_apk,
                 helpers, privileged, orchestrate })
}

fn finish(request: Request, builds: &batch::Builds, how: &How, only: &[String], profile: Option<ProfileOutput<'_>>, assemble: bool, out: &Out) -> Res<serde_json::Value> {
    let Request { jobs, test_path, test_id, target_app_id, test_apk, target_apk, helpers, privileged, orchestrate } = request;
    let e = builds.owner(jobs);
    if !helpers.is_empty() {
        check_helpers(&e.aapt_file()?, &helpers, target_app_id.as_deref(), &test_id, &privileged)?;
    }

    let mut report = serde_json::json!({"ok": true, "testApk": test_apk, "warnings": *e.notes.lock().unwrap()});
    if orchestrate { report["orchestrator"] = true.into(); }
    if let Some(apk) = &target_apk { report["apk"] = serde_json::json!(apk); }
    if !helpers.is_empty() { report["helperApks"] = serde_json::json!(helpers); }
    if !how.json {
        for n in e.notes.lock().unwrap().iter() { out('o', &format!("warning: {n}")); }
        if let Some(apk) = &target_apk { out('o', &apk.display().to_string()); }
        out('o', &test_apk.display().to_string());
    }

    if !assemble {
        let t = e.module(&test_path)?;
        let runner_name = runner(t)?;
        let results = e.at(&test_path).join("results");
        let xml = results.join("TEST-instrumentation.xml");
        let transcript = results.join("instrumentation.txt");
        let mut extras = vec![];
        for (key, source) in &t.testing.runner_arguments {
            if key == "class" && !only.is_empty() { continue; }
            if key.is_empty() { return Err("empty instrumentation argument name".into()); }
            let value = e.p.outside.text(source)?;
            if orchestrate && key == "clearPackageData" && !matches!(value.as_str(), "true" | "false") {
                return Err("--orchestrator requires clearPackageData to be true or false".into());
            }
            extras.push((shell_word(key)?, shell_word(&value)?));
        }
        let adb = e.sdk_root()?.join("platform-tools/adb");
        let adb = crate::device::Adb { path: if adb.is_file() { &adb } else { Path::new("adb") }, serial: how.device.as_deref() };
        let queryable = if orchestrate {
            let api = adb.run(&["shell", "getprop", "ro.build.version.sdk"], "read Android API level")?;
            api.lines().next().unwrap_or_default().trim().parse::<u32>().map_err(|_| "adb returned no Android API level")? >= 30
        } else { false };
        for helper in &helpers {
            let result = if queryable && privileged.contains_key(helper) {
                install_queryable(&adb, helper)
            } else { adb.install(helper, true) };
            result.map_err(|err| format!("helper APK {}: {err}", helper.display()))?;
        }
        if let Some(apk) = &target_apk { adb.install(apk, false)?; }
        adb.install(&test_apk, true)?;
        let selector = (!only.is_empty()).then(|| format!("'{}'", only.join(",")));
        let component = shell_word(&format!("{test_id}/{runner_name}"))?;
        let capture = profile.map(|p| profiles::Capture::start(&adb, p.dest, &test_id, &mut extras, p.keep_inputs)).transpose()?;
        let args = instrument_args(&component, &extras, selector.as_deref(), t.testing.animations_disabled, orchestrate);
        let log = adb.run(&args, "instrument")?;
        files::put(&transcript, log.as_bytes())?;
        let cases = parse(&log).map_err(|e| format!("{e}\nSee {}", transcript.display()))?;
        let failed = cases.iter().filter(|c| matches!(c.status, -1 | -2)).count();
        let skipped = cases.iter().filter(|c| matches!(c.status, -3 | -4)).count();
        let passed = cases.len() - failed - skipped;
        files::put(&xml, junit(&cases, failed, skipped).as_bytes())?;
        if let Some(capture) = capture.filter(|_| failed == 0 && skipped == 0) {
            let saved = capture.finish(&log, &cases, only)
                .map_err(|e| format!("{e}\nSee {}", transcript.display()))?;
            if !how.json {
                for file in &saved { out('o', &format!("{} rules in {}", file.rules, file.path.display())); }
            }
            report["profiles"] = serde_json::json!(saved);
        }
        report["ok"] = (failed == 0 && (profile.is_none() || skipped == 0)).into();
        report["passed"] = passed.into();
        report["failed"] = failed.into();
        report["skipped"] = skipped.into();
        report["xml"] = serde_json::json!(xml);
        report["failures"] = serde_json::json!(cases.iter().filter(|c| matches!(c.status, -1 | -2))
            .map(|c| serde_json::json!({"class": c.class, "name": c.name, "trace": c.trace})).collect::<Vec<_>>());
        if !how.json {
            for c in cases.iter().filter(|c| matches!(c.status, -1 | -2)) { out('e', &format!("{}#{}\n{}", c.class, c.name, c.trace)); }
            out('o', &format!("{passed} passed, {failed} failed, {skipped} skipped\n{}", xml.display()));
        }
    }
    Ok(report)
}

#[derive(Default, Debug)]
struct Case { class: String, name: String, status: i32, trace: String }

fn parse(log: &str) -> Res<Vec<Case>> {
    let mut cases = vec![];
    let mut case = Case::default();
    let (mut stack, mut finished, mut running) = (false, false, false);
    let mut count = None;
    for line in log.lines() {
        if let Some(field) = line.strip_prefix("INSTRUMENTATION_STATUS: ") {
            stack = false;
            if let Some((key, value)) = field.split_once('=') {
                match key {
                    "class" => case.class = value.into(),
                    "test" => case.name = value.into(),
                    "stack" => { stack = true; case.trace = value.into(); }
                    "numtests" => {
                        let n = value.parse::<usize>().map_err(|_| "bad instrumentation test count")?;
                        if count.replace(n).is_some_and(|prev| prev != n) { return Err("instrumentation test count changed".into()); }
                    }
                    "Error" => return Err(format!("instrumentation error: {value}")),
                    _ => {}
                }
            }
        } else if let Some(code) = line.strip_prefix("INSTRUMENTATION_STATUS_CODE: ") {
            stack = false;
            case.status = code.trim().parse().map_err(|_| "invalid instrumentation status")?;
            match case.status {
                1 if !running => running = true,
                2 => {}
                -4..=0 if (running || case.status < 0) && !case.class.is_empty() && !case.name.is_empty() => {
                    running = false;
                    cases.push(std::mem::take(&mut case));
                }
                _ => return Err(format!("unexpected instrumentation status: {line}")),
            }
        } else if let Some(code) = line.strip_prefix("INSTRUMENTATION_CODE: ") {
            finished = code.trim() == "-1";
        } else if line.starts_with("INSTRUMENTATION_FAILED") || line.starts_with("INSTRUMENTATION_RESULT: shortMsg=") {
            return Err(line.into());
        } else if stack {
            case.trace.push('\n');
            case.trace.push_str(line);
        }
    }
    if !finished || running || cases.is_empty() || count.is_some_and(|n| n != cases.len()) {
        return Err(format!("incomplete instrumentation run ({} completed, expected {count:?}):\n{}", cases.len(), log.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")));
    }
    Ok(cases)
}

fn junit(cases: &[Case], failed: usize, skipped: usize) -> String {
    let esc = |s: &str| s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r')).collect::<String>()
        .replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let mut text = format!("<testsuite name=\"instrumentation\" tests=\"{}\" failures=\"{failed}\" skipped=\"{skipped}\">\n", cases.len());
    for c in cases {
        text.push_str(&format!("  <testcase classname=\"{}\" name=\"{}\">", esc(&c.class), esc(&c.name)));
        if matches!(c.status, -1 | -2) { text.push_str(&format!("<failure>{}</failure>", esc(&c.trace))); }
        if matches!(c.status, -3 | -4) { text.push_str("<skipped/>"); }
        text.push_str("</testcase>\n");
    }
    text + "</testsuite>\n"
}

#[cfg(test)]
mod checks {
    use super::*;

    const START: &str = "INSTRUMENTATION_STATUS: class=p.Suite\nINSTRUMENTATION_STATUS: numtests=1\nINSTRUMENTATION_STATUS: test=example\nINSTRUMENTATION_STATUS_CODE: 1\n";
    const END: &str = "INSTRUMENTATION_CODE: -1\n";

    #[test]
    fn status_codes_and_multiline_failures() {
        for code in [-4, -3, -2, -1, 0] {
            let log = format!("{START}INSTRUMENTATION_STATUS: stack=expected <a&b>\n  at p.Suite\nINSTRUMENTATION_STATUS_CODE: {code}\n{END}");
            let cases = parse(&log.replace('\n', "\r\n")).unwrap();
            assert_eq!(cases[0].status, code);
            assert_eq!(cases[0].class, "p.Suite");
            assert_eq!(cases[0].name, "example");
            let xml = junit(&cases, usize::from(matches!(code, -1 | -2)), usize::from(code < -2));
            assert_eq!(xml.contains("<failure>expected &lt;a&amp;b&gt;\n  at p.Suite"), matches!(code, -1 | -2));
            assert_eq!(xml.contains("<skipped/>"), code < -2);
        }
    }

    #[test]
    fn an_aborted_or_empty_run_cannot_pass() {
        let passed = format!("{START}INSTRUMENTATION_STATUS_CODE: 0\n");
        for log in [END.to_string(), format!("{START}{END}"), passed.clone(),
            format!("{passed}INSTRUMENTATION_CODE: 0"), format!("{passed}INSTRUMENTATION_RESULT: shortMsg=Process crashed.\n{END}"),
            format!("{passed}{END}").replace("numtests=1", "numtests=2"), format!("{START}{passed}{END}")] {
            assert!(parse(&log).is_err(), "{log}");
        }
    }

    #[test]
    fn android_test_inherits_metro_options_and_enabled_build_config() {
        let root = std::env::temp_dir().join(format!("tandoor-inst-{}", files::unique()));
        let w = |p: &str, t: &str| files::write(&root.join(p), t.as_bytes()).unwrap();
        w("tandoor.xdl", r#"project {
  name "instrument"
  tools { kotlin "2.4.21" }
  defaults [Android { compileSdk 36, minSdk 24 }]
}
"#);
        w("app/tandoor.xdl", r#"androidApplication {
  applicationId "a.app"
  namespace "a.browser"
  buildConfig [EXAMPLE: true]
  metro { version "1.6.0", options ["interop-include-javax-annotations": "true"] }
}
"#);
        w("lib/tandoor.xdl", r#"androidLibrary { namespace "a.lib" }"#);
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let app = p.module(":app").unwrap();
        let test = tests(app, &app.variants()[0]).unwrap();
        assert!(app.features.metro.is_some());
        assert_eq!(test.features.metro, app.features.metro);
        let android = test.android.unwrap();
        assert_eq!(android.namespace, "a.browser.test");
        assert_eq!(android.build_config.unwrap()[0].name, "EXAMPLE");

        let lib = p.module(":lib").unwrap();
        let plain = tests(lib, &lib.variants()[0]).unwrap();
        assert!(plain.features.metro.is_none());
        assert!(plain.android.unwrap().build_config.is_none());
        files::remove(&root).unwrap();
    }

    #[test]
    fn target_is_compile_only_and_versions_must_match() {
        let mut lock = Lock::default();
        let id = |kind| key(kind, ":app@androidTest", "demoDebug");
        lock.lists.insert(key("runtime", ":app", "demoDebug"), vec![":lib".into(), "g:shared:1".into()]);
        for kind in ["manifests", "runtime", "compile"] {
            lock.lists.insert(id(kind), vec![":lib".into(), "g:shared:1".into(), "g:test:1".into()]);
        }
        split(&mut lock, ":app", "demoDebug").unwrap();
        assert_eq!(lock.list(&id("compile")), [":app", ":lib", "g:shared:1", "g:test:1"]);
        for kind in ["manifests", "runtime"] { assert_eq!(lock.list(&id(kind)), ["g:test:1"]); }
        lock.lists.insert(id("runtime"), vec!["g:shared:2".into()]);
        assert!(split(&mut lock, ":app", "demoDebug").is_err());
    }

    #[test]
    fn standalone_split_strips_target_runtime_without_touching_compile() {
        let mut lock = Lock::default();
        lock.lists.insert(key("runtime", ":app", "demoDebug"), vec![":lib".into(), "g:shared:1".into()]);
        lock.lists.insert(key("compile", ":bench", "debug"), vec![":app".into(), "g:runner:1".into()]);
        for kind in ["runtime", "manifests"] {
            lock.lists.insert(key(kind, ":bench", "debug"), vec![":lib".into(), "g:shared:1".into(), "g:runner:1".into()]);
        }
        split_standalone(&mut lock, ":bench", "debug", ":app", "demoDebug").unwrap();
        assert_eq!(lock.list(&key("compile", ":bench", "debug")), [":app", "g:runner:1"]);
        for kind in ["runtime", "manifests"] {
            assert_eq!(lock.list(&key(kind, ":bench", "debug")), ["g:runner:1"]);
        }
        lock.lists.insert(key("runtime", ":bench", "debug"), vec!["g:shared:2".into()]);
        assert!(split_standalone(&mut lock, ":bench", "debug", ":app", "demoDebug").is_err());
    }

    #[test]
    fn library_device_tests_package_the_library_and_its_dependencies() {
        let mut lock = Lock::default();
        let id = |kind| key(kind, ":lib@androidTest", "debug");
        lock.lists.insert(id("compile"), vec![":common".into(), "g:runner:1".into()]);
        lock.lists.insert(id("runtime"), vec![":common".into(), "g:runner:1".into()]);
        lock.lists.insert(id("manifests"), vec![":common".into(), "g:runner:1".into()]);
        prepare_library(&mut lock, ":lib", "debug").unwrap();
        for kind in ["compile", "runtime", "manifests"] {
            assert_eq!(lock.list(&id(kind)), [":lib", ":common", "g:runner:1"]);
        }
    }

    #[test]
    fn runner_arguments_are_single_shell_words() {
        assert_eq!(shell_word("it's $here").unwrap(), r"'it'\''s $here'");
        assert_eq!(shell_word("").unwrap(), "''");
        assert!(shell_word("a\0b").is_err());
    }

    #[test]
    fn only_component_names_reach_the_device_shell() {
        assert!(valid_name("p.Suite$Nested"));
        for bad in ["", "a.b'", "a..b", "a/b", "a b", "a\nb", "a;echo"] { assert!(!valid_name(bad)); }
    }

    #[test]
    fn orchestrator_helper_is_identified_separately_from_regular_maven_helpers() {
        let orch = tandoor_xdl::catalog::Library::parse("androidx.test:orchestrator:1.5.0").unwrap();
        let services = tandoor_xdl::catalog::Library::parse("androidx.test.services:test-services:1.5.0").unwrap();
        assert!(is_orchestrator(&orch));
        assert!(!is_orchestrator(&services));
    }

    #[test]
    fn orchestrator_needs_both_verified_apks_on_the_selected_helper_path() {
        for pair in ORCHESTRATION_PAIRS {
            let mut lock = Lock::default();
            for (coord, file, _, digest) in pair.apks() {
                lock.libraries.insert(coord.into(), vec![crate::lock::Entry {
                    file: file.into(), sum: digest.into(), from: "google".into(), at: None,
                }]);
            }
            let orch = pair.orchestrator.0;
            let services = pair.services.0;
            let helpers = vec![services.to_string(), "g:other:1".into(), orch.into()];
            assert_eq!(check_orchestration_lock(&lock, &helpers, true).unwrap(), Some(pair));
            assert!(check_orchestration_lock(&lock, &helpers, false).is_err());
            assert_eq!(check_orchestration_lock(&lock, &helpers[0..2], false).unwrap(), None);
            for invalid in [helpers[1..].to_vec(), helpers[..2].to_vec(),
                vec![orch.into(), services.into(), services.into()],
                vec![orch.into(), services.into(), "androidx.test:orchestrator:1.4.2".into()]] {
                assert!(check_orchestration_lock(&lock, &invalid, true).is_err());
            }
            lock.libraries.get_mut(services).unwrap()[0].sum = "0".repeat(64);
            assert!(check_orchestration_lock(&lock, &helpers, true).is_err());
        }
        // Mismatched pair (1.6.1 orchestrator with 1.5.0 test-services) must be rejected.
        let mut mixed = Lock::default();
        for (coord, file, _, digest) in [ORCHESTRATION_PAIRS[1].orchestrator, ORCHESTRATION_PAIRS[0].services] {
            mixed.libraries.insert(coord.into(), vec![crate::lock::Entry {
                file: file.into(), sum: digest.into(), from: "google".into(), at: None,
            }]);
        }
        let mixed_helpers = vec![ORCHESTRATION_PAIRS[1].orchestrator.0.into(), ORCHESTRATION_PAIRS[0].services.0.into()];
        assert!(check_orchestration_lock(&mixed, &mixed_helpers, true).is_err());
    }

    #[test]
    fn orchestrator_targets_the_original_component_and_preserves_selection() {
        let component = "'p.test/androidx.test.runner.AndroidJUnitRunner'";
        let extras = [(shell_word("message").unwrap(), shell_word("it's a test").unwrap())];
        let selector = Some("'p.Suite$Nested#method'");
        let args = instrument_args(component, &extras, selector, true, true);
        assert_eq!(args, ["shell", "CLASSPATH=$(pm path androidx.test.services)", "app_process", "/",
            "androidx.test.services.shellexecutor.ShellMain", "am", "instrument", "-w", "-r", "--no-window-animation",
            "-e", "'message'", r"'it'\''s a test'", "-e", "class", "'p.Suite$Nested#method'",
            "-e", "targetInstrumentation", component, "-e", "isolated", "true", "androidx.test.orchestrator/.AndroidTestOrchestrator"]);
        assert_eq!(instrument_args(component, &[], None, false, false), ["shell", "am", "instrument", "-w", "-r", component]);
    }

    #[test]
    fn lock_tracking_covers_app_library_standalone_and_helpers() {
        let root = std::env::temp_dir().join(format!("tandoor-inst-{}", files::unique()));
        let w = |p: &str, t: &str| files::write(&root.join(p), t.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n");
        w("app/tandoor.xdl", "androidApplication {\n  applicationId \"a.app\"\n  namespace \"a.app\"\n  flavors [demo: { dimension :env }]\n  testing { device { runner \"r.R\", helpers [\"g:h:1\", :projects.helper] } }\n}\n");
        w("helper/tandoor.xdl", "androidApplication {\n  applicationId \"a.helper\"\n  namespace \"a.helper\"\n}\n");
        w("lib/tandoor.xdl", "androidLibrary {\n  namespace \"a.lib\"\n  testing { device { runner \"r.R\" } }\n}\n");
        w("bench/tandoor.xdl", "androidTest {\n  app :projects.app\n  namespace \"a.bench\"\n  missingDimensions [env: [:demo]]\n  testing { device { runner \"r.R\" } }\n}\n");
        let p = tandoor_xdl::load(&root, &[]).unwrap();

        let mut lock = Lock::default();
        assert!(!in_lock(&p, &lock, ":app", "demoDebug"));
        lock.lists.insert(key("runtime", ":app", "demoDebug"), vec![]);
        lock.lists.insert(key("compile", ":app@androidTest", "demoDebug"), vec![":app".into()]);
        assert!(!in_lock(&p, &lock, ":app", "demoDebug")); // missing Maven helper + project helper
        lock.lists.insert(key("helpers", ":app@androidTest", "demoDebug"), vec!["g:h:1".into()]);
        assert!(!in_lock(&p, &lock, ":app", "demoDebug")); // missing project helper :helper debug
        lock.lists.insert(key("runtime", ":helper", "debug"), vec![]);
        assert!(in_lock(&p, &lock, ":app", "demoDebug"));

        assert!(!in_lock(&p, &lock, ":lib", "debug"));
        lock.lists.insert(key("compile", ":lib@androidTest", "debug"), vec![":lib".into()]);
        assert!(!in_lock(&p, &lock, ":lib", "debug")); // missing runtime
        lock.lists.insert(key("runtime", ":lib@androidTest", "debug"), vec![":lib".into()]);
        assert!(in_lock(&p, &lock, ":lib", "debug"));

        assert!(!in_lock(&p, &lock, ":bench", "debug"));
        lock.lists.insert(key("runtime", ":bench", "debug"), vec!["g:runner:1".into()]);
        assert!(in_lock(&p, &lock, ":bench", "debug"));

        assert_eq!(locked_targets(&lock, &p), BTreeSet::from([
            (":app".into(), "demoDebug".into()),
            (":lib".into(), "debug".into()),
            (":bench".into(), "debug".into()),
        ]));

        // Variant selection refuses unresolved flavor dimensions.
        w("bench/tandoor.xdl", "androidTest {\n  app :projects.app\n  namespace \"a.bench\"\n  testing { device { runner \"r.R\" } }\n}\n");
        let bad_p = tandoor_xdl::load(&root, &[]).unwrap();
        let bench = bad_p.module(":bench").unwrap();
        let err = select_variant(&bad_p, ":bench", &bench.variants()[0], bad_p.module(":app").unwrap()).unwrap_err();
        assert!(err.contains("missingDimensions"), "{err}");

        files::remove(&root).unwrap();
    }
}
