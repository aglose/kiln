//! A Metro graph can cost as much to compile on undo as on the original edit.
//! Keep the last two successful app compilations in the warm server. Kotlin's
//! incremental caches and lookup tracker must go back with the class files.
use crate::{
    engine::{hash, Rec, Res},
    files::{put, remove},
    worker::Msg,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

// Per result, independent of the number of libraries or variants. Larger
// results still use Kotlin's normal incremental compiler.
const LIMIT: u64 = 64 << 20;
const PARTS: [&str; 3] = ["kotlin", "ic", "names"];

#[derive(Default)]
pub struct History {
    current: Option<ResultFiles>,
    previous: Option<ResultFiles>,
}

struct ResultFiles {
    key: String,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

/// Include the ordered request (tools, options, sources, output locations and
/// class path) and full source and dependency content, not just ABI snapshots.
/// Only the delta relative to the preceding compilation differs on undo.
pub fn key(r: &Rec, request: &Msg) -> String {
    let args = request
        .0
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "modified" | "removed" | "changes" | "libs-same"))
        .flat_map(|(k, v)| [k, v]);
    hash(
        [&r.key]
            .into_iter()
            .chain(args)
            .chain(r.files.iter().flat_map(|(p, h)| [p, h]))
            .chain(r.saw.iter().flat_map(|(p, v)| [p, &v.all])),
    )
}

// Do not silently omit unreadable entries, hidden files or links. A partial
// copy of a Kotlin cache cannot safely seed a later incremental compile.
fn visit(
    at: &Path,
    path: &Path,
    f: &mut impl FnMut(&Path, u64) -> io::Result<()>,
) -> io::Result<()> {
    let full = at.join(path);
    let meta = fs::symlink_metadata(&full)?;
    if meta.is_dir() {
        for entry in fs::read_dir(full)? {
            visit(at, &path.join(entry?.file_name()), f)?;
        }
        Ok(())
    } else if meta.is_file() {
        f(path, meta.len())
    } else {
        Err(io::Error::other("unexpected Kotlin output"))
    }
}

impl ResultFiles {
    fn read(at: &Path, key: String) -> io::Result<Self> {
        let mut paths = vec![];
        let mut left = LIMIT;
        for part in PARTS {
            visit(at, Path::new(part), &mut |path, size| {
                left = left
                    .checked_sub(size + 128 + path.as_os_str().len() as u64)
                    .ok_or_else(|| io::Error::other("Kotlin result too large"))?;
                paths.push((path.to_owned(), size));
                Ok(())
            })?;
        }
        // Check the size before reading any contents. A large application that
        // exceeds the limit should not pay for a partial copy on every edit.
        let mut files = BTreeMap::new();
        for (path, size) in paths {
            let data = fs::read(at.join(&path))?;
            if data.len() as u64 != size {
                return Err(io::Error::other("Kotlin output changed"));
            }
            files.insert(path, data);
        }
        Ok(Self { key, files })
    }

    fn restore(&self, at: &Path) -> Res {
        // Delete stale outputs, including classes introduced by the edit.
        // Leave identical files untouched so subsequent steps keep their hashes.
        for part in PARTS {
            let dir = Path::new(part);
            let mut stale = Vec::new();
            if visit(at, dir, &mut |path, _| {
                if !self.files.contains_key(path) {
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
        for (path, bytes) in &self.files {
            put(&at.join(path), bytes)?;
        }
        Ok(())
    }
}

impl History {
    pub fn remember(&mut self, at: &Path, key: String) {
        self.previous = self.current.take();
        self.current = ResultFiles::read(at, key).ok();
    }

    pub fn restore(&mut self, at: &Path, key: &str) -> Res<bool> {
        let Some(previous) = self.previous.as_ref().filter(|p| p.key == key) else {
            return Ok(false);
        };
        previous.restore(at)?;
        std::mem::swap(&mut self.current, &mut self.previous);
        Ok(true)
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
        h.remember(&at, "first".into());
        save(b"second");
        put(&at.join("kotlin/Extra.class"), b"extra").unwrap();
        h.remember(&at, "second".into());
        assert!(!h.restore(&at, "other").unwrap());
        remove(&at.join("ic")).unwrap();
        remove(&at.join("names")).unwrap();
        assert!(h.restore(&at, "first").unwrap());
        assert!(!at.join("kotlin/Extra.class").exists());
        for path in ["kotlin/Graph.class", "ic/sub/.data", "names"] {
            assert_eq!(fs::read(at.join(path)).unwrap(), b"first");
        }
        assert!(h.restore(&at, "second").unwrap());
        assert_eq!(fs::read(at.join("kotlin/Extra.class")).unwrap(), b"extra");
        assert_eq!(fs::read(at.join("ic/sub/.data")).unwrap(), b"second");
        remove(&at).unwrap();
    }

    #[test]
    fn incomplete_linked_or_oversize_outputs_are_not_saved() {
        let at = std::env::temp_dir().join(unique());
        put(&at.join("kotlin/A.class"), b"ok").unwrap();
        put(&at.join("ic/cache"), b"ok").unwrap();
        assert!(ResultFiles::read(&at, String::new()).is_err());
        std::os::unix::fs::symlink("ic/cache", at.join("names")).unwrap();
        assert!(ResultFiles::read(&at, String::new()).is_err());
        remove(&at.join("names")).unwrap();
        fs::File::create(at.join("names"))
            .unwrap()
            .set_len(LIMIT)
            .unwrap();
        assert!(ResultFiles::read(&at, String::new()).is_err());
        remove(&at).unwrap();
    }
}
