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
    /// `jar` or `aar`, which a classifier needs.
    pub kind: String,
    /// Its repository, unless Tandoor looks there anyway.
    pub repository: Option<String>,
    /// The graph only names the first repository that the original asks, not the one that has the file.
    pub guess: bool,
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
    fn new(
        group: &str,
        name: &str,
        version: &str,
        classifier: Option<&str>,
        kind: &str,
    ) -> Option<Self> {
        [Some(group), Some(name), Some(version), classifier]
            .into_iter()
            .flatten()
            .all(part)
            .then(|| Self {
                group: group.into(),
                name: name.into(),
                version: version.into(),
                classifier: classifier.map(Into::into),
                kind: kind.into(),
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
            return Self::new(g, n, v, c, kind).map(|a| Self { repository, ..a });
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
        let (rest, kind) = ["jar", "aar"]
            .iter()
            .find_map(|k| Some((rest.strip_suffix(k)?.strip_suffix('.')?, *k)))?;
        let classifier = match rest {
            "" => None,
            c => Some(c.strip_prefix('-')?),
        };
        Self::new(&group.replace('/', "."), name, version, classifier, kind)
    }

    /// The tags of rules_jvm_external. The address says which part of longer coordinates is the version.
    pub fn from_bazel(
        coordinates: &str,
        url: Option<&str>,
        repository: Option<&str>,
        file: Option<&str>,
    ) -> Option<Self> {
        let place = repository.map(|r| r.trim_end_matches('/'));
        let found = place
            .and_then(|r| Self::from_path(url?.strip_prefix(r)?.strip_prefix('/')?))
            .or_else(|| {
                let parts: Vec<_> = coordinates.split(':').collect();
                match parts[..] {
                    [g, n, v] => Self::new(g, n, v, None, "jar"),
                    [g, n, kind @ ("jar" | "aar"), v] => Self::new(g, n, v, None, kind),
                    _ => None,
                }
            })?;
        coordinates
            .starts_with(&format!("{}:{}:", found.group, found.name))
            .then(|| {
                // `v1/https/host/path/group/name/version/file` in the name of a downloaded file is where it came from.
                let folder = format!(
                    "/{}/{}/{}/",
                    found.group.replace('.', "/"),
                    found.name,
                    found.version
                );
                let from = file.and_then(|f| {
                    let (scheme, rest) = f.split_once("v1/")?.1.split_once('/')?;
                    let host = rest.split_once(&folder)?.0;
                    matches!(scheme, "http" | "https").then(|| format!("{scheme}://{host}"))
                });
                Self {
                    guess: from.is_none(),
                    repository: from.as_deref().or(place).and_then(other),
                    ..found
                }
            })
    }

    pub fn id(&self) -> String {
        format!("{}:{}", self.group, self.name)
    }

    pub fn at(&self) -> String {
        format!("{}:{}", self.id(), self.version)
    }

    fn filename(&self) -> String {
        let suffix = self
            .classifier
            .as_ref()
            .map_or(String::new(), |c| format!("-{c}"));
        format!("{}-{}{suffix}.{}", self.name, self.version, self.kind)
    }

    /// Leaves out what its POM asks for: the original graph says what else is on the class path.
    pub fn xdl(&self) -> String {
        use tandoor_xdl::syntax::quote;
        let file = self.classifier.as_ref().map_or(String::new(), |c| {
            format!(
                ", artifactType {}, classifier {}",
                quote(&self.kind),
                quote(c)
            )
        });
        format!(
            "{{ library {}{file}, transitive false }}",
            quote(&self.at())
        )
    }
}

/// Every library that the original graph brings along, so that resolving again cannot drift to other versions.
#[derive(Default)]
pub(super) struct Pins {
    versions: BTreeMap<String, BTreeSet<String>>,
    /// Checksums by `group:name:version` and filename, including the classifier and extension.
    sums: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    /// `group:name:version` by the repository that alone may serve it.
    repositories: BTreeMap<String, BTreeSet<String>>,
    /// Repositories that are asked first, without a word on what they have.
    offered: BTreeSet<String>,
    /// The versions that the user chose with --maven.
    mapped: BTreeMap<String, String>,
}

impl Pins {
    pub fn add(&mut self, a: Artifact) {
        self.versions
            .entry(a.id())
            .or_default()
            .insert(a.version.clone());
        if let Some(sum) = &a.sha256 {
            self.sums
                .entry(a.at())
                .or_default()
                .entry(a.filename())
                .or_default()
                .insert(sum.to_lowercase());
        }
        if let Some(r) = a.repository.as_ref().filter(|_| a.guess) {
            self.offered.insert(r.clone());
        } else if let Some(r) = &a.repository {
            self.repositories
                .entry(r.clone())
                .or_default()
                .insert(a.at());
        }
    }

    pub fn offer(&mut self, repository: &str) {
        self.offered.extend(other(repository));
    }

    pub fn map(&mut self, coordinate: &str) {
        let (id, version) = coordinate.rsplit_once(':').expect("checked coordinate");
        self.versions
            .entry(id.into())
            .or_default()
            .insert(version.into());
        self.mapped.insert(id.into(), version.into());
    }

    /// A version that the user asks for cannot stand beside another one, because a class path holds one of them.
    pub fn check(&self) -> Result<(), String> {
        for (at, files) in &self.sums {
            if let Some((file, _)) = files.iter().find(|(_, sums)| sums.len() > 1) {
                return Err(format!(
                    "the original graph gives conflicting checksums for {at} ({file})"
                ));
            }
        }
        for (id, version) in &self.mapped {
            if let Some(other) = self.versions[id].iter().find(|v| *v != version) {
                return Err(format!("--maven asks for {id}:{version}, but the original graph also uses {id}:{other}. Map it to one version"));
            }
        }
        Ok(())
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.versions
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
        if !self.repositories.is_empty() || !self.offered.is_empty() {
            // The last entries are for the parent POMs that such libraries have in the same place.
            let mut all: Vec<_> = self
                .repositories
                .iter()
                .map(|(url, only)| {
                    let only: Vec<_> = only.iter().map(|o| quote(o)).collect();
                    format!(
                        "{{ url {}, only [{}], exclusive true }}",
                        quote(url),
                        only.join(", ")
                    )
                })
                .collect();
            all.extend(self.offered.iter().map(|r| quote(r)));
            all.extend([":google".into(), ":mavenCentral".into()]);
            let left = self
                .repositories
                .keys()
                .filter(|r| !self.offered.contains(*r));
            all.extend(left.map(|r| quote(r)));
            text += &format!("repositories [{}]\n", all.join(", "));
        }
        let force: Vec<_> = self
            .versions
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
                    let kind = kind.to_ascii_lowercase();
                    of.starts_with(':')
                        && (kind.ends_with("time") || kind.ends_with("compile") || kind == "apt")
                })
            })
            .flat_map(|(_, l)| l)
            .filter(|n| !n.starts_with(':') && n.split(':').count() >= 3)
            .collect();
        // The solver may put several files under one key, or select different sets
        // on different classpaths and suffix the other keys with "#filename".
        let mut selected: BTreeMap<&str, Vec<&crate::lock::Entry>> = BTreeMap::new();
        for key in used {
            let at = key.split_once('#').map_or(key.as_str(), |(at, _)| at);
            selected
                .entry(at)
                .or_default()
                .extend(lock.libraries.get(key).into_iter().flatten());
        }
        let (mut same, mut bytes) = (0, 0);
        let (mut added, mut changed, mut differ) = (vec![], vec![], vec![]);
        let mut seen = BTreeSet::new();
        for (name, files) in selected {
            let mut p = name.splitn(3, ':');
            let id = format!("{}:{}", p.next().unwrap(), p.next().unwrap());
            let version = p.next().unwrap();
            let Some(want) = self.versions.get(&id) else {
                added.push(name);
                continue;
            };
            seen.insert(id.clone());
            if !want.contains(version) {
                changed.push(name);
                continue;
            }
            same += 1;
            let Some(expected) = self.sums.get(name) else {
                continue;
            };
            let mut matched = true;
            for (file, sums) in expected {
                let mut actual = files.iter().filter(|f| &f.file == file).peekable();
                if actual.peek().is_none() || !actual.all(|f| sums.contains(&f.sum)) {
                    differ.push(format!("{name}#{file}"));
                    matched = false;
                }
            }
            if matched {
                bytes += 1;
            }
        }
        let missing: Vec<_> = self
            .versions
            .keys()
            .filter(|id| !seen.contains(*id))
            .collect();
        json!({"sameVersion": same, "sameChecksum": bytes, "differentChecksum": differ,
               "differentVersion": changed, "added": added, "notUsed": missing,
               "conflicts": self.conflicts()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_come_from_what_each_tool_records() {
        let at = |a: Option<Artifact>| a.map(|a| (a.xdl(), a.repository));
        let lib = |s: &str| format!("{{ library \"{s}\", transitive false }}");
        let plain = |s: &str| Some((lib(s), None));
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
                Some((lib("a:c:1"), Some("https://example.com/m2".into()))),
            ),
            (
                "mvn:a:c:jar:osx:1",
                Some(("{ library \"a:c:1\", artifactType \"jar\", classifier \"osx\", transitive false }".into(), None)),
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
            None,
        );
        assert_eq!(native.unwrap().classifier.as_deref(), Some("native"));
        assert!(Artifact::from_bazel("g:n:1.4:native", None, None, None).is_none());
        assert!(Artifact::from_bazel(
            "x:n:1",
            Some(&format!("{repo}/g/n/1/n-1.jar")),
            Some(repo),
            None
        )
        .is_none());
    }

    #[test]
    fn only_the_name_of_a_download_proves_its_repository() {
        let own = "https://own.example/m2";
        let at = |file| {
            let url = format!("{own}/g/h/n/1/n-1.jar");
            let a = Artifact::from_bazel("g.h:n:1", Some(&url), Some(own), file).unwrap();
            (a.repository, a.guess)
        };
        assert_eq!(at(None), (Some(own.into()), true));
        let central = "@@m//:v1/https/repo1.maven.org/maven2/g/h/n/1/n-1.jar";
        assert_eq!(at(Some(central)), (None, false));
        let other = "@@m//:v1/https/a.example/x/g/h/n/1/n-1.jar";
        assert_eq!(at(Some(other)), (Some("https://a.example/x".into()), false));
    }

    #[test]
    fn checks_each_classifier_even_when_the_lock_splits_them_across_classpaths() {
        let mut pins = Pins::default();
        let artifact = |classifier, sum: &str| Artifact {
            sha256: Some(sum.into()),
            ..Artifact::new("g", "n", "1", classifier, "jar").unwrap()
        };
        pins.add(artifact(None, "AB"));
        pins.add(artifact(Some("native"), "CD"));
        pins.check().unwrap();

        let entry = |file: &str, sum: &str| crate::lock::Entry {
            file: file.into(),
            sum: sum.into(),
            from: String::new(),
            at: None,
        };
        let mut lock = Lock::default();
        lock.lists.insert("compile :a".into(), vec!["g:n:1".into()]);
        lock.libraries
            .insert("g:n:1".into(), vec![entry("n-1.jar", "ab")]);
        let native = "g:n:1#n-1-native.jar";
        assert_eq!(pins.compare(&lock)["differentChecksum"], json!([native]));
        // A correct checksum for the plain JAR cannot also verify its classifier.
        lock.libraries
            .get_mut("g:n:1")
            .unwrap()
            .push(entry("n-1-native.jar", "ab"));
        let got = pins.compare(&lock);
        assert_eq!(got["differentChecksum"], json!([native]));
        assert_eq!(got["sameChecksum"], 0);
        lock.libraries.get_mut("g:n:1").unwrap().pop();
        lock.lists.insert("runtime :b".into(), vec![native.into()]);
        lock.libraries
            .insert(native.into(), vec![entry("n-1-native.jar", "ef")]);
        let got = pins.compare(&lock);
        assert_eq!(got["differentVersion"], json!([]));
        assert_eq!(got["differentChecksum"], json!([native]));
        lock.libraries
            .insert(native.into(), vec![entry("n-1-native.jar", "cd")]);
        let got = pins.compare(&lock);
        assert_eq!(got["differentChecksum"], json!([]));
        assert_eq!(got["sameVersion"], 1);
        assert_eq!(got["sameChecksum"], 1);

        pins.add(artifact(Some("native"), "ef"));
        assert!(pins.check().unwrap_err().contains("n-1-native.jar"));
    }

    #[test]
    fn conflicting_versions_are_reported_and_not_forced() {
        let mut pins = Pins::default();
        for v in ["1", "2"] {
            pins.add(Artifact::new("g", "two", v, None, "jar").unwrap());
        }
        pins.add(Artifact {
            sha256: Some("AB".into()),
            repository: Some("https://own.example/m2".into()),
            ..Artifact::new("g", "one", "1", None, "jar").unwrap()
        });
        assert_eq!(pins.conflicts(), ["g:two (1, 2)"]);
        // Nobody else may serve what the original takes from a place of its own.
        assert_eq!(pins.xdl(), "repositories [{ url \"https://own.example/m2\", only [\"g:one:1\"], exclusive true }, :google, :mavenCentral, \"https://own.example/m2\"]\nforce [\"g:one:1\"]\n");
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
