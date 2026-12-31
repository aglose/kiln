//! What a Bazel or Buck2 graph says about libraries from Maven repositories, and whether the lock ended up with the same files.
use crate::Lock;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Artifact {
    pub group: String,
    pub name: String,
    pub version: String,
    pub classifier: Option<String>,
    /// Its repository, unless Tandoor looks there anyway.
    pub repository: Option<String>,
    pub sha256: Option<String>,
}

const KNOWN: [&str; 9] = [
    "https://repo1.maven.org/maven2",
    "https://repo.maven.apache.org/maven2",
    "https://maven-central.storage.googleapis.com/maven2",
    "https://maven-central.storage-download.googleapis.com/maven2",
    "https://maven.google.com",
    "https://dl.google.com/android/maven2",
    "https://dl.google.com/dl/android/maven2",
    "http://repo1.maven.org/maven2",
    "http://central.maven.org/maven2",
];

fn part(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn other(repository: &str) -> Option<String> {
    let r = repository.trim_end_matches('/');
    (!KNOWN.contains(&r)).then(|| r.to_string())
}

impl Artifact {
    fn new(group: &str, name: &str, version: &str, classifier: Option<&str>) -> Option<Self> {
        [Some(group), Some(name), Some(version), classifier]
            .into_iter()
            .flatten()
            .all(part)
            .then(|| Self {
                group: group.into(),
                name: name.into(),
                version: version.into(),
                classifier: classifier.map(Into::into),
                ..Self::default()
            })
    }

    /// Buck2's `mvn:[repository:]group:name:type[:classifier]:version`, or a file in a repository that everybody uses.
    pub fn from_url(url: &str) -> Option<Self> {
        if let Some(mut rest) = url.strip_prefix("mvn:") {
            let mut repository = None;
            if rest.starts_with("http") {
                let at = rest.find("://")? + 3;
                let end = at + rest[at..].find(':')?;
                // A port belongs to the address.
                if rest[end + 1..].starts_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                repository = other(&rest[..end]);
                rest = &rest[end + 1..];
            }
            let parts: Vec<_> = rest.split(':').collect();
            let (g, n, kind, c, v) = match parts[..] {
                [g, n, kind, v] => (g, n, kind, None, v),
                [g, n, kind, c, v] => (g, n, kind, Some(c), v),
                _ => return None,
            };
            if !matches!(kind, "jar" | "aar") {
                return None;
            }
            return Self::new(g, n, v, c).map(|a| Self { repository, ..a });
        }
        KNOWN
            .iter()
            .find_map(|r| Self::from_path(url.strip_prefix(r)?.strip_prefix('/')?))
    }

    /// `com/example/lib/1.0/lib-1.0-classifier.jar`
    fn from_path(path: &str) -> Option<Self> {
        let mut parts = path.rsplitn(4, '/');
        let (file, version, name, group) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let rest = file
            .strip_prefix(name)?
            .strip_prefix('-')?
            .strip_prefix(version)?;
        let rest = rest
            .strip_suffix(".jar")
            .or_else(|| rest.strip_suffix(".aar"))?;
        let classifier = match rest {
            "" => None,
            c => Some(c.strip_prefix('-')?),
        };
        Self::new(&group.replace('/', "."), name, version, classifier)
    }

    /// The tags of rules_jvm_external. The address says which part of longer coordinates is the version.
    pub fn from_bazel(
        coordinates: &str,
        url: Option<&str>,
        repository: Option<&str>,
    ) -> Option<Self> {
        let place = repository.map(|r| r.trim_end_matches('/'));
        let found = place
            .and_then(|r| Self::from_path(url?.strip_prefix(r)?.strip_prefix('/')?))
            .or_else(|| {
                let parts: Vec<_> = coordinates.split(':').collect();
                match parts[..] {
                    [g, n, v] | [g, n, "jar" | "aar", v] => Self::new(g, n, v, None),
                    _ => None,
                }
            })?;
        coordinates
            .starts_with(&format!("{}:{}:", found.group, found.name))
            .then(|| Self {
                repository: place.and_then(other),
                ..found
            })
    }

    pub fn id(&self) -> String {
        format!("{}:{}", self.group, self.name)
    }

    /// `alone` leaves out what its POM asks for.
    pub fn xdl(&self, alone: bool) -> String {
        let at = tandoor_xdl::syntax::quote(&format!("{}:{}", self.id(), self.version));
        let mut more = String::new();
        if let Some(c) = &self.classifier {
            more += &format!(", classifier {}", tandoor_xdl::syntax::quote(c));
        }
        if alone {
            more += ", transitive false";
        }
        if more.is_empty() {
            at
        } else {
            format!("{{ library {at}{more} }}")
        }
    }
}

/// Every library that the original graph brings along, so that resolving again cannot drift to other versions.
#[derive(Default)]
pub(super) struct Pins(
    BTreeMap<String, BTreeSet<String>>,
    BTreeMap<String, BTreeSet<String>>,
    BTreeSet<String>,
);

impl Pins {
    pub fn add(&mut self, a: Artifact) {
        self.0.entry(a.id()).or_default().insert(a.version.clone());
        if let Some(sum) = &a.sha256 {
            let at = format!("{}:{}", a.id(), a.version);
            self.1.entry(at).or_default().insert(sum.to_lowercase());
        }
    }

    pub fn repository(&mut self, a: &Artifact) {
        self.2.extend(a.repository.clone());
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, v)| v.len() > 1)
            .map(|(id, v)| {
                format!(
                    "{id} ({})",
                    v.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            })
            .collect()
    }

    pub fn xdl(&self) -> String {
        use tandoor_xdl::syntax::quote;
        let mut text = String::new();
        if !self.2.is_empty() {
            let more: Vec<_> = self.2.iter().map(|r| quote(r)).collect();
            text += &format!(
                "repositories [:google, :mavenCentral, {}]\n",
                more.join(", ")
            );
        }
        let force: Vec<_> = self
            .0
            .iter()
            .filter(|(_, v)| v.len() == 1)
            .map(|(id, v)| quote(&format!("{id}:{}", v.first().unwrap())))
            .collect();
        if !force.is_empty() {
            text += &format!("force [{}]\n", force.join(", "));
        }
        text
    }

    /// Compares the class paths of the new lock with the original graph, by version and, where both know it, by checksum.
    pub fn compare(&self, lock: &Lock) -> Value {
        let used: BTreeSet<&String> = lock
            .lists
            .iter()
            .filter(|(k, _)| {
                k.split_once(' ').is_some_and(|(kind, of)| {
                    of.starts_with(':') && kind.to_ascii_lowercase().ends_with("time")
                        || of.starts_with(':') && kind.to_ascii_lowercase().ends_with("compile")
                })
            })
            .flat_map(|(_, l)| l)
            .filter(|n| !n.starts_with(':') && n.split(':').count() >= 3)
            .collect();
        let (mut same, mut bytes) = (0, 0);
        let (mut added, mut changed, mut differ) = (vec![], vec![], vec![]);
        let mut seen = BTreeSet::new();
        for name in used {
            let mut p = name.splitn(3, ':');
            let id = format!("{}:{}", p.next().unwrap(), p.next().unwrap());
            let version = p.next().unwrap();
            let Some(want) = self.0.get(&id) else {
                added.push(name.clone());
                continue;
            };
            seen.insert(id.clone());
            if !want.contains(version) {
                changed.push(name.clone());
                continue;
            }
            same += 1;
            let (Some(sums), Some(files)) = (self.1.get(name), lock.libraries.get(name)) else {
                continue;
            };
            if files.iter().any(|f| sums.contains(&f.sum)) {
                bytes += 1;
            } else {
                differ.push(name.clone());
            }
        }
        let missing: Vec<_> = self.0.keys().filter(|id| !seen.contains(*id)).collect();
        json!({"sameVersion": same, "sameChecksum": bytes, "differentChecksum": differ,
               "differentVersion": changed, "added": added, "notUsed": missing})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_come_from_what_each_tool_records() {
        let at = |a: Option<Artifact>| a.map(|a| (a.xdl(false), a.repository));
        let plain = |s: &str| Some((format!("\"{s}\""), None));
        for (url, want) in [
            ("mvn:junit:junit:jar:4.13.2", plain("junit:junit:4.13.2")),
            (
                "mvn:https://maven.google.com:a.b:c:aar:1.0",
                plain("a.b:c:1.0"),
            ),
            (
                "https://repo1.maven.org/maven2/a/b/c/1.0/c-1.0.jar",
                plain("a.b:c:1.0"),
            ),
            (
                "mvn:https://example.com/m2:a:c:jar:1",
                Some(("\"a:c:1\"".into(), Some("https://example.com/m2".into()))),
            ),
            (
                "mvn:a:c:jar:osx:1",
                Some(("{ library \"a:c:1\", classifier \"osx\" }".into(), None)),
            ),
            ("mvn:https://example.com:8080/m2:a:c:jar:1", None),
            ("mvn:a:c:exe:1", None),
            ("mvn:a:c:jar:+", None),
            ("https://example.com/c-1.0.jar", None),
            (
                "https://repo1.maven.org/maven2/a/b/c/1.0/other-1.0.jar",
                None,
            ),
        ] {
            assert_eq!(at(Artifact::from_url(url)), want, "{url}");
        }
        let repo = "https://repo.maven.apache.org/maven2";
        let native = Artifact::from_bazel(
            "g.h:n:1.4:native",
            Some(&format!("{repo}/g/h/n/1.4/n-1.4-native.jar")),
            Some(repo),
        );
        assert_eq!(native.unwrap().classifier.as_deref(), Some("native"));
        assert!(Artifact::from_bazel("g:n:1.4:native", None, None).is_none());
        assert!(
            Artifact::from_bazel("x:n:1", Some(&format!("{repo}/g/n/1/n-1.jar")), Some(repo))
                .is_none()
        );
    }

    #[test]
    fn conflicting_versions_are_reported_and_not_forced() {
        let mut pins = Pins::default();
        for v in ["1", "2"] {
            pins.add(Artifact::new("g", "two", v, None).unwrap());
        }
        pins.add(Artifact {
            sha256: Some("AB".into()),
            ..Artifact::new("g", "one", "1", None).unwrap()
        });
        assert_eq!(pins.conflicts(), ["g:two (1, 2)"]);
        assert_eq!(pins.xdl(), "force [\"g:one:1\"]\n");
        let mut lock = Lock::default();
        lock.lists.insert(
            "runtime :a".into(),
            vec![
                ":b".into(),
                "g:one:1".into(),
                "g:new:1".into(),
                "g:two:3".into(),
            ],
        );
        lock.lists.insert("tool".into(), vec!["g:tool:1".into()]);
        lock.libraries.insert(
            "g:one:1".into(),
            vec![crate::lock::Entry {
                file: "one-1.jar".into(),
                sum: "ab".into(),
                from: String::new(),
                at: None,
            }],
        );
        let got = pins.compare(&lock);
        assert_eq!(
            (&got["sameVersion"], &got["sameChecksum"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(
            (&got["added"], &got["differentVersion"]),
            (&json!(["g:new:1"]), &json!(["g:two:3"]))
        );
    }
}
