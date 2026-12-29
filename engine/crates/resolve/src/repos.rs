//! The repositories of a project: which one has a library, what it says about it, and the files themselves.
//!
//! As with Gradle, the first repository in order that has the POM of a library is the one that counts, for its metadata and its files.
use crate::{snapshot::Snapshot, graph::{File, Item, Source}, metadata::{self, ComponentRule}, model::*, module, net::{self, below, sha256, write, Net}, pom, version::{self, Ask}};
use std::{borrow::Cow, collections::{HashMap, HashSet, VecDeque}, fs, path::{Path, PathBuf}, sync::{Arc, Condvar, Mutex, OnceLock}, time::Duration};

pub const GOOGLE: &str = "https://dl.google.com/dl/android/maven2/";
pub const CENTRAL: &str = "https://repo.maven.apache.org/maven2/";
pub const PLUGINS: &str = "https://plugins.gradle.org/m2/";
/// Normalize single-slash `file:/<abs>` URIs (as emitted by Java/Gradle `URI.toString()`)
/// to `file:///<abs>`, while preserving `file:///...`, `file://host/...`, and other schemes.
pub fn normalize_file_uri(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("file:/") {
        if !rest.starts_with('/') {
            return format!("file:///{rest}");
        }
    }
    url.to_string()
}

#[derive(Debug, Clone, Default)]
pub struct Repo { pub name: String, /// Ends with `/`.
    pub url: String, /// Group, group:name or group:name:version, with `*` for anything. Empty: everything.
    pub only: Vec<String>, pub not: Vec<String>,
    pub module_directory: Option<String> }
impl Repo {
    pub fn new(name: &str, url: &str) -> Repo {
        let url = normalize_file_uri(url);
        let url = if url == "file:///" { url } else { format!("{}/", url.trim_end_matches('/')) };
        Repo { name: name.into(), url, ..Default::default() }
    }
    /// Whether a group, group:name or group:name:version, with `*` for anything, means this library.
    pub(crate) fn matches(pattern: &str, id: &Id, version: Option<&str>) -> bool {
        let mut parts = pattern.split(':');
        like(parts.next().unwrap(), &id.0) && parts.next().is_none_or(|n| like(n, &id.1))
            && parts.next().is_none_or(|v| version.is_none_or(|s| like(v, s))) && parts.next().is_none()
    }
    fn may(&self, id: &Id) -> bool {
        (self.only.is_empty() || self.only.iter().any(|p| Self::matches(p, id, None)))
            && !self.not.iter().any(|p| p.split(':').count() < 3 && Self::matches(p, id, None))
    }
    pub fn allows(&self, id: &Id, version: &str) -> bool {
        let matches = |p: &String| Self::matches(p, id, Some(version));
        (self.only.is_empty() || self.only.iter().any(matches)) && !self.not.iter().any(matches)
    }
    pub fn artifact_url(&self, id: &Id, version: &str, file: &str) -> Result<String, String> {
        if let Some(dir) = &self.module_directory {
            let invalid = |s: &str| s.is_empty() || s == "." || s.contains("..") ||
                !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b));
            if [&*id.0, &*id.1, version, file].into_iter().any(invalid) {
                return Err("invalid group, module, file or version in module directory".into());
            }
            let folder = dir.replace("[revision]", version).replace("[module]", &id.1)
                .replace("[organisation]", &id.0).replace("[organisationPath]", &id.0.replace('.', "/"));
            if !dir.contains("[revision]") || folder.split('/').any(invalid) {
                return Err("invalid module directory".into());
            }
            return Ok(format!("{}{folder}/{file}", self.url));
        }
        Ok(join(&format!("{}{}", self.url, Repos::folder(id, version)), file))
    }
}
fn like(p: &str, s: &str) -> bool { match p.split_once('*') { None => p == s, Some((a, b)) => s.strip_prefix(a).is_some_and(|r| b.is_empty() || (0..=r.len()).filter(|&i| r.is_char_boundary(i)).any(|i| like(b, &r[i..]))) } }

type Publication = Arc<OnceLock<Result<Arc<Snapshot>, String>>>;
type Known = Arc<OnceLock<Result<Arc<Component>, String>>>;
pub struct Repos { pub list: Vec<Repo>, /// Changes to what libraries say about themselves. They must be there before the first question.
    pub metadata: Vec<ComponentRule>, net: Net, dir: PathBuf, snapshots: Mutex<HashMap<(Id, Text), Publication>>,
    /// Gradle's own cache, for a machine that has one.
    gradle: Option<PathBuf>, known: Mutex<HashMap<(Id, Text), Known>>, texts: Mutex<HashMap<String, Arc<OnceLock<Result<(Arc<str>, usize), String>>>>>, google: OnceLock<Option<HashSet<String>>>, projects: HashMap<Id, Arc<Component>>, todo: Mutex<Todo>, wake: Condvar }
/// A file in the store. The repository is known unless the file was found in Gradle's cache.
#[derive(Debug, Clone)] pub struct Kept { pub name: String, pub sum: String, pub repo: Option<usize>, pub at: Option<String> }
#[derive(Default)] struct Todo { list: VecDeque<(Id, Text, bool)>, highest: HashMap<Id, Text>, over: bool, /// Something that is needed was not on this machine.
    cold: bool }
/// How the answer begins when every repository was asked and none has the library. Whoever cannot be reached says something else.
const MISSING: &str = "not found in";
/// Found in Gradle's cache, which does not say from which repository.
pub const ANYWHERE: usize = usize::MAX - 1;

