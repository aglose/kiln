//! Tests on this computer: what their processes get to see, and what they said. The tests of a module are compiled as a module of their own, see `Module::unit_tests`.
use crate::{build::Plan, engine::{android, hash, machine_memory, s, Engine, Rec, Res, RUNNER, JUNIT4, PLATFORM}, files::{err, list, put, remove}, sched::{self, Limits}, shape::{self, Refs}, worker::Msg};
use tandoor_android::{apk, assets, mockable, rclass, symbols::Table, zip::{self, Archive}};
use tandoor_xdl::project::{Module, ModuleKind};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, process::Command, sync::Mutex, time::Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum How { Passed, Failed, Skipped }
#[derive(Debug, Clone)]
pub struct Case { pub class: String, pub name: String, pub how: How, /// Milliseconds.
    pub ms: u64, pub message: String, pub trace: String }
/// What the tests of one module did.
#[derive(Debug, Clone)]
pub struct Outcome { pub module: String, pub cases: Vec<Case>, pub seconds: f32, /// Nothing that they see has changed since they last passed.
    pub same: bool, /// JUnit's XML files, for those who want them.
    pub xml: PathBuf }
impl Outcome { pub fn count(&self, h: How) -> usize { self.cases.iter().filter(|c| c.how == h).count() } }
/// Which tests to run and how. `only`: patterns for names; `define`: properties for this run.
#[derive(Debug, Default)]
pub struct Want { pub only: Vec<String>, pub again: bool, pub define: Vec<(String, String)>, pub export_axiom: Option<PathBuf>, pub capture: Option<crate::axiom::Capture> }
pub struct Tested { pub outcomes: Vec<Outcome>, /// Steps that failed, with their messages.
    pub broken: Vec<(String, String)>, pub planned: usize, pub worked: usize }

// Only these roots participate in discovery. Other runtime entries (e.g. generated
// Hilt or kapt classes) can supply dependencies without introducing more tests.
pub fn discovery_roots(at: &Path) -> impl Iterator<Item = PathBuf> {
    ["kotlin", "javac"].map(|name| at.join(name)).into_iter().filter(|d| d.is_dir())
}

struct TestLaunch {
    platform: bool,
    cp: Vec<PathBuf>,
    args: Vec<String>,
    inputs: Vec<String>,
}

/// Tests that have to run, and with what.
pub(crate) struct Run {
    pub platform: bool, pub cp: Vec<PathBuf>, pub args: Vec<String>, pub dir: PathBuf, pub at: PathBuf, pub xml: PathBuf, pub said: PathBuf,
    /// With JUnit Platform the folders to look in.
    pub classes: Vec<String>, pub skip: BTreeSet<String>, pub batch: usize, /// Milliseconds of each class the last time.
    pub times: BTreeMap<String, u64>, pub key: String, pub step: String, why: &'static str, pub now: Instant,
}
/// Of one process: its Java arguments, where they and the plan go, more lines for the plan, and its log.
pub(crate) struct Files { pub java: Vec<String>, pub ask: PathBuf, pub args: PathBuf, pub tmp: PathBuf, pub plan: String, pub log: fs::File }
pub(crate) enum Begun { /// They passed before, or there are none.
    Known(Outcome), Run(Box<Run>) }

const TEST: &str = "org/junit/Test";
const RUN_WITH: &str = "org/junit/runner/RunWith";

impl Engine {
    /// Compiles and runs the tests of these modules (`:core:data@test`). `tell` hears of each module as soon as it is done.
    pub fn test(&self, of: &[&str], want: &Want, tell: &(dyn Fn(&Outcome) + Sync)) -> Res<Tested> {
        self.test_plan(of, want, tell, None)
    }

    /// Compile the same inputs as a full host run. No test step or test-result cache participates.
    pub fn prepare_axiom(&self, of: &[&str], path: &Path) -> Res {
        if of.iter().collect::<BTreeSet<_>>().len() != of.len() {
            return Err("duplicate Axiom test module".into());
        }
        let plan = self.test_plan(of, &Want::default(), &|_| unreachable!(), Some(path))?;
        if plan.broken.is_empty() { return Ok(()); }
        Err(plan.broken.into_iter().map(|(step, e)| format!("{step} failed:\n{e}")).collect::<Vec<_>>().join("\n"))
    }

