//! `tandoor bsp`: the Build Server Protocol 2.1 on standard input and output, for editors. No Gradle: what an editor hears comes from
//! the build files and `tandoor.lock`, and what it asks for is done by the same steps as `tandoor build` and `tandoor test`.
//!
//! One thread reads, so that an editor can take a request back or leave while a compiler is at work; all requests are answered one
//! after the other. Only messages of the protocol may go to standard output.
use crate::{build::Compiled, engine::{Engine, Res}, files, lock, server::{self, Out}, test, How, Problem};
use tandoor_xdl::project::{Module, ModuleKind, On, Scope};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, BTreeSet}, io::{self, BufRead, Read, Write}, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, AtomicU64, Ordering::Relaxed}, mpsc, Arc, Mutex}, time::{Duration, Instant, SystemTime}};

const VERSION: &str = "2.1.0";
const LANGUAGES: [&str; 2] = ["kotlin", "java"];
/// More than any request of an editor needs. Without a limit one wrong header could ask for all the memory.
const LONGEST: usize = 64 << 20;
/// After this long without a request the compilers are let go; the next request starts them again.
const IDLE: Duration = Duration::from_secs(30 * 60);

// The numbers of JSON-RPC and, below -32000, of the language server protocol, which this one follows.
const PARSE: i64 = -32700;
const INVALID: i64 = -32600;
const NO_METHOD: i64 = -32601;
const PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const NOT_READY: i64 = -32002;
const CANCELLED: i64 = -32800;
type Fail = (i64, String);
fn internal(e: String) -> Fail { (INTERNAL, e) }

const OK: u8 = 1;
const ERROR: u8 = 2;

/// Writes the file by which editors find the server.
pub fn install(root: &Path, output: Option<&Path>, how: &How, out: &Out) -> Res {
    if how.variant.is_some() { crate::whole(&crate::load(root)?, how, |_| false)?; }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut argv = vec![exe.to_str().ok_or("the path of tandoor is not UTF-8")?.to_string(), "bsp".into()];
    if let Some(v) = &how.variant { argv.extend(["--variant".into(), v.clone()]); }
    for (on, flag) in [(how.offline, "--offline"), (how.locked, "--locked")] { if on { argv.push(flag.into()); } }
    let file = output.map_or_else(|| root.join(".bsp/tandoor.json"), Path::to_path_buf);
    let v = json!({ "name": "tandoor", "version": env!("CARGO_PKG_VERSION"), "bspVersion": VERSION, "languages": LANGUAGES, "argv": argv });
    files::write(&file, format!("{v:#}\n").as_bytes())?;
    if how.json { out('o', &format!("{:#}", json!({ "ok": true, "file": file }))); } else { out('o', &format!("wrote {}", file.display())); }
    Ok(())
}

/// One message, without its header. `None`: the other side has nothing more to say.
fn read(r: &mut impl BufRead) -> Result<Option<Vec<u8>>, String> {
    let (mut length, mut first) = (None, true);
    loop {
        let mut line = String::new();
        let n = r.by_ref().take(8192).read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 && first { return Ok(None); }
        if !line.ends_with('\n') { return Err("a header without an end".into()); }
        first = false;
        let line = line.trim_end();
        if line.is_empty() { break; }
        let (name, value) = line.split_once(':').ok_or_else(|| format!("this is no header: {line}"))?;
        if name.trim().eq_ignore_ascii_case("Content-Length") { length = Some(value.trim().parse::<usize>().map_err(|_| format!("Content-Length is {value}"))?); }
    }
    let n = length.ok_or("a message without Content-Length")?;
    if n > LONGEST { return Err(format!("a message of {n} bytes is too long")); }
    let mut b = vec![0; n];
    r.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(Some(b))
}

/// The editor, as far as Tandoor speaks to it.
struct Client { to: Mutex<Box<dyn Write + Send>>, tasks: AtomicU64 }
impl Client {
    fn send(&self, mut v: Value) {
        v["jsonrpc"] = "2.0".into();
        let b = v.to_string();
        let mut to = self.to.lock().unwrap();
        // Nobody reads any more, so there is nobody to work for.
        if write!(to, "Content-Length: {}\r\n\r\n{b}", b.len()).and_then(|_| to.flush()).is_err() { std::process::exit(1); }
    }
    fn tell(&self, method: &str, params: Value) { self.send(json!({ "method": method, "params": params })); }
    fn answer(&self, id: Value, r: Result<Value, Fail>) {
        self.send(match r { Ok(v) => json!({ "id": id, "result": v }), Err((code, message)) => json!({ "id": id, "error": { "code": code, "message": message } }) });
    }
    /// 1: error, 2: warning, 3: information.
    fn log(&self, kind: u8, text: &str) { self.tell("build/logMessage", json!({ "type": kind, "message": text })); }
    /// The same, where a person should see it.
    fn show(&self, kind: u8, text: &str) { self.tell("build/showMessage", json!({ "type": kind, "message": text })); }
    fn task(&self) -> String { format!("tandoor-{}", self.tasks.fetch_add(1, Relaxed)) }
    fn start(&self, id: &Value, message: &str, kind: &str, data: Value) {
        self.tell("build/taskStart", json!({ "taskId": id, "eventTime": now(), "message": message, "dataKind": kind, "data": data }));
    }
    fn finish(&self, id: &Value, status: u8, message: &str, kind: &str, data: Value) {
        self.tell("build/taskFinish", json!({ "taskId": id, "eventTime": now(), "message": message, "status": status, "dataKind": kind, "data": data }));
    }
}
fn now() -> u64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }

/// Requests that wait, and those of them that the editor took back.
#[derive(Default)]
struct Queue { waiting: BTreeSet<String>, cancelled: BTreeSet<String> }