impl Repos {
    /// `dir` is where metadata is kept for good. `projects` are the modules of the project, already as components.
    pub fn new(list: Vec<Repo>, net: Net, dir: &Path, gradle: Option<PathBuf>, projects: HashMap<Id, Arc<Component>>) -> Repos { Repos { list, metadata: vec![], net, dir: dir.into(), gradle, snapshots: Default::default(), known: Default::default(), texts: Default::default(), google: OnceLock::new(), projects, todo: Default::default(), wake: Condvar::new() } }
    pub fn requests(&self) -> (u32, u64) { use std::sync::atomic::Ordering::Relaxed; (self.net.requests.load(Relaxed), self.net.bytes.load(Relaxed)) }
    /// Runs `f` while other threads get what it will ask for next.
    pub fn run<R>(&self, threads: usize, f: impl FnOnce() -> R) -> R {
        self.todo.lock().unwrap().over = false;
        std::thread::scope(|s| {
            for _ in 0..threads { std::thread::Builder::new().stack_size(4 << 20).spawn_scoped(s, || self.work()).expect("a thread"); }
            struct Over<'a>(&'a Repos); impl Drop for Over<'_> { fn drop(&mut self) { let mut t = self.0.todo.lock().unwrap_or_else(|e| e.into_inner()); t.over = true; t.list.clear(); self.0.wake.notify_all(); } } let _o = Over(self); f()
        })
    }
    fn work(&self) {
        loop {
            let (id, v, sure, cold) = { let mut t = self.todo.lock().unwrap(); loop { if t.over { return; } if let Some(x) = t.list.pop_front() { break (x.0, x.1, x.2, t.cold); } t = self.wake.wait(t).unwrap(); } };
            // What is only likely is not worth a request as long as everything needed is here; when something had to be fetched, more will follow.
            if !cold && !(0..self.list.len()).any(|r| self.kept(r, &id, &v, "pom").exists()) { if !sure { continue; } self.todo.lock().unwrap().cold = true; }
            // What it needs will be asked for too, most likely. Only a version higher than any before is worth it: the others lose.
            if let Ok(c) = self.component(&id, &v) { let mut l: Vec<(Id, Text)> = vec![]; for d in c.variants.iter().flat_map(|v| &v.deps) { if !d.constraint && !d.version.requires.is_empty() { l.push(((d.group.clone(), d.name.clone()), d.version.requires.clone())); } } self.later(&l, false); }
        }
    }
    fn later(&self, l: &[(Id, Text)], first: bool) {
        let mut t = self.todo.lock().unwrap(); if t.over { return; } let mut any = false;
        for (id, v) in l { if &*id.0 == PROJECT { continue; } let Ask::Exact(v) = Ask::parse(v) else { continue }; let v: Text = v.into(); let higher = t.highest.get(id).is_none_or(|h| version::compare(&v, h) == std::cmp::Ordering::Greater); if higher { t.highest.insert(id.clone(), v.clone()); } else if !first { continue; } if first { t.list.push_front((id.clone(), v, true)); } else { t.list.push_back((id.clone(), v, false)); } any = true; } drop(t); if any { self.wake.notify_all(); }
    }

    fn folder(id: &Id, v: &str) -> String { format!("{}/{}/{v}/", id.0.replace('.', "/"), id.1) }
    fn kept(&self, repo: usize, id: &Id, v: &str, end: &str) -> PathBuf { let r = &self.list[repo];
        let key = r.module_directory.as_ref().map(|d| format!("{}{d}/", r.url));
        let u = key.as_deref().unwrap_or(&r.url);
        self.dir.join(format!("{}-{}", u.split('/').nth(2).unwrap_or("").replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "_"), &sha256(u.as_bytes())[..8])).join(&*id.0).join(&*id.1).join(format!("{v}.{end}")) }
    /// Google says which groups it has, so nothing else has to be asked there.
    fn at_google(&self, group: &str) -> bool { self.google.get_or_init(|| {
        let own = self.dir.join("google-groups"); let young = fs::metadata(&own).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() < 24 * 60 * 60)); if young { if let Ok(t) = fs::read_to_string(&own) { return Some(t.lines().map(String::from).collect()); } }
        let b = self.net.get(&format!("{GOOGLE}master-index.xml")).ok()??; let t = String::from_utf8(b).ok()?; let l: Vec<String> = roxmltree::Document::parse(&t).ok()?.root_element().children().filter(|c| c.is_element()).map(|c| c.tag_name().name().to_string()).collect(); let _ = write(&own, l.join("\n").as_bytes()); Some(l.into_iter().collect())
    }).as_ref().is_none_or(|l| l.contains(group)) }
    fn in_gradle(&self, id: &Id, v: &str, name: &str) -> Option<PathBuf> { let d = self.gradle.as_ref()?.join(&*id.0).join(&*id.1).join(v); fs::read_dir(d).ok()?.flatten().map(|e| e.path().join(name)).find(|p| p.is_file()) }

    /// The POM of a library and the repository that has it.
    fn pom(&self, id: &Id, v: &str) -> Result<(Arc<str>, usize), String> {
        let slot = self.texts.lock().unwrap().entry(format!("{}:{}:{v}", id.0, id.1)).or_default().clone(); slot.get_or_init(|| self.find_pom(id, v).map(|(b, r)| (String::from_utf8_lossy(&b).into(), r))).clone()
    }
    /// What the POM of a library says about its licences: the name of the library, and each licence with its address.
    pub fn licences(&self, id: &Id, v: &str) -> Option<(String, Vec<(String, String)>)> { pom::licences(&self.pom(id, v).ok()?.0) }
    /// For a file that must be there. A busy server has been seen to say "not found" about files that it has, so it is asked again.
    fn surely(&self, url: &str) -> Result<Option<Vec<u8>>, net::Failure> { for wait in [0, 1000, 2000] { if wait > 0 { if url.starts_with("file:") { break; } std::thread::sleep(Duration::from_millis(wait)); } if let Some(b) = self.net.get(url)? { return Ok(Some(b)); } } Ok(None) }
    // One publication per resolution, including concurrent prefetches, POM
    // parents, variants and classifiers. Never persist a moving metadata URL.
    fn snapshot(&self, id: &Id, v: &str) -> Result<Arc<Snapshot>, String> {
        Self::validate(id, v)?;
        let slot = self.snapshots.lock().unwrap().entry((id.clone(), v.into())).or_default().clone();
        slot.get_or_init(|| {
            for (i, r) in self.list.iter().enumerate() {
                if r.module_directory.is_some() || !r.allows(id, v) { continue; }
                if self.net.offline && !r.url.starts_with("file:") { continue; }
                if r.url == GOOGLE && !self.at_google(&id.0) { continue; }
                let url = r.artifact_url(id, v, "maven-metadata.xml")?;
                if let Some(bytes) = self.net.get(&url).map_err(|e| e.to_string())? {
                    return Snapshot::parse(i, id, v, &bytes).map(Arc::new).map_err(|e| format!("{url}: {e}"));
                }
            }
            Err(format!("{}:{}:{v}: no maven-metadata.xml to pin the snapshot{}", id.0, id.1,
                if self.net.offline { " offline (use an existing lock or run tandoor lock online)" } else { "" }))
        }).clone()
    }
    fn snapshot_file(&self, id: &Id, v: &str, file: &str, optional: bool) -> Result<Option<(Vec<u8>, usize, String)>, String> {
        let s = self.snapshot(id, v)?;
        let Some(name) = s.file(file) else {
            if optional { return Ok(None); }
            return Err(format!("maven-metadata.xml does not pin {file}"));
        };
        let url = self.list[s.repo].artifact_url(id, v, &name)?;
        let bytes = self.surely(&url).map_err(|e| e.to_string())?;
        if bytes.is_none() && optional { return Ok(None); }
        Ok(Some((bytes.ok_or_else(|| format!("missing snapshot file {url}"))?, s.repo, name)))
    }
    fn find_pom(&self, id: &Id, v: &str) -> Result<(Vec<u8>, usize), String> {
        Self::validate(id, v)?;
        let file = format!("{}-{v}.pom", id.1); let (mut asked, mut problem) = (vec![], None);
        if v.ends_with("-SNAPSHOT") {
            return self.snapshot_file(id, v, &file, false)?.map(|(bytes, repo, _)| (bytes, repo))
                .ok_or_else(|| format!("missing snapshot POM for {file}"));
        }
        let mut allow_gradle = false;
        for (i, r) in self.list.iter().enumerate() {
            if r.module_directory.is_some() || !r.allows(id, v) { continue; } let own = self.kept(i, id, v, "pom"); if let Ok(b) = fs::read(&own) { return Ok((b, i)); } if self.kept(i, id, v, "none").exists() { continue; }
            allow_gradle = self.net.offline;
            if r.url == GOOGLE && !self.net.offline && !self.at_google(&id.0) { asked.push((i, false)); continue; }
            match self.net.get(&format!("{}{}{file}", r.url, Repos::folder(id, v))) {
                Ok(Some(b)) => { write(&own, &b)?; for (o, sure) in asked { if sure { write(&self.kept(o, id, v, "none"), b"")?; } } return Ok((b, i)); }
                Ok(None) => asked.push((i, true)),
                Err(net::Failure::Refused(e)) => { problem.get_or_insert(e); }
                // Online resolution can skip Google via its group index. With no
                // index offline, a later eligible repository can still have the POM.
                Err(e) if self.net.offline && !r.url.starts_with("file:") => { problem.get_or_insert(e.to_string()); }
                Err(e) => return Err(e.to_string()),
            }
        }
        // A Gradle cache hit has no repository identity. Use it only after
        // every eligible repository has had a chance to supply its own POM.
        if allow_gradle {
            if let Some(p) = self.in_gradle(id, v, &file) {
                return fs::read(&p).map(|b| (b, ANYWHERE)).map_err(|e| e.to_string());
            }
        }
        if problem.is_none() { for &(i, sure) in &asked { if sure { if let Some(b) = self.surely(&format!("{}{}{file}", self.list[i].url, Repos::folder(id, v))).map_err(|e| e.to_string())? { write(&self.kept(i, id, v, "pom"), &b)?; return Ok((b, i)); } } } }
        Err(problem.unwrap_or_else(|| if asked.is_empty() { "no repository in the build file is meant to have it".into() } else { format!("{MISSING} {}", asked.iter().map(|a| self.list[a.0].url.trim_end_matches('/')).collect::<Vec<_>>().join(", ")) }))
    }
    fn validate(id: &Id, v: &str) -> Result<(), String> {
        if id.0.is_empty() || id.1.is_empty() || v.is_empty() || [&*id.0, &*id.1, v].iter().any(|x| x.contains("${") || x.contains(['/', '\\']) || x.contains("..")) { return Err(format!("{}:{}:{v} is not a library that can be looked for", id.0, id.1)); }
        Ok(())
    }
    fn read(&self, id: &Id, v: &str) -> Result<Arc<Component>, String> {
        // Exact, exclusive imports may use Gradle metadata without a POM.
        if let Some((i, repo)) = self.list.iter().enumerate().find(|(_, r)| r.module_directory.is_some() && r.allows(id, v)) {
            Self::validate(id, v)?;
            if v.ends_with("-SNAPSHOT") { return Err("snapshots require a Maven repository with maven-metadata.xml".into()); }
            let name = format!("{}-{v}.module", id.1);
            let url = repo.artifact_url(id, v, &name)?;
            let own = self.kept(i, id, v, "module");
            let bytes = if let Ok(data) = fs::read(&own) { data }
                else if self.net.offline && !url.starts_with("file:") {
                    let path = self.in_gradle(id, v, &name).ok_or_else(|| format!("{name} is unavailable offline"))?;
                    fs::read(path).map_err(|e| e.to_string())?
                } else {
                    self.surely(&url).map_err(|e| e.to_string())?.ok_or_else(|| format!("not found at {url}"))?
                };
            let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let c = &doc["component"];
            if c["group"] != &*id.0 || c["module"] != &*id.1 || c["version"] != v {
                return Err(format!("{name} describes another component"));
            }
            let component = module::parse(&bytes, i)?;
            if !own.exists() { write(&own, &bytes)?; }
            return Ok(Arc::new(component));
        }
        let (text, from) = self.pom(id, v)?;
        if pom::has_module(&text) {
            let name = format!("{}-{v}.module", id.1);
            let b: Option<Cow<[u8]>> = if v.ends_with("-SNAPSHOT") {
                self.snapshot_file(id, v, &name, false)?.map(|(b, _, _)| Cow::Owned(b))
            } else if from == ANYWHERE { self.in_gradle(id, v, &name).and_then(|p| fs::read(p).ok()).map(Cow::from) } else {
                let own = self.kept(from, id, v, "module"); match fs::read(&own) { Ok(b) if b.is_empty() => None, Ok(b) => Some(b.into()), Err(_) => { let b = self.surely(&format!("{}{}{name}", self.list[from].url, Repos::folder(id, v))).map_err(|e| e.to_string())?; write(&own, b.as_deref().unwrap_or(b""))?; b.map(Cow::from) } }
            };
            if let Some(b) = b { return module::parse(&b, from).map(Arc::new).map_err(|e| format!("its .module file cannot be read: {e}")); }
        }
        let get = |g: &str, n: &str, v: &str| -> Result<Arc<str>, String> { let id: Id = (g.into(), n.into()); let v = match Ask::parse(v) { Ask::Exact(v) => v, a => self.newest(&id, &a, &|_| false)? }; self.pom(&id, &v).map(|x| x.0).map_err(|e| format!("{g}:{n}:{v}, which it builds on: {e}")) };
        let p = pom::Pom::read(&text, &get).map_err(|e| format!("its POM cannot be read: {e}"))?;
        if (p.group.as_str(), p.name.as_str(), p.version.as_str()) != (&*id.0, &*id.1, v) { return Err(format!("its POM is about {}:{}:{}", p.group, p.name, p.version)); } p.component(&get, from).map(Arc::new)
    }

    // A Maven POM has no artifact digest. For large downloads, ask the
    // selected repository for its checksum before transferring the same
    // bytes Gradle just downloaded. A cache path alone proves no origin.
    fn verified_gradle_copy(&self, id: &Id, v: &str, name: &str, url: &str) -> Option<(Vec<u8>, String)> {
        let path = self.in_gradle(id, v, name)?;
        if fs::metadata(&path).ok()?.len() < 8 * 1024 * 1024 { return None; }
        let checksum = self.net.get(&format!("{url}.sha256")).ok()??;
        let expected = std::str::from_utf8(&checksum).ok()?.trim();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let bytes = fs::read(path).ok()?;
        let sum = sha256(&bytes);
        sum.eq_ignore_ascii_case(expected).then_some((bytes, sum))
    }

    /// Puts a file of a library into `files/<sha256>/<name>` of the store, and gives its name and checksum. None: it need not exist and does not.
    pub fn fetch(&self, id: &Id, v: &str, from: usize, f: &File, store: &Path) -> Result<Option<Kept>, String> {
        if v.ends_with("-SNAPSHOT") {
            // A checksum or a Gradle cache hit for the logical name cannot
            // establish the current timestamped path. Pin that path first.
            let jar = f.or_jar.then(|| format!("{}-{v}.jar", id.1));
            for name in std::iter::once(&*f.name).chain(jar.as_deref()) {
                let optional = f.may_miss || (f.or_jar && name == &*f.name);
                if let Some((bytes, repo, at)) = self.snapshot_file(id, v, name, optional)? {
                    let mut kept = self.keep(bytes, f, name, store, Some(repo))?;
                    kept.at = Some(at);
                    return Ok(Some(kept));
                }
            }
            return Ok(None);
        }
        let known = (from < self.list.len()).then_some(from);
        if let Some(s) = &f.sha256 { if store.join(&**s).join(&*f.name).is_file() || self.in_gradle(id, v, &f.name).is_some_and(|p| fs::read(p).is_ok_and(|b| sha256(&b) == **s)) { return Ok(Some(Kept { name: f.name.to_string(), sum: s.to_string(), repo: known, at: None })); } }
        let names: Vec<Text> = std::iter::once(f.url.clone()).chain(f.or_jar.then(|| f.url.rsplit_once('.').map(|x| format!("{}.jar", x.0).into())).flatten()).collect(); let mut problem = None;
        for u in &names {
            let last = u.rsplit('/').next().unwrap(); let name = if *u == f.url { &*f.name } else { last };
            // What was found out before, for files whose metadata does not say it.
            let mark = |r: usize| self.kept(r, id, v, &format!("{last}.sum")); let repos: Vec<usize> = if from == ANYWHERE { (0..self.list.len()).filter(|&r| self.list[r].allows(id, v)).collect() } else { vec![from] };
            for &r in &repos { if let Ok(s) = fs::read_to_string(mark(r)) { if f.sha256.as_deref().is_none_or(|want| want == s) && store.join(&s).join(name).is_file() { return Ok(Some(Kept { name: name.into(), sum: s, repo: Some(r), at: None })); } } }
            if self.net.offline { let at = u.rsplit('/').nth(1).filter(|x| *x != "..").unwrap_or(v); if let Some(p) = self.in_gradle(id, at, name).or_else(|| self.in_gradle(id, v, name)) { let b = fs::read(&p).map_err(|e| e.to_string())?; return self.keep(b, f, name, store, None).map(Some); } }
            for &r in &repos {
                if from == ANYWHERE && !self.net.offline && self.list[r].url == GOOGLE && !self.at_google(&id.0) { continue; }
                let url = self.list[r].artifact_url(id, v, u)?;
                if !self.net.offline && f.sha256.is_none() && url.starts_with(CENTRAL) {
                    if let Some((bytes, sum)) = self.verified_gradle_copy(id, v, name, &url) {
                        write(&store.join(&sum).join(name), &bytes)?;
                        write(&mark(r), sum.as_bytes())?;
                        return Ok(Some(Kept { name: name.into(), sum, repo: Some(r), at: None }));
                    }
                }
                match if f.may_miss || f.or_jar || from == ANYWHERE { self.net.get(&url) } else { self.surely(&url) } { Ok(Some(b)) => { let k = self.keep(b, f, name, store, Some(r))?; write(&mark(r), k.sum.as_bytes())?; return Ok(Some(k)); } Ok(None) => problem = Some(format!("{url} is not there")), Err(e) => return Err(e.to_string()) }
            }
        }
        if f.may_miss { Ok(None) } else { Err(format!("{}:{}:{v}: {}", id.0, id.1, problem.unwrap_or_else(|| "no repository has its file".into()))) }
    }
    fn keep(&self, b: Vec<u8>, f: &File, name: &str, store: &Path, repo: Option<usize>) -> Result<Kept, String> { let s = sha256(&b); if let Some(w) = &f.sha256 { if **w != *s { return Err(format!("{name} is not the file that its library describes: its checksum is {s}, it should be {w}")); } } write(&store.join(&s).join(name), &b)?; Ok(Kept { name: name.into(), sum: s, repo, at: None }) }
    /// All files of these, each with its checksum, in the same order.
    pub fn files(&self, l: &[&Item], store: &Path) -> Result<Vec<Vec<(File, String, String)>>, Vec<String>> {
        let out: Mutex<Vec<Vec<Option<(File, String, String)>>>> = Mutex::new(l.iter().map(|i| vec![None; i.files.len()]).collect()); let bad = Mutex::new(vec![]);
        let work: Vec<(usize, usize)> = l.iter().enumerate().flat_map(|(i, x)| (0..x.files.len()).map(move |j| (i, j))).rev().collect();
        net::spread(work, 24, |(i, j), _| { let f = &l[i].files[j]; match self.fetch(&l[i].id, &l[i].version, l[i].component.from, f, store) { Ok(Some(k)) => {
            let mut file = f.clone();
            if let Some(at) = k.at { file.url = at.into(); file.name = k.name.as_str().into(); }
            out.lock().unwrap()[i][j] = Some((file, k.name, k.sum));
        }, Ok(None) => {} Err(e) => bad.lock().unwrap().push(e) } });
        let mut b = bad.into_inner().unwrap(); if b.is_empty() { Ok(out.into_inner().unwrap().into_iter().map(|x| x.into_iter().flatten().collect()).collect()) } else { b.sort(); b.dedup(); Err(b) }
    }
}
/// An address relative to a folder, as in a link.
pub fn join(folder: &str, u: &str) -> String { let mut b = folder.trim_end_matches('/').to_string(); for p in u.split('/') { match p { ".." => b.truncate(b.rfind('/').unwrap_or(b.len())), "." | "" => {} p => { b.push('/'); b.push_str(p); } } } b }

