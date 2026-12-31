//! D8 and R8 as a program that was compiled ahead of time, together with the steps of the worker that call them. It starts at full
//! speed, where a new JVM spends most of a clean build on warming up. Tandoor's release workflow makes one for each version of R8.
//!
//! Such a program only ever saves time. Without one for these very jars, on another machine, or when it fails in any way,
//! the JVM does the step as before, so that errors and warnings are the JVM's too.
use crate::{engine::Res, files::{err, remove, unique}, worker::Msg};
use std::{fs, io::Read, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, thread::JoinHandle, time::{Duration, Instant}};

/// `off`, or the path of a program to use instead of a released one, for whoever makes them.
pub const VARIABLE: &str = "TANDOOR_NATIVE";
/// Code compiled ahead of time finds by name only what was listed when it was made. Without this, a lookup of anything else could go on with
/// less than a JVM finds, and R8 would write another r8.json. With it the program ends, and the JVM does the step.
pub const STRICT: &str = "-XX:MissingRegistrationReportingMode=Exit";
/// What is in the programs besides the jars of the tool `d8`.
const SOURCES: [&str; 9] = [include_str!("../../../worker/native/tandoor/Native.java"), include_str!("../../../worker/src/tandoor/ClassFiles.java"), include_str!("../../../worker/src/tandoor/D8Tool.java"),
    include_str!("../../../worker/src/tandoor/Dex.java"), include_str!("../../../worker/src/tandoor/R8Tool.java"), include_str!("../../../worker/src/tandoor/Shrink.java"),
    include_str!("../../../worker/src/tandoor/Tools.java"), include_str!("../../../worker/src/tandoor/Transform.java"), include_str!("../../../worker/src/tandoor/Worker.java")];
/// Lines with the key, the SHA-256 of the packed program and its address.
const RELEASED: &str = include_str!("../../../worker/native/released.txt");
/// How long R8 waits for a download that is still on its way.
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq)]
struct Released { sum: String, url: String }

/// The key of the program with these jars, given by their SHA-256. `engine/native_program.py` computes the same.
fn key<'a>(jars: impl IntoIterator<Item = &'a str>) -> String {
    let mut jars: Vec<&str> = jars.into_iter().collect(); jars.sort_unstable();
    let sources = SOURCES.map(|s| tandoor_resolve::net::sha256(s.as_bytes()));
    tandoor_resolve::net::sha256(sources.iter().map(String::as_str).chain(jars).flat_map(|s| [s, "\n"]).collect::<String>().as_bytes())
}
fn released(table: &str, key: &str) -> Option<Released> {
    table.lines().filter(|l| !l.starts_with('#')).find_map(|l| { let mut w = l.split_whitespace(); (w.next()? == key).then_some(())?; Some(Released { sum: w.next()?.into(), url: w.next()?.into() }) })
}
/// The programs use the instructions of x86-64-v3.
fn runs_here() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    { use std::arch::is_x86_feature_detected as has; has!("avx2") && has!("bmi1") && has!("bmi2") && has!("fma") && has!("f16c") && has!("lzcnt") && has!("movbe") }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    false
}
/// Steps that the program has, without changes to classes that need more jars of the project.
pub fn suits(m: &Msg) -> bool {
    m.get("step").is_some_and(|s| ["dex", "dex-merge", "global-synthetics", "l8", "shrink", "l8-classes", "l8-shrink"].contains(&s))
        && !m.0.iter().any(|(k, _)| ["hilt", "perf", "jacoco", "tool"].contains(&k.as_str()))
}

/// Gets, checks and unpacks a program, unless the store has it.
fn get(r: &Released, store: &Path) -> Res<PathBuf> {
    let to = store.join("native").join(&r.sum); let program = to.join("program"); if program.is_file() { return Ok(program); }
    let net = tandoor_resolve::net::Net::new(false, vec![]);
    let packed = net.get(&r.url).map_err(|e| e.to_string())?.ok_or_else(|| format!("{} is not there", r.url))?;
    if tandoor_resolve::net::sha256(&packed) != r.sum { return Err(format!("{} has another checksum than Tandoor expects", r.url)); }
    let new = store.join("new"); let tmp = new.join(unique()); fs::create_dir_all(&tmp).map_err(err(&tmp))?; fs::create_dir_all(to.parent().unwrap()).map_err(err(&to))?;
    let unpack = || -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let file = tmp.join("program"); let mut bytes = vec![]; flate2::read::MultiGzDecoder::new(&packed[..]).read_to_end(&mut bytes)?;
        fs::write(&file, bytes)?; fs::set_permissions(&file, fs::Permissions::from_mode(0o755))
    };
    if let Err(e) = unpack() { let _ = remove(&tmp); return Err(err(&tmp)(e)); }
    // Another process may have been faster; its program is the same.
    if let Err(e) = fs::rename(&tmp, &to) { let _ = remove(&tmp); if !program.is_file() { return Err(err(&to)(e)); } }
    Ok(program)
}

