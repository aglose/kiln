//! For edits to literal metadata, the resource table and all IDs stay
//! fixed. Let AAPT2 resolve and encode the XML against the last table.
//! Never interpret binary XML, invent IDs, or accept a partial result.
use super::{Aapt2, Link};
use crate::{replace, temp_beside, zip};
use std::fs::{self, File};
use std::path::Path;

// Compare the complete merged documents including formatting and line
// breaks. Only whole literal values are variable, never resource references,
// names, namespaces, SDK versions or other inputs to resource linking.
fn parts(xml: &str) -> Option<Vec<&str>> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut parts = vec![];
    let mut at = 0;
    for node in doc.descendants().filter(|n| n.has_tag_name("meta-data")) {
        let Some(attr) = node.attribute_node(("http://schemas.android.com/apk/res/android", "value")) else { continue };
        let range = attr.range_value();
        let raw = &xml[range.clone()];
        if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) {
            parts.push(&xml[at..range.start]);
            at = range.end;
        }
    }
    parts.push(&xml[at..]);
    Some(parts)
}

impl Aapt2 {
    /// The caller verifies all other link inputs and all three previous
    /// outputs. False means run the normal link, including its diagnostics.
    pub fn relink_metadata(&self, link: &Link, previous: &str) -> bool {
        if link.proto || link.keep_rules.is_some() || link.split.is_some()
            || link.stable_ids_in.is_some() || link.stable_ids_out.is_some() {
            return false;
        }
        let Ok(current) = fs::read_to_string(link.manifest) else { return false };
        let Some(old) = parts(previous) else { return false };
        if previous == current || parts(&current).as_ref() != Some(&old) {
            return false;
        }
        let old_xml = temp_beside(link.manifest);
        let before = temp_beside(link.out);
        let after = temp_beside(link.out);
        let txt = temp_beside(link.r_txt);
        let old_txt = temp_beside(link.r_txt);
        let temp = temp_beside(link.out);
        let encode = |&(manifest, out, symbols): &(&Path, &Path, &Path)| {
            let small = Link { split: None, layers: &[], manifest, out, r_txt: symbols, ..*link };
            self.link_with_import(&small, Some(link.out))
        };
        let attempt = || {
            fs::write(&old_xml, previous).ok()?;
            let jobs = [(old_xml.as_path(), before.as_path(), old_txt.as_path()),
                        (link.manifest, after.as_path(), txt.as_path())];
            let results = crate::par_map(&jobs, self.limit, encode).ok()?;
            if results.iter().any(|r| !r.warnings.is_empty()) { return None; }
            let mut file = File::create_new(&temp).ok()?;
            zip::linked::replace_manifest(link.out, &before, &after, &mut file)?;
            replace(&temp, &file, link.out).ok()
        };
        let success = attempt().is_some();
        for path in [&old_xml, &before, &after, &txt, &old_txt, &temp] {
            let _ = fs::remove_file(path);
        }
        success
    }
}

#[cfg(test)]
mod tests {
    use super::parts;

    #[test]
    fn only_literal_metadata_values_may_change() {
        let old = r#"<manifest xmlns:a="http://schemas.android.com/apk/res/android" package="org.example">
            <application a:label="Demo"><meta-data a:name="key" a:value="old"/></application></manifest>"#;
        let parts_of_old = parts(old).unwrap();
        assert_eq!(parts_of_old, parts(&old.replace("old", "new_2.0-a")).unwrap());
        for (from, to) in [("old", "@string/name"), ("old", "?attr/key"), ("old", "@+id/new"),
                           ("old", "a&amp;b"), ("old", "x&#10;y"), ("old", ""), ("key", "key2"),
                           ("Demo", "New"), ("org.example", "org.other"), ("\n", "\n\n"),
                           ("a:value", "value"), ("meta-data", "property")] {
            assert_ne!(parts_of_old, parts(&old.replace(from, to)).unwrap(), "{to}");
        }
        assert!(parts("<manifest>").is_none());
    }
}
