//! A saved copy of the compiler's loaded classes, so that the next JVM maps them instead of reading, checking and linking
//! some ten thousand of them from jars. That is most of what a compile costs more in a new JVM, next to its JIT.
//!
//! Java writes such an archive when a process ends. The one that compiles for the user is never asked to: an idle server starts
//! another one with the lowest priority, lets it repeat a whole compilation of this project into a folder of its own, and keeps
//! the archive for every project on this machine with the same JDK, compilers and options. The next command ends it at once.
//! Java itself compares an archive with the JDK and the jars, and starts without it if anything differs.
use crate::{engine::{hash, s, Engine, Res}, files::{err, remove, unique}, worker::{Msg, Worker}};
use std::{fs, path::{Path, PathBuf}, process::Command, sync::{Arc, Mutex}, time::{Duration, SystemTime}};

/// How long nobody may have asked for anything before it starts.
pub const QUIET: Duration = Duration::from_secs(10);
/// About 100 MB each. Those used last stay.
const KEEP: usize = 5;
const FILE: &str = "classes.jsa";
const SIZE: &str = "classes.size";
const NAMES: &str = "classes.txt";
/// Java writes what it thinks of an archive to standard output, where the answers go.
const LOG: [&str; 2] = ["-Xlog:disable", "-Xlog:all=warning:stderr"];

/// Everything to make one archive.
#[derive(Clone)]
pub struct Training { to: PathBuf, java: PathBuf, options: Vec<String>, class_path: String, request: Option<Msg>, tries: u8 }

static RUNNING: Mutex<Option<(Arc<Worker>, PathBuf)>> = Mutex::new(None);

/// The options for a JVM with this class path, and what would make the archive if there is none yet. `options` must not
/// depend on the project, and nobody else may have set up an archive in `given`.
pub fn options(store: &Path, java: &Path, options: &[String], heap: &str, class_path: &str, given: &str) -> (Vec<String>, Option<Training>) {
    if given.contains("Archive") || given.contains("-Xshare") || class_path.split(':').any(|f| !Path::new(f).is_file()) { return (vec![], None); }
    let Ok(release) = fs::read_to_string(java.join("release")) else { return (vec![], None) };
    let to = store.join("cds").join(&hash([&s(java), &release, class_path, given].into_iter().map(String::from).chain(options.iter().cloned())));
    if !to.is_dir() {
        let options = [format!("-Xmx{heap}")].into_iter().chain(options.iter().cloned()).chain(given.split_whitespace().map(String::from)).collect();
        return (vec![], Some(Training { to, java: java.into(), options, class_path: class_path.into(), request: None, tries: 3 }));
    }
    let _ = fs::write(to.join("used"), b"");
    let mut o: Vec<String> = LOG.map(String::from).into();
    // Without the archive this JDK cannot make one, but its list still helps. Check its length first: JDK 17 maps a truncated archive and faults.
    let file = to.join(FILE);
    let expected = fs::read_to_string(to.join(SIZE)).ok().and_then(|t| t.trim().parse::<u64>().ok());
    if expected.is_some() && fs::metadata(&file).ok().map(|m| m.len()) == expected {
        o.push(format!("-XX:SharedArchiveFile={}", s(&file)));
    }
    if to.join(NAMES).is_file() { o.push(format!("-Dtandoor.classes={}", s(&to.join(NAMES)))); }
    (o, None)
}

/// Whether every `arg` in `args` is read-only and cannot load an extra plugin or write outside `work`.
fn safe_args<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    let mut next_value = false;
    for v in args {
        if next_value {
            if v.is_empty() || v.starts_with('-') { return false; }
            next_value = false;
            continue;
        }
        match v {
            "-no-stdlib" | "-no-reflect" | "-no-jdk" | "-Werror" | "-nowarn" | "-progressive" | "-Xmulti-platform"
            | "-Xuse-inline-scopes-numbers" | "-Xallow-unstable-dependencies" | "-Xuse-metadata-on-incremental-classpath" => {}
            "-jvm-target" | "-module-name" | "-jdk-home" | "-language-version" | "-api-version" => next_value = true,
            _ if v.starts_with("-opt-in=") || v.starts_with("-Xcommon-sources=") || v.starts_with("-Xfragments=")
                || v.starts_with("-Xfragment-sources=") || v.starts_with("-Xfragment-refines=")
                || v.starts_with("-Xfriend-paths=") => {}
            _ if v.starts_with("-Xcompiler-plugin-order=") => {
                let order = &v["-Xcompiler-plugin-order=".len()..];
                if order.is_empty() || !order.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-,>".contains(&b)) { return false; }
            }
            _ => {
                let t = v.to_ascii_lowercase();
                if !(t.starts_with("-x") && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=+.:,*".contains(&b))
                    && !["dump", "report", "profile", "plugin", "path", "file", "dir", "root", "output", "script", "dest"].iter().any(|w| t.contains(w)))
                {
                    return false;
                }
            }
        }
    }
    !next_value
}

