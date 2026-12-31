//! Declarations before code. A module that has nothing but the accessors of its Compose resources gives the modules above it
//! an `abi.jar`, like a plain Kotlin library. In a clean build that jar comes first, from the same accessors with their values
//! left out: a small part of the work, and often the start of the longest chain. The real classes follow beside the modules
//! above, and must give the same jar, byte by byte. If they ever do not, those modules are compiled again against the real one.
//! Java, KSP, dex, tests and packaging always wait for the real classes.
use crate::{build::Plan, engine::{hash, s, Engine, Rec, Res}, files::{self, remove}, sched::{self, Limits, Ran}, worker::Msg};
use tandoor_xdl::project::Module;
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, Ordering::Relaxed}, Arc, Mutex}, time::Instant};

/// What one build knows about jars that were there before the classes.
#[derive(Default)]
pub struct Early {
    turns: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    /// Modules whose jar came from the accessors without values.
    used: Mutex<BTreeSet<String>>,
    /// Those of them whose classes gave another one.
    wrong: Mutex<BTreeSet<String>>,
    /// Several plans run as one, which [`Engine::run_plan`] cannot repeat.
    pub off: AtomicBool,
}

/// Generated accessors without their values. Names, types and the classes that Kotlin makes of them stay.
fn without_values(code: &str) -> String {
    let mut out = String::with_capacity(code.len() / 2);
    let mut lines = code.lines();
    while let Some(line) = lines.next() {
        out.push_str(line);
        out.push('\n');
        let body = if let Some((_, ty)) = line.strip_suffix(" by lazy {").and_then(|l| l.rsplit_once(": ")) {
            // Without a type of its own the lambda would become a class.
            format!("  null as {ty}\n")
        } else if line.starts_with("internal fun _collect") && line.ends_with(" {") { String::new() } else { continue };
        out.push_str(&body);
        for skipped in lines.by_ref() { if skipped == "}" { out.push_str("}\n"); break; } }
    }
    out
}

impl Engine {
    /// Whether everything that Kotlin compiles in this module are accessors that Tandoor generated.
    pub fn declares(&self, m: &Module) -> bool {
        if m.features.compose_resources.is_none() || m.kind == tandoor_xdl::project::ModuleKind::AndroidApplication || !self.simple_kotlin(m) { return false; }
        let made = self.at(&m.path).join("compose-generated");
        self.sets(m).len() <= 2 && self.written(m).iter().all(|f| f.starts_with(&made))
    }
    /// Whether `m` compiles against the jar of `dep` instead of its classes. Tests see what is internal, which needs the classes.
    pub fn sees_declarations(&self, m: &Module, dep: &Module) -> bool {
        !m.is_synthetic() && crate::instrument::target(m).is_none() && self.declares(dep)
    }
    /// Only a first build on enough threads gains from doing a part of the work twice.
    pub fn early(&self, m: &Module) -> bool {
        !crate::server::STAYS.load(Relaxed) && !self.early.off.load(Relaxed) && self.threads >= 4 && self.rec(&format!("{} kotlin", m.path)).is_none()
    }
    fn turn(&self, m: &Module) -> Arc<Mutex<()>> { self.early.turns.lock().unwrap().entry(m.path.clone()).or_default().clone() }
    /// The usual step, but never twice at once.
    pub fn declared_kotlin(&self, m: &Module) -> Res {
        let turn = self.turn(m);
        let _turn = turn.lock().unwrap();
        self.kotlin(m, false, false)
    }

