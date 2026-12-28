//! The Prefab packages in what a module compiles against, made known to CMake and `ndk-build`, and the one it publishes itself.
use crate::{engine::{android, hash, s, Engine, Res}, files::{below, err, list, plain, put, remove}, publish::default_artifact};
use tandoor_android::prefab::{self, Made, Package, Want};
use tandoor_xdl::project::{Module, PrefabModule};
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};

/// What a module finds, and a text that changes with it.
#[derive(Default)]
pub struct Found { pub packages: Vec<Package>, pub key: Vec<String>, /// The names of the files in packages of this project. Those of others are in a folder that is named after their content.
    files: Vec<String> }

/// What a module offers to the native code of others.
pub fn published(m: &Module) -> &[PrefabModule] { m.android.as_ref().filter(|_| !m.is_synthetic()).map_or(&[], |a| &a.prefab_publishing) }

/// The targets whose libraries it publishes. They are built even where the tool would leave them out, such as a static library that nothing links.
/// As with Android's plugin a list of targets must have them: otherwise one that an earlier build has left would be taken for one of this build.
pub fn wanted(m: &Module) -> Res<Vec<&str>> {
    let listed = m.features.native_code.as_ref().map_or(&[][..], |c| &c.targets); let mut all = vec![];
    for x in published(m).iter().filter(|x| !x.header_only) {
        if !listed.is_empty() && !listed.contains(&x.name) { return Err(format!("{}: prefabPublishing \"{}\": its target is not built: add it to `targets` in `nativeCode`", m.path, x.name)); }
        all.push(x.name.as_str());
    }
    Ok(all)
}

pub fn no_target(abi: &str) -> String { format!("no target of that name builds a library for {abi}. Name one that does, or say `headerOnly true`") }

impl Engine {
    /// The libraries of the package as `native` leaves them, in a folder for each of its modules.
    pub fn published_libraries(&self, m: &Module) -> PathBuf { self.at(&m.path).join("native/published") }
    /// Has the folder `prefab`, as it is in the AAR.
    pub fn prefab_dir(&self, m: &Module) -> PathBuf { self.at(&m.path).join("prefab-package") }