    fn test_plan(&self, of: &[&str], want: &Want, tell: &(dyn Fn(&Outcome) + Sync), prepare: Option<&Path>) -> Res<Tested> {
        if want.capture.is_some() && of.iter().collect::<BTreeSet<_>>().len() != of.len() {
            return Err("duplicate Axiom test module".into());
        }
        let tests: Vec<&Module> = of.iter().map(|m| self.module(m)).collect::<Res<_>>()?; let mut roots: Vec<&Module> = vec![]; let mut wants_manifest: BTreeSet<&str> = BTreeSet::new(); let mut apps: Vec<&Module> = vec![];
        for t in &tests {
            let (used, _) = self.parts(t)?; if self.sees_resources(t) { wants_manifest.extend(used.iter().filter(|m| m.fixtures_of.is_none() || m.fixtures_android_resources()).map(|m| m.path.as_str())); }
            if t.kind == ModuleKind::AndroidApplication { let a = self.tested(t)?; roots.extend(self.parts(a)?.0); wants_manifest.extend(self.parts(a)?.0.iter().map(|m| m.path.as_str())); wants_manifest.remove(a.path.as_str()); apps.push(a); }
            roots.extend(used); roots.push(t);
        }
        let launches = Mutex::new(BTreeMap::new()); let forked = crate::forks::Table::default();
        let all = self.needed(&roots)?; let done = Mutex::new(vec![]); let done = &done; let mut p = Plan::default(); let n = |m: &str, k: &str| format!("{m} {k}");
        let mut libs: BTreeSet<&str> = BTreeSet::new(); for m in &all { libs.extend(self.libs("compile", m).iter().filter(|n| !n.starts_with(':')).map(String::as_str)); } for t in tests.iter().chain(&apps) { libs.extend(self.parts(t)?.1); }
        let libs: Vec<&str> = libs.into_iter().collect(); tandoor_android::par_map(&libs, self.threads, |l| self.library(l).map(|_| ()).map_err(tandoor_android::Error::new)).map_err(|e| e.to_string())?;
        let mut drawn: BTreeSet<&str> = BTreeSet::new(); for t in tests.iter().filter(|t| self.sees_resources(t)) { let of = if t.kind == ModuleKind::AndroidApplication { self.tested(t)? } else { t }; drawn.extend(self.parts(of)?.1); }
        for l in drawn { if self.library(l)?.1.as_ref().is_some_and(|a| a.res.is_some()) { p.add(self, n(l, "res"), [], 0.1, 50, move || self.library_resources(l).map(|_| ())); } }
        self.compile_steps(&mut p, &all, &wants_manifest)?;
        let below = |m: &'_ Module, k: &str| -> Res<Vec<String>> { Ok(self.parts(m)?.0.iter().map(|x| n(&x.path, k)).chain([n(&m.path, k)]).collect()) };
        for m in apps.iter().copied() {
            let a = m.path.as_str(); p.add(self, n(a, "manifest"), below(m, "manifest")?.into_iter().chain(self.feature_modules(m)?.iter().map(|x| n(&x.path, "manifest"))), 0.5, 50, move || self.manifest(m));
            p.add(self, n(a, "link"), below(m, "resources")?.into_iter().chain([n(a, "manifest")]).chain(self.parts(m)?.1.iter().map(|l| n(l, "res"))), 1.0, 50, move || self.link(m));
            if m.features.hilt.is_some() { p.add(self, n(a, "hilt"), below(m, "kotlin")?.into_iter().chain(below(m, "javac")?), 3.0, 600, move || self.hilt(m)); }
        }
        // The component of a test comes before the change of its classes, because it belongs to them.
        for t in tests.iter().copied().filter(|t| t.features.hilt.is_some() && t.android.is_some()) { p.add(self, n(&t.path, "hilt"), below(t, "kotlin")?.into_iter().chain(below(t, "javac")?).chain([n(t.tests.as_ref().unwrap(), "hilt")]), 2.0, 600, move || self.hilt(t)); }
        for m in all.iter().copied().filter(|m| self.changes(m)) { p.add(self, n(&m.path, "asm"), [n(&m.path, "kotlin"), n(&m.path, "javac"), n(&m.path, "hilt")].into_iter().chain(below(m, "kotlin").unwrap_or_default()), 0.2, 100, move || self.asm(m)); }
       
        let manifest = want.capture.as_ref().map(|c| c.manifest()).or_else(|| want.export_axiom.clone());
        let export = manifest.as_ref().map(|_| &launches);
        for t in tests.iter().copied() {
            let a = t.path.as_str(); let mut wait = vec![]; for k in ["kotlin", "javac", "asm", "hilt", "generate", "resources", "assets"] { wait.extend(below(t, k)?); }
            if self.sees_resources(t) {
                p.add(self, n(a, "manifest"), below(t, "manifest")?, 0.3, 50, move || self.manifest(t)); wait.push(n(a, "manifest"));
                if t.kind != ModuleKind::AndroidApplication { p.add(self, n(a, "link"), below(t, "resources")?.into_iter().chain([n(a, "manifest")]).chain(self.parts(t)?.1.iter().map(|l| n(l, "res"))), 0.5, 50, move || self.link(t)); wait.push(n(a, "link")); } else { wait.push(n(t.tests.as_ref().unwrap(), "link")); }
            }
            if prepare.is_some() {
                let rows = &launches;
                p.add(self, n(a, "prepare-axiom"), wait, 0.2, 100, move || {
                    let run = self.test_launch(t, want)?;
                    let launch = crate::axiom::Launch::prepare(t, &run.cp, &run.args, run.platform)?;
                    if !run.platform {
                        if !self.libs("runtime", t).iter().any(|l| l.starts_with("junit:junit:")) {
                            return Err("Axiom preparation requires JUnit on the test runtime class path".into());
                        }
                        if self.test_classes(t)?.is_empty() { return Err("no JUnit 4 test classes found".into()); }
                    }
                    rows.lock().unwrap().insert(t.path.clone(), launch);
                    Ok(())
                });
                continue;
            }
            let recording = want.capture.as_ref().map(|c| {
                let m = self.tested(t)?;
                c.record(&self.p.root.join(&m.dir), &self.axiom_task(m)?, a)
            }).transpose()?;
            let memory = { let h = megabytes(t.testing.heap.as_deref()); if self.sees_resources(t) || t.features.paparazzi { h + 500 } else { h / 2 + 200 } };
            if crate::forks::wanted(t, want) {
                self.fork_steps(&mut p, t, want, wait, memory, &forked, export, move |o| { tell(&o); done.lock().unwrap().push((o, None)); });
                continue;
            }
            p.add(self, n(a, "test"), wait, 5.0, memory, move || {
                let o = self.run_tests(t, want, export, recording.as_ref())?;
                tell(&o);
                done.lock().unwrap().push((o, recording.clone()));
                Ok(())
            });
        }
        // One module that does not compile says nothing about the others.
        let limits = Limits::new(self.threads, (machine_memory() / 3).max(2600)); let r = sched::run(&p.steps, &limits, true, |i| (p.run[i])()); let moved = self.drop_moved(); if !moved.is_empty() { self.notes.lock().unwrap().insert(format!("changed while the tests were at work, so the result may be a mix; test again: {}", moved[..moved.len().min(5)].join(", "))); } self.save()?;
        let mut broken = match r { Ok(_) => vec![], Err(sched::Error::Cycle(c)) => return Err(format!("these steps wait for each other: {}", c.join(", "))), Err(sched::Error::Failed(f)) => f.into_iter().map(|(i, e)| (p.steps[i].name.clone(), e)).collect() }; self.tidy();
        let (mut outcomes, recordings): (Vec<_>, Vec<_>) = std::mem::take(&mut *done.lock().unwrap()).into_iter().unzip();
        if let Some(path) = prepare {
            if broken.is_empty() {
                if !moved.is_empty() { return Err("inputs changed during Axiom preparation, please retry".into()); }
                self.export_axiom(path, &tests, &launches.lock().unwrap())?;
            }
        } else if let Some(path) = &manifest {
            if broken.is_empty() && outcomes.iter().all(|o| o.count(How::Failed) == 0) {
                let complete = moved.is_empty() && outcomes.len() == tests.len()
                    && outcomes.iter().all(|o| !o.cases.is_empty() && o.count(How::Skipped) == 0);
                let result = if complete { self.export_axiom(path, &tests, &launches.lock().unwrap()) }
                    else { Err("Axiom export requires complete passing suites and unchanged inputs".into()) };
                let result = result.and_then(|_| match &want.capture { Some(c) => c.publish(&recordings, &outcomes), None => Ok(()) });
                if let Err(e) = result { broken.push(("Axiom export".into(), e)); }
            }
        }
        outcomes.sort_by(|a, b| a.module.cmp(&b.module));
        let worked = self.ran.lock().unwrap().len(); Ok(Tested { outcomes, broken, planned: p.steps.len(), worked })
    }
    fn tested(&self, t: &Module) -> Res<&Module> { self.module(t.tests.as_ref().ok_or_else(|| format!("{} are no tests", t.path))?) }
    fn sees_resources(&self, t: &Module) -> bool { t.android.is_some() && t.testing.include_android_resources }
    /// Hilt gives some classes of these modules another superclass.
    fn changes(&self, m: &Module) -> bool { m.features.hilt.is_some() && m.android.is_some() }

