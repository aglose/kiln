//! Resolves everything that `import/model.init.gradle` exported from a Gradle build again, and compares: the same libraries, versions, files and order.
//! `oracle model.json gradle-cache meta-dir [online]`
use tandoor_resolve::{choose::{Request, Use}, graph::{Graph, Item}, model::*, net::Net, repos::{Repo, Repos, CENTRAL, GOOGLE, PLUGINS}};
use serde_json::Value;
use std::{collections::{BTreeMap, HashMap, HashSet}, path::Path, sync::Arc, time::Instant};

fn cap(s: &str) -> String { let mut c = s.chars(); c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str()) }
fn s(v: &Value) -> &str { v.as_str().unwrap_or("") }
struct M<'a> { m: &'a Value, path: &'a str, jvm: bool, variant: String, sets: Vec<String>, kotlin: String }
impl M<'_> {
    fn names(&self, scopes: &[&str], extra: &str) -> Vec<String> { let mut l: Vec<String> = self.sets.iter().flat_map(|p| scopes.iter().map(move |s| if p.is_empty() { s.to_string() } else { format!("{p}{}", cap(s)) })).collect(); if !extra.is_empty() { l.push(if self.jvm { extra[..1].to_lowercase() + &extra[1..] } else { format!("{}{extra}", self.variant) }); } l.sort(); l }
    fn deps(&self, names: &[String]) -> Vec<Dep> {
        let mut out = vec![]; let std = |c: &str| self.m["declared"][c].as_array().into_iter().flatten().any(|d| ["", "-jdk7", "-jdk8"].iter().any(|e| s(&d["lib"]).starts_with(&format!("org.jetbrains.kotlin:kotlin-stdlib{e}:"))));
        for n in names {
            for d in self.m["declared"][n.as_str()].as_array().into_iter().flatten() {
                if let Some(m) = d["module"].as_str() { out.push(Dep { group: PROJECT.into(), name: m.into(), version: Want::of("local"), ..Default::default() }); continue; } let Some(l) = d["lib"].as_str() else { continue };
                let p: Vec<&str> = l.splitn(3, ':').collect(); let bom = d["bom"] == true; let jacoco = p[1] == "org.jacoco.agent";
                out.push(Dep { group: p[0].into(), name: p[1].into(), version: Want::of(p.get(2).unwrap_or(&"")), endorse: bom, force: jacoco, attributes: if bom { vec![(CATEGORY.into(), "platform".into())] } else { vec![] }, exclude: d["exclude"].as_array().into_iter().flatten().map(|x| { let (g, n) = s(x).split_once(':').unwrap(); let a = |x: &str| -> Text { if x == "null" { "*" } else { x }.into() }; (a(g), a(n)) }).collect(),
                    files: if jacoco { vec![Named { name: p[1].into(), extension: "jar".into(), kind: "jar".into(), classifier: Some("runtime".into()) }] } else { vec![] }, ..Default::default() });
            }
            // Kotlin's plugin adds this after the export has looked.
            if self.jvm && n == "api" && !["api", "implementation", "compileOnly", "runtimeOnly"].iter().any(|c| std(c)) { out.push(Dep { group: "org.jetbrains.kotlin".into(), name: "kotlin-stdlib".into(), version: Want::of(&self.kotlin), ..Default::default() }); }
        }
        out
    }
}
fn variant(name: &str, usage: &str, deps: Vec<Dep>) -> Variant { Variant { name: name.into(), attributes: if usage.is_empty() { vec![] } else { vec![(USAGE.into(), usage.into())] }, capabilities: vec![], deps, files: if usage.is_empty() { Files::None } else { Files::Listed(vec![("module.jar".into(), "module.jar".into(), None)]) }, elsewhere: false, exclude: vec![] } }

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect(); let doc: Value = serde_json::from_slice(&std::fs::read(&a[0]).unwrap()).unwrap(); let v = s(&doc["variant"]).to_string(); let online = a.get(3).is_some();
    let kotlin = doc["modules"].as_array().unwrap().iter().flat_map(|m| m["declared"]["api"].as_array().into_iter().flatten()).filter_map(|d| s(&d["lib"]).strip_prefix("org.jetbrains.kotlin:kotlin-stdlib:")).next().unwrap_or("2.3.0").to_string();
    let ms: Vec<M> = doc["modules"].as_array().unwrap().iter().filter(|m| !m["declared"].is_null()).map(|m| { let jvm = m["kind"] == "jvmLibrary"; let own = m["variant"].as_str().unwrap_or("").to_string();
        let fl: Vec<&str> = m["android"]["flavors"].as_array().into_iter().flatten().map(|f| s(&f["name"])).filter(|f| own.to_lowercase().contains(&f.to_lowercase())).collect(); let ty = m["android"]["buildTypes"].as_array().into_iter().flatten().map(|b| s(&b["name"])).find(|b| own.to_lowercase().ends_with(&b.to_lowercase())).unwrap_or("");
        let mut sets = vec![String::new()]; if !jvm { sets.extend(fl.iter().map(|f| f.to_string())); sets.push(ty.into()); if !fl.is_empty() { sets.push(own.clone()); } } sets.dedup(); M { m, path: s(&m["path"]), jvm, variant: if own.is_empty() { v.clone() } else { own }, sets, kotlin: kotlin.clone() } }).collect();
    let mut projects = HashMap::new(); for m in &ms { projects.insert((PROJECT.into(), Text::from(m.path)), Arc::new(Component { from: usize::MAX, variants: vec![variant("api", "java-api", m.deps(&m.names(&["api", "compileOnlyApi"], ""))), variant("runtime", "java-runtime", m.deps(&m.names(&["api", "implementation", "runtimeOnly"], "RuntimeClasspath")))] })); }
    let r = Repos::new(vec![Repo::new("google", GOOGLE), Repo::new("central", CENTRAL), Repo::new("plugins", PLUGINS)], Net::new(!online, vec![]), Path::new(&a[2]), Some(a[1].clone().into()), projects);
    let mut jobs = vec![]; for m in &ms { for k in ["compile", "runtime", "processors", "desugarLib"] { if m.m[k].as_array().is_some_and(|l| !l.is_empty()) { jobs.push((m, k)); } } }
    let rules = Default::default(); let t = Instant::now(); let mut steps = 0;
    let got: Vec<Result<Vec<Item>, Vec<String>>> = r.run(16, || jobs.iter().map(|(m, k)| {
        let (names, req) = match *k {
            "compile" => (m.names(&["api", "implementation", "compileOnly", "compileOnlyApi"], "CompileClasspath"), if m.jvm { Request::jvm(Use::Compile, 17) } else { Request::android(Use::Compile, "debug", &[]) }),
            "runtime" => (m.names(&["api", "implementation", "runtimeOnly"], "RuntimeClasspath"), Request::android(Use::Runtime, "debug", &[])),
            "processors" => (m.names(&["ksp"], ""), Request::nothing()), _ => (vec!["coreLibraryDesugaring".into()], Request::nothing()) };
        let x = Graph::resolve((PROJECT.into(), m.path.into()), variant("root", "", m.deps(&names)), &r, &req, &rules); steps += 1; x
    }).collect());
    let took = t.elapsed(); let (mut same, mut bad) = (0, 0); let mut sums: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for ((m, k), g) in jobs.iter().zip(&got) {
        let mut say = vec![]; let want = m.m[*k].as_array().unwrap(); let e = sums.entry(k).or_default(); e.0 += 1;
        match g { Err(e) => say.extend(e.iter().take(5).cloned()), Ok(l) => {
            let name = |i: &Item| if &*i.id.0 == PROJECT { i.id.1.to_string() } else { format!("{}:{}:{}", i.id.0, i.id.1, i.version) };
            let mut w: Vec<(u64, String)> = want.iter().filter(|x| x["rank"].is_u64() && x["local"].is_null()).map(|x| (x["rank"].as_u64().unwrap(), x["module"].as_str().or(x["lib"].as_str()).unwrap().to_string())).collect(); w.sort(); let w: Vec<String> = w.into_iter().map(|x| x.1).collect(); let mut n: Vec<String> = vec![]; for i in l { if i.files.is_empty() || i.root { continue; } let x = name(i); if !n.contains(&x) { n.push(x); } }
            let (hw, hn): (HashSet<_>, HashSet<_>) = (w.iter().collect(), n.iter().collect()); let miss: Vec<_> = w.iter().filter(|x| !hn.contains(x)).collect(); let extra: Vec<_> = n.iter().filter(|x| !hw.contains(x)).collect();
            if !miss.is_empty() || !extra.is_empty() { say.push(format!("missing {:?}, too many {:?}", &miss[..miss.len().min(6)], &extra[..extra.len().min(6)])); } else if w != n { let i = (0..w.len()).find(|&i| w[i] != n[i]).unwrap(); say.push(format!("order differs at {i} of {}: {} instead of {}", w.len(), n[i], w[i])); }
            for x in want { let Some(lib) = x["lib"].as_str().filter(|_| x["local"].is_null()) else { continue }; let mut f: Vec<&str> = x["files"].as_array().unwrap().iter().map(|f| s(f).rsplit('/').next().unwrap()).collect(); let mut seen = HashSet::new(); f.retain(|x| seen.insert(*x));
                let mine: Vec<&Item> = l.iter().filter(|i| name(i) == lib).collect(); let h: Vec<&str> = mine.iter().flat_map(|i| i.files.iter().map(|f| &*f.name)).collect(); if !mine.is_empty() && f != h { say.push(format!("{lib}: files {h:?} instead of {f:?}")); }
                let mut d: Vec<String> = mine.iter().flat_map(|i| i.deps.iter().map(|&t| name(&l[t]))).collect(); let mut seen = HashSet::new(); d.retain(|x| seen.insert(x.clone())); if let Some(wd) = x["deps"].as_array() { if !mine.is_empty() && wd.iter().map(s).ne(d.iter().map(String::as_str)) { say.push(format!("{lib}: uses {d:?} instead of {wd:?}")); } } }
        } }
        if say.is_empty() { same += 1; e.1 += 1; } else { bad += 1; println!("{} {k}:", m.path); for x in say.iter().take(8) { println!("   {}", x.chars().take(700).collect::<String>()); } }
    }
    println!("{same} of {} class paths are the same {sums:?}; {bad} are not; {:.0} ms, {:?} requests and bytes", same + bad, took.as_secs_f64() * 1000.0, r.requests());
    std::process::exit((bad > 0) as i32);
}
