//! `tandoor import`: from a Gradle project to one that Tandoor builds, and what is different then.
use crate::{files, gaps, jvm, load, lock::{self, Lock}, server::Out, solve, write_lock, How};
use tandoor_xdl::{catalog::{self, Catalog}, convert::convert_with_store_files, outside::{Outside, Source, SourceKind}, project::FILE};
use serde_json::Value;
use tandoor_xdl::project::{Module, ModuleKind, Project};
use std::{fs, path::{Path, PathBuf}, process::{Command, Stdio}};

const SCRIPT: &str = include_str!("../../../import/model.init.gradle");
type Res<T> = Result<T, String>;

/// The folder of Gradle's settings: the highest one, since `build-logic` and the like have their own.
fn gradle_root() -> Res<PathBuf> {
    let d = std::env::current_dir().map_err(|e| e.to_string())?;
    d.ancestors().take_while(|d| d.parent().is_some()).filter(|d| ["settings.gradle", "settings.gradle.kts"].iter().any(|f| d.join(f).is_file())).last().map(Path::to_path_buf).ok_or_else(|| format!("no Gradle project here: {} and the folders above have no settings.gradle(.kts)", d.display()))
}

/// Lets the project's own Gradle say what every module ends up with.
///
/// With `have_app` the build files have an application. Gradle then describes its modules even if it has nothing
/// that offers the variant, and the comparison says which modules are missing.
fn ask_gradle(root: &Path, to: &Path, have_app: bool, how: &How, out: &Out) -> Res<()> {
    let own = root.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" }); let program = if own.is_file() { own } else { PathBuf::from("gradle") };
    let dir = to.parent().unwrap(); fs::create_dir_all(dir).map_err(files::err(dir))?; let script = dir.join("model.init.gradle"); files::write(&script, SCRIPT.as_bytes())?; let _ = fs::remove_file(to);
    if !how.json { out('o', "running this project's Gradle once, to see what its scripts and plugins make of every module"); }
    let mut c = Command::new(&program); c.current_dir(root).args(["tandoorModel", "-q", "--console=plain", "--no-configuration-cache", "-Dorg.gradle.isolated-projects=false", "-Dorg.gradle.unsafe.isolated-projects=false", "-Dorg.gradle.configureondemand=false", "-I"]).arg(&script).env("TANDOOR_MODEL", to).stdin(Stdio::null()).stdout(Stdio::null());
    if how.offline { c.arg("--offline"); } match &how.variant { Some(v) => c.env("TANDOOR_VARIANT", v), None => c.env_remove("TANDOOR_VARIANT") };
    if have_app { c.env("TANDOOR_HAS_APP", "1"); } else { c.env_remove("TANDOOR_HAS_APP"); }
    let r = c.stderr(Stdio::piped()).output().map_err(|e| format!("{}: {e}", program.display()))?; let _ = fs::remove_file(&script);
    if r.status.success() && to.is_file() { return Ok(()); }
    let e = String::from_utf8_lossy(&r.stderr); let l: Vec<&str> = e.lines().skip_while(|l| !l.starts_with("* What went wrong") && !l.starts_with("FAILURE")).take_while(|l| !l.starts_with("* Try")).collect(); let l = if l.is_empty() { e.lines().collect() } else { l };
    Err(format!("Gradle failed, and without it Tandoor cannot see what the project is:\n{}", l.iter().filter(|l| !l.trim().is_empty()).take(25).copied().collect::<Vec<_>>().join("\n")))
}

// Keep the original full model on disk. Excluded modules can still influence
// Gradle configuration, so their build scripts remain part of the input stamp.
fn scope_model(m: &mut Value) -> Res<()> {
    let mut dirs = included_dirs(m);
    let modules: Vec<_> = m["modules"].as_array().ok_or("missing modules")?.iter()
        .filter(|x| x["kind"] != "none").filter_map(|x| x["dir"].as_str().map(String::from)).collect();
    crate::android_only::project(m)?;
    for dir in modules {
        if !m["modules"].as_array().unwrap().iter().any(|x| x["dir"] == dir) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    m["includedDirs"] = dirs.into();
    Ok(())
}

pub fn import(android_only: bool, model: Option<&Path>, accept: bool, how: &How, out: &Out) -> Res<()> {
    let root = match model { Some(_) => crate::root().or_else(|_| gradle_root())?, None => gradle_root()? }; let _guard = crate::alone(&root, out)?;
    // Import never overwrites XDL. Switching graphs in place could leave
    // excluded targets available with no comparison for them.
    if root.join(FILE).exists() {
        if let Some(lock) = crate::read_lock(&root)? {
            if lock.list("import").len() == 2 && android_only != (lock.list("import scope") == ["android"]) {
                return Err("import scope differs from tandoor.lock. Use a fresh Gradle checkout to change scope".into());
            }
        }
    }
    let file = match model { Some(m) => m.to_path_buf(), None => { let f = crate::engine::out_dir(&root).join("gradle.json"); ask_gradle(&root, &f, false, how, out)?; f } };
    let mut m: Value = serde_json::from_slice(&fs::read(&file).map_err(files::err(&file))?).map_err(|e| format!("{}: {e}", file.display()))?;
    if model.is_none() {
        let dirs = included_dirs(&m);
        m["gradleInputs"] = inputs(&root, m["modules"].as_array().into_iter().flatten().filter(|x| x["kind"] != "none").filter_map(|x| x["dir"].as_str()).chain(dirs.iter().map(String::as_str)))?.into();
        files::write(&file, &serde_json::to_vec(&m).map_err(|e| e.to_string())?)?;
    }
    if android_only {
        scope_model(&mut m)?;
        if let Some(v) = &how.variant {
            if m["variant"] != *v { return Err(format!("expected Gradle model for variant {v}")); }
        }
    }
    // A failed first comparison leaves editable files. Never let a build auto-lock them
    // as though the user had written them by hand, even if tandoor.lock is removed.
    files::write(&root.join(PENDING), b"Run tandoor import again to finish the comparison.\n")?;
    let say = |t: String| if !how.json { out('o', &t); };
    if !root.join(FILE).exists() {
        let toml = root.join(catalog::FILE); let text = match fs::read_to_string(&toml) { Ok(t) => t, Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(), Err(e) => return Err(files::err(&toml)(e)) };
        let catalog = Catalog::parse(catalog::FILE, &text).map_err(|e| e.to_string())?;
        // Use the same command environment as the signing comparison in gaps,
        // including when a server runs the import on behalf of a client.
        let outside = Outside::default();
        let done = convert_with_store_files(&m, &catalog, &|name| outside.look_up(&Source {
            kind: SourceKind::Environment, name: name.into(), otherwise: None, at: FILE.into(),
        }).ok())?;
        // Files of somebody else are not overwritten; the project's own comes last, since with it the move counts as made.
        if let Some((f, _)) = done.files.iter().find(|(f, _)| root.join(f).exists()) { return Err(format!("{f} is there already, but no {FILE} at the top; move it away and try again")); }
        for (f, t) in done.files.iter().rev() { files::write(&root.join(f), t.as_bytes())?; }
        say(format!("wrote {} build files, all named {FILE}", done.files.len())); if !done.notes.is_empty() { say(format!("Worth a look:\n{}", list(&together(&done.notes)))); }
    }
    compare(&root, &m, accept, android_only, how, out)?;
    files::remove(&root.join(PENDING))
}
/// What is the same in many modules is said once: `:a, :b and 5 more: text`.
pub(crate) fn together(l: &[String]) -> Vec<String> {
    let mut by: Vec<(&str, Vec<&str>)> = vec![]; let mut out = vec![];
    for n in l { match n.split_once(": ").filter(|(m, _)| m.starts_with(':') && !m.contains(' ')) { Some((m, t)) => match by.iter_mut().find(|b| b.0 == t) { Some(b) => b.1.push(m), None => by.push((t, vec![m])) }, None => out.push(n.clone()) } }
    let mut said: Vec<String> = by.into_iter().map(|(t, m)| { let more = if m.len() > 4 { m.len() - 3 } else { 0 }; format!("{}{}: {t}", m[..m.len() - more].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }) }).collect(); said.append(&mut out); said
}
fn list(l: &[String]) -> String { l.iter().map(|g| format!("- {g}")).collect::<Vec<_>>().join("\n") }

