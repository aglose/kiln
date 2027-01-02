//! Which steps an application needs, and the order they may run in.
use crate::{engine::{hash, Engine, Res}, sched::{self, Limits, Step}};
use tandoor_xdl::project::{Module, ModuleKind};
use std::{collections::{BTreeMap, BTreeSet, HashMap}, path::PathBuf};

pub type Do<'a> = Box<dyn Fn() -> Res + Sync + 'a>;
#[derive(Default)]
pub struct Plan<'a> { pub steps: Vec<Step>, pub run: Vec<Do<'a>>, at: HashMap<String, usize> }
impl<'a> Plan<'a> {
    fn modules(&self) -> BTreeSet<String> {
        self.steps.iter().filter(|s| s.name.starts_with(':')).filter_map(|s| s.name.split_once(' '))
            .map(|(module, _)| module).collect::<BTreeSet<_>>().into_iter().map(String::from).collect()
    }
    pub fn add(&mut self, e: &Engine, name: String, after: impl IntoIterator<Item = String>, guess: f32, memory: u32, run: impl Fn() -> Res + Sync + 'a) {
        // A step that is not in the plan has nothing to wait for, for example the resources of a module without Android.
        let after = after.into_iter().filter_map(|a| self.at.get(&a).copied()).collect(); let cost = e.took(&name).unwrap_or(guess); self.at.insert(name.clone(), self.steps.len()); self.steps.push(Step { name, after, cost, memory, aside: false }); self.run.push(Box::new(run));
    }
}
/// What a build did.
pub struct Built { /// The APK or the bundle.
    pub file: PathBuf, pub modules: BTreeSet<String>, pub planned: usize, /// In the order they started; only those that worked.
    pub ran: Vec<Worked> }
