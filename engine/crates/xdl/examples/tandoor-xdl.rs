//! The build file on its own, for trying and for comparing: `cargo run --example tandoor-xdl -- <command>`.

use tandoor_xdl::project::{Evaluated, Sources};
use tandoor_xdl::{catalog, convert, edit, format};
use std::path::Path;

const USAGE: &str = "\
check <folder>                                  reads a project and reports every error
show <folder> [<module>] [--json]               the values in effect and where they come from
fmt [--check] <file>...                         the canonical form
edit <folder> <module|tandoor.xdl> [--dry-run] [--expect <hash>] <operations as JSON>
convert <model.json> <libs.versions.toml> <new folder> [<edits by hand.json>]
compare <model.json> <folder>                   the values in effect against Gradle's";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (options, plain): (Vec<&str>, Vec<&str>) = args.iter().map(String::as_str).partition(|a| a.starts_with("--"));
    let on = |o: &str| options.contains(&o);
    let result = match plain[..] {
        ["check", dir] => check(dir),
        ["show", dir] => show(dir, None, on("--json")),
        ["show", dir, module] => show(dir, Some(module), on("--json")),
        ["fmt", ref files @ ..] if !files.is_empty() => files.iter().try_for_each(|f| fmt(f, on("--check"))),
        ["edit", dir, file, ops] => change(dir, file, ops, None, on("--dry-run")),
        ["edit", dir, file, hash, ops] if on("--expect") => change(dir, file, ops, Some(hash), on("--dry-run")),
        ["convert", model, catalog, to] => convert(model, catalog, to, None),
        ["convert", model, catalog, to, edits] => convert(model, catalog, to, Some(edits)),
        ["compare", model, dir] => compare(model, dir),
        _ => Err(USAGE.into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

type Done = Result<(), String>;

fn read(file: &str) -> Result<String, String> {
    std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))
}

fn all<T>(r: Result<T, Vec<tandoor_xdl::diag::Diag>>) -> Result<T, String> {
    r.map_err(|e| format!("{}\n{} errors", e.iter().map(|e| format!("{e}\n")).collect::<String>(), e.len()))
}

fn check(dir: &str) -> Done {
    let start = std::time::Instant::now();
    let p = all(tandoor_xdl::load(Path::new(dir), &[]))?;
    println!("{}: {} modules, no errors, {:.1?}", p.name, p.modules.len(), start.elapsed());
    Ok(())
}

fn show(dir: &str, module: Option<&str>, json: bool) -> Done {
    let s = all(Sources::read(Path::new(dir)))?;
    let e = Evaluated::new(&s);
    if json {
        let mut all = e.json();
        if let Some(m) = module {
            let i = s.find(m).ok_or_else(|| format!("there is no module '{m}'"))?;
            all = all["modules"][i].take();
        }
        println!("{all:#}");
        return Ok(());
    }
    let values = match module {
        Some(m) => e.shown(s.find(m).ok_or_else(|| format!("there is no module '{m}'"))?),
        None => e.shown_project(),
    };
    for v in values {
        println!("{:60} {:50} {}:{} ({})", v.path, v.value, v.file, v.line, v.by);
    }
    Ok(())
}

fn fmt(file: &str, check: bool) -> Done {
    let old = read(file)?;
    let new = format::format(file, &old).map_err(|e| e.to_string())?;
    match (old == new, check) {
        (true, _) => Ok(()),
        (_, true) => Err(format!("{file} is not in the canonical form")),
        _ => std::fs::write(file, new).map_err(|e| format!("{file}: {e}")),
    }
}

fn change(dir: &str, file: &str, ops: &str, hash: Option<&str>, dry: bool) -> Done {
    let s = all(Sources::read(Path::new(dir)))?;
    let p = edit::plan(&s, file, &edit::Op::read(ops)?, hash).map_err(|e| e.to_string())?;
    print!("{}", p.diff);
    for m in &p.changed {
        println!("{} changes in {}", m.module, m.values.iter().map(|v| v.path.as_str()).collect::<Vec<_>>().join(", "));
    }
    if dry { Ok(()) } else { p.write(Path::new(dir)) }
}

fn write(path: &Path, text: &str) -> Done {
    std::fs::create_dir_all(path.parent().unwrap()).and_then(|()| std::fs::write(path, text)).map_err(|e| format!("{}: {e}", path.display()))
}

fn convert(model: &str, toml: &str, to: &str, edits: Option<&str>) -> Done {
    let to = Path::new(to);
    if to.join("tandoor.xdl").exists() {
        return Err(format!("{} already has a tandoor.xdl", to.display()));
    }
    let catalog_text = read(toml)?;
    let c = catalog::Catalog::parse(toml, &catalog_text).map_err(|e| e.to_string())?;
    let model: serde_json::Value = serde_json::from_str(&read(model)?).map_err(|e| e.to_string())?;
    let done = convert::convert(&model, &c)?;
    write(&to.join(catalog::FILE), &catalog_text)?;
    for (file, text) in &done.files {
        write(&to.join(file), text)?;
    }
    println!("{} files", done.files.len());
    done.notes.iter().for_each(|n| println!("note: {n}"));
    let Some(edits) = edits else { return Ok(()) };
    // What the model does not have: `[{"file", "why", "ops"}]`.
    let edits: Vec<serde_json::Value> = serde_json::from_str(&read(edits)?).map_err(|e| e.to_string())?;
    for e in &edits {
        let file = e["file"].as_str().unwrap_or_default();
        let s = all(Sources::read(to))?;
        let p = edit::plan(&s, file, &edit::Op::read(&e["ops"].to_string())?, None).map_err(|x| format!("{file}: {x}"))?;
        p.write(to)?;
    }
    println!("{} edits by hand", edits.len());
    Ok(())
}

fn compare(model: &str, dir: &str) -> Done {
    let model: serde_json::Value = serde_json::from_str(&read(model)?).map_err(|e| e.to_string())?;
    let p = all(tandoor_xdl::load(Path::new(dir), &[]))?;
    let lines = tandoor_xdl::compare::compare(&model, &p);
    let modules: std::collections::BTreeSet<_> = lines.iter().map(|l| &l.module).collect();
    println!("{} modules", modules.len());
    for (title, deps) in [("dependencies", true), ("settings", false)] {
        let of: Vec<_> = lines.iter().filter(|l| (l.what == "dependency") == deps).collect();
        let count = |f: &dyn Fn(&tandoor_xdl::compare::Line) -> bool| of.iter().filter(|l| f(l)).count();
        println!("{title}: {} compared, {} equal, {} different, {} missing here, {} only here", of.len(), count(&|l| l.same()),
            count(&|l| !l.same() && l.gradle.is_some() && l.tandoor.is_some()), count(&|l| l.tandoor.is_none() && l.gradle.is_some()), count(&|l| l.gradle.is_none() && l.tandoor.is_some()));
    }
    let mut open = 0;
    for l in lines.iter().filter(|l| !l.same()) {
        open += usize::from(l.reason.is_empty());
        println!("{}: {}: Gradle {}, Tandoor {}\n    {}", l.module, l.what, l.gradle.as_deref().unwrap_or("-"), l.tandoor.as_deref().unwrap_or("-"), if l.reason.is_empty() { "NOT EXPLAINED" } else { l.reason });
    }
    if open == 0 { Ok(()) } else { Err(format!("{open} differences without a reason")) }
}
