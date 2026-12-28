//! The commands that read and change build files.
use crate::server::Out;
use tandoor_xdl::{edit, format, project::{Evaluated, Sources}};
use std::{fs, path::Path};

type Res = Result<(), String>;
pub fn all<T>(r: Result<T, Vec<tandoor_xdl::diag::Diag>>) -> Result<T, String> { r.map_err(|e| e.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n")) }

pub fn check(root: &Path, json: bool, out: &Out) -> Res { let p = all(tandoor_xdl::load(root, &[]))?; out('o', &if json { serde_json::json!({ "ok": true, "project": p.name, "modules": p.modules.len() }).to_string() } else { format!("{}: {} modules, no errors", p.name, p.modules.len()) }); Ok(()) }
/// The values in effect and where each comes from.
pub fn show(root: &Path, module: Option<&str>, json: bool, out: &Out) -> Res {
    let s = all(Sources::read(root))?; let e = Evaluated::new(&s); let mut wrong = e.errors.clone(); if wrong.is_empty() { wrong = e.project().err().unwrap_or_default(); } let i = module.map(|m| s.find(m).ok_or_else(|| format!("there is no module {m}"))).transpose()?;
    if json { let mut v = e.json(); if let Some(i) = i { let errors = v["errors"].take(); v = v["modules"][i].take(); v["errors"] = errors; } v["ok"] = wrong.is_empty().into(); out('o', &format!("{v:#}")); return if wrong.is_empty() { Ok(()) } else { Err(String::new()) }; }
    for v in match i { Some(i) => e.shown(i), None => e.shown_project() } { out('o', &format!("{:60} {:50} {}:{} ({})", v.path, v.value, v.file, v.line, v.by)); } if wrong.is_empty() { Ok(()) } else { all(Err(wrong)) }
}
pub fn fmt(files: &[&str], check: bool) -> Res {
    let mut bad = vec![];
    for f in files { let old = fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?; let new = format::format(f, &old).map_err(|e| e.to_string())?; if old != new { if check { bad.push(*f); } else { crate::files::write(Path::new(f), new.as_bytes())?; } } }
    if bad.is_empty() { Ok(()) } else { Err(format!("not in the usual form (`tandoor fmt` changes that): {}", bad.join(", "))) }
}
/// Changes a build file by operations. Nothing is written if the result has an error, or if the file is not the `expected` one any more.
pub fn change(root: &Path, file: &str, ops: &str, expected: Option<&str>, dry: bool, out: &Out) -> Res {
    let s = all(Sources::read(root))?; let p = edit::plan(&s, file, &edit::Op::read(ops)?, expected).map_err(|e| e.to_string())?; out('o', p.diff.trim_end());
    for m in &p.changed { out('o', &format!("{} changes in {}", m.module, m.values.iter().map(|v| v.path.as_str()).collect::<Vec<_>>().join(", "))); }
    if dry { Ok(()) } else { p.write(root) }
}
