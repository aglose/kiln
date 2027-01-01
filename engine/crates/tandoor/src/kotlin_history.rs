//! A Metro graph can cost as much to compile on undo as on the original edit.
//! Keep recent app and KMP compilations in the warm server. Kotlin's
//! incremental caches and lookup tracker must go back with the class files.
use crate::{
    engine::{hash, Rec, Res, Ver},
    files::{put, remove, sha256, write},
    worker::Msg,
};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs, io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub mod edit;

// Per result, independent of the number of libraries or variants. Larger
// results still use Kotlin's normal incremental compiler.
const LIMIT: u64 = 64 << 20;
// Bound the input work too. Large Metro applications can have more IC
// state and repeated lookup rows than bytecode.
const MAX_INPUT: u64 = 3 * LIMIT;
// Keep the original two-result budget across all modules and targets.
const BUDGET: u64 = 2 * LIMIT;
const ENTRIES: usize = 8;
const PARTS: [&str; 3] = ["kotlin", "ic", "names"];

#[derive(Default)]
pub struct History {
    recent: VecDeque<ResultFiles>,
    // Snapshot diagnostics are separate from the compiler warnings stored
    // below. Keep invoking the snapshotter if it ever reported any.
    pub snapshot_diagnostics: bool,
}

struct StoredFile {
    digest: blake3::Hash,
    bytes: Vec<u8>,
}

struct ResultFiles {
    at: PathBuf,
    key: String,
    size: u64,
    files: BTreeMap<PathBuf, Arc<StoredFile>>,
    compressed: bool,
    source: Option<edit::Source>,
    warnings: Vec<String>,
    snapshot: Option<String>,
}

/// Include the ordered request (tools, options, sources, output locations and
/// class path) and full source and dependency content, not just ABI snapshots.
/// Only the delta relative to the preceding compilation differs on undo.
pub fn key(r: &Rec, request: &Msg) -> String {
    inputs(r, request, None)
}

fn inputs(r: &Rec, request: &Msg, edited: Option<&str>) -> String {
    let args = request
        .0
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "modified" | "removed" | "changes" | "libs-same"))
        .flat_map(|(k, v)| [k, v]);
    hash(
        std::iter::once(r.key.as_str())
            .chain(args.map(String::as_str))
            .chain(r.files.iter().flat_map(|(p, h)| {
                [p.as_str(), if Some(p.as_str()) == edited { "" } else { h.as_str() }]
            }))
            .chain(r.saw.iter().flat_map(|(p, v)| [p.as_str(), v.all.as_str()])),
    )
}

