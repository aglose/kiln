//! The connection to the JVM that holds the compilers. Requests run side by side; answers come back in any order.
use std::{collections::HashMap, io::{self, BufRead, BufReader, Write}, path::Path, process::{Child, ChildStdin, Command, Stdio}, sync::{mpsc, Arc, Mutex}};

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
pub struct Answer { pub msg: Msg, pub notes: Vec<Note> }
/// The step said no; the notes say why.
pub struct Failed(pub Vec<Note>);

type Waiting = Arc<Mutex<(HashMap<u64, mpsc::Sender<Msg>>, bool)>>;
pub struct Worker { log: std::path::PathBuf, child: Mutex<Child>, input: Mutex<ChildStdin>, waiting: Waiting, next: std::sync::atomic::AtomicU64 }
impl Worker {
    pub fn start(java: &Path, options: &[String], class_path: &str, log: &Path) -> io::Result<Worker> {
        // Options from the environment would change what the compilers do without anyone seeing it.
        let mut child = tandoor_android::own_pipes_only(&mut Command::new(java)).args(options).args(["-cp", class_path, "tandoor.Worker"]).env_remove("JAVA_TOOL_OPTIONS").env_remove("_JAVA_OPTIONS").env_remove("JDK_JAVA_OPTIONS").env_remove("CLASSPATH")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(std::fs::File::create(log)?).spawn()?;
        let input = Mutex::new(child.stdin.take().unwrap()); let out = child.stdout.take().unwrap(); let waiting: Waiting = Default::default(); let w = waiting.clone();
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
        let gone = || {
            // Without the exit code it could look like a mistake in the project: 137 and 9 mean that the system stopped it, mostly for lack of memory.
            let how = self.child.lock().unwrap().wait().map_or_else(|e| e.to_string(), |s| s.to_string()); let t = std::fs::read(&self.log).unwrap_or_default(); let t = String::from_utf8_lossy(&t); let t: Vec<&str> = t.lines().filter(|l| !l.trim_start().starts_with("at ")).collect();
            let hint = if how.contains("signal: 9") { "; most likely the machine ran out of memory (TANDOOR_HEAP and TANDOOR_THREADS make Tandoor use less)" } else if how.contains("status: 3") { ": it ran out of memory. TANDOOR_HEAP sets the maximum Java heap, TANDOOR_THREADS=2 lets it do less at once" } else { "" };
            Failed(vec![Note { error: true, text: format!("the compiler process ended unexpectedly ({how}){hint}\n{}\n(all of it: {})", t[t.len().saturating_sub(8)..].join("\n"), self.log.display()) }])
        };
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed); let (tx, rx) = mpsc::channel(); let mut b = vec![]; m.write(id, &mut b);
        { let mut g = self.waiting.lock().unwrap(); if g.1 { return Err(gone()); } g.0.insert(id, tx); }
        { let mut i = self.input.lock().unwrap(); if i.write_all(&b).and_then(|_| i.flush()).is_err() { return Err(gone()); } }
        let msg = rx.recv().map_err(|_| gone())?;
        let mut notes: Vec<Note> = vec![];
        for l in msg.get("log").unwrap_or("").lines() { match l.split_at_checked(3) { Some(("e: ", t)) => notes.push(Note { error: true, text: t.into() }), Some(("w: ", t)) => notes.push(Note { error: false, text: t.into() }), _ => if let Some(n) = notes.last_mut() { n.text.push('\n'); n.text.push_str(l) } } }
        if msg.get("ok") != Some("true") { return Err(Failed(notes)); }
        Ok(Answer { msg, notes })
    }
}
impl Worker { pub fn pid(&self) -> u32 { self.child.lock().unwrap().id() } }
impl Drop for Worker { fn drop(&mut self) { let mut c = self.child.lock().unwrap(); let _ = c.kill(); let _ = c.wait(); } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn text_survives_the_trip() { for t in ["a\\nb", "a\nb\tc\\", "\\", "é\\t"] { let mut o = vec![]; escape(t, &mut o); let s = String::from_utf8(o).unwrap(); assert!(!s.contains(['\n', '\t'])); assert_eq!(plain(&s), t); } }
}
