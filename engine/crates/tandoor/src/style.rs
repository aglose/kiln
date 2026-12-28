//! `tandoor check-style` and `tandoor format`: ktlint and detekt on the sources of the modules, without Gradle.
//!
//! Both are the programs that their makers publish, at the versions and with the checksums of `tandoor.lock`. Each module has one
//! step per tool. A step that found nothing is not run again until one of its files, its settings or its tool changes; one that
//! found something always is.
use crate::{engine::{hash, s, Engine, Rec, Res}, files::{self, err}, lock, server::Out, test::class_pattern, How};
use tandoor_xdl::project::{Chosen, Detekt, Ktlint, Module, Project, Variant};
use tandoor_android::zip::Archive;
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, process::Command, sync::{Arc, Mutex}, time::Instant};

/// Its folder in `.tandoor`. No variant can have this name.
const NAME: &str = "check-style";
/// Changes when the same inputs could give another result because Tandoor runs the tools in another way.
const VERSION: &str = "2";

/// What a command asks for.
pub struct Want<'a> {
    pub modules: &'a [&'a str],
    /// ktlint, and detekt with `autoCorrect`, correct what they can before anything is checked.
    pub fix: bool,
    /// Without detekt where it corrects nothing.
    pub only_correcting: bool,
}
/// Which tools of a module to look at.
#[derive(Clone, Copy, PartialEq)]
enum Which { All, /// ktlint, and detekt with `autoCorrect`.
    Correcting, Ktlint, /// detekt with `autoCorrect`.
    Detekt }
impl Which {
    fn ktlint(self) -> bool { self != Which::Detekt }
    fn detekt(self, d: &Detekt) -> bool { match self { Which::All => true, Which::Correcting | Which::Detekt => d.auto_correct, Which::Ktlint => false } }
    fn any(self, m: &Module) -> bool { m.features.ktlint.is_some() && self.ktlint() || m.features.detekt.as_ref().is_some_and(|d| self.detekt(d)) }
}

#[derive(Clone, Copy)]
enum Tool<'a> { Ktlint(&'a Ktlint), Detekt(&'a Detekt) }
impl Tool<'_> {
    fn name(&self) -> &'static str { match self { Tool::Ktlint(_) => "ktlint", Tool::Detekt(_) => "detekt" } }
    fn lists(&self) -> Vec<String> {
        match self {
            Tool::Ktlint(k) => vec![lock::ktlint(k)],
            Tool::Detekt(d) => std::iter::once(lock::detekt(d)).chain(lock::detekt_plugins(d)).chain(lock::detekt_classpath(d)).collect(),
        }
    }
    fn settings(&self, m: &Module) -> String {
        match self {
            Tool::Ktlint(k) => format!("{k:?}"),
            Tool::Detekt(d) if typed(d) => format!("{d:?} jvm-target {}", m.java),
            Tool::Detekt(d) => format!("{d:?}"),
        }
    }
}

/// Whether detekt looks up types at all.
fn typed(d: &Detekt) -> bool { d.type_resolution || !d.classpath.is_empty() }
fn wants_types(m: &Module) -> bool { m.features.detekt.as_ref().is_some_and(|d| d.type_resolution) }

/// What a module compiles with, and its own classes, for `typeResolution`.
struct Types { path: Vec<PathBuf>, /// Those of `tandoor.lock` that it is made of.
    libraries: Vec<String>, /// Stands for the content of all of it.
    key: String }

/// One tool on one module, with everything it reads.
struct Task<'a> { m: &'a Module, tool: Tool<'a>, step: String, sources: Vec<PathBuf>, types: Option<&'a Types>, rec: Rec }

