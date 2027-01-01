//! An isolated Kotlin compile for edits to string literals in function bodies or simple initializers.
//! The previous whole-target build is the authority for resolution. The
//! isolated compiler may see extra platform declarations on its class path,
//! so never accept a changed reference, instruction or declaration from it.
use super::{inputs, History};
use crate::{
    engine::{hash, s, Engine, Rec, Res},
    files::{err, put, remove, unique},
    shape,
    worker::Msg,
};
use std::{fs, path::Path};

/// Only retain the file just edited, and only on a whole compilation.
/// An edit elsewhere must first go through the whole compiler again.
pub struct Source {
    path: String,
    text: String,
    context: String,
}

impl Source {
    pub fn read(path: &str, r: &Rec, q: &Msg, jars: &[String]) -> Option<Self> {
        if fs::metadata(path).ok()?.len() > 64 << 10 {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        if &blake3::hash(text.as_bytes()).to_hex()[..32] != r.files.get(path)? {
            return None;
        }
        // Same evidence as undo, except for the one file we compare in full.
        let request = inputs(r, q, Some(path));
        let context = hash(std::iter::once(&request).chain(jars));
        Some(Self {
            path: path.into(),
            text,
            context,
        })
    }

    pub(super) fn size(&self) -> u64 {
        (self.text.len() + self.path.len() + self.context.len() + 128) as u64
    }
}

// Local to this module's output tree. No source or reference goes in the
// action store. The state record checks both the original input and
// the complete classes and lookup tree. An interrupted write is a miss.
const REFERENCE: &str = ".kmp-edit";
const PARTS: &[&str] = &["kotlin", "names"];

impl Source {
    pub fn save_reference(&self, at: &Path, session: &str, threads: usize) -> Option<Vec<String>> {
        use std::os::unix::fs::DirBuilderExt;

        let dir = at.join(REFERENCE);
        remove(&dir).ok()?;
        // Bound the extra disk space by the same limit as an in-memory result.
        let mut left = super::LIMIT;
        for part in PARTS {
            super::visit(at, Path::new(part), &mut |_, meta| {
                left = left
                    .checked_sub(meta.len() + 128)
                    .ok_or_else(|| std::io::Error::other("large Kotlin reference"))?;
                Ok(())
            })
            .ok()?;
        }
        fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
        let tree = crate::cache::copy_seed(at, &dir, PARTS, threads).ok()?;
        put(&dir.join("input"), self.text.as_bytes()).ok()?;
        Some(vec![
            self.context.clone(),
            session.into(),
            hash([&self.text]),
            tree,
        ])
    }

    fn reference(&self, at: &Path, record: &[String]) -> Option<(String, String, String)> {
        let [context, session, digest, _] = record else {
            return None;
        };
        if context != &self.context {
            return None;
        }
        let dir = at.join(REFERENCE);
        let input = dir.join("input");
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let meta = input.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 64 << 10 {
            return None;
        }
        let text = fs::read_to_string(input).ok()?;
        if hash([&text]) != *digest {
            return None;
        }
        let (before, after) = shape::string_edit(&text, &self.text)?;
        Some((session.clone(), before, after))
    }
}

// Require the complete ordered source list to be the common fragment.
// A platform source could expose declarations unavailable to common code.
fn common_only_jvm(q: &Msg) -> bool {
    q.list("arg").any(|a| a == "-jdk-home")
        && q.list("arg").filter_map(|a| a.strip_prefix("-Xcommon-sources="))
            .any(|paths| paths.split(',').eq(q.list("source")))
}

impl History {
    /// Materialize the trusted class path and the original name lookups.
    /// A previous isolated result can be undone, but never seeds a new edit.
    fn prepare(&mut self, at: &Path, next: &Source, q: &Msg) -> Res<Option<((String, String, String), Option<String>)>> {
        let Some((index, change, body)) = self
            .recent
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, result)| {
                let source = result.source.as_ref()?;
                if source.context != next.context || source.path != next.path {
                    return None;
                }
                let body = shape::string_edit(&source.text, &next.text);
                let same = body.is_some();
                let change = body.or_else(|| {
                    if !common_only_jvm(q) { return None; }
                    shape::initializer_edit(&source.text, &next.text)
                })?;
                Some((i, change, same))
            })
        else {
            return Ok(None);
        };
        let result = self.recent.remove(index).unwrap();
        result.restore(at)?;
        let session = result.key.clone();
        // A string in the body of a function that is not inline is in no
        // snapshot, and the caller proves that nothing else differs. The
        // value of an initializer may be, so take a new snapshot for that.
        let snap = result.snap.clone().filter(|_| body);
        self.recent.push_back(result);
        Ok(Some(((session, change.0, change.1), snap)))
    }
}

