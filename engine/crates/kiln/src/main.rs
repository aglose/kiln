mod build;
mod compile;
mod edit;
mod engine;
mod gaps;
mod files;
mod lock;
mod package;
#[allow(dead_code)] mod reach;
mod sched;
mod server;
mod shape;
mod worker;
use engine::Engine;
use server::Out;
use std::{fs, path::{Path, PathBuf}, process::ExitCode, sync::Arc};

const HELP: &str = "\
kiln build [MODULE] [--variant NAME] [--steps] [--json] [--once]
      build an application; without a module, the only one there is. --steps shows every step that ran, and why.
      --once keeps no process alive afterwards (also when CI is set)
kiln check                  read all build files and report every error
kiln show [MODULE] [--json] the values in effect and where each comes from
kiln edit MODULE [--dry-run] [--expect HASH] OPERATIONS
      change a build file by operations, a JSON list such as [{\"op\":\"add\",\"path\":\"dependencies.implementation\",\"value\":\":libs.junit\"}].
      Nothing is written if the result has an error
kiln fmt [--check] FILE...  bring build files into the usual form
kiln import --model FILE [--accept-gaps]
      write kiln.lock from what Gradle resolved. Refuses when Kiln would build something else than Gradle;
      with --accept-gaps it writes the differences into kiln.lock, and every build names them
kiln stop                   end the process that keeps the compilers warm";

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect(); let out: Out = Arc::new(|k, t| if k == 'e' { eprintln!("{t}") } else { println!("{t}") });
    let here = |out: &Out| match run(&a, &mut None, out) { Ok(()) => 0, Err(e) => { if !e.is_empty() { out('e', &e); } 1 } };
    let code = match a.first().map(String::as_str) {
        Some(c @ ("build" | "stop")) if !a.iter().any(|x| x == "--once") && (c == "stop" || std::env::var_os("CI").is_none_or(|v| v.is_empty())) => match root().and_then(|r| server::ask(&r, &a, c == "build")) { Ok(Some(c)) => c, Ok(None) if c == "stop" => 0, Ok(None) => here(&out), Err(e) => { eprintln!("{e}"); 1 } },
        Some("serve") => match root().and_then(|r| server::serve(&r, |a, e, out| match run(a, e, out) { Ok(()) => 0, Err(x) => { if !x.is_empty() { out('e', &x); } 1 } })) { Ok(()) => 0, Err(e) => { eprintln!("{e}"); 1 } },
        _ => here(&out),
    };
    ExitCode::from(code)
}
/// With `--json` an error, too, is one JSON value on the usual output.
fn run(a: &[String], held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    match go(a, held, out) {
        Err(e) if !e.is_empty() && a.iter().any(|x| x == "--json") => { let v = serde_json::json!({ "ok": false, "errors": Problem::all(&root().unwrap_or_default(), &e).iter().map(Problem::json).collect::<Vec<_>>() }); out('o', &format!("{v:#}")); Err(String::new()) }
        r => r,
    }
}
fn go(a: &[String], held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    let mut plain = vec![]; let mut opt = std::collections::HashMap::new(); let mut i = a.iter();
    while let Some(x) = i.next() { match x.strip_prefix("--") { Some(o @ ("variant" | "model" | "expect")) => { opt.insert(o, i.next().ok_or_else(|| format!("--{o} needs a value"))?.clone()); } Some(o @ ("steps" | "once" | "json" | "check" | "dry-run" | "accept-gaps")) => { opt.insert(o, String::new()); } Some(_) => return Err(format!("unknown option {x}\n{HELP}")), None => plain.push(x.as_str()) } }
    match plain[..] {
        ["shape", ref f @ ..] => { for f in f { out('o', &fs::read(f).map_or("-".into(), |b| shape::kotlin(&b).to_hex().to_string())); } Ok(()) }
        ["import"] => { let m = opt.get("model").ok_or("kiln import needs --model FILE for now")?; import(&root()?, Path::new(m), opt.contains_key("accept-gaps"), out) }
        ["build", ref m @ ..] if m.len() < 2 => build(&root()?, m.first().copied(), opt.get("variant").map(String::as_str), opt.contains_key("steps"), opt.contains_key("json"), held, out),
        ["check"] => edit::check(&root()?, opt.contains_key("json"), out),
        ["show", ref m @ ..] if m.len() < 2 => edit::show(&root()?, m.first().copied(), opt.contains_key("json"), out),
        ["fmt", ref f @ ..] if !f.is_empty() => edit::fmt(f, opt.contains_key("check")),
        ["edit", m, ops] => edit::change(&root()?, m, ops, opt.get("expect").map(String::as_str), opt.contains_key("dry-run"), out),
        _ => Err(HELP.into()),
    }
}
/// The folder of the project: this one or the closest above whose kiln.xdl holds the project.
fn root() -> Result<PathBuf, String> {
    let d = std::env::current_dir().map_err(|e| e.to_string())?;
    d.ancestors().filter(|d| fs::read_to_string(d.join(kiln_xdl::project::FILE)).is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("project")))).next().map(Path::to_path_buf).ok_or_else(|| format!("no project here: {} and the folders above have no kiln.xdl with a `project`", d.display()))
}
fn load(root: &Path) -> Result<kiln_xdl::project::Project, String> { edit::all(kiln_xdl::load(root, &[])) }
fn import(root: &Path, model: &Path, accept: bool, out: &Out) -> Result<(), String> {
    let p = load(root)?; let m = serde_json::from_slice(&fs::read(model).map_err(files::err(model))?).map_err(|e| format!("{}: {e}", model.display()))?;
    let gaps = gaps::find(&m, &p);
    if !gaps.is_empty() && !accept { return Err(format!("Kiln would build something else than Gradle here:\n{}\nSay it in the build files where Kiln has words for it. To go on anyway: `kiln import --accept-gaps`; then every build names these differences.", gaps.iter().map(|g| format!("- {g}")).collect::<Vec<_>>().join("\n"))); }
    let mut l = lock::Lock::of_model(&m, &p, &files::Store::open())?; if !gaps.is_empty() { l.lists.insert("gaps".into(), gaps); } files::write(&root.join(lock::FILE), l.text().as_bytes())?; out('o', &format!("wrote {} with {} libraries", lock::FILE, l.libraries.len())); Ok(())
}
fn build(root: &Path, module: Option<&str>, variant: Option<&str>, steps: bool, json: bool, held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    let t = std::time::Instant::now();
    // Two builds must not write the same files. The lock ends with this function or this process.
    let d = engine::out_dir(root); fs::create_dir_all(&d).map_err(files::err(&d))?; let g = d.join("lock"); let guard = fs::File::create(&g).map_err(files::err(&g))?;
    if let Err(fs::TryLockError::WouldBlock) = guard.try_lock() { out('e', "waiting for another build of this project"); guard.lock().map_err(files::err(&g))?; }
    let p = load(root)?; let f = root.join(lock::FILE); let l = lock::Lock::parse(&fs::read_to_string(&f).map_err(|e| format!("{}: {e}. `kiln import` writes it", f.display()))?)?; l.fits(&p)?;
    let app = match module { Some(m) => m.to_string(), None => { let a: Vec<&str> = p.modules.iter().filter(|m| m.kind == kiln_xdl::project::ModuleKind::AndroidApplication).map(|m| m.path.as_str()).filter(|m| !l.list("runtime", m).is_empty()).collect(); match a[..] { [x] => x.into(), _ => return Err(format!("which application? There are: {}", a.join(", "))) } } };
    let m = p.module(&app).ok_or_else(|| format!("there is no module {app}"))?; let name = variant.map(String::from).or(p.default_variant.clone()).unwrap_or_else(|| l.variant.clone());
    let v = m.variants().into_iter().find(|v| v.name == name).ok_or_else(|| format!("{app} has no variant {name}"))?; if l.variant != v.name { return Err(format!("{} was made for {}, not for {}", lock::FILE, l.variant, v.name)); }
    let home = std::env::var_os("KILN_HOME").map(PathBuf::from).or_else(|| Some(fs::canonicalize(std::env::current_exe().ok()?).ok()?.parent()?.join("worker"))).filter(|d| d.join("kiln/Worker.class").is_file()).ok_or("the part of Kiln that runs in Java is missing: it belongs in the folder `worker` beside the program")?;
    let e = match held { Some(e) if e.v.name == v.name && e.usable(&l) => { e.again(p, l, &app)?; e } _ => { *held = None; held.insert(Engine::open(p, l, v, &app, Arc::new(files::Store::open()), home)?) } };
    e.notes.lock().unwrap().extend(e.lock.list("gaps", "").iter().map(|g| format!("not as Gradle builds it: {g}")));
    let r = e.build(&app); let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect(); let secs = t.elapsed().as_secs_f32();
    if json {
        let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
        let v = match &r {
            Ok(b) => serde_json::json!({ "ok": true, "seconds": secs, "apk": b.apk, "planned": b.planned, "steps": b.ran.iter().map(|w| serde_json::json!({ "step": w.step, "why": w.why, "start": w.start, "seconds": w.took })).collect::<Vec<_>>(), "warnings": list(&notes) }),
            Err(f) => serde_json::json!({ "ok": false, "seconds": secs, "failed": f.iter().map(|(s, e)| serde_json::json!({ "step": s, "errors": list(&Problem::all(root, e)) })).collect::<Vec<_>>(), "warnings": list(&notes) }),
        };
        out('o', &format!("{v:#}")); return if r.is_ok() { Ok(()) } else { Err(String::new()) };
    }
    for n in &notes { out('o', &format!("warning: {n}")); }
    let b = r.map_err(|f| f.iter().map(|(s, e)| format!("{s} failed:\n{}", Problem::all(root, e).iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n"))?;
    if steps { for w in &b.ran { out('o', &format!("{:7.2} {:7.2}  {:44} {}", w.start, w.took, w.step, w.why)); } }
    out('o', &format!("{} steps ran of {}, {secs:.2} s\n{}", b.ran.len(), b.planned, b.apk.display())); Ok(())
}
/// A message, taken apart: a compiler writes `file:///root/a/B.kt:59:38 text`, Kiln itself `a/kiln.xdl:5:3: text` and perhaps `  fix: ...` below.
struct Problem { file: Option<String>, line: Option<u32>, column: Option<u32>, text: String, fix: Option<String> }
impl Problem {
    fn of(root: &Path, t: &str) -> Problem {
        let none = || Problem { file: None, line: None, column: None, text: t.into(), fix: None };
        if let [f, l, c, m] = t.splitn(4, ':').collect::<Vec<_>>()[..] { if let (false, Ok(l), Ok(c), Some(m)) = (f.is_empty() || f.contains(' '), l.parse(), c.parse(), m.strip_prefix(' ')) { return Problem { file: Some(f.into()), line: Some(l), column: Some(c), text: m.into(), fix: None }; } }
        let Some((at, text)) = t.strip_prefix("file://").and_then(|r| r.split_once(' ')) else { return none() };
        let mut p = at.rsplitn(3, ':'); let (a, b, c) = (p.next().and_then(|x| x.parse().ok()), p.next(), p.next());
        let (file, line, column) = match (a, b.and_then(|x| x.parse().ok()), b, c) { (Some(col), Some(l), _, Some(f)) => (f.to_string(), Some(l), Some(col)), (Some(l), None, Some(f), None) => (f.to_string(), Some(l), None), (Some(l), None, Some(x), Some(f)) => (format!("{f}:{x}"), Some(l), None), _ => (at.to_string(), None, None) };
        Problem { file: Some(Path::new(&file).strip_prefix(root).map_or(file.clone(), |f| f.to_string_lossy().into_owned())), line, column, text: text.into(), fix: None }
    }
    /// One for each message; lines that belong to the message above stay with it.
    fn all(root: &Path, t: &str) -> Vec<Problem> {
        let mut v: Vec<Problem> = vec![]; for l in t.lines() { match (l.strip_prefix("  fix: "), v.last_mut()) { (Some(f), Some(p)) => p.fix = Some(f.into()), (None, Some(p)) if l.starts_with([' ', '\t']) => { p.text.push('\n'); p.text.push_str(l); } _ if l.trim().is_empty() => {} _ => v.push(Problem::of(root, l)) } } v
    }
    fn json(&self) -> serde_json::Value { serde_json::json!({ "file": self.file, "line": self.line, "column": self.column, "message": self.text, "fix": self.fix }) }
}
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { if let Some(x) = &self.file { write!(f, "{x}:")?; for n in [self.line, self.column].into_iter().flatten() { write!(f, "{n}:")?; } write!(f, " ")?; } write!(f, "{}", self.text)?; self.fix.iter().try_for_each(|x| write!(f, "\n  fix: {x}")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn takes_messages_apart() {
        let t = |m: &str| Problem::of(Path::new("/p"), m).to_string();
        assert_eq!(t("file:///p/a/B.kt:59:38 Type: wrong"), "a/B.kt:59:38: Type: wrong"); assert_eq!(t("file:///p/a/B.java:7 no"), "a/B.java:7: no"); assert_eq!(t("file:///q/B.kt no"), "/q/B.kt: no"); assert_eq!(t("something else"), "something else");
        let p = Problem::all(Path::new("/p"), "a/kiln.xdl:5:3: no such word\n  fix: write it\nmore"); assert_eq!((p.len(), p[0].line, p[0].fix.as_deref(), p[1].text.as_str()), (2, Some(5), Some("write it"), "more"));
    }
}
