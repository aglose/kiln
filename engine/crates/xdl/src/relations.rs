//! What one build file cannot see: whether the modules fit each other.

use crate::diag::{mean, Diag};
use crate::project::{Bucket, Dependency, Module, ModuleKind, On, Place, Project, Scope};

pub(crate) fn check(p: &Project) -> Vec<Diag> {
    let mut out = vec![];
    for m in &p.modules {
        if m.kind == ModuleKind::AndroidTest {
            if let Some(app) = m.android.as_ref().and_then(|a| a.tested_app.as_deref()) {
                if app == m.path {
                    out.push(Diag { file: m.file.clone(), line: 1, column: 1, message: format!("{app} cannot test itself"), hint: String::new() });
                } else if let Some(other) = p.module(app) {
                    if other.kind != ModuleKind::AndroidApplication {
                        out.push(Diag { file: m.file.clone(), line: 1, column: 1, message: format!("{} can only test an androidApplication, not {}", m.path, other.path), hint: String::new() });
                    }
                }
            }
        }
        for helper in &m.testing.helpers {
            let On::Module(to) = helper else { continue };
            if *to == m.path {
                out.push(Diag { file: m.file.clone(), line: 1, column: 1, message: format!("{to} cannot be its own device test helper"), hint: String::new() });
            } else if let Some(other) = p.module(to) {
                if other.kind != ModuleKind::AndroidApplication {
                    out.push(Diag { file: m.file.clone(), line: 1, column: 1, message: format!("device test helper {} must be an androidApplication", other.path), hint: String::new() });
                }
            }
        }
        for d in &m.dependencies {
            let On::Module(to) = &d.on else { continue };
            if *to == m.path && d.scope == Scope::Main {
                out.push(at(&d.from, format!("{to} depends on itself"), ""));
            } else if let Some(other) = p.module(to) {
                if d.test_fixtures && other.testing.fixtures.as_ref().is_some_and(|f| !f.enabled) {
                    out.push(at(&d.from, format!("{} has testFixtures disabled", other.path), format!("remove `enabled false` in {}", other.file)));
                }
                pair(m, other, d, &mut out);
            }
        }
    }
    parts(p, &mut out);
    cycles(p, &mut out);
    out
}