    /// The classes that Hilt changes, in a folder that stands before the others on the class path.
    fn asm(&self, m: &Module) -> Res {
        let step = format!("{} asm", m.path); let at = self.at(&m.path); let (out, state) = (at.join("asm"), at.join("asm-state")); let folders = self.class_folders(m); let c = self.class_path(m, "compile")?;
        let mut files = BTreeMap::new(); for d in &folders { for (n, h) in self.hashes.tree(d)? { if n.ends_with(".class") { files.insert(n, h.to_hex()[..32].to_string()); } } }
        let mut k = vec![c.key.clone(), self.tool_sum("transform"), self.tool_sum("worker")]; for x in &c.saw { k.push(self.supers(&x.1)?); } k.extend(folders.iter().map(|d| s(d)));
        let r = Rec { key: hash(k), files, ..Default::default() }; let old = self.rec(&step).filter(|o| o.key == r.key && out.is_dir()); if old.as_ref().is_some_and(|o| o.files == r.files) { return Ok(()); }
        let why = self.why(old.as_ref(), &r); let t = Instant::now(); self.forget(&step)?; if folders.is_empty() { remove(&out)?; fs::create_dir_all(&out).map_err(err(&out))?; self.done(&step, r); return Ok(()); }
        let mut q = Msg::step("transform").with("hilt", "true").with("overlay", "true").with("out", s(&out)).with("state", s(&state)); if let Some(o) = &old { for n in o.files.keys().chain(r.files.keys()).collect::<BTreeSet<_>>() { if o.files.get(n) != r.files.get(n) { q = q.with("changed", n.as_str()); } } } else { remove(&out)?; }
        for f in self.tool("transform")? { q = q.with("tool", s(&f)); } for f in &self.sdk(self.a(m)?)?.full { q = q.with("boot", s(f)); } for d in &folders { q = q.with("in", s(d)); } for j in &c.jars { q = q.with("classpath", s(j)); }
        self.call(q)?; self.done(&step, r); self.worked(&step, t, why); Ok(())
    }

