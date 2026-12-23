#[allow(dead_code)] mod reach;
#[allow(dead_code)] mod sched;
mod shape;
#[allow(dead_code)] mod worker;
use std::{fs, io::Write, path::Path};

/// For now only what the measurements need: `kiln classes FOLDER…` prints name, shape, declared and mentioned classes of every class file; `kiln shape FILE…` prints what generators can see of a Kotlin file.
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.first().map(String::as_str) == Some("shape") { for f in &a[1..] { println!("{}", fs::read(f).map_or("-".into(), |b| shape::kotlin(&b).to_hex().to_string())); } return; }
    if a.first().map(String::as_str) != Some("classes") { eprintln!("kiln: this engine is not usable yet"); std::process::exit(2); }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for d in &a[1..] { let mut v = vec![]; walk(Path::new(d), &mut v); for p in v {
        let r = fs::read(&p).map_err(|e| e.to_string()).and_then(|b| Ok((shape::class(&b)?, shape::refs(&b)?)));
        match r { Ok((s, r)) => { let _ = writeln!(out, "{}\t{}\t{}\t{}", r.name, s.map_or("-".into(), |h| h.to_hex()[..16].to_string()), r.declared.join(","), r.mentioned.join(",")); } Err(e) => { eprintln!("{}: {e}", p.display()); std::process::exit(1); } }
    } }
}
fn walk(d: &Path, out: &mut Vec<std::path::PathBuf>) { if let Ok(l) = fs::read_dir(d) { for e in l.flatten() { let p = e.path(); if p.is_dir() { walk(&p, out) } else if p.extension().is_some_and(|x| x == "class") { out.push(p) } } } }