/// The builds that `typeResolution` needs: the same as those of `tandoor build`, so what one of them compiled the other need not.
struct Classes<'a> { root: &'a Path, how: &'a How, lock: lock::Lock, app: String, v: Variant, held: Option<Engine> }
impl Classes<'_> {
    /// Compiles these modules with all that they use. Gives the class paths of those where that went well, and what did not.
    fn of(&mut self, modules: &[String], notes: &Mutex<BTreeSet<String>>) -> Res<(BTreeMap<String, Types>, Vec<(String, String)>)> {
        if modules.is_empty() { return Ok(Default::default()); }
        let mut p = crate::load(self.root)?;
        crate::with_referenced_fixtures(&mut p);
        let e = crate::engine(p, self.lock.clone(), self.v.clone(), &self.app, &mut self.held)?;
        let of = modules.iter().map(|m| e.module(m)).collect::<Res<Vec<_>>>()?;
        e.fetch(&of, self.how.offline)?;
        let done = e.compile(&of)?;
        // What the compilers warn of is for `tandoor build` to say.
        notes.lock().unwrap().extend(e.notes.lock().unwrap().iter().filter(|n| n.starts_with("changed while")).cloned());
        let mut all = BTreeMap::new();
        for m in &of {
            let needs: BTreeSet<&str> = e.needed(&[m])?.iter().map(|m| m.path.as_str()).collect();
            // A step without a module, such as looking at a library, may be for anyone.
            if done.failed.iter().any(|(step, _)| step.split_once(' ').is_none_or(|(of, _)| !of.starts_with(':') || needs.contains(of))) { continue; }
            all.insert(m.path.clone(), types(e, m)?);
        }
        let failed = done.failed.into_iter().map(|(step, x)| (step, crate::Problem::all(self.root, &x).iter().map(|p| p.to_string()).collect::<Vec<_>>().join("\n"))).collect();
        Ok((all, failed))
    }
}
fn types(e: &Engine, m: &Module) -> Res<Types> {
    let c = e.class_path(m, "compile")?;
    let (mut path, mut key) = (vec![], vec![c.key.clone()]);
    // BuildConfig, bindings and other generated classes are among the module's own.
    for part in ["kotlin", "javac", "kapt/classes"] {
        let id = format!("{} {part}", m.path);
        if let Some(v) = e.ver(&id) { path.push(e.at(&m.path).join(part)); key.extend([id, v.all]); }
    }
    key.extend(c.saw.into_iter().flat_map(|(id, v)| [id, v.all]));
    path.extend(c.jars);
    Ok(Types { path, libraries: e.libs("compile", m).iter().filter(|n| !n.starts_with([':', '.'])).cloned().collect(), key: hash(key) })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Finding { file: PathBuf, line: u32, column: u32, rule: String, message: String }
impl Finding {
    fn text(&self, root: &Path) -> String {
        let rule = if self.rule.is_empty() { String::new() } else { format!(" ({})", self.rule) };
        format!("{}:{}:{}: {}{rule}", files::below(&self.file, root), self.line, self.column, self.message)
    }
}

pub fn run(root: &Path, want: &Want, how: &How, out: &Out) -> Res {
    let t = Instant::now();
    let _guard = crate::alone(root, out)?;
    let mut p = crate::load(root)?;
    crate::with_referenced_fixtures(&mut p);
    let of = chosen_modules(&p, want)?;
    let which = if want.only_correcting { Which::Correcting } else { Which::All };
    let around = around(&p, how)?;
    let l = locked(root, &mut p, &of, around.as_ref(), how, out)?;
    let compared = l.list("import").first().cloned().unwrap_or_default();
    let notes = crate::moving::warnings(&p, &l, &compared)?;
    let mut classes = around.map(|(app, v, _)| Classes { root, how, lock: l.clone(), app, v, held: None });
    let v = Variant { name: NAME.into(), flavors: vec![], build_type: String::new() };
    let e = Engine::open(p, l, v, "", Arc::new(files::Store::open()))?;
    e.notes.lock().unwrap().extend(notes);
    let mut types = |which: Which| -> Res<(BTreeMap<String, Types>, Vec<(String, String)>)> {
        let Some(c) = &mut classes else { return Ok(Default::default()) };
        let mut need = vec![];
        for n in &of {
            let m = e.module(n)?;
            if let Some(d) = m.features.detekt.as_ref().filter(|d| d.type_resolution && which.detekt(d)) {
                if !detekt_sources(&e.p, m, d)?.is_empty() { need.push(n.clone()); }
            }
        }
        c.of(&need, &e.notes)
    };

    let mut formatted = vec![];
    let mut broken = vec![];
    if want.fix {
        // One after the other: detekt reads what ktlint wrote. What does not compile is said by the check below.
        for which in [Which::Ktlint, Which::Detekt] {
            let (types, _) = types(which)?;
            let tasks = tasks(&e, &of, which, &types)?;
            // Also where detekt puts up with what it found.
            let l: Vec<&Task> = tasks.iter().filter(|t| stale(&e, t) || e.rec(&t.step).is_some_and(|r| !r.gives.is_empty())).collect();
            broken = e.format(&l, how, &mut formatted)?;
            if !broken.is_empty() { break; }
        }
    }
    let (types, failed) = if broken.is_empty() { types(which)? } else { Default::default() };
    let tasks = tasks(&e, &of, which, &types)?;
    let mut found: Vec<(&Task, Vec<Finding>)> = vec![];
    // Files that could not be corrected because a tool did not work say nothing about the sources.
    if broken.is_empty() {
        broken = failed;
        let (stale, same): (Vec<&Task>, Vec<&Task>) = tasks.iter().partition(|t| stale(&e, t));
        for t in same { e.notes.lock().unwrap().extend(e.rec(&t.step).into_iter().flat_map(|r| r.gives)); }
        e.get(&stale, how)?;
        for (task, r) in e.check(&stale)? {
            match r {
                Ok((passed, l)) if passed => {
                    // detekt can be told to put up with a number of findings. They are still said each time.
                    let gives: Vec<String> = l.iter().map(|f| f.text(root)).collect();
                    e.notes.lock().unwrap().extend(gives.iter().cloned());
                    e.done(&task.step, Rec { gives, ..task.rec.clone() });
                }
                Ok((_, l)) => found.push((task, l)),
                Err(x) => broken.push((task.step.clone(), x)),
            }
        }
    }
    let moved = e.drop_moved();
    e.save()?;
    if !moved.is_empty() { e.notes.lock().unwrap().insert(format!("changed while Tandoor was at work, so the next run looks again: {}", moved.join(", "))); }

    let problems: usize = found.iter().map(|f| f.1.len()).sum();
    let ok = broken.is_empty() && found.is_empty();
    let (ran, notes, seconds) = (e.ran.lock().unwrap(), e.notes.lock().unwrap(), t.elapsed().as_secs_f32());
    formatted.sort();
    formatted.dedup();
    let formatted: Vec<String> = formatted.iter().map(|f| files::below(f, root)).collect();
    if how.json {
        let v = serde_json::json!({
            "ok": ok, "seconds": seconds, "planned": tasks.len(),
            "steps": ran.iter().map(|(s, why)| serde_json::json!({ "step": s, "why": why, "seconds": e.took(s) })).collect::<Vec<_>>(),
            "problems": found.iter().flat_map(|(t, l)| l.iter().map(|f| serde_json::json!({
                "tool": t.tool.name(), "module": t.m.path, "file": files::below(&f.file, root), "line": f.line, "column": f.column, "rule": f.rule, "message": f.message,
            }))).collect::<Vec<_>>(),
            "formatted": formatted,
            "failed": broken.iter().map(|(s, x)| serde_json::json!({ "step": s, "errors": [{ "message": x }] })).collect::<Vec<_>>(),
            "warnings": notes.iter().map(|n| serde_json::json!({ "message": n })).collect::<Vec<_>>(),
        });
        out('o', &format!("{v:#}"));
        return if ok { Ok(()) } else { Err(String::new()) };
    }
    for n in notes.iter() { out('o', &format!("warning: {n}")); }
    for f in &formatted { out('o', &format!("formatted {f}")); }
    if how.steps { for (s, why) in ran.iter() { out('o', &format!("{:7.2}  {s:44} {why}", e.took(s).unwrap_or(0.0))); } }
    for (_, l) in &found { for f in l { out('o', &f.text(root)); } }
    let sum = format!("{seconds:.2} s ({} steps ran of {})", ran.len(), tasks.len());
    if !broken.is_empty() { return Err(broken.iter().map(|(s, x)| format!("{s} failed:\n{x}")).chain([sum]).collect::<Vec<_>>().join("\n\n")); }
    if !ok {
        let with: BTreeSet<&str> = found.iter().map(|f| f.0.tool.name()).collect();
        let hint = if with.contains("ktlint") && !want.fix { ". `tandoor format` corrects what ktlint can correct by itself" } else { "" };
        return Err(format!("{} found {}, {sum}{hint}", with.into_iter().collect::<Vec<_>>().join(" and "), crate::many(problems, "problem")));
    }
    out('o', &format!("no problems, {sum}"));
    Ok(())
}

/// Whether any module has a tool. Then there is something to lock even in a project without an application.
pub fn used(p: &Project) -> bool { p.modules.iter().any(|m| m.features.ktlint.is_some() || m.features.detekt.is_some()) }

/// The modules that are asked for and have a tool. Asking for one without is a mistake, and so is a project without any.
fn chosen_modules(p: &Project, want: &Want) -> Res<Vec<String>> {
    let has = |m: &Module| if want.only_correcting { Which::Correcting } else { Which::All }.any(m);
    let tools = if want.only_correcting { "`ktlint`, or `detekt` with `autoCorrect`," } else { "`ktlint` or `detekt`" };
    for n in want.modules {
        let m = p.module(n).ok_or_else(|| format!("there is no module {n}"))?;
        if !has(m) { return Err(format!("{n} has no {tools} in {}", m.file)); }
    }
    let all: Vec<String> = p.modules.iter().filter(|m| has(m) && (want.modules.is_empty() || want.modules.contains(&m.path.as_str()))).map(|m| m.path.clone()).collect();
    if all.is_empty() { return Err(format!("no module has {tools}: write such a block into its {}", tandoor_xdl::project::FILE)); }
    Ok(all)
}

/// The application, the variant and what the lock must know for `typeResolution`, if a module has it.
type Around = (String, Variant, Vec<(String, String)>);
fn around(p: &Project, how: &How) -> Res<Option<Around>> {
    if !p.modules.iter().any(wants_types) { return Ok(None); }
    crate::whole(p, how, wants_types).map(Some)
}
/// What `tandoor lock` must find class paths for, besides what it builds.
pub fn targets(p: &Project, how: &How) -> Res<Vec<(String, String)>> { Ok(around(p, how)?.map_or(vec![], |a| a.2)) }

/// `tandoor.lock` as it must be for these build files. The tools belong to no variant, so a project without an application has one, too.
fn locked(root: &Path, p: &mut Project, of: &[String], around: Option<&Around>, how: &How, out: &Out) -> Res<lock::Lock> {
    let need: Vec<(String, String)> = around.iter().flat_map(|(app, v, _)| of.iter().filter_map(|n| p.module(n)).filter(|m| wants_types(m)).map(|m| (m.path.clone(), crate::compile::variant_of(p, app, v, m).name))).collect();
    let lacks = |l: &lock::Lock| need.iter().find(|(m, v)| !l.lists.contains_key(&lock::key("compile", m, v))).map(|(m, v)| format!("it has no class path for {}", format!("{m} {v}").trim_end()));
    let old = crate::read_lock(root)?;
    crate::moving::check(root, old.as_ref().unwrap_or(&lock::Lock::default()))?;
    let why = match &old { None => "there is none yet".to_string(), Some(l) => match l.stale(p).or_else(|| lacks(l)) { None => return Ok(old.unwrap()), Some(w) => w } };
    if how.locked { return Err(format!("{} does not fit the build files: {why}. With --locked Tandoor leaves it as it is: run `tandoor lock` and add the file to your change", lock::FILE)); }
    if !how.json { out('o', &format!("{}: {why}; looking for the libraries", lock::FILE)); }
    let old = old.unwrap_or_default();
    let mut apps = crate::known(p, &old);
    apps.extend(around.iter().flat_map(|a| a.2.iter().cloned()));
    // The next build then finds what it needs, if it is clear which one that will be.
    if apps.is_empty() { if let Ok((a, v)) = crate::choose(p, None, how) { apps.insert((a, v.name)); } }
    let l = crate::write_lock(root, p, &old, apps, how, out)?;
    match lacks(&l) { None => Ok(l), Some(w) => Err(format!("{}: {w}. Select a variant that this module has with --variant, or give its detekt a `classpath`", lock::FILE)) }
}

fn stale(e: &Engine, t: &Task) -> bool { e.rec(&t.step).is_none_or(|r| r.key != t.rec.key || r.files != t.rec.files) }

/// Without those that want types and are not in `types`: they, or what they use, do not compile.
fn tasks<'e>(e: &'e Engine, of: &[String], which: Which, types: &'e BTreeMap<String, Types>) -> Res<Vec<Task<'e>>> {
    let mut all = vec![];
    for n in of {
        let m = e.module(n)?;
        let tools = m.features.ktlint.iter().filter(|_| which.ktlint()).map(Tool::Ktlint).chain(m.features.detekt.iter().filter(|d| which.detekt(d)).map(Tool::Detekt));
        for tool in tools {
            let t = task(e, m, tool, types.get(n))?;
            if t.sources.is_empty() { e.notes.lock().unwrap().insert(format!("{n}: there are no Kotlin files for {}", tool.name())); }
            else if t.types.is_some() || !matches!(tool, Tool::Detekt(d) if d.type_resolution) { all.push(t); }
        }
    }
    Ok(all)
}

fn task<'a>(e: &Engine, m: &'a Module, tool: Tool<'a>, types: Option<&'a Types>) -> Res<Task<'a>> {
    let types = types.filter(|_| matches!(tool, Tool::Detekt(d) if d.type_resolution));
    let dir = e.p.root.join(&m.dir);
    let mut settings = vec![];
    let mut setting = |name: &str, base: &Path, f: &str| {
        let file = files::plain(&base.join(f));
        if !file.is_file() { return Err(format!("{}: `{}` names {f} as its {name}, and {} is not there", m.path, tool.name(), file.display())); }
        settings.push(file); Ok(())
    };
    let sources = match tool {
        Tool::Ktlint(k) => {
            if let Some(f) = &k.editor_config { setting("editorConfig", &e.p.root, f)?; }
            if let Some(f) = &k.baseline { setting("baseline", &dir, f)?; }
            let mut l = sources(&e.p, m, &k.files, tool.name(), &all_sets(&dir, m))?;
            if k.scripts { l.extend(scripts(&dir, &k.files)); }
            l
        }
        Tool::Detekt(d) => {
            for f in &d.config { setting("config", &e.p.root, f)?; }
            if let Some(f) = &d.baseline { setting("baseline", &dir, f)?; }
            if typed(d) { settings.push(e.java.join("release")); }
            detekt_sources(&e.p, m, d)?
        }
    };
    // ktlint takes its rules from these files, and so do rules of ktlint within detekt.
    if matches!(tool, Tool::Ktlint(_)) || matches!(tool, Tool::Detekt(d) if !d.plugins.is_empty()) { settings.extend(editor_configs(&sources)); }
    let mut rec = Rec { key: hash([VERSION.to_string(), tool.settings(m)].into_iter().chain(tool.lists().iter().map(|l| e.tool_sum(l))).chain(types.map(|t| t.key.clone()))), ..Default::default() };
    for f in sources.iter().chain(&settings) { rec.files.insert(s(f), e.hashes.of(f)?.to_hex().to_string()); }
    let sources: BTreeSet<PathBuf> = sources.into_iter().collect();
    Ok(Task { m, tool, step: format!("{} {}", m.path, tool.name()), sources: sources.into_iter().collect(), types, rec })
}

