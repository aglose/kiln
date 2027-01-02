//! What a build knows and keeps: the project, the compilers, and for every step what it was last given.
use crate::{files::{err, remove, stamp_of, unique, write, Hashes, Stamp, Store}, lock::Lock, reach::Names, settings, shape, worker::{Answer, Failed, Msg, Worker, Workers}};
use blake3::Hasher;
use tandoor_android::{aapt2::Aapt2, symbols::Table, zip::Archive};
use tandoor_xdl::project::{Project, Variant};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet, HashMap, HashSet}, fs, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}, time::Instant};

pub type Res<T = ()> = Result<T, String>;

/// What a step was given when it last ran, or when it was last found that it need not run.
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Rec { /// Everything whose change means starting afresh.
    pub key: String, /// Its files with the hash of what counts of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub files: BTreeMap<String, String>, /// The versions of the class folders it saw, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub saw: Vec<(String, Ver)>, /// Kotlin: the snapshots at the last compile, which `saw` may be ahead of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub compiled: Vec<String>, /// Whatever the step wants to tell those after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub gives: Vec<String>,
    /// Kotlin with Metro: per source what is left without ordinary functions, see [`crate::shape::frame`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub frames: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub dex_warnings: Option<Box<crate::dex_warnings::Metadata>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ksp: Option<crate::ksp::State> }
/// One state of a class folder or class jar: hash of everything, Kotlin's snapshot,
/// and the class index (empty for compile-only jars, which processors never see).
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, Debug)]
pub struct Ver { pub all: String, pub snap: String, pub classes: String }
#[derive(Default, Serialize, Deserialize)]
struct Saved { version: String, steps: BTreeMap<String, Rec>, outs: BTreeMap<String, Ver>, took: BTreeMap<String, f32> }

/// Keep the saved format unchanged. Even updates that skip compilation can
/// advance lookup evidence, so track mutable access instead of counting steps.
struct Tracked {
    state: Saved,
    dirty: bool,
}
impl std::ops::Deref for Tracked {
    type Target = Saved;
    fn deref(&self) -> &Saved { &self.state }
}
impl std::ops::DerefMut for Tracked {
    fn deref_mut(&mut self) -> &mut Saved {
        self.dirty = true;
        &mut self.state
    }
}

