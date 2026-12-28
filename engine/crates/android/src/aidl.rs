//! Compiles Android Interface Definition Language (`*.aidl`) files into Java sources using Android SDK build-tools `aidl`.

use crate::error::{At, Error, Result};
use crate::{temp_beside, walk};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Inputs to one AIDL compilation invocation.
pub struct Request<'a> {
    /// Path to Android SDK build-tools `aidl`.
    pub aidl: &'a Path,
    /// Path to the platform `framework.aidl`, if present.
    pub framework: Option<&'a Path>,
    /// Own `.aidl` files to compile, in deterministic order.
    pub sources: &'a [PathBuf],
    /// Include search roots (`-I`), highest precedence first.
    pub includes: &'a [PathBuf],
    /// Output directory where generated `.java` files are written.
    pub out: &'a Path,
}

/// Locates `<sdk>/build-tools/<version>/aidl`.
/// When `build_tools` is given, that exact version is required. Otherwise prefers `<compile_sdk>.0.0`
/// and falls back to the highest installed build-tools version that ships `aidl`.
pub fn find_binary(sdk_root: &Path, build_tools: Option<&str>, compile_sdk: i64) -> Result<PathBuf> {
    let dir = sdk_root.join("build-tools");
    if let Some(version) = build_tools {
        let bin = dir.join(version).join("aidl");
        if bin.is_file() {
            return Ok(bin);
        }
        return Err(Error::at(
            &bin,
            format!("AIDL compilation needs build-tools {version}. Install it with: sdkmanager \"build-tools;{version}\""),
        ));
    }
    let preferred = dir.join(format!("{compile_sdk}.0.0")).join("aidl");
    if preferred.is_file() {
        return Ok(preferred);
    }
    let mut found: Vec<(Vec<u64>, String, PathBuf)> = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(&dir).at(&dir)? {
            let entry = entry.at(&dir)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let bin = entry.path().join("aidl");
            if bin.is_file() {
                found.push((version_key(&name), name, bin));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    found.pop().map(|x| x.2).ok_or_else(|| {
        Error::at(
            &dir,
            format!("AIDL compilation needs Android SDK build-tools. Install it with: sdkmanager \"build-tools;{compile_sdk}.0.0\""),
        )
    })
}

fn version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

/// Collects `*.aidl` files from source roots ordered weakest-to-strongest.
/// Later roots override earlier ones for the same relative path.
pub fn collect_sources(roots: &[PathBuf]) -> Result<Vec<(String, PathBuf)>> {
    let mut by_rel: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in roots {
        for (rel, path) in walk(root, &|_, _| false)? {
            if rel.ends_with(".aidl") {
                by_rel.insert(rel, path);
            }
        }
    }
    Ok(by_rel.into_iter().collect())
}

/// Compiles `req.sources` into a clean `req.out` directory, returning the sorted list of generated `.java` paths.
/// Empty files emitted for non-structured `parcelable Foo;` declarations are removed so they never collide with
/// hand-written Java/Kotlin `Parcelable` classes, and the `Using:` header comment is normalized for workspace determinism.
pub fn compile(req: &Request<'_>) -> Result<Vec<PathBuf>> {
    if req.sources.is_empty() {
        if req.out.exists() {
            std::fs::remove_dir_all(req.out).at(req.out)?;
        }
        return Ok(Vec::new());
    }
    if let Some(parent) = req.out.parent() {
        std::fs::create_dir_all(parent).at(parent)?;
    }
    let temp = temp_beside(req.out);
    std::fs::create_dir_all(&temp).at(&temp)?;
    let result = run_aidl(req, &temp).and_then(|()| clean_outputs(&temp));
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(e);
    }
    if req.out.exists() {
        std::fs::remove_dir_all(req.out).at(req.out)?;
    }
    std::fs::rename(&temp, req.out).map_err(|e| {
        let _ = std::fs::remove_dir_all(&temp);
        Error::at(req.out, format!("cannot replace AIDL output directory: {e}"))
    })?;
    let generated = walk(req.out, &|_, _| false)?
        .into_iter()
        .filter(|(rel, _)| rel.ends_with(".java"))
        .map(|(_, path)| path)
        .collect();
    Ok(generated)
}

fn run_aidl(req: &Request<'_>, temp: &Path) -> Result<()> {
    let mut cmd = Command::new(req.aidl);
    cmd.arg("--lang=java");
    if let Some(fw) = req.framework.filter(|p| p.is_file()) {
        cmd.arg(format!("-p{}", fw.display()));
    }
    for inc in req.includes {
        cmd.arg(format!("-I{}", inc.display()));
    }
    cmd.arg(format!("-o{}", temp.display()));
    cmd.args(req.sources);
    let output = cmd
        .output()
        .map_err(|e| Error::at(req.aidl, format!("cannot run aidl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = match (stderr.is_empty(), stdout.is_empty()) {
            (false, _) => stderr,
            (true, false) => stdout,
            (true, true) => format!("aidl exited with {}", output.status),
        };
        return Err(Error::new(detail));
    }
    Ok(())
}

/// Removes empty generated `.java` files (emitted by build-tools 35+ for `parcelable Foo;` declarations)
/// and normalizes the ` * Using: ...` comment line so generated sources are path-independent.
fn clean_outputs(dir: &Path) -> Result<()> {
    for (rel, path) in walk(dir, &|_, _| false)? {
        if !rel.ends_with(".java") {
            continue;
        }
        let bytes = std::fs::read(&path).at(&path)?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            std::fs::remove_file(&path).at(&path)?;
            continue;
        }
        if let Ok(text) = std::str::from_utf8(&bytes) {
            if let Some(normalized) = normalize_using_header(text) {
                std::fs::write(&path, normalized.as_bytes()).at(&path)?;
            }
        }
    }
    prune_empty_dirs(dir)?;
    Ok(())
}

fn normalize_using_header(text: &str) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if i < 10 && line.starts_with(" * Using: ") {
            let nl = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            out.push_str(" * Using: aidl");
            out.push_str(nl);
            changed = true;
        } else {
            out.push_str(line);
        }
    }
    changed.then_some(out)
}