/// What a library build did (one or more JVM JARs / Android AARs).
pub struct LibraryBuilt {
    pub artifacts: Vec<(String, &'static str, PathBuf)>,
    pub modules: BTreeSet<String>, pub planned: usize,
    pub ran: Vec<Worked>,
}
/// What compiling without packaging did. A module that does not compile says nothing about those that do not use it.
pub struct Compiled {
    /// Every module that had steps.
    pub modules: BTreeSet<String>,
    /// Steps that failed, with their messages.
    pub failed: Vec<(String, String)>,
}
pub struct Worked { pub step: String, pub start: f32, pub took: f32, pub why: String }

impl Engine {
    /// The modules a module compiles against, directly or through others, each after those it uses.
    pub fn closure<'a>(&'a self, of: &[&'a Module]) -> Res<Vec<&'a Module>> { self.walk(of, &["compile"]) }
    /// Those, and the modules that generate code for them.
    pub fn needed<'a>(&'a self, of: &[&'a Module]) -> Res<Vec<&'a Module>> { self.walk(of, &["compile", "processors", "apt", "kapt", "binding"]) }
    fn walk<'a>(&'a self, of: &[&'a Module], by: &[&str]) -> Res<Vec<&'a Module>> {
        fn go<'a>(e: &'a Engine, by: &[&str], m: &'a Module, way: &mut Vec<&'a str>, out: &mut Vec<&'a Module>, seen: &mut BTreeSet<&'a str>) -> Res {
            if way.contains(&m.path.as_str()) { return Err(format!("these modules use each other: {} -> {}", way.join(" -> "), m.path)); } if !seen.insert(&m.path) { return Ok(()); }
            way.push(&m.path); for n in by.iter().flat_map(|k| e.libs(k, m)).filter(|n| n.starts_with(':')) { go(e, by, e.module(n)?, way, out, seen)?; } way.pop(); out.push(m); Ok(())
        }
        let (mut out, mut seen) = (vec![], BTreeSet::new()); for m in of { go(self, by, m, &mut vec![], &mut out, &mut seen)?; } Ok(out)
    }
    /// Gets what this machine does not have yet of the files that these applications or tests need. Gives how many and how large.
    pub fn fetch(&self, of: &[&Module], offline: bool) -> Res<(usize, u64)> {
        self.actions.begin(offline)?;
        let id = hash(of.iter().map(|m| &m.path)); if self.complete.lock().unwrap().contains(&id) { return Ok((0, 0)); } let mut roots = vec![]; let mut want: Vec<&str> = vec![];
        let mut whole = vec![]; for app in of { whole.push(*app); whole.extend(self.features(app)?); }
        for app in whole { let (used, libs) = self.parts(app)?; roots.extend(used); roots.push(app); want.extend(libs); for k in ["manifests", "desugaring", "helpers"] { want.extend(self.libs(k, app).iter().map(String::as_str)); } }
        let drawn: Vec<_> = of.iter().filter(|m| m.features.paparazzi && m.tests.is_some()).collect();
        let layoutlib = if drawn.is_empty() { vec![] } else { crate::paparazzi::layoutlib().to_vec() };
        want.extend(layoutlib.iter().map(String::as_str));
        for t in drawn { want.extend(self.libs("paparazzi", self.module(t.tests.as_ref().unwrap())?).iter().map(String::as_str)); }
        for m in self.needed(&roots)? { for k in ["compile", "processors", "apt", "kapt", "binding"] { want.extend(self.libs(k, m).iter().map(String::as_str)); } }
        for t in self.lock.lists.keys().filter_map(|k| k.strip_prefix("tool ")).filter(|t| !crate::lock::for_sources(t)) { want.extend(self.lock.parts(t).map(String::as_str)); }
        let r = crate::solve::fetch(&self.p, &self.lock, want.into_iter().filter(|n| !n.starts_with([':', '.'])), &self.store, offline)?; self.complete.lock().unwrap().insert(id); Ok(r)
    }
    /// Everything up to the class files of these modules, which come after those they use. `manifests`: the modules whose manifest somebody needs.
    pub fn compile_steps<'a>(&'a self, p: &mut Plan<'a>, all: &[&'a Module], manifests: &BTreeSet<&str>) -> Res {
        let n = |m: &str, k: &str| format!("{m} {k}");
        // Keep the snapshot edges as we discover them. Resolving the classpath
        // again to recover these names also walks every project dependency.
        let mut snapshots = vec![vec![]; all.len()];
        if crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed) {
            let mut snaps = BTreeMap::new();
            for (m, edges) in all.iter().zip(&mut snapshots) {
                for jar in self.compiler_class_path(m)?.libs {
                    let step = snaps.entry(jar).or_insert_with_key(|path| {
                        let name = n(&path.to_string_lossy(), "snapshot");
                        let file = path.clone();
                        let index = p.steps.len();
                        p.add(self, name, [], 0.3, 200, move || self.library_snapshot(&file).map(|_| ()));
                        index
                    });
                    edges.push(*step);
                }
            }
        }
        let mut producers = BTreeSet::new();
        for (m, snapshot_edges) in all.iter().copied().zip(snapshots) {
            let a = m.path.as_str();
            let plain = self.plain_kotlin(m);
            let emit = plain && matches!(m.kind, ModuleKind::JvmLibrary | ModuleKind::AndroidLibrary);
            let mut wait = vec![n(a, "generate"), n(a, "resources")];
            let uses: Vec<&String> = self.libs("compile", m).iter().filter(|x| x.starts_with(':')).collect();
            let mut full = vec![];
            for x in &uses {
                wait.extend([n(x, "resources"), n(x, "kotlin")]);
                // Kotlin publishes the ABI before indexing full classes. Keep
                // the full dependency barrier for javac, D8 and packaging.
                if plain && producers.contains(x.as_str()) { full.push(n(x, "javac")); }
                else { wait.push(n(x, "javac")); }
            }
            let mut generators = vec![];
            for s in crate::steps::active(m).filter(|s| s.attach != "apkCheck") {
                let id = format!("{a} step {}", s.name);
                p.add(self, id.clone(), [], 0.1, 640, move || self.declared_step(m, s, &[]));
                generators.push(id);
            }
            p.add(self, n(a, "generate"), generators.clone(), 0.0, 0, move || self.generate(m));
            if m.android.is_some() && m.tests.is_none() && (m.fixtures_of.is_none() || m.fixtures_android_resources()) {
                let mut need = generators;
                if self.data_binding(m).is_some() { p.add(self, n(a, "layouts"), [n(a, "generate")], 0.05, 10, move || self.strip_layouts(m)); need.push(n(a, "layouts")); }
                p.add(self, n(a, "resources"), need, 0.2, 20, move || self.resources(m));
                if manifests.contains(a) { p.add(self, n(a, "manifest"), [], 0.1, 20, move || self.manifest(m)); }
            }
            if m.android.is_some() && !m.is_synthetic() && self.has_generated_assets(m) {
                p.add(self, n(a, "assets"), [], 0.05, 5, move || self.generated_assets(m));
            }
            if self.data_binding(m).is_some() && m.tests.is_some() { p.add(self, n(a, "layouts"), [n(a, "generate")], 0.05, 10, move || self.strip_layouts(m)); }
            let near: Vec<&String> = if self.data_binding(m).is_some() { self.binding_runtime(m).iter().filter(|x| x.starts_with(':')).collect() } else { vec![] };
            if m.features.view_binding.is_some() && !m.is_synthetic() || self.data_binding(m).is_some() { let need: Vec<String> = [n(a, "generate"), n(a, "layouts"), n(a, "resources")].into_iter().chain(near.iter().map(|x| n(x, "resources"))).chain(uses.iter().flat_map(|x| [n(x, "resources"), n(x, "binding")])).collect(); p.add(self, n(a, "binding"), need, 0.05, 5, move || self.binding(m)); wait.push(n(a, "binding")); }
            if m.features.sql_delight.is_some() && !m.is_synthetic() {
                p.add(self, n(a, "sqldelight"), [], 1.0, 450, move || self.sql_delight(m));
                wait.push(n(a, "sqldelight"));
            }
            if m.features.aidl && !m.is_synthetic() { p.add(self, n(a, "aidl"), [], 0.1, 20, move || self.aidl(m)); wait.push(n(a, "aidl")); }
            if m.features.native_code.is_some() && !m.is_synthetic() {
                let need: Vec<String> = uses.iter().filter(|_| m.features.prefab).map(|x| n(x, "prefab")).collect();
                p.add(self, n(a, "native"), need, 5.0, 400, move || self.native(m));
                if !crate::prefab::published(m).is_empty() { p.add(self, n(a, "prefab"), [n(a, "native")], 0.05, 20, move || self.prefab_package(m)); }
            }
            // A module that had these steps and lost them must still clean up; the steps see that by themselves.
            if self.has_ksp(m) { let make = self.libs("processors", m).iter().filter(|x| x.starts_with(':')).flat_map(|x| ["ksp", "kotlin", "javac"].map(|k| n(x, k))); p.add(self, n(a, "ksp"), wait.iter().cloned().chain(make), 1.0, 450, move || self.ksp(m)); wait.push(n(a, "ksp")); }
            if self.has_kapt(m) {
                if self.data_binding(m).is_some() {
                    wait.extend(uses.iter().chain(&near).flat_map(|x| ["resources", "javac"].map(|k| n(x, k))));
                }
                let make = self.libs("kapt", m).iter().filter(|x| x.starts_with(':')).map(|x| n(x, "javac"));
                p.add(self, n(a, "kapt"), wait.iter().cloned().chain(make), 1.0, 450, move || self.kapt(m));
                wait.push(n(a, "kapt"));
            }
            wait.extend(snapshot_edges.into_iter().map(|i| p.steps[i].name.clone()));
            p.add(self, n(a, "kotlin"), wait, 1.0, 450, move || {
                let r = self.kotlin(m, plain, emit);
                if r.is_err() { self.forget_lost(&n(a, "kotlin"), &self.at(a).join("kotlin"))?; }
                r
            });
            let mut javac_wait = vec![n(a, "generate"), n(a, "aidl"), n(a, "ksp"), n(a, "kotlin")];
            javac_wait.extend(full);
            if emit {
                producers.insert(a);
                p.add(self, n(a, "class index"), [n(a, "kotlin")], 0.05, 200, move || self.index_kotlin(m));
                javac_wait.push(n(a, "class index"));
            }
            // The annotation processor of data binding reads what every module below left for it.
            if self.data_binding(m).is_some() { javac_wait.push(n(a, "binding")); javac_wait.extend(uses.iter().chain(&near).flat_map(|x| ["resources", "javac"].map(|k| n(x, k)))); }
            if self.has_apt(m) {
                javac_wait.extend(self.libs("apt", m).iter().filter(|x| x.starts_with(':')).flat_map(|x| ["ksp", "kotlin", "javac"].map(|k| n(x, k))));
            }
            p.add(self, n(a, "javac"), javac_wait, 0.3, 150, move || self.javac(m));
        }
        Ok(())
    }
    /// An error comes with the step that failed; `tandoor` stands for what happens before the first one.
    pub fn build(&self, app: &str, bundle: bool) -> Result<Built, Vec<(String, String)>> { self.build_checked(app, bundle, None) }
    pub fn build_checked(&self, app: &str, bundle: bool, vital: Option<&crate::lint::Vital>) -> Result<Built, Vec<(String, String)>> { self.go(app, bundle, vital).map_err(|e| if e.is_empty() { std::mem::take(&mut *self.failed.lock().unwrap()) } else { vec![("tandoor".into(), e)] }) }
    /// Compiles and packages one or more library modules into deterministic JAR/AAR artifacts.
    pub fn build_libraries(&self, targets: &[&str]) -> Result<LibraryBuilt, Vec<(String, String)>> {
        self.go_libraries(targets).map_err(|e| if e.is_empty() { std::mem::take(&mut *self.failed.lock().unwrap()) } else { vec![("tandoor".into(), e)] })
    }
    /// The class files of these modules and of all that they use, also where some fail. `Err`: nothing could be planned.
    pub fn compile(&self, of: &[&Module]) -> Res<Compiled> {
        let all = self.needed(of)?;
        let from: BTreeSet<&str> = all.iter().flat_map(|m| self.libs("compile", m)).filter(|n| !n.starts_with(':')).map(String::as_str).collect();
        let from: Vec<&str> = from.into_iter().collect();
        tandoor_android::par_map(&from, self.threads, |l| self.library(l).map(|_| ()).map_err(tandoor_android::Error::new)).map_err(|e| e.to_string())?;
        let mut p = Plan::default();
        self.compile_steps(&mut p, &all, &BTreeSet::new())?;
        // No class file depends on native code or on assets, and the first may take minutes.
        let extra = |i: usize| p.steps[i].name.ends_with(" native") || p.steps[i].name.ends_with(" assets");
        let limits = Limits::new(self.threads, self.step_memory());
        let r = sched::run(&p.steps, &limits, true, |i| if extra(i) { Ok(()) } else { (p.run[i])() });
        let moved = self.drop_moved();
        if !moved.is_empty() {
            self.notes.lock().unwrap().insert(format!("changed while the compilers were at work, so the result may be a mix; try again: {}", moved[..moved.len().min(5)].join(", ")));
        }
        self.save()?;
        let failed = match r {
            Ok(_) => vec![],
            Err(sched::Error::Cycle(c)) => return Err(format!("these steps wait for each other: {}", c.join(", "))),
            Err(sched::Error::Failed(f)) => f.into_iter().map(|(i, e)| (p.steps[i].name.clone(), e)).collect(),
        };
        self.tidy();
        Ok(Compiled { modules: p.modules(), failed })
    }
    fn go_libraries(&self, targets: &[&str]) -> Res<LibraryBuilt> {
        if targets.is_empty() { return Err("no library modules to build".into()); }
        let mut mods = vec![];
        for path in targets {
            let m = self.p.module(path).ok_or_else(|| format!("there is no module {path}"))?;
            if !matches!(m.kind, ModuleKind::AndroidLibrary | ModuleKind::JvmLibrary) {
                return Err(format!("{} is not a library module", m.path));
            }
            mods.push(m);
        }
        let all = self.needed(&mods)?;
        let mut from: BTreeSet<&str> = BTreeSet::new();
        for m in &all {
            from.extend(self.libs("compile", m).iter().filter(|n| !n.starts_with(':')).map(String::as_str));
        }
        let from: Vec<&str> = from.into_iter().collect();
        tandoor_android::par_map(&from, self.threads, |l| self.library(l).map(|_| ()).map_err(tandoor_android::Error::new)).map_err(|e| e.to_string())?;

        let mut p = Plan::default();
        let n = |m: &str, k: &str| format!("{m} {k}");
        let manifests: BTreeSet<&str> = mods.iter().filter(|m| m.android.is_some()).map(|m| m.path.as_str()).collect();
        self.compile_steps(&mut p, &all, &manifests)?;
        for m in mods.iter().copied() {
            let a = m.path.as_str();
            let wait = ["generate", "resources", "manifest", "assets", "binding", "native", "prefab", "ksp", "kotlin", "javac"]
                .into_iter().map(|k| n(a, k));
            let kind = if m.kind == ModuleKind::JvmLibrary { "jar" } else { "aar" };
            p.add(self, n(a, kind), wait, 0.2, 50, move || self.pack_library(m));
        }
        let limits = Limits::new(self.threads, self.step_memory());
        let r = sched::run(&p.steps, &limits, false, |i| (p.run[i])());
        let moved = self.drop_moved();
        if !moved.is_empty() {
            self.notes.lock().unwrap().insert(format!("changed while the build was at work, so the result may be a mix; build again: {}", moved[..moved.len().min(5)].join(", ")));
        }
        let saved = self.save();
        let ran = match r {
            Ok(r) => r,
            Err(sched::Error::Cycle(c)) => return Err(format!("these steps wait for each other: {}", c.join(", "))),
            Err(sched::Error::Failed(f)) => {
                *self.failed.lock().unwrap() = f.into_iter().map(|(i, e)| (p.steps[i].name.clone(), e)).collect();
                return Err(String::new());
            }
        };
        saved?;
        self.tidy();
        let worked = self.ran.lock().unwrap();
        let mut ran: Vec<Worked> = ran.iter().filter_map(|r| {
            let step = &p.steps[r.step].name;
            Some(Worked { why: worked.get(step)?.clone(), step: step.clone(), start: r.start.as_secs_f32(), took: r.took.as_secs_f32() })
        }).collect();
        ran.sort_by(|a, b| a.start.total_cmp(&b.start));
        let artifacts = mods.iter().map(|m| {
            let kind = if m.kind == ModuleKind::JvmLibrary { "jar" } else { "aar" };
            (m.project_path().to_owned(), kind, self.library_product(m))
        }).collect();
        Ok(LibraryBuilt { artifacts, modules: if moved.is_empty() { p.modules() } else { BTreeSet::new() }, planned: p.steps.len(), ran })
    }
    /// The plan and its D8 request key, for sharing compatible dex steps across APKs.
    pub(crate) fn apk_plan(&self, app: &str, bundle: bool) -> Res<(Plan<'_>, String)> {
        self.checked_apk_plan(app, bundle, None)
    }

