//! A snapshot has a stable directory and logical name, but each artifact
//! (including the POM and classifiers) can have its own publication time.
use crate::model::Id;
use roxmltree::Node;
use std::collections::HashMap;

pub(crate) struct Snapshot {
    pub repo: usize,
    files: HashMap<String, String>,
    legacy: Option<(String, String)>,
}

fn child<'a, 'input>(n: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    n.children().find(|x| x.has_tag_name(name))
}
fn text<'a>(n: Node<'a, '_>, key: &str) -> Option<&'a str> {
    child(n, key)?.text().map(str::trim).filter(|s| !s.is_empty())
}

fn concrete(base: &str, value: &str) -> bool {
    let Some((time, number)) = value.strip_prefix(base).and_then(|s| s.split_once('-')) else { return false };
    time.len() == 15 && time.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'.' } else { b.is_ascii_digit() })
        && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
}

/// Also validate a lock read on a machine without Maven metadata.
pub fn pinned(name: &str, version: &str, logical: &str, path: &str) -> bool {
    if logical.contains(['/', '\\']) { return false; }
    let Some(base) = version.strip_suffix("SNAPSHOT") else { return false };
    let Some(suffix) = logical.strip_prefix(&format!("{name}-{version}")) else { return false };
    suffix.starts_with(['.', '-']) && path.strip_prefix(&format!("{name}-"))
        .and_then(|s| s.strip_suffix(suffix)).is_some_and(|v| concrete(base, v))
}

impl Snapshot {
    pub fn parse(repo: usize, id: &Id, version: &str, bytes: &[u8]) -> Result<Self, String> {
        let doc = roxmltree::Document::parse(std::str::from_utf8(bytes).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let root = doc.root_element();
        if !root.has_tag_name("metadata") || [("groupId", &*id.0), ("artifactId", &*id.1), ("version", version)]
            .iter().any(|(key, want)| text(root, key).is_some_and(|s| s != *want)) {
            return Err("metadata describes another component".into());
        }
        let base = version.strip_suffix("SNAPSHOT").ok_or("expected a snapshot")?;
        let versions = child(root, "versioning").ok_or("missing versioning")?;
        let mut result = Self { repo, files: HashMap::new(), legacy: None };
        if let Some(list) = child(versions, "snapshotVersions") {
            for entry in list.children().filter(|x| x.has_tag_name("snapshotVersion")) {
                let value = text(entry, "value").ok_or("missing snapshot value")?;
                if !concrete(base, value) { return Err(format!("unpinned or invalid snapshot value {value}")); }
                let ext = text(entry, "extension").ok_or("missing snapshot extension")?;
                let classifier = text(entry, "classifier").map_or(String::new(), |c| format!("-{c}"));
                let name = |v: &str| format!("{}-{v}{classifier}.{ext}", id.1);
                if result.files.insert(name(version), name(value)).is_some() {
                    return Err(format!("ambiguous snapshot for {}", name(version)));
                }
            }
            if result.files.is_empty() { return Err("empty snapshotVersions".into()); }
        } else {
            let old = child(versions, "snapshot").ok_or("missing snapshot timestamp")?;
            let time = text(old, "timestamp").ok_or("missing snapshot timestamp")?;
            let number = text(old, "buildNumber").ok_or("missing snapshot build number")?;
            let value = format!("{base}{time}-{number}");
            if !concrete(base, &value) { return Err("invalid snapshot timestamp or build number".into()); }
            result.legacy = Some((format!("{}-{version}", id.1), format!("{}-{value}", id.1)));
        }
        Ok(result)
    }

    pub fn file(&self, name: &str) -> Option<String> {
        if name.contains(['/', '\\']) || name.chars().any(char::is_whitespace) { return None; }
        if let Some((logical, actual)) = &self.legacy {
            return name.strip_prefix(logical).filter(|tail| tail.starts_with(['.', '-'])).map(|tail| format!("{actual}{tail}"));
        }
        self.files.get(name).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(body: &str) -> Result<Snapshot, String> {
        Snapshot::parse(1, &("example".into(), "lib".into()), "1-SNAPSHOT",
            format!("<metadata><versioning>{body}</versioning></metadata>").as_bytes())
    }
    #[test]
    fn pins_each_artifact_separately() {
        let s = parse("<snapshotVersions>
            <snapshotVersion><extension>pom</extension><value>1-20261021.131415-1</value></snapshotVersion>
            <snapshotVersion><extension>jar</extension><classifier>tests</classifier><value>1-20261022.131415-2</value></snapshotVersion>
            </snapshotVersions>").unwrap();
        assert_eq!(s.file("lib-1-SNAPSHOT.pom").unwrap(), "lib-1-20261021.131415-1.pom");
        assert_eq!(s.file("lib-1-SNAPSHOT-tests.jar").unwrap(), "lib-1-20261022.131415-2-tests.jar");
        assert!(s.file("lib-1-SNAPSHOT.jar").is_none());
    }
    #[test]
    fn legacy_requires_both_fields() {
        let s = parse("<snapshot><timestamp>20261201.010203</timestamp><buildNumber>12</buildNumber></snapshot>").unwrap();
        assert_eq!(s.file("lib-1-SNAPSHOT.aar").unwrap(), "lib-1-20261201.010203-12.aar");
        assert!(s.file("lib-1-SNAPSHOT/other").is_none());
        assert!(parse("<snapshot><timestamp>20261201.010203</timestamp></snapshot>").is_err());
    }
    #[test]
    fn rejects_unpinned_wrong_or_ambiguous_publications() {
        assert!(parse("").is_err());
        let entry = |v: &str| format!("<snapshotVersion><extension>jar</extension><value>{v}</value></snapshotVersion>");
        for v in ["1-SNAPSHOT", "2-20261021.131415-2", "1-../../a", "1-20261021.131415-x"] {
            assert!(parse(&format!("<snapshotVersions>{}</snapshotVersions>", entry(v))).is_err());
        }
        let ok = entry("1-20261021.131415-1");
        assert!(parse(&format!("<snapshotVersions>{ok}{ok}</snapshotVersions>")).is_err());
    }
}