impl Tracked {
    fn save(&mut self, dir: &Path, mark: &mut Option<Stamp>) -> Res {
        use std::io::{BufWriter, Write};
        let file = dir.join("state.json");
        let busy = dir.join(BUSY);
        if !self.dirty && mark.is_some() && stamp_of(&file) == *mark && !busy.exists() {
            return Ok(());
        }
        fs::create_dir_all(dir).map_err(err(dir))?;
        let tmp = dir.join(format!(".{}.new", unique()));
        // Stream large state files into a sibling. Publish only after a successful flush.
        let output = fs::File::create_new(&tmp).map_err(err(&tmp))?;
        let result = (|| -> Res {
            let mut out = BufWriter::with_capacity(64 << 10, output);
            serde_json::to_writer(&mut out, &self.state).map_err(|e| format!("{}: {e}", file.display()))?;
            out.flush().map_err(err(&tmp))?;
            fs::rename(&tmp, &file).map_err(err(&file))
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        *mark = stamp_of(&file);
        remove(&busy)?;
        self.dirty = false;
        Ok(())
    }
}

/// The compiler also names classes whose declarations or members changed.
/// A package-only diff cannot change a member inherited by a graph.
#[derive(Default)]
pub struct NameDiff {
    names: HashSet<u64>,
    pub package_only: bool,
    /// The changed package members by their own names.
    pub members: BTreeSet<String>,
}

impl std::ops::Deref for NameDiff {
    type Target = HashSet<u64>;
    fn deref(&self) -> &Self::Target { &self.names }
}

/// A class as others see it.
#[derive(Clone, PartialEq, Debug)]
pub struct Class { pub shape: String, pub declared: Vec<String>, pub mentioned: Vec<String>, pub supers: Vec<String> }
pub type Classes = BTreeMap<String, Class>;
/// The class jars of a library and its unpacked AAR.
pub type Library = Arc<(Vec<PathBuf>, Option<tandoor_android::aar::Aar>)>;

pub struct Sdk { pub boot: PathBuf, pub lambda: Option<PathBuf>, /// android.jar and the optional libraries beside it.
    pub full: Vec<PathBuf> }

pub struct Engine {
    pub p: Project, pub lock: Lock, pub v: Variant, pub app: String,
    pub notes: Mutex<BTreeSet<String>>, /// `--unsigned`: this one build leaves the signature out and does not look at the key.
    pub leave_unsigned: bool,
    // Only successful isolated package edits, keyed by the provider and
    // exact old/new bytes. Never copied into persisted or portable state.
    pub package_edits: Mutex<BTreeMap<String, (String, String)>>,
    state: Arc<VariantState>,
}

// Device APKs in one output directory have different variant selectors and
// warnings, but one set of outputs, in-memory indexes and state.json.
impl std::ops::Deref for Engine {
    type Target = VariantState;
    fn deref(&self) -> &VariantState { &self.state }
}

// A device batch can include related applications with another variant.
// The heap budget and the PID used for crash recovery belong to the JVM.
#[derive(Default)]
struct Compiler {
    workers: Workers,
    native: crate::native::Program,
    shrink: crate::native::Shrink,
    kotlin: Mutex<KotlinPlan>,
    heap: OnceLock<String>,
    dirs: Mutex<BTreeSet<PathBuf>>,
    training: Mutex<Option<crate::archive::Training>>,
}

pub struct VariantState {
    pub store: Arc<Store>, pub hashes: Hashes, /// `.tandoor/<variant>`.
    pub dir: PathBuf, pub java: PathBuf, pub threads: usize, saved: Mutex<Tracked>, /// `state.json` as this process last read or wrote it.
    mark: Mutex<Option<Stamp>>, version: String, /// Stands for the parts of Tandoor that make what is in the store.
    maker: String, pub actions: crate::cache::Actions, compiler: Arc<Compiler>, aapt: OnceLock<Aapt2>,
    pub kotlin_history: Mutex<crate::kotlin_history::History>,
    shapes: Mutex<ShapeCache>,
    classes: Mutex<HashMap<String, Arc<Classes>>>, names: Mutex<HashMap<String, Arc<Names>>>, pub tables: Mutex<HashMap<String, Arc<Table>>>, diffs: Mutex<HashMap<String, Arc<OnceLock<Res<NameDiff>>>>>,
    pub delegation_index: crate::ksp::DelegationIndex,
    pub fanout: Mutex<BTreeMap<String, serde_json::Value>>,
    pub predictions: Mutex<BTreeMap<String, serde_json::Value>>,
    /// Steps that really ran in this build, with the reason.
    pub skipped: Mutex<BTreeMap<String, String>>,
    pub ran: Mutex<BTreeMap<String, String>>, pub failed: Mutex<Vec<(String, String)>>, sdks: Mutex<HashMap<String, Arc<Sdk>>>, libraries: Mutex<HashMap<String, Library>>, once: Mutex<HashMap<String, Arc<OnceLock<Res<PathBuf>>>>>, /// For these applications or tests all files from outside were here.
    pub complete: Mutex<BTreeSet<String>> }

/// Changes when what a step writes changes without its inputs doing so.
const VERSION: &str = "2";

pub fn hash(parts: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String { let mut h = Hasher::new(); for p in parts { let p = p.as_ref(); h.update(&(p.len() as u64).to_le_bytes()); h.update(p); } h.finalize().to_hex()[..32].to_string() }
pub fn s(p: &Path) -> String { p.to_string_lossy().into_owned() }
pub fn android<T>(r: tandoor_android::Result<T>) -> Res<T> { r.map_err(|e| e.to_string()) }

/// Where a project's builds leave their files.
pub fn out_dir(root: &Path) -> PathBuf { std::env::var_os("TANDOOR_OUT").map_or_else(|| root.join(".tandoor"), PathBuf::from) }
/// The part of it for a variant.
fn folder(out: &Path, v: &Variant) -> PathBuf { out.join(if v.name.is_empty() { "main" } else { &v.name }) }
/// The state another process or an earlier build left. Steps that were at work when a build was killed are not in it: their files may be half new.
fn load(dir: &Path, version: &str) -> Res<Saved> {
    let mut s: Saved = fs::read(dir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if s.version != version { remove(dir)?; return Ok(Saved { version: version.into(), ..Default::default() }); }
    if let Ok(d) = fs::read_to_string(dir.join(BUSY)) {
        // The compilers of a killed Tandoor end by themselves, but not in the same moment.
        for name in ["worker.pid", "program.pid"] {
            if let Some(pid) = fs::read_to_string(dir.join(name)).ok().filter(|p| p.parse::<u32>().is_ok()) { for _ in 0..500 { if !std::process::Command::new("kill").args(["-0", &pid]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) { break; } std::thread::sleep(std::time::Duration::from_millis(10)); } }
        }
        for step in d.lines() { s.steps.remove(step); s.outs.remove(step); if let Some(m) = step.strip_suffix(" resources") { s.outs.remove(&format!("{m} R.jar")); } }
    }
    Ok(s)
}
/// The part of Tandoor that runs in Java, as source, so that Tandoor is a single file.
const SOURCES: &[(&str, &str)] = { macro_rules! java { ($($n:literal)*) => { &[$(($n, include_str!(concat!("../../../worker/src/tandoor/", $n, ".java")))),*] } } java!("Abi" "BundleSign" "AsmChange" "Calls23" "Calls24" "ClassFiles" "ComposeMapping" "DataBinding" "D8Tool" "Dex" "Hierarchy" "Hilt" "HiltVisitor" "Javac" "Kotlin" "Ksp" "KspReads" "Manifest" "Names" "PaparazziVisitor" "PerfVisitor" "Profile" "R8Tool" "Shrink" "Tools" "Transform" "Worker") };
/// Common reporting and the two runners, compiled only against the chosen framework.
pub const JUNIT4: &str = include_str!("../../../worker/src/tandoor/run/JUnit4.java");
pub const PLATFORM: &str = include_str!("../../../worker/src/tandoor/run/Platform.java");
pub const RUNNER: &str = include_str!("../../../worker/src/tandoor/run/Tests.java");
/// Lists the steps whose files were touched since `state.json` was written.
const BUSY: &str = "busy";

impl Engine {
    pub fn open(p: Project, lock: Lock, v: Variant, app: &str, store: Arc<Store>) -> Res<Engine> { let out = out_dir(&p.root); Self::open_in(p, lock, v, app, store, out) }
    /// With another folder for outputs, for whoever only asks questions.
    pub fn open_in(p: Project, lock: Lock, v: Variant, app: &str, store: Arc<Store>, out: PathBuf) -> Res<Engine> {
        Self::open_with(p, lock, v, app, store, Arc::default(), out)
    }

    fn open_with(p: Project, lock: Lock, v: Variant, app: &str, store: Arc<Store>, compiler: Arc<Compiler>, out: PathBuf) -> Res<Engine> {
        let mut version = p.kotlin_version.split('.');
        if let (Some(major), Some(minor)) = (version.next().and_then(|v| v.parse::<u32>().ok()), version.next().and_then(|v| v.parse::<u32>().ok())) {
            if (major, minor) < (2, 3) { return Err(format!("Kotlin {} lacks the Build Tools API used by Tandoor. Use Kotlin 2.3 or newer", p.kotlin_version)); }
        }
        let java = match std::env::var_os("JAVA_HOME") { Some(h) if !h.is_empty() => PathBuf::from(h), _ => { let j = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("java")).find(|f| f.is_file())).ok_or("no Java found: set JAVA_HOME to a JDK")?; fs::canonicalize(&j).map_err(err(&j))?.ancestors().nth(2).unwrap().to_path_buf() } };
        if !java.join("bin/javac").is_file() { return Err(format!("{} is not a JDK (it has no bin/javac): set JAVA_HOME", java.display())); }
        let dir = folder(&out, &v); let hashes = Hashes::new(&p.root, &out);
        // Whoever changes Tandoor changes what its steps write. The program counts for the project's own files, the part in Java also for the store.
        let maker = hash([VERSION.to_string(), env!("CARGO_PKG_VERSION").into()].into_iter().chain(SOURCES.iter().map(|x| x.1.to_string())).chain([RUNNER.into(), JUNIT4.into(), PLATFORM.into()]));
        let exe = std::env::current_exe().map_err(|e| e.to_string())?; let program = hashes.of(&exe)?.to_hex().to_string(); let version = hash([&maker, &program, &s(&java)]); let actions = crate::cache::Actions::new(&store.dir, program); let saved = load(&dir, &version)?; let mark = Mutex::new(stamp_of(&dir.join("state.json")));
        let threads = settings::given_threads().unwrap_or_else(|| settings::Machine::here().threads());
        compiler.dirs.lock().unwrap().insert(dir.clone());
        Ok(Engine { p, lock, v, app: app.into(), notes: Default::default(), leave_unsigned: false, package_edits: Default::default(), state: Arc::new(VariantState { store, hashes, dir, java, threads, saved: Mutex::new(Tracked { state: saved, dirty: true }), mark, version, maker, actions, compiler, aapt: OnceLock::new(), kotlin_history: Default::default(), shapes: Default::default(), classes: Default::default(), names: Default::default(), tables: Default::default(), diffs: Default::default(), delegation_index: Default::default(), fanout: Default::default(), predictions: Default::default(), skipped: Default::default(), ran: Default::default(), failed: Default::default(), sdks: Default::default(), libraries: Default::default(), once: Default::default(), complete: Default::default() }) })
    }
    /// The next build's engine, for another variant of the same project with the same lock. Only the compilers stay, which know
    /// nothing of variants. All else is read from disk again, because two variants can share a name and so a folder.
    pub fn in_variant(self, p: Project, v: Variant, app: &str) -> Res<Engine> {
        let (lock, store, compiler, out) = (self.lock.clone(), self.store.clone(), self.compiler.clone(), out_dir(&p.root));
        drop(self);
        let pid = compiler.workers.pid().map(|p| p.to_string());
        let file = folder(&out, &v).join("worker.pid");
        // This is where opening a folder looks for a killed Tandoor's compilers, to wait for their end. These are ours.
        if pid.is_some() && fs::read_to_string(&file).ok() == pid { remove(&file)?; }
        let e = Self::open_with(p, lock, v, app, store, compiler, out)?;
        if let Some(pid) = pid { write(&file, pid.as_bytes())?; }
        Ok(e)
    }
    /// Views in a locked device batch share the compiler across variants, and
    /// share mutable build state only within the same output directory.
    pub fn device_view(&self, p: Project, lock: Lock, v: Variant, app: &str) -> Res<Engine> {
        if self.lock != lock { return Err("tandoor.lock changed during device-test".into()); }
        if self.v.name == v.name {
            return Ok(Engine { p, lock, v, app: app.into(), notes: Default::default(), leave_unsigned: false, package_edits: Default::default(), state: self.state.clone() });
        }
        let out = out_dir(&p.root); Self::open_with(p, lock, v, app, self.store.clone(), self.compiler.clone(), out)
    }
    /// Android plugin switches in gradle.properties accept true and false regardless of case.
    pub fn property(&self, name: &str, usual: bool) -> Res<bool> {
        use tandoor_xdl::outside::{Source, SourceKind};
        let value = self.p.outside.look_up(&Source { kind: SourceKind::Property, name: name.into(), otherwise: Some(usual.to_string()), at: String::new() })?;
        value.trim().to_ascii_lowercase().parse().map_err(|_| format!("gradle.properties: {name} must be true or false"))
    }
    /// The end of every build, also of one that failed.
    pub fn save(&self) -> Res {
        self.finish_actions();
        let mut mark = self.mark.lock().unwrap();
        self.saved.lock().unwrap().save(&self.dir, &mut mark)
    }
    /// Between two builds of the same process: new files, new project, same compilers.
    pub fn again(&mut self, p: Project, lock: Lock, app: &str) -> Res {
        if lock != self.lock { *self.kotlin_history.lock().unwrap() = Default::default(); self.libraries.lock().unwrap().clear(); self.complete.lock().unwrap().clear(); }
        self.p = p; self.lock = lock; self.app = app.into(); self.leave_unsigned = false; self.hashes.fresh(); self.failed.lock().unwrap().clear(); self.diffs.lock().unwrap().clear(); self.fanout.lock().unwrap().clear(); self.predictions.lock().unwrap().clear(); self.skipped.lock().unwrap().clear(); self.ran.lock().unwrap().clear(); self.notes.lock().unwrap().clear(); self.once.lock().unwrap().clear();
        // Somebody deleted what the steps left, or another process built here: then what this one remembers is not what lies there.
        let now = stamp_of(&self.dir.join("state.json")); let mut mark = self.mark.lock().unwrap();
        if now.is_none() || *mark != now || self.dir.join(BUSY).exists() { **self.saved.lock().unwrap() = load(&self.dir, &self.version)?; *mark = now; *self.shapes.lock().unwrap() = Default::default(); *self.kotlin_history.lock().unwrap() = Default::default(); self.classes.lock().unwrap().clear(); self.names.lock().unwrap().clear(); self.tables.lock().unwrap().clear(); }
        Ok(())
    }

    /// False if the compilers have ended, or if the project now wants others.
    pub fn usable(&self, l: &Lock) -> bool { let same = |t: &str| self.lock.parts(t).map(|n| self.lock.libraries.get(n)).eq(l.parts(t).map(|n| l.libraries.get(n))); same("worker") && same("kapt") && same("d8") && same("aapt2") && self.compiler.workers.usable() }

    pub fn rec(&self, step: &str) -> Option<Rec> { self.saved.lock().unwrap().steps.get(step).cloned() }
    pub fn done(&self, step: &str, r: Rec) { self.saved.lock().unwrap().steps.insert(step.into(), r); }
    /// The step will now change its files. On disk first: if this process dies, the next one must know.
    pub fn begin(&self, step: &str) -> Res {
        use std::io::Write; let f = self.dir.join(BUSY); fs::create_dir_all(&self.dir).map_err(err(&self.dir))?; fs::OpenOptions::new().create(true).append(true).open(&f).and_then(|mut o| o.write_all(format!("{step}\n").as_bytes())).map_err(err(&f))
    }
    pub fn forget(&self, step: &str) -> Res { self.begin(step)?; self.saved.lock().unwrap().steps.remove(step); Ok(()) }
    /// Files of the project that changed while the build was at work: what the steps made from them is not kept as known. Gives their names.
    pub fn drop_moved(&self) -> Vec<String> {
        let moved: Vec<String> = self.hashes.moved().iter().map(|p| s(p)).collect(); if moved.is_empty() { return moved; } *self.kotlin_history.lock().unwrap() = Default::default(); let ran = self.ran.lock().unwrap(); let mut g = self.saved.lock().unwrap();
        // Steps without a list of files read few and are quick, so all of those that ran go.
        g.steps.retain(|n, r| !ran.contains_key(n) || !(r.files.is_empty() || moved.iter().any(|m| r.files.contains_key(m)))); let root = s(&self.p.root); moved.iter().map(|m| m.strip_prefix(&root).unwrap_or(m).trim_start_matches('/').to_string()).collect()
    }
    pub fn ver(&self, out: &str) -> Option<Ver> { self.saved.lock().unwrap().outs.get(out).cloned() }
    pub fn invalidate_output(&self, out: &str) { self.saved.lock().unwrap().outs.remove(out); }
    pub fn took(&self, step: &str) -> Option<f32> { self.saved.lock().unwrap().took.get(step).copied() }
    /// Notes that a step really worked, for how long, and why.
    pub fn worked(&self, step: &str, since: Instant, why: impl Into<String>) { self.saved.lock().unwrap().took.insert(step.into(), since.elapsed().as_secs_f32()); self.ran.lock().unwrap().insert(step.into(), why.into()); }

    /// The folder for a module's files.
    pub fn at(&self, module: &str) -> PathBuf {
        let rel = module.trim_start_matches(':').replace(':', "/");
        if rel.is_empty() { self.dir.join("@root") } else { self.dir.join(rel) }
    }
    /// The compiler, packaging and test classpath may request this in parallel.
    pub fn compose_resources(&self, m: &tandoor_xdl::project::Module) -> Res<Option<PathBuf>> {
        if m.features.compose_resources.is_none() { return Ok(None); }
        let cell = self.once.lock().unwrap().entry(format!("compose/{}", m.path)).or_default().clone();
        cell.get_or_init(|| {
            let at = self.at(&m.path);
            let start = Instant::now();
            if crate::compose::prepare(&self.p.root, m, &at, &self.hashes)? {
                self.worked(&format!("{} composeResources", m.path), start, "Compose resources or outputs changed");
            }
            Ok(at.join("compose-generated/resources"))
        }).clone().map(Some)
    }
    /// Runs a step only if its key changed or `outs` are gone. True if it ran.
    pub fn keyed(&self, step: &str, key: String, outs: &[&Path], run: impl FnOnce() -> Res<Vec<String>>) -> Res<bool> {
        self.keyed_or_restored(step, key, outs, || run().map(|gives| (gives, false)))
    }
    /// The same for a step whose `run` may find its files in the action cache, which it then says.
    pub fn keyed_or_restored(&self, step: &str, key: String, outs: &[&Path], run: impl FnOnce() -> Res<(Vec<String>, bool)>) -> Res<bool> {
        if self.rec(step).is_some_and(|r| r.key == key) && outs.iter().all(|o| o.exists()) { return Ok(false); }
        let why = if self.rec(step).is_some() { "something it reads changed" } else { "first time" }; self.forget(step)?; let t = Instant::now(); let (gives, restored) = run()?; self.done(step, Rec { key, gives, ..Default::default() }); self.worked(step, t, if restored { crate::cache::RESTORED } else { why }); Ok(true)
    }
    /// Include hits as well as misses, once per content key. The per-build memo
    /// is cleared on reload, even when a server handles consecutive builds.
    pub fn library_dex_keys(&self) -> BTreeSet<String> {
        self.once.lock().unwrap().iter().filter_map(|(key, cell)| {
            if !key.starts_with("dex/") { return None; }
            let path = cell.get()?.as_ref().ok()?;
            Some(path.file_name()?.to_str()?.to_owned())
        }).collect()
    }

    /// A scheduled step that fills the shared store. A slow cache lookup is still a hit.
    pub fn shared_step(&self, step: &str, kind: &str, key: &str, make: impl FnOnce(&Path) -> Res) -> Res<PathBuf> {
        self.shared(kind, key, |d| {
            let t = Instant::now();
            make(d)?;
            self.worked(step, t, "not yet on this machine");
            Ok(())
        })
    }
    /// A shared compiler result includes its diagnostics, even when there were none.
    /// Keep them beside the output directory so they travel with both kinds of cache
    /// but can never reach the dex merger or the APK.
    pub fn shared_action(&self, step: &str, kind: &str, key: &str, action: impl FnOnce() -> Option<crate::cache::Action>, inputs: &[PathBuf], make: impl FnOnce(&Path) -> Res<Answer>) -> Res<PathBuf> {
        // Older store entries have no record of whether D8 reported warnings.
        let key = hash(["shared with diagnostics", key]);
        let replay = |d: &Path| {
            if !d.join("files").is_dir() { return false; }
            let Ok(bytes) = fs::read(d.join("warnings.json")) else { return false };
            let Ok(notes) = serde_json::from_slice::<Vec<(Option<usize>, String)>>(&bytes) else { return false };
            if notes.is_empty() { return true; }
            let mut messages = Vec::with_capacity(notes.len());
            for (origin, text) in notes {
                let mut message = self.local(text);
                if let Some(i) = origin {
                    let Some(jar) = inputs.get(i) else { return false };
                    message.insert_str(0, &s(jar));
                }
                messages.push(message);
            }
            self.notes.lock().unwrap().extend(messages);
            true
        };
        self.shared_checked(kind, &key, replay, |d| {
            let t = Instant::now(); let action = action();
            let outs = ["files", "warnings.json"];
            if self.recall(step, action.as_ref(), d, &outs)?.is_some() {
                if replay(d) {
                    self.worked(step, t, crate::cache::RESTORED);
                    return Ok(());
                }
                for o in outs { remove(&d.join(o))?; }
            }
            let files = d.join("files");
            fs::create_dir(&files).map_err(err(&files))?;
            // call() already published this request's warnings. Other requests
            // may have published theirs concurrently, so use only this answer.
            let answer = make(&files)?;
            let notes: BTreeSet<_> = answer.notes.into_iter().filter(|n| !n.error).map(|n| {
                // D8 prefixes class diagnostics with the input jar. The same bytes
                // can come from Gradle's cache or our own on a different machine.
                for (i, jar) in inputs.iter().enumerate() {
                    if let Some(rest) = n.text.strip_prefix(&s(jar)).filter(|r| r.starts_with([':', ' '])) {
                        return (Some(i), self.anywhere(rest));
                    }
                }
                (None, self.anywhere(&n.text))
            }).collect();
            write(&d.join("warnings.json"), &serde_json::to_vec(&notes).map_err(|e| e.to_string())?)?;
            self.keep(step, action.as_ref(), d, &outs, None, inputs.iter().map(PathBuf::as_path), []);
            self.worked(step, t, "not yet on this machine");
            Ok(())
        }).map(|d| d.join("files"))
    }
    pub(crate) fn shared_path(&self, kind: &str, key: &str) -> PathBuf {
        self.store.dir.join(kind).join(hash([&self.maker, key]))
    }
    /// Something that is the same for everyone with the same key; made once per machine. `make` gets a new folder to fill.
    pub fn shared(&self, kind: &str, key: &str, make: impl FnOnce(&Path) -> Res) -> Res<PathBuf> {
        self.shared_checked(kind, key, |_| true, make)
    }
    fn shared_checked(&self, kind: &str, key: &str, reuse: impl FnOnce(&Path) -> bool, make: impl FnOnce(&Path) -> Res) -> Res<PathBuf> {
        let to = self.shared_path(kind, key); let cell = self.once.lock().unwrap().entry(format!("{kind}/{key}")).or_default().clone();
        cell.get_or_init(|| {
            if to.is_dir() {
                if reuse(&to) { return Ok(to.clone()); }
                remove(&to)?;
            }
            let new = self.store.dir.join("new"); let tmp = new.join(unique()); fs::create_dir_all(&new).map_err(err(&new))?; fs::create_dir(&tmp).map_err(err(&tmp))?; fs::create_dir_all(to.parent().unwrap()).map_err(err(&to))?;
            if let Err(e) = make(&tmp) { let _ = remove(&tmp); return Err(e); }
            // Another process may have been faster; its result is as good.
            if let Err(e) = fs::rename(&tmp, &to) { let _ = remove(&tmp); if !to.is_dir() { return Err(err(&to)(e)); } }
            Ok(to.clone())
        }).clone()
    }
    /// The checksum that stands for a file from outside. Those in the store and in Gradle's cache were checked when they were found.
    pub fn sum(&self, library: &str) -> String { if let Some(f) = library.strip_prefix("./") { return self.hashes.of(&self.p.root.join(f)).map_or(String::new(), |h| h.to_hex().to_string()); } hash(self.lock.libraries.get(library).into_iter().flatten().map(|f| f.sum.as_str())) }
    pub fn tool(&self, name: &str) -> Res<Vec<PathBuf>> { let t = self.lock.tool(name, &self.store)?; if t.is_empty() { return Err(format!("{} does not list the tool `{name}`: run `tandoor lock`", crate::lock::FILE)); } Ok(t) }
    pub fn tool_sum(&self, name: &str) -> String { hash(self.lock.parts(name).map(|n| self.sum(n))) }
    /// The files of a library, with its AAR unpacked: (class jars, unpacked AAR).
    pub fn library(&self, name: &str) -> Res<Library> {
        // A file of the project may change at any time, so it is not remembered.
        let own = name.strip_prefix("./").map(|f| self.p.root.join(f)); if own.is_none() { if let Some(l) = self.libraries.lock().unwrap().get(name) { return Ok(l.clone()); } }
        let mut jars = vec![]; let mut aar = None; let files = match &own { Some(f) => { self.hashes.of(f)?; vec![f.clone()] } None => self.lock.files(name, &self.store).inspect_err(|_| self.complete.lock().unwrap().clear())? };
        for f in files {
            match f.extension().and_then(|e| e.to_str()) {
                Some("jar") => jars.push(f), Some("aar") => { let a = android(tandoor_android::aar::unpack(&f, &self.store.dir.join("aar").join(self.sum(name))))?; jars.extend(a.jars.iter().cloned()); if aar.replace(a).is_some() { return Err(format!("{name} has more than one AAR")); } }
                _ => {} // for example the .pom of a platform
            }
        }
        let l = Arc::new((jars, aar)); if own.is_some() { return Ok(l); } self.libraries.lock().unwrap().insert(name.into(), l.clone()); Ok(l)
    }
    /// Where the Android SDK is, once all its packages are there.
    pub fn sdk_root(&self) -> Res<PathBuf> { crate::arriving::wait(|_| true)?; self.sdk_place() }
    /// The same for a step that reads nothing of the NDK, by far the largest package. Compilers can start before it is there.
    pub fn sdk_root_without_ndk(&self) -> Res<PathBuf> { crate::arriving::wait(|n| !n.starts_with("ndk;"))?; self.sdk_place() }
    fn sdk_place(&self) -> Res<PathBuf> {
        Ok(tandoor_xdl::outside::Outside::read(&self.p.root, &[]).ok().and_then(|o| o.look_up(&tandoor_xdl::outside::Source { kind: tandoor_xdl::outside::SourceKind::LocalProperty, name: "sdk.dir".into(), otherwise: None, at: String::new() }).ok()).map(PathBuf::from)
            .or_else(|| ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().find_map(std::env::var_os).map(PathBuf::from)).ok_or("where is the Android SDK? Set ANDROID_HOME, or sdk.dir in local.properties")?)
    }
    pub fn sdk(&self, android: &tandoor_xdl::project::Android) -> Res<Arc<Sdk>> {
        let api = android.platform();
        if let Some(s) = self.sdks.lock().unwrap().get(&api) { return Ok(s.clone()); } let root = self.sdk_root_without_ndk()?;
        let candidates = std::iter::once(format!("android-{api}")).chain(android.compile_sdk_minor.is_none().then(|| format!("android-{api}.0")));
        let d = candidates.map(|n| root.join("platforms").join(n)).find(|d| d.join("android.jar").is_file()).ok_or_else(|| format!("the Android SDK at {} has no platform {api}", root.display()))?;
        let boot = d.join("android.jar"); let mut full = vec![boot.clone()]; full.extend(Some(d.join("uiautomator.jar")).filter(|f| f.is_file())); full.extend(crate::files::list(&d.join("optional"), &|n| n.ends_with(".jar")));
        let lambda = self.p.android_build_tools.as_ref().map(|v| root.join("build-tools").join(v).join("core-lambda-stubs.jar")).filter(|f| f.is_file());
        let s = Arc::new(Sdk { boot, lambda, full }); self.sdks.lock().unwrap().insert(api, s.clone()); Ok(s)
    }

    pub fn aapt_file(&self) -> Res<PathBuf> { let j = self.tool("aapt2")?; android(tandoor_android::aapt2::unpack(&j[0], &self.store.dir.join("aapt2").join(self.tool_sum("aapt2")))) }
    pub fn aapt(&self) -> Res<&Aapt2> {
        if self.aapt.get().is_none() { let exe = self.aapt_file()?; let _ = self.aapt.set(Aapt2::new(&exe, self.threads)); }
        Ok(self.aapt.get().unwrap())
    }
    pub fn worker(&self) -> Res<crate::worker::Compiler<'_>> {
        self.compiler.workers.compiler(|| self.start_worker(crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed), &[]))
    }