impl Engine {
    /// Try in a fresh destination. A diagnostic, an unexpected file or an
    /// unrecognized class difference means we need the full compiler and
    /// its diagnostics. Never publish the partial .kotlin_module or lookups.
    pub fn kotlin_string_edit(
        &self,
        at: &Path,
        q: &Msg,
        source: &Source,
        record: Option<&[String]>,
    ) -> Res<Option<(Msg, Option<String>)>> {
        let from_memory = self.kotlin_history.lock().unwrap().prepare(at, source, q)?;
        let ((session, before, after), snap) = match from_memory {
            Some(edit) => edit,
            None => {
                let Some(record) = record else {
                    return Ok(None);
                };
                let Some(edit) = source.reference(at, record) else {
                    return Ok(None);
                };
                if !self.restore_seed(&at.join(REFERENCE), at, PARTS, &record[3]) {
                    // As with an unsuccessful trial, the full compiler clears both outputs.
                    return Ok(None);
                }
                (edit, None)
            }
        };
        let classes = at.join("kotlin");
        let worker = self.worker()?;
        let temp = at.join(format!(".edit-{}", unique()));
        fs::create_dir(&temp).map_err(err(&temp))?;
        let mut single = q.clone();
        // The whole compiler has already linked expect/actual declarations.
        // This file has neither. Compile it against the linked JVM classes
        // without creating a second frontend session for the common fragment.
        single.0.retain(|(k, v)| match k.as_str() {
            "source" | "out" | "names" => false,
            "arg" => {
                !matches!(v.as_str(), "-Xmulti-platform" | "-Xexpect-actual-classes")
                    && !v.starts_with("-Xcommon-sources=")
            }
            _ => true,
        });
        let single = single
            .with("source", &source.path)
            .with("out", s(&temp))
            .with("lib", s(&classes))
            .with("edit-session", &session)
            .with("arg", format!("-Xfriend-paths={}", classes.display()));
        let trial = worker.call(single);
        let replacement = if trial.is_ok_and(|a| a.notes.is_empty()) {
            checked_class(&temp, &classes, &before, &after)
        } else {
            None
        };
        remove(&temp)?;
        let Some((dest, bytes)) = replacement else {
            return Ok(None);
        };
        put(&dest, &bytes)?;
        // Keep the snapshot on the exact same compiler loader. Other
        // modules can have Metro in the lock even when this one does not.
        Ok(Some((
            Msg::default()
                .all("compiler", q.list("compiler"))
                .all("plugin", q.list("plugin"))
                .with("edit-session", session),
            snap,
        )))
    }
}

fn checked_class(
    temp: &Path,
    classes: &Path,
    before: &str,
    after: &str,
) -> Option<(std::path::PathBuf, Vec<u8>)> {
    verified_class(temp, classes, |old, new| shape::only_string_changed(old, new, before, after))
}

