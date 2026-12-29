//! Finds the libraries of an application by itself and writes `tandoor.lock`: what `tandoor import` takes over from Gradle, without Gradle.
//!
//! The dependencies come from the build files; what the plugins of Android and Kotlin add to them for themselves is added here in the same places, because the order of a class path depends on it.
use crate::{compile::variant_of, engine::Res, files::Store, lock::{agent, Entry, Lock}};
use tandoor_resolve::{choose::{Request, Use}, graph::{Graph, Item, Rules, Source}, metadata::ComponentRule, model::{Component, Dep, Files, Id, Named, Text, Variant as Side, Want, CATEGORY, PROJECT, USAGE}, net::{self, Net}, repos::{Repo, Repos, CENTRAL, GOOGLE, PLUGINS}, version::Ask};
use tandoor_xdl::project::{Access, Address, Bucket, Dependency, Module, ModuleKind, On, Project, Scope, Variant};
use std::{collections::{BTreeMap, BTreeSet, HashMap, HashSet}, path::PathBuf, sync::{Arc, Mutex}};

/// The modules of the project, on top of what the repositories have.
struct With<'a> { repos: &'a Repos, projects: HashMap<Text, Arc<Component>> }
impl Source for With<'_> {
    fn component(&self, id: &Id, v: &str) -> Result<Arc<Component>, String> { if &*id.0 == PROJECT { self.projects.get(&id.1).cloned().ok_or_else(|| "there is no such module".into()) } else { self.repos.component(id, v) } }
    fn has(&self, id: &Id, v: &str) -> Result<bool, String> { if &*id.0 == PROJECT { Ok(self.projects.contains_key(&id.1)) } else { self.repos.has(id, v) } }
    fn newest(&self, id: &Id, ask: &Ask, refused: &dyn Fn(&str) -> bool) -> Result<String, String> { self.repos.newest(id, ask, refused) }
    fn ahead(&self, l: &[(Id, Text)]) { self.repos.ahead(l) }
}

/// The dependencies of some buckets in Gradle's order: by the name of the configuration, in each first what it brings in, then what it only says about versions.
fn deps(p: &Project, m: &Module, v: &Variant, scope: Scope, buckets: &[Bucket], more: impl IntoIterator<Item = (String, Dep)>) -> Vec<Dep> {
    let mut by: BTreeMap<String, (Vec<Dep>, Vec<Dep>)> = BTreeMap::new();
    // Android test compile inherits main configurations. Gradle sorts the
    // combined set by configuration name, including variant-specific additions.
    let main = (scope == Scope::Device && buckets == COMPILE).then(|| m.dependencies_in(Scope::Main, v));
    for d in m.dependencies_in(scope, v).chain(main.into_iter().flatten()).filter(|d| buckets.contains(&d.bucket)) {
        // Metro's plugin adds its library to the variant, not to all of them.
        let to = if d.via == Some("metro") && m.android.is_some() { format!("{}{}Implementation", v.name, if m.fixtures_of.is_some() { "TestFixtures" } else { "" }) } else { d.configuration() };
        let slot = by.entry(to).or_default(); let exclude: Vec<Id> = d.exclude.iter().map(|(g, n)| (g.as_str().into(), n.as_deref().unwrap_or("*").into())).collect();
        match &d.on {
            On::Module(n) => {
                let target = if d.test_fixtures { format!("{n}@testFixtures") } else { n.clone() };
                slot.0.push(Dep { group: PROJECT.into(), name: target.as_str().into(), version: Want::of("local"), exclude, alone: !d.transitive, ..Default::default() });
            }
            On::Library(l) | On::Platform(l) => {
                let bom = matches!(d.on, On::Platform(_)); let version = l.version.as_deref().unwrap_or(""); let version = match version.strip_suffix("!!") { Some(s) => Want { strictly: s.into(), requires: s.into(), ..Default::default() }, None => Want::of(version) };
                // Kotlin's plugin gives its own libraries its version when nobody names one.
                if l.version.is_none() && l.group == "org.jetbrains.kotlin" && !bom { slot.1.push(Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version: Want::of(&p.kotlin_version), constraint: true, ..Default::default() }); }
                // KMP device tests inherit commonTest independently of the
                // host framework. AndroidJUnitRunner needs the JUnit 4 adapter.
                let device = scope == Scope::Device && d.scope == Scope::Device
                    && m.kotlin.kmp.as_ref().is_some_and(|k| k.device_test)
                    && m.testing.runner.as_deref() == Some("androidx.test.runner.AndroidJUnitRunner");
                let host = m.tests.is_some() && !m.testing.kotlin_test_without_framework
                    && (m.android.is_none() || m.kotlin.kmp.is_some());
                if (device || host) && l.group == "org.jetbrains.kotlin" && l.name == "kotlin-test" {
                    let part = if !device && m.dependencies.iter().any(|d| matches!(&d.on, On::Library(l) if l.group == "org.junit.jupiter")) { "junit5" } else { "junit" };
                    slot.0.push(Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version: version.clone(), capabilities: vec![(l.group.as_str().into(), format!("kotlin-test-framework-{part}").as_str().into())], ..Default::default() });
                }
                let files = d.artifact.iter().map(|a| Named {
                    name: l.name.as_str().into(), kind: a.extension.as_str().into(), extension: a.extension.as_str().into(),
                    classifier: a.classifier.as_deref().map(Into::into),
                }).collect();
                let capabilities = if d.test_fixtures { vec![(l.group.as_str().into(), format!("{}-test-fixtures", l.name).as_str().into())] } else { vec![] };
                slot.0.push(Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version, files, capabilities, endorse: bom, attributes: if bom { vec![(CATEGORY.into(), "platform".into())] } else { vec![] }, exclude, alone: !d.transitive, ..Default::default() });
            }
            On::File(_) => {}
        }
    }
    if m.tests.is_some() && buckets.contains(&Bucket::Implementation) {
        for (key, value) in &m.testing.jvm_environments {
            let (group, name) = key.split_once(':').expect("validated group:name");
            by.entry("testImplementation".into()).or_default().1.push(Dep {
                group: group.into(), name: name.into(), constraint: true,
                attributes: vec![(tandoor_resolve::model::ENVIRONMENT.into(), value.as_str().into())], ..Default::default()
            });
        }
    }
    for (c, d) in more { by.entry(c).or_default().0.push(d); } by.into_values().flat_map(|(a, b)| a.into_iter().chain(b)).collect()
}
fn side(name: &str, usage: &str, deps: Vec<Dep>) -> Side { let own = !usage.is_empty(); Side { name: name.into(), attributes: if own { vec![(USAGE.into(), usage.into())] } else { vec![] }, capabilities: vec![], deps, files: if own { Files::Listed(vec![("module.jar".into(), "module.jar".into(), None)]) } else { Files::None }, elsewhere: false, exclude: vec![] } }
fn parcelize_in(p: &Project, m: &Module, v: &Variant, part: &str, kind: &str) -> Option<(String, Dep)> {
    m.features.parcelize.then(|| (
        format!("{}{part}{kind}Classpath", v.name),
        Dep { group: "org.jetbrains.kotlin".into(), name: "kotlin-parcelize-runtime".into(), version: Want::of(&p.kotlin_version), ..Default::default() },
    ))
}
/// Metro adds its runtime to each Android variant's Implementation configuration,
/// including UnitTest and AndroidTest variants.
fn metro_in(m: &Module, v: &Variant, part: &str) -> Option<(String, Dep)> {
    if m.android.is_none() { return None; }
    let d = m.dependencies_in(Scope::Main, v).find(|d| d.via == Some("metro"))?;
    let On::Library(l) = &d.on else { return None };
    Some((
        format!("{}{part}Implementation", v.name),
        Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version: Want::of(l.version.as_deref().unwrap_or("")), ..Default::default() },
    ))
}
fn library_device_deps(p: &Project, m: &Module, v: &Variant, buckets: &[Bucket], label: &str) -> Vec<Dep> {
    let lib_dep = (format!("{}AndroidTest{label}Classpath", v.name), Dep { group: PROJECT.into(), name: m.path.as_str().into(), version: Want::of("local"), ..Default::default() });
    let fixtures = p.module(&format!("{}@testFixtures", m.path)).map(|tf| (
        lib_dep.0.clone(), Dep { group: PROJECT.into(), name: tf.path.as_str().into(), version: Want::of("local"), ..Default::default() },
    ));
    let extra = fixtures.into_iter().chain([lib_dep])
        .chain(metro_in(m, v, "AndroidTest"))
        .chain(parcelize_in(p, m, v, "AndroidTest", label));
    deps(p, m, v, Scope::Device, buckets, extra)
}
const COMPILE: &[Bucket] = &[Bucket::Api, Bucket::Implementation, Bucket::CompileOnly, Bucket::CompileOnlyApi];
const RUNTIME: &[Bucket] = &[Bucket::Api, Bucket::Implementation, Bucket::RuntimeOnly];
/// Files a module names itself, as they stand in `tandoor.lock`.
fn own_in<'a>(m: &'a Module, v: &'a Variant, scope: Scope, buckets: &'a [Bucket]) -> impl Iterator<Item = String> + 'a {
    m.dependencies_in(scope, v).filter(|d| buckets.contains(&d.bucket)).filter_map(|d| if let On::File(f) = &d.on { Some(if m.dir.is_empty() { format!("./{f}") } else { format!("./{}/{f}", m.dir) }) } else { None })
}
fn own<'a>(m: &'a Module, v: &'a Variant, buckets: &'a [Bucket]) -> impl Iterator<Item = String> + 'a { own_in(m, v, Scope::Main, buckets) }

