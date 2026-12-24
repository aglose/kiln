//! `kiln import`: from a Gradle project to one that Kiln builds, and what is different then.
use crate::{files, gaps, load, lock::{self, Lock}, server::Out, solve, write_lock, How};
use kiln_xdl::{catalog::{self, Catalog}, convert::convert, project::FILE};
use serde_json::Value;
use std::{fs, path::{Path, PathBuf}, process::{Command, Stdio}};

const SCRIPT: &str = include_str!("../../../import/model.init.gradle");
type Res<T> = Result<T, String>;

/// The folder of Gradle's settings: the highest one, since `build-logic` and the like have their own.
fn gradle_root() -> Res<PathBuf> {
    let d = std::env::current_dir().map_err(|e| e.to_string())?;
    d.ancestors().take_while(|d| d.parent().is_some()).filter(|d| ["settings.gradle", "settings.gradle.kts"].iter().any(|f| d.join(f).is_file())).last().map(Path::to_path_buf).ok_or_else(|| format!("no Gradle project here: {} and the folders above have no settings.gradle(.kts)", d.display()))
}

/// Lets the project's own Gradle say what every module ends up with.
fn ask_gradle(root: &Path, to: &Path, how: &How, out: &Out) -> Res<()> {
    let own = root.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" }); let program = if own.is_file() { own } else { PathBuf::from("gradle") };
    let dir = to.parent().unwrap(); fs::create_dir_all(dir).map_err(files::err(dir))?; let script = dir.join("model.init.gradle"); files::write(&script, SCRIPT.as_bytes())?; let _ = fs::remove_file(to);
    if !how.json { out('o', "running this project's Gradle once, to see what its scripts and plugins make of every module"); }
    let mut c = Command::new(&program); c.current_dir(root).args(["kilnModel", "-q", "--console=plain", "--no-configuration-cache", "-Dorg.gradle.isolated-projects=false", "-Dorg.gradle.unsafe.isolated-projects=false", "-Dorg.gradle.configureondemand=false", "-I"]).arg(&script).env("KILN_MODEL", to).stdin(Stdio::null()).stdout(Stdio::null());
    if how.offline { c.arg("--offline"); } match &how.variant { Some(v) => c.env("KILN_VARIANT", v), None => c.env_remove("KILN_VARIANT") };
    let r = c.stderr(Stdio::piped()).output().map_err(|e| format!("{}: {e}", program.display()))?; let _ = fs::remove_file(&script);
    if r.status.success() && to.is_file() { return Ok(()); }
    let e = String::from_utf8_lossy(&r.stderr); let l: Vec<&str> = e.lines().skip_while(|l| !l.starts_with("* What went wrong") && !l.starts_with("FAILURE")).take_while(|l| !l.starts_with("* Try")).collect(); let l = if l.is_empty() { e.lines().collect() } else { l };
    Err(format!("Gradle failed, and without it Kiln cannot see what the project is:\n{}", l.iter().filter(|l| !l.trim().is_empty()).take(25).copied().collect::<Vec<_>>().join("\n")))
}

pub fn import(model: Option<&Path>, accept: bool, how: &How, out: &Out) -> Res<()> {
    let root = match model { Some(_) => crate::root().or_else(|_| gradle_root())?, None => gradle_root()? }; let _guard = crate::alone(&root, out)?;
    let file = match model { Some(m) => m.to_path_buf(), None => { let f = crate::engine::out_dir(&root).join("gradle.json"); ask_gradle(&root, &f, how, out)?; f } };
    let m: Value = serde_json::from_slice(&fs::read(&file).map_err(files::err(&file))?).map_err(|e| format!("{}: {e}", file.display()))?;
    let say = |t: String| if !how.json { out('o', &t); };
    if !root.join(FILE).exists() {
        let toml = root.join(catalog::FILE); let text = match fs::read_to_string(&toml) { Ok(t) => t, Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(), Err(e) => return Err(files::err(&toml)(e)) };
        let done = convert(&m, &Catalog::parse(catalog::FILE, &text).map_err(|e| e.to_string())?)?;
        // Files of somebody else are not overwritten; the project's own comes last, since with it the move counts as made.
        if let Some((f, _)) = done.files.iter().find(|(f, _)| root.join(f).exists()) { return Err(format!("{f} is there already, but no {FILE} at the top; move it away and try again")); }
        for (f, t) in done.files.iter().rev() { files::write(&root.join(f), t.as_bytes())?; }
        say(format!("wrote {} build files, all named {FILE}", done.files.len())); if !done.notes.is_empty() { say(format!("Worth a look:\n{}", list(&together(&done.notes)))); }
    }
    compare(&root, &m, accept, how, out)
}
/// What is the same in many modules is said once: `:a, :b and 5 more: text`.
fn together(l: &[String]) -> Vec<String> {
    let mut by: Vec<(&str, Vec<&str>)> = vec![]; let mut out = vec![];
    for n in l { match n.split_once(": ").filter(|(m, _)| m.starts_with(':') && !m.contains(' ')) { Some((m, t)) => match by.iter_mut().find(|b| b.0 == t) { Some(b) => b.1.push(m), None => by.push((t, vec![m])) }, None => out.push(n.clone()) } }
    let mut said: Vec<String> = by.into_iter().map(|(t, m)| { let more = if m.len() > 4 { m.len() - 3 } else { 0 }; format!("{}{}: {t}", m[..m.len() - more].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }) }).collect(); said.append(&mut out); said
}
fn list(l: &[String]) -> String { l.iter().map(|g| format!("- {g}")).collect::<Vec<_>>().join("\n") }

/// What Kiln would build against what Gradle did.
fn compare(root: &Path, m: &Value, accept: bool, how: &How, out: &Out) -> Res<()> {
    let mut p = load(root)?; crate::with_tests(&mut p); let v = m["variant"].as_str().unwrap_or("").to_string();
    let apps: Vec<(String, String)> = solve::apps(&p).into_iter().filter_map(|a| p.module(a)).filter(|a| a.variants().iter().any(|x| x.name == v)).map(|a| (a.path.clone(), v.clone())).collect(); if apps.is_empty() { return Err(format!("no application has the variant {v}")); }
    let mut l = write_lock(root, &mut p, &Lock::default(), apps.into_iter().collect(), how, out)?; let mut gaps = gaps::find(m, &p); let (more, order) = l.against(m); gaps.extend(more);
    if !order.is_empty() { out('o', &format!("In another order than Gradle's, which only matters if two libraries have the same class:\n{}", list(&order))); }
    if gaps.is_empty() { out('o', if order.is_empty() { "Kiln takes the same as Gradle: every class path has the same libraries, versions, files and order" } else { "Kiln takes the same as Gradle: every class path has the same libraries, versions and files" }); return Ok(()); }
    if !accept { return Err(format!("Kiln would build something else than Gradle here:\n{}\nSay it in the build files where Kiln has words for it. To go on anyway: `kiln import --model .kiln/gradle.json --accept-gaps`; then every build names these differences.", list(&gaps))); }
    l.lists.insert("gaps".into(), gaps); files::write(&root.join(lock::FILE), l.text().as_bytes())
}
