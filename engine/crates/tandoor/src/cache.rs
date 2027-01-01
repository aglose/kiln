//! Results of whole steps, found again by what went into them: on this machine, and optionally on a server.
//!
//! An action is one execution of a step. Its key is the SHA-256 of everything that decides its output, with no folder
//! of this machine in it. `ac/` holds one manifest per key, `cas/` the bytes, named by their SHA-256. A manifest starts
//! with its own checksum and lists that of every file, so nothing damaged gets into `.tandoor`: it is thrown away and the
//! step runs. The cache may cost time, but it must never fail a build or change what one writes.
//!
//! See `engine/CACHE.md`.
use crate::{
    engine::{Engine, Res, Ver},
    files::{self, err, remove, unique},
    server::Out,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, SystemTime},
};
use ureq::{
    http::{HeaderValue, StatusCode, Uri},
    tls::{RootCerts, TlsConfig},
    Agent,
};

/// Part of every key. Changes when the same key would have to mean something else.
const SCHEMA: &str = "tandoor-action-1";
const MAX_MANIFEST: u64 = 32 << 20;
/// A larger result is not kept: it is held in memory while it is checked.
const MAX_BLOB: u64 = 512 << 20;
/// What a step says when it did not have to run.
pub const RESTORED: &str = "restored from the action cache";

fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn is_digest(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// --- keys

/// Collects what decides the output of an action. Every part is written with its length, so no two lists look alike.
#[derive(Clone)]
pub struct Key {
    kind: &'static str,
    hash: Sha256,
}
impl Key {
    fn text(&mut self, t: &str) {
        self.hash.update((t.len() as u64).to_le_bytes());
        self.hash.update(t);
    }
    /// The order counts. Whoever adds things without an order sorts them first.
    pub fn add<T: AsRef<str>>(&mut self, name: &str, values: impl IntoIterator<Item = T>) {
        let values: Vec<T> = values.into_iter().collect();
        self.text(name);
        self.hash.update((values.len() as u64).to_le_bytes());
        for v in &values {
            self.text(v.as_ref());
        }
    }
    pub fn with_snapshots<'a>(mut self, names: impl IntoIterator<Item = &'a str>) -> Action {
        self.add("snapshots", names);
        self.done()
    }
    fn latest(mut self) -> Action {
        self.kind = "latest";
        self.add("kind", ["latest"]);
        self.done()
    }
    pub fn done(self) -> Action {
        Action { kind: self.kind, key: format!("{:x}", self.hash.finalize()) }
    }
}
#[derive(Clone, Debug)]
pub struct Action {
    pub kind: &'static str,
    pub key: String,
}

// --- one entry

/// What a step left: files by their path below its folder, folders that must exist even when empty, and its warnings.
#[derive(Default, Debug, PartialEq, Clone)]
pub struct Output {
    pub files: Vec<(String, Vec<u8>)>,
    pub dirs: Vec<String>,
    pub notes: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    key: String,
    /// Path, size and SHA-256, in the order of the bytes in the blob.
    files: Vec<(String, u64, String)>,
    #[serde(default)]
    dirs: Vec<String>,
    #[serde(default)]
    notes: Vec<String>,
}
/// The second line of a manifest. `status` and `gc` read no further.
#[derive(Debug, PartialEq)]
struct Head {
    kind: String,
    blob: String,
    size: u64,
}

/// Only names below a folder: a manifest must not be able to write anywhere else.
fn plain(p: &str) -> bool {
    !p.is_empty()
        && !p.contains(['\0', '\\'])
        && Path::new(p).components().all(|c| matches!(c, Component::Normal(_)))
        && !p.split('/').any(|x| x.is_empty() || x == ".")
}

/// The manifest and the blob of a result.
fn encode(action: &Action, out: &Output) -> Res<(Vec<u8>, Vec<u8>)> {
    let mut blob = Vec::with_capacity(out.files.iter().map(|f| f.1.len()).sum());
    let mut files = vec![];
    for (path, data) in &out.files {
        files.push((path.clone(), data.len() as u64, digest(data)));
        blob.extend_from_slice(data);
    }
    let m = Manifest { key: action.key.clone(), files, dirs: out.dirs.clone(), notes: out.notes.clone() };
    let mut body = format!("{} {} {}\n", action.kind, digest(&blob), blob.len()).into_bytes();
    body.extend(serde_json::to_vec(&m).map_err(|e| e.to_string())?);
    let mut all = format!("{}\n", digest(&body)).into_bytes();
    all.extend(body);
    Ok((all, blob))
}
fn head(line: &str) -> Option<Head> {
    let [kind, blob, size] = line.split(' ').collect::<Vec<_>>()[..] else { return None };
    let known = !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    (known && is_digest(blob)).then_some(())?;
    Some(Head { kind: kind.into(), blob: blob.into(), size: size.parse().ok()? })
}
/// A manifest that is whole, belongs to this key and names only files that may be there.
fn decode(bytes: &[u8], key: &str) -> Option<(Head, Manifest)> {
    let (sum, body) = bytes.split_at_checked(65)?;
    (sum[64] == b'\n' && sum[..64] == *digest(body).as_bytes()).then_some(())?;
    let line = body.iter().position(|b| *b == b'\n')?;
    let head = head(std::str::from_utf8(&body[..line]).ok()?)?;
    let m: Manifest = serde_json::from_slice(&body[line + 1..]).ok()?;
    let mut seen = BTreeSet::new();
    let size = m.files.iter().try_fold(0u64, |n, f| n.checked_add(f.1))?;
    let good = m.key == key
        && size == head.size
        && size <= MAX_BLOB
        && m.dirs.iter().all(|d| plain(d))
        && m.files.iter().all(|f| plain(&f.0) && is_digest(&f.2) && seen.insert(f.0.as_str()));
    good.then_some((head, m))
}
/// A verified blob and the byte slices of its files, without copying every file into a second `Vec<u8>`.
struct Verified {
    blob: Vec<u8>,
    files: Vec<(String, std::ops::Range<usize>)>,
    dirs: Vec<String>,
    notes: Vec<String>,
}
impl Verified {
    // The bridge runs inside our compiler process. Accept only the selected
    // top-level classes and their nested classes, compiled with --release 17.
    fn worker_classes(&self, sources: &[PathBuf]) -> bool {
        let mut expected = BTreeSet::new();
        for source in sources {
            let Some(name) = source.file_stem().and_then(|s| s.to_str()) else { return false };
            expected.insert(match name { "Calls23" | "Calls24" => "Calls", _ => name });
        }
        self.notes.is_empty() && self.dirs == ["tandoor"] && expected.contains("Worker")
            && expected.iter().all(|name| self.file(&format!("tandoor/{name}.class")).is_some())
            && self.files.iter().all(|(name, range)| {
                let Some(class) = name.strip_prefix("tandoor/").and_then(|s| s.strip_suffix(".class")) else { return false };
                class.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
                    && expected.contains(class.split('$').next().unwrap())
                    && self.blob[range.clone()].starts_with(b"\xca\xfe\xba\xbe\0\0\0\x3d")
            })
    }
    fn file(&self, name: &str) -> Option<&[u8]> {
        let (_, range) = self.files.iter().find(|(p, _)| p == name)?;
        Some(&self.blob[range.clone()])
    }
    fn into_output(self) -> Output {
        let files = self.files.into_iter().map(|(p, r)| (p, self.blob[r].to_vec())).collect();
        Output { files, dirs: self.dirs, notes: self.notes }
    }
    fn matches(&self, out: &Output) -> bool {
        self.dirs == out.dirs
            && self.files.len() == out.files.len()
            && self.files.iter().zip(&out.files).all(|((p, r), (op, od))| p == op && &self.blob[r.clone()] == od.as_slice())
    }
}
/// Checks a blob against its manifest without cloning every entry.
fn verify(head: &Head, m: Manifest, blob: Vec<u8>) -> Option<Verified> {
    (blob.len() as u64 == head.size && digest(&blob) == head.blob).then_some(())?;
    let mut at: usize = 0;
    let mut files = Vec::with_capacity(m.files.len());
    for (path, size, sum) in m.files {
        let end = at.checked_add(size as usize)?;
        let data = blob.get(at..end)?;
        (digest(data) == sum).then_some(())?;
        files.push((path, at..end));
        at = end;
    }
    Some(Verified { blob, files, dirs: m.dirs, notes: m.notes })
}

// --- on this machine

pub struct Cas {
    dir: PathBuf,
}
enum Found {
    Hit(Verified),
    Miss,
    /// It was there and has been removed.
    Damaged,
}
/// What `status` and `gc` know of one entry.
struct Entry {
    key: String,
    size: u64,
    used: SystemTime,
    head: Head,
}
#[derive(Default)]
struct Scan {
    entries: Vec<Entry>,
    blobs: BTreeMap<String, u64>,
    /// Left by a process that died, blobs without a manifest, manifests that are no manifests.
    rest: Vec<(PathBuf, u64)>,
}
impl Scan {
    fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum::<u64>()
            + self.blobs.values().sum::<u64>()
            + self.rest.iter().map(|r| r.1).sum::<u64>()
    }
}
#[derive(Default, Debug, PartialEq)]
pub struct Trimmed {
    pub before: u64,
    pub after: u64,
    pub evicted: usize,
    pub entries: usize,
}