fn prune_empty_dirs(dir: &Path) -> Result<bool> {
    let mut empty = true;
    for entry in std::fs::read_dir(dir).at(dir)? {
        let entry = entry.at(dir)?;
        let path = entry.path();
        if entry.file_type().at(&path)?.is_dir() {
            if prune_empty_dirs(&path)? {
                std::fs::remove_dir(&path).at(&path)?;
            } else {
                empty = false;
            }
        } else {
            empty = false;
        }
    }
    Ok(empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "tandoor-aidl-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn find_binary_prefers_explicit_then_compile_sdk_then_highest() {
        let sdk = temp_dir("find");
        for ver in ["34.0.0", "35.0.1", "36.0.0"] {
            let bin = sdk.join("build-tools").join(ver).join("aidl");
            fs::create_dir_all(bin.parent().unwrap()).unwrap();
            fs::write(&bin, b"").unwrap();
        }
        assert_eq!(
            find_binary(&sdk, Some("35.0.1"), 36).unwrap(),
            sdk.join("build-tools/35.0.1/aidl")
        );
        assert!(find_binary(&sdk, Some("33.0.0"), 36).is_err());
        assert_eq!(
            find_binary(&sdk, None, 35).unwrap(),
            sdk.join("build-tools/36.0.0/aidl")
        );
        assert_eq!(
            find_binary(&sdk, None, 34).unwrap(),
            sdk.join("build-tools/34.0.0/aidl")
        );
        fs::remove_dir_all(&sdk).unwrap();
    }

    #[test]
    fn collect_sources_overrides_weaker_roots_with_stronger() {
        let dir = temp_dir("collect");
        let main = dir.join("main");
        let debug = dir.join("debug");
        fs::create_dir_all(main.join("com/example")).unwrap();
        fs::create_dir_all(debug.join("com/example")).unwrap();
        fs::write(main.join("com/example/IFoo.aidl"), b"main").unwrap();
        fs::write(main.join("com/example/IBar.aidl"), b"bar").unwrap();
        fs::write(main.join("com/example/ignore.txt"), b"txt").unwrap();
        fs::write(debug.join("com/example/IFoo.aidl"), b"debug").unwrap();

        let collected = collect_sources(&[main.clone(), debug.clone()]).unwrap();
        assert_eq!(
            collected,
            vec![
                ("com/example/IBar.aidl".into(), main.join("com/example/IBar.aidl")),
                ("com/example/IFoo.aidl".into(), debug.join("com/example/IFoo.aidl")),
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn normalize_header_preserves_lines_and_strips_paths() {
        let raw = "/*\n * This file is auto-generated.\n * Using: /tmp/sdk/aidl -o/tmp/out /tmp/IFoo.aidl\n */\npackage a;\n";
        let norm = normalize_using_header(raw).unwrap();
        assert_eq!(
            norm,
            "/*\n * This file is auto-generated.\n * Using: aidl\n */\npackage a;\n"
        );
        assert_eq!(raw.lines().count(), norm.lines().count());
    }

    #[test]
    fn clean_outputs_drops_empty_parcelable_stubs() {
        let dir = temp_dir("clean");
        let pkg = dir.join("com/example");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("Empty.java"), b"").unwrap();
        fs::write(pkg.join("Real.java"), b"/*\n * Using: /abs/path\n */\nclass Real {}\n").unwrap();
        clean_outputs(&dir).unwrap();
        assert!(!pkg.join("Empty.java").exists());
        assert_eq!(
            fs::read_to_string(pkg.join("Real.java")).unwrap(),
            "/*\n * Using: aidl\n */\nclass Real {}\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
