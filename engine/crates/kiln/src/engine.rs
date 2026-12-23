//! What a build knows and keeps: the project, the compilers, and for every step what it was last given.
use crate::{files::{err, remove, write, Hashes, Store}, lock::Lock, reach::Names, shape, worker::{Answer, Failed, Msg, Worker}};
use blake3::Hasher;
use kiln_android::{aapt2::Aapt2, symbols::Table, zip::Archive};
use kiln_xdl::project::{Project, Variant};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet, HashMap, HashSet}, fmt::Write as _, fs, path::{Path, PathBuf}, sync::{atomic::{AtomicU32, Ordering}, Arc, Mutex, OnceLock}, time::Instant};

pub type Res<T = ()> = Result<T, String>;

/// What a step was given when it last ran, or when it was last found that it need not run.
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Rec { /// Everything whose change means starting afresh.
    pub key: String, /// Its files with the hash of what counts of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub files: BTreeMap<String, String>, /// The versions of the class folders it saw, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub saw: Vec<(String, Ver)>, /// Kotlin: the snapshots at the last compile, which `saw` may be ahead of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub compiled: Vec<String>, /// Whatever the step wants to tell those after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub gives: Vec<String> }
/// One state of a class folder or class jar: hash of everything, Kotlin's snapshot, and the list of its classes.
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, Debug)]
pub struct Ver { pub all: String, pub snap: String, pub classes: String }
#[derive(Default, Serialize, Deserialize)]
struct Saved { version: String, steps: BTreeMap<String, Rec>, outs: BTreeMap<String, Ver>, took: BTreeMap<String, f32> }

/// A class as others see it.
#[derive(Clone, PartialEq, Debug)]
pub struct Class { pub shape: String, pub declared: Vec<String>, pub mentioned: Vec<String>, pub supers: Vec<String> }
pub type Classes = BTreeMap<String, Class>;
/// The class jars of a library and its unpacked AAR.
pub type Library = Arc<(Vec<PathBuf>, Option<kiln_android::aar::Aar>)>;

pub struct Sdk { pub boot: PathBuf, pub lambda: Option<PathBuf>, /// android.jar and the optional libraries beside it.
    pub full: Vec<PathBuf> }

pub struct Engine {
    pub p: Project, pub lock: Lock, pub v: Variant, pub store: Arc<Store>, pub hashes: Hashes, /// `.kiln/<variant>`.
    pub dir: PathBuf, pub java: PathBuf, pub threads: usize, saved: Mutex<Saved>, worker: OnceLock<Worker>, aapt: OnceLock<Aapt2>, home: PathBuf,
    classes: Mutex<HashMap<String, Arc<Classes>>>, names: Mutex<HashMap<String, Arc<Names>>>, pub tables: Mutex<HashMap<String, Arc<Table>>>, diffs: Mutex<HashMap<String, Arc<OnceLock<Res<HashSet<u64>>>>>>,
    /// Steps that really ran in this build, with the reason, and warnings.
    pub ran: Mutex<BTreeMap<String, String>>, pub notes: Mutex<BTreeSet<String>>, pub failed: Mutex<Vec<(String, String)>>, sdks: Mutex<HashMap<i64, Arc<Sdk>>>, libraries: Mutex<HashMap<String, Library>>, once: Mutex<HashMap<String, Arc<OnceLock<Res<PathBuf>>>>>, }

/// Changes when what a step writes changes without its inputs doing so.
const VERSION: &str = "1";

