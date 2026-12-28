//! Files and their content: hashes that are remembered, and the store of files that come from outside.
use crate::lock::Entry;
use blake3::Hash;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, io, os::unix::fs::MetadataExt, path::{Path, PathBuf}, sync::Mutex, time::{Duration, SystemTime}};

pub fn sha256(p: &Path) -> Result<String, String> {
    let mut f = fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?; let mut h = Sha256::new(); io::copy(&mut f, &mut h).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
pub fn err(p: &Path) -> impl Fn(io::Error) -> String + '_ { move |e| format!("{}: {e}", p.display()) }
/// Written beside its place and then moved there, so that a reader never sees half a file.
pub fn write(p: &Path, b: &[u8]) -> Result<(), String> {
    if let Some(d) = p.parent() { fs::create_dir_all(d).map_err(err(d))?; }
    let t = p.with_file_name(format!(".{}.new", unique())); fs::write(&t, b).map_err(err(&t))?; fs::rename(&t, p).map_err(err(p))
}
/// A name nobody else uses. The number of the process is not enough: in two containers that share a store it may be the same.
pub fn unique() -> String {
    use std::{hash::{BuildHasher, Hasher}, sync::{atomic::{AtomicU32, Ordering}, OnceLock}}; static N: AtomicU32 = AtomicU32::new(0); static ME: OnceLock<u64> = OnceLock::new();
    format!("{:016x}-{}-{}", ME.get_or_init(|| std::hash::RandomState::new().build_hasher().finish()), std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}
/// Writes only when the content differs, so that the time of the file says something.
pub fn put(p: &Path, b: &[u8]) -> Result<bool, String> { if fs::read(p).is_ok_and(|o| o == b) { return Ok(false); } write(p, b).map(|()| true) }
pub fn remove(d: &Path) -> Result<(), String> {
    let r = match fs::symlink_metadata(d) { Ok(m) if m.is_dir() => fs::remove_dir_all(d), Ok(_) => fs::remove_file(d), Err(_) => return Ok(()) };
    r.map_err(err(d))
}

#[derive(Clone, Copy, PartialEq)]
pub struct Stamp { time: i128, changed: i128, size: u64, node: u64 }
fn stamp(m: &fs::Metadata) -> Stamp {
    // In-place copies can preserve mtime and size. The inode change time
    // still advances, so a previous content hash cannot satisfy that edit.
    Stamp {
        time: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
        changed: m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128,
        size: m.size(), node: m.ino(),
    }
}
pub fn stamp_of(p: &Path) -> Option<Stamp> { fs::metadata(p).ok().map(|m| stamp(&m)) }

/// Hashes of files, remembered while modification time, change time, size and inode stay the same.
///
/// A compiler opens a source after its hash was taken. So for each file of the project (`root` without `out`) the first look in a build is noted, and `moved` says at the end which ones
/// changed since: what was made from them may be neither the old nor the new state.
#[derive(Default)]
pub struct Hashes { known: Mutex<HashMap<PathBuf, (Stamp, Hash)>>, first: Mutex<HashMap<PathBuf, Option<Stamp>>>, root: PathBuf, out: PathBuf }
impl Hashes {
    pub fn new(root: &Path, out: &Path) -> Hashes { Hashes { root: root.into(), out: out.into(), ..Default::default() } }
    /// Notes how a file looks before it is read. `None`: it has already changed in this build.
    pub fn touch(&self, p: &Path, s: Stamp) { if p.starts_with(&self.root) && !p.starts_with(&self.out) { self.first.lock().unwrap().entry(p.into()).and_modify(|o| if *o != Some(s) { *o = None }).or_insert(Some(s)); } }
    /// Tandoor itself wrote this one.
    pub fn mine(&self, p: &Path) { self.first.lock().unwrap().remove(p); }
    pub fn moved(&self) -> Vec<PathBuf> { self.first.lock().unwrap().iter().filter(|(p, s)| s.is_none() || stamp_of(p) != **s).map(|x| x.0.clone()).collect() }
    /// False if this file of the project is not any more what it was when this build first looked.
    pub fn still(&self, p: &Path) -> bool { self.first.lock().unwrap().get(p).is_none_or(|s| s.is_some() && stamp_of(p) == *s) }
    /// A new build begins.
    pub fn fresh(&self) { self.first.lock().unwrap().clear(); }
    pub fn of(&self, p: &Path) -> Result<Hash, String> {
        let m = fs::metadata(p).map_err(err(p))?; let s = stamp(&m); self.touch(p, s);
        if let Some((o, h)) = self.known.lock().unwrap().get(p) { if *o == s { return Ok(*h); } }
        // Large classpath entries (including compile jars) can be hashed
        // concurrently. Avoid keeping an entire jar per scheduler slot.
        let h = if m.len() > 1 << 20 {
            blake3::Hasher::new().update_reader(fs::File::open(p).map_err(err(p))?).map_err(err(p))?.finalize()
        } else { blake3::hash(&fs::read(p).map_err(err(p))?) };
        // A file changed twice within one tick of the clock would look unchanged, so a very young one is not remembered.
        let old = m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|d| d > Duration::from_millis(30));
        if old { self.known.lock().unwrap().insert(p.into(), (s, h)); }
        Ok(h)
    }
    /// All files below a folder with their hashes, by their path below it. A folder that is not there is empty.
    pub fn tree(&self, d: &Path) -> Result<Vec<(String, Hash)>, String> { list(d, &|_| true).into_iter().map(|p| Ok((below(&p, d), self.of(&p)?))).collect() }
}
/// A path without `..`, as the names in it say.
pub fn plain(p: &Path) -> PathBuf { let mut o = PathBuf::new(); for c in p.components() { if c == std::path::Component::ParentDir { o.pop(); } else { o.push(c); } } o }
pub fn below(p: &Path, d: &Path) -> String { p.strip_prefix(d).unwrap_or(p).to_string_lossy().into_owned() }
/// The files below a folder that are wanted, sorted. Hidden ones are left out.
pub fn list(d: &Path, want: &dyn Fn(&str) -> bool) -> Vec<PathBuf> { files(d, false, want) }
/// The same with the hidden ones.
pub fn list_all(d: &Path) -> Vec<PathBuf> { files(d, true, &|_| true) }
fn files(d: &Path, hidden: bool, want: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    fn go(d: &Path, hidden: bool, want: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let n = e.file_name(); let n = n.to_string_lossy(); if !hidden && n.starts_with('.') { continue; }
            // `file_type` does not follow links; only for those is a second look needed.
            let dir = e.file_type().is_ok_and(|t| if t.is_symlink() { e.path().is_dir() } else { t.is_dir() });
            if dir { go(&e.path(), hidden, want, out) } else if want(&n) { out.push(e.path()) }
        }
    }
    let mut v = vec![]; go(d, hidden, want, &mut v); v.sort(); v
}