pub fn repos(p: &Project) -> Vec<Repo> {
    if p.repositories.is_empty() { return vec![Repo::new("google", GOOGLE), Repo::new("mavenCentral", CENTRAL)]; }
    let alone: Vec<&String> = p.repositories.iter().filter(|r| r.exclusive).flat_map(|r| &r.only).collect();
    p.repositories.iter().map(|r| {
        let new = match &r.at { Address::Google => Repo::new("google", GOOGLE), Address::MavenCentral => Repo::new("mavenCentral", CENTRAL), Address::GradlePluginPortal => Repo::new("gradlePluginPortal", PLUGINS), Address::Url(u) => { let r = Repo::new("", u); Repo { name: r.url.clone(), ..r } } };
        Repo { module_directory: r.module_directory.clone(), only: r.only.clone(), not: r.except.iter().chain(alone.iter().copied().filter(|o| !r.exclusive || !r.only.contains(o))).cloned().collect(), ..new }
    }).collect()
}
/// The connection with the logins that the build files name. They are looked up only now, and never written anywhere.
fn net(p: &Project, offline: bool) -> Res<Net> {
    let mut l = vec![]; if offline { return Ok(Net::new(true, l)); }
    for (r, x) in p.repositories.iter().zip(repos(p)) {
        let header = match &r.access { None => continue, Some(Access::Login { user, password }) => ("Authorization".to_string(), format!("Basic {}", net::base64(format!("{}:{}", p.outside.text(user)?, p.outside.text(password)?).as_bytes()))), Some(Access::Token { header, before, token }) => (header.clone(), format!("{before}{}", p.outside.text(token)?)) };
        if x.url.starts_with("http://") { return Err(format!("{}: Tandoor does not send a login over http, where everybody on the way can read it: use https", x.url)); } l.push(net::Access { under: x.url, header });
    }
    Ok(Net::new(false, l))
}
pub fn open(p: &Project, store: &Store, offline: bool) -> Res<Repos> {
    let mut r = Repos::new(repos(p), net(p, offline)?, &store.dir.join("metadata"), Some(store.gradle.clone()), HashMap::new());
    r.metadata = component_rules(p); Ok(r)
}
fn library(l: &tandoor_xdl::catalog::Library) -> Dep {
    let version = l.version.as_deref().unwrap_or("");
    let version = match version.strip_suffix("!!") { Some(s) => Want { strictly: s.into(), requires: s.into(), ..Default::default() }, None => Want::of(version) };
    Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version, ..Default::default() }
}
/// What the project says about libraries whose metadata is wrong. Like Gradle's own rules they count wherever a library is used, also for the tools.
fn component_rules(p: &Project) -> Vec<ComponentRule> {
    p.metadata_rules.iter().map(|r| ComponentRule {
        module: r.module.clone(), variants: r.variants.clone(), add: r.add.iter().map(library).collect(), remove: r.remove.clone(),
        capabilities: r.capabilities.iter().map(|(g, n)| (g.as_str().into(), n.as_str().into())).collect(),
    }).collect()
}
/// For each name in `alignGroup` the libraries that have one version.
fn aligned(p: &Project) -> Vec<Vec<String>> {
    let mut by: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for r in &p.metadata_rules { if let Some(n) = &r.align { by.entry(n).or_default().push(r.module.clone()); } }
    by.into_values().collect()
}
/// Tool class paths resolved separately from application dependencies, with the module that asks first.
fn independent_tools(p: &Project) -> BTreeMap<String, (&Module, Vec<Dep>)> {
    let mut all = BTreeMap::new();
    let own = |group: &str, name: &str, version: &str| Dep { group: group.into(), name: name.into(), version: Want::of(version), ..Default::default() };
    for m in &p.modules {
        for dep in m.features.compiler_plugins.iter().filter_map(|p| p.dep.as_ref()) {
            all.entry(crate::lock::compiler_plugin(dep)).or_insert_with(|| (m, vec![library(dep)]));
        }
        if let Some(k) = &m.features.ktlint {
            all.entry(crate::lock::ktlint(k)).or_insert_with(|| (m, std::iter::once(own(KTLINT, "ktlint-cli", &k.version)).chain(k.rule_sets.iter().map(library)).collect()));
        }
        if let Some(d) = &m.features.detekt {
            all.entry(crate::lock::detekt(d)).or_insert_with(|| (m, vec![own("io.gitlab.arturbosch.detekt", "detekt-cli", &d.version)]));
            if let Some(key) = crate::lock::detekt_plugins(d) { all.entry(key).or_insert_with(|| (m, d.plugins.iter().map(library).collect())); }
            if let Some(key) = crate::lock::detekt_classpath(d) { all.entry(key).or_insert_with(|| (m, d.classpath.iter().map(library).collect())); }
        }
    }
    all
}
const KTLINT: &str = "com.pinterest.ktlint";
/// Rules that need a newer ktlint would silently bring it along. Then something else would run than the build files say.
fn check_ktlint(m: &Module, items: &[Item]) -> Res {
    let Some(k) = &m.features.ktlint else { return Ok(()) };
    match items.iter().find(|i| &*i.id.0 == KTLINT && *i.version != *k.version) {
        Some(i) => Err(format!("{}: the rule sets need ktlint {}, and `ktlint` asks for {}. Use that version, or rule sets made for {}", m.path, i.version, k.version, k.version)),
        None => Ok(()),
    }
}

/// One class path that is wanted. Tests are a part of their module: for Gradle both are the same component, and the order depends on that.
struct Job<'a> { key: String, m: &'a Module, request: Request, root: Side, app: usize, first: Vec<String>, manifests: Option<String>, on: Vec<&'a Dependency> }

/// Follow the selected edges, after substitutions, exclusions and version selection.
/// Projects and Gradle module metadata distinguish API exports from implementation
/// dependencies. A Maven POM's compile scope makes no such distinction. Keep a
/// fileless component transparent so an artifact reached by a redirect stays visible.
fn strict_compile<'a>(items: &'a [Item], artifact: impl Fn(&'a Item) -> Option<&'a str>) -> Res<HashSet<String>> {
    let root = items.iter().position(|i| i.root).ok_or("strictDeps requires a resolved compile graph")?;
    let mut todo = items[root].deps.clone();
    let mut seen = HashSet::new();
    let mut keep = HashSet::new();
    while let Some(index) = todo.pop() {
        if !seen.insert(index) { continue; }
        let item = &items[index];
        if &*item.id.0 == PROJECT {
            keep.insert(item.id.1.to_string());
        } else if let Some(name) = artifact(item) {
            keep.insert(name.to_string());
            let side = &item.component.variants[item.variant];
            if !matches!(side.files, Files::Listed(_)) || side.get(USAGE).map(|u| &**u) != Some("java-api") {
                continue;
            }
        }
        todo.extend(&item.deps);
    }
    Ok(keep)
}