/// The program for this build, which may still be on its way.
#[derive(Default)]
pub struct Program { coming: Mutex<Option<JoinHandle<Res<PathBuf>>>>, here: OnceLock<Option<PathBuf>> }
impl Program {
    /// Starts to get it, if there is one. `jars`: the SHA-256 of the files of the tool `d8`.
    pub fn begin<'a>(&self, jars: impl IntoIterator<Item = &'a str>, store: &Path, offline: bool) {
        if self.here.get().is_some() || self.coming.lock().unwrap().is_some() { return; }
        match std::env::var(VARIABLE).as_deref() { Ok("off") => return self.give_up(), Ok(p) if !p.is_empty() => { let _ = self.here.set(Some(p.into())); return } _ => {} }
        if !runs_here() { return self.give_up(); }
        let Some(r) = released(RELEASED, &key(jars)) else { return self.give_up() };
        self.start(r, store, offline);
    }
    fn start(&self, r: Released, store: &Path, offline: bool) {
        let mut coming = self.coming.lock().unwrap(); if self.here.get().is_some() || coming.is_some() { return; }
        if offline && !store.join("native").join(&r.sum).join("program").is_file() { return self.give_up(); }
        let store = store.to_path_buf(); *coming = Some(std::thread::spawn(move || get(&r, &store)));
    }
    /// From now on the JVM does everything.
    pub fn give_up(&self) { let _ = self.here.set(None); }
    /// The program if it is here. Only R8, which has the machine to itself, waits for it. `Err`: why it did not come, said once.
    pub fn ready(&self, wait: bool) -> Res<Option<&Path>> {
        if self.here.get().is_none() {
            let mut coming = self.coming.lock().unwrap(); let end = Instant::now() + PATIENCE;
            while wait && coming.as_ref().is_some_and(|c| !c.is_finished()) && Instant::now() < end { std::thread::sleep(Duration::from_millis(20)); }
            if coming.as_ref().is_some_and(|c| c.is_finished()) {
                let got = coming.take().unwrap().join().unwrap_or_else(|_| Err("the download broke".into()));
                let _ = self.here.set(got.as_ref().ok().cloned()); got?;
            }
        }
        Ok(self.here.get().and_then(|p| p.as_deref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test] fn the_table_has_only_whole_lines() {
        for l in RELEASED.lines().filter(|l| !l.starts_with('#')) {
            let w: Vec<&str> = l.split_whitespace().collect(); assert_eq!(w.len(), 3, "{l}");
            for sum in &w[..2] { assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())); }
            assert!(w[2].starts_with("https://github.com/aglose/tandoor/releases/download/"), "{l}");
        }
    }
    #[test] fn a_key_stands_for_the_jars_in_any_order() {
        assert_eq!(key(["a", "b"]), key(["b", "a"])); assert_ne!(key(["a", "b"]), key(["a", "c"]));
        let table = format!("# {} no no\n{} sum url\n", key(["a"]), key(["b"]));
        assert_eq!(released(&table, &key(["a"])), None); assert_eq!(released(&table, &key(["b"])), Some(Released { sum: "sum".into(), url: "url".into() }));
    }
    #[test] fn changes_that_need_more_jars_belong_to_the_jvm() {
        for s in ["dex", "shrink", "l8-shrink"] { assert!(suits(&Msg::step(s).with("in", "x"))); }
        for k in ["hilt", "perf", "jacoco", "tool"] { assert!(!suits(&Msg::step("dex").with(k, "x"))); }
        for s in ["kotlin", "ping", "javac"] { assert!(!suits(&Msg::step(s))); }
    }
    #[test] fn the_script_that_makes_programs_knows_the_same_key() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."); let project = engine.join("example");
        let lock = crate::lock::Lock::parse(&fs::read_to_string(project.join("tandoor.lock")).unwrap()).unwrap(); let jars: Vec<&str> = lock.parts("d8").filter_map(|n| lock.libraries.get(n)).flatten().map(|f| f.sum.as_str()).collect(); assert!(!jars.is_empty());
        let o = std::process::Command::new("python3").arg("-B").arg(engine.join("native_program.py")).arg("key").arg(project).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), key(jars), "{}", String::from_utf8_lossy(&o.stderr));
    }
    fn packed(at: &Path, text: &[u8]) -> Released {
        fs::create_dir_all(at).unwrap(); let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast()); z.write_all(text).unwrap(); let b = z.finish().unwrap();
        fs::write(at.join("p.gz"), &b).unwrap(); Released { sum: tandoor_resolve::net::sha256(&b), url: format!("file://{}", at.join("p.gz").display()) }
    }
    #[test] fn only_checked_bytes_are_unpacked() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(unique()); let r = packed(&d, b"program"); let p = Program::default();
        p.start(Released { sum: r.sum.clone(), url: r.url.clone() }, &d.join("store"), false);
        let at = p.ready(true).unwrap().unwrap().to_path_buf(); assert_eq!(fs::read(&at).unwrap(), b"program"); assert_eq!(fs::metadata(&at).unwrap().permissions().mode() & 0o777, 0o755);
        // Now it is in the store, also without a network.
        fs::remove_file(d.join("p.gz")).unwrap(); let p = Program::default(); p.start(r, &d.join("store"), true); assert_eq!(p.ready(true).unwrap(), Some(&*at));
        let mut wrong = packed(&d.join("2"), b"other"); wrong.sum = "0".repeat(64); let p = Program::default(); p.start(wrong, &d.join("store"), false);
        assert!(p.ready(true).unwrap_err().contains("checksum")); assert_eq!(p.ready(true).unwrap(), None); assert!(!d.join("store/native").join("0".repeat(64)).exists());
        let p = Program::default(); p.start(packed(&d.join("3"), b"third"), &d.join("store"), true); assert_eq!(p.ready(true).unwrap(), None);
        fs::remove_dir_all(d).unwrap();
    }
}
