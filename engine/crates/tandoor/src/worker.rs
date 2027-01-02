//! The connection to the JVM that holds the compilers. Requests run side by side; answers come back in any order.
use std::{collections::HashMap, io::{self, BufRead, BufReader, Write}, path::Path, process::{Child, ChildStdin, Command, Stdio}, sync::{mpsc, Arc, Mutex, RwLock, RwLockReadGuard}};

/// One request or answer: names with values, a name may repeat.
#[derive(Default, Clone, Debug)]
pub struct Msg(pub Vec<(String, String)>);
impl Msg {
    pub fn step(name: &str) -> Msg { Msg::default().with("step", name) }
    pub fn with(mut self, k: &str, v: impl Into<String>) -> Msg { self.0.push((k.into(), v.into())); self }
    pub fn all<'a>(mut self, k: &str, v: impl IntoIterator<Item = &'a str>) -> Msg { self.0.extend(v.into_iter().map(|x| (k.into(), x.into()))); self }
    pub fn get(&self, k: &str) -> Option<&str> { self.0.iter().find(|x| x.0 == k).map(|x| x.1.as_str()) }
    pub fn list<'a>(&'a self, k: &'a str) -> impl Iterator<Item = &'a str> { self.0.iter().filter(move |x| x.0 == k).map(|x| x.1.as_str()) }
    fn write(&self, id: u64, o: &mut Vec<u8>) { o.extend(format!("id\t{id}\n").bytes()); for (k, v) in &self.0 { o.extend(k.bytes()); o.push(b'\t'); escape(v, o); o.push(b'\n'); } o.push(b'\n'); }
}
fn escape(v: &str, o: &mut Vec<u8>) { for b in v.bytes() { match b { b'\\' => o.extend(b"\\\\"), b'\n' => o.extend(b"\\n"), b'\t' => o.extend(b"\\t"), _ => o.push(b) } } }
fn plain(v: &str) -> String {
    if !v.contains('\\') { return v.into(); }
    let mut o = String::with_capacity(v.len()); let mut c = v.chars();
    while let Some(x) = c.next() { if x != '\\' { o.push(x); continue; } match c.next() { Some('n') => o.push('\n'), Some('t') => o.push('\t'), Some(y) => o.push(y), None => o.push('\\') } }
    o
}
/// What a step reported besides its answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Note { pub error: bool, pub text: String }
#[derive(Default)]
pub struct Answer { pub msg: Msg, pub notes: Vec<Note> }
/// The step said no; the notes say why.
pub struct Failed(pub Vec<Note>);

/// Compilers share a JVM and can run in parallel. R8 gets exclusive access
/// in one-shot builds so worker.pid and the heap budget cover just one process.
#[derive(Default)]
pub struct Workers(RwLock<Option<Worker>>);

pub struct Compiler<'a>(RwLockReadGuard<'a, Option<Worker>>);
impl Compiler<'_> {
    pub fn call(&self, m: Msg) -> Result<Answer, Failed> { self.0.as_ref().unwrap().call(m) }
}

impl Workers {
    pub fn usable(&self) -> bool {
        self.0.read().unwrap().as_ref().is_none_or(|w| w.call(Msg::step("ping")).is_ok())
    }

    /// Of the JVM that runs now.
    pub fn pid(&self) -> Option<u32> { self.0.read().unwrap().as_ref().map(Worker::pid) }

    pub fn compiler(&self, start: impl Fn() -> Result<Worker, String>)
        -> Result<Compiler<'_>, String>
    {
        loop {
            let current = self.0.read().unwrap();
            if current.is_some() { return Ok(Compiler(current)); }
            drop(current);
            let mut slot = self.0.write().unwrap();
            if slot.is_none() { *slot = Some(start()?); }
        }
    }

