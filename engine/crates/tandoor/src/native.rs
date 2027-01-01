//! Optional project-built D8 and experimental R8. The trusted pin is supplied
//! separately from the directory, never read from the project or a download.
use crate::{engine::{Engine, Res}, files::{err, remove, write}, lock::Lock, settings::Machine, worker::{Answer, Msg, Worker}};
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}, process::Command, sync::{Mutex, OnceLock, atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed}}};
use tandoor_resolve::net::sha256;

// Keep the recipe, worker sources and class path (including order) in step with native_program.py.
fn program_key(lock: &Lock, shrink: Option<(&Path, &str, &str)>) -> Option<String> {
    macro_rules! java { ($($name:literal),*) => { [
        include_str!("../../../native_program.py"),
        include_str!("../../../worker/native/tandoor/Native.java"),
        $(include_str!(concat!("../../../worker/src/tandoor/", $name, ".java"))),*
    ] } }
    let sources = java!("ClassFiles", "D8Tool", "Dex", "Tools", "Transform", "Worker");
    let mut lines = sources.map(|s| sha256(s.as_bytes())).to_vec();
    for name in lock.parts("d8") {
        for jar in lock.libraries.get(name)? {
            lines.push(format!("d8 {name} {}", jar.sum));
        }
    }
    if lines.len() == sources.len() { return None; }
    if let Some((path, variant, module)) = shrink {
        lines.extend([
            include_str!("../../../native_r8.py"),
            include_str!("../../../worker/native-r8/tandoor/Native.java"),
            include_str!("../../../worker/src/tandoor/R8Tool.java"),
            include_str!("../../../worker/src/tandoor/Shrink.java"),
        ].map(|s| sha256(s.as_bytes())));
        lines.extend([crate::files::sha256(path).ok()?, variant.to_owned(), module.to_owned()]);
    }
    Some(sha256(format!("{}\n", lines.join("\n")).as_bytes()))
}

fn enabled(m: Machine, threads: usize, heap: &str) -> bool {
    !m.shared && m.cpus >= 4 && m.memory >= 15 * 1024 && threads >= 4 && heap == "6g"
}

fn platform() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        use std::arch::is_x86_feature_detected as has;
        has!("avx2") && has!("bmi1") && has!("bmi2") && has!("fma") && has!("f16c") && has!("lzcnt") && has!("movbe")
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    false
}

fn suits(m: &Msg) -> bool {
    matches!(m.get("step"), Some("dex" | "dex-merge" | "global-synthetics"))
        && m.get("debug") == Some("true") && m.get("d8").is_some()
        && m.list("globals").all(|g| g == "universal")
        && ["changed", "about", "hilt", "perf", "jacoco", "paparazzi", "tool"].iter().all(|k| m.get(k).is_none())
}

#[derive(serde::Deserialize)]
struct Manifest { key: String, program: String, target: String, stage: Option<String>, diagnostics: Option<String> }

fn verified(dir: &Path, pin: &str, expected: &str, name: &str) -> Option<(fs::File, Manifest)> {
    use sha2::{Digest, Sha256};
    if !dir.is_absolute() { return None; }
    let bytes = fs::read(dir.join("manifest.json")).ok()?;
    if sha256(&bytes) != pin { return None; }
    let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
    if manifest.key != expected || manifest.target != "linux-x86-64-v3" { return None; }
    let mut file = fs::File::open(dir.join(name)).ok()?;
    if !file.metadata().ok()?.is_file() { return None; }
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    (format!("{:x}", digest.finalize()) == manifest.program).then_some((file, manifest))
}

fn start(e: &Engine, dir: &Path, dirs: &Mutex<BTreeSet<PathBuf>>, shrink: bool) -> Option<(Worker, Manifest)> {
    use std::os::fd::AsRawFd;
    if !platform() || !enabled(Machine::here(), e.threads, e.heap())
        || std::env::var_os("TANDOOR_JAVA_OPTIONS").is_some_and(|s| !s.is_empty()) { return None; }
    let pin = std::env::var(if shrink { "TANDOOR_NATIVE_R8_SHA256" } else { "TANDOOR_NATIVE_SHA256" }).ok()?;
    let lock = e.p.root.join("tandoor.lock");
    let expected = program_key(&e.lock, shrink.then_some((&lock, &e.v.name, &e.app)))?;
    let (file, manifest) = verified(dir, &pin, &expected, if shrink { "r8" } else { "d8" })?;
    // Run the file we hashed, even if the directory is replaced. The tracing
    // launcher is a script, so its interpreter must be able to open this fd too.
    let exec = rustix::io::dup(&file).ok()?;
    let mut command = Command::new(format!("/proc/self/fd/{}", exec.as_raw_fd()));
    command.args([if shrink { "-Xmx6g" } else { "-Xmx3072m" }, "-Xss8m", "-XX:MissingRegistrationReportingMode=Exit"]);
    fs::create_dir_all(&e.dir).ok()?;
    let w = Worker::run(&mut command, &e.dir.join("program.log")).ok()?;
    drop(exec);
    for d in dirs.lock().unwrap().iter() { write(&d.join("program.pid"), w.pid().to_string().as_bytes()).ok()?; }
    w.bounded(Msg::step("ping"), 30).ok()?;
    Some((w, manifest))
}