pub fn hash(parts: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String { let mut h = Hasher::new(); for p in parts { let p = p.as_ref(); h.update(&(p.len() as u64).to_le_bytes()); h.update(p); } h.finalize().to_hex()[..32].to_string() }
pub fn s(p: &Path) -> String { p.to_string_lossy().into_owned() }
pub fn android<T>(r: kiln_android::Result<T>) -> Res<T> { r.map_err(|e| e.to_string()) }

impl Engine {
    pub fn open(p: Project, lock: Lock, v: Variant, store: Arc<Store>, home: PathBuf) -> Res<Engine> {
        let java = match std::env::var_os("JAVA_HOME") { Some(h) if !h.is_empty() => PathBuf::from(h), _ => { let j = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("java")).find(|f| f.is_file())).ok_or("no Java found: set JAVA_HOME to a JDK")?; fs::canonicalize(&j).map_err(err(&j))?.ancestors().nth(2).unwrap().to_path_buf() } };
        if !java.join("bin/javac").is_file() { return Err(format!("{} is not a JDK (it has no bin/javac): set JAVA_HOME", java.display())); }
        let name = if v.name.is_empty() { "main" } else { &v.name }; let dir = std::env::var_os("KILN_OUT").map_or_else(|| p.root.join(".kiln"), PathBuf::from).join(name);
        let mut saved: Saved = fs::read(dir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let version = hash([VERSION, env!("CARGO_PKG_VERSION"), &s(&java)]); if saved.version != version { remove(&dir)?; saved = Saved { version, ..Default::default() }; }
        let threads = std::env::var("KILN_THREADS").ok().and_then(|t| t.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
        Ok(Engine { p, lock, v, store, hashes: Default::default(), dir, java, threads, saved: Mutex::new(saved), worker: OnceLock::new(), aapt: OnceLock::new(), home, classes: Default::default(), names: Default::default(), tables: Default::default(), diffs: Default::default(), ran: Default::default(), notes: Default::default(), failed: Default::default(), sdks: Default::default(), libraries: Default::default(), once: Default::default() })
    }
    pub fn save(&self) -> Res { let b = serde_json::to_vec(&*self.saved.lock().unwrap()).map_err(|e| e.to_string())?; write(&self.dir.join("state.json"), &b) }
    /// Between two builds of the same process: new files, new project, same compilers.
    pub fn again(&mut self, p: Project, lock: Lock) {
        if lock.text() != self.lock.text() { self.libraries.lock().unwrap().clear(); }
        self.p = p; self.lock = lock; self.diffs.lock().unwrap().clear(); self.ran.lock().unwrap().clear(); self.notes.lock().unwrap().clear(); self.once.lock().unwrap().clear();
        // Somebody deleted what the steps left: then nothing is known any more.
        if !self.dir.join("state.json").is_file() { let mut g = self.saved.lock().unwrap(); g.steps.clear(); g.outs.clear(); self.classes.lock().unwrap().clear(); self.names.lock().unwrap().clear(); self.tables.lock().unwrap().clear(); }
    }

    /// False if the compilers have ended.
    pub fn usable(&self) -> bool { self.worker.get().is_none_or(|w| w.call(Msg::step("ping")).is_ok()) }

    pub fn rec(&self, step: &str) -> Option<Rec> { self.saved.lock().unwrap().steps.get(step).cloned() }
    pub fn done(&self, step: &str, r: Rec) { self.saved.lock().unwrap().steps.insert(step.into(), r); }
    pub fn forget(&self, step: &str) { self.saved.lock().unwrap().steps.remove(step); }
    pub fn ver(&self, out: &str) -> Option<Ver> { self.saved.lock().unwrap().outs.get(out).cloned() }
    pub fn took(&self, step: &str) -> Option<f32> { self.saved.lock().unwrap().took.get(step).copied() }
    /// Notes that a step really worked, for how long, and why.
    pub fn worked(&self, step: &str, since: Instant, why: impl Into<String>) { self.saved.lock().unwrap().took.insert(step.into(), since.elapsed().as_secs_f32()); self.ran.lock().unwrap().insert(step.into(), why.into()); }

    /// The folder for a module's files.
    pub fn at(&self, module: &str) -> PathBuf { self.dir.join(module.trim_start_matches(':').replace(':', "/")) }
    /// Runs a step only if its key changed or `outs` are gone. True if it ran.
    pub fn keyed(&self, step: &str, key: String, outs: &[&Path], run: impl FnOnce() -> Res<Vec<String>>) -> Res<bool> {
        if self.rec(step).is_some_and(|r| r.key == key) && outs.iter().all(|o| o.exists()) { return Ok(false); }
        let why = if self.rec(step).is_some() { "something it reads changed" } else { "first time" }; self.forget(step); let t = Instant::now(); let gives = run()?; self.done(step, Rec { key, gives, ..Default::default() }); self.worked(step, t, why); Ok(true)
    }
    /// Something that is the same for everyone with the same key; made once per machine. `make` gets a new folder to fill.
    pub fn shared(&self, kind: &str, key: &str, make: impl FnOnce(&Path) -> Res) -> Res<PathBuf> {
        let to = self.store.dir.join(kind).join(key); let cell = self.once.lock().unwrap().entry(format!("{kind}/{key}")).or_default().clone();
        cell.get_or_init(|| {
            if to.is_dir() { return Ok(to.clone()); }
            static N: AtomicU32 = AtomicU32::new(0); let tmp = self.store.dir.join("new").join(format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&tmp).map_err(err(&tmp))?; fs::create_dir_all(to.parent().unwrap()).map_err(err(&to))?;
            if let Err(e) = make(&tmp) { let _ = remove(&tmp); return Err(e); }
            // Another process may have been faster; its result is as good.
            if let Err(e) = fs::rename(&tmp, &to) { let _ = remove(&tmp); if !to.is_dir() { return Err(err(&to)(e)); } }
            Ok(to.clone())
        }).clone()
    }
    /// The checksum that stands for a file from outside. Those in the store and in Gradle's cache were checked when they were found.
    pub fn sum(&self, library: &str) -> String { hash(self.lock.libraries.get(library).into_iter().flatten().map(|f| f.1.as_str())) }
    pub fn tool(&self, name: &str) -> Res<Vec<PathBuf>> { let t = self.lock.tool(name, &self.store)?; if t.is_empty() { return Err(format!("{} does not list the tool `{name}`: run `kiln import` again", crate::lock::FILE)); } Ok(t) }
    pub fn tool_sum(&self, name: &str) -> String { hash(self.lock.list("tool", name).iter().map(|n| self.sum(n))) }
    /// The files of a library, with its AAR unpacked: (class jars, unpacked AAR).
    pub fn library(&self, name: &str) -> Res<Library> {
        if let Some(l) = self.libraries.lock().unwrap().get(name) { return Ok(l.clone()); }
        let mut jars = vec![]; let mut aar = None;
        for f in self.lock.files(name, &self.store)? {
            match f.extension().and_then(|e| e.to_str()) {
                Some("jar") => jars.push(f), Some("aar") => { let a = android(kiln_android::aar::unpack(&f, &self.store.dir.join("aar").join(self.sum(name))))?; jars.extend(a.jars.iter().cloned()); if aar.replace(a).is_some() { return Err(format!("{name} has more than one AAR")); } }
                _ => {} // for example the .pom of a platform
            }
        }
        let l = Arc::new((jars, aar)); self.libraries.lock().unwrap().insert(name.into(), l.clone()); Ok(l)
    }
    pub fn sdk(&self, api: i64) -> Res<Arc<Sdk>> {
        if let Some(s) = self.sdks.lock().unwrap().get(&api) { return Ok(s.clone()); }
        let root = kiln_xdl::outside::Outside::read(&self.p.root, &[]).ok().and_then(|o| o.look_up(&kiln_xdl::outside::Source { kind: kiln_xdl::outside::SourceKind::LocalProperty, name: "sdk.dir".into(), otherwise: None, at: String::new() }).ok()).map(PathBuf::from)
            .or_else(|| ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().find_map(std::env::var_os).map(PathBuf::from)).ok_or("where is the Android SDK? Set ANDROID_HOME, or sdk.dir in local.properties")?;
        let d = [format!("android-{api}"), format!("android-{api}.0")].iter().map(|n| root.join("platforms").join(n)).find(|d| d.join("android.jar").is_file()).ok_or_else(|| format!("the Android SDK at {} has no platform {api}", root.display()))?;
        let boot = d.join("android.jar"); let mut full = vec![boot.clone()]; full.extend(Some(d.join("uiautomator.jar")).filter(|f| f.is_file())); full.extend(crate::files::list(&d.join("optional"), &|n| n.ends_with(".jar")));
        let lambda = self.p.android_build_tools.as_ref().map(|v| root.join("build-tools").join(v).join("core-lambda-stubs.jar")).filter(|f| f.is_file());
        let s = Arc::new(Sdk { boot, lambda, full }); self.sdks.lock().unwrap().insert(api, s.clone()); Ok(s)
    }

    pub fn aapt(&self) -> Res<&Aapt2> {
        if self.aapt.get().is_none() { let j = self.tool("aapt2")?; let exe = android(kiln_android::aapt2::unpack(&j[0], &self.store.dir.join("aapt2")))?; let _ = self.aapt.set(Aapt2::new(&exe, self.threads)); }
        Ok(self.aapt.get().unwrap())
    }
    pub fn worker(&self) -> Res<&Worker> {
        // Only one thread may start it; the others wait here.
        static START: Mutex<()> = Mutex::new(()); let _g = START.lock().unwrap(); if let Some(w) = self.worker.get() { return Ok(w); } self.start_worker()
    }
    fn start_worker(&self) -> Res<&Worker> {
        let mut cp = vec![s(&self.home)]; cp.extend(self.tool("worker")?.iter().map(|p| s(p))); let log = self.dir.join("worker.log"); fs::create_dir_all(&self.dir).map_err(err(&self.dir))?; let f = fs::File::create(&log).map_err(err(&log))?;
        let heap = std::env::var("KILN_HEAP").unwrap_or_else(|_| "3g".into()); let mut o: Vec<String> = [&format!("-Xmx{heap}"), "-XX:+UseParallelGC", "-XX:ReservedCodeCacheSize=512m", "-Xss8m", "-Djava.awt.headless=true", "--add-opens=java.base/java.lang=ALL-UNNAMED", "--enable-native-access=ALL-UNNAMED"].iter().map(|x| x.to_string()).collect();
        o.push(format!("-Didea.home.path={}", self.dir.display())); o.extend(["api", "util", "file", "tree", "code"].iter().map(|x| format!("--add-exports=jdk.compiler/com.sun.tools.javac.{x}=ALL-UNNAMED")));
        o.extend(std::env::var("KILN_JAVA_OPTIONS").unwrap_or_default().split_whitespace().map(String::from));
        let w = Worker::start(&self.java.join("bin/java"), &o, &cp.join(":"), f).map_err(|e| format!("cannot start Java: {e}"))?; let _ = self.worker.set(w); Ok(self.worker.get().unwrap())
    }
    pub fn call(&self, m: Msg) -> Res<Answer> {
        match self.worker()?.call(m) {
            Ok(a) => { self.notes.lock().unwrap().extend(a.notes.iter().filter(|n| !n.error).map(|n| n.text.clone())); Ok(a) }
            Err(Failed(n)) => { let e: Vec<&str> = n.iter().filter(|n| n.error).map(|n| n.text.as_str()).collect(); Err(if e.is_empty() { n.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join("\n") } else { e.join("\n") }) }
        }
    }

    /// Looks at a class folder or jar after a step wrote it, and remembers its version. `None` if it is not there.
    pub fn look(&self, out: &str, path: &Path, kotlin: &Msg) -> Res<Option<Ver>> {
        if !path.exists() { self.saved.lock().unwrap().outs.remove(out); return Ok(None); }
        let mut classes: Vec<Vec<u8>> = vec![];
        let all = if path.is_dir() { let t = self.hashes.tree(path)?; hash(t.iter().flat_map(|(n, h)| [n.as_bytes().to_vec(), h.as_bytes().to_vec()])) } else { self.hashes.of(path)?.to_hex()[..32].to_string() };
        if let Some(v) = self.ver(out).filter(|v| v.all == all && Path::new(&v.snap).is_file() && self.dir.join("classes").join(&v.classes).is_file()) { return Ok(Some(v)); }
        if path.is_dir() { for f in crate::files::list(path, &|n| n.ends_with(".class")) { classes.push(fs::read(&f).map_err(err(&f))?); } } else { let a = android(Archive::open(path))?; for e in a.entries.iter().filter(|e| e.name.ends_with(".class")) { classes.push(android(a.read(e))?); } }
        let mut text = String::new();
        for b in &classes { let r = shape::refs(b)?; let _ = writeln!(text, "{}\t{}\t{}\t{}\t{}", r.name, shape::class(b)?.map_or("-".into(), |h| h.to_hex()[..16].to_string()), r.declared.join(","), r.mentioned.join(","), r.supers.join(",")); }
        let id = hash([&text]); let f = self.dir.join("classes").join(&id); if !f.is_file() { write(&f, text.as_bytes())?; }
        let mut m = Msg::step("snapshot"); m.0.extend(kotlin.0.iter().cloned()); let a = self.call(m.with("entry", s(path)).with("to", s(&self.dir.join("snapshots"))).with("members", "true"))?;
        let v = Ver { all, snap: a.msg.get("file").ok_or("the snapshot step gave no file")?.into(), classes: id }; self.saved.lock().unwrap().outs.insert(out.into(), v.clone()); Ok(Some(v))
    }
    pub fn classes(&self, v: &Ver) -> Res<Arc<Classes>> {
        if let Some(c) = self.classes.lock().unwrap().get(&v.classes) { return Ok(c.clone()); }
        let f = self.dir.join("classes").join(&v.classes); let t = fs::read_to_string(&f).map_err(err(&f))?; let list = |x: &str| x.split(',').filter(|x| !x.is_empty()).map(String::from).collect();
        let c: Classes = t.lines().filter_map(|l| { let mut p = l.split('\t'); Some((p.next()?.to_string(), Class { shape: p.next()?.into(), declared: list(p.next()?), mentioned: list(p.next()?), supers: list(p.next()?) })) }).collect();
        let c = Arc::new(c); self.classes.lock().unwrap().insert(v.classes.clone(), c.clone()); Ok(c)
    }
    /// In a few words, which of a step's files changed.
    pub fn why(&self, old: Option<&Rec>, new: &Rec) -> String {
        let Some(o) = old else { return "first time, or its settings or libraries changed".into() };
        let l: Vec<&str> = o.files.keys().chain(new.files.keys()).filter(|f| o.files.get(*f) != new.files.get(*f)).map(|f| f.rsplit('/').next().unwrap()).collect::<BTreeSet<_>>().into_iter().collect();
        if !l.is_empty() { return format!("changed: {}{}", l[..l.len().min(3)].join(", "), if l.len() > 3 { format!(" and {} more", l.len() - 3) } else { String::new() }); }
        let m: BTreeSet<&str> = new.saw.iter().filter(|x| !o.saw.contains(x)).chain(o.saw.iter().filter(|x| !new.saw.contains(x))).map(|x| x.0.split(' ').next().unwrap()).collect(); format!("uses what changed in {}", m.into_iter().collect::<Vec<_>>().join(", "))
    }
    /// Classes that are new, gone, or look different from outside.
    pub fn changed_classes(&self, a: &[(String, Ver)], b: &[(String, Ver)]) -> Res<HashSet<String>> {
        let (x, y): (HashMap<&str, &Ver>, HashMap<&str, &Ver>) = (a.iter().map(|e| (e.0.as_str(), &e.1)).collect(), b.iter().map(|e| (e.0.as_str(), &e.1)).collect()); let mut out = HashSet::new(); let none = Arc::new(Classes::new());
        for k in x.keys().chain(y.keys()).collect::<HashSet<_>>() {
            let (p, q) = (x.get(k), y.get(k)); if p.map(|v| &v.classes) == q.map(|v| &v.classes) { continue; }
            let (p, q) = (p.map_or(Ok(none.clone()), |v| self.classes(v))?, q.map_or(Ok(none.clone()), |v| self.classes(v))?);
            out.extend(p.keys().chain(q.keys()).filter(|c| p.get(*c).map(|c| &c.shape) != q.get(*c).map(|c| &c.shape)).cloned());
        }
        Ok(out)
    }
    /// The names that differ between two states of a class path, as Kotlin compares them: members of subclasses included.
    pub fn changed_names(&self, a: &[(String, Ver)], b: &[(String, Ver)], kotlin: &Msg) -> Res<Arc<OnceLock<Res<HashSet<u64>>>>> {
        let list = |l: &[(String, Ver)]| l.iter().map(|e| e.1.snap.clone()).collect::<Vec<_>>(); let (x, y) = (list(a), list(b)); let k = hash(x.iter().map(String::as_str).chain(["->"]).chain(y.iter().map(String::as_str)));
        let cell = self.diffs.lock().unwrap().entry(k).or_default().clone();
        cell.get_or_init(|| {
            if x == y { return Ok(HashSet::new()); }
            let mut m = Msg::step("changes"); m.0.extend(kotlin.0.iter().cloned()); let r = self.call(m.all("before", x.iter().map(String::as_str)).all("after", y.iter().map(String::as_str)))?;
            r.msg.list("name").map(|n| u64::from_str_radix(n, 16).map_err(|e| format!("the comparison gave the odd name {n}: {e}"))).collect()
        });
        Ok(cell)
    }
    pub fn names(&self, module: &str) -> Arc<Names> { self.names.lock().unwrap().entry(module.into()).or_insert_with(|| Arc::new(fs::read(self.at(module).join("names")).ok().and_then(|b| Names::read(&b).ok()).unwrap_or_else(Names::unknown))).clone() }
    pub fn new_names(&self, module: &str) { self.names.lock().unwrap().remove(module); }

    /// Removes descriptions that nothing refers to any more.
    pub fn tidy(&self) {
        let g = self.saved.lock().unwrap(); let vers = || g.steps.values().flat_map(|r| r.saw.iter().map(|x| &x.1)).chain(g.outs.values());
        let snaps: HashSet<&str> = vers().map(|v| v.snap.as_str()).chain(g.steps.values().flat_map(|r| r.compiled.iter().map(String::as_str))).collect(); let cl: HashSet<&str> = vers().map(|v| v.classes.as_str()).collect();
        for e in fs::read_dir(self.dir.join("snapshots")).into_iter().flatten().flatten() { if !snaps.contains(s(&e.path()).as_str()) { let _ = fs::remove_file(e.path()); } }
        for e in fs::read_dir(self.dir.join("classes")).into_iter().flatten().flatten() { if !cl.contains(e.file_name().to_string_lossy().as_ref()) { let _ = fs::remove_file(e.path()); } }
        self.classes.lock().unwrap().retain(|k, _| cl.contains(k.as_str()));
    }
}
