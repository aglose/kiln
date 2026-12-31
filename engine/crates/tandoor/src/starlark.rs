//! Import a configured Bazel or Buck2 graph into a separate, reviewable project.
//! Never mark it as compared with Gradle, or claim artifact parity from a query.
mod convert;
mod maven;
mod query;

use crate::{engine::Res, files, server::Out, How, Lock};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Options {
    tool: String,
    target: String,
    test: Option<String>,
    maven: BTreeMap<String, String>,
    query: Vec<String>,
    repositories: Vec<String>,
    output: Option<PathBuf>,
    /// The lowest Java level of any module, if the user wants one.
    java: Option<u32>,
    kotlin: Option<String>,
    sdk: Option<u32>,
    json: bool,
    dry: bool,
}

fn label_parts(label: &str) -> Res<(&str, &str)> {
    let valid = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    label
        .strip_prefix("//")
        .and_then(|s| s.split_once(':'))
        .filter(|(p, t)| (p.is_empty() || p.split('/').all(valid)) && t.split('/').all(valid))
        .ok_or_else(|| format!("expected one local label like //package:target, got {label}"))
}

fn options(args: &[String]) -> Res<Options> {
    let mut opt = Options {
        ..Options::default()
    };
    let mut seen = BTreeSet::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        // Such values usually start with a dash themselves.
        if let Some(v) = flag.strip_prefix("--query-arg=").filter(|v| !v.is_empty()) {
            opt.query.push(v.into());
            continue;
        }
        if !matches!(flag.as_str(), "--maven" | "--repository") && !seen.insert(flag) {
            return Err(format!("pass {flag} once"));
        }
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--bazel" | "--buck2" => {
                if !opt.tool.is_empty() {
                    return Err("choose either --bazel or --buck2".into());
                }
                opt.tool = flag[2..].into();
                opt.target = value()?.clone();
                label_parts(&opt.target)?;
            }
            "--test-target" => {
                let t = value()?;
                label_parts(t)?;
                opt.test = Some(t.clone());
            }
            "--maven" => {
                let (label, coord) = value()?
                    .split_once('=')
                    .ok_or("expected --maven LABEL=group:name:version")?;
                if label.is_empty()
                    || coord.split(':').count() != 3
                    || coord.split(':').any(|p| {
                        p.is_empty()
                            || p.starts_with('.')
                            || !p
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    })
                {
                    return Err("use a fixed Maven coordinate such as junit:junit:4.13.2".into());
                }
                if opt.maven.insert(label.into(), coord.into()).is_some() {
                    return Err(format!("duplicate mapping for {label}"));
                }
            }
            "--repository" => {
                let url = value()?;
                if !url.starts_with("https://") && !url.starts_with("file://") {
                    return Err("use a Maven repository such as https://example.com/maven".into());
                }
                opt.repositories.push(url.clone());
            }
            "--output" => opt.output = Some(value()?.into()),
            "--kotlin" => {
                let version = value()?;
                if version.split('.').count() != 3
                    || version.split('.').any(|n| n.parse::<u32>().is_err())
                {
                    return Err("use a Kotlin version such as 2.3.0".into());
                }
                opt.kotlin = Some(version.clone());
            }
            "--java" => opt.java = Some(value()?.parse().map_err(|_| "expected --java N")?),
            "--compile-sdk" => {
                opt.sdk = Some(value()?.parse().map_err(|_| "expected --compile-sdk N")?)
            }
            "--json" => opt.json = true,
            "--dry-run" => opt.dry = true,
            _ => return Err(format!("unsupported Bazel/Buck2 import option: {flag}")),
        }
    }
    if opt.dry == opt.output.is_some() {
        return Err("choose --output NEW_DIR or --dry-run".into());
    }
    if opt.maven.contains_key(&opt.target)
        || opt.test.as_ref().is_some_and(|t| opt.maven.contains_key(t))
    {
        return Err("cannot substitute a requested target with --maven".into());
    }
    Ok(opt)
}

fn destination(root: &Path, path: &Path) -> Res<PathBuf> {
    let absolute = root.join(path);
    let name = absolute
        .file_name()
        .ok_or("expected a new output directory")?;
    let parent = absolute
        .parent()
        .unwrap()
        .canonicalize()
        .map_err(files::err(&absolute))?;
    let dest = parent.join(name);
    if dest.starts_with(root) {
        return Err("--output must be outside the source workspace".into());
    }
    if !matches!(dest.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        return Err(format!(
            "--output must be a new directory: {}",
            dest.display()
        ));
    }
    Ok(dest)
}