pub fn serve(root: &Path, how: &How) -> Res {
    if how.json || how.steps { return Err("tandoor bsp speaks its own protocol. Leave out --json and --steps".into()); }
    // The compilers do more work for one build than they would for a single one, and are faster in the next.
    server::STAYS.store(true, Relaxed);
    let client = Arc::new(Client { to: Mutex::new(Box::new(io::stdout())), tasks: Default::default() });
    let queue = Arc::new(Mutex::new(Queue::default()));
    let down = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Value>();
    {
        let (client, queue, down) = (client.clone(), queue.clone(), down.clone());
        std::thread::spawn(move || {
            let mut from = io::stdin().lock();
            loop {
                let b = match read(&mut from) {
                    Ok(Some(b)) => b, Ok(None) => return,
                    // Where the next message begins nobody knows.
                    Err(e) => { client.answer(Value::Null, Err((PARSE, e))); return; }
                };
                let v: Value = match serde_json::from_slice(&b) { Ok(v) => v, Err(e) => { client.answer(Value::Null, Err((PARSE, e.to_string()))); continue; } };
                if v["method"] == "$/cancelRequest" {
                    let (id, mut q) = (v["params"]["id"].to_string(), queue.lock().unwrap());
                    if q.waiting.contains(&id) { q.cancelled.insert(id); }
                    continue;
                }
                if !v["id"].is_null() { queue.lock().unwrap().waiting.insert(v["id"].to_string()); }
                let exit = v["method"] == "build/exit";
                if tx.send(v).is_err() { return; }
                if exit {
                    // An editor that leaves does not wait for a compiler. What a build had begun is on disk, as after any that was killed.
                    std::thread::sleep(Duration::from_secs(2));
                    std::process::exit(if down.load(Relaxed) { 0 } else { 1 });
                }
            }
        });
    }
    let mut s = Server { root, how: How { json: false, ..how.clone() }, client: client.clone(), held: None, modules: BTreeMap::new(), targets: vec![], said: BTreeMap::new(), notes: BTreeSet::new(), ready: false };
    loop {
        let v = match rx.recv_timeout(IDLE) { Ok(v) => v, Err(mpsc::RecvTimeoutError::Timeout) => { s.held = None; continue; } Err(_) => break };
        let Some(method) = v["method"].as_str() else {
            // An answer to something would have no method either, but Tandoor asks nothing.
            if v.get("result").is_none() && v.get("error").is_none() { client.answer(v["id"].clone(), Err((INVALID, "a request needs a method".into()))); }
            continue;
        };
        if method == "build/exit" { break; }
        if v["id"].is_null() { continue; }
        let id = v["id"].to_string();
        let cancelled = { let mut q = queue.lock().unwrap(); q.waiting.remove(&id); q.cancelled.remove(&id) };
        let r = if cancelled { Err((CANCELLED, "the request was cancelled".into())) }
            else if down.load(Relaxed) { Err((INVALID, "the server is shutting down".into())) }
            else { s.answer(method, &v["params"]) };
        if method == "build/shutdown" && r.is_ok() { down.store(true, Relaxed); s.held = None; }
        client.answer(v["id"].clone(), r);
    }
    // The protocol wants an exit without a shutdown to look like the accident that it is.
    if down.load(Relaxed) { Ok(()) } else { Err(String::new()) }
}

/// What was said about a file: whether it is an error, and the diagnostic.
type Said = BTreeMap<(String, PathBuf), Vec<Value>>;

struct Server<'a> {
    root: &'a Path, how: How, client: Arc<Client>,
    /// Knows the project as it was at the last request that read it.
    held: Option<Engine>,
    /// The modules by the name that the editor knows them by.
    modules: BTreeMap<String, String>, targets: Vec<Value>,
    /// The diagnostics that the editor shows, by module and file. Those of the build files have no module.
    said: Said, notes: BTreeSet<String>, ready: bool,
}