fn read_limited(p: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut b = vec![];
    fs::File::open(p)?.take(limit + 1).read_to_end(&mut b)?;
    if b.len() as u64 > limit {
        return Err(io::Error::other("larger than a cache entry may be"));
    }
    Ok(b)
}

impl Cas {
    pub fn new(store: &Path) -> Cas {
        Cas { dir: store.join("actions") }
    }
    fn manifest(&self, key: &str) -> PathBuf {
        self.dir.join("ac").join(&key[..2]).join(key)
    }
    fn blob(&self, sum: &str) -> PathBuf {
        self.dir.join("cas").join(&sum[..2]).join(sum)
    }
    fn lock(&self) -> Res<fs::File> {
        fs::create_dir_all(&self.dir).map_err(err(&self.dir))?;
        let f = self.dir.join("lock");
        fs::File::options().create(true).truncate(false).write(true).open(&f).map_err(err(&f))
    }
    /// Held while something is read or written, so that `gc`, which locks alone, never sees half of it.
    fn shared(&self) -> Res<fs::File> {
        let f = self.lock()?;
        f.lock_shared().map_err(err(&self.dir))?;
        Ok(f)
    }
    fn write(&self, to: &Path, data: &[u8]) -> Res {
        let tmp = self.dir.join("tmp").join(unique());
        for d in [tmp.parent(), to.parent()].into_iter().flatten() {
            fs::create_dir_all(d).map_err(err(d))?;
        }
        fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, to)).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            err(to)(e)
        })
    }
    /// The bytes first: a manifest never names something that is not there.
    fn put(&self, key: &str, manifest: &[u8], sum: &str, blob: &[u8]) -> Res {
        let _lock = self.shared()?;
        self.write(&self.blob(sum), blob)?;
        self.write(&self.manifest(key), manifest)
    }
    /// The two files of an entry, both checked without duplicating file payloads in memory.
    fn read(&self, key: &str) -> Result<(Vec<u8>, Verified), Found> {
        let _lock = self.shared().map_err(|_| Found::Miss)?;
        let at = self.manifest(key);
        let raw = match read_limited(&at, MAX_MANIFEST) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Found::Miss),
            Err(_) => vec![],
        };
        let mut blob_at = None;
        let whole = decode(&raw, key).and_then(|(head, m)| {
            let from = blob_at.insert(self.blob(&head.blob));
            let blob = read_limited(from, MAX_BLOB).ok()?;
            verify(&head, m, blob)
        });
        let Some(out) = whole else {
            for f in [Some(at), blob_at].into_iter().flatten() {
                let _ = remove(&f);
            }
            return Err(Found::Damaged);
        };
        // Eviction goes by these times, because many file systems do not note when a file was read.
        for f in [Some(at), blob_at].into_iter().flatten() {
            let _ = fs::File::options().write(true).open(f).and_then(|f| f.set_modified(SystemTime::now()));
        }
        Ok((raw, out))
    }
    fn get(&self, key: &str) -> Found {
        self.read(key).map_or_else(|f| f, |r| Found::Hit(r.1))
    }

    fn scan(&self) -> Scan {
        let mut scan = Scan::default();
        let list = |d: &str| files::list_all(&self.dir.join(d)).into_iter().filter_map(|p| fs::symlink_metadata(&p).ok().map(|m| (p, m)));
        let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        for (p, m) in list("ac") {
            let key = name(&p);
            let mut b = vec![];
            let _ = fs::File::open(&p).and_then(|f| f.take(256).read_to_end(&mut b));
            let line = b.get(65..).and_then(|b| b.split(|b| *b == b'\n').next()).and_then(|l| std::str::from_utf8(l).ok());
            match line.and_then(head).filter(|_| is_digest(&key) && p == self.manifest(&key)) {
                Some(head) => scan.entries.push(Entry { key, size: m.len(), used: m.modified().unwrap_or(SystemTime::UNIX_EPOCH), head }),
                None => scan.rest.push((p, m.len())),
            }
        }
        let wanted: BTreeSet<&str> = scan.entries.iter().map(|e| e.head.blob.as_str()).collect();
        for (p, m) in list("cas") {
            let sum = name(&p);
            if wanted.contains(sum.as_str()) && p == self.blob(&sum) {
                scan.blobs.insert(sum, m.len());
            } else {
                scan.rest.push((p, m.len()));
            }
        }
        scan.rest.extend(list("tmp").map(|(p, m)| (p, m.len())));
        // The least recently used first; the key only makes the order certain.
        scan.entries.sort_by(|a, b| (a.used, &a.key).cmp(&(b.used, &b.key)));
        scan
    }
    /// Removes what no entry needs and then, until the rest fits, what was not used for the longest time.
    pub fn trim(&self, max: Option<u64>) -> Res<Trimmed> {
        if !self.dir.is_dir() {
            return Ok(Trimmed::default());
        }
        let lock = self.lock()?;
        lock.lock().map_err(err(&self.dir))?;
        let scan = self.scan();
        let before = scan.bytes();
        let mut now = before;
        for (p, size) in &scan.rest {
            remove(p)?;
            now -= size;
        }
        let mut uses: HashMap<&str, usize> = HashMap::new();
        for e in &scan.entries {
            *uses.entry(&e.head.blob).or_default() += 1;
        }
        let mut evicted = 0;
        for e in &scan.entries {
            // An entry whose bytes are gone is no use to anybody.
            let whole = scan.blobs.contains_key(&e.head.blob);
            if whole && max.is_none_or(|m| now <= m) {
                continue;
            }
            // The manifest first, for the same reason as in `put`.
            remove(&self.manifest(&e.key))?;
            now -= e.size;
            evicted += 1;
            let left = uses.get_mut(e.head.blob.as_str()).unwrap();
            *left -= 1;
            if *left == 0 && whole {
                remove(&self.blob(&e.head.blob))?;
                now -= scan.blobs[&e.head.blob];
            }
        }
        Ok(Trimmed { before, after: now, evicted, entries: scan.entries.len() - evicted })
    }
}

// --- on a server

const SECRETS: [&str; 3] = ["TANDOOR_REMOTE_CACHE_TOKEN", "TANDOOR_REMOTE_CACHE_USER", "TANDOOR_REMOTE_CACHE_PASSWORD"];
static TAKEN: OnceLock<[Option<OsString>; 3]> = OnceLock::new();

/// Takes the credentials out of the environment before anything else starts: no compiler, code generator or tool that
/// Tandoor runs inherits them, and no build file can read them.
pub fn take_secrets() {
    let _ = TAKEN.set(SECRETS.map(|n| std::env::var_os(n).filter(|v| !v.is_empty())));
    for n in SECRETS {
        // SAFETY: `main` calls this first, while there is only one thread.
        unsafe { std::env::remove_var(n) };
    }
}
/// For Tandoor's own server, the only process that gets them.
pub fn secrets() -> impl Iterator<Item = (&'static str, &'static OsString)> {
    SECRETS.into_iter().zip(TAKEN.get().into_iter().flatten()).filter_map(|(n, v)| Some((n, v.as_ref()?)))
}
fn var(name: &str) -> Res<Option<String>> {
    let v = match SECRETS.iter().position(|n| *n == name) {
        Some(i) => TAKEN.get().map_or_else(|| std::env::var_os(name), |t| t[i].clone()),
        None => std::env::var_os(name),
    };
    match v.filter(|v| !v.is_empty()).map(OsString::into_string) {
        None => Ok(None),
        Some(Ok(v)) if !v.chars().any(char::is_control) => Ok(Some(v)),
        Some(_) => Err(format!("{name} must be one line of UTF-8")),
    }
}
fn switch(name: &str) -> Res<bool> {
    Ok(match var(name)?.as_deref() {
        None | Some("0" | "false" | "off") => false,
        Some("1" | "true" | "on") => true,
        _ => return Err(format!("{name} must be 1 or 0")),
    })
}
fn max_bytes() -> Res<Option<u64>> {
    let name = "TANDOOR_CACHE_MAX_BYTES";
    var(name)?.map(|v| v.parse().map_err(|_| format!("{name} must be a number of bytes"))).transpose()
}