fn publish(dest: &Path, plan: &convert::Plan, out: &Out) -> Res<serde_json::Value> {
    let stage = dest.with_file_name(format!(".tandoor-import-{}", files::unique()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(files::err(&stage))?;
    let result = (|| {
        for (file, text) in &plan.xdl {
            files::write(&stage.join(file), text.as_bytes())?;
        }
        for (file, text) in &plan.generated {
            files::write(&stage.join(file), text.as_bytes())?;
        }
        for (to, from) in &plan.sources {
            let file = stage.join(to);
            let parent = file.parent().unwrap();
            fs::create_dir_all(parent).map_err(files::err(parent))?;
            let mut src = fs::File::open(from).map_err(files::err(from))?;
            let mut dst = fs::File::create_new(&file).map_err(files::err(&file))?;
            std::io::copy(&mut src, &mut dst).map_err(files::err(&file))?;
        }
        let mut p = crate::load(&stage)?;
        let how = How {
            json: true,
            ..How::default()
        };
        let targets = if crate::solve::apps(&p).is_empty() {
            crate::library_targets(&p, &how)?.2.into_iter().collect()
        } else {
            let (app, variant) = crate::choose(&p, None, &how)?;
            BTreeSet::from([(app, variant.name)])
        };
        crate::with_tests(&mut p);
        let lock = crate::write_lock(&stage, &mut p, &Lock::default(), targets, &how, out)?;
        let libraries = plan.pins.compare(&lock);
        // The original refuses such a file too.
        if let Some(l) = libraries["differentChecksum"][0].as_str() {
            return Err(format!("{l} has another checksum than in the original. If it comes from a repository of your own, add --repository URL"));
        }
        renameat_with(CWD, &stage, CWD, dest, RenameFlags::NOREPLACE)
            .map_err(|e| format!("publish {}: {e}", dest.display()))?;
        Ok(libraries)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

pub fn run(args: &[String], out: &Out) -> Res {
    let opt = options(args)?;
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let dest = opt
        .output
        .as_ref()
        .map(|d| destination(&root, d))
        .transpose()?;
    let graph = query::read(&opt, &root)?;
    let (graph, level) = if opt.tool == "bazel" {
        let javac = query::javac(&query::actions(&opt)?)?;
        let level = query::level(&javac, &opt.target);
        (graph.with_javac(javac), level)
    } else {
        (graph, None)
    };
    let mut plan = convert::plan(&root, &graph, &opt, level)?;
    let libraries = dest.as_ref().map(|d| publish(d, &plan, out)).transpose()?;
    for (key, what) in [
        (
            "differentVersion",
            "has another version than in the original",
        ),
        ("added", "is not in the original graph"),
    ] {
        for name in libraries.iter().flat_map(|l| l[key].as_array()).flatten() {
            plan.notes
                .insert(format!("{} {what}", name.as_str().unwrap_or_default()));
        }
    }
    let mut advice = vec!["Snapshot only. Compare the toolchain, dependencies, artifacts and tests with the original build before switching CI."];
    if plan
        .sources
        .keys()
        .any(|path| path.ends_with("AndroidManifest.xml"))
    {
        advice.push("Android debug build only. Signing keys are not migrated. Review the manifest, resource packaging and DEX outputs.");
    }
    let module = &plan.modules[&opt.target];
    if opt.json {
        let sources: BTreeMap<_, _> = plan
            .sources
            .iter()
            .map(|(dest, src)| {
                (
                    dest,
                    src.strip_prefix(&root).expect("validated workspace input"),
                )
            })
            .collect();
        let report = json!({
            "ok": true, "tool": opt.tool, "target": opt.target, "module": module,
            "modules": plan.modules, "testTarget": opt.test, "files": sources.len(),
            "sources": sources, "generated": plan.generated, "libraries": libraries, "notes": plan.notes, "output": dest, "dryRun": opt.dry, "xdl": plan.xdl,
            "verified": false, "advice": advice
        });
        out('o', &report.to_string());
    } else {
        for (target, module) in &plan.modules {
            out('o', &format!("{target} -> {module}"));
        }
        if let Some(d) = dest {
            out(
                'o',
                &format!(
                    "Wrote {} inputs, XDL and tandoor.lock in {}",
                    plan.sources.len(),
                    d.display()
                ),
            );
            out('o', &format!("Run tandoor build {module} --locked there."));
        } else {
            for (file, text) in &plan.xdl {
                out('o', &format!("{file}\n{text}"));
            }
        }
        if let Some(l) = libraries {
            let n = |k: &str| l[k].as_array().map_or(0, Vec::len);
            out('o', &format!("Libraries: {} with the original version ({} with the same checksum), {} with another version, {} with another checksum, {} added", l["sameVersion"], l["sameChecksum"], n("differentVersion"), n("differentChecksum"), n("added")));
        }
        for note in &plan.notes {
            out('o', note);
        }
        for note in advice {
            out('o', note);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
