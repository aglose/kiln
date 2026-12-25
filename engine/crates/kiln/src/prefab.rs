//! The Prefab packages in the AARs a module compiles against, made known to CMake and `ndk-build`.
use crate::{engine::{android, hash, s, Engine, Res}, files::{list, put, remove}};
use kiln_android::prefab::{self, Made, Package, Want};
use kiln_xdl::project::Module;
use std::path::Path;

/// What a module finds, and a text that changes with it.
#[derive(Default)]
pub struct Found { pub packages: Vec<Package>, pub key: Vec<String> }

impl Engine {
    /// Those in the libraries of the module's compile class path, as Android's plugin does it.
    pub fn prefab(&self, m: &Module) -> Res<Found> {
        let mut found = Found::default();
        if !m.features.prefab { return Ok(found); }
        for name in self.libs("compile", m).iter().filter(|n| !n.starts_with(':')) {
            let files = match name.strip_prefix("./") {
                Some(f) => vec![self.p.root.join(f)],
                None => self.lock.files(name, &self.store)?,
            };
            for aar in files.iter().filter(|f| f.extension().is_some_and(|e| e == "aar")) {
                // Not beside the rest of the AAR: that folder may be older than this feature.
                let sum = self.sum(name);
                let dir = self.shared("prefab", &sum, |d| android(prefab::unpack(aar, d)))?;
                if let Some(p) = android(prefab::load(&dir)).map_err(|e| format!("{name}: {e}"))? {
                    found.packages.push(p);
                    found.key.extend([sum, s(&dir)]);
                }
            }
        }
        Ok(found)
    }
    /// Writes the files for one kind of processor into `to`, and nothing else stays there. The second value stands for their content.
    pub fn prefab_files(&self, m: &Module, found: &Found, want: &Want, ndk_build: bool, to: &Path) -> Res<(Made, String)> {
        if found.packages.is_empty() { remove(to)?; return Ok(Default::default()); }
        if !prefab::knows_stl(want.stl) { return Err(format!("{}: {:?} is no C++ library that Prefab knows", m.path, want.stl)); }
        let made = android(if ndk_build { prefab::ndk_build(&found.packages, want) } else { prefab::cmake(&found.packages, want) }).map_err(|e| format!("{}: {e}", m.path))?;
        for f in list(to, &|_| true) { if !made.files.keys().any(|n| to.join(n) == f) { remove(&f)?; } }
        for (name, text) in &made.files { put(&to.join(name), text.as_bytes())?; }
        self.notes.lock().unwrap().extend(made.skipped.iter().map(|w| format!("{}: {w}", m.path)));
        let key = hash(made.files.iter().flat_map(|(n, t)| [n, t])); Ok((made, key))
    }
}

/// What was left out often is why a build fails.
pub fn explain(made: &Made) -> impl Fn(String) -> String + '_ {
    |e| if made.skipped.is_empty() { e } else { format!("{e}\n{}", made.skipped.join("\n")) }
}
/// The major version, from one like 27.1.12297006.
pub fn major(ndk: &str) -> i64 { ndk.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0) }