/// The whole compilation that `q` is a part of, with all its results in `work`. `None` if it might write anywhere else. `known` are the
/// compiler plugins that do not: those of Kotlin and Metro, and not one that only this project has.
fn elsewhere(q: &Msg, work: &str, known: &[String]) -> Option<Msg> {
    if q.get("step") != Some("kotlin") || ["edit-session", "ledger-source", "child-plugin"].iter().any(|k| q.get(k).is_some()) { return None; }
    if !q.list("plugin").all(|p| known.iter().any(|k| k == p)) || !safe_args(q.list("arg")) { return None; }
    let at = format!("{}/", q.get("module-out")?);
    let mut to = Msg::default();
    for (k, v) in &q.0 {
        let v = match k.as_str() {
            // `work` has nothing that could be incremental.
            "modified" | "removed" | "alias-witness" | "verify-readers" => continue,
            "changes" => "unknown".into(),
            "libs-same" => "false".into(),
            "module-out" => work.into(),
            "out" | "names" | "ic" => format!("{work}/{}", v.strip_prefix(&at)?),
            "plugin-option" => {
                if v.replace(&at, "").contains('/') && !v.contains(":stabilityConfigurationPath=") { return None; }
                v.replace(&at, &format!("{work}/"))
            }
            _ => v.clone(),
        };
        to = to.with(k, v);
    }
    Some(to)
}

impl Training {
    /// Remembers the largest compilation of this server.
    pub fn saw(&mut self, q: &Msg, known: impl FnOnce() -> Vec<String>) {
        if q.get("step") != Some("kotlin") || q.list("source").count() <= self.request.as_ref().map_or(0, |r| r.list("source").count()) { return; }
        if elsewhere(q, "/", &known()).is_some() { self.request = Some(q.clone()); }
    }

    /// Makes the archive in a thread. `stop` ends it.
    fn start(self, known: Vec<String>) -> Option<std::thread::JoinHandle<()>> {
        let cds = self.to.parent()?.to_path_buf();
        fs::create_dir_all(&cds).ok()?;
        tidy(&cds);
        let tmp = cds.join(format!("new-{}", unique()));
        let request = elsewhere(self.request.as_ref()?, &s(&tmp.join("work")), &known)?;
        fs::create_dir_all(tmp.join("work")).ok()?;
        // C1 alone needs half the CPU, and the archive has no compiled code.
        let mut c = Command::new("nice");
        c.args(["-n", "19"]).arg(self.java.join("bin/java")).args(&self.options).args(LOG)
            .args(["-XX:TieredStopAtLevel=1", &format!("-XX:ArchiveClassesAtExit={FILE}"), "-Xlog:class+load=info:file=loaded:none:filecount=0"])
            .args(["-cp", &self.class_path, "tandoor.Worker"]).current_dir(&tmp);
        let Ok(w) = Worker::run(&mut c, &tmp.join("log")) else { let _ = remove(&tmp); return None };
        let w = Arc::new(w);
        *RUNNING.lock().unwrap() = Some((w.clone(), tmp.clone()));
        Some(std::thread::spawn(move || {
            let work = tmp.join("work");
            let snapshot = Msg::step("snapshot").all("compiler", request.list("compiler")).all("plugin", request.list("plugin"))
                .with("entry", request.get("out").unwrap_or("")).with("to", s(&work.join("snapshots"))).with("members", "true");
            let compiled = w.call(request).is_ok() && w.call(snapshot).is_ok();
            let ended = compiled && w.finish();
            // Whoever takes it out of here may touch the folder.
            let Some((_, tmp)) = take(&w) else { return };
            // A compilation that failed says nothing about this JDK: its sources may have changed.
            if compiled && publish(&tmp, &self.to, &self.class_path, ended).is_ok() { tidy(&cds); }
            let _ = remove(&tmp);
        }))
    }
}