impl Server<'_> {
    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, Fail> {
        if method == "build/initialize" {
            if self.ready { return Err((INVALID, "the server is initialized".into())); }
            self.ready = true;
            let languages = json!({ "languageIds": LANGUAGES });
            return Ok(json!({ "displayName": "tandoor", "version": env!("CARGO_PKG_VERSION"), "bspVersion": VERSION, "capabilities": {
                "compileProvider": languages, "testProvider": languages, "inverseSourcesProvider": true, "dependencySourcesProvider": true,
                "dependencyModulesProvider": true, "resourcesProvider": true, "buildTargetChangedProvider": true, "canReload": true,
                "outputPathsProvider": false, "jvmRunEnvironmentProvider": false, "jvmTestEnvironmentProvider": false,
            } }));
        }
        if !self.ready { return Err((NOT_READY, "build/initialize comes first".into())); }
        match method {
            "build/shutdown" => Ok(Value::Null),
            "workspace/reload" => { self.reload()?; Ok(Value::Null) }
            "workspace/buildTargets" => { self.loaded()?; Ok(json!({ "targets": self.targets })) }
            "buildTarget/sources" => self.items(params, "sources", |e, _, m| Ok(json!(sources(e, m).iter().map(|(d, made)| json!({ "uri": folder(d), "kind": 2, "generated": made })).collect::<Vec<_>>()))),
            "buildTarget/resources" => self.items(params, "resources", |e, _, m| Ok(json!(resources(e, m).iter().map(|d| folder(d)).collect::<Vec<_>>()))),
            "buildTarget/dependencySources" => { self.fetch(params)?; self.items(params, "sources", |e, _, m| Ok(json!(external(e, m).into_iter().flat_map(|n| dependency_sources(e, n)).map(|f| uri(&f)).collect::<BTreeSet<_>>()))) }
            "buildTarget/dependencyModules" => { self.fetch(params)?; self.items(params, "modules", |e, _, m| Ok(external(e, m).into_iter().map(|n| dependency_module(e, n)).collect())) }
            "buildTarget/javacOptions" => {
                self.fetch(params)?;
                let client = self.client.clone();
                let mut v = self.items(params, "javac", |e, _, m| Ok(javac(e, m, &client)))?;
                for i in v["items"].as_array_mut().into_iter().flatten() { let mut o = i["javac"].take(); o["target"] = i["target"].take(); *i = o; }
                Ok(v)
            }
            "buildTarget/inverseSources" => {
                let file = path(params["textDocument"]["uri"].as_str().unwrap_or("")).ok_or((PARAMS, "textDocument.uri is no file".to_string()))?;
                self.loaded()?;
                let e = self.held.as_ref().unwrap();
                // An editor may name the project by a link to it.
                let real = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                let of: Vec<Value> = self.modules.iter().filter(|(_, m)| e.p.module(m).is_some_and(|m| sources(e, m).iter().any(|(d, _)| file.starts_with(d) || real.starts_with(d)))).map(|(id, _)| json!({ "uri": id })).collect();
                Ok(json!({ "targets": of }))
            }
            "buildTarget/compile" => self.compile(params),
            "buildTarget/test" => self.test(params),
            _ => Err((NO_METHOD, format!("Tandoor does not know {method}"))),
        }
    }

    fn out(&self) -> Out { let c = self.client.clone(); Arc::new(move |_, t| c.log(3, t)) }

    /// Reads the build files and the lock, which Tandoor brings up to date as for any build. The project's lock file must be held.
    fn read(&mut self) -> Res {
        let out = self.out();
        let mut p = crate::load(self.root)?;
        crate::with_referenced_fixtures(&mut p);
        let mut notes = BTreeSet::new();
        // With --locked nothing may be added for the tests, and all else still works without them.
        if self.how.locked && crate::read_lock(self.root)?.is_some_and(|l| !l.tests()) {
            notes.insert(format!("{} has no libraries for tests, and --locked keeps it so: the tests are left out. Run `tandoor test` once without --locked", lock::FILE));
        } else { crate::with_tests(&mut p); }
        let (app, v, need) = crate::whole(&p, &self.how, |_| true)?;
        let l = crate::locked_targets(self.root, &mut p, &need, &self.how, &out)?;
        notes.extend(crate::moving::warnings(&p, &l, &v.name)?);
        let name = v.name.clone();
        let e = crate::engine(p, l, v, &app, &mut self.held)?;
        let (known, left): (Vec<&Module>, Vec<&Module>) = e.p.modules.iter().filter(|m| !m.is_asset_pack()).partition(|m| e.lock.lists.contains_key(&lock::key("compile", &m.path, &e.variant(m).name)));
        if !left.is_empty() { notes.insert(format!("no variant of {} goes with {app} {name}. `tandoor bsp --variant` selects another", left.iter().map(|m| m.path.as_str()).collect::<Vec<_>>().join(", "))); }
        let modules: BTreeMap<String, String> = known.iter().map(|m| (id(self.root, m), m.path.clone())).collect();
        let targets: Vec<Value> = known.iter().map(|m| target(e, m, &modules)).collect();
        for n in notes.difference(&self.notes) { self.client.show(2, n); }
        self.notes = notes;
        self.modules = modules;
        let old = std::mem::replace(&mut self.targets, targets);
        if !old.is_empty() {
            let by = |l: &[Value]| -> BTreeMap<String, Value> { l.iter().map(|t| (t["id"]["uri"].as_str().unwrap_or("").to_string(), t.clone())).collect() };
            let (a, b) = (by(&old), by(&self.targets));
            // 1: new, 2: changed, 3: gone.
            let changes: Vec<Value> = a.keys().chain(b.keys()).collect::<BTreeSet<_>>().into_iter().filter(|k| a.get(*k) != b.get(*k))
                .map(|k| json!({ "target": { "uri": k }, "kind": if !a.contains_key(k) { 1 } else if b.contains_key(k) { 2 } else { 3 } })).collect();
            if !changes.is_empty() { self.client.tell("buildTarget/didChange", json!({ "changes": changes })); }
        }
        Ok(())
    }
    fn reload(&mut self) -> Result<(), Fail> {
        let r = crate::alone(self.root, &self.out()).and_then(|_guard| self.read());
        self.build_files(r.as_ref().err().map(String::as_str), None);
        r.map_err(internal)
    }
    fn loaded(&mut self) -> Result<(), Fail> { if self.held.is_some() { Ok(()) } else { self.reload() } }

    /// Says what is wrong with the build files, or that nothing is any more.
    fn build_files(&mut self, wrong: Option<&str>, origin: Option<&Value>) {
        let mut now: Said = BTreeMap::new();
        for p in wrong.iter().flat_map(|w| Problem::all(self.root, w)) {
            match p.file.as_ref().map(|f| self.root.join(f)).filter(|f| f.is_file()) {
                Some(f) => now.entry((String::new(), f.clone())).or_default().push(diagnostic(&f, &p, 1)),
                None => self.client.log(1, &p.to_string()),
            }
        }
        let gone: Vec<_> = self.said.keys().filter(|k| k.0.is_empty() && !now.contains_key(*k)).cloned().collect();
        for k in gone { self.said.remove(&k); self.publish(&k, &[], origin); }
        for (k, l) in now { self.publish(&k, &l, origin); self.said.insert(k, l); }
    }
    fn publish(&self, (module, file): &(String, PathBuf), l: &[Value], origin: Option<&Value>) {
        let has = |m: &str| self.modules.iter().find(|x| x.1 == m).map(|x| x.0.clone());
        let e = self.held.as_ref();
        // A build file belongs to its module. That of the project belongs to no target, but the protocol wants one.
        let own = || e?.p.modules.iter().find(|m| self.root.join(&m.file) == *file).and_then(|m| has(&m.path));
        let target = has(module).or_else(own).or_else(|| self.modules.keys().next().cloned()).unwrap_or_else(|| uri(self.root));
        let mut v = json!({ "textDocument": { "uri": uri(file) }, "buildTarget": { "uri": target }, "diagnostics": l, "reset": true });
        if let Some(o) = origin { v["originId"] = o.clone(); }
        self.client.tell("build/publishDiagnostics", v);
    }

    /// The modules that a request names.
    fn wanted(&self, params: &Value) -> Result<Vec<(String, String)>, Fail> {
        params["targets"].as_array().ok_or((PARAMS, "targets is missing".to_string()))?.iter().map(|t| {
            let id = t["uri"].as_str().ok_or((PARAMS, "a target needs a uri".to_string()))?;
            self.modules.get(id).map(|m| (id.to_string(), m.clone())).ok_or_else(|| (PARAMS, format!("there is no build target {id}. Ask for workspace/buildTargets again")))
        }).collect()
    }
    /// An answer with one item for each target.
    fn items(&mut self, params: &Value, name: &str, of: impl Fn(&Engine, &str, &Module) -> Res<Value>) -> Result<Value, Fail> {
        self.loaded()?;
        let e = self.held.as_ref().unwrap();
        let items = self.wanted(params)?.iter().map(|(id, m)| Ok(json!({ "target": { "uri": id }, (name): of(e, id, e.module(m)?)? }))).collect::<Res<Vec<_>>>().map_err(internal)?;
        Ok(json!({ "items": items }))
    }
    /// Gets the libraries that are not on this machine yet. Without them an editor still knows the project.
    fn fetch(&mut self, params: &Value) -> Result<(), Fail> {
        self.loaded()?;
        let of = self.wanted(params)?;
        let e = self.held.as_ref().unwrap();
        let of = of.iter().map(|m| e.module(&m.1)).collect::<Res<Vec<_>>>().map_err(internal)?;
        if let Err(x) = get(e, &of, self.how.offline, &self.client) { self.client.show(1, &x); }
        Ok(())
    }

    /// Reads the project again for a request that runs something. `false`: that did not go well, and was said.
    fn prepare(&mut self, origin: Option<&Value>) -> bool {
        let r = self.read();
        self.build_files(r.as_ref().err().map(String::as_str), origin);
        if let Err(e) = &r { self.client.show(1, e); }
        r.is_ok()
    }

    fn compile(&mut self, params: &Value) -> Result<Value, Fail> {
        let origin = params.get("originId").filter(|o| !o.is_null());
        if self.held.is_some() { self.wanted(params)?; }
        let _guard = crate::alone(self.root, &self.out()).map_err(internal)?;
        if !self.prepare(origin) { return Ok(status(origin, ERROR)); }
        let of = self.wanted(params)?;
        let (t, client) = (Instant::now(), self.client.clone());
        let e = self.held.as_ref().unwrap();
        let modules = of.iter().map(|m| e.module(&m.1)).collect::<Res<Vec<_>>>().map_err(internal)?;
        let tasks: Vec<Value> = of.iter().map(|_| json!({ "id": client.task() })).collect();
        for ((id, m), task) in of.iter().zip(&tasks) { client.start(task, &format!("compiling {m}"), "compile-task", json!({ "target": { "uri": id } })); }
        let done = get(e, &modules, self.how.offline, &client).and_then(|_| e.compile(&modules));
        let done = done.unwrap_or_else(|x| { client.show(1, &x); Compiled { modules: BTreeSet::new(), failed: vec![(String::new(), x)] } });
        let needs = modules.iter().map(|m| Ok(e.needed(&[m])?.iter().map(|m| m.path.clone()).collect())).collect::<Res<Vec<BTreeSet<String>>>>().map_err(internal)?;
        self.diagnose(&done, origin);
        let mut all = OK;
        for (((id, m), task), needs) in of.iter().zip(&tasks).zip(&needs) {
            let bad = done.failed.iter().any(|(step, _)| module_of(step).is_none_or(|m| needs.contains(m)));
            let count = |severity: u8| self.said.iter().filter(|x| needs.contains(&x.0.0)).flat_map(|x| x.1).filter(|d| d["severity"] == severity).count();
            // What has no place in a file is an error, too.
            let errors = if bad { count(1).max(1) } else { 0 };
            let mut report = json!({ "target": { "uri": id }, "errors": errors, "warnings": count(2), "time": t.elapsed().as_millis() as u64 });
            if let Some(o) = origin { report["originId"] = o.clone(); }
            client.finish(task, if bad { ERROR } else { OK }, &if bad { format!("{m} does not compile") } else { format!("compiled {m}") }, "compile-report", report);
            if bad { all = ERROR; }
        }
        Ok(status(origin, all))
    }

    fn test(&mut self, params: &Value) -> Result<Value, Fail> {
        let origin = params.get("originId").filter(|o| !o.is_null());
        let want = arguments(params)?;
        if self.held.is_some() { self.wanted(params)?; }
        let _guard = crate::alone(self.root, &self.out()).map_err(internal)?;
        if !self.prepare(origin) { return Ok(status(origin, ERROR)); }
        let of = self.wanted(params)?;
        let (t, client) = (Instant::now(), self.client.clone());
        let e = self.held.as_ref().unwrap();
        let mut need = vec![];
        for (_, m) in &of {
            let m = e.module(m).map_err(internal)?;
            let Some(tested) = &m.tests else { return Err((PARAMS, format!("{} are no tests", m.path))) };
            need.push(m);
            if m.kind == ModuleKind::AndroidApplication { need.push(e.module(tested).map_err(internal)?); }
        }
        let tasks: BTreeMap<&str, (&str, Value)> = of.iter().map(|(id, m)| (m.as_str(), (id.as_str(), json!({ "id": client.task() })))).collect();
        for (m, (id, task)) in &tasks { client.start(task, &format!("testing {m}"), "test-task", json!({ "target": { "uri": id } })); }
        let told: Mutex<BTreeSet<String>> = Mutex::default();
        let report = |module: &str, o: Option<&test::Outcome>| {
            let Some((id, task)) = tasks.get(module) else { return };
            let n = |h: test::How| o.map_or(0, |o| o.count(h));
            let bad = o.is_none() || n(test::How::Failed) > 0;
            let mut data = json!({ "target": { "uri": id }, "passed": n(test::How::Passed), "failed": n(test::How::Failed), "ignored": n(test::How::Skipped), "cancelled": 0, "skipped": 0, "time": o.map_or(t.elapsed().as_millis() as u64, |o| (o.seconds * 1000.0) as u64) });
            if let Some(o) = origin { data["originId"] = o.clone(); }
            let text = match o { None => format!("{module} did not run"), Some(o) if o.same => format!("{module} passed before, and nothing changed"), Some(_) => format!("tested {module}") };
            client.finish(task, if bad { ERROR } else { OK }, &text, "test-report", data);
        };
        let tell = |o: &test::Outcome| {
            let module = format!("{}@test", o.module);
            let Some((_, parent)) = tasks.get(module.as_str()) else { return };
            for c in &o.cases {
                let (task, name) = (json!({ "id": client.task(), "parents": [parent["id"]] }), format!("{}.{}", c.class, c.name));
                client.start(&task, &name, "test-start", json!({ "displayName": name }));
                // 1: passed, 2: failed, 3: ignored.
                let how = match c.how { test::How::Passed => 1, test::How::Failed => 2, test::How::Skipped => 3 };
                let mut data = json!({ "displayName": name, "status": how, "message": c.message });
                if let Some((f, line)) = test::place(c).and_then(|p| place(e, &module, &p)) {
                    data["location"] = json!({ "uri": uri(&f), "range": range(&f, Some(line), None) });
                }
                client.finish(&task, if how == 2 { ERROR } else { OK }, &name, "test-finish", data);
            }
            told.lock().unwrap().insert(module.clone());
            report(&module, Some(o));
        };
        let names: Vec<&str> = tasks.keys().copied().collect();
        let r = get(e, &need, self.how.offline, &client).and_then(|_| e.test(&names, &want, &tell));
        let told = told.into_inner().unwrap();
        for m in names.iter().filter(|m| !told.contains(**m)) { report(m, None); }
        let (ok, done) = match r {
            Err(x) => { client.show(1, &x); (false, None) }
            Ok(r) => {
                let ran = r.outcomes.iter().map(|o| o.cases.len()).sum::<usize>();
                let none = ran == 0 && !want.only.is_empty() && r.broken.is_empty();
                if none { client.show(1, &format!("no test has a name like {}", want.only.join(" or "))); }
                let ok = !none && r.broken.is_empty() && r.outcomes.iter().all(|o| o.count(test::How::Failed) == 0);
                let modules = names.iter().map(|m| e.module(m)).collect::<Res<Vec<_>>>().and_then(|l| e.needed(&l)).map_err(internal)?.iter().map(|m| m.path.clone()).collect();
                (ok, Some(Compiled { modules, failed: r.broken }))
            }
        };
        if let Some(done) = done { self.diagnose(&done, origin); }
        Ok(status(origin, if ok { OK } else { ERROR }))
    }

    /// Says what the compilers found, and takes back what does not hold any more.
    fn diagnose(&mut self, done: &Compiled, origin: Option<&Value>) {
        let e = self.held.as_ref().unwrap();
        let mut now: Said = BTreeMap::new();
        for (step, text) in &done.failed {
            let module = module_of(step).unwrap_or("");
            for p in Problem::all(self.root, text) {
                let file = p.file.as_ref().map(|f| self.root.join(f)).filter(|f| f.is_file());
                if file.is_none() { self.client.log(1, &format!("{step}: {p}")); }
                // An editor shows only what has a place. The build file is where most of these are put right.
                let Some(f) = file.or_else(|| Some(self.root.join(&e.p.module(module)?.file))) else { continue };
                now.entry((module.into(), f.clone())).or_default().push(diagnostic(&f, &p, 1));
            }
        }
        for n in e.notes.lock().unwrap().iter() {
            let p = Problem::of(self.root, n);
            let at = p.file.as_ref().map(|f| self.root.join(f)).filter(|f| f.is_file()).and_then(|f| Some((done.modules.iter().find(|m| e.p.module(m).is_some_and(|m| sources(e, m).iter().any(|(d, _)| f.starts_with(d))))?.clone(), f)));
            match at { Some((m, f)) => now.entry((m, f.clone())).or_default().push(diagnostic(&f, &p, 2)), None => self.client.log(2, n) }
        }
        let failed: BTreeSet<&str> = done.failed.iter().filter_map(|x| module_of(&x.0)).collect();
        let ran: BTreeSet<String> = e.ran.lock().unwrap().keys().filter_map(|s| s.split_once(' ')).filter(|x| ["kotlin", "javac", "ksp", "kapt"].contains(&x.1)).map(|x| x.0.to_string()).collect();
        let mut old = vec![];
        for (k, l) in self.said.iter().filter(|(k, _)| done.modules.contains(&k.0) && !now.contains_key(*k)) {
            let m = k.0.as_str();
            // Its compiler had to wait for a module that failed, so what was said may still be so.
            let waits = || e.p.module(m).and_then(|m| e.needed(&[m]).ok()).is_some_and(|l| l.iter().any(|x| x.path != m && failed.contains(x.path.as_str())));
            if !failed.contains(m) && !ran.contains(m) && waits() { continue; }
            // A compiler that had nothing to do does not repeat its warnings.
            let keep: Vec<Value> = if failed.contains(m) || ran.contains(m) { vec![] } else { l.iter().filter(|d| d["severity"] == 2).cloned().collect() };
            if keep.len() != l.len() { old.push((k.clone(), keep)); }
        }
        for (k, l) in old { self.publish(&k, &l, origin); if l.is_empty() { self.said.remove(&k); } else { self.said.insert(k, l); } }
        for (k, l) in now { self.publish(&k, &l, origin); self.said.insert(k, l); }
    }
}