/// What detekt's plugin for Gradle reads unless it is told otherwise.
const DETEKT_SOURCES: [&str; 4] = ["src/main/java", "src/test/java", "src/main/kotlin", "src/test/kotlin"];
fn detekt_sources(p: &Project, m: &Module, d: &Detekt) -> Res<Vec<PathBuf>> { sources(p, m, &d.files, "detekt", &DETEKT_SOURCES.map(String::from)) }
fn kotlin(n: &str) -> bool { n.ends_with(".kt") || n.ends_with(".kts") }
/// `kotlin` and `java` of every source set, also of those that no build uses, and the folders that the build file adds.
fn all_sets(dir: &Path, m: &Module) -> Vec<String> {
    let mut sets: Vec<String> = fs::read_dir(dir.join("src")).into_iter().flatten().flatten().map(|d| d.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
    sets.sort();
    sets.iter().flat_map(|n| [format!("src/{n}/java"), format!("src/{n}/kotlin")])
        .chain(m.sources.iter().flat_map(|(_, l)| l).filter(|(kind, _)| *kind == "kotlin").map(|(_, d)| d.clone())).collect()
}
fn wanted(c: &Chosen, path: &str) -> bool {
    (c.include.is_empty() || c.include.iter().any(|p| class_pattern(p, path))) && !c.exclude.iter().any(|p| class_pattern(p, path))
}
fn sources(p: &Project, m: &Module, c: &Chosen, tool: &str, usual: &[String]) -> Res<Vec<PathBuf>> {
    let dir = p.root.join(&m.dir);
    let made: Vec<PathBuf> = p.modules.iter().map(|m| p.root.join(&m.dir).join("build")).chain([p.root.join("build")]).collect();
    let mut all = vec![];
    for d in c.sources.as_deref().unwrap_or(usual) {
        let from = files::plain(&dir.join(d));
        let l = if from.is_file() { vec![from.clone()] } else { files::list(&from, &kotlin) };
        if c.sources.is_some() && !from.exists() { return Err(format!("{}: `{tool}` names the sources {d}, and {} is not there", m.path, from.display())); }
        all.extend(l.into_iter().filter(|f| {
            let path = if *f == from { f.file_name().unwrap_or_default().to_string_lossy().into_owned() } else { files::below(f, &from) };
            wanted(c, &path) && !made.iter().any(|b| f.starts_with(b))
        }));
    }
    Ok(all)
}
/// The build scripts and the like, which are in no source folder.
fn scripts(dir: &Path, c: &Chosen) -> Vec<PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|f| { let n = f.file_name(); let n = n.to_string_lossy(); n.ends_with(".kts") && !n.starts_with('.') && wanted(c, &n) })
        .map(|f| f.path()).filter(|f| f.is_file()).collect()
}
/// Every `.editorconfig` beside or above the sources, also above the project: which of them count is for ktlint to say.
fn editor_configs(sources: &[PathBuf]) -> Vec<PathBuf> {
    let dirs: BTreeSet<&Path> = sources.iter().flat_map(|f| f.ancestors().skip(1)).collect();
    dirs.into_iter().map(|d| d.join(".editorconfig")).filter(|f| f.is_file()).collect()
}

