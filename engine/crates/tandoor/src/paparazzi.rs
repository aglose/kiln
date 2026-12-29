//! Tests that render with Paparazzi: the list of resources its Gradle plugin prepares, layoutlib, and the changed class of androidx.core.
//! [`tandoor_xdl::paparazzi`] says which versions, and what an import must show before a project gets this.
use crate::{engine::{android, hash, s, Engine, Res}, files::{err, put, remove}, lock::{self, Lock}, worker::Msg};
use tandoor_android::{aar, apk, assets, rclass, symbols::Table, zip::Archive};
use tandoor_xdl::{paparazzi as known, project::{AndroidPlugin, Module, ModuleKind, Project}};
use serde::Serialize;
use std::{fs, path::{Component, Path, PathBuf}};

/// The class that looks for fonts below `res/`, which Paparazzi's folders are not.
const FONTS: &str = "androidx/core/content/res/ResourcesCompat.class";

/// What Paparazzi's plugin writes for the test process, in its order of keys.
#[derive(Serialize, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Config {
    main_package: String,
    target_sdk_version: String,
    resource_package_names: Vec<String>,
    /// The weakest first.
    project_resource_dirs: Vec<String>,
    /// The strongest first.
    module_resource_dirs: Vec<String>,
    aar_exploded_dirs: Vec<String>,
    project_asset_dirs: Vec<String>,
    aar_asset_dirs: Vec<String>,
}

/// The classifier of layoutlib's native part for this computer.
pub fn host() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) { ("macos", "aarch64") => "mac-arm", ("macos", _) => "mac", _ => "linux" }
}
/// layoutlib as this computer needs it: its native part, and the resources of Android.
pub fn layoutlib() -> [String; 2] { [format!("{}:{}", known::LAYOUTLIB_RUNTIME, host()), known::LAYOUTLIB_RESOURCES.0.into()] }

/// Android dependencies in Paparazzi order, including modules without an R class.
pub fn inputs<'a>(p: &Project, lock: &Lock, list: &'a [String]) -> Vec<&'a str> {
    list.iter().filter(|n| match p.module(n) {
        Some(m) => m.android.is_some(),
        None => lock.libraries.get(*n).is_some_and(|l| l.iter().any(|e| e.file.ends_with(".aar"))),
    }).map(String::as_str).collect()
}

/// Why the resources of a library cannot be given to Paparazzi as its plugin would.
pub fn unsupported(p: &Project, lock: &Lock, m: &Module, variant: &str) -> Option<String> {
    if m.kind != ModuleKind::AndroidLibrary || m.kotlin.kmp.is_some() { return Some("Paparazzi is supported in Android libraries only".into()); }
    if p.android_plugin != AndroidPlugin::V9_5_3 { return Some(format!("Paparazzi needs Android plugin {}", known::AGP)); }
    if !m.android.as_ref().is_some_and(|a| a.android_resources) { return Some("Paparazzi needs the module's Android resources".into()); }
    let own = m.android.as_ref().unwrap();
    if own.licensee_asset.is_some() || m.features.compose_resources.is_some() || !m.variants().iter().filter(|v| v.name == variant).all(|v| own.generated_assets_for(v).is_empty()) {
        return Some("Paparazzi is not supported in a module that generates its own assets".into());
    }
    let list = lock.list(&lock::key("paparazzi", &m.path, variant));
    for n in std::iter::once(&m.path).chain(list) {
        if n.starts_with("./") && n.ends_with(".aar") { return Some(format!("Paparazzi is not supported with the local library {n}")); }
        let Some(x) = p.module(n) else { continue };
        if x.fixtures_of.is_some() { return Some(format!("Paparazzi is not supported with the test fixtures {n}")); }
        // Their layouts are other files than those in the source folders.
        if x.features.data_binding.is_some() { return Some(format!("Paparazzi is not supported with data binding in {n}")); }
        if x.android.is_some() && x.kotlin.kmp.is_some() { return Some(format!("Paparazzi is not supported with the multiplatform library {n}")); }
    }
    None
}

