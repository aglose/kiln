//! How many steps run together and how large the heap of the compilers may get, chosen from the machine where the environment
//! does not say. None of this changes what a build writes, only how long it takes and how much memory it needs.
use crate::{engine::Engine, server};
use std::sync::atomic::Ordering::Relaxed;

const GIB: u32 = 1024;

/// What this process may use, and whether it has the machine to itself.
#[derive(Clone, Copy, Debug)]
pub struct Machine { pub cpus: usize, /// MiB of the machine or its container.
    pub memory: u32, /// MiB that nobody uses now, where the system tells.
    pub free: Option<u32>, /// A desk with an editor and an emulator on it, or a server that keeps its heap between builds.
    pub shared: bool }

impl Machine {
    pub fn here() -> Machine {
        // Rust counts what the affinity mask and the CPU quota of cgroup v1 and v2 leave, also when a parent sets the quota.
        let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
        let free = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| available(&t));
        Machine { cpus, memory: crate::engine::machine_memory(), free, shared: !cfg!(target_os = "linux") || server::STAYS.load(Relaxed) }
    }
    /// One step per CPU, but not more than one per GiB: a container often limits only the memory and still shows every CPU of its host.
    pub fn threads(&self) -> usize { self.cpus.min(((self.memory + GIB / 2) / GIB) as usize).max(1) }
    /// The largest heap of the JVM with the compilers. Measured with 4 CPUs and 16 GB: 6 GiB instead of 3 saves time in builds of any size
    /// and leaves more than 7 GiB alone, so a build that has the machine to itself takes that. On a shared one only a large build does.
    pub fn heap(&self, modules: usize) -> String {
        let alone = !self.shared && self.free.is_none_or(|f| f >= 10 * GIB);
        if self.memory >= 15 * GIB && (alone || modules >= 200) { return "6g".into(); }
        if self.memory >= 6 * GIB { return "3g".into(); }
        // Class data, compiled code, aapt2 and the page cache need the other half.
        format!("{}m", (self.memory / 2).max(GIB))
    }
}
fn available(meminfo: &str) -> Option<u32> {
    let kb: u64 = meminfo.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.split_whitespace().next()?.parse().ok()?;
    u32::try_from(kb >> 10).ok()
}

/// A variable that is set but empty, as CI writes an input that nobody gave, says nothing.
fn given(name: &str) -> Option<String> { std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) }
pub fn given_threads() -> Option<usize> { given("TANDOOR_THREADS")?.parse().ok() }
pub fn given_heap() -> Option<String> { given("TANDOOR_HEAP") }
/// These go to Java after the heap, and the last `-Xmx` counts.
pub fn heap_option(options: &str) -> Option<&str> { options.split_whitespace().filter_map(|o| o.strip_prefix("-Xmx")).next_back() }