/// Whether the tool is content, and what it says all the same.
type Said = Res<(bool, Vec<Finding>)>;

impl Engine {
    /// Gets what the tools of these steps consist of.
    fn get(&self, tasks: &[&Task], how: &How) -> Res {
        let lists: BTreeSet<String> = tasks.iter().flat_map(|t| t.tool.lists()).collect();
        crate::solve::fetch(&self.p, &self.lock, lists.iter().flat_map(|l| self.lock.parts(l)).map(String::as_str), &self.store, how.offline).map(|_| ())
    }

    fn why_run(&self, t: &Task) -> String { self.why(self.rec(&t.step).filter(|r| r.key == t.rec.key).as_ref(), &t.rec) }

    /// Runs what is left in processes that work beside each other.
    fn check<'t, 'a>(&self, tasks: &[&'t Task<'a>]) -> Res<Vec<(&'t Task<'a>, Said)>> {
        let whys: Vec<String> = tasks.iter().map(|t| self.why_run(t)).collect();
        for t in tasks { self.forget(&t.step)?; }
        let done = Mutex::new(vec![]);
        tandoor_resolve::net::spread(processes(tasks), self.at_once(), |group, _| {
            let t = Instant::now();
            let l: Vec<&Task> = group.iter().map(|i| tasks[*i]).collect();
            let r = match l[0].tool { Tool::Ktlint(k) => self.ktlint(k, &l, false), Tool::Detekt(d) => self.detekt(d, l[0], false).map(|r| vec![r]) };
            for i in &group { self.worked(&tasks[*i].step, t, whys[*i].as_str()); }
            let mut done = done.lock().unwrap();
            match r {
                Ok(r) => done.extend(group.into_iter().zip(r.into_iter().map(Ok))),
                Err(e) => done.extend(group.into_iter().map(|i| (i, Err(e.clone())))),
            }
        });
        let mut done = done.into_inner().unwrap();
        done.sort_by_key(|d| d.0);
        Ok(done.into_iter().map(|(i, r)| (tasks[i], r)).collect())
    }

    /// Each of them is a Java of its own with a Kotlin compiler in it.
    fn at_once(&self) -> usize { (self.threads / 2).min(crate::engine::machine_memory() as usize / 2048).clamp(1, 8) }

    /// Lets the tools write to the sources. What they cannot correct the check says afterwards; here only that one did not work counts.
    /// Nothing is remembered of these runs, not even that one found nothing: only the check knows the files as they are now.
    fn format(&self, tasks: &[&Task], how: &How, formatted: &mut Vec<PathBuf>) -> Res<Vec<(String, String)>> {
        self.get(tasks, how)?;
        let files: BTreeSet<&PathBuf> = tasks.iter().flat_map(|t| &t.sources).collect();
        // Two that write to the same file must not do so at the same time.
        let at_once = if files.len() == tasks.iter().map(|t| t.sources.len()).sum::<usize>() { self.at_once() } else { 1 };
        let done = Mutex::new((vec![], vec![]));
        tandoor_resolve::net::spread(processes(tasks), at_once, |group, _| {
            let l: Vec<&Task> = group.iter().map(|i| tasks[*i]).collect();
            let t = Instant::now();
            let r = match l[0].tool { Tool::Ktlint(k) => self.ktlint(k, &l, true).map(|_| ()), Tool::Detekt(d) => self.detekt(d, l[0], true).map(|_| ()) };
            let mut done = done.lock().unwrap();
            for x in &l {
                let step = format!("{} format", x.step);
                for f in &x.sources {
                    // It wrote them, so for this run they are as they were meant to be.
                    self.hashes.mine(f);
                    match self.hashes.of(f) {
                        Ok(h) => if h.to_hex().as_str() != x.rec.files[&s(f)] { done.0.push(f.clone()); },
                        Err(e) => done.1.push((step.clone(), e)),
                    }
                }
                self.worked(&step, t, self.why_run(x));
                if let Err(e) = &r { done.1.push((step, e.clone())); }
            }
        });
        let (files, mut broken) = done.into_inner().unwrap();
        formatted.extend(files);
        broken.sort();
        Ok(broken)
    }

