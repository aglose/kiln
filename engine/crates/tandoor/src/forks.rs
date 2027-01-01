//! The tests of one module in several processes at once (`testing.unit.parallelForks`).
//!
//! Each process is a step of the plan, so it waits for a free thread and for memory like any other. All get the same list of
//! classes, the slowest of the last run first, and claim one at a time by creating a file. So a process that got a long class
//! takes fewer, where Gradle deals the classes out beforehand. A class never runs twice or in two processes.
use crate::{build::Plan, engine::{Engine, Res}, files::{err, remove}, test::{parse_results, tail, Begun, Case, Files, How, Outcome, Run, Want}};
use std::{collections::BTreeMap, fs, io::Write, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Instant};
use tandoor_xdl::project::Module;

/// In the value of a system property: the number of the process, from 1.
const FORK: &str = "{fork}";
/// And its own folder for temporary files, which is empty when it starts.
const TMP: &str = "{tmp}";
/// Gradle's name for a similar number, which tests use to keep their files, ports and databases apart.
const WORKER: &str = "org.gradle.test.worker";

/// The modules whose tests are at work, by path.
pub type Table = Mutex<BTreeMap<String, Arc<Forked>>>;
type Export<'a> = Option<&'a Mutex<BTreeMap<String, crate::axiom::Launch>>>;

pub struct Forked { run: Run, claims: PathBuf, /// Why processes ended early.
    broken: Mutex<Vec<String>>, /// From when to when processes were at work. Those that waited for a thread until no class was left do not count.
    at_work: Mutex<Option<(Instant, Instant)>> }

/// Axiom records one class per process, and Paparazzi writes one report for all classes.
pub fn wanted(t: &Module, want: &Want) -> bool { t.testing.parallel_forks > 1 && want.capture.is_none() && !t.features.paparazzi }

/// Milliseconds of each class in the results of an earlier run, with those of its nested classes.
pub fn times(text: &str) -> BTreeMap<String, u64> {
    let mut all = BTreeMap::new();
    for c in parse_results(text).0 { *all.entry(c.class.split('$').next().unwrap_or(&c.class).to_string()).or_default() += c.ms; }
    all
}

/// The slowest first, and before them those that nobody knows. One that starts last keeps the others waiting.
fn order(classes: &mut [String], times: &BTreeMap<String, u64>) {
    classes.sort_by_key(|c| std::cmp::Reverse(times.get(c).copied().unwrap_or(u64::MAX)));
}

/// Before what a process says, in a file that several write one after another.
const START: &str = "start";

