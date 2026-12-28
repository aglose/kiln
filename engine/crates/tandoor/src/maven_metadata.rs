//! `maven-metadata.xml`: what versions an artifact has, and which files a `-SNAPSHOT` version stands for right now.
//!
//! Both are read, changed and written back, as Maven and Gradle do it. A file that is about something else is refused, not replaced.
use roxmltree::{Document, Node};
use std::{fmt::Write, time::{SystemTime, UNIX_EPOCH}};

pub const FILE: &str = "maven-metadata.xml";

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> { n.children().find(|x| x.has_tag_name(name)) }
fn text<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> { child(n, name)?.text().map(str::trim).filter(|s| !s.is_empty()) }

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c { '&' => out.push_str("&amp;"), '<' => out.push_str("&lt;"), '>' => out.push_str("&gt;"), '"' => out.push_str("&quot;"), '\'' => out.push_str("&apos;"), c => out.push(c) }
    }
    out
}

/// The moment of a publication, to the second, in UTC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment(u64);
impl Moment {
    /// Now, or what `SOURCE_DATE_EPOCH` says, for a publication that can be repeated byte for byte.
    pub fn now() -> Result<Moment, String> {
        match std::env::var("SOURCE_DATE_EPOCH") {
            // The year must have four digits.
            Ok(v) => v.parse().ok().filter(|&s| s < 253_402_300_800).map(Moment).ok_or_else(|| "SOURCE_DATE_EPOCH must be a number of seconds since 1970".into()),
            Err(std::env::VarError::NotPresent) => SystemTime::now().duration_since(UNIX_EPOCH).map(|d| Moment(d.as_secs())).map_err(|e| e.to_string()),
            Err(e) => Err(format!("SOURCE_DATE_EPOCH: {e}")),
        }
    }
    fn parts(self) -> (String, String) {
        let (days, seconds) = (self.0 / 86400, self.0 % 86400);
        // Counted in years that begin in March, so that the odd day is the last one.
        let z = days + 719_468; let era = z / 146_097; let doe = z % 146_097; let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153; let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 }); let year = yoe + era * 400 + u64::from(month <= 2);
        (format!("{year:04}{month:02}{day:02}"), format!("{:02}{:02}{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60))
    }
    /// 20261225133700
    fn plain(self) -> String { let (d, t) = self.parts(); d + &t }
    /// 20261225.133700
    fn dotted(self) -> String { let (d, t) = self.parts(); format!("{d}.{t}") }
}

