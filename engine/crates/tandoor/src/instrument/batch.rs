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
            if e.lock != lock {
                return Err("tandoor.lock changed during device-test".into());
            }
            return e.device_view(p, v, name);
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
            let dir = dirs.entry(&e.dir).or_default();
            for path in apks {
                dir.append(&mut plan, e, path).map_err(|err| format!("{path}: {err}"))?;
                owners.resize(plan.steps.len(), path);
            }
        }
        let first = &self.jobs[0].0;
        let limits = Limits { at_once: first.threads, memory: first.step_memory() };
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
                format!("{}: {}: {msg}", owners[i], plan.steps[i].name)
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
        && a.p.modules.iter().filter(|m| !m.is_synthetic()).all(|m| a.variant(m) == b.variant(m))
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
        let local = e.apk_plan(path, false)?;
        let app = e.module(path)?;
        let request = e.libraries_dex(app)?.1;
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
        self.outputs.push(output);
        self.outputs.extend(mapped.into_iter().filter(|&i| plan.steps[i].name.starts_with(&format!("{path} step "))));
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