#[derive(Default)]
pub struct Program {
    worker: OnceLock<Option<Worker>>,
    failed: AtomicBool,
    done: AtomicUsize,
    warning_retries: AtomicUsize,
}

impl Program {
    pub fn stats(&self) -> Option<serde_json::Value> {
        let worker = self.worker.get()?;
        Some(serde_json::json!({
            "completed": self.done.load(Relaxed),
            "warningRetries": self.warning_retries.load(Relaxed),
            "fallback": worker.is_none() || self.failed.load(Relaxed),
        }))
    }

    pub fn call(&self, e: &Engine, m: &Msg, dirs: &Mutex<BTreeSet<PathBuf>>) -> Res<Option<Answer>> {
        if !suits(m) || self.failed.load(Relaxed) { return Ok(None); }
        let Some(dir) = std::env::var_os("TANDOOR_NATIVE").map(PathBuf::from).filter(|p| p.is_absolute()) else { return Ok(None) };
        if !fresh(m) { return Ok(None); }
        let Some(worker) = self.worker.get_or_init(|| start(e, &dir, dirs, false).map(|pair| pair.0)) else { return Ok(None) };
        match worker.bounded(m.clone(), 300) {
            // D8 includes runtime-specific exception details in some diagnostics.
            // Never combine a JVM warning with outputs from a different invocation.
            Ok(a) if !a.notes.is_empty() => {
                self.warning_retries.fetch_add(1, Relaxed);
                discard(m)?;
                Ok(None)
            }
            Ok(a) => { self.done.fetch_add(1, Relaxed); Ok(Some(a)) }
            Err(_) => {
                self.failed.store(true, Relaxed);
                discard(m)?;
                Ok(None)
            }
        }
    }
}

// Only touch new outputs owned by this step. A crash after the first write
// must not leave a partial graph or extra files for the JVM retry to inherit.
fn fresh(m: &Msg) -> bool {
    let Some(out) = m.get("out").map(Path::new) else { return false };
    (matches!(out.try_exists(), Ok(false)) || out.read_dir().is_ok_and(|mut files| files.next().is_none()))
        && m.list("graph").all(|p| matches!(Path::new(p).try_exists(), Ok(false)))
}

fn discard(m: &Msg) -> Res {
    for path in m.list("out").chain(m.list("graph")) { remove(Path::new(path))?; }
    let out = Path::new(m.get("out").unwrap());
    fs::create_dir_all(out).map_err(crate::files::err(out))
}

/// Redirect only the outputs. Rules and startup profiles under reports are
/// inputs with meaningful origins, including paths in configuration.txt.
fn staged(m: &Msg, to: &Path) -> Option<Msg> {
    if m.get("step") != Some("shrink") || m.get("debug") != Some("false") || m.get("d8").is_none()
        || ["split", "hilt", "perf", "jacoco", "tool", "paparazzi"].iter().any(|k| m.get(k).is_some()) {
        return None;
    }
    let reports = Path::new(m.get("reports")?);
    m.get("out")?;
    let mut request = m.clone();
    for (key, value) in &mut request.0 {
        match key.as_str() {
            "reports" => *value = to.to_str()?.into(),
            "out" | "resOut" | "javaOut" | "profileOut" => {
                let p = Path::new(value);
                if p.parent()? != reports { return None; }
                *value = to.join(p.file_name()?).to_str()?.into();
            }
            _ => {}
        }
    }
    Some(request)
}

fn complete(m: &Msg, to: &Path) -> bool {
    ["r8.json", "mapping.txt", "dex/classes.dex"].iter().all(|f| to.join(f).is_file())
        // References in the resource log can vary, but the log must still exist.
        && (m.get("resOut").is_none() || to.join("resources.txt").is_file())
        && ["javaOut", "profileOut", "resOut"].iter().all(|k| m.list(k).all(|p| Path::new(p).is_file()))
}

/// Always remove partial native output before the caller can retry. A failure
/// while installing a completed result is a normal build I/O error.
fn install(from: &Path, reports: &Path, success: bool) -> Res {
    if success {
        for entry in fs::read_dir(from).map_err(err(from))? {
            let entry = entry.map_err(err(from))?;
            let dest = reports.join(entry.file_name());
            if dest.try_exists().map_err(err(&dest))? { return Err(format!("unexpected shrink output {}", dest.display())); }
            fs::rename(entry.path(), &dest).map_err(err(&dest))?;
        }
    }
    remove(from)
}