/// `to` as seen from the folder `from`, if both are in the project.
fn relative(root: &Path, from: &Path, to: &Path) -> String {
    if !to.starts_with(root) || !from.starts_with(root) { return s(to); }
    let (a, b): (Vec<Component>, Vec<Component>) = (from.components().collect(), to.components().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let path: PathBuf = std::iter::repeat_n(Component::ParentDir, a.len() - same).chain(b[same..].iter().copied()).collect();
    s(&path)
}

impl Engine {
    /// Writes the list of resources. Gives the system properties of the test process and what stands for all that they name.
    pub fn paparazzi(&self, t: &Module, m: &Module) -> Res<(Vec<(String, String)>, Vec<String>)> {
        let variant = self.variant(m).name;
        if let Some(why) = unsupported(&self.p, &self.lock, m, &variant) { return Err(format!("{}: {why}", m.path)); }
        let (runtime, sum) = known::RUNTIME;
        if !self.libs("runtime", t).iter().any(|n| n == runtime) || !self.lock.libraries.get(runtime).is_some_and(|l| l.len() == 1 && l[0].sum == sum) {
            return Err(format!("{}: Paparazzi's tests need the reviewed {runtime} on their class path", m.path));
        }
        let (at, dir) = (self.at(&t.path).join("paparazzi"), self.p.root.join(&m.dir));
        let a = self.a(m)?;
        let mut k = vec![];
        let folder = |d: &Path, k: &mut Vec<String>| -> Res {
            k.push(s(d));
            k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()]));
            Ok(())
        };
        let near = |d: &Path| relative(&self.p.root, &dir, d);
        let mut c = Config { main_package: a.namespace.clone(), target_sdk_version: m.testing.target_sdk.unwrap_or(a.compile_sdk).to_string(), ..Default::default() };
        c.resource_package_names.push(a.namespace.clone());
        // Gradle keeps the library's own declared locations even after the last file is deleted.
        let declared = |kind, generated| self.declared_folders(m, kind, self.sets(m)).into_iter().chain(self.step_dirs(m, generated));
        for d in declared("res", "generatedResources").chain(self.generated_res(m)?) { folder(&d, &mut k)?; c.project_resource_dirs.push(near(&d)); }
        for d in declared("assets", "generatedAssets") { folder(&d, &mut k)?; c.project_asset_dirs.push(near(&d)); }
        // Android's plugin merges the folders of a module, and the strongest file wins.
        let mut layers = vec![];
        let store = |d: &Path| s(d.strip_prefix(&self.store.dir).unwrap_or(d));
        for n in inputs(&self.p, &self.lock, self.libs("paparazzi", m)) {
            if n.starts_with(':') {
                let x = self.module(n)?;
                let android = self.a(x)?;
                if android.android_resources {
                    c.resource_package_names.push(android.namespace.clone());
                    for d in self.folders(x, "res").into_iter().chain(self.generated_res(x)?).rev() { folder(&d, &mut k)?; c.module_resource_dirs.push(near(&d)); }
                }
                let dirs = self.module_assets(x)?;
                if dirs.iter().any(|d| !crate::files::list(d, &|_| true).is_empty()) { layers.push((n, dirs)); }
            } else {
                let l = self.library(n)?;
                let Some(l) = &l.1 else { return Err(format!("{n} has no AAR")) };
                k.push(self.sum(n));
                c.resource_package_names.push(l.package.clone());
                c.aar_exploded_dirs.extend(l.res.as_deref().map(store));
                c.aar_asset_dirs.extend(l.assets.as_deref().map(store));
            }
        }
        let to = at.join("assets");
        let mut ak = vec![];
        for (n, dirs) in &layers { ak.push(n.to_string()); for d in dirs { folder(d, &mut ak)?; } c.project_asset_dirs.push(near(&to.join(below(n)))); }
        let assets_key = hash(&ak);
        self.keyed(&format!("{} paparazzi assets", t.path), assets_key.clone(), &[&to], || {
            remove(&to)?;
            fs::create_dir_all(&to).map_err(err(&to))?;
            for (n, dirs) in &layers {
                for e in android(assets::merge(dirs, &[]))? {
                    let b = android(match &e.source { apk::Source::Bytes(b) => Ok(b.clone()), x => x.read() })?;
                    put(&to.join(below(n)).join(e.name.strip_prefix("assets/").unwrap_or(&e.name)), &b)?;
                }
            }
            Ok(vec![])
        })?;
        k.push(assets_key);
        let text = serde_json::to_string_pretty(&c).map_err(|e| e.to_string())?;
        let file = at.join("resources.json");
        put(&file, text.as_bytes())?;
        k.push(text);
        k.extend(layoutlib().iter().map(|n| self.sum(n)));
        let overwrite = t.testing.system_properties.iter().any(|(n, v)| n == "app.cash.paparazzi.overwriteOnMaxPercentDifference" && v == "true");
        let props = [
            ("reportType", "legacy".to_string()), ("test.record", "false".into()), ("test.record.overwriteOnMaxPercentDifference", overwrite.to_string()), ("test.verify", "false".into()),
            ("snapshot.dir", s(&dir.join("src/test/snapshots"))), ("failures.dir", s(&at.join("failures"))), ("test.resources", s(&file)),
            ("project.dir", s(&dir)), ("build.dir", s(&at.join("build"))), ("report.dir", s(&at.join("report"))), ("artifacts.cache.dir", s(&self.store.dir)),
        ];
        Ok((props.map(|(n, v)| (format!("paparazzi.{n}"), v)).into(), k))
    }

    /// Removes what the last run left, and gives layoutlib's folders. Only a test that really runs needs them.
    pub fn paparazzi_begin(&self, t: &Module) -> Res<Vec<(String, String)>> {
        let at = self.at(&t.path).join("paparazzi");
        for d in ["failures", "report", "build"] { remove(&at.join(d))?; }
        fs::create_dir_all(at.join("build")).map_err(err(&at))?;
        let mut out = vec![];
        for (n, what) in layoutlib().iter().zip(["runtime", "resources"]) {
            let d = self.shared("layoutlib", &self.sum(n), |d| {
                let files = self.lock.files(n, &self.store)?;
                let [f] = files.as_slice() else { return Err(format!("{n} must be one JAR: run `tandoor lock`")) };
                android(aar::unpack_all(f, &d.join("files")))
            })?;
            out.push((format!("paparazzi.layoutlib.{what}.root"), s(&d.join("files"))));
        }
        Ok(out)
    }

    /// The classes of a library with Paparazzi's change to `ResourcesCompat`, to stand before the library itself.
    pub fn paparazzi_fonts(&self, t: &Module, library: &str) -> Res<Option<PathBuf>> {
        let jars = &self.library(library)?.0;
        let mut has = vec![];
        for j in jars { if android(Archive::open(j))?.find(FONTS).is_some() { has.push(j); } }
        let [jar] = has.as_slice() else { return if has.is_empty() { Ok(None) } else { Err(format!("{library} has ResourcesCompat twice")) } };
        let (sdk, libs) = (self.sdk(self.a(t)?)?, self.libs("runtime", t));
        let mut k = vec![s(jar), self.tool_sum("paparazzi"), self.hashes.of(&sdk.boot)?.to_hex().to_string()];
        k.extend(libs.iter().filter(|n| !n.starts_with([':', '.'])).map(|n| self.sum(n)));
        let d = self.shared("paparazzi", &hash(k), |d| {
            let mut q = Msg::step("transform").with("paparazzi", "true").with("in", s(jar)).with("out", s(&d.join("classes.jar")));
            for f in self.tool("paparazzi")? { q = q.with("tool", s(&f)); }
            for n in libs.iter().filter(|n| !n.starts_with([':', '.'])) { for j in &self.library(n)?.0 { q = q.with("classpath", s(j)); } }
            for f in &sdk.full { q = q.with("boot", s(f)); }
            self.call(q).map(|_| ())
        })?;
        Ok(Some(d.join("classes.jar")))
    }
    /// A module may not bring the class itself: nothing would change it.
    pub fn paparazzi_module(&self, m: &Module) -> Res {
        if self.class_folders(m).iter().any(|d| d.join(FONTS).is_file()) { return Err(format!("{}: Paparazzi is not supported with a ResourcesCompat class of the project", m.path)); }
        Ok(())
    }

    /// Classes R whose numbers tell the resources apart, as Paparazzi finds the names by them.
    pub fn numbered_r(&self, mods: &[&Module], libs: &[&str]) -> Res<Vec<u8>> {
        let mut own = vec![];
        for x in mods { if let Some(y) = x.android.as_ref().filter(|y| y.android_resources && x.fixtures_of.is_none()) { own.push((y.namespace.clone(), android(Table::read_library(&self.at(&x.path).join("R.txt")))?)); } }
        for l in libs { if let Some(y) = &self.library(l)?.1 { own.push((y.package.clone(), y.r_txt.as_ref().map_or(Ok(Table::default()), |p| android(Table::read_library(p)))?)); } }
        let all = Table::numbered(own.iter().map(|x| &x.1));
        android(rclass::app_jar(&own.iter().map(|x| (x.0.as_str(), &x.1)).collect::<Vec<_>>(), &all, false))
    }
}
fn below(module: &str) -> String { module.trim_start_matches(':').replace(':', "/") }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_relative_within_the_project() {
        let r = |to: &str| relative(Path::new("/p"), Path::new("/p/libs/ui"), Path::new(to));
        assert_eq!(r("/p/libs/ui/src/main/res"), "src/main/res");
        assert_eq!(r("/p/libs/theme/res"), "../theme/res");
        assert_eq!(r("/p/.tandoor/debug"), "../../.tandoor/debug");
        assert_eq!(r("/other/debug"), "/other/debug");
    }

    #[test]
    fn writes_what_the_plugin_writes() {
        let c = Config { main_package: "a.b".into(), target_sdk_version: "36".into(), resource_package_names: vec!["a.b".into(), "c".into()], ..Default::default() };
        assert_eq!(serde_json::to_string_pretty(&c).unwrap(), "{\n  \"mainPackage\": \"a.b\",\n  \"targetSdkVersion\": \"36\",\n  \"resourcePackageNames\": [\n    \"a.b\",\n    \"c\"\n  ],\n  \"projectResourceDirs\": [],\n  \"moduleResourceDirs\": [],\n  \"aarExplodedDirs\": [],\n  \"projectAssetDirs\": [],\n  \"aarAssetDirs\": []\n}");
    }
}
