//! What one build file cannot see: whether the modules fit each other.

use crate::diag::{mean, Diag};
use crate::project::{Dependency, Module, ModuleKind, On, Place, Project, Scope};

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
    cycles(p, &mut out);
    out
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
