//! Runs steps side by side in the right order. Of the steps that could start, the one with the longest way still ahead of it goes first.
use std::{collections::BinaryHeap, sync::{Condvar, Mutex}, time::{Duration, Instant}};

pub struct Step { pub name: String, pub after: Vec<usize>, /// How long it took last time, or a guess. Only the order depends on it.
    pub cost: f32, /// Megabytes it needs while it runs.
    pub memory: u32 }
pub struct Limits { pub at_once: usize, pub memory: u32 }
#[derive(Debug, PartialEq)]
pub enum Error<E> { /// These steps wait for each other.
    Cycle(Vec<String>), /// Every step that failed, in the order they did.
    Failed(Vec<(usize, E)>) }
#[derive(Debug, Clone, Copy)]
pub struct Ran { pub step: usize, pub start: Duration, pub took: Duration }

struct State<E> { left: Vec<usize>, ready: BinaryHeap<(u64, std::cmp::Reverse<usize>)>, running: usize, memory: u32, done: usize, failed: Vec<(usize, E)>, ran: Vec<Ran> }

/// `run` is called once for each step, from several threads. After a failure no new step starts, but `keep_going` lets all those run that do not need the failed one.
pub fn run<E: Send>(steps: &[Step], lim: &Limits, keep_going: bool, run: impl Fn(usize) -> Result<(), E> + Sync) -> Result<Vec<Ran>, Error<E>> {
    let n = steps.len(); let mut users = vec![vec![]; n]; let mut left = vec![0; n];
    for (i, s) in steps.iter().enumerate() { let mut a = s.after.clone(); a.sort_unstable(); a.dedup(); left[i] = a.len(); for d in a { users[d].push(i); } }
    // Order in which every step comes after what it needs.
    let mut order: Vec<usize> = (0..n).filter(|&i| left[i] == 0).collect(); let mut l = left.clone(); let mut k = 0;
    while k < order.len() { for &u in &users[order[k]] { l[u] -= 1; if l[u] == 0 { order.push(u); } } k += 1; }
    if order.len() < n { return Err(Error::Cycle((0..n).filter(|&i| l[i] > 0).map(|i| steps[i].name.clone()).collect())); }
    let mut way = vec![0u64; n];
    for &i in order.iter().rev() { way[i] = (steps[i].cost.max(0.0) * 1000.0) as u64 + 1 + users[i].iter().map(|&u| way[u]).max().unwrap_or(0); }
    let ready = (0..n).filter(|&i| left[i] == 0).map(|i| (way[i], std::cmp::Reverse(i))).collect();
    let state = Mutex::new(State { left, ready, running: 0, memory: 0, done: 0, failed: vec![], ran: Vec::with_capacity(n) }); let wake = Condvar::new(); let t0 = Instant::now();
    let work = || {
        let mut s = state.lock().unwrap();
        loop {
            if s.done == n || (!s.failed.is_empty() && !keep_going) || (s.running == 0 && s.ready.is_empty()) { wake.notify_all(); return; }
            // The most urgent step waits for memory rather than being overtaken, or it might never start. One step may always run, however much it needs.
            let i = match s.ready.peek() { Some(&(_, std::cmp::Reverse(i))) if s.running == 0 || s.memory + steps[i].memory <= lim.memory => i, _ => { s = wake.wait(s).unwrap(); continue; } };
            s.ready.pop(); s.running += 1; s.memory += steps[i].memory; drop(s);
            let start = t0.elapsed(); let r = run(i); let took = t0.elapsed() - start;
            s = state.lock().unwrap(); s.running -= 1; s.memory -= steps[i].memory; s.done += 1; s.ran.push(Ran { step: i, start, took });
            match r { Ok(()) => for &u in &users[i] { s.left[u] -= 1; if s.left[u] == 0 { let w = way[u]; s.ready.push((w, std::cmp::Reverse(u))); } }, Err(e) => s.failed.push((i, e)) }
            wake.notify_all();
        }
    };
    std::thread::scope(|sc| { for _ in 0..lim.at_once.clamp(1, n.max(1)) { sc.spawn(work); } });
    let s = state.into_inner().unwrap(); if s.failed.is_empty() { Ok(s.ran) } else { Err(Error::Failed(s.failed)) }
}