fn status(origin: Option<&Value>, code: u8) -> Value { let mut v = json!({ "statusCode": code }); if let Some(o) = origin { v["originId"] = o.clone(); } v }
fn module_of(step: &str) -> Option<&str> { step.split_once(' ').map(|x| x.0).filter(|m| m.starts_with(':')) }
fn get(e: &Engine, of: &[&Module], offline: bool, client: &Client) -> Res {
    let (n, b) = e.fetch(of, offline)?;
    if n > 0 { client.log(3, &format!("got {n} files, {:.1} MB", b as f32 / 1e6)); }
    Ok(())
}
/// The options of `tandoor test` that say which tests to run and how.
fn arguments(params: &Value) -> Result<test::Want, Fail> {
    let (mut want, mut l) = (test::Want::default(), params["arguments"].as_array().into_iter().flatten().filter_map(Value::as_str));
    while let Some(a) = l.next() {
        let mut value = || l.next().ok_or((PARAMS, format!("{a} needs a value")));
        match a {
            "--only" => want.only.push(value()?.into()),
            "--again" => want.again = true,
            "--define" => { let (k, v) = value()?.split_once('=').ok_or((PARAMS, "--define needs NAME=VALUE".to_string()))?; want.define.push((k.into(), v.into())); }
            _ => return Err((PARAMS, format!("tests take --only, --again and --define, not {a}"))),
        }
    }
    Ok(want)
}