/// Dynamic features and asset packs, which an app lists and nobody else can use.
fn parts(p: &Project, out: &mut Vec<Diag>) {
    let plain = |m: &Module, message: String, hint: &str| Diag { file: m.file.clone(), line: 1, column: 1, message, hint: hint.into() };
    for m in &p.modules {
        for d in &m.dependencies {
            let On::Module(to) = &d.on else { continue };
            let Some(other) = p.module(to).filter(|o| o.path != m.path) else { continue };
            if other.is_asset_pack() {
                out.push(at(&d.from, format!("{to} is an asset pack; no module can use its files while it is built"), "take it out here, and name it in `assetPacks` of the app"));
            } else if other.is_feature() {
                let message = if m.is_feature() { format!("{to} is a dynamic feature; Tandoor does not support one that depends on another") } else { format!("{to} is a dynamic feature; no module can depend on it") };
                out.push(at(&d.from, message, "move what both need into the app or a library"));
            }
        }
        if m.is_feature() {
            let apps: Vec<&Module> = p.modules.iter().filter(|a| a.android.as_ref().is_some_and(|a| a.dynamic_features.contains(&m.path))).collect();
            if apps.is_empty() {
                out.push(plain(m, format!("no app has {} in its `dynamicFeatures`", m.path), "a dynamic feature is delivered with the app that lists it"));
            }
            if apps.len() > 1 {
                out.push(plain(m, format!("{} is in the `dynamicFeatures` of more than one app", m.path), "a dynamic feature belongs to one app"));
            }
        }
        let Some(a) = &m.android else { continue };
        let mut names: Vec<(String, &str)> = vec![("base".into(), m.path.as_str())];
        let mut name = |n: &str, of: &Module, out: &mut Vec<Diag>| {
            if let Some(other) = names.iter().find(|x| x.0 == n) {
                out.push(plain(m, format!("{} and {} would both be '{n}' in the bundle of {}", other.1, of.path, m.path), "each part of a bundle needs a name of its own, and 'base' is the app itself"));
            }
            names.push((n.into(), p.module(&of.path).map_or("", |m| &m.path)));
        };
        for path in &a.dynamic_features {
            let Some(f) = p.module(path) else { continue };
            let Some(theirs) = f.android.as_ref().filter(|_| f.is_feature()) else {
                out.push(plain(m, format!("{path} is in `dynamicFeatures` of {} and is not a dynamicFeature", m.path), ""));
                continue;
            };
            name(f.feature_name(), f, out);
            if f.feature_name().is_empty() || !f.feature_name().chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                out.push(plain(f, format!("'{}' cannot be the name of a dynamic feature", f.feature_name()), "use only letters, digits and '_' in the name of its folder"));
            }
            if !f.dependencies.iter().any(|d| d.scope == Scope::Main && d.only.is_none() && d.on == On::Module(m.path.clone())) {
                out.push(plain(f, format!("{path} does not depend on its app {}", m.path), &format!("write `dependencies {{ implementation [:projects{}] }}`", m.path.replace(':', "."))));
            }
            if theirs.min_sdk < a.min_sdk {
                out.push(plain(f, format!("{path} has minSdk {}, and its app {} has {}", theirs.min_sdk, m.path, a.min_sdk), "a dynamic feature cannot run where its app does not"));
            }
            if theirs.desugaring.is_some() && a.desugaring.is_none() {
                out.push(plain(f, format!("{path} has `desugaring`, and its app {} has not", m.path), "the app brings the newer Java functions for all its features; write it there too"));
            }
            // The app's variant decides which one of the feature is taken, as for a library.
            let from = Place { file: m.file.as_str().into(), line: 1, order: (2, Default::default()) };
            pair(m, f, &Dependency { source_set: None, scope: Scope::Main, bucket: Bucket::Implementation, only: None, on: On::Module(path.clone()), test_fixtures: false, exclude: vec![], transitive: true, artifact: None, from, via: None }, out);
        }
        for path in &a.asset_packs {
            let Some(pack) = p.module(path) else { continue };
            match &pack.features.asset_pack {
                Some(x) => name(&x.name, pack, out),
                None => out.push(plain(m, format!("{path} is in `assetPacks` of {} and is not an assetPack", m.path), "")),
            }
        }
        for (what, l) in [("dynamicFeatures", &a.dynamic_features), ("assetPacks", &a.asset_packs)] {
            if let Some(twice) = l.iter().enumerate().find(|(i, x)| l[..*i].contains(x)) {
                out.push(plain(m, format!("{} is twice in `{what}` of {}", twice.1, m.path), ""));
            }
        }
        // Numbers for resources: down from 0x7e before Android 8, and up from 0x80 since.
        let most = if a.min_sdk < 26 { 50 } else { 127 };
        if a.dynamic_features.len() > most {
            out.push(plain(m, format!("{} has {} dynamic features, and at most {most} are possible with minSdk {}", m.path, a.dynamic_features.len(), a.min_sdk), ""));
        }
    }
}

fn at(p: &Place, message: String, hint: impl Into<String>) -> Diag {
    Diag { file: p.file.to_string(), line: p.line, column: 1, message, hint: hint.into() }
}