    /// Tests of an application see its own manifest with those of the test libraries, tests of a library one that Android's build makes up.
    pub fn test_manifest(&self, t: &Module, m: &Module) -> Res {
        let a = self.a(m)?; let at = self.at(&t.path); let out = at.join("AndroidManifest.xml"); let min = self.min_sdk(m); let app = m.kind == ModuleKind::AndroidApplication; let target = m.testing.target_sdk.filter(|_| !app).or(a.target_for(&self.variant(m))).unwrap_or(min); let src = self.p.root.join(&m.dir).join("src");
        let main = if app { src.join("main/AndroidManifest.xml") } else {
            let (f, p) = (at.join("test-manifest.xml"), &self.a(t)?.namespace); let runner = m.testing.runner.as_deref().unwrap_or("android.test.InstrumentationTestRunner");
            put(&f, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n\n    <uses-sdk android:minSdkVersion=\"{min}\" android:targetSdkVersion=\"{target}\" />\n\n    <application android:debuggable=\"true\" />\n\n    <instrumentation android:name=\"{runner}\"\n                     android:targetPackage=\"{p}\"\n                     android:label=\"Tests for {p}\"/>\n\n</manifest>\n").as_bytes())?; f
        };
        let id = if app { self.app_id(m)?.0 } else { self.a(t)?.namespace.clone() }; let mut files = vec![main.clone()];
        let mut q = Msg::step("manifest").with("kind", "application").with("namespace", if app { &a.namespace } else { &id }).with("package", &id).with("main", s(&main)).with("out", s(&out)).with("minSdk", min.to_string()).with("targetSdk", target.to_string()).with("compileSdk", a.compile_sdk.to_string()).with("debug", "true").with("legacyJni", "none");
        if app {
            for (n, x) in a.placeholders_for(&self.variant(m)) { q = q.with("placeholder", format!("{n}\t{}", self.p.outside.text(x)?)); }
        }
        if app { for x in self.sets(m).iter().skip(1).rev() { let f = src.join(x).join("AndroidManifest.xml"); if f.is_file() { q = q.with("overlay", s(&f)); files.push(f); } } }
        for n in self.libs("manifests", t) { if *n == m.path && app { continue; } let f = if n.starts_with(':') { let dep = self.module(n)?; if dep.android.is_none() || (dep.fixtures_of.is_some() && !dep.fixtures_android_resources()) { continue; } self.at(n).join("AndroidManifest.xml") } else { match &self.library(n)?.1 { Some(l) => l.manifest.clone(), None => continue } }; q = q.with("dep", format!("{n}\t{}", s(&f))); files.push(f); }
        let mut k: Vec<String> = q.0.iter().map(|x| x.1.clone()).collect(); for f in &files { k.push(if f.is_file() { self.hashes.of(f)?.to_hex().to_string() } else { "none".into() }); } k.push(self.tool_sum("manifest"));
        self.keyed(&format!("{} manifest", t.path), hash(k), &[&out], || { for f in self.tool("manifest")? { q = q.with("tool", s(&f)); } self.call(q).map(|_| vec![]) })?; Ok(())
    }

    /// The folder with the file by which Robolectric finds the resources, the manifest and the assets.
    fn test_config(&self, t: &Module) -> Res<(PathBuf, String)> {
        let at = self.at(&t.path); let m = self.tested(t)?; let app = m.kind == ModuleKind::AndroidApplication; let of = if app { m } else { t }; let from = self.at(&of.path).join("linked.ap_"); let (all, dir) = (at.join("resources.ap_"), at.join("assets")); let layers = self.asset_layers(of)?;
        let mut k = vec![self.hashes.of(&from)?.to_hex().to_string()]; for d in &layers { k.push(s(d)); if d.starts_with(&self.p.root) || d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } } let key = hash(k);
        self.keyed(&format!("{} test resources", t.path), key.clone(), &[&all, &dir], || {
            remove(&dir)?; fs::create_dir_all(&dir).map_err(err(&dir))?; let l = Archive::open(&from).and_then(|a| a.entries.iter().map(|e| Ok((e.name.clone(), a.read(e)?))).collect::<tandoor_android::Result<Vec<_>>>()); let mut l = android(l)?;
            for e in android(assets::merge(&layers, &[]))? { let b = android(match &e.source { apk::Source::Bytes(b) => Ok(b.clone()), x => x.read() })?; let f = dir.join(e.name.strip_prefix("assets/").unwrap_or(&e.name)); put(&f, &b)?; l.push((e.name.clone(), b)); }
            put(&all, &android(zip::stored(&l))?)?; Ok(vec![])
        })?;
        let man = at.join("AndroidManifest.xml"); let d = at.join("test-config"); let text = format!("android_custom_package={}\nandroid_merged_assets={}\nandroid_merged_manifest={}\nandroid_resource_apk={}\n", self.a(m)?.namespace, s(&dir), s(&man), s(&all));
        put(&d.join("com/android/tools/test_config.properties"), text.as_bytes())?; Ok((d, hash([key, self.hashes.of(&man)?.to_hex().to_string(), text])))
    }

    /// The class path of the process that runs the tests, in Gradle's order, and what stands for its content.
    fn test_class_path(&self, t: &Module) -> Res<(Vec<PathBuf>, Vec<String>)> {
        let (mut cp, mut k) = (vec![], vec![]); let resources = self.sees_resources(t); if resources { let (d, h) = self.test_config(t)?; cp.push(d); k.push(h); }
        let own = |m: &Module, k: &mut Vec<String>| -> Res<Vec<PathBuf>> {
            let mut l = vec![]; if self.changes(m) { l.push(self.at(&m.path).join("asm")); } l.extend(self.class_folders(m)); if t.tests.as_ref() == Some(&m.path) { l.extend(Some(self.at(&m.path).join("binding-classes")).filter(|d| d.is_dir())); } l.extend([self.at(&m.path).join("ksp/resources")].into_iter().filter(|d| d.is_dir())); l.extend(self.jvm_resources(m)?); if m.features.protobuf.is_some() { l.extend(self.folders(m, "proto")); }
            for d in &l { k.push(s(d)); k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } Ok(l)
        };
        if t.features.paparazzi { self.paparazzi_module(t)?; }
        cp.extend(own(t, &mut k)?);
        for n in self.libs("runtime", t) { if n.starts_with(':') { if t.features.paparazzi { self.paparazzi_module(self.module(n)?)?; } cp.extend(own(self.module(n)?, &mut k)?); } else { if t.features.paparazzi && !n.starts_with('.') { if let Some(f) = self.paparazzi_fonts(t, n)? { k.push(s(&f)); cp.push(f); } } k.push(self.sum(n)); cp.extend(self.library(n)?.0.iter().cloned()); } }
        if let Some(a) = &t.android {
            let r = if resources { let m = self.tested(t)?; self.at(if m.kind == ModuleKind::AndroidApplication { &m.path } else { &t.path }).join("R-all.jar") } else {
                // Without resources the numbers mean nothing, but the classes must be there.
                let (mods, libs) = self.parts(t)?; let f = self.at(&t.path).join("R-stub.jar"); if t.features.paparazzi { put(&f, &self.numbered_r(&mods, &libs)?)?; f } else { let own = self.tables_of(&mods, &libs)?; let mut all = Table::default(); for x in &own { all.merge(&x.1); }
                put(&f, &android(rclass::app_jar(&own.iter().map(|x| (x.0.as_str(), &*x.1)).collect::<Vec<_>>(), &all, false))?)?; f }
            };
            k.push(self.hashes.of(&r)?.to_hex().to_string()); cp.push(r); let f = self.mockable(a, t.testing.return_default_values)?; k.push(s(&f)); cp.push(f);
        }
        Ok((cp, k))
    }
    fn mockable(&self, api: &tandoor_xdl::project::Android, defaults: bool) -> Res<PathBuf> {
        let boot = self.sdk(api)?.boot.clone(); let key = hash([self.hashes.of(&boot)?.to_hex().to_string(), defaults.to_string()]);
        Ok(self.shared("mockable", &key, |d| { let f = d.join("android.jar"); fs::write(&f, android(mockable::jar(&boot, defaults, self.threads))?).map_err(err(&f)) })?.join("android.jar"))
    }
    /// Tandoor's runner, compiled against the project's JUnit.
    fn runner(&self, t: &Module, platform: bool) -> Res<PathBuf> {
        let libs: Vec<_> = self.libs("runtime", t).iter().filter(|l| if platform {
            l.starts_with("org.junit.platform:") || l.starts_with("org.opentest4j:") || l.starts_with("org.apiguardian:")
        } else { l.starts_with("junit:junit:") }).collect();
        if libs.is_empty() { return Err("these tests have no JUnit: add it to testDependencies { unit { implementation […] } }".into()); }
        let (name, source) = if platform { ("Platform", PLATFORM) } else { ("JUnit4", JUNIT4) };
        let key = hash(libs.iter().map(|l| self.sum(l)).chain([s(&self.java), name.into()]));
        self.shared("runner", &key, |d| {
            let src = d.join("Tests.java"); let framework = d.join(format!("{name}.java"));
            fs::write(&src, RUNNER).map_err(err(&src))?;
            fs::write(&framework, source).map_err(err(&framework))?;
            let mut q = Msg::step("javac").with("arg", "--release").with("arg", "17").with("arg", "-nowarn").with("source", s(&src)).with("source", s(&framework)).with("out", s(d));
            for l in libs { for f in &self.library(l)?.0 { q = q.with("lib", s(f)); } }
            self.call(q)?; remove(&src)?; remove(&framework)
        })
    }

    /// The classes that hold tests, found as Gradle finds them: by JUnit's marks, also on what they inherit, without loading a class.
    fn test_classes(&self, t: &Module) -> Res<Vec<String>> {
        let mut all: BTreeMap<String, Refs> = BTreeMap::new(); for d in discovery_roots(&self.at(&t.path)) { for f in list(&d, &|n| n.ends_with(".class")) { let r = shape::refs(&fs::read(&f).map_err(err(&f))?)?; all.insert(r.name.clone(), r); } }
        if let Some(r) = all.values().find(|r| r.declared.iter().any(|n| n.starts_with("org/junit/jupiter/") || n.starts_with("org/junit/platform/suite/"))) {
            return Err(format!("{} uses JUnit Platform. Set testing.unit.junitPlatform and add the launcher and test engines", r.name));
        }
        let marked = |r: &Refs| [TEST, RUN_WITH].iter().any(|m| r.declared.binary_search_by(|d| d.as_str().cmp(m)).is_ok()); let mut memo: BTreeMap<String, bool> = BTreeMap::new(); let mut out = vec![];
        for r in all.values().filter(|r| r.access & 0x600 == 0) {
            let mut way = vec![r.name.clone()]; let mut up = Some(r.clone()); let mut yes = false;
            while let Some(r) = up {
                if marked(&r) { yes = true; break; } let Some(p) = r.supers.first().filter(|p| !p.is_empty() && !p.starts_with("java/") && !p.starts_with("kotlin/")).cloned() else { break }; if p == "junit/framework/TestCase" { yes = true; break; } if let Some(y) = memo.get(&p) { yes = *y; break; }
                up = match all.get(&p) { Some(r) => Some(r.clone()), None => self.find_class(t, &p)? }; way.push(p);
            }
            for w in way { memo.insert(w, yes); } if yes && selected(t, &format!("{}.class", r.name)) { out.push(r.name.replace('/', ".")); }
        }
        out.sort(); Ok(out)
    }
    /// A class that a test extends, in the modules or the libraries.
    fn find_class(&self, t: &Module, name: &str) -> Res<Option<Refs>> {
        let file = format!("{name}.class"); let (mods, libs) = self.parts(t)?;
        for m in mods { for d in self.class_folders(m) { let f = d.join(&file); if f.is_file() { return shape::refs(&fs::read(&f).map_err(err(&f))?).map(Some); } } }
        for l in libs { for j in &self.library(l)?.0 { let a = android(Archive::open(j))?; if let Some(e) = a.find(&file) { return shape::refs(&android(a.read(e))?).map(Some); } } }
        Ok(None)
    }

    fn test_launch(&self, t: &Module, want: &Want) -> Res<TestLaunch> {
        let platform = framework(t.testing.junit_platform, self.libs("compile", t), self.libs("runtime", t))?;
        check_filter_framework(platform, &t.testing)?;
        let at = self.at(&t.path); let m = self.tested(t)?; let (cp, mut k) = self.test_class_path(t)?; let dir = self.p.root.join(&m.dir);
        let mut o: Vec<String> = [&format!("-Xmx{}", t.testing.heap.as_deref().unwrap_or("512m")), "-ea", "-Dfile.encoding=UTF-8", "-XX:TieredStopAtLevel=1", "-XX:+UseSerialGC"].iter().map(|x| x.to_string()).collect(); if t.android.is_some() { o.extend(["-Djava.awt.headless=true".into(), "--add-opens=java.base/java.io=ALL-UNNAMED".into()]); } o.extend(t.testing.jvm_arguments.iter().cloned());
        if t.features.roborazzi { let b = at.join("roborazzi"); o.extend([("output.dir", b.join("images")), ("compare.output.dir", b.join("images")), ("result.dir", b.join("results")), ("project.path", dir.clone())].iter().map(|(n, d)| format!("-Droborazzi.{n}={}", d.display()))); }
        let mut drawn = vec![];
        // Robolectric unpacks tens of megabytes for each process and does not always clean up.
        if t.features.paparazzi { let (props, saw) = self.paparazzi(t, m)?; k.extend(saw); drawn = props; }
        let tmp = at.join("tmp"); o.push(format!("-Djava.io.tmpdir={}", tmp.display()));
        o.extend(t.testing.system_properties.iter().chain(&drawn).chain(&want.define).map(|(a, b)| format!("-D{a}={}", crate::forks::value(b, &tmp))));
        Ok(TestLaunch { platform, cp, args: o, inputs: k })
    }

    fn run_tests(&self, t: &Module, want: &Want, export: Option<&Mutex<BTreeMap<String, crate::axiom::Launch>>>, recording: Option<&crate::axiom::Recording>) -> Res<Outcome> {
        match self.begin_tests(t, want, export)? {
            Begun::Known(o) => Ok(o),
            Begun::Run(r) => self.run_in_turn(t, want, *r, recording),
        }
    }

    /// Everything before the first process: what the tests see, and whether they passed with just that before.
    pub(crate) fn begin_tests(&self, t: &Module, want: &Want, export: Option<&Mutex<BTreeMap<String, crate::axiom::Launch>>>) -> Res<Begun> {
        let TestLaunch { platform, mut cp, args: mut o, inputs: mut k } = self.test_launch(t, want)?;
        let step = format!("{} test", t.path); let at = self.at(&t.path); let m = self.tested(t)?;
        let dir = self.p.root.join(&m.dir); let capture = want.capture.as_ref();
        let xml = at.join(if capture.is_some() { "capture-results" } else { "results" });
        let said = at.join(if capture.is_some() { "capture-results.txt" } else { "results.txt" }); let tmp = at.join("tmp");
        // A test may read any file beside the sources, such as a picture to compare with.
        for x in self.sets(t) { let d = dir.join("src").join(x); for (f, h) in self.hashes.tree(&d)? { if !f.ends_with(".kt") && !f.ends_with(".java") { k.push(f); k.push(h.to_hex().to_string()); } } }
        // Record one class per JVM. The exported launch still describes normal execution.
        let batch = if capture.is_some() { 1 } else { t.testing.fork_every };
        k.push(format!("forkEvery={batch} classes={:?} except={:?} tests={:?} exceptTests={:?} tags={:?} exceptTags={:?} categories={:?} exceptCategories={:?}",
            t.testing.include_classes, t.testing.exclude_classes,
            t.testing.include_tests, t.testing.exclude_tests,
            t.testing.include_tags, t.testing.exclude_tags,
            t.testing.include_categories, t.testing.exclude_categories));
        k.extend(o.iter().cloned()); k.extend([s(&self.java), hash([RUNNER, if platform { PLATFORM } else { JUNIT4 }])]); let key = hash(k); let secs = |r: &Rec| r.gives.first().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        // Reconstruct the launch even for a cache hit. Exclude the Tandoor runner itself.
        if let Some(rows) = export {
            let launch = crate::axiom::Launch::prepare(t, &cp, &o, platform)?;
            rows.lock().unwrap().insert(t.path.clone(), launch);
        }
        if capture.is_none() && want.only.is_empty() && !want.again {
            if let Some(r) = self.rec(&step).filter(|r| r.key == key && said.is_file()) {
                if !t.features.paparazzi || r.gives.get(1) == Some(&self.paparazzi_reports(&at)?) {
                    let cached = fs::read_to_string(&said).map_err(err(&said));
                    let cases = if export.is_some() {
                        cached.ok().and_then(|text| verified_results(&text, &r.gives))
                    } else { Some(parse_results(&cached?).0) };
                    if let Some(cases) = cases {
                        return Ok(Begun::Known(Outcome { module: m.project_path().to_owned(), cases, seconds: secs(&r), same: true, xml }));
                    }
                }
            }
        }
        let why = if capture.is_some() { "recording Axiom witnesses" } else {
            let why = if self.rec(&step).is_some() { "something they see changed" } else { "first time, or they failed" };
            self.forget(&step)?;
            why
        };
        let times = crate::forks::times(&fs::read_to_string(&said).unwrap_or_default());
        let classes = if platform {
            discovery_roots(&at).map(|d| s(&d)).collect()
        } else { self.test_classes(t)? }; remove(&xml)?; remove(&said)?; remove(&tmp)?; for d in [&xml, &tmp] { fs::create_dir_all(d).map_err(err(d))?; } let now = Instant::now();
        if classes.is_empty() { return Ok(Begun::Known(Outcome { module: m.project_path().to_owned(), cases: vec![], seconds: 0.0, same: false, xml })); }
        if t.features.paparazzi { o.extend(self.paparazzi_begin(t)?.iter().map(|(a, b)| format!("-D{a}={b}"))); }
        // Let the engine discover nested tests and suites as usual, but
        // filter candidate classes before discovery, including before batching.
        let mut skip = BTreeSet::new();
        if platform && (!t.testing.include_classes.is_empty() || !t.testing.exclude_classes.is_empty()) {
            for root in &classes {
                for f in list(Path::new(root), &|n| n.ends_with(".class")) {
                    let path = s(f.strip_prefix(root).unwrap()).replace('\\', "/");
                    if !selected(t, &path) {
                        skip.insert(path.trim_end_matches(".class").replace('/', "."));
                    }
                }
            }
        }
        let runner = self.runner(t, platform)?;
        cp.push(runner);
        Ok(Begun::Run(Box::new(Run { platform, cp, args: o, dir, at, xml, said, classes, skip, batch, times, key, step, why, now })))
    }

    /// The arguments and the plan of one process of tests, and what it said on its way.
    pub(crate) fn launch(&self, t: &Module, want: &Want, r: &Run, f: &Files, recording: Option<&crate::axiom::Recording>, classes: &[String], output: &Path, mode: &str) -> Res<std::process::ExitStatus> {
        let quoted = |x: &str| format!("\"{}\"\n", x.replace('\\', "\\\\").replace('"', "\\\"")); let mut a = String::new(); for x in &f.java { a += &quoted(x); } a += "-cp\n"; a += &quoted(&r.cp.iter().map(|p| s(p)).collect::<Vec<_>>().join(":")); a += if r.platform { "tandoor.run.Platform\n" } else { "tandoor.run.JUnit4\n" }; a += &quoted(&if recording.is_some() { "-".into() } else { s(&f.ask) }); put(&f.args, a.as_bytes())?;
        remove(&f.tmp)?;
        fs::create_dir_all(&f.tmp).map_err(err(&f.tmp))?;
        let mut a = format!("out\t{}\nxml\t{}\n{}", s(output), s(&r.xml), f.plan);
        for p in &want.only { a += &format!("only\t{p}\n"); }
        for p in &t.testing.include_tests { a += &format!("includeTest\t{p}\n"); }
        for p in &t.testing.exclude_tests { a += &format!("excludeTest\t{p}\n"); }
        for tag in &t.testing.include_tags { a += &format!("includeTag\t{tag}\n"); }
        for tag in &t.testing.exclude_tags { a += &format!("excludeTag\t{tag}\n"); }
        for cat in &t.testing.include_categories { a += &format!("includeCategory\t{cat}\n"); }
        for cat in &t.testing.exclude_categories { a += &format!("excludeCategory\t{cat}\n"); }
        for c in &r.skip { a += &format!("skip\t{c}\n"); }
        for c in classes { a += &format!("class\t{c}\n"); }
        if recording.is_none() { put(&f.ask, a.as_bytes())?; }
        let mut cmd = Command::new(self.java.join("bin/java"));
        crate::arriving::wait(|_| true)?;
        if let Ok(r) = self.sdk_root() { cmd.env("ANDROID_HOME", r); }
        if let Some(r) = recording {
            if mode != "discover" { cmd.arg(&r.agent); }
        }
        cmd.arg(format!("@{}", f.args.display()));
        if !mode.is_empty() { cmd.arg(mode); }
        let copy = || f.log.try_clone().map_err(|e| format!("the log of the tests: {e}"));
        // The runner ends when this socket does. It can look at a socket without blocking in a read, which would delay its exit.
        let (mut hold, stdin) = std::os::unix::net::UnixStream::pair().map_err(|e| format!("cannot connect to Java: {e}"))?;
        let mut child = cmd.current_dir(&r.dir).stdin(std::os::fd::OwnedFd::from(stdin)).stdout(copy()?).stderr(copy()?)
            .spawn().map_err(|e| format!("cannot start Java: {e}"))?;
        // Only Java may keep the other end, so that a write fails once it is gone.
        drop(cmd);
        if recording.is_some() {
            use std::io::Write;
            let sent = i32::try_from(a.len()).is_ok_and(|len| hold.write_all(&len.to_be_bytes())
                .and_then(|_| hold.write_all(a.as_bytes())).is_ok());
            if !sent {
                drop(hold);
                let _ = child.wait();
                return Err("could not send the Axiom test plan to Java".into());
            }
        }
        let status = child.wait().map_err(|e| e.to_string());
        drop(hold);
        status
    }

    /// One process after another, each with the next classes.
    fn run_in_turn(&self, t: &Module, want: &Want, r: Run, recording: Option<&crate::axiom::Recording>) -> Res<Outcome> {
        let log = r.at.join("test.log"); let at = &r.at;
        let f = Files { java: r.args.clone(), ask: at.join("ask.txt"), args: at.join("java-args.txt"), tmp: at.join("tmp"), plan: String::new(), log: fs::File::create(&log).map_err(err(&log))? };
        let launch = |classes: &[String], output: &Path, mode: &str| self.launch(t, want, &r, &f, recording, classes, output, mode);
        let (platform, batch) = (r.platform, r.batch);
        let classes = if platform && batch > 0 {
            let names = at.join("discovered.txt");
            remove(&names)?;
            if !launch(&r.classes, &names, "discover")?.success() {
                return Err(format!("JUnit discovery failed: {}", fs::read_to_string(&log).unwrap_or_default()));
            }
            let mut names: Vec<_> = fs::read_to_string(&names).map_err(err(&names))?.lines().map(String::from).collect();
            if recording.is_some() && names.pop().as_deref() != Some("complete") {
                return Err("incomplete JUnit discovery during Axiom capture".into());
            }
            names
        } else { r.classes.clone() };
        let mut end = None;
        for group in classes.chunks(if batch == 0 { usize::MAX } else { batch }) {
            let status = launch(group, &r.said, if platform && batch > 0 { "batch" } else { "" })?;
            end = Some(status);
            if !status.success() { break; }
        }
        remove(&f.tmp)?;
        let Some(end) = end else { return Ok(Outcome { module: self.tested(t)?.project_path().to_owned(), cases: vec![], seconds: r.now.elapsed().as_secs_f32(), same: false, xml: r.xml }); };
        let text = fs::read_to_string(&r.said).or_else(|e| if end.success() { Err(e) } else { Ok(String::new()) }).map_err(err(&r.said))?;
        let (mut cases, open) = parse_results(&text);
        let incomplete = recording.is_some() && !complete_capture(&text, classes.len());
        if !end.success() || open.is_some() || incomplete {
            let tail = tail(&log);
            if cases.is_empty() && open.is_none() { return Err(format!("the process for the tests did not start ({end}):\n{tail}")); } cases.push(Case { class: open.unwrap_or_else(|| t.tests.clone().unwrap_or_default()), name: "the process".into(), how: How::Failed, ms: 0, message: format!("the process that ran the tests ended in the middle ({end})"), trace: tail });
        }
        let seconds = r.now.elapsed().as_secs_f32(); self.end_tests(t, want, r, cases, &text, seconds)
    }

    /// Keeps the result if the same tests need not run again with the same input.
    pub(crate) fn end_tests(&self, t: &Module, want: &Want, r: Run, cases: Vec<Case>, text: &str, seconds: f32) -> Res<Outcome> {
        let bad = cases.iter().any(|c| c.how == How::Failed); if !bad && want.only.is_empty() && want.capture.is_none() {
            let mut gives = vec![seconds.to_string()];
            if t.features.paparazzi { gives.push(self.paparazzi_reports(&r.at)?); }
            gives.push(result_stamp(text));
            self.done(&r.step, Rec { key: r.key, gives, ..Default::default() });
        }
        self.worked(&r.step, r.now, r.why); Ok(Outcome { module: self.tested(t)?.project_path().to_owned(), cases, seconds, same: false, xml: r.xml })
    }
    // The rendered images are outputs too. A surviving JUnit result alone does not prove they are intact.
    fn paparazzi_reports(&self, at: &Path) -> Res<String> {
        Ok(hash(self.hashes.tree(&at.join("paparazzi/report"))?.into_iter().flat_map(|(name, sum)| [name, sum.to_hex().to_string()])))
    }
}