    /// A Java with nothing of the user's surroundings in it. The names of the files may be more than a command line holds, so they come from a file.
    fn java_tool(&self, at: &Path, main: &str, jars: &[PathBuf], args: &[String]) -> Res<Command> {
        let mut l: Vec<String> = ["-Djava.awt.headless=true", "-Dfile.encoding=UTF-8", "-Dstdout.encoding=UTF-8", "-Dstderr.encoding=UTF-8", "-Duser.language=en", "-Duser.country=US", "-XX:+UseSerialGC", "-XX:TieredStopAtLevel=1", "--add-opens=java.base/java.lang=ALL-UNNAMED"].map(String::from).into();
        l.extend(["-cp".into(), jars.iter().map(|j| s(j)).collect::<Vec<_>>().join(":"), main.into()]);
        l.extend(args.iter().cloned());
        let file = at.join("arguments");
        files::write(&file, l.iter().map(|a| crate::compile::java_text(a) + "\n").collect::<String>().as_bytes())?;
        let mut at = std::ffi::OsString::from("@");
        at.push(&file);
        let mut c = Command::new(self.java.join("bin/java"));
        for v in ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH"] { c.env_remove(v); }
        // Without it Java on Linux may not even open a file whose name is not plain ASCII.
        if cfg!(target_os = "linux") { c.env("LC_ALL", "C.UTF-8"); }
        c.arg(at).stdin(std::process::Stdio::null());
        Ok(c)
    }

    /// The findings by module, in the order of `tasks`. All of them have the same settings.
    fn ktlint(&self, k: &Ktlint, tasks: &[&Task], format: bool) -> Res<Vec<(bool, Vec<Finding>)>> {
        let at = self.at(&tasks[0].m.path).join(if format { "ktlint-format" } else { "ktlint" });
        let report = at.join("report.json");
        files::remove(&report)?;
        fs::create_dir_all(&at).map_err(err(&at))?;
        let mut args = vec![format!("--reporter=json,output={}", no_comma(&report)?), "--log-level=warn".into()];
        if format { args.push("--format".into()); }
        if let Some(f) = &k.editor_config { args.push(format!("--editorconfig={}", s(&files::plain(&self.p.root.join(f))))); }
        // The names in a baseline are relative to where ktlint is started: for a module's own, its folder.
        let mut from = self.p.root.clone();
        if let Some(f) = &k.baseline { from.push(&tasks[0].m.dir); args.push(format!("--baseline={}", s(&files::plain(&from.join(f))))); }
        args.extend(tasks.iter().flat_map(|t| &t.sources).map(|f| s(f)));
        let o = self.java_tool(&at, "com.pinterest.ktlint.Main", &self.tool(&lock::ktlint(k))?, &args)?.current_dir(&from).output().map_err(|e| format!("cannot run Java: {e}"))?;
        let text = fs::read_to_string(&report).unwrap_or_default();
        let found = ktlint_report(&text).map_err(|e| format!("ktlint did not work ({}): {e}\n{}", o.status, last(&o)))?;
        if !o.status.success() && found.is_empty() || o.status.code().is_none_or(|c| c > 1) { return Err(format!("ktlint did not work ({}):\n{}", o.status, last(&o))); }
        by_module(tasks, found)
    }

    /// The files of a library of the lock, each checked against its checksum.
    fn verified(&self, name: &str) -> Res<Vec<PathBuf>> {
        let entries = self.lock.libraries.get(name).filter(|l| !l.is_empty())
            .ok_or_else(|| format!("{} lists no files for detekt classpath entry {name}", lock::FILE))?;
        entries.iter().map(|entry| {
            let file = self.store.find(name, entry)?;
            if files::sha256(&file)? != entry.sum { return Err(format!("detekt classpath: {} differs from the checksum in {}", file.display(), lock::FILE)); }
            Ok(file)
        }).collect()
    }

    /// detekt can finish successfully with missing types. Check every input before giving it the class path.
    fn detekt_classpath(&self, d: &Detekt, types: Option<&Types>) -> Res<String> {
        let mut path = vec![];
        if let Some(key) = lock::detekt_classpath(d) {
            for name in self.lock.parts(&key) {
                for file in self.verified(name)? {
                    if file.extension().is_none_or(|e| e != "jar") { return Err(format!("detekt classpath needs JVM JARs, got {}", file.display())); }
                    path.push(file);
                }
            }
            if path.is_empty() { return Err(format!("{} has no JARs for detekt classpath {key}: run `tandoor lock`", lock::FILE)); }
        }
        if let Some(t) = types {
            for name in &t.libraries { self.verified(name)?; }
            path.extend(t.path.iter().cloned());
        }
        for f in path.iter().filter(|f| !f.is_dir()) { Archive::open(f).map_err(|e| format!("detekt classpath: {e}"))?; }
        std::env::join_paths(&path).map_err(|e| format!("detekt classpath: {e}"))?
            .into_string().map_err(|_| "detekt classpath needs UTF-8 paths".into())
    }

    fn detekt(&self, d: &Detekt, t: &Task, correct: bool) -> Said {
        let at = self.at(&t.m.path).join(if correct { "detekt-format" } else { "detekt" });
        let report = at.join("report.xml");
        files::remove(&report)?;
        fs::create_dir_all(&at).map_err(err(&at))?;
        let join = |l: Vec<PathBuf>| l.iter().map(|f| no_comma(f)).collect::<Res<Vec<_>>>().map(|l| l.join(","));
        let mut args = vec!["--input".to_string(), join(t.sources.clone())?, "--report".into(), format!("xml:{}", s(&report))];
        if !d.config.is_empty() { args.extend(["--config".into(), join(d.config.iter().map(|f| files::plain(&self.p.root.join(f))).collect())?]); }
        if let Some(f) = &d.baseline { args.extend(["--baseline".into(), s(&files::plain(&self.p.root.join(&t.m.dir).join(f)))]); }
        if let Some(l) = lock::detekt_plugins(d) { args.extend(["--plugins".into(), join(self.tool(&l)?)?]); }
        if correct { args.push("--auto-correct".into()); }
        if typed(d) {
            let target = if t.m.java == 8 { "1.8".into() } else { t.m.java.to_string() };
            args.extend(["--classpath".into(), self.detekt_classpath(d, t.types)?, "--jdk-home".into(), s(&self.java), "--jvm-target".into(), target]);
        }
        for (on, flag) in [(d.build_upon_default, "--build-upon-default-config"), (d.all_rules, "--all-rules"), (d.disable_defaults, "--disable-default-rulesets")] { if on { args.push(flag.into()); } }
        let o = self.java_tool(&at, "io.gitlab.arturbosch.detekt.cli.Main", &self.tool(&lock::detekt(d))?, &args)?.current_dir(&self.p.root).output().map_err(|e| format!("cannot run Java: {e}"))?;
        let bad = |why: &str| format!("detekt did not work ({}){why}:\n{}", o.status, last(&o));
        // 0: content, 2: too many findings. Anything else is about detekt itself or its settings.
        if !matches!(o.status.code(), Some(0 | 2)) { return Err(bad("")); }
        let text = fs::read_to_string(&report).map_err(|e| bad(&format!(" and wrote no report: {e}")))?;
        let found = detekt_report(&text).map_err(|e| bad(&format!(": {e}")))?;
        if !o.status.success() && found.is_empty() { return Err(bad(" and names no problem")); }
        Ok((o.status.success(), by_module(&[t], found)?.remove(0).1))
    }
}