struct Remote {
    url: String,
    agent: Agent,
    auth: Option<HeaderValue>,
    write: bool,
    /// Set after the first failure: a server that does not answer costs a build one timeout, not one per step.
    down: AtomicBool,
}
/// Never quotes the address: somebody may have tried to put a password into it.
fn address(raw: &str) -> Res<String> {
    let invalid = "TANDOOR_REMOTE_CACHE_URL must be an https address without credentials, query or fragment; put a login into TANDOOR_REMOTE_CACHE_TOKEN, or into TANDOOR_REMOTE_CACHE_USER and TANDOOR_REMOTE_CACHE_PASSWORD";
    if raw.contains(['@', '?', '#', '\\']) || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid.into());
    }
    let uri: Uri = raw.parse().map_err(|_| invalid)?;
    let authority = uri.authority().ok_or(invalid)?;
    let host = authority.host();
    if host.is_empty() || (authority.as_str() != host && authority.port_u16().is_none()) {
        return Err(invalid.into());
    }
    let url = raw.trim_end_matches('/');
    match uri.scheme_str() {
        Some("https") => Ok(url.into()),
        // Not left to the resolver, which may say something else.
        Some("http") if host.eq_ignore_ascii_case("localhost") => Ok(url.replacen(host, "127.0.0.1", 1)),
        Some("http") if host == "127.0.0.1" || host == "[::1]" => Ok(url.into()),
        Some("http") => Err("TANDOOR_REMOTE_CACHE_URL must use https; http is only for a server on this machine".into()),
        _ => Err(invalid.into()),
    }
}
fn login() -> Res<Option<HeaderValue>> {
    let [token, user, password] = SECRETS.map(var);
    let text = match (token?, user?, password?) {
        (None, None, None) => return Ok(None),
        (Some(t), None, None) if t.bytes().all(|b| b.is_ascii_graphic()) => format!("Bearer {t}"),
        (Some(_), None, None) => return Err("TANDOOR_REMOTE_CACHE_TOKEN must be ASCII without spaces".into()),
        (None, Some(u), Some(_)) if u.contains(':') => return Err("TANDOOR_REMOTE_CACHE_USER cannot contain ':'".into()),
        (None, Some(u), Some(p)) => format!("Basic {}", tandoor_resolve::net::base64(format!("{u}:{p}").as_bytes())),
        _ => return Err("set either TANDOOR_REMOTE_CACHE_TOKEN, or both TANDOOR_REMOTE_CACHE_USER and TANDOOR_REMOTE_CACHE_PASSWORD".into()),
    };
    let mut v = HeaderValue::from_str(&text).map_err(|_| "the credentials of the remote action cache are not valid in a header")?;
    v.set_sensitive(true);
    Ok(Some(v))
}
impl Remote {
    fn open() -> Res<Option<Remote>> {
        let Some(raw) = var("TANDOOR_REMOTE_CACHE_URL")? else { return Ok(None) };
        let url = address(&raw)?;
        let (auth, write) = (login()?, switch("TANDOOR_REMOTE_CACHE_WRITE")?);
        // Redirects are never followed: they could carry the login, or the choice of what is downloaded, somewhere else.
        let mut c = Agent::config_builder()
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(10)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .timeout_send_body(Some(Duration::from_secs(120)))
            .user_agent("tandoor");
        if url.starts_with("http://") {
            // A proxy would take what is only allowed on this machine off it.
            c = c.proxy(None);
        }
        Ok(Some(Remote { url, agent: c.build().into(), auth, write, down: AtomicBool::new(false) }))
    }
    /// What went wrong, without anything the server said: it might repeat the login.
    fn reason(e: &ureq::Error) -> &'static str {
        match e {
            ureq::Error::Timeout(_) => "the server did not answer in time",
            ureq::Error::HostNotFound => "its host was not found",
            ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "the TLS connection failed",
            _ => "the connection failed",
        }
    }
    fn status(s: StatusCode) -> String {
        match s.as_u16() {
            401 | 403 => format!("HTTP {}, the server refuses the credentials", s.as_u16()),
            n if s.is_redirection() => format!("HTTP {n}, redirects are not followed"),
            n => format!("HTTP {n}"),
        }
    }
    /// `None`: the server does not have it.
    fn get(&self, what: &str, limit: u64) -> Res<Option<Vec<u8>>> {
        let mut q = self.agent.get(format!("{}/{what}", self.url));
        if let Some(a) = &self.auth {
            q = q.header("Authorization", a.clone());
        }
        let mut r = q.call().map_err(|e| Self::reason(&e))?;
        match r.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND | StatusCode::GONE => return Ok(None),
            s => return Err(Self::status(s)),
        }
        let mut b = vec![];
        r.body_mut().as_reader().take(limit + 1).read_to_end(&mut b).map_err(|_| "the answer broke off")?;
        Ok(Some(b))
    }
    fn put(&self, what: &str, data: &[u8]) -> Res {
        let mut q = self.agent.put(format!("{}/{what}", self.url)).header("Content-Type", "application/octet-stream");
        if let Some(a) = &self.auth {
            q = q.header("Authorization", a.clone());
        }
        let s = q.send(data).map_err(|e| Self::reason(&e))?.status();
        if s.is_success() { Ok(()) } else { Err(Self::status(s)) }
    }
    /// Both parts of an entry as they came. Whether they are any good is for the caller to find out.
    fn entry(&self, cas: &Cas, key: &str) -> Res<Option<(Vec<u8>, Vec<u8>)>> {
        let Some(m) = self.get(&format!("ac/{key}"), MAX_MANIFEST)? else { return Ok(None) };
        let Some((head, _)) = decode(&m, key) else { return Ok(Some((m, vec![]))) };
        // Another action may have had the same result.
        if let Ok(b) = read_limited(&cas.blob(&head.blob), head.size) {
            if digest(&b) == head.blob {
                return Ok(Some((m, b)));
            }
        }
        Ok(self.get(&format!("cas/{}", head.blob), head.size)?.map(|b| (m, b)))
    }
}

// --- one build

/// The caches as the engine uses them.
pub struct Actions {
    pub cas: Cas,
    /// Stands for this very program: whoever changes Tandoor changes what its steps write.
    program: String,
    jdk: OnceLock<Option<String>>,
    now: Mutex<Settings>,
    /// Made here and not yet on the server.
    pending: Mutex<BTreeSet<String>>,
}
/// Before a build has said whether it may use the network, everything is off.
#[derive(Default, Clone)]
struct Settings {
    on: bool,
    max: Option<u64>,
    remote: Option<Arc<Remote>>,
}
impl Actions {
    pub fn new(store: &Path, program: String) -> Actions {
        Actions { cas: Cas::new(store), program, jdk: OnceLock::new(), now: Default::default(), pending: Default::default() }
    }
    /// A build begins. With `offline` the server is not even known to it.
    pub fn begin(&self, offline: bool) -> Res {
        let on = match var("TANDOOR_CACHE")?.as_deref() {
            None | Some("1" | "true" | "on") => true,
            Some("0" | "false" | "off") => false,
            _ => return Err("TANDOOR_CACHE must be on or off".into()),
        };
        let remote = if on && !offline { Remote::open()?.map(Arc::new) } else { None };
        self.pending.lock().unwrap().clear();
        *self.now.lock().unwrap() = Settings { on, max: max_bytes()?, remote };
        Ok(())
    }
    fn settings(&self) -> Settings {
        self.now.lock().unwrap().clone()
    }
    fn server(&self) -> Option<Arc<Remote>> {
        self.settings().remote.filter(|r| !r.down.load(Ordering::Relaxed))
    }
    /// What an earlier execution of this action left, here or on the server.
    fn find(&self, step: &str, a: &Action, note: &dyn Fn(String)) -> Option<Verified> {
        match self.cas.get(&a.key) {
            Found::Hit(o) => return Some(o),
            Found::Miss => {}
            Found::Damaged => note(format!("removed a damaged action cache entry of {step}")),
        }
        let r = self.server()?;
        let (m, blob) = match r.entry(&self.cas, &a.key) {
            Ok(x) => x?,
            Err(e) => {
                if !r.down.swap(true, Ordering::Relaxed) {
                    note(format!("the remote action cache is not used in this build: {e}"));
                }
                return None;
            }
        };
        let good = decode(&m, &a.key).and_then(|(head, list)| {
            let sum = head.blob.clone();
            Some((sum, verify(&head, list, blob)?))
        });
        let Some((sum, out)) = good else {
            note(format!("the remote action cache has damaged data for {step}, which was not used"));
            return None;
        };
        if let Err(e) = self.cas.put(&a.key, &m, &sum, &out.blob) {
            note(format!("cannot write the action cache: {e}"));
        }
        Some(out)
    }
    /// Keeps the newest value of an entry that is only a hint where to look, never a result.
    fn point(&self, a: &Action, out: &Output, note: &dyn Fn(String)) {
        match encode(a, out).and_then(|(m, blob)| self.cas.put(&a.key, &m, &digest(&blob), &blob)) {
            Ok(()) if self.server().is_some_and(|r| r.write) => {
                self.pending.lock().unwrap().insert(a.key.clone());
            }
            Ok(()) => {}
            Err(e) => note(format!("cannot write the action cache: {e}")),
        }
    }
    fn save(&self, step: &str, a: &Action, out: &Output, note: &dyn Fn(String)) {
        if out.files.iter().map(|f| f.1.len() as u64).sum::<u64>() > MAX_BLOB {
            return;
        }
        let kept = encode(a, out).and_then(|(m, blob)| {
            // Somebody else did the same at the same time. If the result is another one, neither may be reused.
            if let Found::Hit(old) = self.cas.get(&a.key) {
                if !old.matches(out) {
                    remove(&self.cas.manifest(&a.key))?;
                    note(format!("{step} gave two different results for the same input, so the action cache does not keep it"));
                    return Ok(false);
                }
                return Ok(true);
            }
            self.cas.put(&a.key, &m, &digest(&blob), &blob).map(|()| true)
        });
        match kept {
            Ok(true) if self.server().is_some_and(|r| r.write) => {
                self.pending.lock().unwrap().insert(a.key.clone());
            }
            Ok(_) => {}
            Err(e) => note(format!("cannot write the action cache: {e}")),
        }
    }
    /// The steps are done: sends what is new to the server, then makes room.
    pub fn finish(&self, threads: usize, note: &(dyn Fn(String) + Sync)) {
        let keys: Vec<String> = std::mem::take(&mut *self.pending.lock().unwrap()).into_iter().collect();
        if let Some(r) = self.server().filter(|r| r.write) {
            let _ = tandoor_android::par_map(&keys, threads.clamp(1, 8), |key| {
                if r.down.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let Ok((m, out)) = self.cas.read(key) else { return Ok(()) };
                let sent = r.put(&format!("cas/{}", digest(&out.blob)), &out.blob).and_then(|()| r.put(&format!("ac/{key}"), &m));
                if let Err(e) = sent {
                    if !r.down.swap(true, Ordering::Relaxed) {
                        note(format!("cannot write to the remote action cache: {e}"));
                    }
                }
                Ok(())
            });
        }
        if let Settings { on: true, max: Some(max), .. } = self.settings() {
            if let Err(e) = self.cas.trim(Some(max)) {
                note(format!("cannot trim the action cache: {e}"));
            }
        }
    }
}