pub(crate) fn verified_class(
    temp: &Path,
    classes: &Path,
    verify: impl FnOnce(&[u8], &[u8]) -> bool,
) -> Option<(std::path::PathBuf, Vec<u8>)> {
    // A file can contain both top-level functions and classes. Compare every
    // emitted class with the restored whole build, including generated siblings.
    // Only one may differ, and a new output has no reference to compare against.
    let mut changed = None;
    super::visit(temp, Path::new(""), &mut |path, meta| {
        if meta.is_file() {
            if path.starts_with("META-INF")
                && path.extension().is_some_and(|x| x == "kotlin_module")
            {
                return Ok(());
            }
            if !path.extension().is_some_and(|x| x == "class") {
                return Err(std::io::Error::other("unexpected Kotlin edit output"));
            }
            let dest = classes.join(path);
            let old = fs::read(&dest)?;
            let new = fs::read(temp.join(path))?;
            if old != new {
                if changed.is_some() {
                    return Err(std::io::Error::other("multiple changed Kotlin classes"));
                }
                changed = Some((dest, old, new));
            }
        }
        Ok(())
    })
    .ok()?;
    let (dest, old, new) = changed?;
    // A Utf8 entry can be shared between a runtime string and e.g. a
    // declaration name. Check what other classes see as well as the bytes.
    if !verify(&old, &new)
        || shape::class(&old).ok()?? != shape::class(&new).ok()??
    {
        return None;
    }
    Some((dest, new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Ver;

    #[test]
    fn restart_requires_the_original_source_context_and_complete_tree() {
        let at = std::env::temp_dir().join(unique());
        let seed = at.join(REFERENCE);
        let source = |value: &str| Source {
            path: "Screen.kt".into(),
            text: format!(r#"fun show(): String = "{value}""#),
            context: "inputs".into(),
        };
        put(&at.join("kotlin/Screen.class"), b"whole").unwrap();
        put(&at.join("names"), b"lookups").unwrap();
        let record = source("old").save_reference(&at, "session", 1).unwrap();
        let mut next = source("new");
        assert_eq!(
            next.reference(&at, &record),
            Some(("session".into(), "old".into(), "new".into()))
        );
        assert!(source("old").reference(&at, &record).is_none());
        assert!(next.reference(&at, &record[..3]).is_none());
        next.context.push('!');
        assert!(next.reference(&at, &record).is_none());
        next.context.pop();
        let tree = || crate::cache::copy_seed(&seed, &at.join("trial"), PARTS, 1);
        assert_eq!(tree().unwrap(), record[3]);
        put(&seed.join("kotlin/Screen.class"), b"other").unwrap();
        assert_ne!(tree().unwrap(), record[3]);
        put(&seed.join("input"), source("corrupt").text.as_bytes()).unwrap();
        assert!(next.reference(&at, &record).is_none());
        remove(&seed.join("names")).unwrap();
        assert!(tree().is_err());
        remove(&at).unwrap();
    }

    #[test]
    fn only_a_string_in_a_body_keeps_the_snapshot_of_its_own_result() {
        let at = std::env::temp_dir().join(unique());
        put(&at.join("kotlin/A.class"), b"class").unwrap();
        put(&at.join("names"), b"names").unwrap();
        let source = |text: &str| Source { path: "A.kt".into(), text: text.into(), context: "inputs".into() };
        let q = Msg::step("kotlin").with("arg", "-jdk-home").with("arg", "-Xcommon-sources=A.kt").with("source", "A.kt");
        let edit = |old: &str, new: &str| {
            let mut history = History::default();
            history.remember(&at, "whole".into(), false, Some(source(old)), vec![]);
            history.snapshot("whole", "whole.snap".into());
            // The last build is another one, whose classes may differ.
            history.remember(&at, "other".into(), false, None, vec![]);
            history.snapshot("other", "other.snap".into());
            assert_eq!(history.restore(&at, "other").unwrap().unwrap().1.as_deref(), Some("other.snap"));
            history.prepare(&at, &source(new), &q).unwrap().unwrap().1
        };
        assert_eq!(edit(r#"fun f(): String = "old""#, r#"fun f(): String = "new""#).as_deref(), Some("whole.snap"));
        assert_eq!(edit(r#"val zone: Zone = Zone.of("old")"#, r#"val zone: Zone = Zone.of("new")"#), None);
        remove(&at).unwrap();
    }

    #[test]
    fn a_string_edit_requires_every_other_output_to_match() {
        // Minimal class with a single CONSTANT_String and no members.
        let class = |name: u8, value: &[u8; 3]| {
            let mut bytes = b"\xca\xfe\xba\xbe\0\0\0=\0\x07\x01\0\x01".to_vec();
            bytes.push(name);
            bytes.extend(b"\x07\0\x01\x01\0\x10java/lang/Object\x07\0\x03");
            bytes.extend(b"\x01\0\x03");
            bytes.extend(value);
            bytes.extend(b"\x08\0\x05\0\x21\0\x02\0\x04");
            bytes.extend([0; 8]); // interfaces, fields, methods, attributes
            bytes
        };
        let root = std::env::temp_dir().join(unique());
        let whole = root.join("whole");
        let trial = root.join("trial");
        let check = || checked_class(&trial, &whole, "old", "new");
        for dir in [&whole, &trial] {
            put(&dir.join("A.class"), &class(b'A', b"old")).unwrap();
            put(&dir.join("B.class"), &class(b'B', b"old")).unwrap();
        }
        assert!(check().is_none());
        let new = class(b'A', b"new");
        put(&trial.join("A.class"), &new).unwrap();
        assert_eq!(check(), Some((whole.join("A.class"), new)));
        // Even two otherwise valid string changes are ambiguous.
        put(&trial.join("B.class"), &class(b'B', b"new")).unwrap();
        assert!(check().is_none());
        put(&trial.join("B.class"), &class(b'B', b"old")).unwrap();
        put(&trial.join("C.class"), &class(b'C', b"old")).unwrap();
        assert!(check().is_none());
        remove(&trial.join("C.class")).unwrap();
        for dir in [&whole, &trial] {
            put(&dir.join("extra.txt"), b"same").unwrap();
        }
        assert!(check().is_none());
        remove(&root).unwrap();
    }

    #[test]
    fn input_key_excludes_only_the_edited_source_digest() {
        let root = std::env::temp_dir().join(unique());
        let path = root.join("Label.kt");
        let name = s(&path);
        let mut r = Rec {
            key: "compiler".into(),
            files: [
                (name.clone(), String::new()),
                ("Other.kt".into(), "a".into()),
            ]
            .into(),
            saw: vec![(
                ":model kotlin".into(),
                Ver {
                    all: "original".into(),
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        let q = Msg::step("kotlin")
            .with("source", &name)
            .with("source", "Other.kt");
        let jars = ["a".into(), "b".into()];
        let write = |r: &mut Rec, text: &str| {
            put(&path, text.as_bytes()).unwrap();
            r.files.insert(
                name.clone(),
                blake3::hash(text.as_bytes()).to_hex()[..32].into(),
            );
        };
        write(&mut r, "first");
        let context = Source::read(&name, &r, &q, &jars).unwrap().context;
        let original = super::super::key(&r, &q);
        write(&mut r, "second");
        let current = |r: &Rec| Source::read(&name, r, &q, &jars).unwrap().context;
        assert_eq!(context, current(&r));
        assert_ne!(original, super::super::key(&r, &q));
        assert_ne!(
            context,
            Source::read(&name, &r, &q, &["b".into(), "a".into()])
                .unwrap()
                .context
        );
        assert_ne!(
            context,
            Source::read(
                &name,
                &r,
                &q.clone().with("plugin-option", "changed"),
                &jars
            )
            .unwrap()
            .context
        );
        for change in ["compiler", "other", "dependency", "membership"] {
            let mut modified = r.clone();
            match change {
                "compiler" => modified.key.push('2'),
                "other" => modified.files.get_mut("Other.kt").unwrap().push('2'),
                "dependency" => modified.saw[0].1.all.push('2'),
                _ => {
                    modified.files.remove("Other.kt");
                }
            }
            assert_ne!(context, current(&modified));
        }
        fs::write(&path, b"stale").unwrap();
        assert!(Source::read(&name, &r, &q, &jars).is_none());
        remove(&root).unwrap();
    }
}