/// The last lines of a log, without what Java says about its own options.
pub(crate) fn tail(log: &Path) -> String {
    let t = fs::read_to_string(log).unwrap_or_default(); let l: Vec<&str> = t.lines().filter(|l| !l.starts_with("Picked up ")).collect(); l[l.len().saturating_sub(20)..].join("\n")
}

/// Gradle Test includes and excludes match compiled files, relative to a
/// classes root. A whole ** segment can consume zero or more directories.
pub(crate) fn class_pattern(pattern: &str, path: &str) -> bool {
    fn matches<T>(parts: &[T], values: &[T], star: impl Fn(&T) -> bool, same: impl Fn(&T, &T) -> bool) -> bool {
        let mut ok = vec![false; values.len() + 1];
        ok[0] = true;
        for p in parts {
            if star(p) {
                for i in 0..values.len() { ok[i + 1] |= ok[i]; }
            } else {
                for i in (0..values.len()).rev() { ok[i + 1] = ok[i] && same(p, &values[i]); }
                ok[0] = false;
            }
        }
        ok[values.len()]
    }
    let pattern = pattern.replace('\\', "/");
    let mut parts: Vec<_> = pattern.split('/').filter(|x| !x.is_empty()).collect();
    if pattern.ends_with('/') { parts.push("**"); }
    matches(&parts, &path.split('/').collect::<Vec<_>>(), |p| *p == "**", |p, v| {
        matches(&p.chars().collect::<Vec<_>>(), &v.chars().collect::<Vec<_>>(),
            |c| *c == '*', |c, x| *c == '?' || c == x)
    })
}

