//! D8 reports a Kotlin metadata rewrite failure for each program class it
//! processes. A partial invocation says nothing about the classes it kept.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const REWRITE: &str = ": Unexpected error during rewriting of Kotlin metadata for class '";

// The first line names the origin and class, followed by a long stack trace
// shared by many classes. Store each distinct trace once, with module-relative
// origins so a local seed can be used from a different output directory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    traces: BTreeMap<String, Vec<String>>,
    hints: BTreeSet<String>,
}

fn class(line: &str) -> Option<&str> {
    let (origin, _) = line.split_once(REWRITE)?;
    let (_, path) = origin.rsplit_once(':')?;
    path.ends_with(".class").then_some(path)
}

impl Metadata {
    // D8 identifies the class in a rewrite failure, but the version
    // explanation belongs to the invocation. With two distinct versions
    // we cannot know which hint to drop when a class disappears.
    pub fn unambiguous(&self) -> bool {
        self.hints.iter().filter(|h| h.starts_with("D8 ")).count() <= 1
    }

    pub fn is_empty(&self) -> bool {
        self.traces.is_empty()
    }

    pub fn collect<'a>(at: &Path, notes: impl Iterator<Item = &'a str>) -> Option<Box<Self>> {
        let mut result = Self::default();
        let prefix = at.to_string_lossy();
        for text in notes {
            if text.starts_with("An error occurred when parsing kotlin metadata.")
                || (text.starts_with("D8 ") && text.contains(" supports Kotlin metadata through "))
            {
                result.hints.insert(text.to_owned());
            } else if let Some(relative) = text
                .strip_prefix(prefix.as_ref())
                .and_then(|s| s.strip_prefix('/'))
            {
                let (line, trace) =
                    relative.split_at(relative.find('\n').unwrap_or(relative.len()));
                if class(line).is_some() {
                    result
                        .traces
                        .entry(trace.to_owned())
                        .or_default()
                        .push(line.to_owned());
                }
            }
        }
        (!result.traces.is_empty()).then(|| Box::new(result))
    }

    // The graph includes dependents that D8 visited as well as the explicit
    // changes and deletions. A full invocation replaces all prior diagnostics.
    pub fn retain(&mut self, changed: &BTreeSet<&str>) {
        self.traces.retain(|_, lines| {
            lines.retain(|line| class(line).is_some_and(|c| !changed.contains(c)));
            !lines.is_empty()
        });
        if self.traces.is_empty() {
            self.hints.clear();
        }
    }

    pub fn extend(&mut self, current: Self) {
        self.hints.extend(current.hints);
        for (trace, lines) in current.traces {
            self.traces.entry(trace).or_default().extend(lines);
        }
    }

    pub fn replay(&self, at: &Path, notes: &mut BTreeSet<String>) {
        notes.extend(self.hints.iter().cloned());
        for (trace, lines) in &self.traces {
            notes.extend(
                lines
                    .iter()
                    .map(|line| format!("{}/{line}{trace}", at.display())),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_versions_require_a_full_dex_even_when_one_class_is_kept() {
        let at = Path::new("/app");
        let a = format!("/app/kotlin:demo/A.class{REWRITE}demo.A':\ntrace");
        let b = format!("/app/kotlin:demo/B.class{REWRITE}demo.B':\ntrace");
        let v = "D8 9.3.16 supports Kotlin metadata through 2.4.0 but found 2.5.0.";
        let newer = v.replace("2.5.0", "2.6.0");
        let mixed = Metadata::collect(at, [a.as_str(), &b, v, &newer].into_iter()).unwrap();
        assert!(!mixed.unambiguous());
        let rebuilt = Metadata::collect(at, [b.as_str(), &newer].into_iter()).unwrap();
        assert!(rebuilt.unambiguous());
        let mut replayed = BTreeSet::new();
        rebuilt.replay(at, &mut replayed);
        assert_eq!(replayed, BTreeSet::from([b, newer]));
    }

    #[test]
    fn only_unchanged_classes_keep_their_exact_diagnostics() {
        let before = Path::new("/checkout:1/root/app");
        let after = Path::new("/another/app");
        let warning = |name: &str| {
            format!(
                "{}/kotlin:demo/{name}.class{REWRITE}demo.{name}':\ntrace\n\tat frame",
                before.display()
            )
        };
        let parser = "An error occurred when parsing kotlin metadata. See version information";
        let version = "D8 9.3.16 supports Kotlin metadata through 2.4.0 but found 2.5.0.";
        let a = warning("A");
        let b = warning("B");
        let mut kept = Metadata::collect(
            before,
            [a.as_str(), &b, parser, version, "unrelated"].into_iter(),
        )
        .unwrap();
        assert_eq!(kept.traces.len(), 1);
        kept.retain(&BTreeSet::from(["demo/A.class"]));
        let mut notes = BTreeSet::new();
        kept.replay(after, &mut notes);
        assert_eq!(
            notes,
            BTreeSet::from([
                parser.to_owned(),
                version.to_owned(),
                b.replace("/checkout:1/root", "/another")
            ])
        );
        kept.retain(&BTreeSet::from(["demo/B.class"]));
        notes.clear();
        kept.replay(after, &mut notes);
        assert!(notes.is_empty());
        assert!(Metadata::collect(before, [version, parser].into_iter()).is_none());
    }
}