    /// Compiles the part of Tandoor that runs in Java, once per machine and set of tools: against the very versions it will call.
    pub(crate) fn java_part(&self) -> Res<PathBuf> {
        let tools: Vec<&str> = self.lock.lists.keys().filter_map(|k| k.strip_prefix("tool ")).filter(|t| !crate::lock::for_sources(t) && !t.starts_with(crate::lock::COMPILER_PLUGIN)).collect(); let has = |g: &str| tools.iter().any(|t| self.lock.parts(t).any(|n| n.starts_with(g)));
        let key = hash(tools.iter().map(|t| self.tool_sum(t)).chain([s(&self.java)]));
        self.shared("worker", &key, |d| {
            let from = d.join("source"); let mut files = vec![]; fs::create_dir_all(&from).map_err(err(&from))?;
            // Kotlin 2.4 has builders where there were operations to change.
            let mut builders = false; for f in self.tool("kotlin")? { builders |= android(tandoor_android::zip::Archive::open(&f))?.find("org/jetbrains/kotlin/buildtools/api/jvm/operations/JvmCompilationOperation$Builder.class").is_some(); }
            for (n, text) in SOURCES { if match *n { "Calls23" => !builders, "Calls24" => builders, "Ksp" | "KspReads" => has("com.google.devtools.ksp:"), "Hilt" | "HiltVisitor" => has("com.google.dagger:"), "PerfVisitor" => has("com.google.firebase:"), "PaparazziVisitor" => has("app.cash.paparazzi:paparazzi-gradle-plugin:"), "AsmChange" | "Hierarchy" => has("com.android.tools.build:gradle-api:"), "ComposeMapping" => has("org.jetbrains.kotlin:compose-group-mapping:"), "Profile" => has("com.android.tools.build:gradle:"), "D8Tool" | "R8Tool" => has("com.android.tools.build:builder:"), "Manifest" => has("com.android.tools.build:manifest-merger:"), "DataBinding" => has("androidx.databinding:databinding-compiler-common:"), _ => true } { let f = from.join(format!("{n}.java")); fs::write(&f, text).map_err(err(&f))?; files.push(f); } }
            let mut cp = vec![]; for t in &tools { cp.extend(self.tool(t)?.iter().map(|p| s(p))); }
            let o = std::process::Command::new(self.java.join("bin/javac")).args(["--release", "17", "-nowarn", "-proc:none", "-J-XX:TieredStopAtLevel=1", "-J-XX:+UseSerialGC", "-d"]).arg(d).args(["-cp", &cp.join(":")]).args(&files).output().map_err(|e| format!("cannot run javac: {e}"))?;
            if !o.status.success() { return Err(format!("the part of Tandoor that runs in Java does not fit this project's versions of Kotlin, KSP or Hilt:\n{}", String::from_utf8_lossy(&o.stderr).trim())); }
            // Java can save loaded classes only if they came from a jar.
            let entries = crate::files::list(d, &|n| n.ends_with(".class")).into_iter().map(|f| Ok((crate::files::below(&f, d), fs::read(&f).map_err(err(&f))?))).collect::<Res<Vec<_>>>()?;
            write(&d.join("worker.jar"), &android(tandoor_android::zip::stored(&entries))?)?;
            remove(&from)?; remove(&d.join("tandoor"))
        }).map(|d| d.join("worker.jar"))
    }
    pub(crate) fn training(&self) -> &Mutex<Option<crate::archive::Training>> { &self.compiler.training }
    pub fn heap(&self) -> &str {
        self.compiler.heap.get_or_init(|| settings::given_heap().unwrap_or_else(|| settings::Machine::here().heap(self.p.modules.iter().filter(|m| !m.is_synthetic()).count())))
    }
    /// Megabytes that the steps of a build may need together. Most of them work in the one JVM, so a larger heap has room for more of them.
    pub fn step_memory(&self) -> u32 { step_memory(self.heap(), &std::env::var("TANDOOR_JAVA_OPTIONS").unwrap_or_default()) }
    /// The measured win requires both kinds of Kotlin modules. Do not opt
    /// unrelated builds into a different JIT just because they are large.
    pub fn plan_compiler(&self, plan: &crate::build::Plan<'_>) {
        use std::sync::atomic::Ordering::Relaxed;
        if crate::server::STAYS.load(Relaxed) || self.threads < 4 || self.step_memory() < 5200
            || self.p.kotlin_version != "2.5.0" || self.lock.parts("metro").next().is_none()
            || self.saved.lock().unwrap().steps.keys().any(|s| s.ends_with(" kotlin"))
            || settings::Machine::here().threads() < 4 { return; }
        let modules = plan.steps.iter().filter_map(|s| s.name.strip_suffix(" kotlin"))
            .filter_map(|id| self.p.module(id)).filter(|m| !self.kotlin_preload(m, "kotlin").is_empty());
        let sources = modules.flat_map(|m| {
            self.written(m).into_iter().filter(|f| f.extension().is_some_and(|x| x == "kt"))
                .filter_map(move |file| Some((m.features.metro.is_some(), fs::metadata(file).ok()?.len())))
        });
        if large_metro_build(sources) {
            *self.compiler.kotlin.lock().unwrap() = KotlinPlan::Long;
        }
    }