fn included_dirs(model: &Value) -> Vec<String> {
    model["includedDirs"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect()
}

fn targets(p: &Project, v: &str, model: &Value) -> Res<Vec<(String, String)>> {
    let app_paths = solve::apps(p);
    let mut targets: Vec<(String, String)> = if !app_paths.is_empty() {
        let apps: Vec<(String, String)> = app_paths.into_iter().filter_map(|a| p.module(a)).filter(|a| a.variants().iter().any(|x| x.name == v)).map(|a| (a.path.clone(), v.to_string())).collect();
        if apps.is_empty() { return Err(format!("no application has the variant {v}")); }
        apps
    } else {
        let libs: Vec<_> = p.modules.iter().filter(|m| !m.is_synthetic()).collect();
        if libs.is_empty() { return Err("this project has no modules to import".into()); }
        let mut chosen = vec![];
        let mut matched_android = false;
        for m in &libs {
            if m.android.is_some() {
                let vs = m.variants();
                if let Some(found) = vs.iter().find(|x| x.name == v) {
                    matched_android = true;
                    chosen.push((m.path.clone(), found.name.clone()));
                } else if v.is_empty() {
                    if let Some(first) = vs.first() {
                        matched_android = true;
                        chosen.push((m.path.clone(), first.name.clone()));
                    }
                } else if let Some(first) = vs.first() {
                    chosen.push((m.path.clone(), first.name.clone()));
                }
            } else {
                chosen.push((m.path.clone(), String::new()));
            }
        }
        if !v.is_empty() && libs.iter().any(|m| m.android.is_some()) && !matched_android {
            return Err(format!("no module has the variant {v}"));
        }
        chosen
    };
    for x in jvm::applications(model) {
        let path = x["path"].as_str().ok_or("missing JVM application path")?;
        if !p.module(path).is_some_and(|m| m.kind == tandoor_xdl::project::ModuleKind::JvmLibrary
            && m.kotlin.kmp.is_none() && !m.is_synthetic() && m.features.desktop_application.is_none()) {
            return Err(format!("{path}: expected an ordinary JVM module for Gradle application"));
        }
        let target = (path.to_string(), String::new());
        if !targets.contains(&target) { targets.push(target); }
    }
    Ok(targets)
}

/// The modules of the build files that Gradle can have too, without tests and the further targets of a module.
fn real(p: &Project) -> impl Iterator<Item = &Module> {
    p.modules.iter().filter(|x| !x.is_synthetic() && x.kotlin.kmp.as_ref().is_none_or(|k| k.project == x.path))
}

fn in_model(m: &Value, path: &str) -> bool {
    m["modules"].as_array().into_iter().flatten().any(|x| x["path"] == path && x["kind"] != "none")
}

/// The caller's list has to be exact. `m` is the model before it is scoped to
/// Android, so a module that only lost its Android target still counts as Gradle's.
fn check_tandoor_only(tandoor_only: &[String], p: &Project, m: &Value) -> Res<()> {
    for path in tandoor_only {
        if !real(p).any(|x| x.path == *path) { return Err(format!("--tandoor-only {path}: the build files have no such module")); }
        if in_model(m, path) { return Err(format!("--tandoor-only {path}: Gradle has this module too. Remove the option to compare it")); }
    }
    Ok(())
}

/// Without the application Gradle chooses the variant of an Android library by itself.
/// It has to be the one that the application gets from Tandoor.
fn check_library_variants(tandoor_only: &[String], p: &Project, m: &Value, v: &str) -> Res<()> {
    for app in solve::apps(p).into_iter().filter(|a| tandoor_only.iter().any(|t| t == a)) {
        let Some(wanted) = p.module(app).and_then(|a| a.variants().into_iter().find(|x| x.name == v)) else { continue };
        for lib in real(p).filter(|x| x.kind == ModuleKind::AndroidLibrary && x.kotlin.kmp.is_none()) {
            let Some(x) = m["modules"].as_array().into_iter().flatten().find(|x| x["path"] == lib.path) else { continue };
            let ours = crate::compile::variant_of(p, app, &wanted, lib).name;
            if x["variant"] != ours {
                return Err(format!("{}: Gradle describes variant {}, but {app} {v} uses {ours}", lib.path, x["variant"].as_str().unwrap_or("")));
            }
        }
    }
    Ok(())
}

fn differences(m: &Value, p: &Project, l: &Lock, more: Vec<String>, tandoor_only: &[String]) -> (Vec<String>, Vec<String>) {
    let (differences, advice) = gaps::find(m, p, l);
    let mut gaps = together(&differences);
    gaps.extend(more);
    // The tests and targets of a module are named after it, such as :app@test.
    let compared = |x: &&Module| !tandoor_only.iter().any(|t| x.path.split('@').next() == Some(t));
    for module in p.modules.iter().filter(compared) {
        if let Err(reason) = google_inputs(&p.root, module, m["variant"].as_str().unwrap_or("")) {
            gaps.push(reason);
        }
        if crate::steps::active(module).next().is_some() {
            gaps.push(format!("{}: custom build steps have no Gradle equivalence check", module.path));
        }
    }
    (gaps, advice)
}

/// Compare against the lock as committed. Never start an import, resolve a new
/// lock, replace the saved model or approve a previously refused comparison.
///
/// `tandoor_only` names the modules that Gradle no longer has. All others are compared.
pub fn verify(android_only: bool, tandoor_only: &[String], root: &Path, model: Option<&Path>, how: &How, out: &Out) -> Res<()> {
    let _guard = crate::alone(root, out)?;
    let l = crate::read_lock(root)?.ok_or("tandoor check needs an existing tandoor.lock to compare with Gradle")?;
    check(root, &l)?;
    let mut p = load(root)?;
    crate::with_tests(&mut p);
    if let Some(why) = l.stale(&p) { return Err(format!("tandoor.lock is stale: {why}")); }
    let read = |file: &Path| -> Res<Value> {
        serde_json::from_slice(&fs::read(file).map_err(files::err(file))?).map_err(|e| format!("{}: {e}", file.display()))
    };
    if android_only != (l.list("import scope") == ["android"]) {
        return Err("check scope differs from tandoor.lock. Use the same --android-only setting as import".into());
    }
    let mut m = if let Some(file) = model {
        read(file)?
    } else {
        let dir = crate::engine::out_dir(root).join(format!("check-{}", files::unique()));
        fs::create_dir(&dir).map_err(files::err(&dir))?;
        let file = dir.join("gradle.json");
        let mut how = how.clone();
        let apps = solve::apps(&p);
        if how.variant.is_none() && apps.iter().any(|a| tandoor_only.iter().any(|t| t == a)) {
            how.variant = Some(p.default_variant.clone().ok_or("Gradle does not have the application to take a variant from. Pass --variant NAME")?);
        }
        let result = ask_gradle(root, &file, !apps.is_empty(), &how, out).and_then(|()| read(&file));
        files::remove(&dir)?;
        result?
    };
    check_tandoor_only(tandoor_only, &p, &m)?;
    if android_only { scope_model(&mut m)?; }
    let modules = m["modules"].as_array().filter(|a| !a.is_empty()).ok_or("missing Gradle modules")?;
    let v = m["variant"].as_str().ok_or("missing Gradle variant")?;
    let name = if v.is_empty() { "main" } else { v };
    if let Some(requested) = &how.variant {
        if requested != name { return Err(format!("Gradle model describes {name}, expected {requested}")); }
    }
    let dirs = included_dirs(&m);
    let shared = || real(&p).filter(|x| !tandoor_only.contains(&x.path));
    for module in shared() {
        if !in_model(&m, &module.path) {
            return Err(format!("{0}: module is missing from the Gradle model. If only Tandoor should build it, pass --tandoor-only {0}", module.path));
        }
    }
    check_library_variants(tandoor_only, &p, &m, v)?;
    if model.is_some() && m["gradleInputs"] != inputs(root, shared().map(|x| x.dir.as_str()).chain(dirs.iter().map(String::as_str)))? {
        return Err("saved model does not match the Gradle inputs. Run tandoor check --gradle".into());
    }
    for (path, variant) in targets(&p, v, &m)? {
        if tandoor_only.contains(&path) { continue; }
        // Target-specific paths are checked together in Lock::against.
        if p.module(&path).is_some_and(|m| m.kotlin.kmp.is_some()) { continue; }
        let target = modules.iter().find(|x| x["path"] == path).ok_or_else(|| format!("missing Gradle target {path}"))?;
        if target["variant"].as_str().unwrap_or("") != variant {
            return Err(format!("{path}: Gradle target does not describe variant {variant}"));
        }
        for kind in ["compile", "runtime"] {
            // The solver omits empty compile lists (e.g. a JDK-only processor)
            // but always records runtime to identify the locked variant.
            if kind == "compile" && target[kind].as_array().is_some_and(Vec::is_empty) { continue; }
            if !l.lists.contains_key(&lock::key(kind, &path, &variant)) {
                return Err(format!("tandoor.lock has no {kind} class path for {path} {variant}"));
            }
        }
    }
    jvm::check_model(&l, &m)?;
    let (more, order) = l.against_project(&m, &p);
    let (gaps, advice) = differences(&m, &p, &l, more, tandoor_only);
    let ok = gaps.is_empty() && order.is_empty();
    let mut messages = gaps.clone();
    messages.extend(order.iter().map(|entry| format!("different class path order: {entry}")));
    let message = format!("Tandoor differs from Gradle for {name}:\n{}", list(&messages));
    if how.json {
        let mut report = serde_json::json!({"ok":ok, "variant":name, "gaps":gaps, "order":order, "advice":advice});
        if !tandoor_only.is_empty() { report["tandoorOnly"] = tandoor_only.into(); }
        if !ok {
            let errors = crate::Problem::all(root, &message).iter().map(crate::Problem::json).collect::<Vec<_>>();
            report["errors"] = errors.into();
        }
        out('o', &report.to_string());
        if !ok { return Err(String::new()); }
    } else {
        for note in &advice { out('o', note); }
        if !tandoor_only.is_empty() { out('o', &format!("Not compared, because Gradle does not have them: {}", tandoor_only.join(", "))); }
        if !ok { return Err(message); }
        out('o', &format!("The build files and tandoor.lock match the Gradle model for {name}"));
    }
    Ok(())
}

/// What Tandoor would build against what Gradle did.
fn compare(root: &Path, m: &Value, accept: bool, android_only: bool, how: &How, out: &Out) -> Res<()> {
    let mut p = load(root)?; crate::with_tests(&mut p); let v = m["variant"].as_str().unwrap_or("").to_string();
    if android_only && p.modules.iter().any(|x| x.features.desktop_application.is_some() ||
        x.kotlin.kmp.as_ref().is_some_and(|k| k.target != "android")) {
        return Err("existing XDL contains non-Android targets. Import in a fresh checkout".into());
    }
    let targets = targets(&p, &v, m)?;
    let mut pending = Lock::default();
    pending.lists.insert("import".into(), vec!["pending".into()]);
    let mut how = how.clone();
    for x in m["modules"].as_array().into_iter().flatten() {
        // KMP exposes its device compilation on the Android target, not
        // as a top-level androidTest classpath. Lock it during scoped debug
        // import so CI can assemble every suite without rewriting the lock.
        let kmp_device = android_only && v == "debug" && x["kind"] == "kmpLibrary"
            && x["kmp"]["targets"]["android"]["deviceTest"] == true;
        if kmp_device || x["deviceCompile"].is_array() || x["deviceRuntime"].is_array() || x["kind"] == "androidTest" {
            if let Some(path) = x["path"].as_str() {
                let mv = x["variant"].as_str().unwrap_or(&v).to_string();
                how.instrument.insert((path.to_string(), mv));
            }
        }
    }
    let mut l = write_lock(root, &mut p, &pending, targets.into_iter().collect(), &how, out)?;
    let (more, order) = l.against_project(m, &p);
    let dirs = included_dirs(m);
    let has_license_meta = m["modules"].as_array().into_iter().flatten().any(|x| x["licensee"].is_object() || x["aboutLibraries"].is_object());
    if more.is_empty() && has_license_meta &&
        m["gradleInputs"] == inputs(root, p.modules.iter().filter(|m| !m.is_synthetic()).map(|m| m.dir.as_str()).chain(dirs.iter().map(String::as_str)))? {
        for x in m["modules"].as_array().into_iter().flatten().filter(|x| x["licensee"].is_object()) {
            let Some(module) = x["path"].as_str().and_then(|name| p.module(name)) else { continue };
            if let Some((key, rows)) = crate::licensee::metadata(x, module, &l) {
                l.lists.insert(key, rows);
            }
        }
        for x in m["modules"].as_array().into_iter().flatten().filter(|x| x["aboutLibraries"].is_object()) {
            let Some(module) = x["path"].as_str().and_then(|name| p.module(name)) else { continue };
            if let Some((key, rows)) = crate::aboutlibraries::metadata(x, module, &l, root) {
                l.lists.insert(key, rows);
            }
        }
        // Keep the inspected metadata available even if another gap blocks import.
        files::write(&root.join(lock::FILE), l.text().as_bytes())?;
    }
    let (mut gaps, advice) = differences(m, &p, &l, more, &[]);
    if android_only {
        l.lists.insert("import scope".into(), vec!["android".into()]);
        gaps.extend(order.iter().map(|item| format!("different class path order: {item}")));
        if !how.json { out('o', "Android-only comparison. Desktop and native targets are outside this import."); }
    }
    if !how.json { for note in &advice { out('o', note); } }
    if !how.json && !order.is_empty() { out('o', &format!("In another order than Gradle's, which only matters if two libraries have the same class:\n{}", list(&order))); }
    if gaps.is_empty() && !how.json { out('o', if order.is_empty() { "Tandoor takes the same as Gradle: every class path has the same libraries, versions, files and order" } else { "Tandoor takes the same as Gradle: every class path has the same libraries, versions and files" }); }
    else if !accept && !gaps.is_empty() {
        let message = if android_only { format!("Android-only import differs from Gradle:\n{}", list(&gaps)) } else { format!("Tandoor would build something else than Gradle here:\n{}\nSay it in the build files where Tandoor has words for it. To go on anyway: `tandoor import --model .tandoor/gradle.json --accept-gaps`; then every build names these differences.", list(&gaps)) };
        if !how.json || advice.is_empty() { return Err(message); }
        let errors = crate::Problem::all(root, &message).iter().map(crate::Problem::json).collect::<Vec<_>>();
        out('o', &serde_json::json!({"ok":false, "errors":errors, "advice":advice}).to_string());
        return Err(String::new());
    }
    if !gaps.is_empty() { l.lists.insert("gaps".into(), gaps); }
    if !dirs.is_empty() { l.lists.insert("included builds".into(), dirs); }
    let recorded_variant = if v.is_empty() { "main".to_string() } else { v };
    let stamp = comparison_stamp(&p, &l, m["gradleInputs"].as_str().unwrap_or("unknown"));
    l.lists.insert("import".into(), vec![recorded_variant, stamp]);
    if l.list("gaps").is_empty() && order.is_empty() && l.list("import")[1] != "unknown" {
        jvm::record(&mut l, m);
    }
    files::write(&root.join(lock::FILE), l.text().as_bytes())?;
    if how.json {
        out('o', &serde_json::json!({"ok":true, "variant":l.list("import")[0], "gaps":l.list("gaps"), "order":order, "advice":advice}).to_string());
    }
    Ok(())
}

const PENDING: &str = ".tandoor/import-pending";

pub fn check(root: &Path, l: &Lock) -> Res<()> {
    if root.join(PENDING).try_exists().map_err(files::err(&root.join(PENDING)))? || l.list("import").first().is_some_and(|s| s == "pending") {
        return Err("the last import did not pass its comparison with Gradle. Fix the differences and run `tandoor import` again before building or locking".into());
    }
    Ok(())
}

/// Only project build inputs, never a user's Gradle home, generated outputs or local properties.
fn inputs<'a>(root: &Path, modules: impl Iterator<Item = &'a str>) -> Res<String> {
    fn collect(dir: &Path, tree: bool, paths: &mut std::collections::BTreeSet<PathBuf>) -> Res<()> {
        if !dir.is_dir() { return Ok(()); }
        for entry in fs::read_dir(dir).map_err(files::err(dir))? {
            let e = entry.map_err(files::err(dir))?;
            let p = e.path();
            let n = e.file_name(); let n = n.to_string_lossy();
            if e.file_type().map_err(files::err(&p))?.is_dir() {
                if (tree || matches!(n.as_ref(), "gradle" | "build-logic" | "buildSrc" | "build-plugin" | "plugins")) && !n.starts_with('.') && n != "build" {
                    collect(&p, true, paths)?;
                }
            } else if n.ends_with(".gradle") || n.ends_with(".gradle.kts") || matches!(n.as_ref(), "gradle.properties" | "versions.properties" | "refreshVersions-extra-rules.txt" | "gradle.lockfile")
                || tree && ["kt","java","groovy","toml","properties","kts"].contains(&p.extension().and_then(|s| s.to_str()).unwrap_or("")) {
                paths.insert(p);
            }
        }
        Ok(())
    }
    let mut paths = std::collections::BTreeSet::new();
    collect(root, false, &mut paths)?;
    // A build script can apply Google Services only when this file exists.
    // Its contents are resource inputs and never belong in the import stamp.
    let mut services = std::collections::BTreeSet::new();
    for dir in modules {
        let dir = root.join(dir);
        collect(&dir, false, &mut paths)?;
        let file = dir.join("google-services.json");
        if file.try_exists().map_err(files::err(&file))? { services.insert(file); }
    }
    // Build scripts sometimes read project data outside conventional Gradle
    // paths. Track explicitly listed files without scanning the source tree.
    let manifest = root.join("gradle/tandoor-inputs.txt");
    if manifest.try_exists().map_err(files::err(&manifest))? {
        let base = root.canonicalize().map_err(files::err(root))?;
        let checked = |file: &Path| -> Res<()> {
            let dest = file.canonicalize().map_err(files::err(file))?;
            if !dest.starts_with(&base) || !dest.is_file() || dest.ends_with("local.properties") {
                return Err("gradle/tandoor-inputs.txt must reference regular project files, excluding local.properties".into());
            }
            Ok(())
        };
        checked(&manifest)?;
        let entries = fs::read_to_string(&manifest).map_err(files::err(&manifest))?;
        paths.insert(manifest);
        for (i, line) in entries.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            let path = Path::new(line);
            if !path.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                return Err(format!("gradle/tandoor-inputs.txt line {} needs a project-relative file", i + 1));
            }
            let file = root.join(path);
            checked(&file)?;
            paths.insert(file);
        }
    }
    let mut parts = vec![];
    for f in services {
        parts.push(format!("Google Services {}", f.strip_prefix(root).unwrap_or(&f).display()));
    }
    for f in paths {
        parts.push(f.strip_prefix(root).unwrap_or(&f).to_string_lossy().into_owned());
        parts.push(files::sha256(&f)?);
    }
    Ok(crate::engine::hash(parts))
}