/// The name of a target. It stays the same in every variant, so that an editor keeps what it knows.
fn id(root: &Path, m: &Module) -> String { format!("{}?module={}", uri(&root.join(&m.dir)), encoded(&m.path)) }
fn target(e: &Engine, m: &Module, known: &BTreeMap<String, String>) -> Value {
    let v = e.variant(m);
    let (compile, runtime) = (e.libs("compile", m), e.libs("runtime", m));
    let used = |n: &String| compile.contains(n) || runtime.contains(n);
    let mut on: Vec<String> = m.owner().map(|t| [t.to_string(), format!("{t}@testFixtures")]).into_iter().flatten().filter(|n| used(n)).collect();
    on.extend(m.dependencies_in(Scope::Main, &v).filter_map(|d| if let On::Module(n) = &d.on { Some(if d.test_fixtures { format!("{n}@testFixtures") } else { n.clone() }) } else { None }));
    // A module may stand in for a library that somebody asks for.
    on.extend(e.p.replace.iter().chain(&m.replace).filter_map(|(_, to)| if let On::Module(n) = to { Some(n.clone()) } else { None }).filter(used));
    let mut seen = BTreeSet::from([m.path.clone()]);
    let dependencies: Vec<Value> = on.into_iter().filter(|n| seen.insert(n.clone())).filter_map(|n| known.iter().find(|k| *k.1 == n)).map(|(id, _)| json!({ "uri": id })).collect();
    let tag = match m.kind { _ if m.tests.is_some() => "test", _ if m.is_synthetic() => "library", ModuleKind::AndroidApplication => "application", ModuleKind::AndroidTest => "integration-test", _ => "library" };
    json!({
        "id": { "uri": id(&e.p.root, m) }, "displayName": m.path, "baseDirectory": uri(&e.p.root.join(&m.dir)), "tags": [tag], "languageIds": LANGUAGES,
        "dependencies": dependencies, "capabilities": { "canCompile": true, "canTest": m.tests.is_some(), "canRun": false, "canDebug": false },
        "dataKind": "jvm", "data": { "javaHome": uri(&e.java), "javaVersion": m.java.to_string() },
    })
}