    /// `abi.jar` before the classes are there.
    pub fn declare_early(&self, m: &Module) -> Res {
        // A second run of the graph, after the check.
        if self.rec(&format!("{} declarations", m.path)).is_some() { return self.declare(m); }
        if matches!(self.declare_from_stubs(m), Ok(true)) {
            self.early.used.lock().unwrap().insert(m.path.clone());
            return Ok(());
        }
        // Whatever it was, the classes do not need it. An error in them is reported as always.
        self.declared_kotlin(m)?;
        self.declare(m)
    }
    fn declare_from_stubs(&self, m: &Module) -> Res<bool> {
        let t = Instant::now();
        let step = format!("{} declarations", m.path);
        let at = self.at(&m.path);
        let (made, stubs, classes, abi) = (at.join("compose-generated"), at.join("early/source"), at.join("early/classes"), at.join("abi.jar"));
        let (sources, common) = self.before_kapt(m);
        let mut src = vec![];
        remove(&at.join("early"))?;
        for f in &sources {
            let (Ok(below), true) = (f.strip_prefix(&made), f.extension().is_some_and(|e| e == "kt")) else { return Ok(false) };
            let to = stubs.join(below);
            let mut code = without_values(&fs::read_to_string(f).map_err(files::err(f))?);
            // For engine/tests/early_declarations.py: nothing else gives a jar that differs from that of the classes.
            match std::env::var("TANDOOR_TEST_DECLARATIONS").as_deref() {
                Ok("extra") if below.ends_with("String0.commonMain.kt") => code.push_str("\nfun notInTheClasses() = 1\n"),
                Ok("missing") if below.ends_with("String0.commonMain.kt") => code = code.replace("val Res.string.`", "val Res.string.`not_"),
                Ok("broken") => code.push_str("\nfun broken(): Int = \"\"\n"),
                _ => { }
            }
            files::write(&to, code.as_bytes())?;
            src.push(to);
        }
        if src.is_empty() { return Ok(false); }
        let c = self.kotlin_class_path(m, false)?;
        let (mut q, compiler) = self.kotlin_args(m, &at, "kotlin", &src, common)?;
        // The real compilation says what there is to say, and writes the reports.
        q.0.retain(|(k, v)| !(k == "arg" && v == "-Werror" || k == "plugin-option" && crate::compile::writes_reports(v)));
        q = q.with("arg", "-nowarn");
        let contents = src.iter().map(|f| Ok((s(f), self.hashes.of(f)?.to_hex()[..32].to_string()))).collect::<Res<_>>()?;
        let r = Rec { key: hash([compiler, c.key.clone()]), files: contents, saw: c.saw.clone(), ..Default::default() };
        let (action, _) = self.kotlin_action(m, &q, &c, &src, &r, true)?;
        let id = format!("{} abi.jar", m.path);
        let hit = self.recall(&step, action.as_ref(), &at, &["abi.jar"])?;
        if let Some(snapshot) = hit.and_then(|h| h.snapshot).filter(|_| abi.is_file()) {
            self.look_abi(&id, &abi, &abi, &Msg::default(), Some(snapshot))?;
            self.worked(&step, t, crate::cache::RESTORED);
        } else {
            // Bringing the real classes back takes less time than this.
            if self.remembers_classes(m, &c)? { remove(&at.join("early"))?; return Ok(false); }
            for f in &src { q = q.with("source", s(f)); }
            for j in &c.jars { q = q.with("lib", s(j)); }
            let tools = Msg::default().all("compiler", q.list("compiler")).all("plugin", q.list("plugin"));
            self.call_quietly(q.with("out", s(&classes)).with("root", s(&self.p.root)).with("module-out", s(&at)).with("changes", "unknown"))?;
            self.call_quietly(tools.clone().with("step", "abi").with("entry", s(&classes)).with("out", s(&abi)))?;
            self.look_abi(&id, &abi, &abi, &tools, None)?;
            self.keep(&step, action.as_ref(), &at, &["abi.jar"], self.ver(&id).as_ref(), src.iter().chain(&c.jars).map(PathBuf::as_path), []);
            self.worked(&step, t, "declarations before code");
        }
        remove(&at.join("early"))?;
        Ok(true)
    }

    /// Whether the step `kotlin` of `m` will find its classes in the action cache.
    fn remembers_classes(&self, m: &Module, c: &crate::compile::Path_) -> Res<bool> {
        if !self.cache_enabled() { return Ok(false); }
        let step = format!("{} kotlin", m.path);
        let (src, common) = self.before_kapt(m);
        let (q, _) = self.kotlin_args(m, &self.at(&m.path), "kotlin", &src, common)?;
        let contents = src.iter().map(|f| Ok((s(f), self.content(f)?))).collect::<Res<_>>()?;
        let r = Rec { files: contents, saw: c.saw.clone(), ..Default::default() };
        let (action, _) = self.kotlin_action(m, &q, c, &src, &r, false)?;
        Ok(self.remembers(&step, action.as_ref()))
    }