/// Gradle reports resolved Copy inputs, not the property expressions behind them.
/// Bind the comparison to the ordered selections checked against that model. Only
/// hash values consumed by asset rules, never the whole local.properties file.
/// File contents are ordinary build inputs and may change without reimporting.
fn comparison_stamp(p: &Project, lock: &Lock, gradle: &str) -> String {
    if gradle == "unknown" { return gradle.into(); }
    let mut parts = vec![gradle.to_string()];
    for m in p.modules.iter().filter(|m| !m.is_synthetic() && crate::instrument::target(m).is_none()) {
        if let Some(g) = &m.features.google_services {
            parts.push(format!("{} googleServices", m.path));
            if !g.optional_in.is_empty() { parts.push(format!("{} googleServices optional in {:?}", m.path, g.optional_in)); }
        }
        if let Some(a) = m.android.as_ref().filter(|a| a.compile_sdk_minor.is_some()) {
            parts.push(serde_json::json!(["platform", m.path, a.platform()]).to_string());
        }
        if m.android.as_ref().is_some_and(|a| !a.android_resources) {
            parts.push(format!("{} no Android resources", m.path));
        }
        if let Some(c) = &m.features.compose_resources {
            parts.push(serde_json::json!(["composeResources", m.path, c.package, c.class_name, c.public]).to_string());
            if let Some(dir) = &c.source_directory {
                parts.push(serde_json::json!(["composeResourcesDirectory", m.path, dir]).to_string());
            }
        }
        if let Some(k) = &m.kotlin.kmp {
            for test in [false, true] {
                let sets = k.sets(test);
                let edges = k.refines(test);
                if sets != tandoor_xdl::project::Kmp::standard(k.target, test) || edges.len() + 1 != sets.len() {
                    parts.push(serde_json::json!(["sourceSets", m.path, test, sets, edges]).to_string());
                }
            }
        }
        for step in &m.steps { parts.push(format!("{} step {step:?}", m.path)); }
        // A relock can change a local plugin or a transitive tool JAR without
        // changing a Gradle file. Options are ordered and can repeat.
        for plugin in &m.features.compiler_plugins {
            let mut sums = vec![];
            if let Some(dep) = &plugin.dep {
                for part in lock.parts(&lock::compiler_plugin(dep)) {
                    if let Some(files) = lock.libraries.get(part) {
                        sums.extend(files.iter().map(|entry| &entry.sum));
                    }
                }
            } else {
                sums.extend(lock.list(&lock::local_plugin(m, &plugin.id)));
            }
            parts.push(serde_json::json!([if plugin.tests_only { "testCompilerPlugin" } else { "compilerPlugin" }, m.path, plugin.id, plugin.options, sums]).to_string());
            if let Some(outputs) = &plugin.outputs { parts.push(serde_json::json!(["compilerPluginOutputs", m.path, plugin.id, outputs]).to_string()); }
        }
        let Some(a) = &m.android else { continue };
        // Cover overrides as well. A missing property in an inactive flavor
        // must not prevent importing a variant that doesn't use it.
        let groups = std::iter::once(("main", "", &a.generated_assets, a.build_config.as_deref().unwrap_or_default()))
            .chain(a.flavors.iter().map(|f| ("flavor", f.name.as_str(), &f.generated_assets, f.build_config.as_slice())))
            .chain(a.build_types.iter().map(|b| ("buildType", b.name.as_str(), &b.generated_assets, b.build_config.as_slice())));
        for (kind, scope, rules, fields) in groups {
            for field in fields {
                if let tandoor_xdl::project::ConstantValue::AssetNames(rule) = &field.value {
                    parts.push(serde_json::json!([m.path, kind, scope, field.name, rule]).to_string());
                }
            }
            for (name, rule) in rules {
                let sources: Vec<_> = rule.from.iter().map(|s| p.outside.text(s).ok()).collect();
                let list = rule.from_list.as_ref().map(|s| p.outside.text(s).ok());
                let prop = rule.from_property.as_deref().map(|key| {
                    let root_prop = p.outside.property(key).map(str::to_string);
                    let mod_local = match tandoor_xdl::outside::Outside::module_local_property(&p.root, &m.dir, key) {
                        Ok(val) => ("ok", val),
                        Err(_) => ("err", None),
                    };
                    (root_prop, mod_local)
                });
                parts.push(serde_json::json!([m.path, kind, scope, name, rule.source_dir, sources,
                    rule.from_list.is_some(), list, rule.from_property, prop,
                    rule.into, rule.include, rule.exclude, rule.flatten]).to_string());
            }
        }
    }
    if parts.len() == 1 { gradle.into() } else { crate::engine::hash(parts) }
}