/// `apps` are applications with the names of their variants.
pub fn solve(p: &Project, apps: &BTreeSet<(String, String)>, devices: &BTreeSet<(String, String)>, repos: &Repos, store: &Store, threads: usize) -> Res<Lock> {
    let mut l = Lock::default(); let mut worlds: Vec<HashMap<Text, Arc<Component>>> = vec![]; let mut jobs: Vec<Job> = vec![]; let mut seen: HashSet<String> = HashSet::new(); let mut own_files: Vec<HashMap<String, Vec<String>>> = vec![];
    let mut test_jobs = vec![];
    let mut helper_checks: Vec<(String, String)> = vec![];
    let mut app_runtimes: HashMap<(String, String), usize> = HashMap::new();
    let mut standalone_targets: HashMap<(String, String), (String, String)> = HashMap::new();
    let mut all_apps = apps.clone();
    for (path, name) in devices {
        let m = p.module(path).ok_or_else(|| format!("there is no module {path}"))?;
        let v = m.variants().into_iter().find(|v| v.name == *name).ok_or_else(|| format!("{path} has no variant {name}"))?;
        match m.kind {
            ModuleKind::AndroidApplication => { all_apps.insert((path.clone(), name.clone())); }
            ModuleKind::AndroidTest => {
                let tested = m.android.as_ref().and_then(|a| a.tested_app.as_deref())
                    .ok_or_else(|| format!("{path}: androidTest module needs `app`"))?;
                let target = p.module(tested).ok_or_else(|| format!("{path}: tested app {tested} does not exist"))?;
                if target.kind != ModuleKind::AndroidApplication {
                    return Err(format!("{path}: tested app {tested} must be an androidApplication"));
                }
                let tv = crate::instrument::select_variant(p, path, &v, target)?;
                if !m.android.as_ref().is_some_and(|a| a.self_instrumenting) {
                    standalone_targets.insert((path.clone(), name.clone()), (tested.into(), tv.name.clone()));
                }
                all_apps.insert((tested.into(), tv.name));
            }
            ModuleKind::AndroidLibrary => {}
            ModuleKind::JvmLibrary => return Err(format!("{path}: device tests need an Android module")),
        }
        for helper in &m.testing.helpers {
            if let On::Module(h) = helper {
                let hm = p.module(h).ok_or_else(|| format!("{path}: unknown device helper module {h}"))?;
                if hm.kind != ModuleKind::AndroidApplication {
                    return Err(format!("{path}: device helper module {h} must be an androidApplication"));
                }
                let hv = crate::instrument::select_variant(p, path, &v, hm)?;
                all_apps.insert((h.clone(), hv.name));
            }
        }
    }
    let mut roots: Vec<(String, String)> = all_apps.iter().cloned().collect();
    for (path, name) in devices {
        if !all_apps.contains(&(path.clone(), name.clone())) {
            roots.push((path.clone(), name.clone()));
        }
    }
    let helper_deps = |m: &Module| -> Vec<Dep> {
        m.testing.helpers.iter().filter_map(|h| match h {
            On::Library(l) => {
                let version = l.version.as_deref().unwrap_or("");
                let version = match version.strip_suffix("!!") {
                    Some(s) => Want { strictly: s.into(), requires: s.into(), ..Default::default() },
                    None => Want::of(version),
                };
                Some(Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version, ..Default::default() })
            }
            _ => None,
        }).collect()
    };
    let no_apps = self::apps(p).is_empty();
    // Lock all declared KMP targets together, including test dependencies.
    // This keeps switching targets possible in a disconnected build.
    for m in p.modules.iter().filter(|m| m.kotlin.kmp.is_some() && !m.is_synthetic() && m.konan().is_none()) {
        if !roots.iter().any(|(path,_)| path == &m.path) {
            let v = m.variants().into_iter().next().unwrap();
            roots.push((m.path.clone(), v.name));
        }
    }
    for (path, name) in &roots {
        if p.module(path).is_some_and(|m| m.konan().is_some()) { continue; }
        let app = p.module(path).ok_or_else(|| format!("there is no module {path}"))?; let v = app.variants().into_iter().find(|v| v.name == *name).ok_or_else(|| format!("{path} has no variant {name}"))?;
        // Everything the target is made of, and what those modules only compile against.
        let device = devices.contains(&(path.clone(), name.clone()));
        let is_root = app.kotlin.kmp.is_some() || all_apps.contains(&(path.clone(), name.clone()));
        let mut todo: Vec<&Module> = if app.kind == ModuleKind::AndroidApplication {
            p.modules.iter().filter(|m| m.is_synthetic()).chain([app]).collect()
        } else { vec![app] };
        // A substitution can also be selected through a transitive Maven
        // dependency. Its project must be available before graph resolution.
        for (_, target) in &p.replace {
            if let On::Module(n) = target { todo.push(p.module(n).ok_or_else(|| format!("unknown replacement module {n}"))?); }
        }
        let mut used: BTreeMap<&str, (&Module, Variant)> = BTreeMap::new();
        if device && matches!(app.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidLibrary) {
            if app.kind == ModuleKind::AndroidLibrary {
                todo.extend(p.module(&format!("{path}@testFixtures")));
            }
            for d in app.dependencies_in(Scope::Device, &v) {
                if let On::Module(n) = &d.on {
                    let target = if d.test_fixtures { format!("{n}@testFixtures") } else { n.clone() };
                    todo.push(p.module(&target).ok_or_else(|| format!("no device test dependency {target}"))?);
                }
            }
        }
        // Dynamic features belong to the application, although it does not depend on them.
        for n in app.android.iter().flat_map(|a| &a.dynamic_features) { todo.push(p.module(n).ok_or_else(|| format!("{path}: there is no dynamic feature {n}"))?); }
        while let Some(m) = todo.pop() {
            if used.contains_key(m.path.as_str()) { continue; } let own = variant_of(p, path, &v, m);
            for n in m.lint.checks.iter().filter_map(|c| if let On::Module(n) = c { Some(n) } else { None }).chain(&m.lint.publish) {
                todo.push(p.module(n).ok_or_else(|| format!("{}: unknown lint module {n}", m.path))?);
            }
            for d in m.dependencies_in(Scope::Main, &own) {
                if let On::Module(n) = &d.on {
                    let target = if d.test_fixtures { format!("{n}@testFixtures") } else { n.clone() };
                    todo.push(p.module(&target).ok_or_else(|| format!("{}:{}: there is no module {target}", d.from.file, d.from.line))?);
                }
            }
            for (_, target) in &m.replace {
                if let On::Module(n) = target { todo.push(p.module(n).ok_or_else(|| format!("unknown replacement module {n}"))?); }
            }
            todo.extend(m.owner().and_then(|t| p.module(t)));
            if let Some(t) = &m.tests { todo.extend(p.module(&format!("{t}@testFixtures"))); }
            if (no_apps || m.kotlin.kmp.is_some()) && is_root && !m.is_synthetic() {
                todo.extend(p.module(&format!("{}@test", m.path)));
                todo.extend(p.module(&format!("{}@testFixtures", m.path)));
            }
            used.insert(&m.path, (m, own));
        }
        // An application that is measured carries the agent with it.
        let measured = |m: &Module, v: &Variant| agent(m, &v.build_type).filter(|_| m.kind == ModuleKind::AndroidApplication && !m.is_synthetic()).map(|x| (format!("{}RuntimeClasspath", v.name), Dep { group: "org.jacoco".into(), name: "org.jacoco.agent".into(), version: Want::of(&x), force: true, files: vec![Named { name: "org.jacoco.agent".into(), extension: "jar".into(), kind: "jar".into(), classifier: Some("runtime".into()) }], ..Default::default() }));
        // Kotlin's plugin adds this to the class paths themselves. What a module has for others at run time is made of its class path for running, that for compiling is not.
        let parcelize = |m: &Module, v: &Variant, kind: &str| {
            parcelize_in(p, m, v, if m.tests.is_some() { "UnitTest" } else if m.fixtures_of.is_some() { "TestFixtures" } else { "" }, kind)
        };
        let own_for_fixtures = |m: &Module| m.fixtures_of.as_ref().map(|t| ("testFixturesApi".to_string(), Dep { group: PROJECT.into(), name: t.as_str().into(), version: Want::of("local"), ..Default::default() }));
        let w = worlds.len(); worlds.push(used.iter().map(|(n, (m, v))| (Text::from(*n), Arc::new(Component { from: usize::MAX, variants: vec![side("api", "java-api", deps(p, m, v, Scope::Main, &[Bucket::Api, Bucket::CompileOnlyApi], own_for_fixtures(m))), side("runtime", "java-runtime", deps(p, m, v, Scope::Main, RUNTIME, own_for_fixtures(m).into_iter().chain(measured(m, v)).chain(parcelize(m, v, "Runtime"))))] }))).collect());
        own_files.push(used.iter().map(|(n, (m, v))| (n.to_string(), own(m, v, RUNTIME).collect::<Vec<_>>())).filter(|x| !x.1.is_empty()).collect());
        for (m, v) in used.values() {
            let id = |k: &str| crate::lock::key(k, &m.path, &v.name); let m: &Module = m; let on = |b: &[Bucket]| m.dependencies.iter().filter(|d| (d.scope == Scope::Main || m.is_synthetic()) && b.contains(&d.bucket)).collect::<Vec<_>>();
            let request = |u: Use| match &m.android { None => Request::jvm(u, m.java as u32), Some(a) => { let mut f: Vec<(String, String)> = a.dimensions().iter().zip(&v.flavors).map(|(d, f)| (d.to_string(), f.clone())).collect(); f.sort();
                let mut request = Request::android(u, &v.build_type, &f);
                // AGP's KMP Android target has no BuildTypeAttr. The consuming
                // Android application still requests its own debug/release variant.
                if m.kotlin.kmp.is_some() && m.kind == ModuleKind::AndroidLibrary {
                    request.attributes.retain(|(key, _)| &**key != tandoor_resolve::model::BUILD_TYPE);
                }
                request } };
            // With Android the tests reach what the module needs at run time through the module, and only for compiling they have it for themselves, too.
            // Tests see their module (and its testFixtures, if present) as dependencies that nobody writes down.
            let own_modules = |kind: &str| -> Vec<(String, Dep)> {
                let mut extra = vec![];
                if let Some(t) = &m.tests {
                    let cfg = if m.android.is_some() { format!("{}UnitTest{kind}Classpath", v.name) } else { String::new() };
                    let tf = format!("{t}@testFixtures");
                    if p.module(&tf).is_some() {
                        extra.push((cfg.clone(), Dep { group: PROJECT.into(), name: tf.as_str().into(), version: Want::of("local"), ..Default::default() }));
                    }
                    extra.push((cfg, Dep { group: PROJECT.into(), name: t.as_str().into(), version: Want::of("local"), ..Default::default() }));
                } else if let Some(pair) = own_for_fixtures(m) {
                    extra.push(pair);
                }
                extra
            };
            let checks: Vec<_> = m.lint.checks.iter().filter_map(|c| match c {
                On::Library(l) => Some(Dep { group: l.group.as_str().into(), name: l.name.as_str().into(), version: Want::of(l.version.as_deref().unwrap_or("")), ..Default::default() }),
                _ => None,
            }).collect();
            if !checks.is_empty() && !m.is_synthetic() && seen.insert(id("lint")) {
                jobs.push(Job { key: id("lint"), m, request: Request::nothing(), root: side("root", "", checks), app: w, first: vec![], manifests: None, on: vec![] });
            }
            if seen.insert(id("compile")) { jobs.push(Job { key: id("compile"), m, request: request(Use::Compile), root: side("root", "", deps(p, m, v, Scope::Main, COMPILE, own_modules("Compile").into_iter().chain(parcelize(m, v, "Compile")))), app: w, first: own(m, v, COMPILE).collect(), manifests: None, on: on(COMPILE) }); }
            if m.dependencies_in(Scope::Main, v).any(|d| d.bucket == Bucket::Ksp) && seen.insert(id("processors")) { jobs.push(Job { key: id("processors"), m, request: Request::nothing(), root: side("root", "", deps(p, m, v, Scope::Main, &[Bucket::Ksp], None)), app: w, first: vec![], manifests: None, on: on(&[Bucket::Ksp]) }); }
            for (kind, bucket) in [("apt", Bucket::AnnotationProcessor), ("kapt", Bucket::Kapt)] {
                if m.dependencies_in(Scope::Main, v).any(|d| d.bucket == bucket) && seen.insert(id(kind)) {
                    jobs.push(Job {
                        key: id(kind), m, request: Request::nothing(),
                        root: side("root", "", deps(p, m, v, Scope::Main, &[bucket], None)),
                        app: w, first: own(m, v, &[bucket]).collect(), manifests: None, on: on(&[bucket]),
                    });
                }
            }
            // Data binding reads what a library has at run time, too: the numbers of properties, and which class R has a resource.
            if m.features.data_binding.is_some() && m.kind == ModuleKind::AndroidLibrary && !m.is_synthetic() && !m.is_feature() && seen.insert(id("binding")) { jobs.push(Job { key: id("binding"), m, request: request(Use::Runtime), root: side("root", "", deps(p, m, v, Scope::Main, RUNTIME, parcelize(m, v, "Runtime"))), app: w, first: own(m, v, RUNTIME).collect(), manifests: None, on: on(RUNTIME) }); }
            // Paparazzi's tests see the resources that the library itself has at run time, not those that only its tests add.
            if m.features.paparazzi && m.kind == ModuleKind::AndroidLibrary && !m.is_synthetic() && seen.insert(id("paparazzi")) { jobs.push(Job { key: id("paparazzi"), m, request: request(Use::Runtime), root: side("root", "", deps(p, m, v, Scope::Main, RUNTIME, parcelize(m, v, "Runtime"))), app: w, first: own(m, v, RUNTIME).collect(), manifests: None, on: on(RUNTIME) }); }
            if m.is_synthetic() && seen.insert(id("runtime")) {
                let manifests = (m.tests.is_some() && m.android.is_some() || m.fixtures_android_resources()).then(|| id("manifests"));
                let scope = if m.tests.is_some() && m.android.is_some() { Scope::Unit } else { Scope::Main };
                let extra = own_modules("Runtime").into_iter()
                    .chain(m.tests.is_some().then(|| metro_in(m, v, "UnitTest")).flatten())
                    .chain(parcelize(m, v, "Runtime"));
                jobs.push(Job { key: id("runtime"), m, request: request(Use::Runtime), root: side("root", "", deps(p, m, v, scope, RUNTIME, extra)), app: w, first: own(m, v, RUNTIME).collect(), manifests, on: on(RUNTIME) });
            }
            // All that a feature needs, with what its application has already. The build leaves that out, as Android's plugin does.
            if m.is_feature() && m.path != *path && seen.insert(id("runtime")) {
                jobs.push(Job { key: id("runtime"), m, request: request(Use::Runtime), root: side("root", "", deps(p, m, v, Scope::Main, RUNTIME, parcelize(m, v, "Runtime"))), app: w, first: own(m, v, RUNTIME).collect(), manifests: Some(id("manifests")), on: on(RUNTIME) });
            }
            if m.path == *path {
                if matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) && seen.insert(id("runtime")) {
                    let runtime = jobs.len();
                    let more = measured(m, v);
                    let job = Job { key: id("runtime"), m, request: request(Use::Runtime), root: side("root", "", deps(p, m, v, Scope::Main, RUNTIME, more.into_iter().chain(parcelize(m, v, "Runtime")))), app: w, first: own(m, v, RUNTIME).collect(), manifests: Some(id("manifests")), on: on(RUNTIME) };
                    if let Some(target_key) = standalone_targets.get(&(m.path.clone(), v.name.clone())) {
                        // Non-self-instrumenting standalone test modules share the target app's
                        // ClassLoader at runtime and must align versions with the target app.
                        let target_idx = app_runtimes[target_key];
                        test_jobs.push((target_idx, job));
                    } else {
                        if m.kind == ModuleKind::AndroidApplication {
                            app_runtimes.insert((m.path.clone(), v.name.clone()), runtime);
                        }
                        jobs.push(job);
                    }
                    if device && m.kind == ModuleKind::AndroidApplication {
                        let test = format!("{path}@androidTest");
                        for (kind, usage, buckets, label) in [("compile", Use::Compile, COMPILE, "Compile"), ("runtime", Use::Runtime, RUNTIME, "Runtime")] {
                            // Tests compile against the target, but their runtime only
                            // requests test dependencies, constrained by the target.
                            let extra = metro_in(m, v, "AndroidTest").into_iter().chain(parcelize_in(p, m, v, "AndroidTest", label));
                            let all = deps(p, m, v, Scope::Device, buckets, extra);
                            let first = own_in(m, v, Scope::Device, buckets).collect();
                            let manifests = (kind == "runtime").then(|| crate::lock::key("manifests", &test, &v.name));
                            let job = Job { key: crate::lock::key(kind, &test, &v.name), m, request: request(usage),
                                root: side("root", "", all), app: w, first, manifests,
                                on: m.dependencies.iter().filter(|d| d.scope == Scope::Device && buckets.contains(&d.bucket)).collect() };
                            if kind == "runtime" { test_jobs.push((runtime, job)); } else { jobs.push(job); }
                        }
                        if m.dependencies_in(Scope::Device, v).any(|d| d.bucket == Bucket::AnnotationProcessor) {
                            let key = crate::lock::key("apt", &test, &v.name);
                            if seen.insert(key.clone()) {
                                jobs.push(Job { key, m, request: Request::nothing(), root: side("root", "", deps(p, m, v, Scope::Device, &[Bucket::AnnotationProcessor], None)), app: w, first: own_in(m, v, Scope::Device, &[Bucket::AnnotationProcessor]).collect(), manifests: None, on: m.dependencies.iter().filter(|d| d.scope == Scope::Device && d.bucket == Bucket::AnnotationProcessor).collect() });
                            }
                        }
                    }
                } else if is_root && matches!(m.kind, ModuleKind::AndroidLibrary | ModuleKind::JvmLibrary) && seen.insert(id("runtime")) {
                    let manifests = m.android.is_some().then(|| id("manifests"));
                    // Direct androidRuntimeClasspath additions are private to
                    // this resolution. Do not publish them through RUNTIME.
                    let local = [Bucket::Api, Bucket::Implementation, Bucket::RuntimeOnly, Bucket::RuntimeClasspath];
                    jobs.push(Job {
                        key: id("runtime"), m, request: request(Use::Runtime),
                        root: side("root", "", deps(p, m, v, Scope::Main, &local, parcelize(m, v, "Runtime"))),
                        app: w, first: own(m, v, &local).collect(), manifests, on: on(&local),
                    });
                }
                if device && m.kind == ModuleKind::AndroidLibrary {
                    let test = format!("{path}@androidTest");
                    for (kind, usage, buckets, label) in [("compile", Use::Compile, COMPILE, "Compile"), ("runtime", Use::Runtime, RUNTIME, "Runtime")] {
                        let key = crate::lock::key(kind, &test, &v.name);
                        if !seen.insert(key.clone()) { continue; }
                        // Library device tests are self-instrumenting and reach the library's
                        // runtime graph through the library project node, matching Gradle's order.
                        let all = library_device_deps(p, m, v, buckets, label);
                        let mut first: Vec<String> = own_in(m, v, Scope::Device, buckets).collect();
                        if kind == "compile" {
                            for f in own_in(m, v, Scope::Main, buckets) {
                                if !first.contains(&f) { first.push(f); }
                            }
                        }
                        let manifests = (kind == "runtime").then(|| crate::lock::key("manifests", &test, &v.name));
                        jobs.push(Job { key, m, request: request(usage), root: side("root", "", all), app: w, first, manifests,
                            on: m.dependencies.iter().filter(|d| matches!(d.scope, Scope::Main | Scope::Device) && buckets.contains(&d.bucket)).collect() });
                    }
                    if m.dependencies_in(Scope::Device, v).any(|d| d.bucket == Bucket::AnnotationProcessor) {
                        let key = crate::lock::key("apt", &test, &v.name);
                        if seen.insert(key.clone()) {
                            jobs.push(Job { key, m, request: Request::nothing(), root: side("root", "", deps(p, m, v, Scope::Device, &[Bucket::AnnotationProcessor], None)), app: w, first: own_in(m, v, Scope::Device, &[Bucket::AnnotationProcessor]).collect(), manifests: None, on: m.dependencies.iter().filter(|d| d.scope == Scope::Device && d.bucket == Bucket::AnnotationProcessor).collect() });
                        }
                    }
                }
                // Gradle resolves androidTestUtil independently of whether
                // this variant has an instrumented test component. Import
                // verifies both APK hashes even on a release-only graph.
                if device || m.testing.orchestrator {
                    let hdeps = helper_deps(m);
                    if !hdeps.is_empty() {
                        let test = if m.kind == ModuleKind::AndroidTest { m.path.clone() } else { format!("{path}@androidTest") };
                        let hkey = crate::lock::key("helpers", &test, &v.name);
                        if seen.insert(hkey.clone()) {
                            helper_checks.push((m.path.clone(), hkey.clone()));
                            jobs.push(Job { key: hkey, m, request: Request::nothing(), root: side("root", "", hdeps), app: w, first: vec![], manifests: None, on: vec![] });
                        }
                    }
                }
                if let Some(d) = m.android.as_ref().and_then(|a| a.desugaring.as_ref()) { if seen.insert(id("desugaring")) { let d = Dep { group: d.group.as_str().into(), name: d.name.as_str().into(), version: Want::of(d.version.as_deref().unwrap_or("")), ..Default::default() }; jobs.push(Job { key: id("desugaring"), m, request: Request::nothing(), root: side("root", "", vec![d]), app: w, first: vec![], manifests: None, on: vec![] }); } }
            }
        }
    }
    // A native linker needs implementation dependencies of project libraries
    // as well as their exported API. Resolve them in one target-specific graph.
    let native = p.modules.iter().filter(|m| m.konan().is_some() && !m.is_synthetic());
    let w = worlds.len();
    let mut projects = HashMap::new();
    for m in native {
        let k = m.kotlin.kmp.as_ref().unwrap();
        let v = &m.variants()[0];
        let main = deps(p, m, v, Scope::Main, COMPILE, None);
        let mut published = side("native", "kotlin-api", deps(p, m, v, Scope::Main, RUNTIME, None));
        published.attributes.push((tandoor_resolve::model::PLATFORM.into(), "native".into()));
        published.attributes.push((tandoor_resolve::model::NATIVE_TARGET.into(), m.konan().unwrap().into()));
        projects.insert(Text::from(m.path.as_str()), Arc::new(Component { from: usize::MAX, variants: vec![published] }));
        for test in [false, true] {
            let mut all = main.clone();
            let mut first: Vec<_> = own(m, v, COMPILE).collect();
            if test {
                all.extend(deps(p, m, v, Scope::Unit, COMPILE, None));
                first.extend(own_in(m, v, Scope::Unit, COMPILE));
            }
            let path = format!("{}{}", k.project, if test { "@test" } else { "" });
            jobs.push(Job { key: crate::lock::key("klib", &path, k.target), m,
                request: Request::native(Use::Compile, m.konan().unwrap()), root: side("root", "", all),
                app: w, first, manifests: None, on: m.dependencies.iter().collect() });
        }
    }
    worlds.push(projects);
    own_files.push(HashMap::new());
    let tools = independent_tools(p);
    if !tools.is_empty() {
        // They have nothing to do with the modules, and what the project forces for its own code is not for them.
        let w = worlds.len(); worlds.push(HashMap::new()); own_files.push(HashMap::new());
        for (key, (m, all)) in tools { jobs.push(Job { key: format!("tool {key}"), m, request: Request::jvm(Use::Runtime, 21), root: side("root", "", all), app: w, first: vec![], manifests: None, on: vec![] }); }
    }
    let for_tools = Rules { align: aligned(p), ..Default::default() };
    let worlds: Vec<With> = worlds.into_iter().map(|projects| With { repos, projects }).collect(); let global = rules(p, None);
    let scoped: HashMap<_, _> = p.modules.iter().filter(|m| !m.replace.is_empty())
        .map(|m| (m.path.as_str(), rules(p, Some(m)))).collect();
    let done: Mutex<Vec<Option<Result<Vec<Item>, Vec<String>>>>> = Mutex::new(jobs.iter().map(|_| None).collect());
    repos.run(16, || {
        let resolve = |j: &Job| {
            Graph::resolve((PROJECT.into(), j.m.tests.as_deref().unwrap_or(&j.m.path).into()),
                j.root.clone(), &worlds[j.app], &j.request, if j.key.starts_with("tool ") { &for_tools } else { scoped.get(j.m.path.as_str()).unwrap_or(&global) })
        };
        net::spread((0..jobs.len()).rev().collect(), threads, |i, _| {
            let r = resolve(&jobs[i]);
            done.lock().unwrap()[i] = Some(r);
        });
        // Android's consistent resolution pins libraries already packaged in the app.
        // Apply the constraints before following transitive dependencies of the runner.
        for (runtime, mut job) in test_jobs {
            if let Some(Ok(items)) = &done.lock().unwrap()[runtime] {
                for item in items.iter().filter(|i| !i.root && &*i.id.0 != PROJECT) {
                    job.root.deps.push(Dep { group: item.id.0.clone(), name: item.id.1.clone(), constraint: true,
                        version: Want { strictly: item.version.clone(), ..Default::default() }, ..Default::default() });
                }
            } else { continue; } // report the app's resolution errors below
            let result = resolve(&job);
            jobs.push(job);
            done.lock().unwrap().push(Some(result));
        }
    });
    let mut got = vec![]; let mut bad: Vec<(String, String, Vec<String>)> = vec![];
    for (j, r) in jobs.iter().zip(done.into_inner().unwrap()) {
        match r.unwrap() { Ok(l) => got.push(l), Err(e) => { got.push(vec![]); for e in e {
            // The same problem comes from every module that uses the library: said once, at the place that names it.
            let (what, by) = match e.split_once(", used by ").and_then(|(a, r)| r.split_once(": ").map(|(b, why)| (format!("{a}: {why}"), b.replace("this module", &j.m.path)))) { Some((w, b)) => (w, Some(b)), None => (e, None) }; let at = place(&what, j);
            let i = bad.iter().position(|b| b.0 == what).unwrap_or_else(|| { bad.push((what, String::new(), vec![])); bad.len() - 1 }); if let Some(l) = at { if bad[i].1.is_empty() { bad[i].1 = l; } } if let Some(b) = by { if !bad[i].2.contains(&b) { bad[i].2.push(b); } }
        } } }
    }
    if !bad.is_empty() {
        let mut lines: Vec<_> = bad.iter().take(20).map(|(what, at, by)| {
            let at = if at.is_empty() { String::new() } else { format!("{at}: ") };
            let mut line = format!("{at}{what}");
            if !by.is_empty() {
                line.push_str(&format!("\n  used by {}", by[..by.len().min(4)].join(", ")));
                if by.len() > 4 { line.push_str(&format!(" and {} more", by.len() - 4)); }
            }
            line
        }).collect();
        if bad.len() > 20 {
            lines.push(hidden_errors(&bad[20..]));
        }
        return Err(lines.join("\n"));
    }

    for (j, items) in jobs.iter().zip(&got) { if j.key.starts_with("tool ktlint-") { check_ktlint(j.m, items)?; } }

    // The files, each library once. One name may stand for different files, as Guava's for Android and for servers.
    let name = |i: &Item| format!("{}:{}:{}", i.id.0, i.id.1, i.version); let mut each: BTreeMap<String, Vec<&Item>> = BTreeMap::new();
    for i in got.iter().flatten() { if &*i.id.0 == PROJECT || i.files.is_empty() { continue; } let l = each.entry(name(i)).or_default(); if !l.iter().any(|o| o.files == i.files) { l.push(i); } }
    let all: Vec<(&String, &Item)> = each.iter().flat_map(|(n, l)| l.iter().map(move |i| (n, *i))).collect(); let items: Vec<&Item> = all.iter().map(|x| x.1).collect();
    let files = repos.files(&items, &store.dir.join("files")).map_err(|e| e.join("\n"))?; let mut names: HashMap<(String, Vec<tandoor_resolve::graph::File>), String> = HashMap::new();
    let mut by: BTreeMap<&str, Vec<(Vec<Entry>, &Item)>> = BTreeMap::new();
    for ((n, i), f) in all.iter().zip(&files) { let e: Vec<Entry> = f.iter().map(|(f, name, sum)| Entry { file: name.clone(), sum: sum.clone(), from: repos.list.get(i.component.from).map_or(String::new(), |r| r.name.clone()), at: { let at = if **name == *f.name { f.url.to_string() } else { name.clone() }; (at != *name).then_some(at) } }).collect(); by.entry(n).or_default().push((e, i)); }
    for (n, mut sets) in by {
        let usual = format!("{}-{}.", n.split(':').nth(1).unwrap(), n.split(':').nth(2).unwrap()); sets.sort_by_key(|(e, _)| (!e.first().is_some_and(|f| f.file.starts_with(&usual)), e.iter().map(|f| f.file.clone()).collect::<Vec<_>>()));
        let mut first: Option<Vec<Entry>> = None; for (e, i) in sets { if e.is_empty() { continue; } let k = match &first { Some(f) if *f != e => format!("{n}#{}", e[0].file), _ => { first = Some(e.clone()); n.to_string() } }; names.insert((n.to_string(), i.files.clone()), k.clone()); l.libraries.insert(k, e); }
    }
    for (j, items) in jobs.iter().zip(&got) {
        let (mut list, mut man, mut seen) = (j.first.clone(), vec![], HashSet::new()); let mut add = |n: String, aar: bool| if seen.insert(n.clone()) { if aar { man.push(n.clone()); } list.push(n); };
        for i in items { if i.root || i.files.is_empty() { continue; }
            if &*i.id.0 == PROJECT { let n = i.id.1.to_string(); let a = p.module(&n).is_some_and(|m| m.android.is_some() && (m.fixtures_of.is_none() || m.fixtures_android_resources())); add(n.clone(), a); if j.manifests.is_some() || j.key.starts_with("binding ") || j.key.starts_with("paparazzi ") { for f in own_files[j.app].get(&n).into_iter().flatten() { add(f.clone(), f.ends_with(".aar")); } } continue; }
            if let Some(k) = names.get(&(name(i), i.files.clone())) { add(k.clone(), l.libraries[k].iter().any(|e| e.file.ends_with(".aar"))); }
        }
        if let Some(target) = j.key.strip_prefix("compile ").filter(|target|
            j.m.features.strict_deps && target.split(' ').next() == Some(j.m.path.as_str())) {
            let keep = strict_compile(items, |item|
                names.get(&(name(item), item.files.clone())).map(String::as_str))?;
            // Filter after resolution to retain the original order, local files and classifiers.
            let strict = list.iter().filter(|n| n.starts_with("./") || keep.contains(*n)).cloned().collect();
            l.lists.insert(format!("strictCompile {target}"), strict);
        }
        if let Some(k) = &j.manifests { l.lists.insert(k.clone(), man); } if !list.is_empty() || j.key.starts_with("klib ") || j.key.starts_with("runtime ") && !j.m.is_synthetic() { l.lists.insert(j.key.clone(), list); }
    }
    for (path, variant) in devices {
        match p.module(path).map(|m| m.kind) {
            Some(ModuleKind::AndroidApplication) => crate::instrument::split(&mut l, path, variant)?,
            Some(ModuleKind::AndroidLibrary) => crate::instrument::prepare_library(&mut l, path, variant)?,
            Some(ModuleKind::AndroidTest) => {
                if let Some((app, app_v)) = standalone_targets.get(&(path.clone(), variant.clone())) {
                    crate::instrument::split_standalone(&mut l, path, variant, app, app_v)?;
                }
            }
            _ => {}
        }
    }
    for (owner, hkey) in helper_checks {
        let resolved = l.list(&hkey);
        if resolved.is_empty() {
            return Err(format!("{owner}: testing.device.helpers did not resolve any .apk files"));
        }
        for coord in resolved {
            let entries = l.libraries.get(coord).map(Vec::as_slice).unwrap_or(&[]);
            if entries.is_empty() || !entries.iter().all(|e| e.file.ends_with(".apk")) {
                let files: Vec<&str> = entries.iter().map(|e| e.file.as_str()).collect();
                return Err(format!("{owner}: testing.device.helpers entry {coord} resolved to non-APK file(s): {}",
                    if files.is_empty() { "none".into() } else { files.join(", ") }));
            }
        }
    }
    // Bundle dependency metadata uses positions among the external runtime
    // artifacts. Flatten project modules and platforms, keeping actual edges.
    for (j, items) in jobs.iter().zip(&got) {
        let Some(v) = j.key.strip_prefix(&format!("runtime {} ", j.m.path)) else { continue };
        if j.m.is_synthetic() || j.m.kind != ModuleKind::AndroidApplication && !j.m.is_feature() { continue; }
        let indexes: HashMap<_,_> = l.list(&j.key).iter().filter(|n| !n.starts_with([':', '.']))
            .enumerate().map(|(i, n)| (n, i)).collect();
        let positions: Vec<_> = items.iter().map(|item| {
            names.get(&(name(item), item.files.clone())).and_then(|n| indexes.get(n)).copied()
        }).collect();
        let edges = bundle_edges(&positions, |i| &items[i].deps, items.iter().position(|i| i.root));
        l.lists.insert(crate::lock::key("dependencies", &j.m.path, v), edges);
    }
    // An application that shows the licences of its libraries to its users: what the libraries say about them.
    for (j, items) in jobs.iter().zip(&got) {
        let Some(v) = j.key.strip_prefix(&format!("runtime {} ", j.m.path)) else { continue }; if !j.m.features.oss_licenses || j.m.kind != ModuleKind::AndroidApplication || !crate::lock::for_users(j.m, v) { continue; }
        let mut all: Vec<(&Text, &Text, String)> = items.iter().filter(|i| !i.root && &*i.id.0 != PROJECT && !i.files.is_empty()).map(|i| { let mut n = name(i); if let Some((of, l)) = repos.licences(&i.id, &i.version) { let one = l.len() == 1; for x in std::iter::once(&of).chain(l.iter().flat_map(|(a, b)| [Some(a).filter(|_| !one), Some(b)]).flatten()) { n.push('\t'); n.push_str(&x.split_whitespace().collect::<Vec<_>>().join(" ")); } } (&i.id.0, &i.id.1, n) }).collect(); all.sort(); all.dedup();
        l.lists.insert(crate::lock::key("licences", &j.m.path, v), all.into_iter().map(|x| x.2).collect());
    }
    l.pin_plugins(p)?; l.tools(p, repos, store)?; l.note(p); Ok(l)
}
// CI can safely resume a rate-limited import only when no other error
// was hidden by the diagnostic limit. Never infer this from the first 20.
fn hidden_errors(hidden: &[(String, String, Vec<String>)]) -> String {
    const LIMITED: &str = ": the server says 429 Too Many Requests";
    let all_limited = hidden.iter().all(|(message, _, _)| {
        if message.contains(['\n', '\r']) { return false; }
        let Some(reason) = message.strip_suffix(LIMITED) else { return false };
        let url = reason.rsplit(": ").next().unwrap_or_default();
        (url.starts_with("https://") || url.starts_with("http://")) && !url.contains(char::is_whitespace)
    });
    format!("and {} more{}", hidden.len(), if all_limited { LIMITED } else { "" })
}

