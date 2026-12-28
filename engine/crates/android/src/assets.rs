//! Assets: files that go into the APK under `assets/` as they are, and deterministic generated asset copies.

use crate::error::{Error, Result};
use crate::{apk, packaging};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A deterministic specification for copying files or folders into a generated assets directory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopySpec {
    /// Resolved source files or folders (in declared order).
    pub sources: Vec<PathBuf>,
    /// Relative destination subfolder inside `assets/` (empty for the root of `assets/`).
    pub into: String,
    /// Optional relative glob patterns; when non-empty, only matching files are copied.
    pub include: Vec<String>,
    /// Optional relative glob patterns; matching files are omitted.
    pub exclude: Vec<String>,
    /// When true, strip subdirectories and place files directly in `into` by filename.
    pub flatten: bool,
}

/// Validates and expands a declarative copy spec into an exact, deterministic `dest_rel -> src_path` map.
/// Refuses missing sources, invalid destination subpaths, and duplicate output paths.
pub fn plan_copy(spec: &CopySpec) -> Result<BTreeMap<String, PathBuf>> {
    let prefix = clean_into(&spec.into)?;
    let includes = spec.include.iter().map(|p| AntGlob::new(p)).collect::<Result<Vec<_>>>()?;
    let excludes = spec.exclude.iter().map(|p| AntGlob::new(p)).collect::<Result<Vec<_>>>()?;
    let wanted = |rel: &str| {
        (includes.is_empty() || includes.iter().any(|g| g.matches(rel)))
            && !excludes.iter().any(|g| g.matches(rel))
    };

    let mut out: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut normalized: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut insert = |rel: String, src: PathBuf| -> Result<()> {
        let dest = if prefix.is_empty() { rel } else { format!("{prefix}/{rel}") };
        let key = dest.strip_suffix(".gz").unwrap_or(&dest).to_string();
        if let Some(prev) = normalized.insert(key, src.clone()) {
            return Err(Error::at(
                &src,
                format!("duplicate generated asset '{dest}' (also copied from {})", prev.display()),
            ));
        }
        out.insert(dest, src);
        Ok(())
    };

    for source in &spec.sources {
        let meta = fs::metadata(source).map_err(|e| Error::at(source, format!("missing generated asset input: {e}")))?;
        if meta.is_file() {
            let name = source
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| Error::at(source, "generated asset filename is not valid UTF-8"))?;
            if wanted(name) {
                insert(name.to_string(), source.clone())?;
            }
        } else if meta.is_dir() {
            for (rel, path) in crate::walk(source, &packaging::is_ignored)? {
                if !wanted(&rel) {
                    continue;
                }
                let target = if spec.flatten {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| Error::at(&path, "generated asset filename is not valid UTF-8"))?
                        .to_string()
                } else {
                    rel
                };
                insert(target, path)?;
            }
        } else {
            return Err(Error::at(source, "generated asset input must be a regular file or directory"));
        }
    }
    Ok(out)
}

