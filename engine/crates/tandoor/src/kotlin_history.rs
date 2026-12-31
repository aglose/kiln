//! A Metro graph can cost as much to compile on undo as on the original edit.
//! Keep recent app and KMP compilations in the warm server. Kotlin's
//! incremental caches and lookup tracker must go back with the class files.
use crate::{
    engine::{hash, Rec, Res},
    files::{put, remove},
    worker::Msg,
};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::{
    collections::{BTreeMap, VecDeque},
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
}

struct ResultFiles {
    key: String,
    size: u64,
    files: BTreeMap<PathBuf, Arc<Vec<u8>>>,
    compressed: bool,
    source: Option<edit::Source>,
    warnings: Vec<String>,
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
fn visit(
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
    fn read<'a>(
        at: &Path,
        key: String,
        incremental: bool,
        reserve: impl FnOnce(u64) -> Option<&'a Self>,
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
        // Charge the full size even for shared bytes. Evicting an older
        // result must never leave the new result undercounted.
        let input = cap - left;
        let compressed = input > LIMIT;
        let previous = reserve(input.min(LIMIT)).filter(|old| old.compressed == compressed);
        let mut encoder = compressed.then(|| ZlibEncoder::new(Vec::new(), Compression::fast()));
        let mut stored = 0;
        let mut files = BTreeMap::new();
        for (path, size) in paths {
            let data = fs::read(at.join(&path))?;
            if data.len() as u64 != size {
                return Err(io::Error::other("Kotlin output changed"));
            }
            let data = if let Some(encoder) = &mut encoder {
                encoder.write_all(&data)?;
                let mut bytes = encoder.reset(Vec::new())?;
                bytes.shrink_to_fit();
                bytes
            } else { data };
            stored += data.capacity() as u64 + 128 + path.as_os_str().len() as u64;
            if stored > LIMIT { return Err(io::Error::other("Kotlin result too large")); }
            // Full KMP builds rewrite hundreds of unchanged classes per edit.
            // Share a buffer only after comparing every byte. Names and IC
            // state still belong to this exact set of outputs.
            let same = previous
                .and_then(|old| old.files.get(&path))
                .filter(|old| old.as_slice() == data.as_slice());
            files.insert(path, same.cloned().unwrap_or_else(|| Arc::new(data)));
        }
        Ok(Self {
            key,
            size: stored,
            files,
            compressed,
            source: None,
            warnings: vec![],
        })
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
        for (path, bytes) in &self.files {
            if self.compressed {
                buffer.clear();
                ZlibDecoder::new(bytes.as_slice()).read_to_end(&mut buffer)
                    .map_err(|e| format!("cannot restore Kotlin output {}: {e}", path.display()))?;
                put(&at.join(path), &buffer)?;
            } else {
                put(&at.join(path), bytes)?;
            }
        }
        Ok(())
    }
}

impl History {
    fn reserve(&mut self, size: u64) {
        let mut total = size + self.recent.iter().map(|r| r.size).sum::<u64>();
        while self.recent.len() >= ENTRIES || total > BUDGET {
            total -= self.recent.pop_front().unwrap().size;
        }
    }

    pub fn remember(&mut self, at: &Path, key: String, incremental: bool, source: Option<edit::Source>, warnings: Vec<String>) {
        self.recent.retain(|r| r.key != key);
        let notes = (warnings.capacity() * std::mem::size_of::<String>()
            + warnings.iter().map(String::capacity).sum::<usize>()) as u64;
        let extra = source.as_ref().map_or(0, edit::Source::size);
        if let Ok(mut result) = ResultFiles::read(at, key, incremental, |size| {
            self.reserve((size + notes + extra).min(LIMIT));
            self.recent.back()
        }) {
            if result.size + notes > LIMIT { return; }
            result.size += notes;
            result.warnings = warnings;
            if result.size + extra <= LIMIT {
                result.size += extra;
                result.source = source;
            }
            self.recent.push_back(result);
        }
    }