fn selected(t: &Module, path: &str) -> bool {
    let include = &t.testing.include_classes;
    (include.is_empty() || include.iter().any(|p| class_pattern(p, path)))
        && !t.testing.exclude_classes.iter().any(|p| class_pattern(p, path))
}

/// Decide before looking for JUnit 4 annotations or returning an old test result.
fn framework(platform: bool, compile: &[String], runtime: &[String]) -> Res<bool> {
    let has = |prefix: &str| runtime.iter().any(|l| l.starts_with(prefix));
    let jupiter = compile.iter().chain(runtime).any(|l| l.starts_with("org.junit.jupiter:") || l.starts_with("org.jetbrains.kotlin:kotlin-test-junit5:"));
    if !platform && !jupiter { return Ok(false); }
    if !has("org.junit.platform:junit-platform-launcher:") { return Err("JUnit 5 requires org.junit.platform:junit-platform-launcher on the test runtime class path".into()); }
    if jupiter && !has("org.junit.jupiter:junit-jupiter-engine:") { return Err("JUnit 5 requires org.junit.jupiter:junit-jupiter-engine on the test runtime class path".into()); }
    if has("junit:junit:") && !has("org.junit.vintage:junit-vintage-engine:") { return Err("running JUnit 4 tests on JUnit Platform requires org.junit.vintage:junit-vintage-engine".into()); }
    Ok(true)
}

