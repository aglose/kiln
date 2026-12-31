//! Opt-in clean oracle. The caller still owns the warm output lock and has not
//! published a successful build report. Never reuse its worker or action cache.
use crate::{
    engine::{self, Engine, Res},
    files, lookups,
    server::Out,
    How,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
};

pub fn enabled() -> bool {
    env::var("TANDOOR_VERIFY_INCREMENTAL").as_deref() == Ok("1")
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Manifest = BTreeMap<PathBuf, blake3::Hash>;
fn collect(base: &Path, rel: &Path, manifest: &mut Manifest) -> Res {
    let path = base.join(rel);
    let meta = fs::symlink_metadata(&path).map_err(files::err(&path))?;
    if meta.is_dir() {
        for item in fs::read_dir(&path).map_err(files::err(&path))? {
            let item = item.map_err(files::err(&path))?;
            collect(base, &rel.join(item.file_name()), manifest)?;
        }
    } else if meta.is_file() {
        let mut digest = blake3::Hasher::new();
        digest
            .update_reader(fs::File::open(&path).map_err(files::err(&path))?)
            .map_err(files::err(&path))?;
        manifest.insert(rel.into(), digest.finalize());
    } else {
        return Err(format!("cannot verify special file {}", rel.display()));
    }
    Ok(())
}

fn manifest(base: &Path, modules: &[PathBuf], products: &[PathBuf]) -> Res<Manifest> {
    let mut result = Manifest::new();
    for module in modules {
        for part in [
            "kotlin",
            "javac",
            "ksp",
            "kapt",
            "generated-res",
            "generated-assets",
            "dex",
            "dex-classes",
            "dex-R",
        ] {
            let rel = module.join(part);
            let path = base.join(&rel);
            if path.try_exists().map_err(files::err(&path))? {
                collect(base, &rel, &mut result)?;
            }
        }
    }
    for p in products {
        collect(base, p, &mut result)?;
    }
    Ok(result)
}

fn read_rows(base: &Path, rel: &Path) -> Res<lookups::Rows> {
    let path = base.join(rel);
    match fs::read(&path) {
        Ok(data) => lookups::rows(&data, base).map_err(|e| format!("{e} in {}", rel.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(files::err(&path)(e)),
    }
}

// Compare one module at a time. A missing row, an unknown row and a known
// zero-count row are three different observations, even for identical APKs.
fn compare_rows(root: &Path, rel: &Path, warm: &lookups::Rows, clean: &lookups::Rows) -> Res {
    if warm == clean {
        return Ok(());
    }
    let source = warm
        .keys()
        .chain(clean.keys())
        .find(|p| warm.get(*p) != clean.get(*p))
        .unwrap();
    let label = if source.starts_with("@out/") {
        source.clone()
    } else {
        Path::new(source)
            .strip_prefix(root)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "external source".into())
    };
    let count = |rows: &lookups::Rows| match rows.get(source) {
        None => "missing".into(),
        Some(None) => "unknown".into(),
        Some(Some(v)) => format!("{} lookups", v.len()),
    };
    Err(format!(
        "incremental verification failed: different {} for {label} (incremental {}, clean {})",
        rel.display(),
        count(warm),
        count(clean)
    ))
}

fn compare(warm: &Manifest, clean: &Manifest) -> Res {
    let paths: BTreeSet<_> = warm.keys().chain(clean.keys()).collect();
    let differences = paths
        .into_iter()
        .filter_map(|path| {
            let why = match (warm.get(path), clean.get(path)) {
                (None, Some(_)) => "missing",
                (Some(_), None) => "extra",
                (Some(a), Some(b)) if a != b => "different",
                _ => return None,
            };
            Some(format!("{why} {}", path.display()))
        })
        .take(12)
        .collect::<Vec<_>>();
    if differences.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "incremental verification failed against clean build: {}",
            differences.join(", ")
        ))
    }
}

pub fn check<'a>(
    e: &Engine,
    how: &How,
    planned: &BTreeSet<String>,
    artifacts: impl IntoIterator<Item = &'a Path>,
    out: &Out,
) -> Res {
    if how.verify_args.is_empty() {
        return Ok(());
    }
    if planned.is_empty() {
        return Err("no stable build plan to verify".into());
    }
    let base = engine::out_dir(&e.p.root);
    let relative = |path: &Path| {
        path.strip_prefix(&base)
            .map(Path::to_owned)
            .map_err(|_| format!("cannot verify output outside {}", base.display()))
    };
    let modules = planned
        .iter()
        .map(|m| relative(&e.at(m)))
        .collect::<Res<Vec<_>>>()?;
    let products = artifacts
        .into_iter()
        .map(relative)
        .collect::<Res<Vec<_>>>()?;
    if products.is_empty() {
        return Err("no managed artifacts to verify".into());
    }
    let path = env::temp_dir().join(format!("tandoor-verify-{}", files::unique()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(files::err(&path))?;
    let clean = Scratch(path);
    let mut cmd = Command::new(env::current_exe().map_err(|e| e.to_string())?);
    cmd.current_dir(&e.p.root)
        .args(&how.verify_args)
        .env("TANDOOR_VERIFY_INCREMENTAL", "0")
        .env("TANDOOR_OUT", &clean.0)
        .env("TANDOOR_CACHE", "off")
        .env_remove("TANDOOR_REMOTE_CACHE_URL");
    for flag in ["--once", "--locked", "--offline"] {
        if !how.verify_args.iter().any(|arg| arg == flag) {
            cmd.arg(flag);
        }
    }
    let run = cmd
        .output()
        .map_err(|e| format!("cannot start verification build: {e}"))?;
    if !run.status.success() {
        return Err(format!(
            "clean verification build failed ({}): {}{}",
            run.status,
            String::from_utf8_lossy(&run.stderr),
            String::from_utf8_lossy(&run.stdout)
        ));
    }
    if !e.hashes.moved().is_empty() {
        return Err("inputs changed during incremental verification".into());
    }
    let warm = manifest(&base, &modules, &products)?;
    compare(&warm, &manifest(&clean.0, &modules, &products)?)?;
    let mut sources = 0;
    for module in &modules {
        let rel = module.join("names");
        let rows = read_rows(&base, &rel)?;
        compare_rows(&e.p.root, &rel, &rows, &read_rows(&clean.0, &rel)?)?;
        sources += rows.len();
    }
    if !how.json {
        out(
            'o',
            &format!(
                "Verified {} outputs and {sources} source lookup records against a clean build.",
                warm.len()
            ),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_actual_reads_even_when_counts_match() {
        let a = lookups::Rows::from([("/project/src/Data.kt".into(), Some(vec![1]))]);
        let b = lookups::Rows::from([("/project/src/Data.kt".into(), Some(vec![2]))]);
        let err = compare_rows(Path::new("/project"), Path::new("lib/names"), &a, &b).unwrap_err();
        assert!(err.contains("src/Data.kt") && !err.contains("/project"));
    }

    #[test]
    fn detects_content_and_membership_changes() {
        let a = Manifest::from([
            ("a".into(), blake3::hash(b"1")),
            ("b".into(), blake3::hash(b"")),
        ]);
        let b = Manifest::from([
            ("a".into(), blake3::hash(b"2")),
            ("c".into(), blake3::hash(b"")),
        ]);
        compare(&a, &a).unwrap();
        let err = compare(&a, &b).unwrap_err();
        for s in ["different a", "extra b", "missing c"] {
            assert!(err.contains(s));
        }
    }
}
