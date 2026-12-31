//! Keep the ordinary APK plans (including helper and tested apps) but give
//! their common producers one slot and their consumers the same dependency.
use super::build_apk;
use crate::{
    build::Plan,
    engine::{Engine, Res},
    files::Store,
    lock::Lock,
    sched::{self, Limits},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
use tandoor_xdl::project::{Project, Variant};

pub(super) struct Builds {
    batch: bool,
    jobs: Vec<(Engine, Vec<String>)>,
}

impl Builds {
    pub fn new(batch: bool) -> Self {
        Self { batch, jobs: vec![] }
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn open(&self, p: Project, lock: Lock, v: Variant, name: &str, store: Arc<Store>) -> Res<Engine> {
        let previous = self.jobs.iter().find(|(e, _)| e.v.name == v.name).or(self.jobs.first());
        if let Some((e, _)) = previous {
            return e.device_view(p, lock, v, name);
        }
        Engine::open(p, lock, v, name, store)
    }

    // A single request still builds and drops independent helper engines
    // immediately, before opening the next variant.
    pub fn related(&mut self, e: Engine, name: &str, notes: &mut BTreeSet<String>) -> Res<PathBuf> {
        let file = self.apk(&e, name)?;
        if self.batch {
            self.push(e, vec![name.into()]);
        } else {
            notes.extend(e.notes.lock().unwrap().iter().cloned());
        }
        Ok(file)
    }

    pub fn apk(&self, e: &Engine, name: &str) -> Res<PathBuf> {
        if self.batch {
            Ok(e.product(e.module(name)?, false))
        } else {
            build_apk(e, name)
        }
    }

    pub fn push(&mut self, e: Engine, apks: Vec<String>) {
        self.jobs.push((e, apks));
    }

    pub fn owner(&self, jobs: Range<usize>) -> &Engine {
        let ((e, _), related) = self.jobs[jobs].split_last().unwrap();
        for (helper, _) in related {
            e.notes.lock().unwrap().extend(helper.notes.lock().unwrap().iter().cloned());
        }
        e
    }

    pub fn run(&self) -> Res {
        let mut plan = Plan::default();
        let mut dirs: BTreeMap<&Path, Directory> = BTreeMap::new();
        let mut owners = vec![];
        for (e, apks) in &self.jobs {
            e.early.off.store(true, std::sync::atomic::Ordering::Relaxed);
            let dir = dirs.entry(&e.dir).or_default();
            for path in apks {
                dir.append(&mut plan, e, path).map_err(|err| format!("{path}: {err}"))?;
                owners.resize(plan.steps.len(), path);
            }
        }
        let first = &self.jobs[0].0;
        let limits = Limits::new(first.threads, first.step_memory());
        let result = sched::run(&plan.steps, &limits, false, |i| (plan.run[i])());
        // The scheduler joins running steps even on failure. Publish the
        // surviving records once per directory, after every writer stopped.
        let mut saved = Ok(());
        for dir in dirs.values() {
            let e = dir.context.unwrap();
            let moved = e.drop_moved();
            if !moved.is_empty() {
                for (job, _) in &self.jobs {
                    if job.dir == e.dir {
                        job.notes.lock().unwrap().insert(format!("changed while the build was at work, so the result may be a mix; build again: {}", moved[..moved.len().min(5)].join(", ")));
                    }
                }
            }
            saved = saved.and(e.save());
            if result.is_ok() && saved.is_ok() { e.tidy(); }
        }
        match result {
            Ok(_) => saved,
            Err(sched::Error::Cycle(c)) => Err(format!("these steps wait for each other: {}", c.join(", "))),
            Err(sched::Error::Failed(f)) => Err(f.into_iter().map(|(i, msg)| {
                let name = &plan.steps[i].name;
                if name.starts_with(':') { format!("{name}: {msg}") }
                else { format!("{}: {name}: {msg}", owners[i]) }
            }).collect::<Vec<_>>().join("\n")),
        }
    }
}

#[derive(Default)]
struct Directory<'a> {
    context: Option<&'a Engine>,
    slots: HashMap<String, usize>,
    dex: HashMap<String, Dex>,
    // When two consumers select different source sets in the same output
    // directory, finish all prior readers before changing the files.
    previous: Vec<usize>,
    outputs: Vec<usize>,
}

struct Dex {
    request: String,
    readers: Vec<usize>,
}

fn compatible(a: &Engine, b: &Engine) -> bool {
    a.v == b.v && a.pseudo_locales() == b.pseudo_locales()
        && a.p.modules.iter().all(|m| a.variant(m) == b.variant(m))
}

impl<'a> Directory<'a> {
    fn append(&mut self, plan: &mut Plan<'a>, e: &'a Engine, path: &str) -> Res {
        if self.context.is_some_and(|old| !compatible(old, e)) {
            self.previous = std::mem::take(&mut self.outputs);
            self.slots.clear();
            self.dex.clear();
        }
        self.context = Some(e);
        let apk = format!("{path} apk");
        if self.slots.contains_key(&apk) { return Ok(()); }
        let (local, request) = e.apk_plan(path, false)?;
        let app = e.module(path)?;
        let mut mapped = Vec::with_capacity(local.steps.len());
        let mut reads = vec![];
        for (mut step, run) in local.steps.into_iter().zip(local.run) {
            for dep in &mut step.after { *dep = mapped[*dep]; }
            let mut key = step.name.clone();
            if let Some(module) = step.name.strip_suffix(" dex") {
                if !module.starts_with(':') {
                    // External dex lives in the store under the D8 request.
                    key = format!("{request} {}", step.name);
                } else if module == format!("{path} fixed") {
                    key = format!("{request} fixed dex");
                } else if !module.contains(' ') {
                    // A project's dex folder is overwritten in place. Hilt and
                    // Firebase transforms also read the consuming APK's classpath.
                    let settings = if app.features.firebase_performance || e.module(module)?.features.hilt.is_some() {
                        format!("{request} {path}")
                    } else { request.clone() };
                    self.before_dex(&key, settings, &mut step.after);
                    reads.push(key.clone());
                }
            }
            let id = *self.slots.entry(key).or_insert_with(|| {
                if step.after.is_empty() { step.after.extend(&self.previous); }
                plan.steps.push(step);
                plan.run.push(run);
                plan.steps.len() - 1
            });
            mapped.push(id);
        }
        let output = self.slots[&apk];
        for key in reads { self.dex.get_mut(&key).unwrap().readers.push(output); }
        // Include the APK and any declared checks that follow it.
        self.outputs.extend(mapped.into_iter().skip_while(|&i| i != output));
        Ok(())
    }

    fn before_dex(&mut self, key: &str, request: String, after: &mut Vec<usize>) {
        let previous = self.dex.entry(key.to_owned()).or_insert_with(|| Dex { request: request.clone(), readers: vec![] });
        if previous.request != request {
            self.slots.remove(key);
            after.append(&mut previous.readers);
            previous.request = request;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files, lock::Entry};

    #[test]
    fn two_apks_share_compiles_but_another_min_sdk_waits_for_both_dex_readers() {
        // Exercise the actual plans without invoking Android tools or Java.
        let root = std::env::temp_dir().join(format!("tandoor-device-plan-{}", files::unique()));
        let write = |path: &str, text: &str| files::write(&root.join(path), text.as_bytes()).unwrap();
        write("tandoor.xdl", r#"project {
          name "batch"
          tools { kotlin "2.4.21" }
          defaults [Android { compileSdk 36, minSdk 24 }]
        }"#);
        write("local.properties", &format!("sdk.dir={}\n", root.display()));
        write("platforms/android-36/android.jar", "test boot jar");
        write("store/files/test/d8.jar", "test tool");
        write("lib/tandoor.xdl", r#"androidLibrary { namespace "sample.lib" }"#);
        let mut lock = Lock::default();
        lock.lists.insert("tool d8".into(), vec!["d8".into()]);
        lock.libraries.insert("d8".into(), vec![Entry {
            file: "d8.jar".into(), sum: "test".into(), from: String::new(), at: None,
        }]);
        for (app, sdk) in [("one", 24), ("two", 24), ("three", 28)] {
            write(&format!("{app}/tandoor.xdl"), &format!(r#"androidApplication {{
                namespace "sample.{app}", applicationId "sample.{app}", minSdk {sdk}
            }}"#));
            for kind in ["compile", "runtime", "manifests"] {
                lock.lists.insert(format!("{kind} :{app} debug"), vec![":lib".into()]);
            }
        }
        let mut store = Store::open();
        store.dir = root.join("store");
        let store = Arc::new(store);
        let mut builds = Builds::new(true);
        for name in [":one", ":two", ":three"] {
            let p = tandoor_xdl::load(&root, &[]).unwrap();
            let variant = p.module(name).unwrap().variants().into_iter().find(|v| v.name == "debug").unwrap();
            let e = builds.open(p, lock.clone(), variant, name, store.clone()).unwrap();
            builds.push(e, vec![name.into()]);
        }
        let (first, second) = (&builds.jobs[0].0, &builds.jobs[1].0);
        first.done(":lib kotlin", Default::default());
        assert!(second.rec(":lib kotlin").is_some());
        first.notes.lock().unwrap().insert("only for one".into());
        assert!(second.notes.lock().unwrap().is_empty());

        let mut plan = Plan::default();
        let mut dir = Directory::default();
        for (e, _) in &builds.jobs {
            dir.append(&mut plan, e, &e.app).unwrap();
        }
        let (e, _) = &builds.jobs[0];
        dir.append(&mut plan, e, ":one").unwrap(); // shared standalone target
        let ids = |name: &str| plan.steps.iter().enumerate()
            .filter_map(|(i, step)| (step.name == name).then_some(i)).collect::<Vec<_>>();
        let one = |name: &str| { let v = ids(name); assert_eq!(v.len(), 1, "{name}"); v[0] };
        let compile = one(":lib kotlin");
        let a = one(":one apk");
        let b = one(":two apk");
        let c = one(":three apk");
        for (own, other) in [(a, b), (b, a)] {
            assert!(plan.steps[own].after.contains(&compile));
            assert!(!plan.steps[own].after.contains(&other));
        }
        let dex = ids(":lib dex");
        assert_eq!(dex.len(), 2);
        for reader in [a, b] {
            assert!(plan.steps[reader].after.contains(&dex[0]));
            assert!(plan.steps[dex[1]].after.contains(&reader));
        }
        assert!(plan.steps[c].after.contains(&dex[1]));
        assert!(!plan.steps[c].after.contains(&dex[0]));
        let runs = sched::run::<()>(&plan.steps, &Limits::new(4, 2600), false, |_| Ok(())).unwrap();
        assert_eq!(runs.len(), plan.steps.len());
        files::remove(&root).unwrap();
    }
}