    /// Keep the existing large-build policy for minified builds. Smaller
    /// clean builds can share the compiler without changing either JVM's JIT.
    pub fn plan_shared_compiler(&self, plan: &crate::build::Plan<'_>, shrink: bool) {
        if self.kotlin_plan() == KotlinPlan::Long { return; }
        if crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed)
            || self.threads < 4 || self.lock.parts("metro").next().is_none()
            || self.saved.lock().unwrap().steps.keys().any(|s| s.ends_with(" kotlin"))
            || !shared_capacity(settings::Machine::here(), self.step_memory()) { return; }
        let mut mixed = [false; 2];
        let mut modules = vec![];
        for id in plan.steps.iter().filter_map(|s| s.name.strip_suffix(" kotlin")) {
            let Some(m) = self.p.module(id) else { return };
            // A second copy of the compiler also pays for its own JIT.
            if !self.can_share_compiler(m) { return; }
            mixed[m.features.metro.is_some() as usize] = true;
            modules.push(m);
        }
        if mixed != [true, true] { return; }
        let sizes = modules.into_iter().flat_map(|m| self.written(m))
            .filter(|f| f.extension().is_some_and(|x| x == "kt"))
            .filter_map(|file| fs::metadata(file).ok().map(|f| f.len()));
        *self.compiler.kotlin.lock().unwrap() = shared_plan(sizes, shrink);
    }

    pub fn finish_compiler_plan(&self) {
        *self.compiler.kotlin.lock().unwrap() = KotlinPlan::Default;
    }

    pub fn kotlin_plan(&self) -> KotlinPlan {
        *self.compiler.kotlin.lock().unwrap()
    }

    fn start_worker(&self, shrink: bool, r8: &[&str]) -> Res<Worker> {
        let mut cp = vec![s(&self.java_part()?)]; cp.extend(self.tool("worker")?.iter().map(|p| s(p))); let log = self.dir.join("worker.log"); fs::create_dir_all(&self.dir).map_err(err(&self.dir))?;
        let heap = self.heap(); let mut o: Vec<String> = ["-XX:+UseParallelGC", "-XX:ReservedCodeCacheSize=512m", "-Xss8m", "-XX:+ExitOnOutOfMemoryError", "-Djava.awt.headless=true", "--add-opens=java.base/java.lang=ALL-UNNAMED", "--enable-native-access=ALL-UNNAMED"].iter().map(|x| x.to_string()).collect();
        o.extend(["api", "util", "file", "tree", "code"].iter().map(|x| format!("--add-exports=jdk.compiler/com.sun.tools.javac.{x}=ALL-UNNAMED")));
        if !self.lock.list("tool kapt").is_empty() {
            for part in ["api", "code", "comp", "file", "jvm", "main", "model", "parser", "processing", "tree", "util"] {
                o.push(format!("--add-opens=jdk.compiler/com.sun.tools.javac.{part}=ALL-UNNAMED"));
            }
        }
        // Measured: R8 needs 8 % less time, and no more memory.
        if cfg!(target_os = "linux") { o.push("-XX:+UseTransparentHugePages".into()); }
        let stays = crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed);
        let given = std::env::var("TANDOOR_JAVA_OPTIONS").unwrap_or_default();
        // R8 has a process of its own, without the compilers.
        let (archive, training) = if shrink && !stays { Default::default() } else { crate::archive::options(&self.store.dir, &self.java, &o, heap, &cp.join(":"), &given) };
        *self.compiler.training.lock().unwrap() = training;
        // Archived classes start none of the collections that class data used to. Without those the young generation grew from 250 to
        // 700 MB in a session of small edits, each in memory that it had not touched before, and took up to a tenth longer on macOS.
        if stays && archive.iter().any(|x| x.starts_with("-XX:SharedArchiveFile=")) { o.extend(["-XX:GCTimeRatio=19", "-XX:NewSize=256m"].map(String::from)); }
        o.extend(archive); o.extend([format!("-Xmx{heap}"), format!("-Didea.home.path={}", self.dir.display())]);
        if shrink { self.finish_compiler_plan(); }
        o.extend(worker_jit(stays, shrink, self.kotlin_plan()).iter().copied().map(String::from));
        o.extend(r8.iter().copied().map(String::from));
        o.extend(given.split_whitespace().map(String::from));
        let w = Worker::start(&self.java.join("bin/java"), &o, &cp.join(":"), &log).map_err(|e| format!("cannot start Java: {e}"))?;
        for dir in self.compiler.dirs.lock().unwrap().iter() {
            write(&dir.join("worker.pid"), w.pid().to_string().as_bytes())?;
        }
        Ok(w)
    }
    pub fn native_r8(&self) -> &crate::native::Shrink { &self.compiler.shrink }
    pub fn native_d8(&self) -> &crate::native::Program { &self.compiler.native }
    pub(crate) fn publish_warnings(&self, a: &Answer) {
        self.notes.lock().unwrap().extend(a.notes.iter().filter(|n| !n.error).map(|n| n.text.clone()));
    }
    pub fn call(&self, m: Msg) -> Res<Answer> {
        let a = self.call_unpublished(m)?;
        self.publish_warnings(&a);
        Ok(a)
    }
    pub(crate) fn call_unpublished(&self, m: Msg) -> Res<Answer> {
        let stays = crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed);
        if !stays {
            if m.get("step") == Some("shrink") {
                if let Some(a) = self.native_r8().call(self, &m, &self.compiler.workers, &self.compiler.dirs)? {
                    return Ok(a);
                }
            } else if let Some(a) = self.native_d8().call(self, &m, &self.compiler.dirs)? {
                // A warning always forced a JVM retry. Only clean answers reach here.
                debug_assert!(a.notes.is_empty());
                return Ok(a);
            }
        }
        let r8 = if !stays && m.get("step") == Some("shrink") {
            r8_jit(settings::Machine::here(), self.threads, self.step_memory(), &m)
        } else { &[] };
        let compile = (stays && m.get("step") == Some("kotlin")).then(|| m.clone());
        match self.compiler.workers.request(m, stays, |c2| self.start_worker(c2, r8))? {
            Ok(a) => { if let Some(q) = compile { self.remember_compile(&q); } Ok(a) }
            Err(Failed(n)) => { let e: Vec<&str> = n.iter().filter(|n| n.error).map(|n| n.text.as_str()).collect(); Err(if e.is_empty() { n.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join("\n") } else { e.join("\n") }) }
        }
    }

    /// After a step failed: forgets it unless its class folder is still what it last wrote. Kotlin does not always put the
    /// old classes back after an error in the sources, and with the old record the same sources as before would run nothing.
    pub fn forget_lost(&self, step: &str, path: &Path) -> Res {
        let Some(v) = self.ver(step).filter(|_| self.rec(step).is_some()) else { return Ok(()) };
        let mut now = vec![];
        for file in crate::files::list(path, &|_| true) { now.push((crate::files::below(&file, path), self.hashes.of(&file)?)); }
        if hash(now.iter().flat_map(|(n, h)| [n.as_bytes(), h.as_bytes().as_slice()])) == v.all { return Ok(()); }
        self.forget(step)
    }
    /// Looks at a class folder or jar after a step wrote it, and remembers its version. `None` if it is not there.
    pub fn look(&self, out: &str, path: &Path, kotlin: &Msg) -> Res<Option<Ver>> {
        self.index(out, path, kotlin, None, None)
    }

    pub fn describe_jar_classes(&self, path: &Path) -> Res<String> {
        let mut text = String::new();
        let a = android(Archive::open(path))?;
        for e in a.entries.iter().filter(|e| e.name.ends_with(".class")) {
            text.push_str(&describe_class(&android(a.read(e))?)?);
        }
        Ok(text)
    }

    /// One-shot builds without the action cache on Kotlin 2.5+ do not run JVM
    /// incremental compilation or serve later edits, so classpath snapshots
    /// and class shape indexes have no consumer.
    pub(crate) fn skip_incremental_index(&self) -> bool {
        !crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed)
            && !self.cache_enabled()
            && crate::compile::kotlin_at_least(&self.p.kotlin_version, 2, 5)
    }

    pub fn index(&self, out: &str, path: &Path, kotlin: &Msg, snapshot: Option<String>, restored: Option<(String, String)>) -> Res<Option<Ver>> {
        if !path.exists() { self.saved.lock().unwrap().outs.remove(out); return Ok(None); }
        let skip = self.skip_incremental_index();
        if !skip {
            if let (Some(snap), Some((all, id))) = (snapshot.as_ref(), restored) {
                if Path::new(snap).is_file() && !id.is_empty() && self.dir.join("classes").join(&id).is_file() {
                    let v = Ver { all, snap: snap.clone(), classes: id };
                    self.saved.lock().unwrap().outs.insert(out.into(), v.clone());
                    return Ok(Some(v));
                }
            }
        }
        let mut tree = vec![];
        let all = if path.is_dir() {
            for file in crate::files::list(path, &|_| true) {
                tree.push((crate::files::below(&file, path), self.hashes.of(&file)?, file));
            }
            hash(tree.iter().flat_map(|(n, h, _)| [n.as_bytes(), h.as_bytes().as_slice()]))
        } else { self.hashes.of(path)?.to_hex()[..32].to_string() };
        if skip {
            let v = Ver { all, snap: String::new(), classes: String::new() };
            self.saved.lock().unwrap().outs.insert(out.into(), v.clone());
            return Ok(Some(v));
        }
        if let Some(v) = self.ver(out).filter(|v| v.all == all && Path::new(&v.snap).is_file() && !v.classes.is_empty() && self.dir.join("classes").join(&v.classes).is_file()) { return Ok(Some(v)); }
        let mut text = String::new();
        if path.is_dir() {
            // All shared targets compete for one slot. The full digest, not the
            // module or path, decides whether a description can be reused.
            let slot = out.strip_suffix(" kotlin").and_then(|module| {
                if !crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed) { return None; }
                if module == self.app { return Some(ShapeSlot::App); }
                self.p.module(module).filter(|m| !m.is_synthetic() && m.kotlin.kmp.is_some()).map(|_| ShapeSlot::Kmp)
            });
            let mut old = slot.map(|slot| self.shapes.lock().unwrap().take(slot)).unwrap_or_default();
            let mut next = Descriptions::default();
            for (name, digest, file) in tree {
                if !name.ends_with(".class") { continue; }
                let line = if let Some(line) = old.lines.remove(&digest) { line.into_string() } else {
                    let bytes = fs::read(&file).map_err(err(&file))?;
                    if slot.is_some() && blake3::hash(&bytes) != digest { return Err(format!("{} changed while reading classes", file.display())); }
                    describe_class(&bytes)?
                };
                text.push_str(&line);
                if let Some(slot) = slot { next.insert(slot, digest, line); }
            }
            if let Some(slot) = slot { self.shapes.lock().unwrap().publish(slot, next); }
        } else {
            let a = android(Archive::open(path))?;
            for e in a.entries.iter().filter(|e| e.name.ends_with(".class")) {
                text.push_str(&describe_class(&android(a.read(e))?)?);
            }
        }
        let id = hash([&text]); let f = self.dir.join("classes").join(&id); if !f.is_file() { write(&f, text.as_bytes())?; }
        let snap = match snapshot { Some(s) => s, None => self.snapshot(path, kotlin)? };
        let v = Ver { all, snap, classes: id };
        self.saved.lock().unwrap().outs.insert(out.into(), v.clone());
        Ok(Some(v))
    }

    /// Take Kotlin's authoritative snapshot once, on the original bytecode.
    /// Stubbing never changes the lookup evidence for full-class consumers.
    /// Only Kotlin sees this version, so the processor index can run later.
    pub fn look_abi(&self, out: &str, jar: &Path, classes: &Path, kotlin: &Msg, snapshot: Option<String>) -> Res {
        let all = self.hashes.of(jar)?.to_hex()[..32].to_string();
        let snap = match snapshot {
            Some(s) => s,
            None if self.skip_incremental_index() => String::new(),
            None => self.snapshot(classes, kotlin)?,
        };
        self.saved.lock().unwrap().outs.insert(out.into(), Ver { all, snap, classes: String::new() });
        Ok(())
    }

    pub(crate) fn snapshot(&self, path: &Path, kotlin: &Msg) -> Res<String> {
        let mut m = Msg::step("snapshot");
        m.0.extend(kotlin.0.iter().cloned());
        let a = self.call(m.with("entry", s(path)).with("to", s(&self.dir.join("snapshots"))).with("members", "true"))?;
        Ok(a.msg.get("file").ok_or("the snapshot step gave no file")?.into())
    }
    pub fn classes(&self, v: &Ver) -> Res<Arc<Classes>> {
        if v.classes.is_empty() { return Err("class index unavailable".into()); }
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
            let (p, q) = (x.get(k), y.get(k));
            if p == q || (p.is_some_and(|v| !v.classes.is_empty()) && p.map(|v| &v.classes) == q.map(|v| &v.classes)) { continue; }
            let (p, q) = (p.map_or(Ok(none.clone()), |v| self.classes(v))?, q.map_or(Ok(none.clone()), |v| self.classes(v))?);
            out.extend(p.keys().chain(q.keys()).filter(|c| p.get(*c).map(|c| &c.shape) != q.get(*c).map(|c| &c.shape)).cloned());
        }
        Ok(out)
    }
    /// The names that differ between two states of a class path, as Kotlin compares them: members of subclasses included.
    pub fn changed_names(&self, a: &[(String, Ver)], b: &[(String, Ver)], kotlin: &Msg) -> Res<Arc<OnceLock<Res<NameDiff>>>> {
        if a != b && a.iter().chain(b).any(|(_, v)| v.snap.is_empty()) {
            return Err("classpath snapshot unavailable".into());
        }
        let list = |l: &[(String, Ver)]| l.iter().map(|e| e.1.snap.clone()).collect::<Vec<_>>(); let (x, y) = (list(a), list(b)); let k = hash(x.iter().map(String::as_str).chain(["->"]).chain(y.iter().map(String::as_str)));
        let cell = self.diffs.lock().unwrap().entry(k).or_default().clone();
        cell.get_or_init(|| {
            if x == y { return Ok(NameDiff::default()); }
            let mut m = Msg::step("changes"); m.0.extend(kotlin.0.iter().cloned()); let r = self.call(m.all("before", x.iter().map(String::as_str)).all("after", y.iter().map(String::as_str)))?;
            let names = r.msg.list("name").map(|n| u64::from_str_radix(n, 16)
                .map_err(|e| format!("the comparison gave the odd name {n}: {e}"))).collect::<Res<_>>()?;
            let members = r.msg.list("member").map(String::from).collect();
            Ok(NameDiff { names, package_only: r.msg.get("class").is_none(), members })
        });
        Ok(cell)
    }
    pub fn names(&self, module: &str) -> Arc<Names> {
        self.names.lock().unwrap().entry(module.into()).or_insert_with(|| {
            let Ok(bytes) = fs::read(self.at(module).join("names")) else { return Arc::new(Names::unknown()); };
            let mut names = Names::read(&bytes).unwrap_or_else(|_| Names::unknown());
            // Share the index's lifetime with the exact lookup history it describes.
            if crate::lookups::enabled() {
                names.index = crate::lookups::rows(&bytes, &out_dir(&self.p.root)).ok()
                    .map(|rows| crate::lookups::Index::new(rows, &self.p.root));
            }
            Arc::new(names)
        }).clone()
    }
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