#[test]
fn truncated_resolution_preserves_only_unambiguous_rate_limits() {
    let error = |s: &str| (s.to_string(), String::new(), Vec::new());
    let limited = "g:a:1: https://repo.example/a.pom: the server says 429 Too Many Requests";
    let first = error(limited);
    assert_eq!(hidden_errors(&[first.clone(), error(limited)]), "and 2 more: the server says 429 Too Many Requests");
    for other in ["missing library", "checksum mismatch: the server says 429 Too Many Requests",
                  "https://repo.example/a.pom: HTTP 429 retry budget exhausted",
                  &format!("unexpected failure\n{limited}"), &format!("{limited}\n  more details")] {
        assert_eq!(hidden_errors(&[first.clone(), error(other)]), "and 2 more");
    }
}

fn bundle_edges<'a>(positions: &[Option<usize>], deps: impl Fn(usize) -> &'a [usize], root: Option<usize>) -> Vec<String> {
    let mut by_parent = BTreeMap::<Option<usize>, BTreeSet<usize>>::new();
    by_parent.entry(None).or_default();
    for (i, &parent) in positions.iter().enumerate() {
        if parent.is_none() && Some(i) != root { continue; }
        let mut more = deps(i).to_vec();
        let mut seen = HashSet::new();
        while let Some(child) = more.pop() {
            if !seen.insert(child) { continue; }
            if let Some(n) = positions[child] {
                if Some(n) != parent { by_parent.entry(parent).or_default().insert(n); }
            } else { more.extend_from_slice(deps(child)); }
        }
    }
    by_parent.into_iter().map(|(parent, children)| {
        let mut row = parent.map_or_else(|| "base".into(), |n| n.to_string());
        for child in children { row.push(' '); row.push_str(&child.to_string()); }
        row
    }).collect()
}

