//! Run SDK lint on the selected variant without asking Gradle for a lint model.
use crate::{build::Plan, engine::{android, Engine, Res}, files::{self, err}, sched::{self, Limits}, server::Out, How};
use kiln_android::zip::{self, Archive};
use kiln_xdl::project::{Bucket, Module, ModuleKind, On, Scope};
use std::{collections::{BTreeMap, BTreeSet}, fmt::Write, fs, path::{Path, PathBuf}, process::Command, sync::Arc};

pub fn run(root: &Path, module: Option<&str>, how: &How, vital: bool, out: &Out) -> Res {
    let _guard = crate::alone(root, out)?;
    let mut p = crate::load(root)?;
    let (name, variant) = crate::choose(&p, module, how)?;
    let mut how = how.clone();
    if !vital {
        let app = p.module(&name).unwrap();
        if app.kind == ModuleKind::AndroidApplication && app.dependencies_in(Scope::Device, &variant).next().is_some() {
            how.instrument.insert((name.clone(), variant.name.clone()));
        }
        if p.modules.iter().filter(|m| m.path == name || app.lint.check_dependencies)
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

fn lint_tool(sdk: &Path, version: Option<&str>) -> Res<PathBuf> {
    let version = version.unwrap_or("latest");
    if version != "latest" && !version.split('.').all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit())) {
        return Err("KILN_CMDLINE_TOOLS must be an SDK package version such as 24.0 or latest".into());
    }
    let tool = sdk.join("cmdline-tools").join(version).join("bin/lint");
    if !tool.is_file() {
        return Err(format!("{} is missing. Install it with sdkmanager \"cmdline-tools;{version}\"", tool.display()));
    }
    Ok(tool)
}