const SHAPE_BUDGET: usize = 16 << 20;
const KMP_SHAPE_BUDGET: usize = 2 << 20;

#[derive(Clone, Copy)]
enum ShapeSlot { App, Kmp }

#[derive(Default)]
struct Descriptions {
    bytes: usize,
    lines: HashMap<blake3::Hash, Box<str>>,
}

impl Descriptions {
    fn insert(&mut self, slot: ShapeSlot, digest: blake3::Hash, line: String) {
        let limit = match slot { ShapeSlot::App => SHAPE_BUDGET, ShapeSlot::Kmp => KMP_SHAPE_BUDGET };
        // Include room for the digest, string and spare hash table capacity.
        if self.bytes + line.len() + 128 > limit { return; }
        self.bytes += line.len() + 128;
        self.lines.insert(digest, line.into_boxed_str());
    }
}

#[derive(Default)]
struct ShapeCache { app: Descriptions, kmp: Descriptions }

impl ShapeCache {
    fn take(&mut self, slot: ShapeSlot) -> Descriptions {
        std::mem::take(match slot { ShapeSlot::App => &mut self.app, ShapeSlot::Kmp => &mut self.kmp })
    }

    fn publish(&mut self, slot: ShapeSlot, next: Descriptions) {
        match slot { ShapeSlot::App => self.app = next, ShapeSlot::Kmp => self.kmp = next }
        // Concurrent indexes may finish in either order. Give the app priority
        // and enforce the original budget when publishing under the lock.
        if self.app.bytes + self.kmp.bytes > SHAPE_BUDGET { self.kmp = Descriptions::default(); }
    }
}