#[test]
fn bundle_preserves_edges_through_project_modules_and_cycles() {
    let deps = [vec![1,2], vec![2,3], vec![4], vec![1,4], vec![2]];
    assert_eq!(bundle_edges(&[None,None,Some(0),None,Some(1)], |i| &deps[i], Some(0)),
        ["base 0 1", "0 1", "1 0"]);
}

/// Where in the build files the dependency stands that an error is about.
fn place(e: &str, j: &Job) -> Option<String> {
    j.on.iter().find_map(|d| match &d.on { On::Library(l) | On::Platform(l) if e.strip_prefix(&format!("{}:{}", l.group, l.name)).is_some_and(|r| r.starts_with([':', ' ', ','])) => Some(format!("{}:{}:1", d.from.file, d.from.line)), _ => None })
}

fn rules(p: &Project, module: Option<&Module>) -> Rules {
    let mut r = Rules { align: aligned(p), ..Default::default() }; for l in &p.force { if let Some(v) = &l.version { r.force.insert((l.group.as_str().into(), l.name.as_str().into()), v.as_str().into()); } }
    for (old, new) in p.replace.iter().chain(module.into_iter().flat_map(|m| &m.replace)) {
        let to = match new { On::Module(m) => ((PROJECT.into(), m.as_str().into()), "local".into()), On::Library(l) => ((l.group.as_str().into(), l.name.as_str().into()), l.version.as_deref().unwrap_or("").into()), _ => continue };
        r.replace.insert((old.0.as_str().into(), old.1.as_str().into()), to);
    }
    r
}
/// Which applications there are to choose from.
pub fn apps(p: &Project) -> Vec<&str> { p.modules.iter().filter(|m| m.kind == ModuleKind::AndroidApplication && !m.is_synthetic()).map(|m| m.path.as_str()).collect() }
/// Which library modules there are to choose from.
pub fn libraries(p: &Project) -> Vec<&str> { p.modules.iter().filter(|m| matches!(m.kind, ModuleKind::AndroidLibrary | ModuleKind::JvmLibrary) && m.konan().is_none() && !m.is_synthetic() && !m.is_feature() && !m.is_asset_pack()).map(|m| m.path.as_str()).collect() }

/// Gets the files that this machine does not have yet; all of them at the same time, without reading what the repositories say about them.
pub fn fetch<'a>(p: &Project, l: &Lock, wanted: impl Iterator<Item = &'a str>, store: &Store, offline: bool) -> Res<(usize, u64)> {
    let mut todo: Vec<(&str, &Entry)> = vec![]; let mut seen = HashSet::new(); for n in wanted { if !seen.insert(n) { continue; } for e in l.libraries.get(n).into_iter().flatten() { if store.has(n, e).is_none() { todo.push((n, e)); } } }
    if todo.is_empty() { return Ok((0, 0)); } if offline { return Err(todo.iter().take(20).map(|(n, e)| format!("{n}: {} is not on this machine, and with --offline Tandoor does not get it", e.file)).collect::<Vec<_>>().join("\n")); }
    let net = net(p, false)?; let repos = repos(p); let bad = Mutex::new(vec![]); let n = todo.len();
    net::spread(todo, 24, |(n, e), _| if let Err(x) = get(&net, &repos, n, e, store) { bad.lock().unwrap().push(x) });
    let mut b = bad.into_inner().unwrap(); if !b.is_empty() { b.sort(); return Err(b.join("\n")); } Ok((n, net.bytes.load(std::sync::atomic::Ordering::Relaxed)))
}
fn get(net: &Net, repos: &[Repo], n: &str, e: &Entry, store: &Store) -> Res<PathBuf> {
    let mut x = n.split('#').next().unwrap().split(':'); let (g, a, v) = (x.next().unwrap_or(""), x.next().unwrap_or(""), x.next().unwrap_or("")); let mut why = vec![]; let known = repos.iter().any(|r| r.name == e.from);
    let id = (g.into(), a.into());
    for r in repos.iter().filter(|r| (!known || r.name == e.from) && r.allows(&id, v)) {
        let url = r.artifact_url(&id, v, e.at.as_deref().unwrap_or(&e.file))?;
        match net.get(&url) {
            Ok(Some(b)) => { let s = net::sha256(&b); if s != e.sum { why.push(format!("{url} has the checksum {s}, and {} says {}", crate::lock::FILE, e.sum)); continue; } let to = store.dir.join("files").join(&s).join(&e.file); net::write(&to, &b)?; return Ok(to); }
            Ok(None) => why.push(format!("{url} is not there")), Err(x) => why.push(x.to_string()),
        }
    }
    Err(format!("{n}: {}", why.join("; ")))
}