/// What each process said, checked: `starts` processes must all have come to their end, and every claimed class with them.
fn complete(texts: &[(String, usize)], classes: usize, claimed: usize) -> Vec<String> {
    let mut bad = vec![];
    for (i, (text, starts)) in texts.iter().enumerate() {
        let mut said: Vec<Vec<&str>> = vec![];
        for l in text.lines() { if l == START { said.push(vec![]); } else if let Some(s) = said.last_mut() { s.push(l); } }
        said.resize(*starts, vec![]);
        // One that ended early may have been followed by another that did not.
        for s in said.iter().filter(|s| !s.contains(&"complete")) {
            let open = s.iter().rev().find_map(|l| l.strip_prefix("claim\t")).unwrap_or("its first class");
            bad.push(format!("process {} of the tests ended in the middle of {open}", i + 1));
        }
    }
    if claimed < classes { bad.push(format!("{} of {classes} test classes did not run", classes - claimed)); }
    bad
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fork_steps<'a>(&'a self, p: &mut Plan<'a>, t: &'a Module, want: &'a Want, wait: Vec<String>, memory: u32, table: &'a Table, export: Export<'a>, tell: impl Fn(Outcome) + Send + Sync + 'a) {
        let name = |k: &str| format!("{} {k}", t.path); let tell = Arc::new(tell); let first = tell.clone();
        p.add(self, name("test plan"), wait, 0.5, 200, move || {
            table.lock().unwrap().remove(&t.path);
            match self.begin_tests(t, want, export)? {
                Begun::Known(o) => first(o),
                Begun::Run(r) => { let f = self.fork_plan(t, want, *r)?; table.lock().unwrap().insert(t.path.clone(), Arc::new(f)); }
            }
            Ok(())
        });
        let of = move || table.lock().unwrap().get(&t.path).cloned();
        for i in 1..=t.testing.parallel_forks {
            p.add(self, name(&format!("test fork {i}")), [name("test plan")], 5.0, memory, move || of().map_or(Ok(()), |f| self.fork(t, want, &f, i)));
        }
        p.add(self, name("test"), (1..=t.testing.parallel_forks).map(|i| name(&format!("test fork {i}"))), 0.1, 10, move || {
            let Some(f) = table.lock().unwrap().remove(&t.path) else { return Ok(()) };
            let f = Arc::into_inner(f).ok_or("a process of the tests is still at work")?;
            tell(self.fork_end(t, want, f)?); Ok(())
        });
    }

    fn fork_plan(&self, t: &Module, want: &Want, mut r: Run) -> Res<Forked> {
        let claims = r.at.join("claims"); remove(&claims)?; fs::create_dir_all(&claims).map_err(err(&claims))?;
        let forks = r.at.join("forks"); remove(&forks)?; fs::create_dir_all(&forks).map_err(err(&forks))?;
        if r.platform {
            // Only JUnit knows which classes its engines take.
            let names = forks.join("discovered.txt"); let f = files(t, want, &r, 1, String::new())?;
            if !self.launch(t, want, &r, &f, None, &r.classes, &names, "discover")?.success() { return Err(format!("JUnit discovery failed: {}", tail(&log(&r, 1)))); }
            r.classes = fs::read_to_string(&names).map_err(err(&names))?.lines().map(String::from).collect();
        }
        order(&mut r.classes, &r.times);
        Ok(Forked { run: r, claims, broken: Mutex::default(), at_work: Mutex::default() })
    }

    /// One process, and with `forkEvery` a new one after each so many classes, until no class is left.
    fn fork(&self, t: &Module, want: &Want, f: &Forked, i: usize) -> Res {
        let (r, since) = (&f.run, Instant::now()); let mut starts = 0;
        while claimed(&f.claims) < r.classes.len() {
            let plan = format!("claims\t{}\n{}", f.claims.display(), if r.batch > 0 { format!("most\t{}\n", r.batch) } else { String::new() });
            let files = files(t, want, r, i, plan)?; starts += 1;
            let mut mark = fs::OpenOptions::new().create(true).append(true).open(said(r, i)).map_err(err(&said(r, i)))?; writeln!(mark, "{START}").map_err(err(&said(r, i)))?;
            let end = self.launch(t, want, r, &files, None, &r.classes, &said(r, i), if r.platform { "claim" } else { "" })?; remove(&files.tmp)?;
            // The others take the rest. What this one left open is found at the end.
            if !end.success() { f.broken.lock().unwrap().push(format!("process {i} of the tests ended early ({end}):\n{}", tail(&log(r, i)))); break; }
        }
        if starts > 0 {
            let mut w = f.at_work.lock().unwrap(); *w = Some((w.map_or(since, |x| x.0.min(since)), Instant::now())); drop(w);
            crate::files::put(&r.at.join(format!("forks/{i}.starts")), starts.to_string().as_bytes())?; self.worked(&format!("{} test fork {i}", t.path), since, "test classes were left");
        }
        Ok(())
    }

    fn fork_end(&self, t: &Module, want: &Want, f: Forked) -> Res<Outcome> {
        let Forked { run: r, claims, broken, at_work } = f; let seconds = at_work.into_inner().unwrap().map_or(0.0, |(a, b)| (b - a).as_secs_f32()); let mut texts = vec![]; let mut all = fs::File::create(r.at.join("test.log")).map_err(|e| e.to_string())?;
        for i in 1..=t.testing.parallel_forks {
            let starts = fs::read_to_string(r.at.join(format!("forks/{i}.starts"))).ok().and_then(|x| x.parse().ok()).unwrap_or(0); if starts == 0 { continue; }
            texts.push((fs::read_to_string(said(&r, i)).unwrap_or_default(), starts));
            if let Ok(mut l) = fs::File::open(log(&r, i)) { std::io::copy(&mut l, &mut all).map_err(|e| e.to_string())?; }
        }
        let mut why = broken.into_inner().unwrap(); let gaps = complete(&texts, r.classes.len(), claimed(&claims));
        // A process that ended early says so itself, and then which class it was at.
        why.extend(gaps);
        let text = texts.iter().flat_map(|x| x.0.lines()).filter(|l| *l != "complete" && *l != START && !l.starts_with("claim\t")).fold(String::new(), |a, l| a + l + "\n");
        let (mut cases, _) = parse_results(&text);
        if cases.is_empty() && !why.is_empty() { return Err(why.join("\n")); }
        cases.extend(why.into_iter().map(|w| { let (message, trace) = w.split_once('\n').map_or((w.clone(), String::new()), |(a, b)| (a.to_string(), b.to_string())); Case { class: t.tests.clone().unwrap_or_default(), name: "the process".into(), how: How::Failed, ms: 0, message, trace } }));
        crate::files::put(&r.said, text.as_bytes())?;
        for d in [&claims, &r.at.join("forks"), &r.at.join("tmp")] { remove(d)?; }
        self.end_tests(t, want, r, cases, &text, seconds)
    }
}