fn take(w: &Arc<Worker>) -> Option<(Arc<Worker>, PathBuf)> {
    RUNNING.lock().unwrap().take_if(|r| Arc::ptr_eq(&r.0, w))
}

/// Ends the process that makes an archive, if there is one, and forgets what it did.
pub fn stop() {
    let Some((w, tmp)) = RUNNING.lock().unwrap().take() else { return };
    w.kill();
    let _ = remove(&tmp);
}

/// `to` appears with everything in it, or not at all. Without an archive it says that this JDK cannot make one.
fn publish(tmp: &Path, to: &Path, class_path: &str, ended: bool) -> Res {
    let loaded = tmp.join("loaded");
    let log = fs::read_to_string(&loaded).map_err(err(&loaded))?;
    let new = tmp.join("new");
    fs::create_dir(&new).map_err(err(&new))?;
    let names = new.join(NAMES);
    fs::write(&names, compiler_classes(&log, class_path)).map_err(err(&names))?;
    let made = tmp.join(FILE);
    if ended && made.is_file() {
        let keep = new.join(FILE);
        let bytes = fs::metadata(&made).map_err(err(&made))?.len();
        // On the disk before its name is, with its length recorded so a truncated file is never handed to Java.
        fs::File::open(&made).and_then(|f| f.sync_all()).and_then(|_| fs::rename(&made, &keep)).map_err(err(&made))?;
        fs::write(new.join(SIZE), bytes.to_string()).map_err(err(&new))?;
    }
    fs::write(new.join("used"), b"").map_err(err(&new))?;
    fs::rename(&new, to).map_err(err(to))
}

/// The names of the classes that came from jars other than the worker's own, in the order in which they were loaded.
fn compiler_classes(log: &str, class_path: &str) -> String {
    let own: Vec<&str> = class_path.split(':').collect();
    let mut seen = std::collections::HashSet::new();
    log.lines().filter_map(|l| {
        let (name, from) = l.trim().split_once(" source: file:")?;
        (!name.contains('/') && !own.contains(&from) && seen.insert(name)).then(|| format!("{name}\n"))
    }).collect()
}

/// Removes archives that were not used lately, and what a server left that was killed.
fn tidy(cds: &Path) {
    let Ok(all) = fs::read_dir(cds) else { return };
    let mut done = vec![];
    for d in all.flatten().map(|d| d.path()) {
        let time = |f: &Path| fs::metadata(f).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        if d.file_name().is_some_and(|n| n.to_string_lossy().starts_with("new-")) {
            if time(&d).elapsed().is_ok_and(|t| t > Duration::from_secs(3600)) { let _ = remove(&d); }
        } else { done.push((time(&d.join("used")), d)); }
    }
    done.sort();
    for (_, d) in done.iter().rev().skip(KEEP) { let _ = remove(d); }
}