// --- the steps

/// The file with the names that a Kotlin module looked up. It lists sources by their whole path.
const NAMES: &str = "names";
// Virtual entries in a compile action. Never interpret cached filenames as
// destinations of shared metadata. Match the engine's content addresses.
const SNAPSHOT: &str = "kotlin.snapshot";
const CLASSES: &str = "tandoor.classes";
const LATEST: &str = "latest.json";
fn snapshot_name(bytes: &[u8]) -> String {
    format!("{}.snap", &digest(bytes)[..32])
}

/// Never use a path from the cache. Only a snapshot's content address is valid.
fn snapshot_list(bytes: &[u8], count: usize) -> Option<Vec<&str>> {
    let names: Vec<&str> = serde_json::from_slice(bytes).ok()?;
    let valid = |name: &&str| name.strip_suffix(".snap").is_some_and(|id| {
        id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    (names.len() == count && names.iter().all(valid)).then_some(names)
}

/// A file truncated on a row boundary still parses. Require one known row
/// per Kotlin source, with no duplicates or rows from another compilation.
fn lookups(bytes: &[u8], mut sources: BTreeSet<String>) -> Option<crate::reach::Names> {
    let mut tracked = false;
    rows(bytes, |name, n, _| {
        tracked |= n > 0;
        (n >= 0 && sources.remove(name)).then_some(())
    })?;
    if !tracked || sources.iter().any(|s| s.ends_with(".kt")) { return None; }
    crate::reach::Names::read(bytes).ok()
}

pub struct Restored {
    pub dex_warnings: Option<Box<crate::dex_warnings::Metadata>>,
    pub snapshot: Option<String>,
    /// `(Ver.all, Ver.classes)` when the compiler class index was restored alongside the class tree.
    pub classes: Option<(String, String)>,
}
fn rows(b: &[u8], mut visit: impl FnMut(&str, i32, &[u8]) -> Option<()>) -> Option<()> {
    let mut i = 0;
    while i < b.len() {
        let l = u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize;
        let name = std::str::from_utf8(b.get(i + 2..i + 2 + l)?).ok()?;
        i += 2 + l;
        let n = i32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?);
        let end = i + 4 + 8 * n.max(0) as usize;
        visit(name, n, b.get(i..end)?)?;
        i = end;
    }
    Some(())
}
fn rename(b: &[u8], to: impl Fn(&str) -> Option<String>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    rows(b, |old, _, data| {
        let name = to(old)?;
        out.extend(u16::try_from(name.len()).ok()?.to_be_bytes());
        out.extend(name.as_bytes());
        out.extend(data);
        Some(())
    })?;
    Some(out)
}

impl Engine {
    fn note(&self, t: String) {
        self.notes.lock().unwrap().insert(t);
    }
    /// The folders whose place says nothing, the innermost first, and what stands for them.
    fn places(&self) -> Vec<(String, &'static str)> {
        let mut l: Vec<(PathBuf, &str)> = vec![
            (self.dir.clone(), "tandoor-out:"),
            (self.p.root.clone(), "tandoor-root:"),
            (self.store.dir.clone(), "tandoor-store:"),
            (self.store.gradle.clone(), "tandoor-gradle:"),
            (self.java.clone(), "tandoor-java:"),
        ];
        l.sort_by_key(|x| std::cmp::Reverse(x.0.as_os_str().len()));
        l.into_iter().map(|(p, n)| (p.to_string_lossy().into_owned(), n)).collect()
    }
    pub(crate) fn anywhere(&self, text: &str) -> String {
        let mut t = text.to_string();
        for (p, name) in self.places() {
            if t == p {
                return name.into();
            }
            t = t.replace(&format!("{p}/"), &format!("{name}/"));
        }
        t
    }
    /// The same text on every machine. `None`: it names a folder that Tandoor cannot name in this way.
    pub fn portable(&self, text: &str) -> Option<String> {
        let t = self.anywhere(text);
        let rest = ["tandoor-out:/", "tandoor-root:/", "tandoor-store:/", "tandoor-gradle:/", "tandoor-java:/"].iter().fold(t.clone(), |t, n| t.replace(n, "."));
        let foreign = rest.starts_with('/') || rest.as_bytes().windows(2).any(|w| w[1] == b'/' && matches!(w[0], b'=' | b':' | b',' | b';' | b' '));
        (!foreign).then_some(t)
    }
    /// What aapt2 calls a resource file, so that its output does not say where the project is.
    pub fn resource_name(&self, p: &Path) -> Option<String> {
        self.portable(&p.to_string_lossy())
    }
    /// Turns the names of [`Engine::portable`] in a message back into files that somebody can open.
    pub fn local(&self, mut text: String) -> String {
        for (p, name) in self.places() {
            text = text.replace(&format!("{name}/"), &format!("{p}/"));
        }
        text
    }

    /// An action of Tandoor itself or of a program that Tandoor starts. `None`: the cache is off.
    pub fn action(&self, kind: &'static str) -> Option<Key> {
        self.actions.settings().on.then_some(())?;
        let mut k = Key { kind, hash: Sha256::new() };
        k.add(SCHEMA, [kind, &self.actions.program, std::env::consts::OS, std::env::consts::ARCH]);
        Some(k)
    }
    /// An action of the compilers, which also depend on the JDK they run in and whose classes they may see.
    pub fn jvm_action(&self, kind: &'static str) -> Option<Key> {
        let mut k = self.action(kind)?;
        let jdk = self.actions.jdk.get_or_init(|| {
            let parts = ["release", "lib/modules"].map(|f| self.hashes.of(&self.java.join(f)));
            let [Ok(a), Ok(b)] = parts else { return None };
            Some(format!("{} {}", a.to_hex(), b.to_hex()))
        });
        k.add("java", [jdk.as_deref()?, &std::env::var("TANDOOR_JAVA_OPTIONS").unwrap_or_default()]);
        Some(k)
    }
    /// A trusted CI seed may contain the javac output of our embedded sources.
    /// Never fetch or publish executable worker classes through the HTTP cache.
    pub(crate) fn worker_action(&self, tools: &[&str]) -> Option<Action> {
        if self.v.build_type != "debug" || crate::server::STAYS.load(Ordering::Relaxed)
            || !self.p.module(&self.app).is_some_and(|app| self.debuggable(app) && self.minified(app) == Ok(false))
            || self.actions.settings().remote.is_some()
            || ["JDK_JAVAC_OPTIONS", "JDK_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS"]
                .iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())) { return None; }
        let mut k = self.jvm_action("worker")?;
        for name in ["bin/javac", "lib/ct.sym"] {
            k.add(name, [self.hashes.of(&self.java.join(name)).ok()?.to_hex().as_str()]);
        }
        for name in ["LANG", "LC_ALL", "LC_CTYPE"] {
            if let Some(value) = std::env::var_os(name) { k.add(name, [value.to_str()?]); }
        }
        // Tool roles and coordinates select which embedded sources get compiled.
        // Preserve the order and actual bytes of the complete javac classpath.
        for tool in tools {
            k.add("tool", [*tool]);
            k.add("parts", self.lock.parts(tool));
            for jar in self.tool(tool).ok()? {
                if jar.to_str()?.contains(':') { return None; }
                k.add("input", [jar.file_name()?.to_str()?, self.hashes.of(&jar).ok()?.to_hex().as_str()]);
            }
        }
        Some(k.done())
    }

    pub(crate) fn recall_worker(&self, action: &Action, at: &Path, sources: &[PathBuf]) -> Res<bool> {
        match self.actions.cas.get(&action.key) {
            Found::Hit(out) if out.worker_classes(sources) =>
                Ok(self.restore("Java worker", action, out, at, &["tandoor"])?.is_some()),
            Found::Miss => Ok(false),
            _ => {
                self.note("ignored a damaged action cache entry of Java worker".into());
                Ok(false)
            }
        }
    }
    /// Files in the order in which the compiler gets them, with the hash of each. `None`: one lies outside the project.
    pub fn add_files<'a>(&self, k: &mut Key, name: &str, l: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<()> {
        let mut all = vec![];
        for (path, hash) in l {
            all.extend([self.portable(path)?, hash.to_string()]);
        }
        k.add(name, all);
        Some(())
    }

    /// Puts what an earlier execution wrote into `outs` below `at`. None: the step has to run. Without `outs` the folder
    /// `at` is new and belongs to the step alone, whatever its files are called.
    pub fn recall(&self, step: &str, a: Option<&Action>, at: &Path, outs: &[&str]) -> Res<Option<Restored>> {
        let Some(a) = a else { return Ok(None) };
        let Some(out) = self.actions.find(step, a, &|n| self.note(n)) else { return Ok(None) };
        self.restore(step, a, out, at, outs)
    }
    fn restore(&self, step: &str, a: &Action, mut out: Verified, at: &Path, outs: &[&str]) -> Res<Option<Restored>> {
        let (snapshot_range, classes_range) = if matches!(a.kind, "kotlin" | "javac") {
            let snap = out.files.iter().position(|(name, _)| name == SNAPSHOT).map(|i| out.files.swap_remove(i).1);
            let cls = out.files.iter().position(|(name, _)| name == CLASSES).map(|i| out.files.swap_remove(i).1);
            (snap, cls)
        } else { (None, None) };
        let mine = |p: &str| outs.is_empty() || outs.iter().any(|o| p.strip_prefix(o).is_some_and(|r| r.is_empty() || r.starts_with('/')));
        if !out.files.iter().map(|f| &f.0).chain(&out.dirs).all(|p| mine(p)) {
            return Ok(None);
        }
        for o in outs {
            remove(&at.join(o))?;
        }
        let class_prefix = classes_range.as_ref().and_then(|_| outs.first().map(|o| format!("{o}/")));
        let mut class_tree: Vec<(String, blake3::Hash)> = vec![];
        let mut write = || -> Res {
            let mut made_dirs = std::collections::HashSet::new();
            for d in &out.dirs {
                let dir = at.join(d);
                fs::create_dir_all(&dir).map_err(err(at))?;
                made_dirs.insert(dir);
            }
            for (p, range) in &out.files {
                let data = &out.blob[range.clone()];
                let to = at.join(p);
                let made = if p == NAMES { rename(data, |n| Some(self.local(n.into()))) } else { None };
                let parent = to.parent().unwrap();
                if made_dirs.insert(parent.to_path_buf()) {
                    fs::create_dir_all(parent).map_err(err(&to))?;
                }
                let bytes = made.as_deref().unwrap_or(data);
                fs::write(&to, bytes).map_err(err(&to))?;
                if let Some(prefix) = &class_prefix {
                    if let Some(rel) = p.strip_prefix(prefix) {
                        if !rel.split('/').any(|seg| seg.starts_with('.')) {
                            class_tree.push((rel.to_string(), blake3::hash(bytes)));
                        }
                    }
                }
            }
            Ok(())
        };
        if let Err(e) = write() {
            self.note(format!("cannot restore {step} from the action cache: {e}"));
            for o in outs {
                remove(&at.join(o))?;
            }
            if outs.is_empty() {
                remove(at)?;
                fs::create_dir_all(at).map_err(err(at))?;
            }
            return Ok(None);
        }
        let notes = out.notes.into_iter().map(|n| self.local(n)).collect::<Vec<_>>();
        let dex_warnings = if a.kind == "dex" {
            crate::dex_warnings::Metadata::collect(at, notes.iter().map(String::as_str))
        } else { None };
        self.notes.lock().unwrap().extend(notes);
        // The manifest and all file checksums were verified before restore.
        // Publish atomically only after the class tree has been written. On
        // a miss or write failure Kotlin can always snapshot that tree.
        let snapshot = snapshot_range.and_then(|range| {
            let bytes = &out.blob[range];
            let path = self.dir.join("snapshots").join(snapshot_name(bytes));
            files::write(&path, bytes).ok()?;
            path.into_os_string().into_string().ok()
        });
        let classes = classes_range.and_then(|range| {
            let bytes = &out.blob[range];
            let text = std::str::from_utf8(bytes).ok()?;
            let id = crate::engine::hash([text]);
            let f = self.dir.join("classes").join(&id);
            if !f.is_file() {
                files::write(&f, bytes).ok()?;
            }
            class_tree.sort_by(|a, b| Path::new(&a.0).cmp(Path::new(&b.0)));
            let all = crate::engine::hash(class_tree.iter().flat_map(|(n, h)| [n.as_bytes(), h.as_bytes().as_slice()]));
            Some((all, id))
        });
        Ok(Some(Restored { snapshot, classes, dex_warnings }))
    }
    /// Keeps what a complete, successful execution left. `inputs`: files that somebody may have changed meanwhile, in
    /// which case the result may belong to neither the old nor the new content. Without `outs`: everything below `at`.
    pub fn keep<'a>(&self, step: &str, a: Option<&Action>, at: &Path, outs: &[&str], version: Option<&crate::engine::Ver>, inputs: impl IntoIterator<Item = &'a Path>, notes: impl IntoIterator<Item = String>) {
        let Some(a) = a else { return };
        let read = || -> Option<Output> {
            let mut out = Output::default();
            for o in if outs.is_empty() { &[""][..] } else { outs } {
                let p = if o.is_empty() { at.to_path_buf() } else { at.join(o) };
                let Ok(m) = fs::symlink_metadata(&p) else { continue };
                let list = if m.is_dir() {
                    if !o.is_empty() {
                        out.dirs.push(o.to_string());
                    }
                    files::list_all(&p)
                } else {
                    vec![p]
                };
                for f in list {
                    fs::symlink_metadata(&f).ok()?.is_file().then_some(())?;
                    let name = f.strip_prefix(at).ok()?.to_str()?.to_string();
                    let mut data = fs::read(&f).ok()?;
                    if name == NAMES {
                        data = rename(&data, |n| self.portable(n))?;
                    }
                    plain(&name).then_some(())?;
                    out.files.push((name, data));
                }
            }
            if let Some(v) = version {
                if !v.snap.is_empty() {
                    let bytes = fs::read(&v.snap).ok()?;
                    // Don't cache a partial or externally modified snapshot.
                    (Path::new(&v.snap).file_name()?.to_str()? == snapshot_name(&bytes)).then_some(())?;
                    out.files.push((SNAPSHOT.into(), bytes));
                }
                if !v.classes.is_empty() {
                    let bytes = fs::read(self.dir.join("classes").join(&v.classes)).ok()?;
                    let text = std::str::from_utf8(&bytes).ok()?;
                    (crate::engine::hash([text]) == v.classes).then_some(())?;
                    out.files.push((CLASSES.into(), bytes));
                }
            }
            out.notes.extend(notes.into_iter().map(|n| self.anywhere(&n)));
            Some(out)
        };
        let Some(out) = read() else { return };
        if inputs.into_iter().all(|p| self.hashes.still(p)) {
            self.actions.save(step, a, &out, &|n| self.note(n));
        }
    }
    /// Remembers which modules' snapshots the Kotlin result `a` was compiled against. `latest` has the key of `a` without
    /// them, so a build in which only those modules look different finds `a` and can compare.
    pub fn keep_latest(&self, step: &str, base: &Key, a: &Action, saw: &[(String, Ver)]) {
        if !self.actions.cas.manifest(&a.key).is_file() {
            return;
        }
        let mut names = vec![];
        for (_, v) in saw {
            let Some(name) = Path::new(&v.snap).file_name().and_then(|n| n.to_str()) else { return };
            let Some(key) = self.snapshot_action(name) else { return };
            if !matches!(self.actions.cas.get(&key.key), Found::Hit(_)) {
                let Ok(bytes) = fs::read(&v.snap) else { return };
                if snapshot_name(&bytes) != name {
                    return;
                }
                self.actions.save(step, &key, &Output { files: vec![(SNAPSHOT.into(), bytes)], ..Default::default() }, &|n| self.note(n));
            }
            names.push(name);
        }
        let Ok(list) = serde_json::to_vec(&names) else { return };
        self.actions.point(&base.clone().latest(), &Output { files: vec![(LATEST.into(), list)], ..Default::default() }, &|n| self.note(n));
    }
    fn snapshot_action(&self, name: &str) -> Option<Action> {
        let mut k = self.action("snapshot")?;
        k.add("name", [name]);
        Some(k.done())
    }
    /// Use the same lookup test as a build with earlier outputs. Restore the
    /// very blob whose lookups we checked, even if the cache changes meanwhile.
    pub fn recall_latest(&self, step: &str, base: &Key, saw: &[(String, Ver)], src: &[PathBuf], at: &Path, outs: &[&str]) -> Res<Option<Restored>> {
        let Some((a, result)) = self.latest(step, base, saw, src) else { return Ok(None) };
        self.restore(step, &a, result, at, outs)
    }
    fn latest(&self, step: &str, base: &Key, saw: &[(String, Ver)], src: &[PathBuf]) -> Option<(Action, Verified)> {
        let find = |a: &Action| self.actions.find(step, a, &|n| self.note(n));
        let hint = find(&base.clone().latest())?;
        let names = snapshot_list(hint.file(LATEST)?, saw.len())?;
        let a = base.clone().with_snapshots(names.iter().copied());
        let result = find(&a)?;
        let sources = src.iter().map(|p| self.portable(p.to_str()?)).collect::<Option<BTreeSet<_>>>()?;
        let looked_up = lookups(result.file(NAMES)?, sources)?;
        let mut before = vec![];
        for ((id, v), name) in saw.iter().zip(names) {
            let now = Path::new(&v.snap);
            if now.file_name()?.to_str()? != snapshot_name(&fs::read(now).ok()?) {
                return None;
            }
            let path = now.with_file_name(name);
            if path != now {
                if path.is_file() {
                    if snapshot_name(&fs::read(&path).ok()?) != name { return None; }
                } else {
                    let old = find(&self.snapshot_action(name)?)?;
                    let bytes = old.file(SNAPSHOT)?;
                    if snapshot_name(bytes) != name { return None; }
                    files::write(&path, bytes).ok()?;
                }
            }
            before.push((id.clone(), Ver { snap: path.into_os_string().into_string().ok()?, ..Default::default() }));
        }
        let changed = self.changed_names(&before, saw, &self.kotlin_tools().ok()?).ok()?;
        (!looked_up.any(changed.get()?.as_ref().ok()?)).then_some((a, result))
    }
    /// Restores `outs` below `at`, or lets `run` make them and keeps them. True if they were restored. `run` gives its
    /// warnings. For tools whose reports might name a folder of this machine: such a result stays here.
    pub fn restore_or_run<'a>(&self, step: &str, a: Option<&Action>, at: &Path, outs: &[&str], inputs: impl IntoIterator<Item = &'a Path>, run: impl FnOnce() -> Res<Vec<String>>) -> Res<bool> {
        if self.recall(step, a, at, outs)?.is_some() {
            return Ok(true);
        }
        let notes = run()?;
        if a.is_some() && !self.names_this_machine(at, outs) {
            self.keep(step, a, at, outs, None, inputs, notes);
        }
        Ok(false)
    }
    /// True if a file in `outs` contains a folder of this machine, or if that cannot be found out.
    pub fn names_this_machine(&self, at: &Path, outs: &[&str]) -> bool {
        let places: Vec<_> = self.places().into_iter().map(|(p, _)| memchr::memmem::Finder::new(p.as_bytes()).into_owned()).collect();
        outs.iter().map(|o| at.join(o)).filter(|p| p.exists()).any(|p| {
            let files = if p.is_dir() { files::list_all(&p) } else { vec![p] };
            files.iter().any(|f| fs::read(f).map_or(true, |b| places.iter().any(|x| x.find(&b).is_some())))
        })
    }
    /// The same for a result that never was a file. True if it was found.
    pub fn cached(&self, step: &str, a: &Action, run: impl FnOnce() -> Res<Output>, good: impl Fn(&Output) -> bool) -> Res<(Output, bool)> {
        if let Some(o) = self.actions.find(step, a, &|n| self.note(n)).map(Verified::into_output).filter(good) {
            return Ok((o, true));
        }
        let o = run()?;
        self.actions.save(step, a, &o, &|n| self.note(n));
        Ok((o, false))
    }
    pub fn finish_actions(&self) {
        self.actions.finish(self.threads, &|n| self.note(n));
    }
    pub fn cache_enabled(&self) -> bool {
        self.actions.settings().on
    }
    /// Local incremental seed folder inside the store, never uploaded and off when `TANDOOR_CACHE=off`.
    pub fn seed_dir(&self, kind: &str, key: &str) -> Option<PathBuf> {
        self.cache_enabled().then(|| {
            let full = crate::engine::hash([SCHEMA, kind, &self.actions.program, key]);
            self.store.dir.join("seeds").join(kind).join(full)
        })
    }
    /// Saves a verified whole-module incremental seed atomically in `$TANDOOR_STORE/seeds/`.
    pub fn save_seed(&self, kind: &str, key: &str, at: &Path, parts: &[&str], rec: &crate::engine::Rec) {
        let Some(dest) = self.seed_dir(kind, key) else { return };
        if dest.is_dir() { return; }
        let tmp = self.store.dir.join("seeds").join("tmp").join(unique());
        let ok = (|| -> Res {
            fs::create_dir_all(&tmp).map_err(err(&tmp))?;
            let tree = copy_seed(at, &tmp, parts, self.threads)?;
            let meta = seed_record(&dest, rec, &tree)?;
            fs::write(tmp.join("rec.json"), meta).map_err(err(&tmp))?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(err(parent))?;
            }
            if let Err(e) = fs::rename(&tmp, &dest) {
                return Err(err(&dest)(e));
            }
            Ok(())
        })();
        if ok.is_err() {
            let _ = remove(&tmp);
        }
    }
    /// Reads the metadata of a local incremental seed, if present and intact.
    pub fn peek_seed(&self, kind: &str, key: &str) -> Option<(PathBuf, crate::engine::Rec, String)> {
        let dir = self.seed_dir(kind, key)?;
        let (rec, tree) = read_seed_record(&dir)?;
        Some((dir, rec, tree))
    }
    /// A rejected copy is a cache miss. The caller clears outputs before a full rebuild.
    pub fn restore_seed(&self, seed_dir: &Path, at: &Path, parts: &[&str], expected: &str) -> bool {
        for p in parts {
            if remove(&at.join(p)).is_err() { return false; }
        }
        copy_seed(seed_dir, at, parts, self.threads).is_ok_and(|actual| actual == expected)
    }
}