    /// Puts aside what the targets made for one kind of processor. `built` gives the library of a target, or None if no target of that name makes one.
    pub fn publish_libraries(&self, m: &Module, want: &Want, built: impl Fn(&str) -> Res<Option<PathBuf>>) -> Res {
        for x in published(m) {
            let said = |e: String| format!("{}: prefabPublishing \"{}\": {e}", m.path, x.name);
            let file = match (x.header_only, built(&x.name).map_err(said)?) {
                (true, None) => continue,
                // Android's plugin takes no notice of `headerOnly` here and publishes the library.
                (true, Some(f)) => return Err(said(format!("it is `headerOnly`, but the target of that name builds {}. Remove `headerOnly`, or give one of them another name", f.display()))),
                (false, None) => return Err(said(no_target(want.abi))),
                (false, Some(f)) => f,
            };
            if !file.is_file() { return Err(said(format!("its target did not make {} for {}", file.display(), want.abi))); }
            let name = file.file_name().unwrap().to_string_lossy().into_owned(); let expected = x.library_name.clone().unwrap_or_else(|| format!("lib{}", x.name));
            let Some((stem, kind @ ("so" | "a"))) = name.rsplit_once('.') else { return Err(said(format!("{name} is no library"))) };
            if stem != expected { return Err(said(format!("its target builds {name}, and users would look for {expected}. Say `libraryName \"{stem}\"`"))); }
            let to = self.published_libraries(m).join(&x.name).join(format!("libs/android.{}", want.abi));
            put(&to.join("abi.json"), android(prefab::abi_json(want, kind == "a")).map_err(said)?.as_bytes())?; put(&to.join(&name), &fs::read(&file).map_err(err(&file))?)?;
        }
        Ok(())
    }
    /// The whole package that goes into the AAR, and that other modules of this project use from here.
    pub fn prefab_package(&self, m: &Module) -> Res {
        let dir = self.prefab_dir(m); let (mut texts, mut copies): (BTreeMap<String, String>, BTreeMap<String, PathBuf>) = Default::default();
        let version = match self.p.publishing(&m.path).and_then(|x| x.version.as_deref()) {
            Some(v) => Some(prefab::package_version(v).ok_or_else(|| format!("{}: a Prefab package needs a version that starts with a number, not \"{v}\"", m.path))?), None => None };
        let bad = |e: String| format!("{}: {e}", m.path);
        texts.insert("prefab.json".into(), android(prefab::package_json(&default_artifact(&self.p, m), version.as_deref())).map_err(bad)?);
        for x in published(m) {
            let at = format!("modules/{}", x.name); texts.insert(format!("{at}/module.json"), android(prefab::module_json(&x.name, x.library_name.as_deref(), &x.export_libraries)).map_err(bad)?);
            let mut from = vec![(self.published_libraries(m).join(&x.name), at.clone())];
            if let Some(h) = &x.headers {
                let d = plain(&self.p.root.join(&m.dir).join(h)); if !d.is_dir() { return Err(format!("{}: prefabPublishing \"{}\" has its headers in {h}, which is no folder", m.path, x.name)); }
                from.push((d, format!("{at}/include")));
            }
            for (d, at) in from { for f in list(&d, &|_| true) { copies.insert(format!("{at}/{}", below(&f, &d)), f); } }
        }
        let mut key = vec![]; for (n, t) in &texts { key.extend([n.clone(), t.clone()]); } for (n, f) in &copies { key.extend([n.clone(), self.hashes.of(f)?.to_hex().to_string()]); }
        self.keyed(&format!("{} prefab", m.path), hash(key), &[&dir], || {
            let to = dir.join("prefab");
            // Also a folder that is empty now would be a module. Otherwise what stays the same keeps its time, so that no one compiles again for it.
            if list(&dir, &|_| true).iter().any(|f| { let n = below(f, &to); !texts.contains_key(&n) && !copies.contains_key(&n) }) { remove(&dir)?; }
            for (n, t) in &texts { put(&to.join(n), t.as_bytes())?; } for (n, f) in &copies { put(&to.join(n), &fs::read(f).map_err(err(f))?)?; }
            android(prefab::load(&dir)).map(|_| vec![])
        }).map(|_| ())
    }
    /// Those in the libraries and modules of the module's compile class path, as Android's plugin does it.
    pub fn prefab(&self, m: &Module) -> Res<Found> {
        let mut found = Found::default();
        if !m.features.prefab { return Ok(found); }
        for name in self.libs("compile", m) {
            if name.starts_with(':') {
                let other = self.module(name)?; if published(other).is_empty() { continue; }
                let dir = self.prefab_dir(other); found.packages.extend(android(prefab::load(&dir)).map_err(|e| format!("{name}: {e}"))?);
                let tree = self.hashes.tree(&dir)?; found.key.push(s(&dir)); found.key.extend(tree.iter().flat_map(|(n, h)| [n.clone(), h.to_hex().to_string()]));
                // Another header may stand before the one that was read, and a build that only looks for newer files would not see it.
                found.files.extend(tree.into_iter().map(|x| x.0)); continue;
            }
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
        let key = hash(made.files.iter().flat_map(|(n, t)| [n, t]).chain(&found.files)); Ok((made, key))
    }
}

/// What was left out often is why a build fails.
pub fn explain(made: &Made) -> impl Fn(String) -> String + '_ {
    |e| if made.skipped.is_empty() { e } else { format!("{e}\n{}", made.skipped.join("\n")) }
}
/// The major version, from one like 27.1.12297006.
pub fn major(ndk: &str) -> i64 { ndk.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0) }