/// What a build ran with, for its report.
pub struct Settings { threads: usize, threads_from: &'static str, heap: String, heap_from: &'static str, step_memory: u32, machine: Machine }
impl Engine {
    pub fn settings(&self) -> Settings {
        let options = std::env::var("TANDOOR_JAVA_OPTIONS").unwrap_or_default();
        let (heap, heap_from) = match heap_option(&options) {
            Some(heap) => (heap, "TANDOOR_JAVA_OPTIONS"),
            None => (self.heap(), if given_heap().is_some() { "TANDOOR_HEAP" } else { "machine" }),
        };
        Settings { threads: self.threads, threads_from: if given_threads().is_some() { "TANDOOR_THREADS" } else { "machine" },
            heap: heap.into(), heap_from, step_memory: self.step_memory(), machine: Machine::here() }
    }
}
impl Settings {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "threads": self.threads, "threadsFrom": self.threads_from, "heap": self.heap, "heapFrom": self.heap_from,
            "stepMemoryMiB": self.step_memory, "cpus": self.machine.cpus, "memoryMiB": self.machine.memory })
    }
}
impl std::fmt::Display for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} threads (from {}), {} heap (from {}), {} MiB for steps; this machine: {} CPUs, {} MiB",
            self.threads, self.threads_from, self.heap, self.heap_from, self.step_memory, self.machine.cpus, self.machine.memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// One build on a CI runner, with most of its memory free.
    fn runner(cpus: usize, memory: u32) -> Machine { Machine { cpus, memory, free: Some(memory - memory / 16), shared: false } }
    fn chosen(m: Machine, modules: usize) -> (usize, String) { (m.threads(), m.heap(modules)) }

    #[test]
    fn a_hosted_runner_gets_what_was_tuned_for_it() {
        // Linux reports a little less than 16 GB, because the kernel keeps some.
        for modules in [1, 36, 214] { assert_eq!(chosen(runner(4, 15_989), modules), (4, "6g".into())); }
        // Larger ones get more threads. Nobody measured a larger heap.
        assert_eq!(chosen(runner(16, 64 * GIB), 36), (16, "6g".into()));
    }
    #[test]
    fn small_machines_and_containers_keep_room() {
        for modules in [36, 214] {
            assert_eq!(chosen(runner(2, 6_947), modules), (2, "3g".into()));
            assert_eq!(chosen(runner(2, 7 * GIB), modules), (2, "3g".into()));
            assert_eq!(chosen(runner(4, 15 * GIB - 1), modules), (4, "3g".into()));
            assert_eq!(chosen(runner(2, 4 * GIB), modules), (2, "2048m".into()));
            assert_eq!(chosen(runner(1, 2 * GIB), modules), (1, "1024m".into()));
            assert_eq!(chosen(runner(4, 512), modules), (1, "1024m".into()));
            // A container with a limit for the memory alone sees all 96 CPUs of its host.
            assert_eq!(chosen(runner(96, 8 * GIB), modules), (8, "3g".into()));
        }
    }
    #[test]
    fn developer_machines_keep_what_they_had() {
        let mac = |cpus, gib: u32| Machine { cpus, memory: gib * GIB, free: None, shared: true };
        assert_eq!(chosen(mac(8, 8), 36), (8, "3g".into()));
        assert_eq!(chosen(mac(8, 8), 214), (8, "3g".into()));
        assert_eq!(chosen(mac(12, 32), 36), (12, "3g".into()));
        assert_eq!(chosen(mac(10, 16), 214), (10, "6g".into()));
        // The hosted Macs.
        assert_eq!(chosen(mac(3, 7), 36), (3, "3g".into()));
        // A Linux desk: the server that stays, and a single build beside an editor and an emulator.
        assert_eq!(Machine { shared: true, ..runner(8, 31 * GIB) }.heap(36), "3g");
        assert_eq!(Machine { free: Some(6 * GIB), ..runner(8, 16 * GIB) }.heap(36), "3g");
        assert_eq!(Machine { free: Some(6 * GIB), ..runner(8, 16 * GIB) }.heap(200), "6g");
    }
    #[test]
    fn reads_what_is_free_and_the_last_heap_option() {
        assert_eq!(available("MemTotal:  16372880 kB\nMemFree: 1 kB\nMemAvailable:   15204352 kB\n"), Some(14_848));
        assert_eq!(available("MemTotal: 1 kB\n"), None);
        assert_eq!(heap_option("-Xmx9g -Dx=1 -Xmx3g"), Some("3g"));
        assert_eq!(heap_option("-Dx=1"), None);
    }
    #[test]
    fn the_report_names_where_a_value_comes_from() {
        let s = Settings { threads: 4, threads_from: "machine", heap: "9g".into(), heap_from: "TANDOOR_HEAP", step_memory: 7800, machine: runner(4, 15_989) };
        assert_eq!(s.to_string(), "4 threads (from machine), 9g heap (from TANDOOR_HEAP), 7800 MiB for steps; this machine: 4 CPUs, 15989 MiB");
        assert_eq!(s.json(), serde_json::json!({ "threads": 4, "threadsFrom": "machine", "heap": "9g", "heapFrom": "TANDOOR_HEAP", "stepMemoryMiB": 7800, "cpus": 4, "memoryMiB": 15_989 }));
    }
}