// An imported plain variant was compared with just the module-root JSON.
// Recheck negative inputs even when using a saved model or a locked build.
pub(crate) fn google_inputs(root: &Path, m: &Module, variant: &str) -> Res<()> {
    if m.features.google_services.is_none() || m.kind != ModuleKind::AndroidApplication || m.is_synthetic() { return Ok(()); }
    let capital = match variant {
        "debug" => "Debug",
        "release" => "Release",
        "nonMinifiedRelease" => "NonMinifiedRelease",
        _ => return Ok(()),
    };
    // Presence of the file is part of the import stamp, which reports a change on its own.
    if m.variants().iter().any(|v| v.name == variant && m.without_google_services(root, v)) { return Ok(()); }
    let dir = root.join(&m.dir);
    let changed = || format!("{}: Google Services needs only the module-root google-services.json. Run `tandoor import` again", m.path);
    if !dir.join("google-services.json").is_file() { return Err(changed()); }
    // 4.6.0 also probes src/ and the capitalized build type. Native
    // generation additionally searches src/main.
    for set in ["", "main", variant, capital] {
        let f = dir.join("src").join(set).join("google-services.json");
        if f.try_exists().map_err(files::err(&f))? { return Err(changed()); }
    }
    if variant == "debug" {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        if std::env::var_os("ORG_GRADLE_PROJECT_firebase.appcheck.configFile").is_some()
            || !no_app_check(home.as_deref().map(Path::new), xdg.as_deref().map(Path::new)) {
            return Err(format!("{}: Google Services debug requires absent App Check configuration. Run `tandoor import` again", m.path));
        }
    }
    Ok(())
}