/// Materializes `planned` files cleanly under `dest`, removing any stale files or empty folders
/// so incremental and clean outputs stay identical byte for byte.
pub fn stage_copy(dest: &Path, planned: &BTreeMap<String, PathBuf>) -> Result<()> {
    if planned.is_empty() {
        if dest.exists() {
            fs::remove_dir_all(dest).map_err(|e| Error::at(dest, e))?;
        }
        return Ok(());
    }
    fs::create_dir_all(dest).map_err(|e| Error::at(dest, e))?;
    let want: BTreeSet<PathBuf> = planned.keys().map(|rel| dest.join(rel)).collect();
    if dest.is_dir() {
        clean_stale(dest, &want)?;
    }
    for (rel, src) in planned {
        let target = dest.join(rel);
        let bytes = fs::read(src).map_err(|e| Error::at(src, e))?;
        if fs::read(&target).is_ok_and(|existing| existing == bytes) {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::at(parent, e))?;
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tmp = target.with_file_name(format!(
            ".tandoor-asset-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&tmp, &bytes).map_err(|e| Error::at(&tmp, e))?;
        fs::rename(&tmp, &target).map_err(|e| Error::at(&target, e))?;
    }
    Ok(())
}

fn clean_into(into: &str) -> Result<String> {
    let trimmed = into.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.starts_with('/') || trimmed.contains(['\\', '\0']) || trimmed.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return Err(Error::new(format!("invalid generated asset destination folder '{into}'")));
    }
    Ok(trimmed.to_string())
}

/// Ant-style `PatternSet` matcher matching Gradle `CopySpec` include/exclude semantics:
/// `*` matches within one path segment, `?` matches one character, `**` matches zero or more
/// segments, and a trailing `/` matches everything below that directory (`dir/` == `dir/**`).
struct AntGlob {
    segments: Vec<String>,
}

impl AntGlob {
    fn new(pattern: &str) -> Result<AntGlob> {
        if pattern.is_empty() || pattern.contains(['\0', '\\']) {
            return Err(Error::new(format!("invalid generated asset pattern \"{pattern}\"")));
        }
        let normalized = pattern.trim_start_matches('/');
        let expanded = if normalized.ends_with('/') {
            format!("{normalized}**")
        } else {
            normalized.to_string()
        };
        let segments: Vec<String> = expanded.split('/').filter(|s| !s.is_empty()).map(String::from).collect();
        if segments.is_empty() {
            return Err(Error::new(format!("invalid generated asset pattern \"{pattern}\"")));
        }
        Ok(AntGlob { segments })
    }

    fn matches(&self, path: &str) -> bool {
        let path_segs: Vec<&str> = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        match_segments(&self.segments, &path_segs)
    }
}

fn match_segments(pat: &[String], path: &[&str]) -> bool {
    match (pat.first().map(String::as_str), path.first()) {
        (None, None) => true,
        (Some("**"), _) => match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..])),
        (Some(p), Some(s)) => match_segment(p, s) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            star = Some((sp, st + 1));
            ti = st + 1;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn clean_stale(dir: &Path, want: &BTreeSet<PathBuf>) -> Result<bool> {
    let mut kept = false;
    for entry in fs::read_dir(dir).map_err(|e| Error::at(dir, e))? {
        let entry = entry.map_err(|e| Error::at(dir, e))?;
        let path = entry.path();
        if entry.file_type().map_err(|e| Error::at(&path, e))?.is_dir() {
            if clean_stale(&path, want)? {
                kept = true;
            } else {
                fs::remove_dir(&path).map_err(|e| Error::at(&path, e))?;
            }
        } else if want.contains(&path) {
            kept = true;
        } else {
            fs::remove_file(&path).map_err(|e| Error::at(&path, e))?;
        }
    }
    Ok(kept)
}

/// Merges asset folders. A later folder replaces files of an earlier one, so the order is the same as for resources:
/// libraries, modules, then the app's main, flavor, build type and generated folders.
/// Like Android's build, a file that ends in `.gz` is unpacked and loses this ending.
pub fn merge(layers: &[PathBuf], no_compress: &[String]) -> Result<Vec<apk::Entry>> {
    let mut all: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in layers {
        let mut here: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (rel, path) in crate::walk(dir, &packaging::is_ignored)? {
            let name = rel.strip_suffix(".gz").unwrap_or(&rel).to_string();
            if let Some(old) = here.insert(name, path.clone()) {
                return Err(Error::at(&path, format!("this asset and {} have the same name in the app", old.display())));
            }
        }
        all.extend(here);
    }
    all.into_iter()
        .map(|(name, path)| {
            let source = if path.extension().is_some_and(|e| e == "gz") {
                let file = std::fs::File::open(&path).map_err(|e| Error::at(&path, e))?;
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut flate2::read::MultiGzDecoder::new(file), &mut data)
                    .map_err(|e| Error::at(&path, format!("cannot unpack this asset: {e}")))?;
                apk::Source::Bytes(data)
            } else {
                apk::Source::File(path)
            };
            let name = format!("assets/{name}");
            let stored = packaging::is_stored(&name, no_compress);
            Ok(apk::Entry { name, source, stored })
        })
        .collect()
}
