//! Run SDK lint on the selected variant without asking Gradle for a lint model.
use crate::{build::Plan, engine::{android, Engine, Res}, files::{self, err}, sched::{self, Limits}, server::Out, How};
use tandoor_android::zip::{self, Archive};
use tandoor_xdl::project::{Bucket, Module, ModuleKind, On, Scope};
use std::{collections::{BTreeMap, BTreeSet}, fmt::Write, fs, path::{Path, PathBuf}, process::Command, sync::Arc};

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
    let reports = analyze(&e, app, vital, how.offline)?;
    let ok = reports.iter().all(|r| r["ok"] == true);
    let notes = e.notes.lock().unwrap();
    if how.json {
        out('o', &serde_json::json!({"ok":ok, "vital":vital, "reports":reports, "warnings":*notes}).to_string());
    } else {
        for note in notes.iter() { out('o', &format!("warning: {note}")); }
        for r in reports { out('o', &format!("{}\n{}", r["module"].as_str().unwrap(), r["text"].as_str().unwrap())); }
    }
    if ok { Ok(()) } else { Err(String::new()) }
}

pub fn before_release(e: &Engine, app: &Module, offline: bool) -> Res {
    if !app.lint.check_release_builds || e.debuggable(app) { return Ok(()); }
    let mut errors = vec![];
    for r in analyze(e, app, true, offline)? {
        let text = r["text"].as_str().unwrap().trim();
        if r["ok"] != true { errors.push(format!("{}: {text}", r["module"].as_str().unwrap())); }
        else if !text.is_empty() && !text.starts_with("No errors or warnings") { e.notes.lock().unwrap().insert(text.into()); }
    }
    if errors.is_empty() { Ok(()) } else { Err(format!("fatal lint checks failed:\n{}", errors.join("\n"))) }
}