#[cfg(test)]
mod tests {
    use super::*; use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    fn s(after: &[usize], cost: f32, memory: u32) -> Step { Step { name: format!("s{after:?}"), after: after.to_vec(), cost, memory } }
    const L: Limits = Limits { at_once: 4, memory: 100 };
    #[test] fn order_and_longest_first() {
        let st = [s(&[], 1.0, 0), s(&[], 1.0, 0), s(&[1], 9.0, 0), s(&[0, 2, 2], 1.0, 0)]; let seen = Mutex::new(vec![]);
        run::<()>(&st, &Limits { at_once: 1, memory: 0 }, false, |i| { seen.lock().unwrap().push(i); Ok(()) }).unwrap(); assert_eq!(*seen.lock().unwrap(), [1, 2, 0, 3]);
        assert!(run::<()>(&[], &L, false, |_| Ok(())).unwrap().is_empty());
    }
    #[test]
    fn kotlin_can_pass_the_full_class_index_but_runtime_and_mixed_sources_wait() {
        use crate::{build::Plan, engine::Engine, files::{remove, unique, write, Store}, lock::Lock};
        let root = std::env::temp_dir().join(format!("tandoor-pipeline-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "pipeline", tools { kotlin "2.4.21" } }"#).unwrap();
        for m in ["api", "use"] {
            write(&root.join(m).join("tandoor.xdl"), b"jvmLibrary {}").unwrap();
            write(&root.join(m).join("src/main/kotlin/A.kt"), b"class A").unwrap();
        }
        let project = tandoor_xdl::load(&root, &[]).unwrap();
        let variant = project.module(":use").unwrap().variants().remove(0);
        let mut lock = Lock::default();
        lock.lists.insert("compile :use".into(), vec![":api".into()]);
        let engine = Engine::open(project, lock, variant, ":use", std::sync::Arc::new(Store::open())).unwrap();
        let all = engine.needed(&[engine.module(":use").unwrap()]).unwrap();
        for mixed in [false, true] {
            if mixed { write(&root.join("use/src/main/java/J.java"), b"class J {}").unwrap(); }
            let mut plan = Plan::default();
            engine.compile_steps(&mut plan, &all, &Default::default()).unwrap();
            // With one slot and a long downstream compile, the order tests
            // actual plan edges without relying on thread timing or a JVM.
            for step in &mut plan.steps {
                if step.name == ":use kotlin" { step.cost = 100.0; }
            }
            let runs = run::<()>(&plan.steps, &Limits { at_once: 1, memory: 2600 }, false, |_| Ok(())).unwrap();
            let at = |name| runs.iter().position(|r| plan.steps[r.step].name == name).unwrap();
            assert!(at(":api kotlin") < at(":use kotlin"));
            assert_eq!(at(":api class index") < at(":use kotlin"), mixed);
            assert!(at(":api class index") < at(":api javac"));
            assert!(at(":api javac") < at(":use javac"));
        }
        remove(&root).unwrap();
    }

    #[test] fn memory_is_kept() {
        let st: Vec<_> = (0..40).map(|i| s(&[], 1.0, if i == 7 { 500 } else { 40 })).collect(); let (m, max) = (AtomicU32::new(0), AtomicU32::new(0));
        let r = run::<()>(&st, &L, false, |i| { let now = m.fetch_add(st[i].memory, SeqCst) + st[i].memory; if i != 7 { max.fetch_max(now, SeqCst); } else { assert_eq!(now, 500); } std::thread::sleep(Duration::from_micros(300)); m.fetch_sub(st[i].memory, SeqCst); Ok(()) }).unwrap();
        assert_eq!(r.len(), 40); assert!(max.load(SeqCst) <= 80);
    }
    #[test] fn failures_and_cycles() {
        let st = [s(&[], 5.0, 0), s(&[0], 1.0, 0), s(&[], 1.0, 0), s(&[2], 1.0, 0)]; let seen = Mutex::new(vec![]);
        let go = |k| { seen.lock().unwrap().clear(); let r = run(&st, &Limits { at_once: 1, memory: 0 }, k, |i| { seen.lock().unwrap().push(i); if i == 0 { Err("no") } else { Ok(()) } }); (r.unwrap_err(), seen.lock().unwrap().clone()) };
        assert_eq!(go(false), (Error::Failed(vec![(0, "no")]), vec![0])); assert_eq!(go(true), (Error::Failed(vec![(0, "no")]), vec![0, 2, 3]));
        assert!(matches!(run::<()>(&[s(&[1], 1.0, 0), s(&[0], 1.0, 0), s(&[], 1.0, 0)], &L, false, |_| Ok(())), Err(Error::Cycle(v)) if v.len() == 2));
    }
    #[test] fn many_steps_all_run_once() {
        let st: Vec<_> = (0..3000usize).map(|i| s(&(1..4).filter_map(|k| (i * 7 / (k * 8)).checked_sub(k)).filter(|&d| d < i).collect::<Vec<_>>(), (i % 5) as f32, 1)).collect(); let c: Vec<_> = (0..3000).map(|_| AtomicU32::new(0)).collect();
        run::<()>(&st, &L, false, |i| { for &d in &st[i].after { assert_eq!(c[d].load(SeqCst), 1); } c[i].fetch_add(1, SeqCst); Ok(()) }).unwrap(); assert!(c.iter().all(|x| x.load(SeqCst) == 1));
    }
}