fn claimed(dir: &Path) -> usize { fs::read_dir(dir).map_or(0, |d| d.count()) }
fn log(r: &Run, i: usize) -> PathBuf { r.at.join(format!("forks/{i}.log")) }
fn said(r: &Run, i: usize) -> PathBuf { r.at.join(format!("forks/{i}.txt")) }

fn files(t: &Module, want: &Want, r: &Run, i: usize, plan: String) -> Res<Files> {
    let at = |x: &str| r.at.join(format!("forks/{i}.{x}")); let tmp = r.at.join(format!("tmp/{i}")); let l = log(r, i);
    Ok(Files { java: arguments(&r.args, &r.at.join("tmp"), &tmp, t.testing.system_properties.iter().chain(&want.define), i), ask: at("ask"), args: at("args"), tmp, plan, log: fs::OpenOptions::new().create(true).append(true).open(&l).map_err(err(&l))? })
}

/// A property's value as the first process, or the only one, gets it.
pub fn value(v: &str, tmp: &Path) -> String { filled(v, 1, tmp) }
fn filled(v: &str, i: usize, tmp: &Path) -> String { v.replace(FORK, &i.to_string()).replace(TMP, &tmp.display().to_string()) }

/// `all` is what the first process gets. Another differs in its folder for temporary files, its number, and the properties that name it.
fn arguments<'a>(all: &[String], shared: &Path, tmp: &Path, properties: impl Iterator<Item = &'a (String, String)>, i: usize) -> Vec<String> {
    let mut new: BTreeMap<String, String> = properties.filter(|(_, v)| v.contains(FORK) || v.contains(TMP)).map(|(k, v)| (format!("-D{k}={}", filled(v, 1, shared)), format!("-D{k}={}", filled(v, i, tmp)))).collect();
    new.insert(format!("-Djava.io.tmpdir={}", shared.display()), format!("-Djava.io.tmpdir={}", tmp.display()));
    // First, so that a property of the project's own wins.
    [format!("-D{WORKER}={i}")].into_iter().chain(all.iter().map(|a| new.get(a).unwrap_or(a).clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn slowest_first_and_unknown_before() {
        let t = times("test\ta.Quick\tx\tpassed\t5\t\t\ntest\ta.Slow\tx\tpassed\t700\t\t\ntest\ta.Slow$Nested\ty\tpassed\t300\t\t\nend\ta.Slow\t1000\n");
        assert_eq!(t["a.Slow"], 1000);
        let mut c: Vec<String> = ["a.Quick", "a.New", "a.Slow"].map(String::from).into(); order(&mut c, &t); assert_eq!(c, ["a.New", "a.Slow", "a.Quick"]);
        // Without times the names decide, so two runs do the same.
        let mut c: Vec<String> = ["a", "b", "c"].map(String::from).into(); order(&mut c, &BTreeMap::new()); assert_eq!(c, ["a", "b", "c"]);
    }
    #[test] fn nothing_is_lost_in_silence() {
        let good = "start\nclaim\ta.A\nbegin\ta.A\ntest\ta.A\tx\tpassed\t1\t\t\nend\ta.A\t1\ncomplete\n"; let run = |t: &str, starts| (t.to_string(), starts);
        assert!(complete(&[run(good, 1), run("start\ncomplete\n", 1)], 1, 1).is_empty());
        // System.exit(0) in a test looks like a good end.
        assert_eq!(complete(&[run("start\nclaim\ta.A\nbegin\ta.A\n", 1)], 1, 1), ["process 1 of the tests ended in the middle of a.A"]);
        // The next process is not to blame, whether it came to its end or not.
        assert_eq!(complete(&[run(&format!("start\nclaim\ta.X\nbegin\ta.X\n{good}"), 2)], 2, 2), ["process 1 of the tests ended in the middle of a.X"]);
        assert!(complete(&[run(&format!("{good}start\nclaim\ta.B\n"), 2)], 2, 2)[0].ends_with("middle of a.B"));
        assert_eq!(complete(&[run(good, 1)], 3, 1), ["2 of 3 test classes did not run"]);
    }
    #[test] fn each_process_has_its_own_places() {
        let all = ["-Xmx1g", "-Djava.io.tmpdir=/t", "-Ddata=/d/1", "-Dfresh=/t/db", "-Dsame=1"].map(String::from); let props = [("data".to_string(), "/d/{fork}".to_string()), ("fresh".into(), "{tmp}/db".into()), ("same".into(), "1".into())];
        assert_eq!(arguments(&all, Path::new("/t"), Path::new("/t/3"), props.iter(), 3), ["-Dorg.gradle.test.worker=3", "-Xmx1g", "-Djava.io.tmpdir=/t/3", "-Ddata=/d/3", "-Dfresh=/t/3/db", "-Dsame=1"]);
    }
}