/// The folders with sources, and whether Tandoor writes them. Those are named before they exist, or an editor would never look for them.
/// The classes R are none of them: Tandoor writes them as class files, which are on the class path.
fn sources(e: &Engine, m: &Module) -> Vec<(PathBuf, bool)> {
    let at = e.at(&m.path);
    let mut all: Vec<(PathBuf, bool)> = ["java", "kotlin"].iter().flat_map(|k| e.folders(m, k)).map(|d| { let made = d.starts_with(&at); (d, made) }).collect();
    let (f, own) = (&m.features, !m.is_synthetic());
    let binding = e.data_binding(m).is_some();
    let mut add = |on: bool, dirs: &[&str]| all.extend(dirs.iter().map(|d| at.join(d)).filter(|d| on || d.is_dir()).map(|d| (d, true)));
    add(m.android.as_ref().is_some_and(|a| a.build_config.is_some()), &["generated/java"]);
    add(own && f.view_binding.is_some() || binding, &["generated/binding"]);
    add(own && f.aidl, &["generated/aidl"]);
    add(own && f.sql_delight.is_some(), &["generated/sqldelight"]);
    add(f.protobuf.is_some(), &["generated/proto-java"]);
    add(f.protobuf.as_ref().is_some_and(|p| p.kotlin), &["generated/proto-kotlin"]);
    add(e.has_ksp(m), &["ksp/kotlin", "ksp/java"]);
    add(e.has_kapt(m), &["kapt/java", "kapt/kotlin"]);
    add(e.has_apt(m) || binding, &["apt-generated"]);
    add(false, &["hilt-generated"]);
    let mut seen = BTreeSet::new();
    all.retain(|x| seen.insert(x.0.clone()));
    all
}
fn resources(e: &Engine, m: &Module) -> Vec<PathBuf> {
    let at = e.at(&m.path);
    let own = ["res", "assets", "resources"].iter().flat_map(|k| e.folders(m, k));
    let made = std::fs::read_dir(at.join("generated-res")).into_iter().flatten().flatten().map(|d| d.path()).chain([at.join("generated-assets"), at.join("ksp/resources")]);
    own.chain(made).filter(|d| d.is_dir()).collect::<BTreeSet<_>>().into_iter().collect()
}

