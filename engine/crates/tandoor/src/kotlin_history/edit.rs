//! An isolated Kotlin compile for edits to string literals in function bodies.
//! The previous whole-target build is the authority for resolution. The
//! isolated compiler may see extra platform declarations on its class path,
//! so never accept a changed reference, instruction or declaration from it.
use super::inputs;
use crate::{
    engine::{hash, s, Engine, Rec, Res},
    files::{self, err, put, remove, unique},
    shape,
    worker::Msg,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

/// What a whole compile was made from, beside its outputs, so that the first
/// edit after it or after a restart has something to compare with.
#[derive(Serialize, Deserialize)]
struct Reference {
    /// Compiler, arguments, class path and the names of all sources.
    context: String,
    /// The classes and lookups that belong to it.
    outputs: String,
    /// Warnings of the whole compile. An isolated one repeats those that stay.
    notes: Vec<String>,
    /// Hash and text of every source.
    files: BTreeMap<String, (String, String)>,
}

/// One edit of one plain string between a whole result and the sources now.
pub struct Edit {
    reference: Reference,
    path: String,
    before: String,
    after: String,
}

const FILE: &str = "whole.json";
const LIMIT: usize = 64 << 10;

fn context(r: &Rec, q: &Msg, jars: &[String]) -> String {
    let names = Rec {
        key: r.key.clone(),
        files: r.files.keys().map(|p| (p.clone(), String::new())).collect(),
        saw: r.saw.clone(),
        ..Default::default()
    };
    hash(std::iter::once(&inputs(&names, q)).chain(jars))
}

fn text(path: &str, digest: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    (blake3::hash(text.as_bytes()).to_hex()[..32] == *digest).then_some(text)
}

impl Reference {
    /// The single file that differs, if everything else is as it was.
    fn edit(self, r: &Rec, context: &str) -> Option<Edit> {
        if self.context != context || !self.files.keys().eq(r.files.keys()) {
            return None;
        }
        let mut changed = r.files.iter().filter(|(p, h)| self.files[*p].0 != **h);
        let (path, digest) = changed.next()?;
        if changed.next().is_some() || !path.ends_with(".kt") || path.contains([',', ':']) {
            return None;
        }
        let old = &self.files[path].1;
        if old.len() > LIMIT || self.notes.iter().any(|n| n.contains(path.as_str())) {
            return None;
        }
        let (before, after) = shape::string_edit(old, &text(path, digest)?)?;
        Some(Edit { path: path.clone(), before, after, reference: self })
    }
}

impl Engine {
    fn whole_outputs(&self, at: &Path) -> Res<String> {
        let mut parts = vec![self.content(&at.join("names"))?];
        for (name, digest) in self.hashes.tree(&at.join("kotlin"))? {
            parts.extend([name, digest.to_hex().to_string()]);
        }
        Ok(hash(parts))
    }

    /// After a successful whole compile. Without this file the next edit is
    /// compiled whole as well, so a failure here is no error.
    pub fn keep_whole(&self, at: &Path, r: &Rec, q: &Msg, jars: &[String], notes: Vec<String>) {
        let files = r.files.iter().map(|(p, h)| Some((p.clone(), (h.clone(), text(p, h)?))));
        if let (Some(files), Ok(outputs)) = (files.collect(), self.whole_outputs(at)) {
            write(at, &Reference { context: context(r, q, jars), outputs, notes, files });
        }
    }

    /// The previous whole result may have been touched, or belong to another
    /// compiler or class path. Then there is nothing to compare an edit with.
    pub fn whole_edit(&self, at: &Path, r: &Rec, q: &Msg, jars: &[String]) -> Option<Edit> {
        let reference: Reference = serde_json::from_slice(&fs::read(at.join(FILE)).ok()?).ok()?;
        let edit = reference.edit(r, &context(r, q, jars))?;
        (self.whole_outputs(at).ok()? == edit.reference.outputs).then_some(edit)
    }

    /// All but one string is as in the whole result, warnings included. So the
    /// next edit can be compared with this one.
    pub fn keep_edited(&self, at: &Path, r: &Rec, edit: Edit) {
        let Edit { mut reference, path, .. } = edit;
        let digest = &r.files[&path];
        if let (Some(text), Ok(outputs)) = (text(&path, digest), self.whole_outputs(at)) {
            reference.files.insert(path, (digest.clone(), text));
            reference.outputs = outputs;
            write(at, &reference);
        }
    }

    pub fn forget_whole(&self, at: &Path) -> Res {
        remove(&at.join(FILE))
    }

    /// Try in a fresh destination. A diagnostic, an unexpected file or an
    /// unrecognized class difference means we need the full compiler and
    /// its diagnostics. Never publish the partial .kotlin_module or lookups.
    pub fn kotlin_string_edit(&self, at: &Path, q: &Msg, edit: &Edit) -> Res<Option<Msg>> {
        let Edit { reference, path, before, after } = edit;
        let session = reference.context.clone();
        let classes = at.join("kotlin");
        let worker = self.worker()?;
        let temp = at.join(format!(".edit-{}", unique()));
        fs::create_dir(&temp).map_err(err(&temp))?;
        let mut single = q.clone();
        // The whole compiler has already linked expect/actual declarations.
        // This file has neither. Compile it against the linked JVM classes
        // without creating a second frontend session for a shared fragment.
        single.0.retain(|(k, v)| match k.as_str() {
            "source" | "out" | "names" => false,
            "arg" => {
                !matches!(v.as_str(), "-Xmulti-platform" | "-Xexpect-actual-classes")
                    && !v.starts_with("-Xcommon-sources=")
                    && !v.starts_with("-Xfragment")
            }
            _ => true,
        });
        let single = single
            .with("source", path)
            .with("out", s(&temp))
            .with("lib", s(&classes))
            .with("edit-session", &session)
            .with("arg", format!("-Xfriend-paths={}", classes.display()));
        let trial = worker.call(single);
        let replacement = if trial.is_ok_and(|a| a.notes.is_empty()) {
            checked_class(&temp, &classes, before, after)
        } else {
            None
        };
        remove(&temp)?;
        let Some((dest, bytes)) = replacement else {
            return Ok(None);
        };
        put(&dest, &bytes)?;
        self.notes.lock().unwrap().extend(reference.notes.iter().cloned());
        // Keep the snapshot on the exact same compiler loader. Other
        // modules can have Metro in the lock even when this one does not.
        Ok(Some(
            Msg::default()
                .all("compiler", q.list("compiler"))
                .all("plugin", q.list("plugin"))
                .with("edit-session", session),
        ))
    }
}

fn write(at: &Path, reference: &Reference) {
    if let Ok(data) = serde_json::to_vec(reference) {
        let _ = files::write(&at.join(FILE), &data);
    }
}

fn checked_class(
    temp: &Path,
    classes: &Path,
    before: &str,
    after: &str,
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
    if !shape::only_string_changed(&old, &new, before, after)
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
    fn only_one_string_may_differ_from_the_whole_compile() {
        let root = std::env::temp_dir().join(unique());
        let (path, other) = (root.join("Label.kt"), root.join("Other.kt"));
        let mut r = Rec {
            key: "compiler".into(),
            saw: vec![(":model kotlin".into(), Ver { all: "original".into(), ..Default::default() })],
            ..Default::default()
        };
        let q = Msg::step("kotlin").with("source", s(&path)).with("source", s(&other));
        let jars = ["a".to_string(), "b".into()];
        let write = |r: &mut Rec, path: &Path, text: &str| {
            put(path, text.as_bytes()).unwrap();
            r.files.insert(s(path), blake3::hash(text.as_bytes()).to_hex()[..32].into());
        };
        write(&mut r, &path, "fun label(): String = \"first\"");
        write(&mut r, &other, "fun other(): String = \"a\"");
        let whole = |r: &Rec, notes: &[&str]| Reference {
            context: context(r, &q, &jars),
            outputs: String::new(),
            notes: notes.iter().map(|n| n.to_string()).collect(),
            files: r.files.iter().map(|(p, h)| (p.clone(), (h.clone(), text(p, h).unwrap()))).collect(),
        };
        let saved = serde_json::to_vec(&whole(&r, &["w: Other.kt:1:1 unused"])).unwrap();
        let reference = || serde_json::from_slice::<Reference>(&saved).unwrap();
        let edit = |r: &Rec, q: &Msg, jars: &[String]| reference().edit(r, &context(r, q, jars));
        assert!(edit(&r, &q, &jars).is_none(), "nothing changed");
        let own = format!("w: {}:1:1 unused", path.display());
        let warned = whole(&r, &[&own]);
        let original = r.clone();
        write(&mut r, &path, "fun label(): String = \"second\"");
        let found = edit(&r, &q, &jars).unwrap();
        assert_eq!((found.path, found.before, found.after), (s(&path), "first".into(), "second".into()));
        assert!(warned.edit(&r, &context(&r, &q, &jars)).is_none(), "its own warning may move");
        assert!(edit(&r, &q, &["b".into(), "a".into()]).is_none());
        assert!(edit(&r, &q.clone().with("plugin-option", "changed"), &jars).is_none());
        for change in ["compiler", "other", "dependency", "membership"] {
            let mut next = r.clone();
            match change {
                "compiler" => next.key.push('2'),
                "other" => next.files.get_mut(&s(&other)).unwrap().push('2'),
                "dependency" => next.saw[0].1.all.push('2'),
                _ => { next.files.remove(&s(&other)); }
            }
            assert!(edit(&next, &q, &jars).is_none(), "{change}");
        }
        // The text on disk is no longer what the step was planned with.
        fs::write(&path, b"stale").unwrap();
        assert!(edit(&r, &q, &jars).is_none());
        write(&mut r, &path, "fun renamed(): String = \"first\"");
        assert!(edit(&r, &q, &jars).is_none(), "a declaration changed");
        assert_ne!(original.files, r.files);
        remove(&root).unwrap();
    }
}