/// Files from outside, and what was made from them once for all projects on this machine.
pub struct Store { pub dir: PathBuf, pub gradle: PathBuf, sums: Mutex<HashMap<PathBuf, bool>> }
impl Store {
    pub fn open() -> Store {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default(); let var = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
        Store { dir: var("TANDOOR_STORE").unwrap_or_else(|| home.join(".cache/tandoor")), gradle: var("GRADLE_USER_HOME").unwrap_or_else(|| home.join(".gradle")).join("caches/modules-2/files-2.1"), sums: Default::default() }
    }
    /// The file with this checksum: in Tandoor's store, or in Gradle's cache if there is one.
    pub fn has(&self, library: &str, e: &Entry) -> Option<PathBuf> {
        let snapshot = library.split([':', '#']).nth(2).is_some_and(|v| v.ends_with("-SNAPSHOT"));
        let own = self.dir.join("files").join(&e.sum).join(&e.file);
        if own.is_file() && (!snapshot || sha256(&own).is_ok_and(|sum| sum == e.sum)) { return Some(own); }
        self.in_gradle(library, |f| f == e.file).into_iter().find(|p| {
            // Checked once for each content; a mark in the store remembers it, so that a new process need not read everything again.
            let Ok(m) = fs::metadata(p) else { return false }; let s = stamp(&m); let mark = self.dir.join("checked").join(blake3::hash(format!("{} {} {} {} {}", p.display(), s.time, s.size, s.node, e.sum).as_bytes()).to_hex().as_str());
            if mark.exists() || (!snapshot && *self.sums.lock().unwrap().get(p).unwrap_or(&false)) { return true; }
            sha256(p).is_ok_and(|x| x == e.sum) && { let _ = write(&mark, b""); self.sums.lock().unwrap().insert(p.clone(), true); true }
        })
    }
    pub fn find(&self, library: &str, e: &Entry) -> Result<PathBuf, String> { self.has(library, e).ok_or_else(|| format!("{library}: {} was here when this build began, and is not any more", e.file)) }
    /// The sources of a library for people to read, if Gradle once got them. No checksum speaks for them, so nothing is built from them.
    pub fn sources(&self, library: &str) -> Vec<PathBuf> { if library.starts_with('.') { return vec![]; } let mut l = self.in_gradle(library, |f| f.ends_with("-sources.jar")); l.sort(); l.truncate(1); l }
    fn in_gradle(&self, library: &str, want: impl Fn(&str) -> bool) -> Vec<PathBuf> {
        let mut p = library.split(['#', ':']); let (Some(g), Some(n), Some(v)) = (p.next(), p.next(), p.next()) else { return vec![] };
        fs::read_dir(self.gradle.join(g).join(n).join(v)).into_iter().flatten().flatten().flat_map(|d| fs::read_dir(d.path()).into_iter().flatten().flatten()).filter(|f| want(&f.file_name().to_string_lossy())).map(|f| f.path()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn in_place_edit_preserving_mtime_invalidates_cached_hash() {
        let root = std::env::temp_dir().join(unique());
        let path = root.join("Common.kt");
        let hashes = Hashes::new(&root, &root.join("out"));
        write(&path, b"old").unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        // Let the file age past the threshold for caching its first hash.
        std::thread::sleep(Duration::from_millis(40));
        let before = hashes.of(&path).unwrap();
        assert!(hashes.known.lock().unwrap().contains_key(&path));
        fs::write(&path, b"new").unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        assert!(!hashes.still(&path));
        hashes.fresh();
        assert_ne!(hashes.of(&path).unwrap(), before);
        remove(&root).unwrap();
    }

    #[test] fn a_changed_file_has_a_new_hash() {
        let d = std::env::temp_dir().join(format!("tandoor-files-{}", std::process::id())); let f = d.join("a/b"); let h = Hashes::default();
        write(&f, b"1").unwrap(); let a = h.of(&f).unwrap(); assert!(!put(&f, b"1").unwrap()); assert!(put(&f, b"2").unwrap()); assert_ne!(a, h.of(&f).unwrap());
        let w = Hashes::new(&d, &d.join("out")); w.of(&f).unwrap(); assert!(w.moved().is_empty() && w.still(&f)); write(&f, b"3").unwrap(); assert_eq!(w.moved(), [f.clone()]); assert!(!w.still(&f) && w.still(&d.join("other"))); w.of(&f).unwrap(); assert_eq!(w.moved(), [f.clone()]); w.fresh(); w.of(&f).unwrap(); assert!(w.moved().is_empty()); write(&f, b"2").unwrap();
        write(&d.join("a/.hidden"), b"x").unwrap(); assert_eq!(h.tree(&d).unwrap(), [("a/b".to_string(), blake3::hash(b"2"))]); assert!(h.tree(&d.join("none")).unwrap().is_empty()); remove(&d).unwrap(); remove(&d).unwrap();
    }
}