#[derive(Default)]
pub struct Shrink(Mutex<Option<serde_json::Value>>);

impl Shrink {
    pub fn stats(&self) -> Option<serde_json::Value> { self.0.lock().unwrap().clone() }

    pub fn call(&self, e: &Engine, m: &Msg, workers: &crate::worker::Workers, dirs: &Mutex<BTreeSet<PathBuf>>) -> Res<Option<Answer>> {
        let Some(dir) = std::env::var_os("TANDOOR_NATIVE_R8").map(PathBuf::from).filter(|p| p.is_absolute()) else { return Ok(None) };
        let Some(reports) = m.get("reports").map(Path::new) else { return Ok(None) };
        let to = reports.join(format!(".native-{}", crate::files::unique()));
        let Some(req) = staged(m, &to) else { return Ok(None) };
        let mut stats = self.0.lock().unwrap();
        *stats = Some(serde_json::json!({"completed":0,"fallback":true}));
        // The scheduler reserves the entire heap for shrink. Wait for Kotlin
        // to exit before launching the six GiB program, as for JVM shrink.
        let _slot = workers.exclusive();
        e.finish_compiler_plan();
        let Some((worker, manifest)) = start(e, &dir, dirs, true) else { return Ok(None) };
        fs::create_dir(&to).map_err(err(&to))?;
        let result = worker.bounded(req.clone(), 900);
        drop(worker);
        if let Ok(answer) = result {
            let mut notes: Vec<_> = answer.notes.iter().map(|n| (n.error, &n.text)).collect();
            // R8 emits diagnostics on multiple threads. The engine displays them in sorted order.
            notes.sort_unstable();
            let digest = sha256(&serde_json::to_vec(&notes).unwrap());
            let training = matches!(manifest.stage.as_deref(), Some("trace" | "train" | "check"));
            if complete(&req, &to) && (training || manifest.diagnostics.as_ref() == Some(&digest)) {
                install(&to, reports, true)?;
                *stats = Some(serde_json::json!({"completed":1,"fallback":false,"diagnostics":digest}));
                return Ok(Some(answer));
            }
        }
        install(&to, reports, false)?;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(lock: &Lock) -> Option<String> { program_key(lock, None) }
    fn verified(dir: &Path, pin: &str, expected: &str) -> Option<(fs::File, Manifest)> {
        super::verified(dir, pin, expected, "d8")
    }
    use crate::files::unique;

    #[test]
    fn same_key_as_the_builder_and_only_for_the_locked_class_path() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let project = engine.join("example");
        let mut lock = Lock::parse(&fs::read_to_string(project.join("tandoor.lock")).unwrap()).unwrap();
        let command = Command::new("python3").arg("-B").arg(engine.join("native_program.py"))
            .arg("key").arg(project).output().unwrap();
        assert!(command.status.success(), "{}", String::from_utf8_lossy(&command.stderr));
        let expected = key(&lock).unwrap();
        assert_eq!(String::from_utf8_lossy(&command.stdout).trim(), expected);
        let name = lock.parts("d8").next().unwrap().clone();
        lock.libraries.get_mut(&name).unwrap()[0].sum = "0".repeat(64);
        assert_ne!(key(&lock).unwrap(), expected);
        lock.libraries.remove(&name);
        assert!(key(&lock).is_none());
        assert!(key(&Lock::default()).is_none());
    }

    #[test]
    fn untrusted_manifest_stale_key_and_changed_program_are_rejected() {
        let dir = std::env::temp_dir().join(unique());
        fs::create_dir(&dir).unwrap();
        let bytes = b"project-built";
        let manifest = serde_json::json!({"key":"one", "target":"linux-x86-64-v3", "program":sha256(bytes)}).to_string();
        let pin = sha256(manifest.as_bytes());
        fs::write(dir.join("manifest.json"), &manifest).unwrap();
        fs::write(dir.join("d8"), bytes).unwrap();
        assert!(verified(&dir, &pin, "one").is_some());
        assert!(verified(&dir, &pin, "two").is_none());
        assert!(verified(&dir, "", "one").is_none());
        fs::write(dir.join("d8"), b"other program").unwrap();
        assert!(verified(&dir, &pin, "one").is_none());
        fs::write(dir.join("manifest.json"), manifest.replace(&sha256(bytes), &sha256(b"other program"))).unwrap();
        assert!(verified(&dir, &pin, "one").is_none());
        remove(&dir).unwrap();
    }