/// The metadata that a repository already has, if it is about this artifact and, in the folder of a version, about that.
fn about<'a, 'i>(doc: &'a Document<'i>, group: &str, artifact: &str, version: Option<&str>) -> Result<Option<Node<'a, 'i>>, String> {
    let root = doc.root_element();
    let other = |key: &str, want: &str| text(root, key).is_some_and(|s| s != want);
    if !root.has_tag_name("metadata") || other("groupId", group) || other("artifactId", artifact) || version.is_some_and(|v| other("version", v)) {
        return Err("it describes something else".into());
    }
    Ok(child(root, "versioning"))
}
fn parse(bytes: &[u8]) -> Result<Document<'_>, String> {
    Document::parse(std::str::from_utf8(bytes).map_err(|e| e.to_string())?.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

/// The metadata of all versions with this one added. `<latest>` and `<release>` are what was published last, as Maven and Gradle have it.
pub fn versions(old: Option<&[u8]>, group: &str, artifact: &str, version: &str, at: Moment) -> Result<String, String> {
    let (mut all, mut release): (Vec<String>, Option<String>) = (vec![], None);
    if let Some(old) = old {
        let doc = parse(old)?;
        if let Some(v) = about(&doc, group, artifact, None)? {
            release = text(v, "release").map(String::from);
            for n in child(v, "versions").into_iter().flat_map(|l| l.children()).filter(|x| x.has_tag_name("version")).filter_map(|n| n.text()).map(str::trim).filter(|s| !s.is_empty()) {
                if !all.iter().any(|o| o == n) { all.push(n.into()); }
            }
        }
    }
    if !all.iter().any(|o| o == version) { all.push(version.into()); }
    if !version.ends_with("-SNAPSHOT") { release = Some(version.into()); }
    let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <versioning>\n    <latest>{}</latest>\n", escape(group), escape(artifact), escape(version));
    if let Some(r) = release { let _ = writeln!(s, "    <release>{}</release>", escape(&r)); }
    s.push_str("    <versions>\n"); for v in &all { let _ = writeln!(s, "      <version>{}</version>", escape(v)); }
    let _ = write!(s, "    </versions>\n    <lastUpdated>{}</lastUpdated>\n  </versioning>\n</metadata>\n", at.plain());
    Ok(s)
}

/// A file of a snapshot: its classifier, its extension, the version in its name, and when it came.
type Entry = (String, String, String, String);

/// One publication of a `-SNAPSHOT` version.
pub struct Snapshot { number: u64, timestamp: String, updated: String, /// Such as 1.2-20261225.133700-3, which stands in the names of the files.
    pub value: String, kept: Vec<Entry> }
impl Snapshot {
    /// The one after what the repository has.
    pub fn next(old: Option<&[u8]>, group: &str, artifact: &str, version: &str, at: Moment) -> Result<Snapshot, String> {
        let base = version.strip_suffix("-SNAPSHOT").filter(|b| !b.is_empty()).ok_or_else(|| format!("{version} is not a snapshot of a version"))?;
        let (mut last, mut kept): (u64, Vec<Entry>) = (0, vec![]);
        if let Some(old) = old {
            let doc = parse(old)?;
            if let Some(v) = about(&doc, group, artifact, Some(version))? {
                let number = |s: &str| s.parse::<u64>().map_err(|_| format!("{s:?} is no build number"));
                if let Some(n) = child(v, "snapshot").and_then(|s| text(s, "buildNumber")) { last = number(n)?; }
                for e in child(v, "snapshotVersions").into_iter().flat_map(|l| l.children()).filter(|x| x.has_tag_name("snapshotVersion")) {
                    let get = |k: &str| text(e, k).unwrap_or_default().to_string(); let e = (get("classifier"), get("extension"), get("value"), get("updated"));
                    if let Some((_, n)) = e.2.strip_prefix(base).and_then(|s| s.strip_prefix('-')).and_then(|s| s.split_once('-')) { last = last.max(number(n)?); }
                    kept.push(e);
                }
            }
        }
        let number = last.checked_add(1).ok_or("the build number is too large")?; let timestamp = at.dotted();
        Ok(Snapshot { number, value: format!("{base}-{timestamp}-{number}"), timestamp, updated: at.plain(), kept })
    }
    /// The metadata in the folder of the version. Files that are not published again, such as sources, stay what they were.
    pub fn metadata(&self, group: &str, artifact: &str, version: &str, extensions: &[&str]) -> String {
        let new = extensions.iter().map(|e| (String::new(), e.to_string(), self.value.clone(), self.updated.clone()));
        let mut all: Vec<Entry> = new.chain(self.kept.iter().filter(|k| !(k.0.is_empty() && extensions.contains(&k.1.as_str()))).cloned()).collect(); all.sort();
        let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata modelVersion=\"1.1.0\">\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <version>{}</version>\n  <versioning>\n    <snapshot>\n      <timestamp>{}</timestamp>\n      <buildNumber>{}</buildNumber>\n    </snapshot>\n    <lastUpdated>{}</lastUpdated>\n    <snapshotVersions>\n", escape(group), escape(artifact), escape(version), self.timestamp, self.number, self.updated);
        for (classifier, extension, value, updated) in &all {
            s.push_str("      <snapshotVersion>\n");
            for (k, v) in [("classifier", classifier), ("extension", extension), ("value", value), ("updated", updated)] { if !v.is_empty() { let _ = writeln!(s, "        <{k}>{}</{k}>", escape(v)); } }
            s.push_str("      </snapshotVersion>\n");
        }
        s.push_str("    </snapshotVersions>\n  </versioning>\n</metadata>\n"); s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const AT: Moment = Moment(1_798_205_820);

    #[test]
    fn moments_are_written_as_maven_does() {
        for (s, plain) in [(0, "19700101000000"), (951_782_399, "20000228235959"), (951_782_400, "20000229000000"), (1_709_251_199, "20240229235959"), (1_798_205_820, "20261225133700"), (4_107_542_400, "21000301000000"), (253_402_300_799, "99991231235959")] { assert_eq!(Moment(s).plain(), plain); }
        assert_eq!(AT.dotted(), "20261225.133700");
    }
    #[test]
    fn versions_are_added_in_the_order_of_their_publication() {
        let one = versions(None, "g", "a", "2.0", AT).unwrap(); assert_eq!(one, versions(None, "g", "a", "2.0", AT).unwrap());
        let two = versions(Some(one.as_bytes()), "g", "a", "1.9", AT).unwrap(); let three = versions(Some(two.as_bytes()), "g", "a", "3-SNAPSHOT", Moment(0)).unwrap();
        assert_eq!(three, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <groupId>g</groupId>\n  <artifactId>a</artifactId>\n  <versioning>\n    <latest>3-SNAPSHOT</latest>\n    <release>1.9</release>\n    <versions>\n      <version>2.0</version>\n      <version>1.9</version>\n      <version>3-SNAPSHOT</version>\n    </versions>\n    <lastUpdated>19700101000000</lastUpdated>\n  </versioning>\n</metadata>\n");
        // Again the same one.
        assert_eq!(versions(Some(two.as_bytes()), "g", "a", "1.9", AT).unwrap(), two);
        assert!(!versions(None, "g", "a", "1-SNAPSHOT", AT).unwrap().contains("<release>"));
    }
    #[test]
    fn what_is_about_something_else_is_not_replaced() {
        let other = versions(None, "g", "b", "1", AT).unwrap();
        for old in [other.as_bytes(), b"<html/>", b"no XML", b"\xff"] { assert!(versions(Some(old), "g", "a", "1", AT).is_err()); assert!(Snapshot::next(Some(old), "g", "a", "1-SNAPSHOT", AT).is_err()); }
        let one = Snapshot::next(None, "g", "a", "1-SNAPSHOT", AT).unwrap().metadata("g", "a", "1-SNAPSHOT", &["jar"]);
        assert!(Snapshot::next(Some(one.as_bytes()), "g", "a", "2-SNAPSHOT", AT).is_err() && Snapshot::next(Some(one.replace(">1</b", ">x</b").as_bytes()), "g", "a", "1-SNAPSHOT", AT).is_err());
        assert!(Snapshot::next(None, "g", "a", "-SNAPSHOT", AT).is_err());
    }
    #[test]
    fn each_snapshot_has_the_next_number_and_keeps_other_files() {
        let v = "1.2-SNAPSHOT"; let one = Snapshot::next(None, "g", "a", v, Moment(0)).unwrap(); assert_eq!(one.value, "1.2-19700101.000000-1");
        let first = one.metadata("g", "a", v, &["aar", "pom"]).replace("    <snapshotVersions>\n", "    <snapshotVersions>\n      <snapshotVersion><classifier>sources</classifier><extension>jar</extension><value>1.2-19700101.000000-7</value><updated>19700101000000</updated></snapshotVersion>\n");
        // The highest number there is counts, wherever it stands.
        let two = Snapshot::next(Some(first.as_bytes()), "g", "a", v, AT).unwrap(); assert_eq!(two.value, "1.2-20261225.133700-8");
        let xml = two.metadata("g", "a", v, &["aar", "pom"]); let doc = parse(xml.as_bytes()).unwrap(); let versioning = about(&doc, "g", "a", Some(v)).unwrap().unwrap();
        let files: Vec<_> = child(versioning, "snapshotVersions").unwrap().children().filter(Node::is_element).map(|n| (text(n, "classifier"), text(n, "extension").unwrap(), text(n, "value").unwrap())).collect();
        assert_eq!(files, [(None, "aar", two.value.as_str()), (None, "pom", two.value.as_str()), (Some("sources"), "jar", "1.2-19700101.000000-7")]);
        assert_eq!((text(child(versioning, "snapshot").unwrap(), "timestamp"), text(child(versioning, "snapshot").unwrap(), "buildNumber")), (Some("20261225.133700"), Some("8")));
        assert!(tandoor_resolve::snapshot::pinned("a", v, "a-1.2-SNAPSHOT.aar", &format!("a-{}.aar", two.value)));
    }
}