fn analyze(e: &Engine, app: &Module, vital: bool, offline: bool) -> Res<Vec<serde_json::Value>> {
    let sdk = e.sdk_root()?;
    let version = std::env::var_os("KILN_CMDLINE_TOOLS");
    let tool = lint_tool(&sdk, version.as_ref().map(|v| v.to_str().unwrap_or_default()))?;
    let (used, _) = e.parts(app)?;
    let mut targets = vec![app];
    if app.lint.check_dependencies { targets.extend(&used); }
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
    if !vital {
        for &m in &targets {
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
    crate::solve::fetch(&e.p, &e.lock, targets.iter().flat_map(|m| e.libs("lint", m).iter().map(String::as_str)), &e.store, offline)?;
    roots.extend(used);
    e.prepare_lint(app, &roots)?;
    // Lint can only decide whether a library resource is unused in the
    // context of the consuming app. A combined invocation has one CLI policy
    // and baseline, so retain isolated reports when modules need their own.
    let joint = targets.len() > 1 && app.kind == ModuleKind::AndroidApplication && targets.iter().all(|m| {
        let l = &m.lint;
        l.baseline.is_none() && l.checks.is_empty() && l.publish.is_none()
            && !e.p.root.join(&m.dir).join("lint.xml").is_file()
            && l.disable == app.lint.disable && l.warnings_as_errors == app.lint.warnings_as_errors
            && l.allow_errors == app.lint.allow_errors && l.xml_report == app.lint.xml_report
            && l.sarif_report == app.lint.sarif_report
    });
    let linked = if joint { targets.iter().map(|m| m.path.as_str()).collect() } else { BTreeSet::new() };
    let mut production = String::new();
    let mut reports = vec![];
    for m in targets {
        let mut sources = e.test_sources(m);
        let separate = tests.remove(&m.path).unwrap_or_default();
        for (_, files) in &separate {
            for f in files { sources.remove(f); }
        }
        let xml = e.lint_module(m, m, sources, &linked)?;
        if joint {
            production.push_str(&xml);
            if m.path != app.path {
                // A previous isolated run may have left separate reports.
                let out = e.at(&m.path).join(if vital { "lint-vital" } else { "lint" });
                for file in ["project.xml", "results.xml", "results.sarif"] { files::remove(&out.join(file))?; }
            }
        } else {
            reports.push(e.check_lint(m, &xml, Report::Module, &tool, &sdk, vital, offline)?);
        }
        for (t, files) in separate {
            let xml = e.lint_module(&t, m, files.into_iter().collect(), &BTreeSet::new())?;
            reports.push(e.check_lint(&t, &xml, Report::Test, &tool, &sdk, false, offline)?);
        }
    }
    if joint { reports.insert(0, e.check_lint(app, &production, Report::Combined, &tool, &sdk, vital, offline)?); }
    Ok(reports)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;").replace('\n', "&#10;").replace('\r', "&#13;").replace('\t', "&#9;")
}

// Standalone lint checks the source manifest for both fields. Kiln injects
// them at merge time. Leave the SDK check enabled if either is absent.
fn versioned(manifest: &str) -> bool {
    let Ok(doc) = roxmltree::Document::parse(manifest) else { return false };
    let root = doc.root_element();
    root.has_tag_name("manifest") && ["versionCode", "versionName"].iter().all(|key| {
        root.attribute(("http://schemas.android.com/apk/res/android", *key)).is_some_and(|v| !v.trim().is_empty())
    })
}

impl Engine {
    // No packaging, dexing, signing or shrinking. Lint must work before a release key is available.
    fn prepare_lint(&self, app: &Module, roots: &[&Module]) -> Res {
        let all = self.needed(roots)?;
        let manifests: BTreeSet<_> = self.parts(app)?.0.iter().map(|m| m.path.as_str()).collect();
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
                On::Library(_) if self.libs("lint", m).is_empty() => return Err(format!("{}: missing lint checks in kiln.lock", m.path)),
                _ => {}
            }
        }
        for n in self.libs("lint", m) { jars.extend(self.lock.files(n, &self.store)?); }
        // An AAR can carry rules only for consumers. Extract these separately so existing
        // cached library directories stay usable. Never add lint.jar to the app's class path.
        for n in self.libs("compile", m) {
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
        for jar in &jars {
            if !jar.is_file() || !jar.extension().is_some_and(|x| x == "jar") {
                return Err(format!("lint needs a JAR file: {}", jar.display()));
            }
        }
        Ok(jars)
    }

    fn lint_module(&self, m: &Module, parent: &Module, tests: BTreeSet<PathBuf>, linked: &BTreeSet<&str>) -> Res<String> {
        let test = m.path != parent.path;
        let dir = self.p.root.join(&m.dir);
        let at = self.at(&m.path);
        let path = |p: &Path| escape(&p.to_string_lossy());
        let mut xml = String::new();
        write!(xml, "<module name=\"{}\" dir=\"{}\" android=\"{}\" library=\"{}\"", escape(&m.path), path(&dir), m.android.is_some(), test || m.kind != ModuleKind::AndroidApplication).unwrap();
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
                for f in files::list(&d, &|_| true) { item("resource", &f); }
            }
            let generated = at.join("generated-res/resValues/values/gradleResValues.xml");
            if generated.is_file() { item(r#"resource generated="true""#, &generated); }
            if m.android.is_some() {
                for set in self.sets(m) {
                    let file = dir.join("src").join(set).join("AndroidManifest.xml");
                    if file.is_file() { item("manifest", &file); }
                }
                item("merged-manifest", &at.join("AndroidManifest.xml"));
            }
            for d in self.class_folders(m) { item("classes", &d); }
        }
        for j in self.class_path(m, "compile")?.jars { item("classpath", &j); }
        for jar in self.lint_checks(parent)? { item("lint-checks", &jar); }
        if !linked.is_empty() {
            let v = self.variant(m);
            let deps: BTreeSet<_> = m.dependencies_in(Scope::Main, &v).filter_map(|d| match &d.on {
                On::Module(n) if matches!(d.bucket, Bucket::Api | Bucket::Implementation | Bucket::RuntimeOnly)
                    && linked.contains(n.as_str()) => Some(n),
                _ => None,
            }).collect();
            for dep in deps { writeln!(xml, "<dep module=\"{}\"/>", escape(dep)).unwrap(); }
        }
        xml.push_str("</module>\n");
        Ok(xml)
    }

    fn check_lint(&self, m: &Module, modules: &str, report: Report, tool: &Path, sdk: &Path, vital: bool, offline: bool) -> Res<serde_json::Value> {
        let dir = self.p.root.join(&m.dir);
        let at = self.at(&m.path);
        let out = at.join(if vital { "lint-vital" } else { "lint" });
        let model = out.join("project.xml");
        let path = |p: &Path| escape(&p.to_string_lossy());
        let xml = format!("<project>\n<root dir=\"{}\"/>\n<sdk dir=\"{}\"/>\n{modules}</project>\n", path(&self.p.root), path(sdk));
        files::put(&model, xml.as_bytes())?;
        let mut cmd = Command::new(tool);
        cmd.current_dir(&dir).env("JAVA_HOME", &self.java).args(["--quiet", "--text", "stdout", "--sdk-home"]).arg(sdk).arg("--project").arg(&model);
        let l = &m.lint;
        // Lint otherwise prints library paths relative to each possibly
        // different module, making an aggregate report ambiguous.
        if matches!(report, Report::Combined) { cmd.arg("--fullpath"); }
        if offline { cmd.arg("--offline"); }
        if vital { cmd.arg("--fatalOnly"); }
        if !l.allow_errors { cmd.arg("--exitcode"); }
        if l.warnings_as_errors { cmd.arg("-Werror"); }
        let mut disabled = l.disable.clone();
        if !matches!(report, Report::Test) && m.kind == ModuleKind::AndroidApplication {
            let manifest = at.join("AndroidManifest.xml");
            if versioned(&fs::read_to_string(&manifest).map_err(err(&manifest))?) && !disabled.iter().any(|s| s == "MissingVersion") {
                disabled.push("MissingVersion".into());
            }
        }
        if !disabled.is_empty() { cmd.arg("--disable").arg(disabled.join(",")); }
        if let Some(f) = &l.baseline {
            let file = dir.join(f);
            if !file.is_file() { return Err(format!("lint baseline is missing: {}", file.display())); }
            cmd.arg("--baseline").arg(file);
        }
        let mut reports = vec![];
        for (enabled, format) in [(l.xml_report, "xml"), (l.sarif_report, "sarif")] {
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
            assert!(super::lint_tool(&sdk, Some(invalid)).unwrap_err().contains("KILN_CMDLINE_TOOLS"));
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
}