// Do not silently omit unreadable entries, hidden files or links. A partial
// copy of a Kotlin cache cannot safely seed a later incremental compile.
pub(crate) fn visit(
    at: &Path,
    path: &Path,
    f: &mut impl FnMut(&Path, &fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    let full = at.join(path);
    let meta = fs::symlink_metadata(&full)?;
    if meta.is_dir() {
        f(path, &meta)?;
        for entry in fs::read_dir(full)? {
            visit(at, &path.join(entry?.file_name()), f)?;
        }
        Ok(())
    } else if meta.is_file() {
        f(path, &meta)
    } else {
        Err(io::Error::other("unexpected Kotlin output"))
    }
}

impl ResultFiles {
    fn read(
        at: &Path,
        key: String,
        incremental: bool,
        previous: Option<&Self>,
    ) -> io::Result<Self> {
        let mut paths = vec![];
        let cap = if incremental { MAX_INPUT } else { LIMIT };
        let mut left = cap;
        for part in PARTS {
            // Whole-target compiles have no IC state. On restore the normal
            // stale-file cleanup still removes any previous IC contents.
            if part == "ic" && !incremental {
                continue;
            }
            visit(at, Path::new(part), &mut |path, meta| {
                if meta.is_dir() {
                    return Ok(());
                }
                let size = meta.len();
                left = left
                    .checked_sub(size + 128 + path.as_os_str().len() as u64)
                    .ok_or_else(|| io::Error::other("Kotlin result too large"))?;
                paths.push((path.to_owned(), size));
                Ok(())
            })?;
        }
        // Check the size before reading any contents. A large application that
        // exceeds the limit should not pay for a partial copy on every edit.
        // Compress sizeable library caches too. Otherwise a single delegated
        // library can displace the app's undo entry despite little changing.
        let compressed = incremental && cap - left > LIMIT / 4;
        let previous = previous.filter(|old| old.compressed == compressed);
        let mut encoder = compressed.then(|| ZlibEncoder::new(Vec::new(), Compression::fast()));
        let mut stored = at.as_os_str().len() as u64;
        let mut files = BTreeMap::new();
        for (path, size) in paths {
            let data = fs::read(at.join(&path))?;
            if data.len() as u64 != size {
                return Err(io::Error::other("Kotlin output changed"));
            }
            // File names and lengths alone are not evidence. Compare the full
            // content digest before spending time recompressing unchanged IC.
            let digest = blake3::hash(&data);
            let file = match previous.and_then(|old| old.files.get(&path)) {
                Some(old) if old.digest == digest => old.clone(),
                _ => {
                    let bytes = if let Some(encoder) = &mut encoder {
                        encoder.write_all(&data)?;
                        let mut bytes = encoder.reset(Vec::new())?;
                        bytes.shrink_to_fit();
                        bytes
                    } else { data };
                    Arc::new(StoredFile { digest, bytes })
                }
            };
            // A result must fit the per-entry cap even if all its peers go away.
            stored += file.bytes.capacity() as u64 + 160 + path.as_os_str().len() as u64;
            if stored > LIMIT { return Err(io::Error::other("Kotlin result too large")); }
            files.insert(path, file);
        }
        Ok(Self {
            at: at.to_owned(),
            key,
            size: stored,
            files,
            compressed,
            source: None,
            warnings: vec![],
            snapshot: None,
        })
    }

    // Engine::index hashes relative paths in path order. Check that the
    // bytes captured for undo really belong to the version it indexed.
    fn snapshot_for(&self, version: Ver) -> Option<String> {
        let mut classes = Vec::new();
        for (path, file) in &self.files {
            let Ok(name) = path.strip_prefix("kotlin") else { continue };
            if name.components().any(|c| c.as_os_str().as_encoded_bytes().starts_with(b".")) {
                return None;
            }
            classes.push(name.to_str()?.as_bytes());
            classes.push(file.digest.as_bytes());
        }
        (hash(classes) == version.all).then_some(version.snap)
    }

    // The snapshot lives on disk and a clean or another process may have
    // removed or overwritten it. A miss still restores all compiler outputs.
    fn checked_snapshot(&self) -> Option<String> {
        let name = self.snapshot.as_ref()?;
        let path = Path::new(name);
        if !path.symlink_metadata().ok()?.is_file() { return None; }
        let digest = sha256(path).ok()?;
        (path.file_name()?.to_str()? == format!("{}.snap", &digest[..32])).then(|| name.clone())
    }

    fn restore(&self, at: &Path) -> Res {
        // Delete stale outputs, including classes introduced by the edit.
        // Leave identical files untouched so subsequent steps keep their hashes.
        for part in PARTS {
            let dir = Path::new(part);
            let mut stale = Vec::new();
            if visit(at, dir, &mut |path, meta| {
                // A partial tree can have a directory where a saved file
                // belongs. Remove that directory before publishing the file.
                // In path order a directory is immediately followed by
                // its descendants. Drop obsolete packages and IC roots too.
                let keep = if meta.is_dir() {
                    self.files.range(path.to_owned()..).next()
                        .is_some_and(|(file, _)| file != path && file.starts_with(path))
                } else {
                    self.files.contains_key(path)
                };
                if !keep {
                    stale.push(at.join(path));
                }
                Ok(())
            })
            .is_err()
            {
                // Missing or damaged live cache: replace it in full. Never
                // follow a link while restoring the trusted in-memory copy.
                remove(&at.join(dir))?;
                continue;
            }
            for path in stale {
                remove(&path)?;
            }
        }
        let mut buffer = Vec::new();
        for (path, file) in &self.files {
            let dest = at.join(path);
            if self.compressed {
                if fs::read(&dest).is_ok_and(|live| blake3::hash(&live) == file.digest) { continue; }
                buffer.clear();
                ZlibDecoder::new(file.bytes.as_slice()).read_to_end(&mut buffer)
                    .map_err(|e| format!("cannot restore Kotlin output {}: {e}", path.display()))?;
                write(&dest, &buffer)?;
            } else {
                put(&dest, &file.bytes)?;
            }
        }
        Ok(())
    }
}

impl History {
    fn trim(&mut self, mut budget: u64) {
        while self.recent.len() > ENTRIES { self.recent.pop_front(); }
        if self.recent.iter().map(|r| r.size).sum::<u64>() <= budget { return; }
        // Charge each shared allocation to its newest owner. Evicting an
        // older owner then never frees bytes still used by a newer one.
        let mut seen = HashSet::new();
        for (i, result) in self.recent.iter().enumerate().rev() {
            let mut size = result.size;
            for file in result.files.values() {
                if Arc::strong_count(file) > 1 && !seen.insert(Arc::as_ptr(file)) {
                    size -= file.bytes.capacity() as u64;
                }
            }
            if size > budget {
                self.recent.drain(..=i);
                break;
            }
            budget -= size;
        }
    }

    pub fn remember(&mut self, at: &Path, key: String, incremental: bool, source: Option<edit::Source>, warnings: Vec<String>, version: Option<Ver>) {
        self.recent.retain(|r| r.key != key);
        let notes = (warnings.capacity() * std::mem::size_of::<String>()
            + warnings.iter().map(String::capacity).sum::<usize>()) as u64;
        let extra = source.as_ref().map_or(0, edit::Source::size);
        let previous = self.recent.iter().rev().find(|old| old.at == at);
        if let Ok(mut result) = ResultFiles::read(at, key, incremental, previous) {
            if result.size + notes > LIMIT { return; }
            result.size += notes;
            result.warnings = warnings;
            if let Some(snapshot) = version.and_then(|v| result.snapshot_for(v)) {
                let charge = (snapshot.capacity() + std::mem::size_of::<String>()) as u64;
                if result.size + charge <= LIMIT {
                    result.size += charge;
                    result.snapshot = Some(snapshot);
                }
            }
            if result.size + extra <= LIMIT {
                result.size += extra;
                result.source = source;
            }
            self.recent.push_back(result);
            self.trim(BUDGET);
        }
    }

    pub fn restore(&mut self, at: &Path, key: &str) -> Res<Option<(Vec<String>, Option<String>)>> {
        let Some(index) = self.recent.iter().position(|r| r.key == key) else {
            return Ok(None);
        };
        let result = self.recent.remove(index).unwrap();
        result.restore(at)?;
        let warnings = result.warnings.clone();
        let snapshot = if self.snapshot_diagnostics { None } else { result.checked_snapshot() };
        self.recent.push_back(result);
        Ok(Some((warnings, snapshot)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::unique;

    #[test]
    fn undo_requires_complete_inputs_in_order() {
        let mut r = Rec {
            key: "settings".into(),
            files: [("App.kt".into(), "body".into())].into(),
            saw: vec![(
                ":core kotlin".into(),
                Ver {
                    all: "core".into(),
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        let request = Msg::step("kotlin").with("lib", "a").with("lib", "b");
        let expected = key(&r, &request);
        assert_eq!(
            expected,
            key(
                &r,
                &request
                    .clone()
                    .with("changes", "known")
                    .with("modified", "App.kt")
                    .with("removed", "Gone.kt")
                    .with("libs-same", "true")
            )
        );
        assert_ne!(
            expected,
            key(&r, &Msg::step("kotlin").with("lib", "b").with("lib", "a"))
        );
        assert_ne!(
            expected,
            key(&r, &request.clone().with("plugin-option", "changed"))
        );
        r.saw[0].1.all = "other".into();
        assert_ne!(expected, key(&r, &request));
        r.saw[0].1.all = "core".into();
        r.files.insert("App.kt".into(), "different".into());
        assert_ne!(expected, key(&r, &request));
    }

    #[test]
    fn classes_names_and_ic_move_together() {
        let at = std::env::temp_dir().join(unique());
        let mut h = History::default();
        let save = |value: &[u8]| {
            for path in ["kotlin/Graph.class", "ic/sub/.data", "names"] {
                put(&at.join(path), value).unwrap();
            }
        };
        save(b"first");
        h.remember(&at, "first".into(), true, None, vec!["warning".into()], None);
        save(b"second");
        put(&at.join("kotlin/Extra.class"), b"extra").unwrap();
        h.remember(&at, "second".into(), true, None, vec![], None);
        assert!(h.restore(&at, "other").unwrap().is_none());
        remove(&at.join("ic")).unwrap();
        remove(&at.join("names")).unwrap();
        assert_eq!(h.restore(&at, "first").unwrap().unwrap().0, ["warning"]);
        assert!(!at.join("kotlin/Extra.class").exists());
        for path in ["kotlin/Graph.class", "ic/sub/.data", "names"] {
            assert_eq!(fs::read(at.join(path)).unwrap(), b"first");
        }
        assert!(h.restore(&at, "second").unwrap().is_some());
        assert_eq!(fs::read(at.join("kotlin/Extra.class")).unwrap(), b"extra");
        assert_eq!(fs::read(at.join("ic/sub/.data")).unwrap(), b"second");
        remove(&at).unwrap();
    }

    #[test]
    fn snapshot_requires_the_indexed_tree_and_an_intact_file() {
        let at = std::env::temp_dir().join(unique());
        let mut history = History::default();
        let class = at.join("kotlin/p/Main.class");
        put(&class, b"main").unwrap();
        put(&at.join("names"), b"lookups").unwrap();
        let temp = at.join("tmp");
        put(&temp, b"snapshot").unwrap();
        let snap = at.join(format!("{}.snap", &sha256(&temp).unwrap()[..32]));
        fs::rename(&temp, &snap).unwrap();
        let version = Ver {
            all: hash([b"p/Main.class".as_slice(), blake3::hash(b"main").as_bytes()]),
            snap: snap.to_str().unwrap().into(),
            ..Default::default()
        };
        history.remember(&at, "a".into(), false, None, vec!["warning".into()], Some(version.clone()));
        put(&class, b"edit").unwrap();
        history.remember(&at, "b".into(), false, None, vec![], Some(version.clone()));
        assert_eq!(history.restore(&at, "b").unwrap().unwrap().1, None);
        let (warnings, saved) = history.restore(&at, "a").unwrap().unwrap();
        assert_eq!(warnings, ["warning"]);
        assert_eq!(saved, Some(version.snap));
        assert_eq!(fs::read(&class).unwrap(), b"main");
        history.snapshot_diagnostics = true;
        assert_eq!(history.restore(&at, "a").unwrap().unwrap().1, None);
        history.snapshot_diagnostics = false;
        put(&snap, b"corrupt!").unwrap();
        assert_eq!(history.restore(&at, "a").unwrap().unwrap().1, None);
        remove(&snap).unwrap();
        assert_eq!(history.restore(&at, "a").unwrap().unwrap().1, None);
        put(&temp, b"snapshot").unwrap();
        std::os::unix::fs::symlink(temp, snap).unwrap();
        assert_eq!(history.restore(&at, "a").unwrap().unwrap().1, None);
        remove(&at).unwrap();
    }

    #[test]
    fn targets_share_a_bounded_history_and_hits_refresh_recency() {
        let at = std::env::temp_dir().join(unique());
        let mut h = History::default();
        for n in 0..ENTRIES {
            let key = format!("module{n}");
            let dir = at.join(&key);
            for path in ["kotlin/A.class", "ic/cache", "names"] {
                put(&dir.join(path), key.as_bytes()).unwrap();
            }
            h.remember(&dir, key, true, None, vec![], None);
        }
        let dir = at.join("module0");
        put(&dir.join("kotlin/A.class"), b"edited").unwrap();
        assert!(h.restore(&dir, "module0").unwrap().is_some());
        assert_eq!(fs::read(dir.join("kotlin/A.class")).unwrap(), b"module0");
        h.remember(&dir, "extra".into(), true, None, vec![], None);
        assert_eq!(h.recent.len(), ENTRIES);
        assert!(h.restore(&at.join("module1"), "module1").unwrap().is_none());
        // Only the newest result fits in the remaining space.
        h.recent.back_mut().unwrap().size = LIMIT;
        h.trim(LIMIT);
        assert_eq!(h.recent.len(), 1);
        assert_eq!(h.recent[0].key, "extra");
        remove(&at).unwrap();
    }

    #[test]
    fn whole_target_history_needs_names_but_no_incremental_cache() {
        let at = std::env::temp_dir().join(unique());
        let mut history = History::default();
        put(&at.join("kotlin/A.class"), b"original").unwrap();
        history.remember(&at, "missing".into(), false, None, vec![], None);
        assert!(history.recent.is_empty());
        put(&at.join("names"), b"lookups").unwrap();
        history.remember(&at, "full".into(), false, None, vec![], None);
        put(&at.join("kotlin/A.class"), b"changed").unwrap();
        put(&at.join("kotlin/stale/Extra.class"), b"stale").unwrap();
        put(&at.join("ic/last-build.bin"), b"stale").unwrap();
        assert!(history.restore(&at, "full").unwrap().is_some());
        assert_eq!(fs::read(at.join("kotlin/A.class")).unwrap(), b"original");
        assert!(!at.join("ic").exists());
        assert!(!at.join("kotlin/stale").exists());
        remove(&at).unwrap();
    }

    #[test]
    fn whole_target_restore_replaces_conflicting_directories() {
        let at = std::env::temp_dir().join(unique());
        let mut history = History::default();
        let class = at.join("kotlin/sample/A.class");
        let names = at.join("names");
        put(&class, b"original").unwrap();
        put(&names, b"lookups").unwrap();
        history.remember(&at, "full".into(), false, None, vec![], None);

        remove(&class).unwrap();
        remove(&names).unwrap();
        fs::create_dir(&class).unwrap();
        put(&names.join("partial"), b"stale").unwrap();
        assert!(history.restore(&at, "full").unwrap().is_some());
        assert_eq!(fs::read(class).unwrap(), b"original");
        assert_eq!(fs::read(names).unwrap(), b"lookups");
        remove(&at).unwrap();
    }

    #[test]
    fn consecutive_results_share_only_identical_buffers() {
        let at = std::env::temp_dir().join(unique());
        let mut history = History::default();
        let shared = Path::new("kotlin/Shared.class");
        let edited = Path::new("kotlin/Edited.class");
        put(&at.join(shared), b"unchanged").unwrap();
        for revision in ["first", "other"] {
            put(&at.join(edited), revision.as_bytes()).unwrap();
            put(&at.join("names"), revision.as_bytes()).unwrap();
            history.remember(&at, revision.into(), false, None, vec![], None);
        }
        let (a, b) = (&history.recent[0], &history.recent[1]);
        assert_eq!(a.size, b.size);
        assert!(Arc::ptr_eq(&a.files[shared], &b.files[shared]));
        assert!(!Arc::ptr_eq(&a.files[edited], &b.files[edited]));
        let budget = a.size + b.size - a.files[shared].bytes.capacity() as u64;
        history.trim(budget);
        assert_eq!(history.recent.len(), 2);
        assert!(history.restore(&at, "first").unwrap().is_some());
        assert_eq!(fs::read(at.join(edited)).unwrap(), b"first");
        history.trim(budget - 1);
        assert_eq!(history.recent.len(), 1);
        remove(&at).unwrap();
        assert!(history.restore(&at, "first").unwrap().is_some());
        assert_eq!(fs::read(at.join(shared)).unwrap(), b"unchanged");
        assert_eq!(fs::read(at.join("names")).unwrap(), b"first");
        remove(&at).unwrap();
    }

    #[test]
    fn compressed_results_reserve_only_the_space_they_use() {
        let at = std::env::temp_dir().join(unique());
        let mut h = History::default();
        let cache = Path::new("ic/cache");
        for module in ["app", "lib", "app"] {
            let dir = at.join(module);
            let revision = h.recent.len().to_string();
            put(&dir.join("kotlin/A.class"), revision.as_bytes()).unwrap();
            put(&dir.join("names"), revision.as_bytes()).unwrap();
            put(&dir.join(cache), b"shared").unwrap();
            fs::OpenOptions::new().write(true).open(dir.join(cache)).unwrap()
                .set_len(LIMIT / 4).unwrap();
            h.remember(&dir, revision, true, None, vec![], None);
            // Simulate a large app and library together occupying more than
            // half the budget, without allocating those buffers in the test.
            h.recent.back_mut().unwrap().size = LIMIT / 2 + 1;
        }
        assert_eq!(h.recent.len(), 3);
        assert!(h.recent.iter().all(|r| r.compressed));
        assert!(Arc::ptr_eq(&h.recent[0].files[cache], &h.recent[2].files[cache]));
        assert!(!Arc::ptr_eq(&h.recent[0].files[cache], &h.recent[1].files[cache]));
        assert!(h.restore(&at.join("app"), "0").unwrap().is_some());
        assert_eq!(fs::read(at.join("app/kotlin/A.class")).unwrap(), b"0");
        remove(&at).unwrap();
    }

    #[test]
    fn large_incremental_results_fit_without_raising_the_history_budget() {
        let at = std::env::temp_dir().join(unique());
        let mut h = History::default();
        for revision in ["first", "second"] {
            put(&at.join("kotlin/Graph.class"), revision.as_bytes()).unwrap();
            put(&at.join("names"), revision.as_bytes()).unwrap();
            put(&at.join("ic/cache"), revision.as_bytes()).unwrap();
            fs::OpenOptions::new().write(true).open(at.join("ic/cache")).unwrap()
                .set_len(LIMIT).unwrap();
            h.remember(&at, revision.into(), true, None, vec![revision.into()], None);
        }
        assert_eq!(h.recent.len(), 2);
        assert!(h.recent.iter().all(|r| r.compressed && r.size < LIMIT));
        remove(&at).unwrap();
        assert_eq!(h.restore(&at, "first").unwrap().unwrap().0, ["first"]);
        assert_eq!(fs::read(at.join("kotlin/Graph.class")).unwrap(), b"first");
        assert_eq!(fs::read(at.join("names")).unwrap(), b"first");
        let cache = fs::read(at.join("ic/cache")).unwrap();
        assert_eq!(cache.len() as u64, LIMIT);
        assert_eq!(&cache[..5], b"first");
        assert!(cache[5..].iter().all(|&x| x == 0));
        remove(&at).unwrap();
    }

    #[test]
    fn incomplete_linked_or_oversize_outputs_are_not_saved() {
        let at = std::env::temp_dir().join(unique());
        put(&at.join("kotlin/A.class"), b"ok").unwrap();
        put(&at.join("ic/cache"), b"ok").unwrap();
        let read = || ResultFiles::read(&at, String::new(), true, None);
        assert!(read().is_err());
        std::os::unix::fs::symlink("ic/cache", at.join("names")).unwrap();
        assert!(read().is_err());
        remove(&at.join("names")).unwrap();
        fs::File::create(at.join("names"))
            .unwrap()
            .set_len(MAX_INPUT)
            .unwrap();
        assert!(read().is_err());
        remove(&at).unwrap();
    }
}