fn seed_record(dir: &Path, rec: &crate::engine::Rec, tree: &str) -> Res<Vec<u8>> {
    let body = serde_json::to_vec(&(rec, tree)).map_err(|e| e.to_string())?;
    let mut bytes = crate::engine::hash([dir.as_os_str().as_encoded_bytes(), &body]).into_bytes();
    bytes.extend(body);
    Ok(bytes)
}

fn read_seed_record(dir: &Path) -> Option<(crate::engine::Rec, String)> {
    let bytes = fs::read(dir.join("rec.json")).ok()?;
    let body = bytes.get(32..)?;
    let sum = crate::engine::hash([dir.as_os_str().as_encoded_bytes(), body]);
    if sum.as_bytes() != &bytes[..32] { return None; }
    serde_json::from_slice(body).ok()
}

// Include hidden files and empty directories. A best-effort listing could
// silently publish a partial compiler cache on I/O errors.
pub(crate) fn copy_seed(from: &Path, to: &Path, parts: &[&str], threads: usize) -> Res<String> {
    fn visit(src: &Path, dst: &Path, paths: &mut Vec<PathBuf>, rel: &Path) -> Res {
        let path = src.join(rel);
        let meta = fs::symlink_metadata(&path).map_err(err(&path))?;
        if meta.is_dir() {
            let dir = dst.join(rel);
            fs::create_dir_all(&dir).map_err(err(&dir))?;
            for child in fs::read_dir(&path).map_err(err(&path))? {
                visit(src, dst, paths, &rel.join(child.map_err(err(&path))?.file_name()))?;
            }
        } else if !meta.is_file() {
            return Err(format!("unsupported seed entry {}", path.display()));
        }
        paths.push(rel.to_owned());
        Ok(())
    }
    let mut paths = vec![];
    for part in parts { visit(from, to, &mut paths, Path::new(part))?; }
    paths.sort();
    let entries = tandoor_android::par_map(&paths, threads.clamp(1, 8), |rel| {
        let src = from.join(rel);
        let dst = to.join(rel);
        let mut hash = blake3::Hasher::new();
        if !dst.is_dir() {
            fs::copy(&src, &dst).map_err(|e| tandoor_android::Error::new(e.to_string()))?;
            hash.update(b"file");
            fs::File::open(&dst).and_then(|f| hash.update_reader(f))
                .map_err(|e| tandoor_android::Error::new(e.to_string()))?;
        }
        Ok(crate::engine::hash([rel.as_os_str().as_encoded_bytes(), hash.finalize().as_bytes()]))
    }).map_err(|e| e.to_string())?;
    Ok(crate::engine::hash(entries))
}