fn check_filter_framework(platform: bool, testing: &tandoor_xdl::project::Testing) -> Res<()> {
    if platform && (!testing.include_categories.is_empty() || !testing.exclude_categories.is_empty()) {
        return Err("includeCategories and excludeCategories require JUnit 4 (remove testing.unit.junitPlatform or use includeTags/excludeTags)".into());
    }
    if !platform && (!testing.include_tags.is_empty() || !testing.exclude_tags.is_empty()) {
        return Err("includeTags and excludeTags require JUnit Platform (set testing.unit.junitPlatform true)".into());
    }
    Ok(())
}

/// Megabytes of a heap written as Java takes it, such as `2g`. Java's own unit is a byte.
pub fn megabytes(heap: Option<&str>) -> u32 {
    let h = heap.unwrap_or("512m").trim().to_lowercase(); let (n, unit) = h.split_at(h.find(|c: char| !c.is_ascii_digit()).unwrap_or(h.len())); let n: u64 = n.parse().unwrap_or(512 << 20);
    (match unit { "g" => n << 10, "m" => n, "k" => n >> 10, _ => n >> 20 }).min(1 << 20) as u32
}
// A complete-looking prefix of results.txt can omit whole classes. Bind exports to
// the bytes parsed on success. Older records without a stamp need one fresh run.
fn result_stamp(text: &str) -> String { format!("results:{}", blake3::hash(text.as_bytes())) }

fn verified_results(text: &str, gives: &[String]) -> Option<Vec<Case>> {
    if gives.last() != Some(&result_stamp(text)) { return None; }
    let (cases, open) = parse_results(text);
    (open.is_none() && !cases.is_empty()).then_some(cases)
}