fn no_app_check(home: Option<&Path>, xdg: Option<&Path>) -> bool {
    let Some(home) = home.filter(|p| p.is_absolute()) else { return false; };
    let absent = |dir: &Path| dir.is_absolute() && matches!(dir.join("configstore/firebase-appcheck.json").try_exists(), Ok(false));
    absent(&home.join(".config")) && xdg.is_none_or(|p| p.as_os_str().is_empty() || absent(p))
}

pub fn warnings(p: &Project, l: &Lock, v: &str) -> Res<Vec<String>> {
    import_notes(p, l, v, std::env::var("TANDOOR_STRICT_IMPORT").as_deref() == Ok("1"))
}

/// The lock can be current for Tandoor while its Gradle comparison is out of date.
/// Projects written directly in XDL have no import record to check.
pub(crate) fn import_notes(p: &Project, l: &Lock, v: &str, strict: bool) -> Res<Vec<String>> {
    let mut notes: Vec<_> = l.list("gaps").iter().map(|g| format!("not as Gradle builds it: {g}")).collect();
    let licensee = p.modules.iter().any(|m| m.android.as_ref().is_some_and(|a| a.licensee_asset.is_some()));
    let about_libs = p.modules.iter().any(|m| m.android.as_ref().is_some_and(|a| a.about_libraries_resource.is_some()));
    if licensee && !matches!(l.list("import"), [_, stamp] if stamp != "unknown") {
        return Err("Licensee requires a current Gradle comparison. Run `tandoor import` again".into());
    }
    if about_libs && !matches!(l.list("import"), [_, stamp] if stamp != "unknown") {
        return Err("AboutLibraries requires a current Gradle comparison. Run `tandoor import` again".into());
    }
    let effective_v = if v.is_empty() { "main" } else { v };
    if let [variant, stamp] = l.list("import") {
        for m in &p.modules { google_inputs(&p.root, m, effective_v)?; }
        if variant != effective_v { notes.push(format!("only {variant} was compared with Gradle. Run `tandoor import --variant {effective_v}` to check this variant")); }
        if stamp == "unknown" { notes.push("this model has no record of Gradle's inputs. Run `tandoor import` to check them".into()); }
        else if comparison_stamp(p, l, &inputs(&p.root, p.modules.iter().filter(|m| !m.is_synthetic()).map(|m| m.dir.as_str()).chain(l.list("included builds").iter().map(String::as_str)))?) != *stamp {
            if licensee { return Err("Gradle inputs for Licensee changed. Run `tandoor import` again".into()); }
            if about_libs { return Err("Gradle inputs for AboutLibraries changed. Run `tandoor import` again".into()); }
            notes.push("Gradle build files have changed or source sets, generated assets or compiler plugin inputs differ since the comparison. Run `tandoor import` again".into());
        }
    } else if strict && l.lists.contains_key("import") {
        notes.push("tandoor.lock has an incomplete Gradle comparison. Run `tandoor import` again".into());
    }
    if strict && !notes.is_empty() {
        return Err(format!("TANDOOR_STRICT_IMPORT=1 requires a current Gradle comparison without gaps.\n{}", list(&notes)));
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_survives_reopening_and_removing_the_lock() {
        let root = std::env::temp_dir().join(files::unique());
        let mut l = Lock::default();
        l.lists.insert("import".into(), vec!["pending".into()]);
        assert!(check(&root, &Lock::parse(&l.text()).unwrap()).is_err());
        files::write(&root.join(PENDING), b"").unwrap();
        assert!(check(&root, &Lock::default()).is_err());
        files::remove(&root.join(PENDING)).unwrap();
        assert!(check(&root, &Lock::default()).is_ok());
        files::remove(&root).unwrap();
    }

    #[test]
    fn variant_and_gradle_inputs_are_checked_independently() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", "project { name \"sample\", tools { kotlin \"2.3.0\" } }");
        write("app/tandoor.xdl", "jvmLibrary { java 17 }");
        write("app/build.gradle.kts", "plugins {}");
        write("buildSrc/src/main/kotlin/Settings.kt", "val x = 1");
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let mut l = Lock::default();
        l.lists.insert("import".into(), vec!["demoDebug".into(), inputs(&root, ["app"].into_iter()).unwrap()]);
        let l = Lock::parse(&l.text()).unwrap();
        write("app/src/main/kotlin/A.kt", "class A");
        write("buildSrc/build/Foo.kt", "class Foo");
        assert!(import_notes(&p, &l, "demoDebug", false).unwrap().is_empty());
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap().is_empty());
        assert_eq!(import_notes(&p, &l, "release", false).unwrap().len(), 1);
        assert!(import_notes(&p, &l, "release", true).unwrap_err().contains("--variant release"));
        write("refreshVersions-extra-rules.txt", "rule");
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap_err().contains("build files have changed"));
        files::remove(&root.join("refreshVersions-extra-rules.txt")).unwrap();
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap().is_empty());
        let config = "plugins/src/main/kotlin/config/BuildTimeConfig.kt";
        write(config, "object BuildTimeConfig { const val NAME = \"new\" }");
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap_err().contains("build files have changed"));
        files::remove(&root.join(config)).unwrap();
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap().is_empty());
        write("buildSrc/src/main/kotlin/Settings.kt", "val x = 2");
        assert_eq!(import_notes(&p, &l, "release", false).unwrap().len(), 2);
        assert!(import_notes(&p, &l, "demoDebug", true).unwrap_err().contains("build files have changed"));
        files::remove(&root).unwrap();
    }

    #[test]
    fn google_services_checks_layout_without_recording_configuration_contents() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project { name "sample", tools { kotlin "2.3.0" } }"#);
        write("app/tandoor.xdl", r#"androidApplication { compileSdk 36, minSdk 24, applicationId "a.app", namespace "a.app" }"#);
        let read = || tandoor_xdl::load(&root, &[]).unwrap();
        let stamp = || inputs(&root, ["app"].into_iter()).unwrap();
        let imported = |p: &Project| {
            let mut lock = Lock::default();
            let expected = comparison_stamp(p, &lock, &stamp());
            lock.lists.insert("import".into(), vec!["release".into(), expected]);
            lock
        };
        let plain = read();
        let before = imported(&plain);
        let json = "app/google-services.json";
        write(json, "first");
        assert!(import_notes(&plain, &before, "release", true).is_err());
        write("app/tandoor.xdl", r#"androidApplication { compileSdk 36, minSdk 24, applicationId "a.app", namespace "a.app", googleServices {} }"#);
        let p = read();
        let lock = imported(&p);
        assert!(import_notes(&plain, &lock, "release", true).is_err());
        write(json, "second");
        write("app/src/debug/google-services.json", "other variant");
        assert!(import_notes(&p, &lock, "release", true).unwrap().is_empty());
        for set in ["src", "src/main", "src/release", "src/Release"] {
            let path = format!("app/{set}/google-services.json");
            write(&path, "override");
            assert!(import_notes(&p, &lock, "release", false).unwrap_err().contains("Google Services"));
            assert!(import_notes(&p, &Lock::default(), "release", true).unwrap().is_empty());
            files::remove(&root.join(path)).unwrap();
        }
        files::remove(&root.join(json)).unwrap();
        assert!(import_notes(&p, &lock, "release", true).is_err());
        assert!(import_notes(&plain, &before, "release", true).unwrap().is_empty());
        files::remove(&root).unwrap();
    }

    #[test]
    fn optional_google_services_keep_the_import_stamp_and_every_other_check() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project { name "sample", tools { kotlin "2.3.0" } }"#);
        let read = |services: &str| {
            write("app/tandoor.xdl", &format!(r#"androidApplication {{ compileSdk 36, minSdk 24, applicationId "a.app", namespace "a.app", googleServices {{ {services} }} }}"#));
            tandoor_xdl::load(&root, &[]).unwrap()
        };
        let stamp = |p: &Project| comparison_stamp(p, &Lock::default(), &inputs(&root, ["app"].into_iter()).unwrap());
        let imported = |p: &Project, v: &str| {
            let mut lock = Lock::default();
            lock.lists.insert("import".into(), vec![v.into(), stamp(p)]);
            lock
        };
        let strict = read("");
        assert!(google_inputs(&root, strict.module(":app").unwrap(), "debug").is_err());
        let p = read("optionalIn [:debug]");
        let app = p.module(":app").unwrap();
        // Projects imported before keep their stamp; saying optionalIn needs a new comparison.
        assert_eq!(stamp(&strict), crate::engine::hash([inputs(&root, ["app"].into_iter()).unwrap(), ":app googleServices".into()]));
        assert_ne!(stamp(&strict), stamp(&p));
        assert!(google_inputs(&root, app, "debug").is_ok());
        assert!(google_inputs(&root, app, "release").is_err());
        let without = imported(&p, "debug");
        assert!(import_notes(&p, &without, "debug", true).unwrap().is_empty());
        // An override alone is no missing file.
        write("app/src/debug/google-services.json", "{}");
        assert!(google_inputs(&root, app, "debug").is_err());
        files::remove(&root.join("app/src/debug/google-services.json")).unwrap();
        // The file appearing or disappearing makes the comparison stale, as ever.
        write("app/google-services.json", "{}");
        assert!(import_notes(&p, &without, "release", true).is_err());
        let with = imported(&p, "release");
        assert!(import_notes(&p, &with, "release", true).unwrap().is_empty());
        files::remove(&root.join("app/google-services.json")).unwrap();
        assert!(import_notes(&p, &with, "debug", true).unwrap_err().contains("build files have changed"));
        files::remove(&root).unwrap();
    }

    #[test]
    fn google_services_rechecks_non_minified_release_inputs() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project { name "sample", tools { kotlin "2.3.0" } }"#);
        write("app/tandoor.xdl", r#"androidApplication { compileSdk 36, minSdk 24, applicationId "a.app", namespace "a.app", googleServices {} }"#);
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let variant = "nonMinifiedRelease";
        let json = "app/google-services.json";
        write(json, "initial");
        let stamp = inputs(&root, ["app"].into_iter()).unwrap();
        let mut lock = Lock::default();
        let expected = comparison_stamp(&p, &lock, &stamp);
        lock.lists.insert("import".into(), vec![variant.into(), expected]);
        // A release fallback does not make this variant consume src/release.
        write("app/src/release/google-services.json", "other variant");
        write(json, "updated");
        assert!(import_notes(&p, &lock, variant, true).unwrap().is_empty());
        for set in ["src", "src/main", "src/nonMinifiedRelease", "src/NonMinifiedRelease"] {
            let path = format!("app/{set}/google-services.json");
            write(&path, "override");
            assert!(import_notes(&p, &lock, variant, false).unwrap_err().contains("Google Services"));
            files::remove(&root.join(path)).unwrap();
            assert!(import_notes(&p, &lock, variant, true).unwrap().is_empty());
        }
        files::remove(&root.join(json)).unwrap();
        assert!(import_notes(&p, &lock, variant, false).unwrap_err().contains("Google Services"));
        files::remove(&root).unwrap();
    }

    #[test]
    fn google_services_rechecks_both_debug_app_check_locations() {
        let root = std::env::temp_dir().join(files::unique());
        let xdg = root.join("xdg");
        assert!(!no_app_check(None, None));
        for config in [&xdg, &root.join(".config")] {
            let file = config.join("configstore/firebase-appcheck.json");
            assert!(no_app_check(Some(&root), Some(&xdg)));
            files::write(&file, b"").unwrap();
            assert!(!no_app_check(Some(&root), Some(&xdg)));
            files::remove(&file).unwrap();
        }
        files::remove(&root).unwrap();
    }

    #[test]
    fn extra_script_inputs_are_relative_and_fail_closed() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        let digest = || inputs(&root, std::iter::empty());
        let manifest = "gradle/tandoor-inputs.txt";
        write("app/version/version.properties", "VERSION=1");
        let original = digest().unwrap();
        write(manifest, "# release version\n\napp/version/version.properties\n");
        let listed = digest().unwrap();
        assert_ne!(original, listed);
        write("app/version/version.properties", "VERSION=2");
        assert_ne!(listed, digest().unwrap());
        write("local.properties", "ignored");
        for bad in ["../outside", "/etc/hosts", "missing", "local.properties", "app/version"] {
            write(manifest, bad);
            assert!(digest().is_err(), "{bad}");
        }
        #[cfg(unix)] {
            std::os::unix::fs::symlink("/etc/hosts", root.join("link")).unwrap();
            write(manifest, "link");
            assert!(digest().is_err());
        }
        files::remove(&root).unwrap();
    }

    #[test]
    fn relocking_cannot_reapprove_compiler_plugin_bytes_or_options() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project { name "sample", tools { kotlin "2.3.0" } }"#);
        let module = r#"jvmLibrary { compilerPlugins [
            { id "test.plugin", jar "tool.jar", options ["item=a", "item=b"] }
        ] }"#;
        write("lib/tandoor.xdl", module);
        write("lib/tool.jar", "original");
        let read = || tandoor_xdl::load(&root, &[]).unwrap();
        let mut lock = Lock::default();
        lock.pin_plugins(&read()).unwrap();
        let gradle = inputs(&root, ["lib"].into_iter()).unwrap();
        let expected = comparison_stamp(&read(), &lock, &gradle);
        lock.lists.insert("import".into(), vec!["main".into(), expected]);
        assert!(!lock.text().contains("item="));
        assert!(import_notes(&read(), &lock, "main", true).unwrap().is_empty());
        write("lib/tandoor.xdl", &module.replace("item=a", "item=private"));
        let err = import_notes(&read(), &lock, "main", true).unwrap_err();
        assert!(err.contains("compiler plugin") && !err.contains("private"));
        write("lib/tandoor.xdl", module);
        write("lib/tool.jar", "replacement");
        lock.pin_plugins(&read()).unwrap();
        assert!(import_notes(&read(), &lock, "main", true).is_err());
        files::remove(&root).unwrap();
    }

    #[test]
    fn changing_compose_source_directory_requires_a_new_comparison() {
        let root = std::env::temp_dir().join(files::unique());
        files::write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.5.0" } }"#).unwrap();
        let stamp = |extra: &str| {
            let xdl = format!(r#"kmpLibrary {{ jvm {{}}, composeResources {{ packageOfResClass "sample.resources"{extra} }} }}"#);
            files::write(&root.join("lib/tandoor.xdl"), xdl.as_bytes()).unwrap();
            comparison_stamp(&tandoor_xdl::load(&root, &[]).unwrap(), &Lock::default(), "same")
        };
        let original = stamp("");
        let custom = stamp(r#", sourceDirectory "art/shared""#);
        assert_ne!(custom, original);
        assert_ne!(custom, stamp(r#", sourceDirectory "art/other""#));
        assert_eq!(original, stamp(""));
        files::remove(&root).unwrap();
    }

    #[test]
    fn comparison_tracks_ordered_asset_selections_without_recording_local_properties() {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project { name "sample", tools { kotlin "2.3.0" } }"#);
        write("app/tandoor.xdl", r#"androidLibrary {
          namespace "a.b"
          compileSdk 36
          minSdk 24
          generatedAssets [selected: { sourceDir "items", fromList { localProperty "files", otherwise "" } }]
        }"#);
        write("app/items/a", "one");
        write("app/items/b", "two");
        write("local.properties", "files=b,a");
        let read = || tandoor_xdl::load(&root, &[]).unwrap();
        let gradle = inputs(&root, ["app"].into_iter()).unwrap();
        let mut lock = Lock::default();
        let expected = comparison_stamp(&read(), &lock, &gradle);
        lock.lists.insert("import".into(), vec!["debug".into(), expected]);
        assert!(!lock.text().contains("b,a"));
        let lock = Lock::parse(&lock.text()).unwrap();
        write("local.properties", "files=b,a\nunrelated=ignored");
        write("app/items/a", "edited");
        assert!(import_notes(&read(), &lock, "debug", true).unwrap().is_empty());
        for value in ["files=a,b", "files=", ""] {
            write("local.properties", value);
            let p = read();
            assert_eq!(import_notes(&p, &lock, "debug", false).unwrap().len(), 1);
            let err = import_notes(&p, &lock, "debug", true).unwrap_err();
            assert!(err.contains("generated asset") && !err.contains("a,b"));
            assert_eq!(comparison_stamp(&p, &lock, "unknown"), "unknown");
        }
        // A property that lists files is followed in the module's own local.properties.
        write("app/tandoor.xdl", r#"androidLibrary {
          namespace "a.b"
          compileSdk 36
          minSdk 24
          generatedAssets [selected: { fromProperty "tandoor.test.files" }]
        }"#);
        let stamp = || comparison_stamp(&read(), &lock, &gradle);
        write("app/local.properties", "tandoor.test.files=/a");
        let before = stamp();
        write("app/local.properties", "tandoor.test.files=/a\nunrelated=ignored");
        assert_eq!(stamp(), before);
        write("app/local.properties", "tandoor.test.files=/b");
        assert_ne!(stamp(), before);
        files::remove(&root).unwrap();
    }

    #[test]
    fn strict_import_distinguishes_handwritten_files_from_incomplete_or_accepted_imports() {
        let root = std::env::temp_dir().join(files::unique());
        files::write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.3.0" } }"#).unwrap();
        files::write(&root.join("app/tandoor.xdl"), b"jvmLibrary { java 17 }").unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let check_import = |l: &Lock| import_notes(&p, l, "debug", true);
        assert!(check_import(&Lock::default()).unwrap().is_empty());
        for record in ["[import]\n", "[import]\ndebug\n", "[import]\ndebug\nunknown\n", "[import]\ndebug\nunknown\nextra\n"] {
            assert!(check_import(&Lock::parse(record).unwrap()).unwrap_err().contains("tandoor import"));
        }
        let mut l = Lock::parse("[gaps]\ncustom generator\n").unwrap();
        assert!(check_import(&l).unwrap_err().contains("custom generator"));
        l.lists.insert("import".into(), vec!["debug".into(), inputs(&root, ["app"].into_iter()).unwrap()]);
        assert!(check_import(&l).unwrap_err().contains("custom generator"));
        assert_eq!(import_notes(&p, &l, "debug", false).unwrap(), ["not as Gradle builds it: custom generator"]);
        files::remove(&root).unwrap();
    }

    /// `:core` and `:lib` are in both builds, and Tandoor alone has the application `:app`.
    /// `edit` changes what Gradle reports.
    fn check_shared(tandoor_only: &[&str], android_only: bool, edit: impl Fn(&mut Value)) -> Res<()> {
        let root = std::env::temp_dir().join(files::unique());
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", "project { name \"sample\", defaultVariant \"debug\", tools { kotlin \"2.3.0\" } }");
        write("core/tandoor.xdl", "jvmLibrary { java 17 }");
        write("lib/tandoor.xdl", "androidLibrary { namespace \"a.lib\", compileSdk 36, minSdk 24, java 11 }");
        // Google Services without its file is a difference only where Gradle has the application.
        write("app/tandoor.xdl", "androidApplication {\n applicationId \"a.app\"\n versionCode 1\n versionName \"1\"\n namespace \"a.app\"\n compileSdk 36\n minSdk 24\n java 11\n googleServices {}\n dependencies { implementation [:projects.core, :projects.lib] }\n}");
        write("app/build.gradle.kts", "a leftover that Gradle does not read");
        let mut p = load(&root).unwrap(); crate::with_tests(&mut p);
        let mut l = Lock::default(); l.note(&p);
        for module in [":app", ":lib"] {
            for kind in ["compile", "runtime"] { l.lists.insert(lock::key(kind, module, "debug"), vec![]); }
        }
        for name in [":core", ":core@test"] {
            for kind in ["compile", "runtime"] { l.lists.insert(lock::key(kind, name, ""), vec!["a:b:1".into()]); }
        }
        l.libraries.insert("a:b:1".into(), vec![lock::Entry { file: "b-1.jar".into(), sum: "0".repeat(64), from: String::new(), at: None }]);
        if android_only { l.lists.insert("import scope".into(), vec!["android".into()]); }
        files::write(&root.join(lock::FILE), l.text().as_bytes()).unwrap();
        let libs = serde_json::json!([{"lib":"a:b:1", "files":["b-1.jar"]}]);
        let mut m = serde_json::json!({"variant":"debug", "root":root, "modules":[
            {"path":":core", "dir":"core", "kind":"jvmLibrary", "variant":"", "plugins":[], "declared":{}, "java":17, "compile":libs, "runtime":libs},
            {"path":":lib", "dir":"lib", "kind":"androidLibrary", "variant":"debug", "agp":p.android_plugin.version(), "plugins":[], "declared":{}, "compile":[], "runtime":[],
             "android":{"namespace":"a.lib", "compileSdk":36, "desugar":false, "packaging":{"excludes":tandoor_xdl::convert::EXCLUDES, "merges":tandoor_xdl::convert::MERGES}, "features":{}, "sourceSets":{}}, "effective":{"minSdk":24, "sets":["main", "debug"]}},
        ]});
        m["gradleInputs"] = inputs(&root, ["core", "lib"].into_iter()).unwrap().into();
        edit(&mut m);
        let file = root.join("gradle.json"); files::write(&file, m.to_string().as_bytes()).unwrap();
        let names: Vec<String> = tandoor_only.iter().map(|s| s.to_string()).collect();
        let out: Out = std::sync::Arc::new(|_, _| {});
        let result = verify(android_only, &names, &root, Some(&file), &How { variant: Some("debug".into()), offline: true, ..How::default() }, &out);
        files::remove(&root).unwrap();
        result
    }

    #[test]
    fn modules_that_left_gradle_must_be_named() {
        for android_only in [false, true] {
            check_shared(&[":app"], android_only, |_| {}).unwrap();
            let error = check_shared(&[], android_only, |_| {}).unwrap_err();
            assert!(error.starts_with(":app: module is missing from the Gradle model"), "{error}");
        }
        // A shared module that vanished is not covered by the name of another one.
        let error = check_shared(&[":app"], false, |m| { m["modules"].as_array_mut().unwrap().remove(0); }).unwrap_err();
        assert!(error.starts_with(":core: module is missing from the Gradle model"), "{error}");
        let error = check_shared(&[":app"], false, |m| m["modules"][0]["kind"] = "none".into()).unwrap_err();
        assert!(error.starts_with(":core: module is missing from the Gradle model"), "{error}");
        let error = check_shared(&[":app", ":core"], false, |_| {}).unwrap_err();
        assert!(error.contains("--tandoor-only :core: Gradle has this module too"), "{error}");
        let error = check_shared(&[":app", ":typo"], false, |_| {}).unwrap_err();
        assert!(error.contains("--tandoor-only :typo: the build files have no such module"), "{error}");
        // --android-only drops a module without an Android target, but Gradle still has it.
        let error = check_shared(&[":app", ":core"], true, |m| {
            m["modules"][0]["kind"] = "kmpLibrary".into();
            m["modules"][0]["kmp"] = serde_json::json!({"targets":{"jvm":{}}, "sourceSets":{}});
        }).unwrap_err();
        assert!(error.contains("--tandoor-only :core: Gradle has this module too"), "{error}");
    }

    #[test]
    fn shared_modules_are_compared_as_strictly_without_the_application() {
        let refused = |edit: &dyn Fn(&mut Value), why: &str| {
            let error = check_shared(&[":app"], true, edit).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        };
        refused(&|m| m["modules"][0]["runtime"][0]["lib"] = "a:b:2".into(), "a:b:2");
        refused(&|m| m["modules"][1]["effective"]["minSdk"] = 26.into(), ":lib: ");
        refused(&|m| m["modules"][1]["plugins"] = serde_json::json!(["a.SecretPlugin"]), "SecretPlugin");
        refused(&|m| m["modules"][1]["agp"] = "1.2.3".into(), "the project uses 1.2.3");
        refused(&|m| m["modules"][1]["variant"] = "release".into(), ":lib: Gradle describes variant release, but :app debug uses debug");
        refused(&|m| m["gradleInputs"] = "old".into(), "saved model does not match the Gradle inputs");
        refused(&|m| { let x = serde_json::json!({"path":":new", "dir":"new", "kind":"jvmLibrary"}); m["modules"].as_array_mut().unwrap().push(x); },
            ":new: module is missing from the build files");
    }
}