fn describe_class(bytes: &[u8]) -> Res<String> {
    let r = shape::refs(bytes)?;
    let shape = shape::class(bytes)?.map_or("-".into(), |h| h.to_hex()[..16].to_string());
    Ok(format!("{}\t{}\t{}\t{}\t{}\n", r.name, shape, r.declared.join(","), r.mentioned.join(","), r.supers.join(",")))
}

/// MiB available to this process, including inherited container limits.
pub fn machine_memory() -> u32 {
    let n = |t: &str| t.split_whitespace().find_map(|x| x.parse::<u64>().ok());
    if let Ok(info) = fs::read_to_string("/proc/meminfo") {
        let mb = info.lines().find_map(|line| n(line.strip_prefix("MemTotal:")?)).map_or(8192, |kb| kb >> 10);
        let groups = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        return cgroup_memory(mb, &groups, &mounts, |p| fs::read_to_string(p).ok());
    }
    std::process::Command::new("sysctl").args(["-n", "hw.memsize"]).output().ok().and_then(|o| n(&String::from_utf8_lossy(&o.stdout))).map_or(8192, |b| (b >> 20) as u32)
}

/// A systemd scope or nested CI job can have a much smaller budget than the
/// host. The leaf may say "max" while a parent still imposes a hard limit.
fn cgroup_memory(mut mb: u64, groups: &str, mounts: &str, read: impl Fn(&Path) -> Option<String>) -> u32 {
    fn mount_path(field: &str) -> PathBuf {
        field.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\").into()
    }
    let mut check = |dir: &Path, file: &str| {
        if let Some(bytes) = read(&dir.join(file)).and_then(|value| value.trim().parse::<u64>().ok()) {
            mb = mb.min(bytes >> 20);
        }
    };
    // Keep the conventional root checks even when procfs hides membership.
    check(Path::new("/sys/fs/cgroup"), "memory.max");
    check(Path::new("/sys/fs/cgroup/memory"), "memory.limit_in_bytes");
    for group in groups.lines() {
        let mut fields = group.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let v2 = id == "0" && controllers.is_empty();
        if !v2 && !controllers.split(',').any(|c| c == "memory") { continue; }
        let group = Path::new(path);
        if !group.is_absolute() || group.components().any(|c| c == std::path::Component::ParentDir) { continue; }
        let file = if v2 { "memory.max" } else { "memory.limit_in_bytes" };
        for line in mounts.lines() {
            let Some((left, right)) = line.split_once(" - ") else { continue };
            let mut fs = right.split_whitespace();
            let Some(kind) = fs.next() else { continue };
            if v2 {
                if kind != "cgroup2" { continue; }
            } else if kind != "cgroup" || !fs.nth(1).is_some_and(|options| options.split(',').any(|s| s == "memory")) {
                continue;
            }
            let mut fields = left.split_whitespace().skip(3);
            let (Some(root), Some(at)) = (fields.next(), fields.next()) else { continue };
            let at = mount_path(at);
            // A bind mount can start partway down the hierarchy. In a private
            // cgroup namespace, membership may already be relative to that root.
            let relative = group.strip_prefix(mount_path(root)).or_else(|_| group.strip_prefix("/")).unwrap();
            for parent in relative.ancestors() { check(&at.join(parent), file); }
        }
    }
    mb.min(u32::MAX as u64) as u32
}