/// Whether Tandoor checks what Gradle's own ktlint or detekt checks, and in the same way, as far as `model.init.gradle` saw it.
pub fn as_gradle(p: &Project, m: Option<&Module>, name: &str, theirs: &serde_json::Value) -> Res {
    let odd = tandoor_xdl::convert::static_tool_gaps(theirs);
    if !odd.is_empty() { return Err(odd.join("; ")); }
    if name == "detekt" && (m.and_then(|m| m.features.detekt.as_ref()).is_some_and(|d| typed(d)) || !theirs["classpath"].is_null()) {
        return Err("Tandoor cannot compare the detekt classpath with Gradle's".into());
    }
    let list = |key: &str| -> Vec<String> { theirs[key].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect() };
    let files: BTreeSet<String> = list("files").into_iter().collect();
    // A plugin that reads nothing does nothing. It often stands in the root project only to pass its version on.
    if files.is_empty() { return Ok(()); }
    let m = m.ok_or("this project is no module for Tandoor")?;
    let dir = p.root.join(&m.dir);
    let text = |key: &str| theirs[key].as_str().map(String::from);
    let on = |key: &str| theirs[key] == true;
    let libraries = |l: &[tandoor_xdl::catalog::Library]| l.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let sorted = |l: &[String]| l.iter().cloned().collect::<BTreeSet<_>>();
    let mut differ = vec![];
    let mut same = |what: &str, same: bool| if !same { differ.push(what.to_string()) };
    let missing = || format!("{} has no `{name}`", m.file);
    let ours = match name {
        "ktlint" => {
            let k = m.features.ktlint.as_ref().ok_or_else(missing)?;
            same("version", Some(&k.version) == text("version").as_ref());
            same("ruleSets", libraries(&k.rule_sets) == list("ruleSets"));
            same("baseline", k.baseline == text("baseline"));
            same("editorConfig", k.editor_config.is_none());
            same("exclude", sorted(&k.files.exclude) == sorted(&list("exclude")));
            let mut l = sources(p, m, &k.files, name, &all_sets(&dir, m))?;
            if k.scripts { l.extend(scripts(&dir, &k.files)); }
            l
        }
        _ => {
            let d = m.features.detekt.as_ref().ok_or_else(missing)?;
            same("version", Some(&d.version) == text("version").as_ref());
            same("plugins", libraries(&d.plugins) == list("plugins"));
            same("config", d.config == list("config"));
            same("baseline", d.baseline == text("baseline"));
            same("buildUponDefaultConfig", d.build_upon_default == on("buildUponDefaultConfig"));
            same("allRules", d.all_rules == on("allRules"));
            same("disableDefaultRuleSets", d.disable_defaults == on("disableDefaultRuleSets"));
            same("exclude", sorted(&d.files.exclude) == sorted(&list("exclude")));
            detekt_sources(p, m, d)?
        }
    };
    if !differ.is_empty() { return Err(format!("its {} in {} differs", differ.join(", "), m.file)); }
    let ours: BTreeSet<String> = ours.iter().map(|f| files::below(f, &p.root)).collect();
    let (more, less): (Vec<&String>, Vec<&String>) = (files.difference(&ours).collect(), ours.difference(&files).collect());
    let some = |l: &[&String]| l.iter().take(3).map(|x| x.as_str()).collect::<Vec<_>>().join(", ") + if l.len() > 3 { " ..." } else { "" };
    match (more.is_empty(), less.is_empty()) {
        (true, true) => Ok(()),
        (false, _) => Err(format!("only Gradle reads {}", some(&more))),
        _ => Err(format!("only Tandoor reads {}", some(&less))),
    }
}

/// Which steps one process does: all modules with the same settings for ktlint together, since starting it takes longer than most
/// modules do. A baseline is for one module, and so is each run of detekt.
fn processes(tasks: &[&Task]) -> Vec<Vec<usize>> {
    let mut all: Vec<Vec<usize>> = vec![];
    let mut shared: BTreeMap<(String, Option<&str>), usize> = BTreeMap::new();
    for (i, t) in tasks.iter().enumerate() {
        match t.tool {
            Tool::Ktlint(k) if k.baseline.is_none() => {
                let at = *shared.entry((lock::ktlint(k), k.editor_config.as_deref())).or_insert_with(|| { all.push(vec![]); all.len() - 1 });
                all[at].push(i);
            }
            _ => all.push(vec![i]),
        }
    }
    all
}

fn by_module(tasks: &[&Task], found: Vec<Finding>) -> Res<Vec<(bool, Vec<Finding>)>> {
    let mut all: Vec<Vec<Finding>> = tasks.iter().map(|_| vec![]).collect();
    for f in found {
        let of: Vec<usize> = (0..tasks.len()).filter(|i| tasks[*i].sources.binary_search(&f.file).is_ok()).collect();
        if of.is_empty() { return Err(format!("{} speaks of {}, which it was not given", tasks[0].tool.name(), f.file.display())); }
        for i in of { all[i].push(f.clone()); }
    }
    Ok(all.into_iter().map(|mut l| { l.sort(); l.dedup(); (l.is_empty(), l) }).collect())
}

/// Both tools take lists separated by commas and know no way to write one that belongs to a name.
fn no_comma(f: &Path) -> Res<String> {
    let t = s(f);
    if t.contains([',', ';']) { return Err(format!("{t}: the tool cannot take a path with a comma or a semicolon")); }
    Ok(t)
}