impl Engine {
    /// The jars of the compiler plugins that Tandoor knows.
    fn known_plugins(&self) -> Vec<String> {
        self.lock.lists.keys().filter_map(|k| k.strip_prefix("tool ")).filter(|t| !t.starts_with(crate::lock::COMPILER_PLUGIN))
            .flat_map(|t| self.tool(t).unwrap_or_default()).map(|f| s(&f)).collect()
    }
    pub(crate) fn remember_compile(&self, q: &Msg) {
        if let Some(t) = self.training().lock().unwrap().as_mut() { t.saw(q, || self.known_plugins()); }
    }
    /// Whether an idle server has an archive to make.
    pub fn wants_archive(&self) -> bool {
        self.training().lock().unwrap().as_ref().is_some_and(|t| t.request.is_some() && t.tries > 0 && !t.to.exists())
    }
    /// Starts to make it, unless the machine has too little memory left for a second compiler.
    pub fn make_archive(&self) {
        if crate::settings::Machine::here().free.is_some_and(|mib| mib < 2048) { return; }
        let mut t = self.training().lock().unwrap();
        if let Some(t) = t.as_mut() { t.tries -= 1; t.clone().start(self.known_plugins()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn folder() -> PathBuf { let d = std::env::temp_dir().join(unique()); fs::create_dir_all(&d).unwrap(); d }
    fn request() -> Msg {
        Msg::step("kotlin").with("compiler", "/s/kotlin.jar").with("plugin", "/s/compose.jar").with("plugin-option", "compose:on=true")
            .with("plugin-option", "abi:outputDir=/p/.tandoor/main/app/abi.jar").with("arg", "-Xreturn-value-checker=check").with("source", "/p/report/A.kt")
            .with("out", "/p/.tandoor/main/app/kotlin").with("names", "/p/.tandoor/main/app/names").with("ic", "/p/.tandoor/main/app/ic")
            .with("module-out", "/p/.tandoor/main/app").with("root", "/p").with("changes", "unknown")
    }

    #[test]
    fn repeats_a_compilation_only_if_all_it_writes_can_go_elsewhere() {
        let known = ["/s/compose.jar".to_string()];
        let q = elsewhere(&request(), "/t/work", &known).unwrap();
        for (k, v) in [("out", "/t/work/kotlin"), ("names", "/t/work/names"), ("ic", "/t/work/ic"), ("module-out", "/t/work"), ("source", "/p/report/A.kt")] { assert_eq!(q.get(k), Some(v)); }
        assert_eq!(q.list("plugin-option").last(), Some("abi:outputDir=/t/work/abi.jar"));
        assert!(!q.0.iter().any(|x| x.1.contains("/.tandoor/")));
        assert!(elsewhere(&request(), "/t/work", &[]).is_none());
        for (k, v) in [("edit-session", "x"), ("ledger-source", "/p/A.kt"), ("child-plugin", "/s/x.jar"), ("plugin", "/p/own.jar"), ("plugin-option", "x:log=/p/log"),
            ("arg", "-Xdump-perf=/p/perf"), ("arg", "-P=plugin:androidx.compose.compiler.plugins.kotlin:reportsDestination=/p/reports"),
            ("arg", "-P"), ("arg", "-Xplugin=/p/custom.jar"), ("arg", "-d"), ("arg", "@/p/args")] {
            assert!(elsewhere(&request().with(k, v), "/t/work", &known).is_none(), "{k}={v}");
        }
        assert!(elsewhere(&request().with("arg", "-jvm-target").with("arg", "17").with("arg", "-jdk-home").with("arg", "/jdk")
            .with("arg", "-Xcompiler-plugin-order=a>b").with("arg", "-opt-in=kotlin.RequiresOptIn"), "/t/work", &known).is_some());
        let replace = |key: &str, value: &str| { let mut q = request(); q.0.iter_mut().find(|x| x.0 == key).unwrap().1 = value.into(); q };
        let whole = elsewhere(&replace("changes", "known").with("modified", "/p/report/A.kt").with("removed", "/p/B.kt"), "/t/work", &known).unwrap();
        assert!(whole.get("changes") == Some("unknown") && whole.get("modified").is_none() && whole.get("removed").is_none());
        assert!(elsewhere(&replace("out", "/p/other/kotlin"), "/t/work", &known).is_none());
        assert!(elsewhere(&replace("step", "kapt"), "/t/work", &known).is_none());
    }

    #[test]
    fn a_list_or_archive_is_used_only_once_it_is_complete() {
        let d = folder(); let (jar, java) = (d.join("worker.jar"), d.join("jdk"));
        fs::write(&jar, b"jar").unwrap(); fs::create_dir(&java).unwrap(); fs::write(java.join("release"), b"21").unwrap();
        let ask = |given: &str| options(&d, &java, &["-Xss8m".into()], "3g", &s(&jar), given);
        let (none, made) = ask(""); let made = made.unwrap();
        assert!(none.is_empty());
        for given in ["-XX:SharedArchiveFile=/x", "-XX:ArchiveClassesAtExit=/x", "-Xshare:off"] { let (o, t) = ask(given); assert!(o.is_empty() && t.is_none()); }
        assert_ne!(ask("-Dx=1").1.unwrap().to, made.to);
        assert!(options(&d, &java, &[], "3g", &s(&d), "").1.is_none(), "Java saves nothing with a folder on the class path");

        let tmp = d.join("cds/new-1"); fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("loaded"), format!("k.A source: file:/s/kotlin.jar\njava.X source: shared objects file\nt.W source: file:{}\nk.A$$L/0x1 source: file:/s/kotlin.jar\nk.A source: file:/s/kotlin.jar\nk.B source: file:/s/p.jar\n", jar.display())).unwrap();
        fs::write(tmp.join(FILE), b"half an archive").unwrap();
        // The process did not end well: the list is good, the archive is not.
        publish(&tmp, &made.to, &made.class_path, false).unwrap();
        assert_eq!(fs::read_to_string(made.to.join(NAMES)).unwrap(), "k.A\nk.B\n");
        let (o, t) = ask("");
        assert!(t.is_none() && o.iter().any(|x| x.starts_with("-Dtandoor.classes=")) && !o.iter().any(|x| x.contains("SharedArchiveFile")));
        fs::remove_dir_all(&made.to).unwrap(); fs::remove_dir_all(tmp.join("new")).ok();
        publish(&tmp, &made.to, &made.class_path, true).unwrap();
        assert!(ask("").0.iter().any(|x| x.contains("SharedArchiveFile")));
        // A truncated archive is not passed to Java (JDK 17 faults instead of falling back).
        fs::write(made.to.join(FILE), b"half").unwrap();
        assert!(!ask("").0.iter().any(|x| x.contains("SharedArchiveFile")));
        fs::write(java.join("release"), b"22").unwrap();
        assert!(ask("").0.is_empty(), "another JDK in the same place");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn old_archives_and_leftovers_go() {
        let d = folder(); let now = SystemTime::now();
        let at = |f: PathBuf, hours: u64| fs::File::open(f).unwrap().set_modified(now - Duration::from_secs(hours * 3600)).unwrap();
        for n in 1..8 { let a = d.join(format!("a{n}")); fs::create_dir(&a).unwrap(); fs::write(a.join("used"), b"").unwrap(); at(a.join("used"), n); }
        for (n, hours) in [("new-old", 2), ("new-now", 0)] { fs::create_dir(d.join(n)).unwrap(); at(d.join(n), hours); }
        tidy(&d);
        let mut left: Vec<String> = fs::read_dir(&d).unwrap().map(|x| x.unwrap().file_name().into_string().unwrap()).collect(); left.sort();
        assert_eq!(left, ["a1", "a2", "a3", "a4", "a5", "new-now"]);
        fs::remove_dir_all(d).unwrap();
    }

    /// A program in place of Java that speaks the worker's protocol.
    fn training(d: &Path, script: &str) -> Training {
        use std::os::unix::fs::PermissionsExt;
        let java = d.join("jdk"); fs::create_dir_all(java.join("bin")).unwrap(); let exe = java.join("bin/java");
        fs::write(&exe, script).unwrap(); fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        Training { to: d.join("cds/key"), java, options: vec![], class_path: "/w.jar".into(), request: Some(request()), tries: 3 }
    }

    #[test]
    fn a_command_ends_the_work_and_only_a_finished_archive_stays() {
        let known = vec!["/s/compose.jar".to_string()];
        let answer = "while read -r key id; do while read -r l && [ -n \"$l\" ]; do :; done; printf 'id\\t%s\\nok\\ttrue\\n\\n' \"$id\"; done\n";
        let d = folder();
        let t = training(&d, &format!("#!/bin/sh\necho 'k.A source: file:/s/kotlin.jar' > loaded\n{answer}echo archive > {FILE}\n"));
        t.clone().start(known.clone()).unwrap().join().unwrap();
        assert!(t.to.join(FILE).is_file() && t.to.join(NAMES).is_file());
        assert_eq!(fs::read_dir(d.join("cds")).unwrap().count(), 1);
        fs::remove_dir_all(&t.to).unwrap();

        let slow = training(&d, "#!/bin/sh\nexec sleep 60\n");
        let thread = slow.clone().start(known).unwrap(); let begun = std::time::Instant::now();
        stop(); thread.join().unwrap();
        assert!(begun.elapsed() < Duration::from_secs(20) && !slow.to.exists());
        assert_eq!(fs::read_dir(d.join("cds")).unwrap().count(), 0);
        fs::remove_dir_all(d).unwrap();
    }
}