#[test]
fn shared_descriptions_reuse_only_exact_bytes_and_share_the_app_budget() {
    use ShapeSlot::{App, Kmp};
    let mut cache = ShapeCache::default();
    let digest = blake3::hash(b"shared class");
    let mut shared = Descriptions::default();
    shared.insert(Kmp, digest, "original".into());
    shared.insert(Kmp, blake3::hash(b"oversized"), "x".repeat(KMP_SHAPE_BUDGET));
    assert_eq!(shared.lines.len(), 1);
    cache.publish(Kmp, shared);
    let mut app = Descriptions::default();
    app.insert(App, digest, "original".into());
    cache.publish(App, app);
    let mut old = cache.take(Kmp);
    assert!(old.lines.remove(&blake3::hash(b"edited class")).is_none());
    assert_eq!(&*old.lines.remove(&digest).unwrap(), "original");
    assert!(cache.app.lines.contains_key(&digest));

    // A new shared library replaces the previous one. A large app can
    // reclaim the whole budget, regardless of which index finishes first.
    let other = blake3::hash(b"another library");
    let mut shared = Descriptions::default();
    shared.insert(Kmp, other, "other".into());
    cache.publish(Kmp, shared);
    assert!(!cache.kmp.lines.contains_key(&digest));
    assert!(cache.kmp.lines.contains_key(&other));
    cache.publish(App, Descriptions { bytes: SHAPE_BUDGET, ..Default::default() });
    assert!(cache.kmp.lines.is_empty());
    let mut shared = Descriptions::default();
    shared.insert(Kmp, digest, "original".into());
    cache.publish(Kmp, shared);
    assert!(cache.kmp.lines.is_empty());
}

/// Four MiB of Kotlin is a size heuristic. The measurements cover a larger app.
/// Stop walking once we have seen enough source and both plugin configurations.
fn large_metro_build(sources: impl Iterator<Item = (bool, u64)>) -> bool {
    let (mut metro, mut regular, mut bytes) = (false, false, 0u64);
    for (uses_metro, size) in sources {
        metro |= uses_metro;
        regular |= !uses_metro;
        bytes = bytes.saturating_add(size);
        if metro && regular && bytes >= 4 * 1024 * 1024 { return true; }
    }
    false
}

#[test]
fn only_large_builds_with_both_kinds_of_module_share_kotlin() {
    let mib = 1024 * 1024;
    assert!(!large_metro_build([(true, 9 * mib)].into_iter()));
    assert!(!large_metro_build([(false, 9 * mib)].into_iter()));
    assert!(!large_metro_build([(true, mib), (false, mib)].into_iter()));
    assert!(large_metro_build([(false, 3 * mib), (true, mib)].into_iter()));
    assert!(large_metro_build([(true, 4 * mib), (false, 1)].into_iter()));
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KotlinPlan {
    #[default]
    Default,
    Long, // Minified builds and standalone lint.
    SharedC1,
    DebugTiered,
}

fn shared_capacity(machine: settings::Machine, step_memory: u32) -> bool {
    machine.threads() >= 4 && machine.memory >= 15 * 1024 && step_memory >= 5200
}

// Four MiB is the existing long-build heuristic. Keep tiny projects on
// the ordinary path, even if they happen to have both kinds of modules.
fn shared_plan(sizes: impl Iterator<Item = u64>, shrink: bool) -> KotlinPlan {
    let mut total = 0u64;
    for bytes in sizes {
        total = total.saturating_add(bytes);
        if total >= 4 * 1024 * 1024 {
            return if shrink { KotlinPlan::Default } else { KotlinPlan::DebugTiered };
        }
    }
    if total >= 256 * 1024 { KotlinPlan::SharedC1 } else { KotlinPlan::Default }
}

/// Kotlin and D8 compete for the same CPUs during debug builds. Wait for
/// four times as much activity before spending CPU on tier 4 compilation.
fn worker_jit(stays: bool, shrink: bool, plan: KotlinPlan) -> &'static [&'static str] {
    if stays { return &[]; }
    if shrink { return &["-XX:FreqInlineSize=100"]; }
    match plan {
        KotlinPlan::Default | KotlinPlan::SharedC1 => &["-XX:TieredStopAtLevel=1"],
        KotlinPlan::Long => &["-XX:FreqInlineSize=40"],
        KotlinPlan::DebugTiered => &["-XX:FreqInlineSize=40", "-XX:Tier4InvocationThreshold=20000",
            "-XX:Tier4MinInvocationThreshold=2400", "-XX:Tier4CompileThreshold=60000", "-XX:Tier4BackEdgeThreshold=160000"],
    }
}

#[test]
fn compiler_sharing_needs_capacity_and_enough_source() {
    let machine = |cpus, gib: u32| settings::Machine { cpus, memory: gib * 1024, free: None, shared: false };
    assert!(shared_capacity(machine(4, 15), 5200));
    assert!(!shared_capacity(machine(2, 16), 5200));
    assert!(!shared_capacity(machine(4, 8), 5200));
    assert!(!shared_capacity(machine(4, 16), 2600));
    let kib = 1024;
    for shrink in [false, true] {
        assert_eq!(shared_plan([256 * kib - 1].into_iter(), shrink), KotlinPlan::Default);
        assert_eq!(shared_plan([128 * kib, 128 * kib].into_iter(), shrink), KotlinPlan::SharedC1);
        assert_eq!(shared_plan([4096 * kib - 1].into_iter(), shrink), KotlinPlan::SharedC1);
    }
    let large = [4095 * kib, kib];
    assert_eq!(shared_plan(large.into_iter(), false), KotlinPlan::DebugTiered);
    assert_eq!(shared_plan(large.into_iter(), true), KotlinPlan::Default);
}

// A one-shot R8 JVM exits before much of C2's work pays off. Raise only
// HotSpot's tier 4 thresholds to 16 times their JDK 21 defaults.
const R8_THRESHOLDS: [&str; 4] = [
    "-XX:Tier4InvocationThreshold=80000",
    "-XX:Tier4MinInvocationThreshold=9600",
    "-XX:Tier4CompileThreshold=240000",
    "-XX:Tier4BackEdgeThreshold=640000",
];

fn delay_r8_c2(machine: settings::Machine, threads: usize, step_memory: u32) -> bool {
    // Check the container as well as the configured budget: explicit
    // thread and heap overrides cannot make a small runner larger.
    !machine.shared && machine.cpus >= 4 && machine.memory >= 15 * 1024 && threads >= 4 && step_memory >= 5200
}

fn r8_jit(machine: settings::Machine, threads: usize, step_memory: u32, request: &Msg) -> &'static [&'static str] {
    if !delay_r8_c2(machine, threads, step_memory) { return &[]; }
    // Only the four-CPU runs established a crossover. On bigger machines
    // tier 4 has more opportunity to compile alongside the shrinker.
    if machine.cpus == 4 && threads == 4 && crate::release::small_program(request, 96 * 1024 * 1024) == Some(true) {
        return &["-XX:TieredStopAtLevel=1"];
    }
    &R8_THRESHOLDS
}

#[test]
fn r8_thresholds_require_both_machine_and_build_capacity() {
    let runner = settings::Machine { cpus: 4, memory: 15 * 1024, free: None, shared: false };
    let budget = step_memory("6g", "");
    let program = std::env::temp_dir().join(crate::files::unique());
    fs::create_dir_all(&program).unwrap();
    fs::write(program.join("A.class"), b"test").unwrap();
    let request = Msg::step("shrink").with("app", s(&program));
    assert_eq!(r8_jit(runner, 4, budget, &request), ["-XX:TieredStopAtLevel=1"]);
    assert_eq!(r8_jit(settings::Machine { cpus: 8, ..runner }, 4, budget, &request), R8_THRESHOLDS);
    assert!(r8_jit(runner, 2, budget, &request).is_empty());
    fs::remove_dir_all(&program).unwrap();
    assert_eq!(r8_jit(runner, 4, budget, &request), R8_THRESHOLDS);
    assert!(delay_r8_c2(runner, 4, budget));
    assert!(!delay_r8_c2(settings::Machine { cpus: 2, ..runner }, 4, budget));
    assert!(!delay_r8_c2(settings::Machine { memory: 8192, ..runner }, 4, budget));
    assert!(!delay_r8_c2(settings::Machine { shared: true, ..runner }, 4, budget));
    assert!(!delay_r8_c2(runner, 2, budget));
    assert!(!delay_r8_c2(runner, 4, step_memory("6g", "-Xmx3g")));
}