    pub fn exclusive(&self) -> impl Drop + '_ {
        let mut slot = self.0.write().unwrap();
        drop(slot.take());
        slot
    }

    pub fn request(&self, m: Msg, stays: bool, start: impl Fn(bool) -> Result<Worker, String>)
        -> Result<Result<Answer, Failed>, String>
    {
        if !stays && m.get("step") == Some("shrink") {
            // Shrink reserves the whole scheduler budget. Wait for the old
            // process to exit before granting the new one the same -Xmx.
            // Keep a healthy R8 JVM in the slot so post-R8 steps reuse it
            // instead of starting a third cold JVM.
            let mut slot = self.0.write().unwrap();
            drop(slot.take());
            let r8 = start(true)?;
            let answer = r8.call(m);
            if answer.is_ok() { *slot = Some(r8); }
            return Ok(answer);
        }
        Ok(self.compiler(|| start(stays))?.call(m))
    }
}

type Waiting = Arc<Mutex<(HashMap<u64, mpsc::Sender<Msg>>, bool)>>;
pub struct Worker { log: std::path::PathBuf, child: Mutex<Child>, input: Mutex<Option<ChildStdin>>, waiting: Waiting, next: std::sync::atomic::AtomicU64 }
impl Worker {
    pub fn start(java: &Path, options: &[String], class_path: &str, log: &Path) -> io::Result<Worker> {
        // Options from the environment would change what the compilers do without anyone seeing it.
        Self::run(Command::new(java).args(options).args(["-cp", class_path, "tandoor.Worker"]), log)
    }
    /// Any program that speaks the protocol.
    pub fn run(command: &mut Command, log: &Path) -> io::Result<Worker> {
        let mut child = tandoor_android::own_pipes_only(command).env_remove("JAVA_TOOL_OPTIONS").env_remove("_JAVA_OPTIONS").env_remove("JDK_JAVA_OPTIONS").env_remove("CLASSPATH")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(std::fs::File::create(log)?).spawn()?;
        let input = Mutex::new(child.stdin.take()); let out = child.stdout.take().unwrap(); let waiting: Waiting = Default::default(); let w = waiting.clone();
        std::thread::spawn(move || {
            let mut cur = Msg::default();
            for l in BufReader::with_capacity(1 << 16, out).lines() {
                let Ok(l) = l else { break };
                if let Some((k, v)) = l.split_once('\t') { cur.0.push((k.into(), plain(v))); continue; }
                let m = std::mem::take(&mut cur);
                if let Some(tx) = m.get("id").and_then(|i| i.parse().ok()).and_then(|i: u64| w.lock().unwrap().0.remove(&i)) { let _ = tx.send(m); }
            }
            // The JVM has ended: whoever still waits gets an error, because its sender is dropped here, and so does everyone who comes later.
            let mut g = w.lock().unwrap(); g.1 = true; g.0.clear();
        });
        Ok(Worker { log: log.into(), child: Mutex::new(child), input, waiting, next: Default::default() })
    }
    pub fn call(&self, m: Msg) -> Result<Answer, Failed> {
        self.exchange(m, None)
    }
    /// A pinned program that cannot handle a request must not leave the build waiting forever.
    pub fn bounded(&self, m: Msg, seconds: u64) -> Result<Answer, Failed> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        std::thread::scope(|scope| {
            // A request can fill the pipe before we even start waiting for
            // a reply. A shorter deadline on a queued writer must also break
            // that write. Reap the child before any caller discards outputs.
            let (cancel, timer) = mpsc::channel::<()>();
            let watch = std::thread::Builder::new().spawn_scoped(scope, move || {
                if timer.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    != Err(mpsc::RecvTimeoutError::Timeout) { return false; }
                let mut child = self.child.lock().unwrap();
                let _ = child.kill();
                let _ = child.wait();
                true
            }).map_err(|e| Failed(vec![Note { error: true, text: e.to_string() }]))?;
            let result = self.exchange(m, Some(deadline));
            drop(cancel);
            if watch.join().unwrap() { return Err(Failed(vec![Note { error: true, text: "native worker timed out".into() }])); }
            result
        })
    }
    fn exchange(&self, m: Msg, timeout: Option<std::time::Instant>) -> Result<Answer, Failed> {
        let gone = || {
            if timeout.is_some() { let _ = self.child.lock().unwrap().kill(); }
            // Without the exit code it could look like a mistake in the project: 137 and 9 mean that the system stopped it, mostly for lack of memory.
            let how = self.child.lock().unwrap().wait().map_or_else(|e| e.to_string(), |s| s.to_string()); let t = std::fs::read(&self.log).unwrap_or_default(); let t = String::from_utf8_lossy(&t); let t: Vec<&str> = t.lines().filter(|l| !l.trim_start().starts_with("at ")).collect();
            let hint = if how.contains("signal: 9") { "; most likely the machine ran out of memory (TANDOOR_HEAP and TANDOOR_THREADS make Tandoor use less)" } else if how.contains("status: 3") { ": it ran out of memory. TANDOOR_HEAP sets the maximum Java heap, TANDOOR_THREADS=2 lets it do less at once" } else { "" };
            Failed(vec![Note { error: true, text: format!("the compiler process ended unexpectedly ({how}){hint}\n{}\n(all of it: {})", t[t.len().saturating_sub(8)..].join("\n"), self.log.display()) }])
        };
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed); let (tx, rx) = mpsc::channel(); let mut b = vec![]; m.write(id, &mut b);
        { let mut g = self.waiting.lock().unwrap(); if g.1 { return Err(gone()); } g.0.insert(id, tx); }
        { let mut i = self.input.lock().unwrap(); if i.as_mut().is_none_or(|i| i.write_all(&b).and_then(|_| i.flush()).is_err()) { return Err(gone()); } }
        let msg = match timeout {
            Some(end) => rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())).map_err(|_| gone())?,
            None => rx.recv().map_err(|_| gone())?,
        };
        let mut notes: Vec<Note> = vec![];
        for l in msg.get("log").unwrap_or("").lines() { match l.split_at_checked(3) { Some(("e: ", t)) => notes.push(Note { error: true, text: t.into() }), Some(("w: ", t)) => notes.push(Note { error: false, text: t.into() }), _ => if let Some(n) = notes.last_mut() { n.text.push('\n'); n.text.push_str(l) } } }
        if msg.get("ok") != Some("true") { return Err(Failed(notes)); }
        Ok(Answer { msg, notes })
    }
}
impl Worker {
    pub fn pid(&self) -> u32 { self.child.lock().unwrap().id() }
    pub fn kill(&self) { let mut c = self.child.lock().unwrap(); let _ = c.kill(); let _ = c.wait(); }
    /// No more requests: waits until the process has ended by itself, and says whether it was content. `kill` still works meanwhile.
    pub fn finish(&self) -> bool {
        // Its input ends when nobody holds it any more.
        if self.input.lock().unwrap().take().is_none() { return false; }
        loop {
            if let Ok(None) = self.child.lock().unwrap().try_wait() {} else { break }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        self.child.lock().unwrap().wait().is_ok_and(|s| s.success())
    }
}
impl Drop for Worker { fn drop(&mut self) { let mut c = self.child.lock().unwrap(); let _ = c.kill(); let _ = c.wait(); } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn text_survives_the_trip() { for t in ["a\\nb", "a\nb\tc\\", "\\", "é\\t"] { let mut o = vec![]; escape(t, &mut o); let s = String::from_utf8(o).unwrap(); assert!(!s.contains(['\n', '\t'])); assert_eq!(plain(&s), t); } }