fn ktlint_report(text: &str) -> Res<Vec<Finding>> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("its report cannot be read: {e}"))?;
    let mut all = vec![];
    for f in v.as_array().ok_or("its report is not a list")? {
        let file = PathBuf::from(f["file"].as_str().ok_or("its report names no file")?);
        for e in f["errors"].as_array().into_iter().flatten() {
            let n = |k: &str| e[k].as_u64().unwrap_or(0) as u32;
            all.push(Finding { file: file.clone(), line: n("line"), column: n("column"), rule: e["rule"].as_str().unwrap_or("").into(), message: in_short(e["message"].as_str().unwrap_or("")) });
        }
    }
    Ok(all)
}
/// A rule that breaks gives its whole stack trace as the message. What matters is where it broke, and why.
fn in_short(message: &str) -> String {
    let mut l = message.lines();
    let first = l.next().unwrap_or("").trim().to_string();
    let Some(why) = l.rfind(|l| l.trim_start().starts_with("Caused by:")) else { return first };
    let why = why.trim();
    let fits = if ["AbstractMethodError", "NoSuchMethodError", "NoSuchFieldError", "NoClassDefFoundError", "IncompatibleClassChangeError"].iter().any(|e| why.contains(e)) { ". The rule set was made for another version of ktlint" } else { "" };
    format!("{first} {why}{fits}")
}
fn detekt_report(text: &str) -> Res<Vec<Finding>> {
    let d = roxmltree::Document::parse(text).map_err(|e| format!("its report cannot be read: {e}"))?;
    let mut all = vec![];
    for e in d.descendants().filter(|n| n.has_tag_name("error")) {
        let n = |k: &str| e.attribute(k).and_then(|x| x.parse().ok()).unwrap_or(0);
        let file = e.parent().and_then(|p| p.attribute("name")).ok_or("its report names no file")?;
        let rule = e.attribute("source").unwrap_or("");
        all.push(Finding { file: file.into(), line: n("line"), column: n("column"), rule: rule.strip_prefix("detekt.").unwrap_or(rule).into(), message: e.attribute("message").unwrap_or("").into() });
    }
    Ok(all)
}
/// The end of what a tool wrote, without the frames of a stack trace.
fn last(o: &std::process::Output) -> String {
    let t = format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let l: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("\tat ") && !l.trim_start().starts_with("... ")).collect();
    let head = l.len().min(20);
    // detekt answers a wrong option with the reason first and all of its options after it.
    let mut text = l[..head].join("\n");
    if l.len() > 40 { text.push_str("\n..."); }
    if l.len() > head { text.push('\n'); text.push_str(&l[(l.len() - 20).max(head)..].join("\n")); }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path, modules: &[(&str, &str)]) -> Project {
        files::write(&root.join("tandoor.xdl"), b"project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n}\n").unwrap();
        for (dir, tools) in modules { files::write(&root.join(dir).join("tandoor.xdl"), format!("jvmLibrary {{\n  java 17\n  {tools}\n}}\n").as_bytes()).unwrap(); }
        tandoor_xdl::load(root, &[]).unwrap_or_else(|e| panic!("{e:?}"))
    }
    fn folder() -> PathBuf { std::env::temp_dir().join(format!("tandoor-style-{}", files::unique())) }
    fn task<'a>(m: &'a Module, tool: Tool<'a>, sources: &[&str]) -> Task<'a> {
        Task { m, tool, step: format!("{} {}", m.path, tool.name()), sources: sources.iter().map(PathBuf::from).collect(), types: None, rec: Rec::default() }
    }

    #[test]
    fn detekt_types_have_an_ordered_classpath_separate_from_rules_and_gradle() {
        let root = folder();
        let p = project(&root, &[
            ("plain", r#"detekt { version "1.23.8" }"#),
            ("typed", r#"detekt { version "1.23.8", plugins ["a:rules:1"], classpath ["a:lib:1", "a:other:2"] }"#),
            ("reverse", r#"detekt { version "1.23.8", classpath ["a:other:2", "a:lib:1"] }"#),
        ]);
        let detekt = |name| p.module(name).unwrap().features.detekt.as_ref().unwrap();
        let (plain, typed) = (detekt(":plain"), detekt(":typed"));
        assert_eq!(Tool::Detekt(plain).lists(), ["detekt-1.23.8"]);
        let key = lock::detekt_classpath(typed).unwrap();
        assert!(lock::for_sources(&key));
        assert_ne!(lock::detekt_classpath(detekt(":reverse")).unwrap(), key);
        assert_eq!(Tool::Detekt(typed).lists(), [lock::detekt(plain), lock::detekt_plugins(typed).unwrap(), key]);
        let m = p.module(":typed").unwrap();
        let mut other = m.clone();
        other.java = 8;
        assert_ne!(Tool::Detekt(typed).settings(m), Tool::Detekt(typed).settings(&other));
        let mut model = serde_json::json!({"odd": [], "version": "1.23.8", "files": []});
        assert!(as_gradle(&p, Some(m), "detekt", &model).unwrap_err().contains("classpath"));
        assert!(as_gradle(&p, p.module(":plain"), "detekt", &model).is_ok());
        model["classpath"] = serde_json::json!(["a:lib:1"]);
        assert!(as_gradle(&p, p.module(":plain"), "detekt", &model).is_err());
        for invalid in ["[]", "[:projects.plain]", r#"["a:lib"]"#] {
            let text = format!("jvmLibrary {{ detekt {{ version \"1.23.8\", classpath {invalid} }} }}\n");
            files::write(&root.join("typed/tandoor.xdl"), text.as_bytes()).unwrap();
            assert!(tandoor_xdl::load(&root, &[]).is_err(), "{invalid}");
        }
        files::remove(&root).unwrap();
    }

    #[test]
    fn reads_the_reports_of_both_tools() {
        let l = ktlint_report(r#"[{"file":"/p/A.kt","errors":[{"line":3,"column":7,"message":"Unnecessary long whitespace","rule":"standard:no-multi-spaces"}]},{"file":"/p/B.kt","errors":[]}]"#).unwrap();
        assert_eq!(l.iter().map(|f| f.text(Path::new("/p"))).collect::<Vec<_>>(), ["A.kt:3:7: Unnecessary long whitespace (standard:no-multi-spaces)"]);
        assert_eq!(ktlint_report("[]").unwrap(), []);
        // Without a whole report nobody knows what ktlint found.
        for bad in ["", "{}", "[{}]", "[{\"file\":"] { assert!(ktlint_report(bad).is_err(), "{bad}"); }

        let l = detekt_report(r#"<?xml version="1.0"?><checkstyle version="4.3"><file name="/p/A &amp; B.kt"><error line="1" column="2" severity="warning" message="Say &quot;why&quot;" source="detekt.MagicNumber"/></file></checkstyle>"#).unwrap();
        assert_eq!(l, [Finding { file: "/p/A & B.kt".into(), line: 1, column: 2, rule: "MagicNumber".into(), message: "Say \"why\"".into() }]);
        assert!(detekt_report("").is_err() && detekt_report("<checkstyle><error/></checkstyle>").is_err());
    }

    #[test]
    fn a_broken_rule_says_where_and_why() {
        assert_eq!(in_short("Wrong indent"), "Wrong indent");
        assert_eq!(in_short(""), "");
        let trace = "Rule 'a:b' throws exception in file 'A.kt'\n\tat x.Y.z(Y.kt:1)\nCaused by: java.lang.IllegalStateException: no\n\tat q\n";
        assert_eq!(in_short(trace), "Rule 'a:b' throws exception in file 'A.kt' Caused by: java.lang.IllegalStateException: no");
        assert!(in_short(&trace.replace("IllegalStateException", "AbstractMethodError")).ends_with("The rule set was made for another version of ktlint"));
    }

    #[test]
    fn findings_belong_to_modules_and_never_get_lost() {
        let d = folder();
        let p = project(&d, &[("a", r#"ktlint { version "1.8.0" }"#), ("b", r#"ktlint { version "1.8.0" }"#)]);
        let l: Vec<Task> = p.modules.iter().zip(["/a/A.kt", "/b/B.kt"]).map(|(m, f)| task(m, Tool::Ktlint(m.features.ktlint.as_ref().unwrap()), &[f])).collect();
        let l: Vec<&Task> = l.iter().collect();
        let at = |f: &str, line| Finding { file: f.into(), line, column: 1, rule: "r".into(), message: "m".into() };
        let of = by_module(&l, vec![at("/b/B.kt", 2), at("/b/B.kt", 1), at("/b/B.kt", 2)]).unwrap();
        assert_eq!(of, [(true, vec![]), (false, vec![at("/b/B.kt", 1), at("/b/B.kt", 2)])]);
        assert!(by_module(&l, vec![at("/c/C.kt", 1)]).unwrap_err().contains("which it was not given"));
        files::remove(&d).unwrap();
    }

    #[test]
    fn modules_share_a_process_only_with_the_same_settings() {
        let d = folder();
        let p = project(&d, &[
            ("a", r#"ktlint { version "1.8.0" }"#), ("b", r#"ktlint { version "1.8.0", baseline "b.xml" }"#), ("c", r#"ktlint { version "1.8.0", exclude ["x/**"] }"#),
            ("d", r#"ktlint { version "1.7.1" }"#), ("e", r#"ktlint { version "1.8.0", editorConfig "e" }"#), ("f", r#"ktlint { version "1.8.0", ruleSets ["a:b:1"] }"#),
            ("g", r#"detekt { version "1.23.8" }"#), ("h", r#"detekt { version "1.23.8" }"#),
        ]);
        let l: Vec<Task> = p.modules.iter().map(|m| task(m, match &m.features.ktlint { Some(k) => Tool::Ktlint(k), None => Tool::Detekt(m.features.detekt.as_ref().unwrap()) }, &[])).collect();
        assert_eq!(p.modules.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(), [":a", ":b", ":c", ":d", ":e", ":f", ":g", ":h"]);
        assert_eq!(processes(&l.iter().collect::<Vec<_>>()), [vec![0, 2], vec![1], vec![3], vec![4], vec![5], vec![6], vec![7]]);
        files::remove(&d).unwrap();
    }

    #[test]
    fn asks_only_modules_that_have_the_tool() {
        let d = folder();
        let p = project(&d, &[("both", "ktlint { version \"1.8.0\" }\n  detekt { version \"1.23.8\" }"), ("one", r#"detekt { version "1.23.8" }"#), ("none", "")]);
        let ask = |modules: &[&str], only_correcting| chosen_modules(&p, &Want { modules, fix: false, only_correcting });
        assert_eq!(ask(&[], false).unwrap(), [":both", ":one"]);
        assert_eq!(ask(&[], true).unwrap(), [":both"]);
        assert_eq!(ask(&[":one"], false).unwrap(), [":one"]);
        assert!(ask(&[":one"], true).unwrap_err().contains("has no `ktlint`"));
        assert!(ask(&[":none"], false).unwrap_err().contains("has no `ktlint` or `detekt`"));
        assert!(ask(&[":other"], false).unwrap_err().contains("no module :other"));
        let bare = folder();
        let q = project(&bare, &[("none", "")]);
        // Nothing to check is no success.
        assert!(chosen_modules(&q, &Want { modules: &[], fix: false, only_correcting: false }).unwrap_err().contains("no module has"));
        assert!(used(&p) && !used(&q));
        for d in [d, bare] { files::remove(&d).unwrap(); }
    }

    #[test]
    fn reads_the_files_that_the_plugins_for_gradle_read() {
        let d = folder();
        for f in ["src/main/kotlin/a/A.kt", "src/main/kotlin/a/gen/G.kt", "src/main/java/a/J.java", "src/test/kotlin/T.kt", "src/debug/kotlin/D.kt", "src/main/kotlin/s.kts", "build/made/M.kt", "build.gradle.kts", ".hidden.kts", "more/X.kt"] {
            files::write(&d.join("m").join(f), b"\n").unwrap();
        }
        let read = |tools: &str| {
            let p = project(&d, &[("m", tools)]);
            let m = p.module(":m").unwrap();
            let dir = d.join("m");
            let l = match (&m.features.ktlint, &m.features.detekt) {
                (Some(k), _) => sources(&p, m, &k.files, "ktlint", &all_sets(&dir, m)).map(|mut l| { if k.scripts { l.extend(scripts(&dir, &k.files)); } l }),
                (_, Some(d)) => sources(&p, m, &d.files, "detekt", &DETEKT_SOURCES.map(String::from)),
                _ => unreachable!(),
            };
            l.map(|l| { let mut l: Vec<String> = l.iter().map(|f| files::below(f, &dir)).collect(); l.sort(); l })
        };
        let usual = ["src/main/kotlin/a/A.kt", "src/main/kotlin/a/gen/G.kt", "src/main/kotlin/s.kts", "src/test/kotlin/T.kt"];
        assert_eq!(read(r#"detekt { version "1.23.8" }"#).unwrap(), usual);
        assert_eq!(read(r#"ktlint { version "1.8.0" }"#).unwrap(), ["build.gradle.kts", "src/debug/kotlin/D.kt", usual[0], usual[1], usual[2], usual[3]]);
        assert_eq!(read(r#"ktlint { version "1.8.0", scripts false, exclude ["**/gen/**", "**/*.kts"] }"#).unwrap(), ["src/debug/kotlin/D.kt", usual[0], usual[3]]);
        assert_eq!(read(r#"detekt { version "1.23.8", include ["a/**"], exclude ["**/G.kt"] }"#).unwrap(), [usual[0]]);
        // What a build made is never read, also where the sources are the whole module.
        assert_eq!(read(r#"detekt { version "1.23.8", sources ["."], exclude ["src/**", "*.kts"] }"#).unwrap(), ["more/X.kt"]);
        assert_eq!(read(r#"detekt { version "1.23.8", sources ["more/X.kt"] }"#).unwrap(), ["more/X.kt"]);
        assert!(read(r#"detekt { version "1.23.8", sources ["gone"] }"#).unwrap_err().contains("is not there"));
        files::remove(&d).unwrap();
    }

    #[test]
    fn a_path_with_a_comma_is_refused_instead_of_cut_in_two() {
        assert!(no_comma(Path::new("/a b/c.xml")).is_ok());
        for p in ["/a,b/c.xml", "/a;b/c.xml"] { assert!(no_comma(Path::new(p)).is_err()); }
    }
}