#[test]
fn explicit_artifacts_reach_the_graph_and_invalidate_the_lock() {
    let root = std::env::temp_dir().join(format!("tandoor-selector-{}", crate::files::unique()));
    crate::files::write(&root.join("tandoor.xdl"), br#"project {
  name "sample"
  tools { kotlin "2.3.0" }
}
"#).unwrap();
    let load = |selector: &str| {
        let text = format!(r#"jvmLibrary {{
  java 17
  dependencies {{ implementation [{{ library "sample:bridge:1", transitive false, {selector} }}] }}
}}
"#);
        crate::files::write(&root.join("bridge/tandoor.xdl"), text.as_bytes()).unwrap();
        tandoor_xdl::load(&root, &[])
    };
    let p = load(r#"artifactType "aar""#).unwrap();
    let mut lock = Lock::default();
    lock.note(&p);
    assert_eq!(lock.stale(&p), None);
    let jar = load(r#"artifactType "jar", classifier "tests""#).unwrap();
    assert!(lock.stale(&jar).is_some());
    let mut main = p.module(":bridge").unwrap().clone();
    main.testing.jvm_environments.push(("sample:optional".into(), "standard-jvm".into()));
    let tests = main.unit_tests();
    for (module, buckets, expected) in [(&main, COMPILE, 0), (&tests, COMPILE, 1),
        (&tests, RUNTIME, 1), (&tests, &[Bucket::Ksp][..], 0)] {
        let requests = deps(&p, module, &module.variants()[0], Scope::Main, buckets, None);
        let selected: Vec<_> = requests.iter().filter(|d| &*d.name == "optional").collect();
        assert_eq!(selected.len(), expected);
        if let Some(d) = selected.first() {
            assert!(d.constraint);
            assert_eq!(&*d.attributes[0].1, "standard-jvm");
        }
    }
    let unclassified = load(r#"artifactType "jar""#).unwrap();
    assert!(lock.stale(&unclassified).is_some());
    lock.note(&jar);
    assert!(lock.stale(&unclassified).is_some());
    for (project, file) in [(&p, "bridge-1.aar"), (&jar, "bridge-1-tests.jar")] {
        let module = project.module(":bridge").unwrap();
        let mut requests = deps(project, module, &module.variants()[0], Scope::Main, COMPILE, None);
        requests.retain(|d| &*d.group == "sample");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].alone);
        let pom = root.join("repo/sample/bridge/1/bridge-1.pom");
        crate::files::write(&pom, b"<project><groupId>sample</groupId><artifactId>bridge</artifactId><version>1</version></project>").unwrap();
        let source = Repos::new(vec![Repo::new("test", &format!("file://{}/repo", root.display()))],
            Net::new(false, vec![]), &root.join("metadata"), None, HashMap::new());
        let graph = Graph::resolve((PROJECT.into(), ":bridge".into()), side("root", "", requests),
            &source, &Request::jvm(Use::Compile, 17), &rules(project, None)).unwrap();
        let found = graph.iter().find(|i| &*i.id.0 == "sample").unwrap();
        assert_eq!(found.files.len(), 1);
        assert_eq!(&*found.files[0].name, file);
        assert!(!found.files[0].or_jar);
    }
    assert!(load(r#"artifactType "jar", classifier "../invalid""#).is_err());
    assert!(load(r#"artifactType "zip""#).is_err());
    crate::files::remove(&root).unwrap();
}

#[test]
fn module_substitutions_override_only_the_owning_graph() {
    let root = std::env::temp_dir().join(format!("tandoor-rule-{}", crate::files::unique()));
    crate::files::write(&root.join("tandoor.xdl"), br#"project {
  name "scope"
  tools { kotlin "2.3.0" }
  replace ["g:original": "g:shared:1"]
}
"#).unwrap();
    let module = root.join("local/tandoor.xdl");
    let write = |n: &str| crate::files::write(&module, format!(r#"jvmLibrary {{
  java 17
  replace ["g:original": "g:local:{n}"]
}}
"#).as_bytes()).unwrap();
    write("2");
    crate::files::write(&root.join("other/tandoor.xdl"), b"jvmLibrary { java 17 }\n").unwrap();
    let p = tandoor_xdl::load(&root, &[]).unwrap();
    let key: Id = ("g".into(), "original".into());
    let local = p.module(":local").unwrap();
    for (m, name, version) in [(Some(local), "local", "2"), (Some(&local.unit_tests()), "local", "2"),
        (p.module(":other"), "shared", "1"), (None, "shared", "1")] {
        let selected = rules(&p, m);
        let ((_, n), v) = &selected.replace[&key];
        assert_eq!((&**n, &**v), (name, version));
    }
    let mut lock = Lock::default();
    lock.note(&p);
    write("3");
    let changed = tandoor_xdl::load(&root, &[]).unwrap();
    assert!(lock.stale(&changed).unwrap().contains(":local"));
    crate::files::remove(&root).unwrap();
}

#[test]
fn test_fixtures_wire_project_and_external_capabilities_and_invalidate_lock() {
    let root = std::env::temp_dir().join(format!("tandoor-fixtures-{}", crate::files::unique()));
    crate::files::write(&root.join("tandoor.xdl"), br#"project {
  name "tf"
  tools { kotlin "2.3.0" }
}
"#).unwrap();
    crate::files::write(&root.join("lib/tandoor.xdl"), br#"jvmLibrary {
  java 17
  testing { fixtures {} }
  testDependencies {
    fixtures {
      api ["sample:tf-api:1"]
      implementation ["sample:tf-impl:1"]
    }
  }
}
"#).unwrap();
    crate::files::write(&root.join("consumer/tandoor.xdl"), br#"jvmLibrary {
  java 17
  testDependencies {
    unit {
      implementation [
        { testFixtures :projects.lib },
        { testFixtures "sample:ext:1" },
      ]
    }
  }
}
"#).unwrap();
    let p = tandoor_xdl::load(&root, &[]).unwrap();
    let lib = p.module(":lib").unwrap();
    let tf = lib.test_fixtures();
    let consumer_tests = p.module(":consumer").unwrap().unit_tests();
    let reqs = deps(&p, &consumer_tests, &consumer_tests.variants()[0], Scope::Main, COMPILE, None);
    assert!(reqs.iter().any(|d| &*d.group == PROJECT && &*d.name == ":lib@testFixtures"));
    let ext = reqs.iter().find(|d| &*d.group == "sample" && &*d.name == "ext").unwrap();
    assert_eq!(ext.capabilities, [("sample".into(), "ext-test-fixtures".into())]);
    let tf_api = deps(&p, &tf, &tf.variants()[0], Scope::Main, &[Bucket::Api, Bucket::CompileOnlyApi], None);
    assert_eq!(tf_api.iter().filter(|d| &*d.group == "sample").map(|d| &*d.name).collect::<Vec<_>>(), ["tf-api"]);
    let tf_rt = deps(&p, &tf, &tf.variants()[0], Scope::Main, RUNTIME, None);
    assert_eq!(tf_rt.iter().filter(|d| &*d.group == "sample").map(|d| &*d.name).collect::<Vec<_>>(), ["tf-api", "tf-impl"]);
    let mut lock = Lock::default();
    lock.note(&p);
    assert_eq!(lock.stale(&p), None);
    crate::files::write(&root.join("lib/tandoor.xdl"), br#"jvmLibrary {
  java 17
  testing { fixtures { enabled false } }
}
"#).unwrap();
    assert!(tandoor_xdl::load(&root, &[]).is_err(), "disabled testFixtures target must be rejected");
    crate::files::remove(&root).unwrap();
}

#[test]
fn device_helper_apks_resolve_transitively_and_reject_non_apk_artifacts() {
    let root = std::env::temp_dir().join(format!("tandoor-helpers-{}", crate::files::unique()));
    let w = |p: &str, b: &[u8]| crate::files::write(&root.join(p), b).unwrap();
    let repo = root.join("repo");
    // Transitive APK helper chain: top:1 -> base:1 (both <packaging>apk</packaging>).
    w("repo/g/base/1/base-1.pom", b"<project><groupId>g</groupId><artifactId>base</artifactId><version>1</version><packaging>apk</packaging></project>");
    w("repo/g/base/1/base-1.apk", b"fake-apk-base");
    w("repo/g/top/1/top-1.pom", b"<project><groupId>g</groupId><artifactId>top</artifactId><version>1</version><packaging>apk</packaging><dependencies><dependency><groupId>g</groupId><artifactId>base</artifactId><version>1</version><type>apk</type></dependency></dependencies></project>");
    w("repo/g/top/1/top-1.apk", b"fake-apk-top");
    // Non-APK helper (JAR) and fallback-to-JAR helper.
    w("repo/g/notapk/1/notapk-1.pom", b"<project><groupId>g</groupId><artifactId>notapk</artifactId><version>1</version><packaging>jar</packaging></project>");
    w("repo/g/notapk/1/notapk-1.jar", b"fake-jar");
    w("repo/g/missingapk/1/missingapk-1.pom", b"<project><groupId>g</groupId><artifactId>missingapk</artifactId><version>1</version><packaging>apk</packaging></project>");
    w("repo/g/missingapk/1/missingapk-1.jar", b"fake-jar-fallback");

    let write_proj = |helpers: &str| {
        w("tandoor.xdl", br#"project { name "h", tools { kotlin "2.3.0" }, defaults [Android { compileSdk 36, minSdk 24 }] }"#);
        w("app/tandoor.xdl", format!(r#"androidApplication {{
  applicationId "a.app"
  namespace "a.app"
  testing {{ device {{ runner "r.R", helpers [{helpers}] }} }}
}}
"#).as_bytes());
        w("helper/tandoor.xdl", br#"androidApplication { applicationId "a.helper", namespace "a.helper" }"#);
        tandoor_xdl::load(&root, &[]).unwrap()
    };

    let p = write_proj(r#""g:top:1", :projects.helper"#);
    let mut lock = Lock::default();
    lock.note(&p);
    assert_eq!(lock.stale(&p), None);
    // Adding an On::File prebuilt helper does NOT invalidate tandoor.lock.
    let with_file = write_proj(r#"{ files ["local.apk"] }, "g:top:1", :projects.helper"#);
    assert_eq!(lock.stale(&with_file), None);
    // Changing a Maven or project helper DOES invalidate tandoor.lock.
    let changed_maven = write_proj(r#""g:base:1", :projects.helper"#);
    assert!(lock.stale(&changed_maven).unwrap().contains(":app"));
    let changed_mod = write_proj(r#""g:top:1""#);
    assert!(lock.stale(&changed_mod).unwrap().contains(":app"));

    // Resolve Maven APK helper graph directly against the local repo.
    let source = Repos::new(vec![Repo::new("test", &format!("file://{}", repo.display()))],
        Net::new(false, vec![]), &root.join("metadata"), None, HashMap::new());
    let resolve_helper = |coord: &str| {
        let mut parts = coord.split(':');
        let dep = Dep { group: parts.next().unwrap().into(), name: parts.next().unwrap().into(), version: Want::of(parts.next().unwrap()), ..Default::default() };
        let items = Graph::resolve((PROJECT.into(), ":app".into()), side("root", "", vec![dep]), &source, &Request::nothing(), &Rules::default()).unwrap();
        let refs: Vec<&Item> = items.iter().filter(|i| !i.root && !i.files.is_empty()).collect();
        let fetched = source.files(&refs, &root.join("files")).unwrap();
        fetched.into_iter().flat_map(|v| v.into_iter().map(|(_, name, _)| name)).collect::<Vec<_>>()
    };
    assert_eq!(resolve_helper("g:top:1"), ["top-1.apk", "base-1.apk"]);
    assert!(!resolve_helper("g:notapk:1").iter().all(|f| f.ends_with(".apk")));
    assert!(!resolve_helper("g:missingapk:1").iter().all(|f| f.ends_with(".apk")));
    crate::files::remove(&root).unwrap();
}

#[test]
fn java_apt_and_test_apt_resolve_independently_and_invalidate_lock() {
    let root = std::env::temp_dir().join(format!("tandoor-apt-solve-{}", crate::files::unique()));
    let w = |p: &str, b: &[u8]| crate::files::write(&root.join(p), b).unwrap();
    w("tandoor.xdl", br#"project { name "apt", tools { kotlin "2.3.0" } }"#);
    w("proc/tandoor.xdl", br#"jvmLibrary { java 17 }"#);
    let write_lib = |main_apt: &str, test_apt: &str| {
        w("lib/tandoor.xdl", format!(r#"jvmLibrary {{
  java 17
  dependencies {{ annotationProcessor [{main_apt}] }}
  testDependencies {{ unit {{ annotationProcessor [{test_apt}] }} }}
}}
"#).as_bytes());
        tandoor_xdl::load(&root, &[]).unwrap()
    };

    let p = write_lib(r#":projects.proc, "sample:main-apt:1", { files ["libs/local.jar"] }"#, r#""sample:test-apt:1""#);
    let lib = p.module(":lib").unwrap();
    let v = &lib.variants()[0];
    let main_reqs = deps(&p, lib, v, Scope::Main, &[Bucket::AnnotationProcessor], None);
    assert!(main_reqs.iter().any(|d| &*d.group == PROJECT && &*d.name == ":proc"));
    assert!(main_reqs.iter().any(|d| &*d.group == "sample" && &*d.name == "main-apt"));
    assert!(!main_reqs.iter().any(|d| &*d.name == "test-apt"));
    let main_own: Vec<_> = own(lib, v, &[Bucket::AnnotationProcessor]).collect();
    assert_eq!(main_own, ["./lib/libs/local.jar"]);

    // Unit tests receive testAnnotationProcessor only and do not inherit main annotationProcessor.
    let unit = lib.unit_tests();
    let unit_reqs = deps(&p, &unit, &unit.variants()[0], Scope::Main, &[Bucket::AnnotationProcessor], None);
    assert_eq!(unit_reqs.iter().map(|d| &*d.name).collect::<Vec<_>>(), ["test-apt"]);

    // Lock invalidation triggers when main or test annotationProcessor changes.
    let mut lock = Lock::default();
    lock.note(&p);
    assert_eq!(lock.stale(&p), None);
    let changed_main = write_lib(r#":projects.proc, "sample:main-apt:2""#, r#""sample:test-apt:1""#);
    assert!(lock.stale(&changed_main).unwrap().contains(":lib"));
    let changed_test = write_lib(r#":projects.proc, "sample:main-apt:1", { files ["libs/local.jar"] }"#, r#""sample:test-apt:2""#);
    assert!(lock.stale(&changed_test).unwrap().contains(":lib"));

    crate::files::remove(&root).unwrap();
}

#[test]
fn locked_snapshot_fetch_uses_only_the_pinned_file_and_verifies_its_bytes() {
    let root = std::env::temp_dir().join(format!("tandoor-pin-{}", crate::files::unique()));
    let mut store = Store::open();
    store.dir = root.join("store");
    store.gradle = root.join("gradle");
    let repos = [Repo::new("here", &format!("file://{}/repo", root.display()))];
    let net = Net::new(true, vec![]);
    let id = "g:lib:1-SNAPSHOT";
    let at = "lib-1-20261201.123456-4.jar";
    let file = root.join("repo/g/lib/1-SNAPSHOT").join(at);
    let entry = Entry { file: "lib-1-SNAPSHOT.jar".into(), sum: net::sha256(b"expected"),
        from: "here".into(), at: Some(at.into()) };
    // There is no maven-metadata.xml. A non-unique file must never be tried.
    crate::files::write(&file.with_file_name(&entry.file), b"expected").unwrap();
    assert!(get(&net, &repos, id, &entry, &store).unwrap_err().contains(at));
    crate::files::write(&file, b"changed").unwrap();
    assert!(get(&net, &repos, id, &entry, &store).unwrap_err().contains("checksum"));
    assert!(store.has(id, &entry).is_none());
    crate::files::write(&file, b"expected").unwrap();
    let cached = get(&net, &repos, id, &entry, &store).unwrap();
    assert_eq!(store.find(id, &entry).unwrap(), cached);
    crate::files::write(&cached, b"changed").unwrap();
    assert!(store.has(id, &entry).is_none());
    crate::files::remove(&root).unwrap();
}

#[test]
fn library_device_runtime_orders_metro_and_project_deps_like_gradle() {
    let root = std::env::temp_dir().join(format!("tandoor-lib-device-order-{}", crate::files::unique()));
    let w = |p: &str, b: &[u8]| crate::files::write(&root.join(p), b).unwrap();
    let repo = root.join("repo");
    // Local Maven repo mirroring mockito-android -> mockito-core and metro:runtime -> runtime-jvm.
    w("repo/org/jetbrains/kotlin/kotlin-stdlib/2.3.0/kotlin-stdlib-2.3.0.pom",
      b"<project><groupId>org.jetbrains.kotlin</groupId><artifactId>kotlin-stdlib</artifactId><version>2.3.0</version></project>");
    w("repo/org/mockito/mockito-core/5.13.0/mockito-core-5.13.0.pom",
      b"<project><groupId>org.mockito</groupId><artifactId>mockito-core</artifactId><version>5.13.0</version></project>");
    w("repo/org/mockito/mockito-android/5.13.0/mockito-android-5.13.0.pom",
      b"<project><groupId>org.mockito</groupId><artifactId>mockito-android</artifactId><version>5.13.0</version><dependencies><dependency><groupId>org.mockito</groupId><artifactId>mockito-core</artifactId><version>5.13.0</version></dependency></dependencies></project>");
    w("repo/dev/zacsweers/metro/runtime-jvm/1.6.0/runtime-jvm-1.6.0.pom",
      b"<project><groupId>dev.zacsweers.metro</groupId><artifactId>runtime-jvm</artifactId><version>1.6.0</version><dependencies><dependency><groupId>org.jetbrains.kotlin</groupId><artifactId>kotlin-stdlib</artifactId><version>2.3.0</version></dependency></dependencies></project>");
    w("repo/dev/zacsweers/metro/runtime/1.6.0/runtime-1.6.0.pom",
      b"<!-- do_not_remove: published-with-gradle-metadata --><project><groupId>dev.zacsweers.metro</groupId><artifactId>runtime</artifactId><version>1.6.0</version><packaging>pom</packaging></project>");
    w("repo/dev/zacsweers/metro/runtime/1.6.0/runtime-1.6.0.module",
      br#"{"formatVersion":"1.1","variants":[{"name":"jvmRuntimeElements-published","attributes":{"org.gradle.usage":"java-runtime","org.jetbrains.kotlin.platform.type":"jvm"},"available-at":{"url":"../../runtime-jvm/1.6.0/runtime-jvm-1.6.0.module","group":"dev.zacsweers.metro","module":"runtime-jvm","version":"1.6.0"}}]}"#);

    w("tandoor.xdl", br#"project {
  name "order"
  tools { kotlin "2.3.0" }
  defaults [Android { compileSdk 36, minSdk 24 }]
}
"#);
    w("other/tandoor.xdl", br#"androidLibrary { namespace "a.other" }"#);
    w("store/tandoor.xdl", br#"androidLibrary {
  namespace "a.store"
  metro { version "1.6.0" }
}
"#);
    w("lib/tandoor.xdl", br#"androidLibrary {
  namespace "a.lib"
  metro { version "1.6.0" }
  dependencies { implementation [:projects.other, :projects.store] }
  testDependencies { device { implementation ["org.mockito:mockito-android:5.13.0"] } }
}
"#);
    let p = tandoor_xdl::load(&root, &[]).unwrap();
    let lib = p.module(":lib").unwrap();
    let v = &lib.variants()[0];
    let projects: HashMap<Text, Arc<Component>> = [":lib", ":other", ":store"].into_iter().map(|n| {
        let m = p.module(n).unwrap();
        let mv = &m.variants()[0];
        (Text::from(n), Arc::new(Component {
            from: usize::MAX,
            variants: vec![
                side("api", "java-api", deps(&p, m, mv, Scope::Main, &[Bucket::Api, Bucket::CompileOnlyApi], None)),
                side("runtime", "java-runtime", deps(&p, m, mv, Scope::Main, RUNTIME, None)),
            ],
        }))
    }).collect();
    let repos = Repos::new(vec![Repo::new("test", &format!("file://{}", repo.display()))],
        Net::new(false, vec![]), &root.join("metadata"), None, HashMap::new());
    let source = With { repos: &repos, projects };
    // In debugAndroidTestCompileClasspath the API bucket sorts between
    // androidTestImplementation and debugAndroidTestCompileClasspath.
    let compile = library_device_deps(&p, lib, v, COMPILE, "Compile");
    let names = |deps: &[Dep]| deps.iter().map(|d| d.name.to_string()).collect::<Vec<_>>();
    assert_eq!(names(&compile), ["mockito-android", "kotlin-stdlib", ":lib", "runtime", "runtime", ":other", ":store"]);
    let unit = lib.unit_tests();
    let owner = ("debugUnitTestCompileClasspath".into(), Dep { group: PROJECT.into(), name: ":lib".into(), ..Default::default() });
    let unit_compile = deps(&p, &unit, v, Scope::Main, COMPILE, [owner]);
    assert_eq!(names(&unit_compile), ["kotlin-stdlib", "runtime", ":lib", ":other", ":store"]);
    let root_deps = library_device_deps(&p, lib, v, RUNTIME, "Runtime");
    let items = Graph::resolve((PROJECT.into(), lib.path.as_str().into()), side("root", "", root_deps),
        &source, &Request::android(Use::Runtime, "debug", &[]), &Rules::default()).unwrap();
    let order: Vec<String> = items.iter().filter(|i| !i.root && !i.files.is_empty()).map(|i| {
        if &*i.id.0 == PROJECT { i.id.1.to_string() } else { format!("{}:{}:{}", i.id.0, i.id.1, i.version) }
    }).collect();
    // Matches Gradle's debugAndroidTestRuntimeClasspath: :lib first (same component as root),
    // then androidTestImplementation (mockito-android), then :store pulled ahead of transitive
    // mockito-core because debugAndroidTestImplementation includes metro:runtime, and runtime-jvm
    // ahead of :other.
    assert_eq!(order, [
        ":lib",
        "org.mockito:mockito-android:5.13.0",
        ":store",
        "org.mockito:mockito-core:5.13.0",
        "dev.zacsweers.metro:runtime-jvm:1.6.0",
        ":other",
        "org.jetbrains.kotlin:kotlin-stdlib:2.3.0",
    ]);

    // addLibraries false suppresses Metro's automatic AndroidTest runtime injection.
    w("lib/tandoor.xdl", br#"androidLibrary {
  namespace "a.lib"
  metro { version "1.6.0", addLibraries false }
  dependencies { implementation [:projects.other, :projects.store] }
  testDependencies { device { implementation ["org.mockito:mockito-android:5.13.0"] } }
}
"#);
    let p_no_lib = tandoor_xdl::load(&root, &[]).unwrap();
    let lib_no_lib = p_no_lib.module(":lib").unwrap();
    assert!(metro_in(lib_no_lib, &lib_no_lib.variants()[0], "AndroidTest").is_none());
    crate::files::remove(&root).unwrap();
}

#[cfg(test)]
mod source_tool_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn kmp_device_tests_select_junit4_for_common_test_only_on_device_paths() {
        let root = folder();
        crate::files::write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.4.21" } }"#).unwrap();
        crate::files::write(&root.join("lib/tandoor.xdl"), br#"kmpLibrary {
            android { namespace "sample.lib", compileSdk 36, minSdk 26, deviceTest true,
                      deviceRunner "androidx.test.runner.AndroidJUnitRunner" }
            commonTest { implementation ["org.jetbrains.kotlin:kotlin-test:2.4.21"] }
        }"#).unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap_or_else(|e| panic!("{e:?}"));
        let mut m = p.module(":lib").unwrap().clone();
        let v = m.variants().remove(0);
        let junit = |module: &Module, scope, buckets| deps(&p, module, &v, scope, buckets, None)
            .iter().any(|d| d.capabilities.iter().any(|(_, name)| &**name == "kotlin-test-framework-junit"));
        assert!(junit(&m, Scope::Device, COMPILE));
        assert!(junit(&m, Scope::Device, RUNTIME));
        assert!(!junit(&m, Scope::Main, COMPILE));
        m.testing.runner = None;
        assert!(!junit(&m, Scope::Device, COMPILE));
        crate::files::remove(&root).unwrap();
    }

    fn project(root: &Path, top: &str, module: &str) -> Project {
        crate::files::write(&root.join("tandoor.xdl"), format!("project {{\n  name \"x\"\n  tools {{ kotlin \"2.3.0\" }}\n  repositories [{{ url \"file://{}/repo\" }}]\n  {top}\n}}\n", root.display()).as_bytes()).unwrap();
        crate::files::write(&root.join("m/tandoor.xdl"), format!("jvmLibrary {{\n  java 17\n  {module}\n}}\n").as_bytes()).unwrap();
        tandoor_xdl::load(root, &[]).unwrap_or_else(|e| panic!("{e:?}"))
    }
    fn publish(root: &Path, id: &str, on: &[&str]) {
        let [g, n, v] = id.split(':').collect::<Vec<_>>()[..] else { panic!() };
        let on: String = on.iter().map(|d| { let [g, n, v] = d.split(':').collect::<Vec<_>>()[..] else { panic!() }; format!("<dependency><groupId>{g}</groupId><artifactId>{n}</artifactId><version>{v}</version></dependency>") }).collect();
        let at = root.join("repo").join(g.replace('.', "/")).join(n).join(v).join(format!("{n}-{v}"));
        crate::files::write(&at.with_file_name(format!("{n}-{v}.pom")), format!("<project><groupId>{g}</groupId><artifactId>{n}</artifactId><version>{v}</version><dependencies>{on}</dependencies></project>").as_bytes()).unwrap();
        crate::files::write(&at.with_file_name(format!("{n}-{v}.jar")), id.as_bytes()).unwrap();
    }
    fn folder() -> PathBuf { std::env::temp_dir().join(format!("tandoor-tools-{}", crate::files::unique())) }
    /// The list that a graph for this module gives, with the rules of the project.
    fn graph(p: &Project, root: &Path) -> Vec<String> {
        let mut source = Repos::new(vec![Repo::new("test", &format!("file://{}/repo", root.display()))], Net::new(false, vec![]), &root.join("metadata"), None, HashMap::new());
        source.metadata = component_rules(p);
        let m = p.module(":m").unwrap();
        let on = deps(p, m, &m.variants()[0], Scope::Main, RUNTIME, None).into_iter().filter(|d| &*d.group != "org.jetbrains.kotlin").collect();
        let l = Graph::resolve((PROJECT.into(), ":m".into()), side("root", "", on), &source, &Request::jvm(Use::Runtime, 17), &rules(p, None)).unwrap();
        l.iter().filter(|i| &*i.id.0 != PROJECT).map(|i| format!("{}:{}:{}", i.id.0, i.id.1, i.version)).collect()
    }

    #[test]
    fn metadata_rules_change_the_graph_like_right_metadata_would() {
        let d = folder();
        publish(&d, "t:lib:1", &["t:junk:1", "t:core:1"]);
        for id in ["t:junk:1", "t:needed:1", "t:core:1", "t:core:2", "t:extra:1", "t:extra:2"] { publish(&d, id, &[]); }
        let uses = r#"dependencies { implementation ["t:lib:1", "t:core:2", "t:extra:1"] }"#;
        assert_eq!(graph(&project(&d, "", uses), &d), ["t:lib:1", "t:core:2", "t:extra:1", "t:junk:1"]);
        let edge = project(&d, r#"metadataRules [{ module "t:lib", addDependency ["t:needed:1"], removeDependency ["t:junk"] }]"#, uses);
        assert_eq!(graph(&edge, &d), ["t:lib:1", "t:core:2", "t:extra:1", "t:needed:1"]);
        let align = project(&d, r#"metadataRules [{ module "t:core", alignGroup "t" }, { module "t:extra", alignGroup "t" }]"#, uses);
        assert_eq!(aligned(&align), [["t:core", "t:extra"]]);
        assert_eq!(graph(&align, &d), ["t:lib:1", "t:core:2", "t:extra:2", "t:junk:1"]);
        // A lock from before the rule, or for another one, no longer fits.
        let mut lock = Lock::default();
        lock.note(&project(&d, "", uses));
        assert!(lock.stale(&edge).is_some());
        lock.note(&edge);
        assert_eq!(lock.stale(&edge), None);
        assert!(lock.stale(&align).is_some());
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn strict_deps_is_local_to_main_and_invalidates_only_opted_in_locks() {
        let d = folder();
        let plain = project(&d, "", "");
        let mut lock = Lock::default();
        lock.note(&plain);
        assert_eq!(lock.stale(&project(&d, "", "strictDeps false")), None);
        let defaults = "defaults [Module { strictDeps true }]";
        let strict = project(&d, defaults, "");
        let m = strict.module(":m").unwrap();
        assert!(m.features.strict_deps);
        assert!(!m.unit_tests().features.strict_deps);
        assert!(!m.test_fixtures().features.strict_deps);
        assert!(lock.stale(&strict).unwrap().contains(":m"));
        assert_eq!(lock.stale(&project(&d, defaults, "strictDeps false")), None);
        lock.note(&strict);
        assert!(lock.stale(&plain).unwrap().contains(":m"));
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn strict_compile_follows_fileless_redirects_and_keeps_direct_pom_children() {
        let item = |name: &str, files, deps| {
            let mut variant = side("compile", "java-api", vec![]);
            variant.files = files;
            let component = Arc::new(Component { variants: vec![variant], from: 0 });
            Item { id: ("fixture".into(), name.into()), version: "1".into(), component, variant: 0,
                files: vec![], deps, through: true, root: name == "root" }
        };
        let pom = || Files::Packaging("jar".into());
        let graph = [
            item("root", Files::None, vec![1, 4]),
            item("redirect", Files::None, vec![2]),
            item("direct", pom(), vec![3, 4]),
            item("transitive", pom(), vec![]),
            item("also-direct", pom(), vec![]),
        ];
        let found = strict_compile(&graph, |i| (&*i.id.1 != "redirect").then_some(&*i.id.1)).unwrap();
        assert_eq!(found, HashSet::from(["direct".into(), "also-direct".into()]));
        assert!(strict_compile(&graph[1..], |_| None).is_err());
    }

    #[test]
    fn compiler_plugins_are_pinned_outside_the_application_graph() {
        let d = folder();
        let text = r#"compilerPlugins [
            { id "p", dep "a:plugin:1", options ["annotation=Open"] },
            { id "local", jar "tools/local.jar" },
        ]"#;
        let p = project(&d, "", text);
        let jar = d.join("m/tools/local.jar");
        crate::files::write(&jar, b"one").unwrap();
        assert!(graph(&p, &d).is_empty());
        let tools = independent_tools(&p);
        let (key, (m, deps)) = tools.first_key_value().unwrap();
        assert_eq!(tools.len(), 1);
        assert!(!crate::lock::for_sources(key));
        assert_eq!(deps.len(), 1);
        assert_eq!(&*deps[0].name, "plugin");
        let mut lock = Lock::default();
        assert!(lock.pin_plugins(&p).is_err());
        lock.libraries.insert("a:plugin:1".into(), vec![Entry { file: "plugin-1.jar".into(), sum: "0".repeat(64), from: "repo".into(), at: None }]);
        lock.lists.insert(format!("tool {key}"), vec!["a:plugin:1".into()]);
        lock.pin_plugins(&p).unwrap();
        lock.note(&p);
        let lock = Lock::parse(&lock.text()).unwrap();
        assert_eq!(lock.list(&crate::lock::local_plugin(&m.unit_tests(), "local")), [crate::files::sha256(&jar).unwrap()]);
        assert_eq!(lock.stale(&p), None);
        assert_eq!(lock.stale(&project(&d, "", &text.replace("annotation=Open", "annotation=Other"))), None);
        assert!(lock.stale(&project(&d, "", &text.replace("a:plugin:1", "a:plugin:2"))).is_some());
        crate::files::write(&jar, b"two").unwrap();
        assert!(lock.stale(&p).unwrap().contains("tools/local.jar changed"));
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn tools_for_sources_have_lists_of_their_own() {
        use crate::lock::{for_sources, detekt, detekt_plugins, ktlint};
        let d = folder();
        let of = |tools: &str| project(&d, "", tools);
        let plain = of("");
        assert!(independent_tools(&plain).is_empty());
        let mut before = Lock::default();
        before.note(&plain);
        let both = "ktlint { version \"1.8.0\", ruleSets [\"a:r:1\"] }\n  detekt { version \"1.23.8\", plugins [\"a:p:1\"] }";
        let p = of(both);
        let f = &p.module(":m").unwrap().features;
        let (k, t) = (f.ktlint.as_ref().unwrap(), f.detekt.as_ref().unwrap());
        let all = independent_tools(&p);
        let said: BTreeMap<&str, Vec<String>> = all.iter().map(|(n, (_, l))| (n.as_str(), l.iter().map(|d| format!("{}:{}", d.group, d.name)).collect())).collect();
        assert_eq!(said, BTreeMap::from([
            (ktlint(k).as_str(), vec!["com.pinterest.ktlint:ktlint-cli".to_string(), "a:r".into()]),
            (detekt(t).as_str(), vec!["io.gitlab.arturbosch.detekt:detekt-cli".to_string()]),
            (detekt_plugins(t).unwrap().as_str(), vec!["a:p".to_string()]),
        ]));
        // A build has nothing to do with them.
        assert!(all.keys().all(|n| for_sources(n)) && !for_sources("kotlin") && !for_sources("aapt2"));
        assert!(before.stale(&p).unwrap().contains(":m"));
        let mut lock = Lock::default();
        lock.note(&p);
        assert_eq!(lock.stale(&p), None);
        for (a, b) in [("1.8.0", "1.7.1"), ("a:r:1", "a:r:2"), ("1.23.8", "1.23.7"), ("a:p:1", "a:p:2")] { assert!(lock.stale(&of(&both.replace(a, b))).is_some(), "{a} -> {b}"); }
        // Which files they read and how strict they are changes no library.
        assert_eq!(lock.stale(&of(&both.replace("ruleSets", "exclude [\"x/**\"], ruleSets").replace("plugins", "allRules true, plugins"))), None);
        crate::files::remove(&d).unwrap();
    }

    #[test]
    fn rule_sets_must_not_bring_another_ktlint() {
        let d = folder();
        for v in ["1.7.1", "1.8.0"] { publish(&d, &format!("{KTLINT}:ktlint-cli:{v}"), &[&format!("{KTLINT}:ktlint-core:{v}")]); publish(&d, &format!("{KTLINT}:ktlint-core:{v}"), &[]); }
        publish(&d, "a:rules:1", &[&format!("{KTLINT}:ktlint-core:1.8.0")]);
        let check = |version: &str| {
            let p = project(&d, "", &format!("ktlint {{ version \"{version}\", ruleSets [\"a:rules:1\"] }}"));
            let (_, (m, on)) = independent_tools(&p).into_iter().next().unwrap();
            let source = Repos::new(vec![Repo::new("test", &format!("file://{}/repo", d.display()))], Net::new(false, vec![]), &d.join("metadata"), None, HashMap::new());
            let l = Graph::resolve((PROJECT.into(), ":m".into()), side("root", "", on), &source, &Request::jvm(Use::Runtime, 21), &Rules::default()).unwrap();
            check_ktlint(m, &l)
        };
        assert_eq!(check("1.8.0"), Ok(()));
        assert!(check("1.7.1").unwrap_err().contains("the rule sets need ktlint 1.8.0, and `ktlint` asks for 1.7.1"));
        crate::files::remove(&d).unwrap();
    }
}