    fn checked_apk_plan<'a>(&'a self, app: &str, bundle: bool, vital: Option<&'a crate::lint::Vital>) -> Res<(Plan<'a>, String)> {
        let app = self.p.module(app).ok_or_else(|| format!("there is no module {app}"))?;
        if !matches!(app.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) { return Err(format!("{} is not an application; only applications can be built so far", app.path)); }
        if bundle && app.kind != ModuleKind::AndroidApplication { return Err(format!("{} is an androidTest module and cannot build an app bundle", app.path)); }
        self.check_features(app, bundle)?; let features = self.features(app)?;
        let (mut used, mut libs) = self.parts(app)?; for f in &features { let (m, l) = self.parts(f)?; used.extend(m); libs.extend(l); }
        let mut roots = used.clone(); roots.push(app); roots.extend(&features);
        if let Some(check) = vital {
            for r in check.extra_roots() { roots.push(self.module(r)?); }
        }
        let all = self.needed(&roots)?; let used: BTreeSet<&str> = used.iter().map(|m| m.path.as_str()).collect();
        let mut from: BTreeSet<&str> = libs.iter().copied().collect(); for m in &all { from.extend(self.libs("compile", m).iter().filter(|n| !n.starts_with(':')).map(String::as_str)); }
        let from: Vec<&str> = from.into_iter().collect(); tandoor_android::par_map(&from, self.threads, |l| self.library(l).map(|_| ()).map_err(tandoor_android::Error::new)).map_err(|e| e.to_string())?;

        let mut p = Plan::default(); let n = |m: &str, k: &str| format!("{m} {k}"); let (small, users) = (self.minified(app)?, self.minified(app)? || !self.debuggable(app));
        let common = std::sync::Arc::new(self.libraries_dex(app)?); for l in &libs {
            let x = self.library(l)?; let l: &str = l; if x.1.as_ref().is_some_and(|a| a.res.is_some()) { p.add(self, n(l, "res"), [], 0.1, 50, move || self.library_resources(l).map(|_| ())); }
            let size = x.0.iter().filter_map(|j| std::fs::metadata(j).ok()).map(|m| m.len()).sum::<u64>() as f32 / 1e6; if !x.0.is_empty() && !small { let c = common.clone(); p.add(self, n(l, "dex"), [], size * 2.5, 100 + (size * 60.0).min(1200.0) as u32, move || self.library_dex(app, l, &c).map(|_| ())); p.steps.last_mut().unwrap().aside = true; }
        }
        if !users { p.add(self, n(&app.path, "fixed dex"), [], 5.0, 400, move || self.fixed_dex(app).map(|_| ())); }
        self.compile_steps(&mut p, &all, &used)?;
        let every = |k: &'static str| -> Vec<String> { all.iter().map(|m| n(&m.path, k)).collect() }; let a = app.path.as_str();
        for f in features.iter().copied() { let own: Vec<String> = self.parts(f)?.0.iter().map(|m| n(&m.path, "manifest")).collect(); p.add(self, n(&f.path, "manifest"), own, 0.3, 50, move || self.manifest(f)); }
        p.add(self, n(a, "manifest"), every("manifest"), 0.5, 50, move || self.manifest(app));
        if self.has_locale_config(app) {
            p.add(self, n(a, "locale config"), every("resources").into_iter().chain(libs.iter().map(|l| n(l, "res"))), 0.1, 20, move || self.locale_config(app));
        }
        p.add(self, n(a, "link"), every("resources").into_iter().chain([n(a, "manifest"), n(a, "locale config")]).chain(libs.iter().map(|l| n(l, "res"))), 1.0, 50, move || self.link(app)); if !small { p.add(self, n(a, "R dex"), [n(a, "link")], 0.5, 200, move || self.r_dex(app, app)); }
        for f in features.iter().copied() {
            let need: Vec<String> = every("resources").into_iter().chain([n(a, "link"), n(&f.path, "manifest")]).chain(self.parts(f)?.1.iter().map(|l| n(l, "res"))).collect();
            p.add(self, n(&f.path, "link"), need.iter().cloned(), 0.5, 50, move || self.link(f)); p.add(self, n(&f.path, "bundle resources"), need, 0.5, 50, move || self.bundle_resources(f));
            if !small { p.add(self, n(&f.path, "R dex"), [n(&f.path, "link")], 0.3, 200, move || self.r_dex(app, f)); }
        }
        if bundle { for (m, _) in self.packs(app)? { p.add(self, n(&m.path, "manifest"), [], 0.1, 20, move || self.pack_resources(app, m)); } }
        if app.features.hilt.is_some() { p.add(self, n(a, "hilt"), every("kotlin").into_iter().chain(every("javac")), 3.0, 600, move || self.hilt(app)); }
        if !small { for m in all.iter().copied().filter(|m| used.contains(m.path.as_str()) || m.path == app.path || m.is_feature()) {
            let mut below = self.closure(&[m])?; below.pop(); p.add(self, n(&m.path, "dex"), [n(&m.path, "kotlin"), n(&m.path, "javac")].into_iter().chain((m.path == app.path).then(|| n(a, "hilt"))), 0.4, 250, move || self.dex(app, m, &below));
        } }
        if let Some(check) = vital {
            // All classes and manifests are compiled in the main plan, without a
            // serial pre-pass blocking library resources or link.
            let lint_after: Vec<String> = all.iter().flat_map(|m| {
                let p = m.path.as_str();
                [n(p, "resources"), n(p, "kotlin"), n(p, "javac"), n(p, "manifest")]
            }).chain(std::iter::once(n(a, "hilt"))).collect();
            let mem = if check.beside_shrink() { 0 } else { self.step_memory() };
            p.add(self, n(a, "vital lint"), lint_after, 50.0, mem, move || check.check(self));
        }
        if users {
            let code: Vec<String> = p.steps.iter().map(|s| s.name.clone()).filter(|s| s.ends_with(" dex") || s.ends_with(" kotlin") || s.ends_with(" javac") || s.ends_with(" hilt")).chain([n(a, "link")]).chain(features.iter().map(|f| n(&f.path, "link"))).collect(); let mut done = vec![n(a, "shrink"), n(a, "one dex")];
            let lint_gate = vital.filter(|check| !check.beside_shrink()).map(|_| n(a, "vital lint"));
            for f in features.iter().copied() {
                if small { p.add(self, n(&f.path, "java files"), code.clone(), 0.3, 100, move || self.java_files(f)); } else { p.add(self, n(&f.path, "one dex"), code.clone(), 1.0, 500, move || self.one_feature_dex(app, f)); done.push(n(&f.path, "one dex")); }
            }
            if small {
                p.add(self, n(a, "java files"), code.clone(), 0.5, 100, move || self.java_files(app)); p.add(self, n(a, "profile rules"), code.clone(), 2.0, 300, move || self.whole_profile(app));
                if self.compose_mapping_enabled(app) {
                    // Scan pre-R8 classes in parallel with profile expansion and java files.
                    p.add(self, n(a, "compose groups"), code.clone(), 1.0, 300, move || self.compose_groups(app));
                }
                // Reserve the entire compiler heap for R8. Lint has a JVM of its own.
                p.add(self, n(a, "shrink"), code.into_iter().chain([n(a, "java files"), n(a, "profile rules")]).chain(lint_gate).chain(features.iter().map(|f| n(&f.path, "java files"))), 40.0, self.step_memory(), move || self.shrink(app));
            } else { p.add(self, n(a, "one dex"), code.into_iter().chain(lint_gate), 3.0, 800, move || self.one_dex(app)); }
            p.add(self, n(a, "library dex"), done.clone(), 3.0, 600, move || self.used_desugaring(app)); if !bundle { p.add(self, n(a, "small resources"), done.into_iter().chain([n(a, "link")]), 1.0, 50, move || self.small_resources(app)); }
            if small && self.compose_mapping_enabled(app) {
                p.add(self, n(a, "compose mapping"), [n(a, "library dex"), n(a, "compose groups")], 0.05, 50, move || self.compose_mapping(app));
            }
            if !self.debuggable(app) { p.add(self, n(a, "profile"), [n(a, "library dex")], 1.0, 300, move || self.profile(app)); }
        }
        if bundle && !self.shrinks(app)? { p.add(self, n(a, "bundle resources"), every("resources").into_iter().chain([n(a, "manifest"), n(a, "locale config")]).chain(libs.iter().map(|l| n(l, "res"))), 1.0, 50, move || self.bundle_resources(app)); }
        let before: Vec<String> = p.steps.iter().map(|s| s.name.clone()).collect(); p.add(self, n(a, if bundle { "bundle" } else { "apk" }), before, 0.5, 100, move || self.pack(app, bundle));
        if !bundle {
            for s in crate::steps::active(app).filter(|s| s.attach == "apkCheck") {
                p.add(self, format!("{a} step {}", s.name), [n(a, "apk")], 0.1, 640, move || {
                    let apks: Vec<_> = self.apk_outputs(app)?.into_iter().map(|o| o.path).collect();
                    self.declared_step(app, s, &apks)
                });
            }
        }

        Ok((p, common.1.clone()))
    }

    fn go(&self, app: &str, bundle: bool, vital: Option<&crate::lint::Vital>) -> Res<Built> {
        let (p, _) = self.checked_apk_plan(app, bundle, vital)?;
        let app = self.module(app)?;
        let shrink = p.steps.iter().any(|s| s.name.split_once(' ').is_some_and(|(_, task)| task == "shrink"));
        if shrink && vital.is_none() { self.plan_compiler(&p); }
        if shrink || (!bundle && vital.is_none() && self.v.build_type == "debug" && self.debuggable(app)) {
            self.plan_shared_compiler(&p, shrink);
        }
        let limits = Limits::new(self.threads, self.step_memory()); let r = sched::run(&p.steps, &limits, false, |i| (p.run[i])());
        self.finish_compiler_plan(); // Also on failure or when shrink was restored.
        let moved = self.drop_moved(); if !moved.is_empty() { self.notes.lock().unwrap().insert(format!("changed while the build was at work, so the result may be a mix; build again: {}", moved[..moved.len().min(5)].join(", "))); } let saved = self.save();
        let ran = match r { Ok(r) => r, Err(sched::Error::Cycle(c)) => return Err(format!("these steps wait for each other: {}", c.join(", "))), Err(sched::Error::Failed(f)) => { *self.failed.lock().unwrap() = f.into_iter().map(|(i, e)| (p.steps[i].name.clone(), e)).collect(); return Err(String::new()) } }; saved?; self.tidy();
        let worked = self.ran.lock().unwrap(); let mut ran: Vec<Worked> = ran.iter().filter_map(|r| { let step = &p.steps[r.step].name; Some(Worked { why: worked.get(step)?.clone(), step: step.clone(), start: r.start.as_secs_f32(), took: r.took.as_secs_f32() }) }).collect(); ran.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(Built { file: self.product(app, bundle), modules: if moved.is_empty() { p.modules() } else { BTreeSet::new() }, planned: p.steps.len(), ran })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tandoor_xdl::project::Variant;

    #[test]
    fn vital_lint_waits_for_hilt_in_checked_apk_plan() {
        let root = std::env::temp_dir().join(crate::files::unique());
        crate::files::write(&root.join("tandoor.xdl"), b"project { name \"demo\", tools { kotlin \"2.5.0\", androidBuildTools \"36.0.0\", androidBuilder \"9.5.3\" } }\n").unwrap();
        crate::files::write(&root.join("local.properties"), format!("sdk.dir={}\n", root.display()).as_bytes()).unwrap();
        crate::files::write(&root.join("platforms/android-36/android.jar"), b"test boot jar").unwrap();
        crate::files::write(&root.join("store/files/test/d8.jar"), b"test tool").unwrap();
        crate::files::write(&root.join("app/tandoor.xdl"), b"androidApplication { namespace \"demo.app\", applicationId \"demo.app\", compileSdk 36, minSdk 24, targetSdk 36, hilt {}, buildTypes { put [\"release\": { debuggable false, minify true }] } }\n").unwrap();
        let project = tandoor_xdl::load(&root, &[]).unwrap();
        let mut lock = crate::lock::Lock::default();
        lock.lists.insert("tool d8".into(), vec!["d8".into()]);
        lock.libraries.insert("d8".into(), vec![crate::lock::Entry {
            file: "d8.jar".into(), sum: "test".into(), from: String::new(), at: None,
        }]);
        let mut store = crate::files::Store::open();
        store.dir = root.join("store");
        let variant = Variant { name: "release".into(), flavors: vec![], build_type: "release".into() };
        let engine = Engine::open_in(project, lock, variant, ":app", Arc::new(store), root.join("out")).unwrap();
        for beside in [false, true] {
            let vital = crate::lint::Vital::for_test(":app", beside);
            let (plan, _) = engine.checked_apk_plan(":app", false, Some(&vital)).unwrap();
            let hilt_idx = plan.steps.iter().position(|s| s.name == ":app hilt").expect(":app hilt step");
            let lint = plan.steps.iter().find(|s| s.name == ":app vital lint").expect(":app vital lint step");
            assert!(lint.after.contains(&hilt_idx), "beside={beside}: :app vital lint must wait for :app hilt");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