fn pair(m: &Module, other: &Module, d: &Dependency, out: &mut Vec<Diag>) {
    let Some(theirs) = &other.android else { return };
    if other.kind == ModuleKind::AndroidTest {
        out.push(at(&d.from, format!("{} only has tests; no module can use it", other.path), ""));
        return;
    }
    let Some(mine) = &m.android else {
        out.push(at(&d.from, format!("{} has no Android, so it cannot use the Android module {}", m.path, other.path), "make it an androidLibrary, or move the shared code into a jvmLibrary"));
        return;
    };
    let variant = d.only.as_ref().and_then(|name| {
        if mine.flavors.iter().any(|f| f.name == *name) || mine.build_types.iter().any(|b| b.name == *name) { return None; }
        mine.variants().into_iter().find(|v| v.name == *name)
    });
    for dim in theirs.dimensions() {
        let have: Vec<&str> = theirs.flavors.iter().filter(|f| f.dimension == dim).map(|f| f.name.as_str()).collect();
        let own: Vec<&str> = mine.flavors.iter().filter(|f| f.dimension == dim).map(|f| f.name.as_str()).collect();
        if own.is_empty() {
            let wanted = mine.missing_dimensions.iter().find(|x| x.0 == dim).map_or(&[][..], |x| &x.1);
            if !wanted.iter().any(|w| have.contains(&w.as_str())) {
                let message = format!("{} has the flavors {} in '{dim}', and {} does not say which one it takes", other.path, have.join(", "), m.path);
                out.push(at(&d.from, message, format!("write `missingDimensions [{dim}: [:{}]]` in {}", have[0], m.file)));
            }
        }
        for f in own.iter().filter(|f| !have.contains(f) && (d.only.as_deref().is_none_or(|o| o == **f) || variant.as_ref().is_some_and(|v| v.flavors.iter().any(|n| n == *f)))) {
            let message = format!("{} has flavor '{f}' in '{dim}', and {} has only {}{}", m.path, other.path, have.join(", "), mean(f, &have));
            out.push(at(&d.from, message, ""));
        }
    }
    for b in &mine.build_types {
        let has = |n: &str| theirs.build_types.iter().any(|t| t.name == n);
        if !has(&b.name) && !b.fallbacks.iter().any(|f| has(f)) && (d.only.as_ref().is_none_or(|o| *o == b.name) || variant.as_ref().is_some_and(|v| v.build_type == b.name)) {
            let message = format!("{} has build type '{}', and {} has none of that name", m.path, b.name, other.path);
            out.push(at(&d.from, message, format!("write `fallbacks [:release]` in the build type '{}' of {}", b.name, m.file)));
        }
    }
}

/// The code of modules cannot need each other in a circle; their tests may.
fn cycles(p: &Project, out: &mut Vec<Diag>) {
    let index = |path: &str| p.modules.binary_search_by(|m| m.path.as_str().cmp(path)).ok();
    let edges: Vec<Vec<(usize, &Dependency)>> = p
        .modules
        .iter()
        .map(|m| m.dependencies.iter().filter(|d| d.scope == Scope::Main).filter_map(|d| if let On::Module(to) = &d.on { index(to).map(|i| (i, d)) } else { None }).collect())
        .collect();
    let mut state = vec![0u8; edges.len()];
    fn walk<'p>(i: usize, p: &'p Project, edges: &[Vec<(usize, &'p Dependency)>], state: &mut [u8], path: &mut Vec<usize>, out: &mut Vec<Diag>) {
        state[i] = 1;
        path.push(i);
        for (to, d) in &edges[i] {
            if state[*to] == 0 {
                walk(*to, p, edges, state, path, out);
            } else if state[*to] == 1 && *to != i {
                let from = path.iter().position(|x| x == to).unwrap_or(0);
                let names: Vec<_> = path[from..].iter().chain([to]).map(|&i| p.modules[i].path.as_str()).collect();
                out.push(at(&d.from, format!("modules depend on each other in a circle: {}", names.join(" -> ")), "move what both need into a third module"));
            }
        }
        path.pop();
        state[i] = 2;
    }
    for i in 0..edges.len() {
        if state[i] == 0 {
            walk(i, p, &edges, &mut state, &mut vec![], out);
        }
    }
}