/// The libraries of the lock that a module compiles or runs with, in that order.
fn external<'e>(e: &'e Engine, m: &Module) -> Vec<&'e str> {
    let mut seen = BTreeSet::new();
    let all = |k: &str| e.lock.list(&lock::key(k, &m.path, &e.variant(m).name));
    all("compile").iter().chain(all("runtime")).map(String::as_str).filter(|n| !n.starts_with(':') && seen.insert(*n)).collect()
}
/// The JARs and AARs of a library that are on this machine.
fn locked_files(e: &Engine, name: &str) -> Vec<PathBuf> {
    if let Some(f) = name.strip_prefix("./") { return vec![e.p.root.join(f)]; }
    e.lock.libraries.get(name).into_iter().flatten().filter(|x| x.file.ends_with(".jar") || x.file.ends_with(".aar")).filter_map(|x| e.store.has(name, x)).collect()
}
/// The lock knows no sources. Those that Gradle once downloaded are better to read, the library itself is better than nothing.
fn dependency_sources(e: &Engine, name: &str) -> Vec<PathBuf> { let l = e.store.sources(name); if l.is_empty() { locked_files(e, name) } else { l } }
fn dependency_module(e: &Engine, name: &str) -> Value {
    let mut p = name.split(['#', ':']);
    let (group, artifact, version) = if name.starts_with("./") { ("", name, "") } else { (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or("")) };
    let files = locked_files(e, name);
    // An editor reads classes, and those of an AAR are in JARs inside it.
    let inside = files.iter().any(|f| f.extension().is_some_and(|x| x == "aar")).then(|| e.library(name).ok()).flatten().map_or(vec![], |l| l.0.clone());
    let artifacts: Vec<Value> = files.iter().chain(&inside).map(|f| json!({ "uri": uri(f) })).chain(e.store.sources(name).iter().map(|f| json!({ "uri": uri(f), "classifier": "sources" }))).collect();
    let full = if group.is_empty() { artifact.to_string() } else { format!("{group}:{artifact}") };
    json!({ "name": full, "version": version, "dataKind": "maven", "data": { "organization": group, "name": artifact, "version": version, "artifacts": artifacts } })
}

fn javac(e: &Engine, m: &Module, client: &Client) -> Value {
    let at = e.at(&m.path);
    let java = m.java.to_string();
    let mut options: Vec<String> = ["-source", &java, "-target", &java, "-encoding", "UTF-8", "-g"].map(String::from).into();
    if e.has_apt(m) { options.extend(m.processor_options.iter().map(|(k, v)| if v.is_empty() { format!("-A{k}") } else { format!("-A{k}={v}") })); }
    let mut path = match e.class_path(m, "compile") { Ok(c) => c.jars, Err(x) => { client.show(1, &format!("{}: {x}", m.path)); vec![] } };
    // Until a module is compiled the build does not know what it will leave, but the editor must know where.
    let mut parts = |of: &Module, parts: &[&str]| if !parts.iter().any(|p| e.ver(&format!("{} {p}", of.path)).is_some()) { path.extend(parts.iter().map(|p| e.at(&of.path).join(p))); };
    for n in e.libs("compile", m).iter().filter_map(|n| e.p.module(n)) {
        parts(n, &["kotlin", "javac"]);
        if n.android.is_some() && (!n.is_synthetic() || n.fixtures_android_resources()) { parts(n, &["R.jar"]); }
    }
    if m.android.is_some() && !m.is_synthetic() { parts(m, &["R.jar"]); }
    path.push(at.join("kotlin"));
    let mut seen = BTreeSet::new();
    path.retain(|f| seen.insert(f.clone()));
    // Whether it is a folder an editor cannot see before it exists.
    let class_path: Vec<String> = path.iter().map(|f| if f.extension().is_some_and(|x| x == "jar") { uri(f) } else { folder(f) }).collect();
    json!({ "options": options, "classpath": class_path, "classDirectory": folder(&at.join("javac")) })
}

/// `FooTest.kt:12` in the sources of a module.
fn place(e: &Engine, module: &str, at: &str) -> Option<(PathBuf, u32)> {
    let (name, line) = at.rsplit_once(':')?;
    let f = e.written(e.p.module(module)?).into_iter().find(|f| f.file_name().is_some_and(|n| n == name))?;
    Some((f, line.parse().ok()?))
}
fn diagnostic(file: &Path, p: &Problem, severity: u8) -> Value {
    let text = p.fix.as_ref().map_or(p.text.clone(), |f| format!("{}\nfix: {f}", p.text));
    json!({ "range": range(file, p.line, p.column), "severity": severity, "source": "tandoor", "message": text })
}
/// Compilers count from 1 and name where something begins; editors count from 0 and mark it up to its end: the word, or the whole line.
fn range(file: &Path, line: Option<u32>, column: Option<u32>) -> Value {
    let Some(line) = line.filter(|l| *l > 0) else { return json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }) };
    let text = std::fs::read(file).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let l: Vec<u16> = text.lines().nth(line as usize - 1).unwrap_or("").encode_utf16().collect();
    let word = |c: &u16| char::from_u32(*c as u32).is_none_or(|c| c.is_alphanumeric() || c == '_');
    let (from, to) = match column.filter(|c| *c > 0) {
        Some(c) => { let c = c as usize - 1; let n = l.iter().skip(c).take_while(|c| word(c)).count(); (c, c + n.max(1)) }
        None => (l.iter().take_while(|c| **c == 32 || **c == 9).count(), l.len()),
    };
    json!({ "start": { "line": line - 1, "character": from }, "end": { "line": line - 1, "character": to } })
}