    #[test]
    fn stalled_reader_times_out_while_another_request_owns_the_pipe() {
        use std::time::{Duration, Instant};
        let log = std::env::temp_dir().join(crate::files::unique());
        let script = r#"
            read -r key id && read -r key step && read -r blank
            printf 'id\t%s\nok\ttrue\n\n' "$id"
            exec sleep 12
        "#;
        let w = Worker::run(Command::new("/bin/sh").args(["-c", script]), &log).unwrap();
        assert!(w.bounded(Msg::step("ping"), 3).is_ok());
        let started = Instant::now();
        std::thread::scope(|scope| {
            let writing = scope.spawn(|| w.bounded(Msg::step("dex").with("in", "x".repeat(4 << 20)), 10));
            while w.input.try_lock().is_ok() {
                assert!(started.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(w.bounded(Msg::step("dex-merge"), 1).is_err());
            assert!(writing.join().unwrap().is_err());
        });
        assert!(started.elapsed() < Duration::from_secs(6));
        assert!(w.child.lock().unwrap().try_wait().unwrap().is_some());
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn only_one_shot_shrink_replaces_the_compiler() {
        // A tiny worker speaking the real protocol, without a JDK or Android SDK.
        let script = r#"
            while read -r key id && read -r key step && read -r blank; do
                printf 'id\t%s\n' "$id"
                if [ "$step" = shrink ]; then
                    printf 'ok\tfalse\nlog\te: rejected\n\n'
                else
                    printf 'ok\ttrue\n\n'
                fi
            done
        "#;
        let log = std::env::temp_dir().join(crate::files::unique());
        let gone = |pid: u32| !Command::new("kill").args(["-0", &pid.to_string()])
            .stderr(Stdio::null()).status().unwrap().success();
        for stays in [false, true] {
            let workers = Workers::default();
            let starts = std::cell::RefCell::new(Vec::new());
            let start = |c2| {
                let mut pids = starts.borrow_mut();
                if let Some(&(_, pid)) = pids.last() { assert!(gone(pid)); }
                let w = Worker::start(Path::new("/bin/sh"), &["-c".into(), script.into()], "", &log).unwrap();
                pids.push((c2, w.pid()));
                Ok(w)
            };
            for step in ["kotlin", "profile", "shrink", "l8-shrink", "dex"] {
                let answer = workers.request(Msg::step(step), stays, start).unwrap();
                if step == "shrink" {
                    let failure = answer.err().unwrap();
                    assert_eq!(failure.0, [Note { error: true, text: "rejected".into() }]);
                    assert_eq!(gone(starts.borrow().last().unwrap().1), !stays);
                } else {
                    assert!(answer.is_ok());
                }
            }
            drop(workers);
            assert!(gone(starts.borrow().last().unwrap().1));
            let modes: Vec<_> = starts.borrow().iter().map(|&(c2, _)| c2).collect();
            assert_eq!(modes, if stays { vec![true] } else { vec![false, true, false] });
        }
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn one_shot_shrink_reuses_r8_worker_for_post_shrink_steps() {
        let script = r#"
            while read -r key id && read -r key step && read -r blank; do
                printf 'id\t%s\nok\ttrue\n\n' "$id"
            done
        "#;
        let log = std::env::temp_dir().join(crate::files::unique());
        let gone = |pid: u32| !Command::new("kill").args(["-0", &pid.to_string()])
            .stderr(Stdio::null()).status().unwrap().success();
        let workers = Workers::default();
        let starts = std::cell::RefCell::new(Vec::new());
        let start = |c2| {
            let mut pids = starts.borrow_mut();
            if let Some(&(_, pid)) = pids.last() { assert!(gone(pid)); }
            let w = Worker::start(Path::new("/bin/sh"), &["-c".into(), script.into()], "", &log).unwrap();
            pids.push((c2, w.pid()));
            Ok(w)
        };
        for step in ["kotlin", "profile", "shrink", "l8-shrink", "profile", "compose-mapping"] {
            assert!(workers.request(Msg::step(step), false, start).unwrap().is_ok());
        }
        // Only two JVMs started: pre-R8 compiler and R8 (reused for post-R8 steps).
        let modes: Vec<_> = starts.borrow().iter().map(|&(c2, _)| c2).collect();
        assert_eq!(modes, vec![false, true]);
        let r8_pid = starts.borrow()[1].1;
        assert_eq!(workers.pid(), Some(r8_pid));
        assert!(!gone(r8_pid));
        // A second shrink still replaces the existing JVM exclusively.
        assert!(workers.request(Msg::step("shrink"), false, start).unwrap().is_ok());
        assert!(gone(r8_pid));
        let modes: Vec<_> = starts.borrow().iter().map(|&(c2, _)| c2).collect();
        assert_eq!(modes, vec![false, true, true]);
        drop(workers);
        assert!(gone(starts.borrow().last().unwrap().1));
        std::fs::remove_file(log).unwrap();
    }
}
