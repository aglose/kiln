//! The Android steps that need no JVM: resources, R classes, java resources, native libraries, assets,
//! the APK file and its signature. Every step is a function over files; the core decides what to run and what to keep.
//! The only process started from here is aapt2.

pub mod aapt2;
pub mod aar;
pub mod aidl;
pub mod apk;
pub mod assets;
pub mod bundle;
pub mod dupclasses;
pub mod error;
pub mod generated;
pub mod javares;
pub mod locale;
pub mod mockable;
pub mod native;
pub mod packaging;
mod pipes;
pub mod prefab;
pub mod rclass;
pub mod sign;
pub mod symbols;
pub mod viewbinding;
pub mod zip;

pub use error::{Error, Result};
pub use pipes::own_pipes_only;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Runs `f` over the items on up to `threads` threads and keeps the order of the results.
/// After the first error no new item is started; of several errors the one of the earliest item is returned.
pub fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> Result<R> + Sync) -> Result<Vec<R>> {
    let threads = threads.clamp(1, items.len().max(1));
    if threads == 1 {
        return items.iter().map(f).collect();
    }
    let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
    let done: Mutex<Vec<(usize, Result<R>)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut mine = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    if r.is_err() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    mine.push((i, r));
                }
                done.lock().unwrap().append(&mut mine);
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_unstable_by_key(|d| d.0);
    done.into_iter().map(|d| d.1).collect()
}

/// A path next to `target` that no other thread or process uses, for "write, then rename into place".
pub(crate) fn temp_beside(target: &Path) -> PathBuf {
    // Not only the number of the process: in two containers that share a folder it may be the same.
    use std::hash::{BuildHasher, Hasher};
    static N: AtomicU64 = AtomicU64::new(0);
    static ME: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let me = ME.get_or_init(|| std::hash::RandomState::new().build_hasher().finish());
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    target.with_file_name(format!(".{name}.{me:x}.{}.{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// Puts a large new file in the place of an old one. A reader sees one or the other.
///
/// ext4 writes a file to the disk before it replaces another one by a rename, and the caller waits: 0.2 s for an APK of
/// 50 MB, several times as long as making it. Linux can also swap two names, which has no such rule. The writing is
/// started in the background instead, so that a power failure soon after still finds the whole file.
pub(crate) fn replace(temp: &Path, file: &std::fs::File, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        use std::os::fd::AsRawFd;
        if renameat_with(CWD, temp, CWD, to, RenameFlags::EXCHANGE).is_ok() {
            if let Ok(file) = file.try_clone() {
                // SAFETY: the descriptor stays open during the call, which uses no memory of this process.
                std::thread::spawn(move || unsafe { libc::sync_file_range(file.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE) });
            }
            return std::fs::remove_file(temp);
        }
        // There was no file yet, or the file system cannot do it.
    }
    let _ = file;
    std::fs::rename(temp, to)
}

/// Writes a file so that a reader sees the old or the new content, never a part.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use error::At;
    let temp = temp_beside(path);
    std::fs::write(&temp, data).at(&temp)?;
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        Error::at(path, format!("cannot replace the file: {e}"))
    })
}

/// All files below `dir`, sorted by name so that results do not depend on the file system, as (path with `/`, file).
/// `skip` gets (name, is folder). A folder that is missing is an empty one. Links are followed, as Gradle does.
pub(crate) fn walk(dir: &Path, skip: &dyn Fn(&str, bool) -> bool) -> Result<Vec<(String, PathBuf)>> {
    use error::At;
    fn go(dir: &Path, prefix: &str, depth: u32, skip: &dyn Fn(&str, bool) -> bool, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
        if depth > 64 {
            return Err(Error::at(dir, "folders are nested more than 64 deep; is there a link that points to its own parent?"));
        }
        let mut entries = std::fs::read_dir(dir).at(dir)?.collect::<std::io::Result<Vec<_>>>().at(dir)?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = e.file_name().into_string().map_err(|_| Error::at(&path, "the file name is not valid UTF-8"))?;
            let is_dir = std::fs::metadata(&path).at(&path)?.is_dir();
            if skip(&name, is_dir) {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if is_dir {
                go(&path, &rel, depth + 1, skip, out)?;
            } else {
                out.push((rel, path));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    if dir.exists() {
        go(dir, "", 0, skip, &mut out)?;
    }
    Ok(out)
}

#[cfg(test)]
mod replace_tests {
    use std::io::Read;

    #[test]
    fn a_reader_keeps_the_old_file_and_nothing_else_stays() {
        let dir = std::env::temp_dir().join(format!("tandoor-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let to = dir.join("app.apk");
        let put = |text: &str| {
            let temp = super::temp_beside(&to);
            std::fs::write(&temp, text).unwrap();
            let file = std::fs::File::open(&temp).unwrap();
            super::replace(&temp, &file, &to).unwrap();
        };
        put("first");
        let mut reader = std::fs::File::open(&to).unwrap();
        put("second");
        put("third");
        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        assert_eq!((old.as_str(), std::fs::read_to_string(&to).unwrap().as_str()), ("first", "third"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Throwaway timing.
pub fn mark(what: &str) {
    use std::io::Write;
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let now = std::time::Instant::now();
    let mut l = LAST.lock().unwrap();
    let d = l.map_or(0.0, |l| (now - l).as_secs_f64() * 1000.0);
    if let Ok(mut f) = std::fs::File::options().append(true).create(true).open("/tmp/apk-trace.txt") { let _ = writeln!(f, "%% {d:9.1} ms {what}"); }
    *l = Some(std::time::Instant::now());
}
