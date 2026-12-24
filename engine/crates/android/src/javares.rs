//! Java resources: the files in jars and source folders that are not classes and that an app reads with
//! `getResourceAsStream`. The rules are those of Android's build, including which duplicates are errors.

use crate::apk::{Entry, Source};
use crate::error::{Error, Result};
use crate::packaging::{is_stored, Action, Rules};
use crate::par_map;
use crate::zip::Archive;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where an input comes from. The app's own files win over those of modules and libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    App,
    Module,
    Library,
}

/// A jar, or a folder whose files keep their path below it.
#[derive(Debug, Clone)]
pub struct Input {
    pub path: PathBuf,
    pub scope: Scope,
}

pub struct Merged<T> {
    /// Sorted by name.
    pub entries: Vec<T>,
    pub warnings: Vec<String>,
}

/// One file of one input.
pub(crate) struct Found {
    pub name: String,
    pub scope: Scope,
    pub source: Source,
}

impl Found {
    /// For messages: the file, or the jar with the entry.
    pub fn place(&self) -> String {
        match &self.source {
            Source::File(p) => p.display().to_string(),
            Source::Zip(a, i) => format!("{}!/{}", a.path.display(), a.entries[*i].name),
            Source::Bytes(_) => self.name.clone(),
        }
    }
}

/// All files of the inputs in their order; `keep` gets the path and may give another one, or none to leave the file out.
/// An input that does not exist is an error: the core knows which steps produced nothing.
pub(crate) fn find(inputs: &[Input], threads: usize, keep: impl Fn(&str, bool) -> Option<String> + Sync) -> Result<Vec<Found>> {
    // The same file named twice, as a dependency graph may do, is one input.
    let mut seen = std::collections::HashSet::new();
    let mut ordered: Vec<&Input> = inputs.iter().filter(|i| seen.insert(&i.path)).collect();
    ordered.sort_by_key(|i| i.scope); // stable: within a scope the order of the caller stays
    let all = par_map(&ordered, threads, |i| {
        let mut out = Vec::new();
        if i.path.is_dir() {
            for (rel, path) in crate::walk(&i.path, &|n, _| is_tool_file(n))? {
                if let Some(name) = keep(&rel, false) {
                    out.push(Found { name, scope: i.scope, source: Source::File(path) });
                }
            }
        } else {
            let zip = Arc::new(Archive::open(&i.path)?);
            for (n, e) in zip.entries.iter().enumerate().filter(|(_, e)| !e.is_dir()) {
                if let Some(name) = keep(&e.name, true) {
                    out.push(Found { name, scope: i.scope, source: Source::Zip(zip.clone(), n) });
                }
            }
        }
        Ok(out)
    })?;
    Ok(all.into_iter().flatten().collect())
}

/// Files of editors and version control that Gradle never copies.
fn is_tool_file(n: &str) -> bool {
    n.ends_with('~')
        || (n.starts_with('#') && n.ends_with('#') && n.len() > 1)
        || (n.starts_with('%') && n.ends_with('%') && n.len() > 1)
        || n.starts_with(".#")
        || n.starts_with("._")
        || matches!(
            n,
            "CVS" | ".cvsignore" | "SCCS" | "vssver.scc" | ".svn" | ".DS_Store" | ".git" | ".gitattributes" | ".gitignore" | ".gitmodules"
                | ".hg" | ".hgignore" | ".hgsub" | ".hgsubstate" | ".hgtags" | ".bzr" | ".bzrignore"
        )
}

/// Merges the java resources of an app. For an APK the rules must include [`crate::packaging::APK_EXCLUDES`].
pub fn merge(inputs: &[Input], rules: &Rules, no_compress: &[String], threads: usize) -> Result<Merged<Entry>> {
    let found = find(inputs, threads, |name, _| {
        let lower = name.to_ascii_lowercase();
        (!lower.ends_with(".class") && !lower.ends_with(".so")).then(|| name.to_string())
    })?;
    let mut by_name: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    for f in found {
        by_name.entry(f.name.clone()).or_default().push(f);
    }
    let (mut entries, mut warnings, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for (name, mut list) in by_name {
        let source = match rules.action(&name) {
            Action::Exclude => continue,
            Action::PickFirst => list.swap_remove(0).source,
            Action::Merge if list.len() > 1 => {
                let mut all = Vec::new();
                for f in &list {
                    if !all.is_empty() && !all.ends_with(b"\n") {
                        all.push(b'\n');
                    }
                    all.extend(f.source.read()?);
                }
                Source::Bytes(all)
            }
            Action::Merge => list.swap_remove(0).source,
            Action::Single => {
                let own = list.iter().filter(|f| f.scope == Scope::App).count();
                if list.len() > 1 && own != 1 {
                    let places: Vec<String> = list.iter().map(|f| format!("\n  {}", f.place())).collect();
                    errors.push(format!("{} files want to be {name} in the app:{}", list.len(), places.concat()));
                    continue;
                }
                if list.len() > 1 {
                    warnings.push(format!("{name}: the app's own file {} replaces {} of libraries or modules", list[0].place(), list.len() - 1));
                }
                list.swap_remove(0).source // the app comes first
            }
        };
        let stored = is_stored(&name, no_compress);
        entries.push(Entry { name, source, stored });
    }
    if !errors.is_empty() {
        errors.push("Say in the packaging section of the build file which one to use: pickFirsts, merges or excludes.".into());
        return Err(Error::new(errors.join("\n")));
    }
    Ok(Merged { entries, warnings })
}

/// The rules for R8 that a jar carries, as (name in the jar, rules): those directly in META-INF/proguard, and those below
/// META-INF/com.android.tools, whose folders say for which versions of R8 they are.
pub fn keep_rules(jar: &Path) -> Result<Vec<(String, String)>> {
    let zip = Archive::open(jar)?;
    let mut out = Vec::new();
    let ours = |n: &str| match n.strip_prefix("META-INF/com.android.tools/") {
        Some(rest) => rest.contains('/'),
        None => n.strip_prefix("META-INF/proguard/").is_some_and(|rest| !rest.contains('/')),
    };
    for e in zip.entries.iter().filter(|e| !e.is_dir() && ours(&e.name)) {
        out.push((e.name.clone(), String::from_utf8_lossy(&zip.read(e)?).into_owned()));
    }
    out.sort();
    Ok(out)
}