enum Report { Module, Combined, Test }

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
    if app_lint_xml || m_lint_xml {
        reasons.push("module lint.xml");
    }
    if m_checks != app_checks {
        reasons.push("different custom lint checks");
    }
    let a_disable: BTreeSet<&str> = a.disable.iter().map(String::as_str).collect();
    let l_disable: BTreeSet<&str> = l.disable.iter().map(String::as_str).collect();
    if l_disable != a_disable {
        reasons.push("different disabled checks");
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

fn analyze(e: &Engine, app: &Module, vital: bool, offline: bool) -> Res<Vec<serde_json::Value>> {
    let sdk = e.sdk_root()?;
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
    let mut roots = vec![app];
    for n in rules {
        let m = e.module(n)?;
        if m.kind != ModuleKind::JvmLibrary { return Err(format!("{n}: lint checks need a JVM library")); }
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
                    if !files.is_empty() { tests.entry(&m.path).or_insert_with(Vec::new).push((t.clone(), files)); }
                }
            }
            if m.path == app.path && m.kind == ModuleKind::AndroidApplication &&
                m.dependencies_in(Scope::Device, &v).next().is_some() {
                let mut t = m.clone();
                t.path.push_str("@androidTest");
                t.android.as_mut().unwrap().tested_app = Some(m.path.clone());
                let files = e.written(&t);
                if !files.is_empty() { tests.entry(&m.path).or_insert_with(Vec::new).push((t, files)); }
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
    e.prepare_lint(app, &roots)?;
    let mut checks = BTreeMap::new();
    for &m in &targets { checks.insert(m.path.clone(), e.lint_checks(m)?); }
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
        for &m in &targets {
            if m.path == app.path { continue; }
            let local = checks.get_mut(&m.path).unwrap();
            for (id, jar) in rules(m, local) {
                let Some(preferred) = resolved.get(&id) else { continue; };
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
    let plan = plan_lint(&e.p.root, app, &targets, &checks);
    let combined = plan.shared.len() > 1;
    let shared_set: BTreeSet<&str> = plan.shared.iter().map(String::as_str).collect();
    let linked: BTreeSet<&str> = if combined { shared_set.clone() } else { BTreeSet::new() };
    if !plan.separate.is_empty() && app.kind == ModuleKind::AndroidApplication {
        if !app.lint.disable.iter().any(|id| id == "UnusedResources") {
            for feature in features.iter().filter(|f| !shared_set.contains(f.path.as_str())) {
                e.notes.lock().unwrap().insert(format!("{}: UnusedResources may flag resources used only by {} because lint ran separately", app.path, feature.path));
            }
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
    let baselines = dependency_baselines(&e.p.root, app, &targets)?;
    let mut production = String::new();
    let mut reports = vec![];
    for m in targets {
        let mut sources = if app.lint.ignore_test_sources || m.lint.ignore_test_sources { BTreeSet::new() } else { e.test_sources(m) };
        let separate = tests.remove(&m.path).unwrap_or_default();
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
            reports.push(e.check_lint(m, &xml, Report::Module, baselines.get(&m.path), &tool, &sdk, vital, offline)?);
        }
        for (t, files) in separate {
            let xml = e.lint_module(&t, m, files.into_iter().collect(), mod_checks, &BTreeSet::new())?;
            reports.push(e.check_lint(&t, &xml, Report::Test, None, &tool, &sdk, false, offline)?);
        }
    }
    if combined { reports.insert(0, e.check_lint(app, &production, Report::Combined, None, &tool, &sdk, vital, offline)?); }
    Ok(reports)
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
// consuming app's unconditional declarations when checking that app. Never
// treat SDK-limited, flag-bearing or placeholder permissions as unconditional.
fn lint_library_manifest(manifest: &Path, app: &Path) -> Res<PathBuf> {
    const ANDROID: &str = "http://schemas.android.com/apk/res/android";
    let text = fs::read_to_string(app).map_err(err(app))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("{}: {e}", app.display()))?;
    let mut names = BTreeSet::new();
    for permission in doc.root_element().children().filter(|n| n.has_tag_name("uses-permission")) {
        if permission.attributes().len() != 1 { continue; }
        if let Some(name) = permission.attribute((ANDROID, "name")) {
            if !name.is_empty() && !name.contains('$') { names.insert(name); }
        }
    }
    if names.is_empty() { return Ok(manifest.to_owned()); }
    let mut merged = fs::read_to_string(manifest).map_err(err(manifest))?;
    let library = roxmltree::Document::parse(&merged).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let root = library.root_element();
    for node in root.children().filter(|n| n.has_tag_name("uses-permission")) {
        if let Some(name) = node.attribute((ANDROID, "name")) { names.remove(name); }
    }
    if names.is_empty() { return Ok(manifest.to_owned()); }
    let mut extra = String::new();
    for name in names {
        writeln!(extra, r#"<uses-permission xmlns:android="{ANDROID}" android:name="{}"/>"#, escape(name)).unwrap();
    }
    let end = root.range().end;
    if merged[..end].ends_with("/>") {
        merged.replace_range(end-2..end, &format!(">{extra}</manifest>"));
    } else {
        let close = merged[..end].rfind("</manifest").ok_or("missing closing manifest tag")?;
        merged.insert_str(close, &extra);
    }
    let file = manifest.with_file_name("lint-manifest").join("AndroidManifest.xml");
    files::put(&file, merged.as_bytes())?;
    Ok(file)
}

// An AGP checkDependencies baseline stores library locations relative to
// each module. Replaying the complete file in every isolated invocation can
// suppress a new finding in another library with the same source path.
// Project only unambiguous source entries and let SDK lint match their IDs,
// messages and locations. A module's explicit baseline always takes priority.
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
    let mut entries = BTreeMap::<&str, Vec<String>>::new();
    for issue in issues.children().filter(|n| n.has_tag_name("issue")) {
        let mut locations = issue.children().filter(|n| n.has_tag_name("location"));
        let Some(attr) = locations.next().and_then(|n| n.attribute_node("file")) else { continue; };
        if locations.next().is_some() { continue; }
        let path = Path::new(attr.value());
        // Some Gradle findings name a sibling's source relative to the app.
        // Require an explicit target and a source file inside its tree. Never
        // reinterpret a traversal within src or project it by suffix alone.
        if path.starts_with("..") {
            let mut relative = PathBuf::from(&app.dir);
            let mut rest = path;
            while let Ok(tail) = rest.strip_prefix("..") {
                if !relative.pop() { break; }
                rest = tail;
            }
            if !rest.components().all(|c| matches!(c, std::path::Component::Normal(_))) { continue; }
            relative.push(rest);
            let mut owners = targets.iter().filter_map(|m| {
                let local = relative.strip_prefix(&m.dir).ok()?;
                local.starts_with("src").then_some((m, local))
            });
            let Some((owner, local)) = owners.next() else { continue; };
            if owners.next().is_some() || owner.path == app.path || owner.lint.baseline.is_some() { continue; }
            let Ok(source) = root.join(&relative).canonicalize() else { continue; };
            let Ok(base) = root.canonicalize() else { continue; };
            if source != base.join(&relative) || !source.is_file() { continue; }
            let mut entry = text[issue.range()].to_owned();
            let value = attr.range_value();
            let start = issue.range().start;
            entry.replace_range(value.start - start..value.end - start,
                &escape(&local.to_string_lossy()).replace('\'', "&apos;"));
            entries.entry(&owner.path).or_default().push(entry);
            continue;
        }
        // AGP also emits module-local build script findings. A script
        // basename alone cannot identify its owner, even if only one of
        // the targets still uses that particular Gradle DSL.
        let script = matches!(attr.value(), "build.gradle" | "build.gradle.kts");
        if (!path.starts_with("src") && !script)
            || !path.components().all(|c| matches!(c, std::path::Component::Normal(_))) { continue; }
        let mut owners: Vec<_> = targets.iter().filter(|m| root.join(&m.dir).join(path).is_file()).collect();
        if owners.len() > 1 || script {
            // Many modules have src/main/AndroidManifest.xml. A literal
            // source line can distinguish them. Any uncertainty fails open
            // for diagnostics: keep the finding visible.
            let Some(line) = issue.attribute("errorLine1").filter(|l| !l.trim().is_empty()) else { continue; };
            let mut matched = vec![];
            for owner in &owners {
                let source = root.join(&owner.dir).join(path);
                let Ok(contents) = fs::read_to_string(&source) else { matched.clear(); break; };
                if contents.lines().any(|l| l == line) { matched.push(*owner); }
            }
            owners = matched;
        }
        let [owner] = owners.as_slice() else { continue; };
        if owner.path == app.path || owner.lint.baseline.is_some() { continue; }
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

fn disabled_checks(m: &Module, report: &Report, manifest_versioned: bool, root: &Module) -> Vec<String> {
    let mut disabled = m.lint.disable.clone();
    // Each isolated SDK invocation reads the same project wrapper. Respect
    // the app's decision for that one project-wide check. Library source
    // checks and standalone library invocations keep their own policy.
    if root.kind == ModuleKind::AndroidApplication && root.lint.check_dependencies
        && m.path != root.path && matches!(report, Report::Module)
        && root.lint.disable.iter().any(|id| id == "GradleVersion")
        && !disabled.iter().any(|id| id == "GradleVersion") {
        disabled.push("GradleVersion".into());
    }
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

impl Engine {
    fn lint_inputs(&self, m: &Module) -> Vec<&String> {
        let runtime = self.libs("runtime", m).iter().filter(|n| {
            if n.starts_with("./") { return n.ends_with(".aar"); }
            self.lock.libraries.get(*n).is_some_and(|entries| entries.iter().any(|e| e.file.ends_with(".aar")))
        });
        lint_artifacts(self.libs("compile", m), runtime)
    }

    // No packaging, dexing, signing or shrinking. Lint must work before a release key is available.
    fn prepare_lint(&self, app: &Module, roots: &[&Module]) -> Res {
        let all = self.needed(roots)?;
        let manifests: BTreeSet<_> = self.parts(app)?.0.iter().filter(|m| m.fixtures_of.is_none() || m.fixtures_android_resources()).map(|m| m.path.as_str()).collect();
        let mut plan = Plan::default();
        self.compile_steps(&mut plan, &all, &manifests)?;
        plan.add(self, format!("{} manifest", app.path), manifests.iter().map(|n| format!("{n} manifest")),
            0.5, 50, || self.manifest(app));
        let result = sched::run(&plan.steps, &Limits { at_once: self.threads, memory: 2600 }, false, |i| (plan.run[i])());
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
            let generated = at.join("generated-res/resValues/values/gradleResValues.xml");
            if generated.is_file() { item(r#"resource generated="true""#, &generated); }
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

    fn check_lint(&self, m: &Module, modules: &str, report: Report, dependency_baseline: Option<&String>, tool: &Path, sdk: &Path, vital: bool, offline: bool) -> Res<serde_json::Value> {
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
        let xml = format!("<project>\n<root dir=\"{}\"/>\n<sdk dir=\"{}\"/>\n{consumer}{modules}</project>\n", path(&self.p.root), path(sdk));
        files::put(&model, xml.as_bytes())?;
        let mut cmd = Command::new(tool);
        cmd.current_dir(&dir).env("JAVA_HOME", &self.java).args(["--quiet", "--text", "stdout", "--sdk-home"]).arg(sdk).arg("--project").arg(&model);
        let l = &m.lint;
        // Lint otherwise prints library paths relative to each possibly
        // different module, making an aggregate report ambiguous.
        let root_lint = &root.lint;
        let aggregate_xml = !matches!(report, Report::Test) && root_lint.check_dependencies && root_lint.xml_report;
        if matches!(report, Report::Combined) || aggregate_xml { cmd.arg("--fullpath"); }
        if offline { cmd.arg("--offline"); }
        if vital { cmd.arg("--fatalOnly"); }
        if !l.allow_errors { cmd.arg("--exitcode"); }
        if l.warnings_as_errors { cmd.arg("-Werror"); }
        let manifest_versioned = if !matches!(report, Report::Test) && (m.kind == ModuleKind::AndroidApplication || m.is_feature()) {
            let manifest = at.join("AndroidManifest.xml");
            versioned(&fs::read_to_string(&manifest).map_err(err(&manifest))?)
        } else {
            false
        };
        let disabled = disabled_checks(m, &report, manifest_versioned, root);
        if !disabled.is_empty() { cmd.arg("--disable").arg(disabled.join(",")); }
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
            files::remove(&file)?;
            if enabled { cmd.arg(format!("--{format}")).arg(&file); reports.push(file); }
        }
        let r = cmd.output().map_err(|e| format!("cannot run {}: {e}", tool.display()))?;
        let text = format!("{}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
        if r.status.success() && reports.iter().any(|p| !p.is_file()) { return Err(format!("{}: lint did not write its report: {text}", m.path)); }
        reports.retain(|p| p.is_file());
        Ok(serde_json::json!({"module":m.path, "ok":r.status.success(), "text":text, "files":reports}))
    }
}

#[cfg(test)]
mod tests {
    use super::versioned;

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
            <uses-permission a:name="granted"/>
            <uses-permission a:name="limited" a:maxSdkVersion="28"/>
            <uses-permission-sdk-23 a:name="versioned"/>
            <uses-permission a:name="${unknown}"/>
        </manifest>"#).unwrap();
        for original in ["<manifest/>", "<manifest><application/></manifest>"] {
            crate::files::write(&lib, original.as_bytes()).unwrap();
            let projected = super::lint_library_manifest(&lib, &app).unwrap();
            let text = std::fs::read_to_string(projected).unwrap();
            let doc = roxmltree::Document::parse(&text).unwrap();
            let names: Vec<_> = doc.descendants().filter_map(|n| n.attribute(("http://schemas.android.com/apk/res/android", "name"))).collect();
            assert_eq!(names, ["granted"]);
            assert_eq!(std::fs::read_to_string(&lib).unwrap(), original);
        }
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
    fn isolated_library_lint_disables_unused_resources_without_affecting_combined_reports() {
        use super::{disabled_checks, Report};
        use tandoor_xdl::project::{Lint, Module, ModuleKind};

        let make = |kind: ModuleKind, disable: Vec<String>| Module {
            replace: vec![], path: ":m".into(), dir: "m".into(), file: "m/tandoor.xdl".into(),
            kind, tests: None, fixtures_of: None, preset: None, java: 17, kotlin: Default::default(),
            steps: vec![], processor_options: vec![], dependencies: vec![], sources: vec![], testing: Default::default(),
            lint: Lint { disable, ..Default::default() }, android: None, features: Default::default(),
        };
        let lib = make(ModuleKind::AndroidLibrary, vec!["HardcodedText".into()]);
        assert_eq!(disabled_checks(&lib, &Report::Module, false, &lib), ["HardcodedText", "UnusedResources"]);
        // Does not duplicate when already disabled.
        let lib_dup = make(ModuleKind::AndroidLibrary, vec!["UnusedResources".into()]);
        assert_eq!(disabled_checks(&lib_dup, &Report::Module, false, &lib_dup), ["UnusedResources"]);
        // Combined app reports keep UnusedResources enabled so cross-module resource use is checked.
        let app = make(ModuleKind::AndroidApplication, vec![]);
        assert_eq!(disabled_checks(&app, &Report::Combined, true, &app), ["MissingVersion"]);
        assert_eq!(disabled_checks(&app, &Report::Module, false, &app), Vec::<String>::new());
        let mut consumer = make(ModuleKind::AndroidApplication, vec!["GradleVersion".into(), "MissingPermission".into()]);
        consumer.path = ":consumer".into();
        consumer.lint.check_dependencies = true;
        assert_eq!(disabled_checks(&lib, &Report::Module, false, &consumer),
            ["HardcodedText", "GradleVersion", "UnusedResources"]);
        consumer.lint.check_dependencies = false;
        assert_eq!(disabled_checks(&lib, &Report::Module, false, &consumer), ["HardcodedText", "UnusedResources"]);
        // Test-only reports do not add MissingVersion or UnusedResources.
        assert_eq!(disabled_checks(&lib, &Report::Test, false, &lib), ["HardcodedText"]);
        assert_eq!(disabled_checks(&app, &Report::Test, true, &app), Vec::<String>::new());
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
        assert_eq!(ids, ["UnsafeOptInUsageError", "MissingClass", "Sibling", "Script"]);
        let sibling = doc.descendants().find(|n| n.attribute("id") == Some("Sibling")).unwrap();
        let location = sibling.first_element_child().unwrap();
        assert_eq!(location.attribute("file"), Some("src/AndroidManifest.xml"));
        assert_eq!(location.attribute("line"), Some("2"));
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
}