fn encoded(t: &str) -> String { t.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~/:@".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }
fn uri(p: &Path) -> String { use std::os::unix::ffi::OsStrExt; format!("file://{}", p.as_os_str().as_bytes().iter().map(|b| if b.is_ascii_alphanumeric() || b"-._~/@".contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>().trim_end_matches('/')) }
/// The protocol tells folders by the slash at the end.
fn folder(p: &Path) -> String { uri(p) + "/" }
pub fn path(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let r = uri.strip_prefix("file:")?;
    let r = r.strip_prefix("//").map_or(Some(r), |r| r.find('/').map(|i| &r[i..]))?.split(['?', '#']).next()?;
    let (b, mut out, mut i) = (r.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'%' { out.push(u8::from_str_radix(r.get(i + 1..i + 3)?, 16).ok()?); i += 3; } else { out.push(b[i]); i += 1; }
    }
    let p = PathBuf::from(std::ffi::OsString::from_vec(out));
    p.is_absolute().then(|| files::plain(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_have_a_header_and_exactly_so_many_bytes() {
        let mut r = io::Cursor::new("Content-Length: 4\r\n\r\n\"é\"content-type: x\r\nCONTENT-LENGTH:2\r\n\r\n{}".as_bytes());
        assert_eq!(read(&mut r).unwrap().unwrap(), "\"é\"".as_bytes());
        assert_eq!(read(&mut r).unwrap().unwrap(), b"{}");
        assert_eq!(read(&mut r), Ok(None));
        for bad in ["Content-Length: 9\r\n\r\n{}", "Content-Length: x\r\n\r\n", "Type: a\r\n\r\n{}", "nonsense\r\n\r\n", "Content-Length: 2", "Content-Length: 99999999999\r\n\r\n"] {
            assert!(read(&mut io::Cursor::new(bad.as_bytes())).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_tandoor_sends_is_framed_by_its_bytes() {
        #[derive(Clone, Default)]
        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared { fn write(&mut self, b: &[u8]) -> io::Result<usize> { self.0.lock().unwrap().extend(b); Ok(b.len()) } fn flush(&mut self) -> io::Result<()> { Ok(()) } }
        let to = Shared::default();
        let c = Client { to: Mutex::new(Box::new(to.clone())), tasks: Default::default() };
        c.log(3, "größer\n");
        c.answer(json!(7), Err((PARAMS, "no".into())));
        let mut r = io::Cursor::new(to.0.lock().unwrap().clone());
        let mut next = || serde_json::from_slice::<Value>(&read(&mut r).unwrap().unwrap()).unwrap();
        assert_eq!(next(), json!({ "jsonrpc": "2.0", "method": "build/logMessage", "params": { "type": 3, "message": "größer\n" } }));
        assert_eq!(next(), json!({ "jsonrpc": "2.0", "id": 7, "error": { "code": PARAMS, "message": "no" } }));
    }

    #[test]
    fn names_of_files_survive_the_trip() {
        for p in ["/a b/ü#?%.kt", "/a/b", "/x;y,z/+"] { assert_eq!(path(&uri(Path::new(p))).unwrap(), Path::new(p)); }
        assert_eq!(uri(Path::new("/a b/c")), "file:///a%20b/c");
        assert_eq!(folder(Path::new("/a")), "file:///a/");
        for same in ["file:/a/b", "file://localhost/a/b", "file:///a/x/../b/", "file:///a/b?module=:a"] { assert_eq!(path(same).unwrap(), Path::new("/a/b"), "{same}"); }
        for bad in ["", "/a", "http://x/a", "file://x", "file:a", "file:///%zz", "file:///%2"] { assert!(path(bad).is_none(), "{bad}"); }
    }

    #[test]
    fn marks_the_word_or_the_line() {
        let f = std::env::temp_dir().join(format!("tandoor-bsp-{}", files::unique()));
        files::write(&f, "one\n  \u{1F600} = Missing()\n".as_bytes()).unwrap();
        let at = |l, c| { let r = range(&f, l, c); [&r["start"], &r["end"]].map(|p| (p["line"].as_u64().unwrap(), p["character"].as_u64().unwrap())) };
        assert_eq!(at(Some(2), Some(8)), [(1, 7), (1, 14)]);
        assert_eq!(at(Some(2), Some(15)), [(1, 14), (1, 15)]);
        assert_eq!(at(Some(2), None), [(1, 2), (1, 16)]);
        assert_eq!(at(None, None), [(0, 0), (0, 0)]);
        assert_eq!(at(Some(9), Some(4)), [(8, 3), (8, 4)]);
        files::remove(&f).unwrap();
    }

    #[test]
    fn tests_take_the_options_of_the_command() {
        let of = |a: Value| arguments(&json!({ "arguments": a }));
        let w = of(json!(["--only", "A.b", "--again", "--define", "x=y=z"])).unwrap();
        assert_eq!((w.only, w.again, w.define), (vec!["A.b".to_string()], true, vec![("x".into(), "y=z".into())]));
        assert!(arguments(&json!({})).unwrap().only.is_empty());
        for bad in [json!(["--only"]), json!(["--define", "x"]), json!(["A"])] { assert_eq!(of(bad).unwrap_err().0, PARAMS); }
    }
}