    /// `abi.jar` from the classes, and whether the one that others may have used already is the same.
    pub fn declare(&self, m: &Module) -> Res {
        let step = format!("{} declarations", m.path);
        let id = format!("{} abi.jar", m.path);
        let at = self.at(&m.path);
        let abi = at.join("abi.jar");
        let Some(classes) = self.ver(&format!("{} kotlin", m.path)) else {
            self.forget(&step)?;
            self.invalidate_output(&id);
            return remove(&abi);
        };
        let sum = |f: &Path| -> Res<String> { Ok(self.hashes.of(f)?.to_hex()[..32].to_string()) };
        let key = hash([classes.all.as_str(), &self.tool_sum("kotlin"), include_str!("../../../worker/src/tandoor/Abi.java")]);
        let now = self.ver(&id).filter(|v| Path::new(&v.snap).is_file() && abi.is_file() && sum(&abi).is_ok_and(|x| x == v.all)).map(|v| v.all);
        if now.is_some() && self.rec(&step).is_some_and(|r| r.key == key && r.gives.first() == now.as_ref()) { return Ok(()); }
        let t = Instant::now();
        self.forget(&step)?;
        let new = at.join("abi.new");
        let tools = self.kotlin_tools()?;
        self.call(tools.clone().with("step", "abi").with("entry", s(&at.join("kotlin"))).with("out", s(&new)))?;
        let real = sum(&new)?;
        if now.as_ref() == Some(&real) { remove(&new)?; } else {
            if self.early.used.lock().unwrap().contains(&m.path) { self.early.wrong.lock().unwrap().insert(m.path.clone()); }
            fs::rename(&new, &abi).map_err(files::err(&abi))?;
            self.look_abi(&id, &abi, &abi, &tools, None)?;
        }
        self.done(&step, Rec { key, gives: vec![real], ..Default::default() });
        self.worked(&step, t, "classes changed");
        Ok(())
    }

    /// Runs a plan. What was compiled against declarations that turned out wrong is compiled again, and no error of it is reported.
    pub fn run_plan(&self, plan: &Plan, limits: &Limits, keep_going: bool, run: impl Fn(usize) -> Res + Sync) -> Result<Vec<Ran>, sched::Error<String>> {
        let first = sched::run(&plan.steps, limits, keep_going, &run);
        let used = std::mem::take(&mut *self.early.used.lock().unwrap());
        if first.is_err() {
            // The graph may have stopped before the check, and then nobody knows whether the error is one.
            for m in used.iter().filter(|m| self.rec(&format!("{m} declarations")).is_none()) {
                self.early.used.lock().unwrap().insert(m.clone());
                if let Ok(m) = self.module(m) { let _ = self.declared_kotlin(m).and_then(|_| self.declare(m)); }
            }
            self.early.used.lock().unwrap().clear();
        }
        let wrong = std::mem::take(&mut *self.early.wrong.lock().unwrap());
        if wrong.is_empty() { return first; }
        let jars: BTreeSet<String> = wrong.iter().map(|m| format!("{m} abi.jar")).collect();
        for step in plan.steps.iter().map(|x| &x.name).filter(|n| n.ends_with(" kotlin")) {
            if self.rec(step).is_some_and(|r| r.saw.iter().any(|(id, _)| jars.contains(id))) {
                if let Err(e) = self.forget(step) { return Err(sched::Error::Failed(vec![(0, e)])); }
            }
        }
        sched::run(&plan.steps, limits, keep_going, &run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn values_go_and_declarations_stay() {
        let code = "import x.*\nprivate const val MD: String = \"d/\"\n\n@delegate:ResourceContentHash(7)\npublic val Res.string.`a`: StringResource by lazy {\n  StringResource(\"string:a\", \"a\", setOf(\n    ResourceItem(setOf(), MD + \"}\", 1, 2),\n  ))\n}\n\n@InternalResourceApi\ninternal fun _collectCommonMainString0Resources(map: MutableMap<String, StringResource>) {\n  map.put(\"a\", Res.string.`a`)\n}\n";
        assert_eq!(without_values(code), "import x.*\nprivate const val MD: String = \"d/\"\n\n@delegate:ResourceContentHash(7)\npublic val Res.string.`a`: StringResource by lazy {\n  null as StringResource\n}\n\n@InternalResourceApi\ninternal fun _collectCommonMainString0Resources(map: MutableMap<String, StringResource>) {\n}\n");
        let all = "public actual val Res.allFontResources: Map<String, FontResource> by lazy {\n  val map = mutableMapOf<String, FontResource>()\n  map\n}\n\n";
        assert_eq!(without_values(all), "public actual val Res.allFontResources: Map<String, FontResource> by lazy {\n  null as Map<String, FontResource>\n}\n\n");
        let object = "public object Res {\n  public object string\n}\n";
        assert_eq!(without_values(object), object);
    }
}