// --- the command

/// A flag of `tandoor cache gc` in bytes.
fn limit(bytes: Option<&String>, mb: Option<&String>) -> Res<Option<u64>> {
    let n = |f: &str, v: &String| v.parse::<u64>().map_err(|_| format!("--{f} needs a whole number"));
    match (bytes, mb) {
        (Some(_), Some(_)) => Err("choose either --max-bytes or --max-mb".into()),
        (Some(b), None) => n("max-bytes", b).map(Some),
        (None, Some(m)) => n("max-mb", m)?.checked_mul(1 << 20).ok_or("--max-mb is too large".into()).map(Some),
        (None, None) => max_bytes(),
    }
}
fn megabytes(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1e6)
}
pub fn status(json: bool, out: &Out) -> Res {
    let cas = Cas::new(&files::Store::open().dir);
    let scan = cas.scan();
    let max = max_bytes()?;
    let mut kinds: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for e in &scan.entries {
        let k = kinds.entry(&e.head.kind).or_default();
        k.0 += 1;
        k.1 += e.size + e.head.size;
    }
    let seconds = |e: Option<&Entry>| e.and_then(|e| e.used.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    // Only says what is set. A look at a cache is no reason to ask a server.
    let remote = Remote::open()?;
    let host = remote.as_ref().and_then(|r| r.url.parse::<Uri>().ok()).and_then(|u| u.host().map(String::from));
    if json {
        out('o', &format!("{:#}", serde_json::json!({
            "ok": true, "directory": cas.dir, "entries": scan.entries.len(), "blobs": scan.blobs.len(), "bytes": scan.bytes(),
            "unreferencedBytes": scan.rest.iter().map(|r| r.1).sum::<u64>(), "maxBytes": max,
            "kinds": kinds.iter().map(|(k, (n, b))| (k.to_string(), serde_json::json!({ "entries": n, "bytes": b }))).collect::<serde_json::Map<_, _>>(),
            "oldestUse": seconds(scan.entries.first()), "newestUse": seconds(scan.entries.last()),
            "remote": remote.as_ref().map(|r| serde_json::json!({ "host": host, "write": r.write, "authenticated": r.auth.is_some() })),
        })));
        return Ok(());
    }
    let most = max.map_or("no limit".into(), |m| format!("at most {}", megabytes(m)));
    out('o', &format!("{}: {} entries, {} ({most})", cas.dir.display(), scan.entries.len(), megabytes(scan.bytes())));
    for (k, (n, b)) in kinds {
        out('o', &format!("  {k:10} {n:6} entries  {}", megabytes(b)));
    }
    if let Some(r) = remote {
        out('o', &format!("remote: {}, {}", host.unwrap_or_default(), if r.write { "read and write" } else { "read only" }));
    }
    Ok(())
}
pub fn gc(bytes: Option<&String>, mb: Option<&String>, json: bool, out: &Out) -> Res {
    let max = limit(bytes, mb)?;
    let t = Cas::new(&files::Store::open().dir).trim(max)?;
    if json {
        out('o', &format!("{:#}", serde_json::json!({
            "ok": true, "maxBytes": max, "beforeBytes": t.before, "bytes": t.after, "freedBytes": t.before - t.after, "evicted": t.evicted, "entries": t.entries,
        })));
    } else {
        out('o', &format!("removed {} entries, {}; {} entries, {} are left", t.evicted, megabytes(t.before - t.after), t.entries, megabytes(t.after)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_supply_only_ordered_content_addresses() {
        let a = snapshot_name(b"one");
        let b = snapshot_name(b"two");
        let bytes = serde_json::to_vec(&[&a, &b]).unwrap();
        let names = snapshot_list(&bytes, 2).unwrap();
        assert!(snapshot_list(&bytes, 1).is_none());
        for invalid in [format!("../{a}"), format!("/{a}"), a.to_uppercase(), a[1..].into(), digest(b"key")] {
            assert!(snapshot_list(&serde_json::to_vec(&[invalid]).unwrap(), 1).is_none());
        }
        let key = |source: &str| {
            let mut k = Key { kind: "kotlin", hash: Sha256::new() };
            k.add("sources", [source]);
            k
        };
        let wanted = key("a").with_snapshots(names.iter().copied());
        assert_ne!(wanted.key, key("a").with_snapshots(names.iter().rev().copied()).key);
        assert_ne!(wanted.key, key("b").with_snapshots(names.iter().copied()).key);
        assert_ne!(wanted.key, key("a").latest().key);
    }

    #[test]
    fn lookup_evidence_must_cover_all_kotlin_sources() {
        let sources = || BTreeSet::from(["a.kt".into(), "b.kt".into(), "c.java".into()]);
        let a = &b"\0\x04a.kt\0\0\0\x01\0\0\0\0\0\0\0\x07"[..];
        let b = &b"\0\x04b.kt\0\0\0\0"[..];
        let unknown = &b"\0\x04b.kt\xff\xff\xff\xff"[..];
        let good = [a, b].concat();
        assert!(lookups(&good, sources()).unwrap().has(7));
        for end in 0..good.len() {
            assert!(lookups(&good[..end], sources()).is_none());
        }
        for bad in [[a, unknown].concat(), [b, b].concat(), [a, b, a].concat(), [a, b, b"x"].concat()] {
            assert!(lookups(&bad, sources()).is_none());
        }
    }

    fn cas() -> Cas {
        Cas::new(&std::env::temp_dir().join(format!("tandoor-cache-{}", unique())))
    }
    fn action(n: u8) -> Action {
        Action { kind: "test2", key: digest(&[n]) }
    }
    fn output(text: &str) -> Output {
        Output { files: vec![("a/b".into(), text.into()), ("a/c".into(), vec![])], dirs: vec!["a".into()], notes: vec!["w".into()] }
    }
    fn put(c: &Cas, n: u8, o: &Output) {
        let (m, b) = encode(&action(n), o).unwrap();
        c.put(&action(n).key, &m, &digest(&b), &b).unwrap();
    }
    fn used(c: &Cas, n: u8, seconds: u64) {
        let f = fs::File::options().write(true).open(c.manifest(&action(n).key)).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
    }

    #[test]
    fn only_selected_java_worker_classes_can_be_restored() {
        let sources = [PathBuf::from("source/Worker.java"), PathBuf::from("source/Calls24.java")];
        let class = b"\xca\xfe\xba\xbe\0\0\0\x3d";
        let mut output = Output { dirs: vec!["tandoor".into()], ..Default::default() };
        let valid = |out: &Output| {
            let (raw, blob) = encode(&action(1), out).unwrap();
            let (h, m) = decode(&raw, &action(1).key).unwrap();
            verify(&h, m, blob).unwrap().worker_classes(&sources)
        };
        output.files.push(("tandoor/Worker.class".into(), class.to_vec()));
        assert!(!valid(&output));
        output.files.push(("tandoor/Calls.class".into(), class.to_vec()));
        output.files.push(("tandoor/Worker$Msg.class".into(), class.to_vec()));
        assert!(valid(&output));
        for name in ["tandoor/Other.class", "other/Worker.class", "tandoor/Worker$X/A.class", "tandoor/Worker.java"] {
            let mut wrong = output.clone();
            wrong.files[2].0 = name.into();
            assert!(!valid(&wrong));
        }
        output.files[2].1.pop();
        assert!(!valid(&output));
    }

    #[test]
    fn seed_integrity_covers_record_paths_and_contents() {
        let root = std::env::temp_dir().join(format!("tandoor-seed-{}", unique()));
        let seed = root.join("seed");
        let src = root.join("src");
        let parts = &["kotlin", "ic", "names"];
        fs::create_dir_all(src.join("kotlin/pkg")).unwrap();
        fs::create_dir(src.join("ic")).unwrap();
        fs::write(src.join("kotlin/pkg/A.class"), b"class").unwrap();
        fs::write(src.join("names"), b"names").unwrap();
        let tree = copy_seed(&src, &seed, parts, 2).unwrap();
        let rec = crate::engine::Rec { key: "compile".into(), ..Default::default() };
        let mut bytes = seed_record(&seed, &rec, &tree).unwrap();
        fs::write(seed.join("rec.json"), &bytes).unwrap();
        assert_eq!(read_seed_record(&seed), Some((rec, tree.clone())));
        bytes[0] ^= 1;
        fs::write(seed.join("rec.json"), bytes).unwrap();
        assert!(read_seed_record(&seed).is_none());
        let copy = || copy_seed(&seed, &root.join(unique()), parts, 1);
        assert_eq!(copy().unwrap(), tree);
        let class = seed.join("kotlin/pkg/A.class");
        fs::write(&class, b"other").unwrap();
        assert_ne!(copy().unwrap(), tree);
        fs::remove_file(&class).unwrap();
        assert_ne!(copy().unwrap(), tree);
        std::os::unix::fs::symlink(src.join("names"), &class).unwrap();
        assert!(copy().is_err());
        fs::remove_file(&class).unwrap();
        fs::remove_dir(seed.join("ic")).unwrap();
        assert!(copy().is_err());
        remove(&root).unwrap();
    }

    #[test]
    fn a_shared_step_comes_back_from_the_actions_alone() {
        use crate::{engine::Engine, files::{write, Store}, lock::Lock};
        let root = std::env::temp_dir().join(format!("tandoor-shared-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "shared", tools { kotlin "2.4.21" } }"#).unwrap();
        write(&root.join("core/tandoor.xdl"), b"jvmLibrary {}").unwrap();
        let store = root.join("store");
        // As in a new CI job, only `actions` is left of the store.
        let made = std::cell::Cell::new(0);
        let step = |store: &Path, empty: bool, cache: bool, damaged: bool| {
            let project = tandoor_xdl::load(&root, &[]).unwrap();
            let variant = project.module(":core").unwrap().variants().remove(0);
            let mut own = Store::open();
            own.dir = store.to_owned();
            let e = Engine::open(project, Lock::default(), variant, ":core", std::sync::Arc::new(own)).unwrap();
            if cache { e.actions.begin(true).unwrap(); }
            let action = || { let mut k = e.action("test")?; k.add("empty", [empty.to_string()]); Some(k.done()) };
            // The pre-diagnostics entry may still be in use by an older engine.
            let old = e.shared_path("dex", &empty.to_string()).join("classes.dex");
            let first = made.get() == 0;
            if first { write(&old, b"old").unwrap(); }
            // A jar with the same checksum can come from another cache in this checkout.
            let jar = if store.ends_with("moved") { e.store.gradle.join("x/lib/1/sum/lib.jar") } else { store.join("files/sum/lib.jar") };
            let warning = format!("{}:pkg/Test.class: warning\nline 2", jar.display());
            let d = e.shared_action("lib dex", "dex", &empty.to_string(), action, &[jar], |d| {
                made.set(made.get() + 1);
                if !empty { write(&d.join("classes.dex"), b"one")?; write(&d.join("a/b.globals"), b"two")?; }
                let mut answer = crate::worker::Answer { msg: Default::default(), notes: vec![] };
                if !empty {
                    answer.notes.push(crate::worker::Note { error: false, text: warning.clone() });
                    answer.notes.push(crate::worker::Note { error: false, text: format!("see {}/more", store.display()) });
                }
                e.publish_warnings(&answer);
                Ok(answer)
            }).unwrap();
            if first { assert_eq!(fs::read(&old).unwrap(), b"old"); }
            let mut expected = BTreeSet::new();
            if !empty {
                expected.insert(warning);
                expected.insert(format!("see {}/more", store.display()));
            }
            if damaged { expected.insert("removed a damaged action cache entry of lib dex".into()); }
            assert_eq!(*e.notes.lock().unwrap(), expected);
            let key = d.parent().unwrap().file_name().unwrap().to_str().unwrap().to_owned();
            assert_eq!(e.library_dex_keys(), [key].into());
            (d.strip_prefix(store).unwrap().to_owned(), files::list_all(&d).iter().map(|f| (f.strip_prefix(&d).unwrap().to_owned(), fs::read(f).unwrap())).collect::<Vec<_>>())
        };
        for empty in [false, true] {
            made.set(0);
            let first = step(&store, empty, true, false);
            assert_eq!((made.get(), first.1.len()), (1, if empty { 0 } else { 2 }));
            // The store alone works in a different location, with actions off.
            let moved = root.join("moved");
            fs::rename(&store, &moved).unwrap();
            assert_eq!(step(&moved, empty, false, false), first);
            assert_eq!(made.get(), 1);
            remove(&moved.join("dex")).unwrap();
            assert_eq!(step(&moved, empty, true, false), first);
            assert_eq!(made.get(), 1);
            // An action restore must seed a complete local entry as well.
            fs::rename(&moved, &store).unwrap();
            assert_eq!(step(&store, empty, false, false), first);
            assert_eq!(made.get(), 1);
            let warnings = store.join(&first.0).parent().unwrap().join("warnings.json");
            remove(&warnings).unwrap();
            assert_eq!(step(&store, empty, false, false), first);
            assert_eq!(made.get(), 2);
            write(&warnings, b"[").unwrap();
            assert_eq!(step(&store, empty, true, false), first);
            assert_eq!(made.get(), 2);
            // Damaged action bytes are still reported and the step runs again.
            remove(&store.join("dex")).unwrap();
            for f in files::list_all(&store.join("actions/ac")) { fs::write(f, b"no").unwrap(); }
            assert_eq!(step(&store, empty, true, true), first);
            assert_eq!(made.get(), 3);
        }
        remove(&root).unwrap();
    }

    #[test]
    fn keys_do_not_run_together() {
        let k = |l: &[(&str, &[&str])]| {
            let mut k = Key { kind: "test2", hash: Sha256::new() };
            l.iter().for_each(|(n, v)| k.add(n, *v));
            k.done().key
        };
        let all = [k(&[("a", &["b", "c"])]), k(&[("a", &["bc"])]), k(&[("a", &["b"]), ("c", &[])]), k(&[("a", &["c", "b"])])];
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 4);
        assert_eq!(all[0], k(&[("a", &["b", "c"])]));
    }

    #[test]
    fn returns_what_was_put_and_removes_what_is_damaged() {
        let c = cas();
        let key = action(1).key;
        assert!(matches!(c.get(&key), Found::Miss));
        let blob = c.blob(&digest(b"text"));
        let damage: [&dyn Fn(); 5] = [
            &|| fs::write(&blob, b"tex!").unwrap(),
            &|| fs::write(&blob, b"").unwrap(),
            &|| fs::remove_file(&blob).unwrap(),
            &|| fs::write(c.manifest(&key), b"").unwrap(),
            // One letter in a path: still a good manifest but for its checksum.
            &|| { let f = c.manifest(&key); let t = fs::read_to_string(&f).unwrap(); fs::write(&f, t.replace("a/b", "a/x")).unwrap() },
        ];
        for d in damage {
            put(&c, 1, &output("text"));
            assert!(matches!(c.get(&key), Found::Hit(o) if o.matches(&output("text"))));
            d();
            assert!(matches!(c.get(&key), Found::Damaged));
            assert!(matches!(c.get(&key), Found::Miss) && !c.manifest(&key).exists());
        }
        // A good entry under the wrong key.
        put(&c, 1, &output("text"));
        fs::create_dir_all(c.manifest(&action(2).key).parent().unwrap()).unwrap();
        fs::copy(c.manifest(&key), c.manifest(&action(2).key)).unwrap();
        assert!(matches!(c.get(&action(2).key), Found::Damaged));
        remove(&c.dir).unwrap();
    }

    #[test]
    fn a_manifest_cannot_leave_its_folder() {
        for p in ["../x", "/x", "a/../x", "a//b", "./a", "", "a\0", "a/"] {
            let (m, _) = encode(&action(1), &Output { files: vec![(p.into(), vec![])], ..Default::default() }).unwrap();
            assert!(decode(&m, &action(1).key).is_none(), "{p:?}");
            let (m, _) = encode(&action(1), &Output { dirs: vec![p.into()], ..Default::default() }).unwrap();
            assert!(decode(&m, &action(1).key).is_none(), "{p:?}");
        }
        let twice = Output { files: vec![("a".into(), vec![]), ("a".into(), vec![])], ..Default::default() };
        assert!(decode(&encode(&action(1), &twice).unwrap().0, &action(1).key).is_none());
    }

    #[test]
    fn the_least_recently_used_goes_first() {
        let c = cas();
        assert_eq!(c.trim(Some(0)).unwrap(), Trimmed::default());
        // 1 and 3 have the same bytes.
        for (n, t) in [(1, "same"), (2, "other"), (3, "same")] {
            put(&c, n, &output(t));
        }
        for (n, s) in [(1, 30), (2, 10), (3, 20)] {
            used(&c, n, s);
        }
        c.write(&c.dir.join("cas/00/orphan"), b"123").unwrap();
        c.write(&c.dir.join("tmp/left"), b"4").unwrap();
        let all = c.trim(None).unwrap();
        assert_eq!((all.evicted, all.entries, all.before - all.after), (0, 3, 4));
        let one = c.trim(Some(all.after - 1)).unwrap();
        assert_eq!((one.evicted, one.entries), (1, 2));
        assert!(matches!(c.get(&action(2).key), Found::Miss));
        used(&c, 1, 30);
        used(&c, 3, 20);
        c.trim(Some(one.after - 1)).unwrap();
        // The bytes stay as long as one entry needs them.
        assert!(matches!(c.get(&action(3).key), Found::Miss) && matches!(c.get(&action(1).key), Found::Hit(_)));
        assert_eq!(c.trim(Some(0)).unwrap().after, 0);
        assert_eq!(c.scan().bytes(), 0);
        remove(&c.dir).unwrap();
    }

    #[test]
    fn a_use_makes_an_entry_young() {
        let c = cas();
        put(&c, 1, &output("1"));
        put(&c, 2, &output("2"));
        used(&c, 1, 10);
        used(&c, 2, 20);
        c.get(&action(1).key);
        assert_eq!(c.scan().entries.last().unwrap().key, action(1).key);
        remove(&c.dir).unwrap();
    }

    #[test]
    fn two_results_for_one_input_are_not_kept() {
        let c = cas();
        let a = Actions::new(c.dir.parent().unwrap(), String::new());
        let said = std::cell::RefCell::new(vec![]);
        let note = |n: String| said.borrow_mut().push(n);
        a.save("s", &action(1), &output("1"), &note);
        a.save("s", &action(1), &output("1"), &note);
        assert!(said.borrow().is_empty() && matches!(a.cas.get(&action(1).key), Found::Hit(_)));
        a.save("s", &action(1), &output("2"), &note);
        assert!(said.borrow()[0].contains("two different results") && matches!(a.cas.get(&action(1).key), Found::Miss));
        remove(c.dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn addresses() {
        assert_eq!(address("https://cache.example/tandoor/").unwrap(), "https://cache.example/tandoor");
        assert_eq!(address("http://localhost:80/a").unwrap(), "http://127.0.0.1:80/a");
        assert_eq!(address("http://127.0.0.1:80").unwrap(), "http://127.0.0.1:80");
        assert!(address("http://cache.example").unwrap_err().contains("must use https"));
        for bad in ["https://user:hunter2@h", "https://h?hunter2", "https://h#hunter2", "ftp://hunter2", "hunter2", "https://", "http://localhost.hunter2", "https://h:hunter2"] {
            let e = address(bad).unwrap_err();
            assert!(!e.contains("hunter2"), "{e}");
        }
    }

    #[test]
    fn names_move_with_the_project() {
        let mut b = vec![0, 4];
        b.extend(b"/p/a");
        b.extend(1i32.to_be_bytes());
        b.extend(7u64.to_be_bytes());
        b.extend([0, 4]);
        b.extend(b"/p/b");
        b.extend((-1i32).to_be_bytes());
        let there = rename(&b, |n| Some(n.replace("/p/", "root:/"))).unwrap();
        assert_ne!(there, b);
        assert_eq!(rename(&there, |n| Some(n.replace("root:/", "/p/"))).unwrap(), b);
        assert!(rename(&b[..b.len() - 1], |n| Some(n.into())).is_none());
    }
}