    #[test]
    fn only_full_debug_d8_on_large_one_shot_machines() {
        let machine = Machine { memory: 15980, cpus: 4, free: None, shared: false };
        assert!(enabled(machine, 4, "6g"));
        assert!(!enabled(Machine { cpus: 2, ..machine }, 4, "6g"));
        assert!(!enabled(Machine { memory: 8192, ..machine }, 4, "6g"));
        assert!(!enabled(Machine { shared: true, ..machine }, 4, "6g"));
        assert!(!enabled(machine, 2, "6g"));
        assert!(!enabled(machine, 4, "3g"));
        let request = |s| Msg::step(s).with("debug", "true").with("d8", "builder.jar");
        for step in ["dex", "dex-merge", "global-synthetics"] { assert!(suits(&request(step))); }
        for step in ["l8", "l8-classes", "l8-shrink", "shrink", "kotlin"] { assert!(!suits(&request(step))); }
        for extra in ["hilt", "perf", "jacoco", "tool", "paparazzi", "changed", "about", "globals"] {
            assert!(!suits(&request("dex").with(extra, "x")));
        }
        assert!(!suits(&Msg::step("dex").with("d8", "jar").with("debug", "false")));
    }

    #[test]
    fn a_retry_sees_no_partial_dex_or_graph() {
        let dir = std::env::temp_dir().join(unique());
        let out = dir.join("out");
        let graph = dir.join("graph");
        let m = Msg::step("dex").with("out", out.to_string_lossy()).with("graph", graph.to_string_lossy());
        assert!(fresh(&m));
        fs::create_dir_all(&out).unwrap();
        assert!(fresh(&m));
        fs::write(out.join("partial"), b"x").unwrap();
        assert!(!fresh(&m));
        fs::write(&graph, b"x").unwrap();
        discard(&m).unwrap();
        assert!(fresh(&m));
        assert!(!graph.exists() && !out.join("partial").exists());
        remove(&dir).unwrap();
    }

    #[test]
    fn shrink_key_includes_the_lock_and_variant() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let project = engine.join("example");
        let file = project.join("tandoor.lock");
        let lock = Lock::parse(&fs::read_to_string(&file).unwrap()).unwrap();
        let expected = program_key(&lock, Some((&file, "release", ":app"))).unwrap();
        let command = Command::new("python3").arg("-B").arg(engine.join("native_program.py"))
            .arg("key-r8").arg(project).args(["release", ":app"]).output().unwrap();
        assert!(command.status.success());
        assert_eq!(String::from_utf8_lossy(&command.stdout).trim(), expected);
        assert_ne!(program_key(&lock, Some((&file, "another", ":app"))).unwrap(), expected);
        assert_ne!(program_key(&lock, Some((&file, "release", ":another"))).unwrap(), expected);
        assert_ne!(key(&lock).unwrap(), expected);
    }

    #[test]
    fn failed_shrink_discards_only_staged_files() {
        let root = std::env::temp_dir().join(unique());
        let to = root.join(".native");
        let m = Msg::step("shrink").with("debug", "false").with("d8", "builder.jar")
            .with("reports", root.to_string_lossy()).with("out", root.join("dex").to_string_lossy())
            .with("startup", root.join("startup.txt").to_string_lossy())
            .with("resOut", root.join("resources.pb").to_string_lossy())
            .with("profileOut", root.join("profile.txt").to_string_lossy())
            .with("javaOut", root.join("java.jar").to_string_lossy());
        for extra in ["hilt", "perf", "jacoco", "tool", "split"] {
            assert!(staged(&m.clone().with(extra, "x"), &to).is_none());
        }
        assert!(staged(&m.clone().with("out", "/outside"), &to).is_none());
        let staged = staged(&m, &to).unwrap();
        assert_eq!(staged.get("startup"), m.get("startup"));
        fs::create_dir_all(to.join("dex")).unwrap();
        fs::write(root.join("startup.txt"), b"keep").unwrap();
        fs::write(to.join("dex/classes.dex"), b"partial").unwrap();
        assert!(!complete(&staged, &to));
        install(&to, &root, false).unwrap();
        assert!(!to.exists() && !root.join("dex").exists());
        assert_eq!(fs::read(root.join("startup.txt")).unwrap(), b"keep");
        fs::create_dir_all(to.join("dex")).unwrap();
        for f in ["dex/classes.dex", "r8.json", "mapping.txt", "java.jar", "resources.pb", "profile.txt"] {
            fs::write(to.join(f), b"ok").unwrap();
        }
        assert!(!complete(&staged, &to));
        fs::write(to.join("resources.txt"), b"raw resource log").unwrap();
        assert!(complete(&staged, &to));
        install(&to, &root, true).unwrap();
        assert!(!to.exists() && complete(&m, &root));
        assert_eq!(fs::read(root.join("resources.txt")).unwrap(), b"raw resource log");
        remove(&root).unwrap();
    }
}