// One class per capturing JVM. A zero exit alone cannot prove that a test
// did not stop the runner early (for example, with System.exit(0)).
fn complete_capture(text: &str, forks: usize) -> bool {
    let (mut finished, mut tests) = (0, 0);
    for line in text.lines() {
        match line.split('\t').next() {
            Some("complete") if line == "complete" && tests > 0 => { finished += 1; tests = 0; }
            Some("begin") if line.split('\t').count() == 2 => (),
            Some("end") if line.split('\t').count() == 3 => (),
            Some("test") if line.split('\t').count() == 7 => tests += 1,
            _ => return false,
        }
    }
    forks > 0 && finished == forks && text.ends_with("complete\n")
}

#[test]
fn capture_requires_complete_forks() {
    let test = "test\tC\tmethod\tpassed\t1\t\t\n";
    let first = format!("begin\tC\n{test}end\tC\t1\ncomplete\n");
    assert!(complete_capture(&first, 1));
    assert!(complete_capture(&format!("{first}{test}complete\n"), 2));
    assert!(!complete_capture(&first, 2));
    assert!(!complete_capture(&format!("{first}{test}"), 2));
    assert!(!complete_capture(&format!("{first}complete\n"), 2));
    assert!(!complete_capture(&format!("{first}corrupt\n{test}complete\n"), 2));
}

/// What the runner wrote, and the class that it was at when it ended too early.
pub(crate) fn parse_results(t: &str) -> (Vec<Case>, Option<String>) {
    let mut cases = vec![]; let mut open = None; let plain = |x: &str| { let mut o = String::new(); let mut c = x.chars(); while let Some(a) = c.next() { if a == '\\' { match c.next() { Some('n') => o.push('\n'), Some('t') => o.push('\t'), Some(b) => o.push(b), None => {} } } else { o.push(a); } } o };
    for l in t.lines() { let p: Vec<String> = l.split('\t').map(plain).collect(); match p.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["begin", c] => open = Some(c.to_string()), ["end", ..] => open = None,
        ["test", class, name, how, ms, message, trace] => cases.push(Case { class: class.into(), name: name.into(), how: match how { "passed" => How::Passed, "skipped" => How::Skipped, _ => How::Failed }, ms: ms.parse().unwrap_or(0), message: message.into(), trace: trace.into() }), _ => {}
    } }
    (cases, open)
}
/// The line of a trace that belongs to the test itself, as `FooTest.kt:31`.
pub fn place(c: &Case) -> Option<String> {
    let top = c.class.split('$').next().unwrap_or(&c.class); c.trace.lines().filter_map(|l| l.trim().strip_prefix("at ")).filter(|l| l.split('(').next().is_some_and(|m| { let m = m.rsplit('/').next().unwrap_or(m); m.starts_with(top) && m[top.len()..].starts_with(['.', '$']) })).find_map(|l| Some(l.rsplit_once('(')?.1.trim_end_matches(')').to_string())).filter(|x| x.contains(':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axiom_requires_the_complete_cached_result() {
        let prefix = "begin\tA\ntest\tA\tx\tpassed\t0\t\t\nend\tA\n";
        let full = format!("{prefix}begin\tB\ntest\tB\ty\tpassed\t0\t\t\nend\tB\n");
        let gives = vec!["0".into(), result_stamp(&full)];
        assert_eq!(verified_results(&full, &gives).unwrap().len(), 2);
        assert!(verified_results(prefix, &gives).is_none());
        assert!(verified_results(&full, &gives[..1]).is_none());
    }
    #[test]
    fn ant_patterns_for_compiled_tests() {
        assert!(class_pattern("**/screenshot/**", "screenshot/Test.class"));
        assert!(class_pattern("**/screenshot/**", "a/b/screenshot/sub/A.class"));
        assert!(!class_pattern("**/screenshot/**", "screenshots/B.class"));
        assert!(class_pattern("ui/*.class", "ui/Thing$Inner.class"));
        assert!(!class_pattern("ui/*.class", "ui/sub/Thing.class"));
        assert!(class_pattern("**/T?st.class", "Test.class"));
        assert!(class_pattern("ui/", "ui/sub/Test.class"));
        assert!(!class_pattern("ui/", "ui2/sub/Test.class"));
    }
    #[test] fn heaps() { assert_eq!([None, Some("2g"), Some("768M"), Some("1048576k"), Some("1073741824")].map(megabytes), [512, 2048, 768, 1024, 1024]); assert!(machine_memory() > 512); }
    #[test] fn finds_the_line_of_a_failure() {
        let c = Case { class: "a.FooTest".into(), name: "x".into(), how: How::Failed, ms: 0, message: String::new(), trace: "java.lang.AssertionError: no\n\tat org.junit.Assert.fail(Assert.java:89)\n\tat a.FooTestOther.x(O.kt:1)\n\tat app//a.FooTest$x$1.invokeSuspend(FooTest.kt:31)\n\tat a.FooTest.x(FooTest.kt:20)".into() };
        assert_eq!(place(&c).as_deref(), Some("FooTest.kt:31"));
    }
    #[test]
    fn never_run_just_the_junit4_half() {
        let jupiter = ["org.junit.jupiter:junit-jupiter-api:5".into()];
        let mut libs = vec!["junit:junit:4".into()];
        assert_eq!(framework(false, &[], &libs), Ok(false));
        assert!(framework(false, &jupiter, &libs).unwrap_err().contains("launcher"));
        libs.push("org.junit.platform:junit-platform-launcher:1".into());
        assert!(framework(true, &jupiter, &libs).unwrap_err().contains("jupiter-engine"));
        libs.push("org.junit.jupiter:junit-jupiter-engine:5".into());
        assert!(framework(true, &jupiter, &libs).unwrap_err().contains("vintage"));
        libs.push("org.junit.vintage:junit-vintage-engine:5".into());
        assert_eq!(framework(false, &jupiter, &libs), Ok(true));
    }
    #[test]
    fn rejects_mismatched_tags_and_categories_for_framework() {
        let mut t = tandoor_xdl::project::Testing::default();
        assert_eq!(check_filter_framework(false, &t), Ok(()));
        assert_eq!(check_filter_framework(true, &t), Ok(()));
        t.include_tags = vec!["fast".into()];
        assert!(check_filter_framework(false, &t).unwrap_err().contains("JUnit Platform"));
        assert_eq!(check_filter_framework(true, &t), Ok(()));
        t.include_tags.clear();
        t.exclude_categories = vec!["com.example.Slow".into()];
        assert!(check_filter_framework(true, &t).unwrap_err().contains("JUnit 4"));
        assert_eq!(check_filter_framework(false, &t), Ok(()));
    }
}