impl Source for Repos {
    fn component(&self, id: &Id, v: &str) -> Result<Arc<Component>, String> {
        if &*id.0 == PROJECT { return self.projects.get(id).cloned().ok_or_else(|| "there is no such module".into()); }
        let slot = self.known.lock().unwrap().entry((id.clone(), v.into())).or_default().clone(); slot.get_or_init(|| self.read(id, v).map(|c| metadata::apply(&self.metadata, id, v, c))).clone()
    }
    fn has(&self, id: &Id, v: &str) -> Result<bool, String> { match self.component(id, v) { Ok(_) => Ok(true), Err(e) if e.starts_with(MISSING) => Ok(false), Err(e) => Err(e) } }
    fn ahead(&self, l: &[(Id, Text)]) { self.later(l, true); }
    fn newest(&self, id: &Id, ask: &Ask, refused: &dyn Fn(&str) -> bool) -> Result<String, String> {
        let mut all: Vec<String> = vec![];
        if self.net.offline { if let Some(d) = &self.gradle { all.extend(fs::read_dir(d.join(&*id.0).join(&*id.1)).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned())); } }
        else { for r in self.list.iter().filter(|r| r.module_directory.is_none() && r.may(id)) { if r.url == GOOGLE && !self.at_google(&id.0) { continue; } if let Some(b) = self.net.get(&format!("{}{}/{}/maven-metadata.xml", r.url, id.0.replace('.', "/"), id.1)).map_err(|e| e.to_string())? { let t = String::from_utf8_lossy(&b).into_owned(); let d = roxmltree::Document::parse(&t).map_err(|e| e.to_string())?; all.extend(d.descendants().filter(|n| n.has_tag_name("version")).filter_map(|n| n.text()).map(|t| t.trim().to_string()).filter(|v| r.allows(id, v))); } } }
        all.into_iter().filter(|v| self.list.iter().any(|r| r.allows(id, v)) && !v.ends_with("-SNAPSHOT") && ask.accepts(v) && !refused(v)).max_by(|a, b| version::compare(a, b)).ok_or_else(|| format!("no repository has a version that fits {ask:?}"))
    }
}
/// Where a file from an address is kept that belongs to no library.
pub fn place(dir: &Path, url: &str) -> PathBuf { below(dir, url) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn filters() { let r = Repo { only: vec!["androidx.*".into(), "com.google.firebase".into()], not: vec!["*:secret-*".into()], ..Repo::new("g", "https://x/y") }; let may = |g: &str, n: &str| r.may(&(g.into(), n.into())); assert!(may("androidx.core", "core") && may("com.google.firebase", "x") && !may("com.google.firebase.x", "x") && !may("androidx.core", "secret-core")); assert_eq!(r.url, "https://x/y/"); }
    #[test]
    fn module_folder_checks_each_substitution_and_the_result() {
        let mut repo = Repo::new("ivy", "https://example.org/releases");
        repo.module_directory = Some("[module]/[module]-[revision]".into());
        let id = ("a.b".into(), "sdk".into());
        assert_eq!(repo.artifact_url(&id, "1.2", "sdk-1.2.module").unwrap(),
                   "https://example.org/releases/sdk/sdk-1.2/sdk-1.2.module");
        repo.module_directory = Some("[organisation]/[organisationPath]/[module]/[revision]".into());
        assert_eq!(repo.artifact_url(&id, "1.2", "sdk-1.2.jar").unwrap(),
                   "https://example.org/releases/a.b/a/b/sdk/1.2/sdk-1.2.jar");
        for bad in ["", ".", "..", "a/b", "%2f", "x?y", "[revision]"] {
            assert!(repo.artifact_url(&(bad.into(), "sdk".into()), "2", "file").is_err());
            assert!(repo.artifact_url(&("g".into(), bad.into()), "2", "file").is_err());
            assert!(repo.artifact_url(&id, bad, "file").is_err());
            assert!(repo.artifact_url(&id, "2", bad).is_err());
        }
        for bad in ["[module]", "../[revision]", "[other]/[revision]", "/[revision]", "a//[revision]"] {
            repo.module_directory = Some(bad.into());
            assert!(repo.artifact_url(&id, "2", "file").is_err());
        }
    }

    #[test]
    fn exclusive_gradle_metadata_without_a_pom() {
        let d = std::env::temp_dir().join(format!("tandoor-nightly-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let id = ("test".into(), "sdk".into());
        let v = "2-nightly";
        let repo = Repo { module_directory: Some("sdk-[revision]".into()), only: vec!["test:sdk:2-nightly".into()],
            ..Repo::new("nightly", &format!("file://{}/repo", d.display())) };
        let central = Repo { not: vec!["test:sdk:*-nightly".into()], ..Repo::new("central", CENTRAL) };
        assert!(central.allows(&id, "2") && !central.allows(&id, v));
        assert!(repo.allows(&id, v) && !repo.allows(&id, "2"));
        assert!(repo.artifact_url(&id, v, "../bad.jar").is_err());
        let new = |offline| Repos::new(vec![repo.clone()], Net::new(offline, vec![]), &d.join("metadata"), None, HashMap::new());
        let folder = d.join("repo/sdk-2-nightly");
        let metadata = folder.join("sdk-2-nightly.module");
        write(&metadata, br#"{"component":{"group":"wrong","module":"sdk","version":"2-nightly"}}"#).unwrap();
        assert!(new(false).component(&id, v).unwrap_err().contains("another component"));
        write(&metadata, br#"{"formatVersion":"1.1","component":{"group":"test","module":"sdk","version":"2-nightly"},"variants":[{"name":"runtime","attributes":{"org.gradle.usage":"java-runtime"},"files":[{"name":"sdk-2-nightly.jar","url":"sdk-2-nightly.jar","size":7}]}]}"#).unwrap();
        let name = "sdk-2-nightly.jar";
        write(&folder.join(name), b"content").unwrap();
        let mut f = File { name: name.into(), url: name.into(), kind: "jar".into(), sha256: Some(sha256(b"content").into()), or_jar: false, may_miss: false };
        let files = d.join("files");
        let repos = new(false);
        assert_eq!(repos.component(&id, v).unwrap().from, 0);
        assert!(repos.component(&id, "2").is_err());
        assert_eq!(repos.fetch(&id, v, 0, &f, &files).unwrap().unwrap().sum, sha256(b"content"));
        let by_name = Repo { module_directory: Some("[module]-[revision]".into()), ..repo.clone() };
        let named = Repos::new(vec![by_name], Net::new(false, vec![]), &d.join("metadata"), None, HashMap::new());
        assert_ne!(named.kept(0, &id, v, "module"), repos.kept(0, &id, v, "module"));
        assert_eq!(named.component(&id, v).unwrap().from, 0);
        assert_eq!(named.fetch(&id, v, 0, &f, &files).unwrap().unwrap().sum, sha256(b"content"));
        f.sha256 = Some(sha256(b"different").into());
        assert!(repos.fetch(&id, v, 0, &f, &files).unwrap_err().contains("checksum"));
        fs::remove_dir_all(d.join("repo")).unwrap();
        let offline = new(true);
        assert_eq!(offline.component(&id, v).unwrap().from, 0);
        f.sha256 = None;
        assert_eq!(offline.fetch(&id, v, 0, &f, &files).unwrap().unwrap().sum, sha256(b"content"));
        fs::remove_dir_all(d).unwrap();
    }
    #[test] fn addresses() { assert_eq!(join("https://h/a/33-jre/", "../33-android/x.jar"), "https://h/a/33-android/x.jar"); }
    #[test]
    fn gradle_copy_requires_the_artifact_checksum_from_the_selected_repository() {
        let dir = std::env::temp_dir().join(format!("tandoor-checksum-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let id = ("org.example".into(), "large".into());
        let repos = Repos::new(vec![], Net::new(false, vec![]), &dir.join("meta"), Some(dir.join("gradle")), HashMap::new());
        let name = "large-1.jar";
        let path = dir.join("gradle/org.example/large/1/cache").join(name);
        let url = format!("file://{}/{name}", dir.display());
        let checksum = dir.join(format!("{name}.sha256"));
        let cached = || repos.verified_gradle_copy(&id, "1", name, &url);
        let content = vec![42; 8 * 1024 * 1024];
        let sum = sha256(&content);
        write(&path, &content).unwrap();
        assert!(cached().is_none());
        write(&checksum, b"malformed").unwrap();
        assert!(cached().is_none());
        write(&checksum, sha256(b"different bytes").as_bytes()).unwrap();
        assert!(cached().is_none());
        write(&checksum, format!("{}\n", sum.to_uppercase()).as_bytes()).unwrap();
        let (bytes, digest) = cached().unwrap();
        assert_eq!(digest, sum);
        assert!(bytes == content);
        assert!(repos.verified_gradle_copy(&id, "2", name, &url).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn offline_prefers_repository_poms_to_unscoped_gradle_copies() {
        let dir = std::env::temp_dir().join(format!("tandoor-offline-origin-{}", std::process::id()));
        let id = ("org.example".into(), "library".into());
        let gradle = dir.join("gradle");
        write(&gradle.join("org.example/library/1/hash/library-1.pom"), b"unscoped").unwrap();
        let local = Repo::new("local", &format!("file://{}", dir.join("repo").display()));
        let mut repos = Repos::new(vec![Repo::new("google", GOOGLE), local, Repo::new("central", CENTRAL)],
            Net::new(true, vec![]), &dir.join("metadata"), Some(gradle), HashMap::new());
        write(&dir.join("repo/org/example/library/1/library-1.pom"), b"local").unwrap();
        write(&repos.kept(1, &id, "1", "none"), b"").unwrap();
        write(&repos.kept(2, &id, "1", "pom"), b"central").unwrap();
        assert_eq!(repos.find_pom(&id, "1").unwrap(), (b"central".to_vec(), 2));
        assert!(!repos.kept(0, &id, "1", "none").exists());

        // An earlier eligible file repository still wins over a later retained POM.
        fs::remove_file(repos.kept(1, &id, "1", "none")).unwrap();
        assert_eq!(repos.find_pom(&id, "1").unwrap(), (b"local".to_vec(), 1));
        for i in [1, 2] { repos.list[i].not.push("org.example".into()); }
        assert_eq!(repos.find_pom(&id, "1").unwrap(), (b"unscoped".to_vec(), ANYWHERE));
        write(&repos.kept(0, &id, "1", "none"), b"").unwrap();
        assert!(repos.find_pom(&id, "1").is_err());
        assert_eq!(repos.requests().0, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_looks_in_later_eligible_caches_without_gradle() {
        let dir = std::env::temp_dir().join(format!("tandoor-offline-{}", std::process::id()));
        let id = ("org.example".into(), "library".into());
        let mut repos = Repos::new(vec![Repo::new("google", GOOGLE), Repo::new("central", CENTRAL)],
            Net::new(true, vec![]), &dir, None, HashMap::new());
        write(&repos.kept(1, &id, "1", "pom"), b"cached").unwrap();
        assert_eq!(repos.find_pom(&id, "1").unwrap(), (b"cached".to_vec(), 1));
        assert!(!repos.kept(0, &id, "1", "none").exists());
        repos.list[1].not.push("org.example".into());
        assert!(repos.find_pom(&id, "1").unwrap_err().contains("may not use the network"));
        assert_eq!(repos.requests().0, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test] fn a_whole_project_from_a_folder() {
        let d = std::env::temp_dir().join(format!("tandoor-repo-{}", std::process::id())); let _ = fs::remove_dir_all(&d); let pom = |g: &str, n: &str, v: &str, deps: &str| write(&d.join("repo").join(g).join(n).join(v).join(format!("{n}-{v}.pom")), format!("<project><groupId>{g}</groupId><artifactId>{n}</artifactId><version>{v}</version><dependencies>{deps}</dependencies></project>").as_bytes()).unwrap();
        let dep = |g: &str, n: &str, v: &str| format!("<dependency><groupId>{g}</groupId><artifactId>{n}</artifactId><version>{v}</version></dependency>");
        pom("a", "a", "1", &(dep("b", "b", "1") + &dep("c", "c", "2"))); pom("b", "b", "1", &dep("c", "c", "1")); pom("b", "b", "2", ""); pom("c", "c", "2", &dep("b", "b", "2")); pom("c", "c", "1", &dep("d", "d", "1")); for (g, v) in [("a", "1"), ("b", "2"), ("c", "2")] { write(&d.join("repo").join(g).join(g).join(v).join(format!("{g}-{v}.jar")), g.as_bytes()).unwrap(); }
        let r = Repos::new(vec![Repo::new("empty", &format!("file://{}/none", d.display())), Repo::new("here", &format!("file://{}/repo", d.display()))], Net::new(false, vec![]), &d.join("meta"), None, HashMap::new()); let want = crate::choose::Request::jvm(crate::choose::Use::Runtime, 17);
        let root = |l: Vec<Dep>| Variant { name: "root".into(), attributes: vec![], capabilities: vec![], deps: l, files: Files::None, elsewhere: false, exclude: vec![] }; let dep = |g: &str, v: &str| Dep { group: g.into(), name: g.into(), version: Want::of(v), ..Default::default() }; let rules = Default::default();
        let go = |l: Vec<Dep>| r.run(4, || crate::graph::Graph::resolve((PROJECT.into(), ":x".into()), root(l), &r, &want, &rules));
        let l = go(vec![dep("a", "1")]).unwrap(); assert_eq!(l[1..].iter().map(|i| format!("{}:{}", i.id.1, i.version)).collect::<Vec<_>>(), ["a:1", "c:2", "b:2"]);
        let f = r.files(&l.iter().collect::<Vec<_>>(), &d.join("files")).unwrap(); assert_eq!(f[1][0].1, "a-1.jar"); assert_eq!(fs::read(d.join("files").join(&f[2][0].2).join("c-2.jar")).unwrap(), b"c");
        let mut only = dep("c", "1"); only.version = Want { strictly: "1".into(), ..Default::default() }; let e = go(vec![only, dep("a", "1")]).unwrap_err(); assert!(e[0].contains("d:1") && e[0].contains("not found"), "{e:?}");
        assert!(go(vec![dep("q", "1")]).unwrap_err()[0].contains("used by this module")); fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn single_slash_file_uri_normalizes_and_resolves_local_repo() {
        assert_eq!(normalize_file_uri("file:/path/to/repo"), "file:///path/to/repo");
        assert_eq!(normalize_file_uri("file:/path/to/repo/"), "file:///path/to/repo/");
        assert_eq!(normalize_file_uri("file:/"), "file:///");
        assert_eq!(normalize_file_uri("file:///path/to/repo"), "file:///path/to/repo");
        assert_eq!(normalize_file_uri("file://host/share/repo"), "file://host/share/repo");
        assert_eq!(normalize_file_uri("file://localhost/path/to/repo"), "file://localhost/path/to/repo");
        assert_eq!(normalize_file_uri("https://example.org/m2"), "https://example.org/m2");
        assert_eq!(normalize_file_uri("file:relative/repo"), "file:relative/repo");

        assert_eq!(Repo::new("a", "file:/tmp/repo").url, "file:///tmp/repo/");
        assert_eq!(Repo::new("a", "file:/tmp/repo/").url, "file:///tmp/repo/");
        assert_eq!(Repo::new("a", "file:/").url, "file:///");
        assert_eq!(Repo::new("a", "file:///tmp/repo").url, "file:///tmp/repo/");
        assert_eq!(Repo::new("a", "file://host/share/repo").url, "file://host/share/repo/");

        let d = std::env::temp_dir().join(format!("tandoor-single-slash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let repo_dir = d.join("repo");
        write(
            &repo_dir.join("org/example/demo/1.0/demo-1.0.pom"),
            b"<project><groupId>org.example</groupId><artifactId>demo</artifactId><version>1.0</version></project>",
        ).unwrap();
        write(&repo_dir.join("org/example/demo/1.0/demo-1.0.jar"), b"jar-bytes").unwrap();
        let single_slash = format!("file:{}", repo_dir.display());
        assert!(single_slash.starts_with("file:/") && !single_slash.starts_with("file://"));
        let repos = Repos::new(vec![Repo::new("local", &single_slash)], Net::new(true, vec![]), &d.join("meta"), None, HashMap::new());
        let id = ("org.example".into(), "demo".into());
        let comp = repos.component(&id, "1.0").unwrap();
        assert_eq!(comp.from, 0);
        let f = File { name: "demo-1.0.jar".into(), url: "demo-1.0.jar".into(), kind: "jar".into(), sha256: None, or_jar: false, may_miss: false };
        let kept = repos.fetch(&id, "1.0", 0, &f, &d.join("files")).unwrap().unwrap();
        assert_eq!(kept.sum, sha256(b"jar-bytes"));
        fs::remove_dir_all(&d).unwrap();
    }
}