#[test]
fn one_shot_workers_choose_jit_by_job() {
    use KotlinPlan::*;
    for plan in [Default, Long, SharedC1, DebugTiered] {
        assert_eq!(worker_jit(false, true, plan), ["-XX:FreqInlineSize=100"]);
        assert!(worker_jit(true, true, plan).is_empty());
        assert!(worker_jit(true, false, plan).is_empty());
    }
    assert_eq!(worker_jit(false, false, Long), ["-XX:FreqInlineSize=40"]);
    assert_eq!(worker_jit(false, false, Default), ["-XX:TieredStopAtLevel=1"]);
    assert_eq!(worker_jit(false, false, SharedC1), worker_jit(false, false, Default));
    let debug = worker_jit(false, false, DebugTiered);
    assert_eq!(debug, ["-XX:FreqInlineSize=40", "-XX:Tier4InvocationThreshold=20000",
        "-XX:Tier4MinInvocationThreshold=2400", "-XX:Tier4CompileThreshold=60000", "-XX:Tier4BackEdgeThreshold=160000"]);
    assert!(R8_THRESHOLDS.iter().all(|flag| !debug.contains(flag)));
}

/// What the steps say they need was measured with a heap of 3 GB and 2600 MB for all of them. A larger heap gives them the same share, a smaller one
/// no less than before. `options` go to Java after the heap, and the last `-Xmx` counts.
fn step_memory(heap: &str, options: &str) -> u32 {
    let heap = settings::heap_option(options).unwrap_or(heap);
    (u64::from(crate::test::megabytes(Some(heap))) * 2600 / 3072).max(2600) as u32
}

#[test]
fn steps_get_the_same_share_of_a_larger_heap() {
    for (heap, options, memory) in [("3g", "", 2600), ("2g", "", 2600), ("nonsense", "", 2600), ("4g", "", 3466), ("6g", "", 5200), ("6144m", "", 5200), ("9g", "", 7800),
        ("6g", "-Xmx9g -Dx=1 -Xmx3g", 2600), ("3g", "-Xmx6g", 5200)] { assert_eq!(step_memory(heap, options), memory, "{heap} {options}"); }
}

#[test]
fn cgroup_v2_inherits_tighter_parent_limit_even_when_leaf_is_unlimited() {
    let mount = "32 25 0:28 / /sys/fs/cgroup rw - cgroup2 cgroup rw";
    let mb = cgroup_memory(64 * 1024, "0::/ci/job:1\n", mount, |p| match p.to_str()? {
        "/sys/fs/cgroup/memory.max" => Some("34359738368".into()),
        "/sys/fs/cgroup/ci/memory.max" => Some("8589934592\n".into()),
        "/sys/fs/cgroup/ci/job:1/memory.max" => Some("max".into()),
        _ => None,
    });
    assert_eq!(mb, 8 * 1024);
}

#[test]
fn cgroup_v1_tracks_the_memory_controller_inside_a_subtree_mount() {
    let mount = "32 25 0:28 /builds /custom\\040groups rw - cgroup cgroup rw,memory,cpu";
    for group in ["5:cpu,memory:/builds/job", "5:memory:/job"] {
        let mb = cgroup_memory(32 * 1024, group, mount, |p| match p.to_str()? {
            "/custom groups/job/memory.limit_in_bytes" => Some("4294967296".into()),
            "/custom groups/memory.limit_in_bytes" => Some("9223372036854771712".into()),
            _ => None,
        });
        assert_eq!(mb, 4 * 1024);
    }
}

#[test]
fn cgroup_fallbacks_do_not_inflate_physical_memory_or_leave_the_mount() {
    let mount = "32 25 0:28 / /cg rw - cgroup2 cgroup rw";
    let mb = cgroup_memory(16 * 1024, "0::/../../escape", mount, |p| match p.to_str()? {
        "/sys/fs/cgroup/memory.max" => Some("max".into()),
        "/sys/fs/cgroup/memory/memory.limit_in_bytes" => Some("9223372036854771712".into()),
        _ => panic!("unexpected probe {}", p.display()),
    });
    assert_eq!(mb, 16 * 1024);
    assert_eq!(cgroup_memory(mb.into(), "", "", |_| Some("4294967296".into())), 4096);
}

#[test]
fn a_different_engine_version_discards_the_graph_and_the_record() {
    let dir = std::env::temp_dir().join(unique());
    let mut saved = Tracked { state: Saved { version: "old".into(), ..Default::default() }, dirty: true };
    saved.steps.insert("lib kotlin".into(), Rec { gives: vec!["digest".into()], ..Default::default() });
    saved.save(&dir, &mut None).unwrap();
    write(&dir.join("lib/ic/last-build.bin"), b"old").unwrap();
    let fresh = load(&dir, "new").unwrap();
    assert_eq!(fresh.version, "new");
    assert!(fresh.steps.is_empty() && !dir.exists());
}

#[test]
fn persist_only_changed_state_and_recover_incomplete_writes() {
    let dir = std::env::temp_dir().join(unique());
    let file = dir.join("state.json");
    let mut mark = None;
    let mut saved = Tracked { state: Saved { version: "test".into(), ..Default::default() }, dirty: true };
    saved.steps.insert("lib kotlin".into(), Rec { key: "old".into(), ..Default::default() });
    saved.save(&dir, &mut mark).unwrap();
    let first = mark.unwrap();
    assert_eq!(fs::read(&file).unwrap(), serde_json::to_vec(&saved.state).unwrap());
    assert_eq!(saved.steps["lib kotlin"].key, "old");
    saved.save(&dir, &mut mark).unwrap();
    assert!(stamp_of(&file) == Some(first));
    saved.steps.get_mut("lib kotlin").unwrap().saw.push(("dep".into(), Ver::default()));
    saved.save(&dir, &mut mark).unwrap();
    assert!(stamp_of(&file) != Some(first));
    assert_eq!(load(&dir, "test").unwrap().steps["lib kotlin"].saw.len(), 1);
    fs::remove_file(&file).unwrap();
    saved.save(&dir, &mut mark).unwrap();
    assert!(file.is_file());
    write(&dir.join(BUSY), b"lib kotlin\n").unwrap();
    *saved = load(&dir, "test").unwrap();
    saved.save(&dir, &mut mark).unwrap();
    assert!(!dir.join(BUSY).exists());
    assert!(load(&dir, "test").unwrap().steps.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn one_shot_without_cache_skips_class_index_and_snapshots_on_kotlin_2_5() {
    let root = std::env::temp_dir().join(format!("tandoor-skip-index-{}", unique()));
    let out = root.join("out");
    write(&root.join("tandoor.xdl"), b"project { name \"demo\", tools { kotlin \"2.5.0\" } }\n").unwrap();
    write(&root.join("lib/tandoor.xdl"), b"jvmLibrary {}\n").unwrap();
    let p = tandoor_xdl::load(&root, &[]).unwrap();
    let v = p.module(":lib").unwrap().variants().remove(0);
    let store = Arc::new(Store::open());
    let e = Engine::open_in(p, Lock::default(), v, ":lib", store.clone(), out.clone()).unwrap();
    assert!(e.skip_incremental_index());

    // Even malformed class bytes are not parsed or snapshotted when indexing is skipped.
    let classes = e.at(":lib").join("kotlin");
    write(&classes.join("A.class"), b"not-a-classfile").unwrap();
    let ver = e.index(":lib kotlin", &classes, &Msg::default(), None, None).unwrap().unwrap();
    assert!(!ver.all.is_empty() && ver.snap.is_empty() && ver.classes.is_empty());
    assert!(!e.dir.join("classes").exists() && !e.dir.join("snapshots").exists());

    // Identical unindexed versions report no diff; differing unindexed versions
    // never silently pass as unchanged and supers() falls back to Ver.all.
    assert!(e.changed_classes(&[(":lib kotlin".into(), ver.clone())], &[(":lib kotlin".into(), ver.clone())]).unwrap().is_empty());
    let changed = Ver { all: "other".into(), snap: String::new(), classes: String::new() };
    assert!(e.changed_classes(&[(":lib kotlin".into(), ver.clone())], &[(":lib kotlin".into(), changed.clone())]).is_err());
    assert!(e.changed_names(&[(":lib kotlin".into(), ver.clone())], &[(":lib kotlin".into(), changed.clone())], &Msg::default()).is_err());
    assert_eq!(e.supers(&ver).unwrap(), format!("all:{}", ver.all));
    assert!(e.classes(&ver).is_err());

    // Kotlin < 2.5 keeps snapshots enabled for JVM IC.
    write(&root.join("tandoor.xdl"), b"project { name \"demo\", tools { kotlin \"2.4.21\" } }\n").unwrap();
    let p24 = tandoor_xdl::load(&root, &[]).unwrap();
    let v24 = p24.module(":lib").unwrap().variants().remove(0);
    let e24 = Engine::open_in(p24, Lock::default(), v24, ":lib", store, out).unwrap();
    assert!(!e24.skip_incremental_index());

    remove(&root).unwrap();
}