    pub fn restore(&mut self, at: &Path, key: &str) -> Res<Option<Vec<String>>> {
        let Some(index) = self.recent.iter().position(|r| r.key == key) else {
            return Ok(None);
        };
        let result = self.recent.remove(index).unwrap();
        result.restore(at)?;
        let warnings = result.warnings.clone();
        self.recent.push_back(result);
        Ok(Some(warnings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::Ver, files::unique};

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
        h.remember(&at, "first".into(), true, None, vec!["warning".into()]);
        save(b"second");
        put(&at.join("kotlin/Extra.class"), b"extra").unwrap();
        h.remember(&at, "second".into(), true, None, vec![]);
        assert!(h.restore(&at, "other").unwrap().is_none());
        remove(&at.join("ic")).unwrap();
        remove(&at.join("names")).unwrap();
        assert_eq!(h.restore(&at, "first").unwrap().unwrap(), ["warning"]);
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
    fn targets_share_a_bounded_history_and_hits_refresh_recency() {
        let at = std::env::temp_dir().join(unique());
        let mut h = History::default();
        for n in 0..ENTRIES {
            let key = format!("module{n}");
            let dir = at.join(&key);
            for path in ["kotlin/A.class", "ic/cache", "names"] {
                put(&dir.join(path), key.as_bytes()).unwrap();
            }
            h.remember(&dir, key, true, None, vec![]);
        }
        let dir = at.join("module0");
        put(&dir.join("kotlin/A.class"), b"edited").unwrap();
        assert!(h.restore(&dir, "module0").unwrap().is_some());
        assert_eq!(fs::read(dir.join("kotlin/A.class")).unwrap(), b"module0");
        h.remember(&dir, "extra".into(), true, None, vec![]);
        assert_eq!(h.recent.len(), ENTRIES);
        assert!(h.restore(&at.join("module1"), "module1").unwrap().is_none());
        // Model two maximum-size entries without allocating 128 MiB.
        h.recent.back_mut().unwrap().size = LIMIT;
        h.reserve(LIMIT);
        assert_eq!(h.recent.len(), 1);
        assert_eq!(h.recent[0].key, "extra");
        remove(&at).unwrap();
    }

    #[test]
    fn whole_target_history_needs_names_but_no_incremental_cache() {
        let at = std::env::temp_dir().join(unique());
        let mut history = History::default();
        put(&at.join("kotlin/A.class"), b"original").unwrap();
        history.remember(&at, "missing".into(), false, None, vec![]);
        assert!(history.recent.is_empty());
        put(&at.join("names"), b"lookups").unwrap();
        history.remember(&at, "full".into(), false, None, vec![]);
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
        history.remember(&at, "full".into(), false, None, vec![]);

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
            history.remember(&at, revision.into(), false, None, vec![]);
        }
        let (a, b) = (&history.recent[0], &history.recent[1]);
        assert_eq!(a.size, b.size);
        assert!(Arc::ptr_eq(&a.files[shared], &b.files[shared]));
        assert!(!Arc::ptr_eq(&a.files[edited], &b.files[edited]));
        assert!(history.restore(&at, "first").unwrap().is_some());
        assert_eq!(fs::read(at.join(edited)).unwrap(), b"first");
        history.recent.pop_front();
        remove(&at).unwrap();
        assert!(history.restore(&at, "first").unwrap().is_some());
        assert_eq!(fs::read(at.join(shared)).unwrap(), b"unchanged");
        assert_eq!(fs::read(at.join("names")).unwrap(), b"first");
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
            h.remember(&at, revision.into(), true, None, vec![revision.into()]);
        }
        assert_eq!(h.recent.len(), 2);
        assert!(h.recent.iter().all(|r| r.compressed && r.size < LIMIT));
        remove(&at).unwrap();
        assert_eq!(h.restore(&at, "first").unwrap().unwrap(), ["first"]);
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
        let read = || {
            ResultFiles::read(&at, String::new(), true, |_| {
                panic!("invalid results must not evict anything")
            })
        };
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
