//! The parts of an application that a store delivers apart from it: dynamic features, which have code and resources, and asset packs, which have only files.
//!
//! A feature is put together like an application of its own, without what its application has already. That is decided by the
//! name of a library and not by its version, as Android's plugin does, so a feature runs with the versions of its application.
use crate::{engine::{android, hash, s, Engine, Res}, files::put, package::Files, symbols::Symbols};
use tandoor_android::{aapt2::{Link, Split}, apk::{self, Entry, Source}, bundle, native, packaging::Rules};
use tandoor_xdl::project::{AssetPack, Module};
use std::{collections::{BTreeMap, HashSet}, path::{Path, PathBuf}};

/// What says that two entries of a class path are the same thing in other versions.
fn same_thing(n: &str) -> String {
    if n.starts_with([':', '.']) { return n.into(); }
    n.split(':').take(2).collect::<Vec<_>>().join(":")
}

/// `delivery` is checked by the schema.
pub fn pack_manifest(package: &str, p: &AssetPack) -> String {
    format!(concat!("<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" xmlns:dist=\"http://schemas.android.com/apk/distribution\" package=\"{}\" split=\"{}\">\n",
        "  <dist:module dist:type=\"asset-pack\">\n    <dist:fusing dist:include=\"true\" />    <dist:delivery>\n      <dist:{}/>\n    </dist:delivery>\n  </dist:module>\n</manifest>\n"), package, p.name, p.delivery)
}

/// The number for the resources of a feature, the same as from Android's plugin. The checks of the build files keep `place` small enough.
fn package_id(min_sdk: i64, place: u8) -> u8 { if min_sdk < 26 { 0x7e - place } else { 0x80 + place } }

/// What a feature brings into a bundle, and a hash of it.
pub struct Part { files: Files, dex: Vec<PathBuf>, layers: Vec<PathBuf>, resources: PathBuf, rest: Option<PathBuf>, symbols: Symbols, pub key: String }

impl Engine {
    /// The dynamic features of an application, in the order that gives their resources their numbers.
    pub fn features(&self, app: &Module) -> Res<Vec<&Module>> {
        if app.is_synthetic() || crate::instrument::target(app).is_some() { return Ok(vec![]); }
        app.android.iter().flat_map(|a| &a.dynamic_features).map(|n| self.module(n)).collect()
    }
    /// The application that lists a feature. None for everything else.
    pub fn base_of(&self, m: &Module) -> Option<&Module> {
        if !m.is_feature() { return None; }
        self.p.modules.iter().find(|a| !a.is_synthetic() && a.android.as_ref().is_some_and(|x| x.dynamic_features.contains(&m.path)))
    }
    /// A list of `tandoor.lock` for a module; for a feature without what its application has already.
    pub fn own_libs(&self, kind: &str, m: &Module) -> Vec<&str> {
        let all = self.libs(kind, m).iter().map(String::as_str);
        let Some(base) = self.base_of(m) else { return all.collect() };
        let there: HashSet<String> = self.libs("runtime", base).iter().map(|n| same_thing(n)).chain([base.path.clone()]).collect();
        all.filter(|n| !there.contains(&same_thing(n))).collect()
    }
    /// The features with the modules that only they use.
    pub fn feature_modules(&self, app: &Module) -> Res<Vec<&Module>> {
        let mut out = vec![]; for f in self.features(app)? { out.extend(self.parts(f)?.0); out.push(f); } Ok(out)
    }
    /// What cannot work, said before anything is built.
    pub fn check_features(&self, app: &Module, store: bool) -> Res {
        let features = self.features(app)?; if features.is_empty() { return Ok(()); }
        if !store {
            let l: Vec<_> = features.iter().map(|f| f.path.as_str()).collect();
            return Err(format!("{} has dynamic features ({}), and an APK cannot hold them. Build an app bundle: tandoor build --bundle", app.path, l.join(", ")));
        }
        if self.shrinks(app)? { return Err(format!("{}: shrinkResources does not work together with dynamic features yet; take it out of the build type {} (minify can stay)", app.path, self.variant(app).build_type)); }
        if app.features.firebase_performance { return Err(format!("{}: firebasePerformance does not work together with dynamic features yet", app.path)); }
        let mut owner: BTreeMap<String, &str> = BTreeMap::new(); let base: BTreeMap<String, &str> = self.libs("runtime", app).iter().map(|n| (same_thing(n), n.as_str())).collect();
        for f in features {
            // Hilt collects what it injects in the application, which does not know its features.
            if f.features.hilt.is_some() { return Err(format!("{}: Hilt does not support dynamic features. Take `hilt` out, and use a Dagger component that depends on an entry point of the app", f.path)); }
            if self.minified(f)? { return Err(format!("{}: R8 shrinks a dynamic feature together with its app; write `minify` only in {}", f.path, app.path)); }
            for n in self.own_libs("runtime", f) {
                if let Some(other) = owner.insert(same_thing(n), &f.path) { return Err(format!("{other} and {} both bring {n}, and one app can have it only once. Let {} depend on it, so that both features use the same", f.path, app.path)); }
            }
            for n in self.libs("runtime", f).iter().filter(|n| !n.starts_with([':', '.'])) {
                if let Some(theirs) = base.get(&same_thing(n)).filter(|b| **b != n) { self.notes.lock().unwrap().insert(format!("{} is compiled with {n}, and runs with {theirs} of {}, as in Gradle", f.path, app.path)); }
            }
        }
        Ok(())
    }
    /// The resources of the application, and the number for those of this feature: down from 0x7e, or up from 0x80 where Android can read that.
    pub fn split(&self, m: &Module) -> Res<Option<(PathBuf, u8)>> {
        let Some(base) = self.base_of(m) else { return Ok(None) };
        let i = self.a(base)?.dynamic_features.iter().position(|n| *n == m.path).unwrap_or_default() as u8;
        Ok(Some((self.at(&base.path).join("linked.ap_"), package_id(self.min_sdk(base), i))))
    }
    /// The dex files of a feature. Those that an application holds once are in the application.
    pub fn feature_dex(&self, app: &Module, f: &Module) -> Res<Vec<PathBuf>> {
        let at = self.at(&f.path);
        if self.minified(app)? { return Ok(vec![self.at(&app.path).join("r8/features").join(f.feature_name()).join("dex")]); }
        if !self.debuggable(app) { return Ok(vec![at.join("dex-all")]); }
        let (mods, libs) = self.parts(f)?; let mut dex = vec![at.join("dex"), at.join("dex-R")]; dex.extend(mods.iter().map(|m| self.at(&m.path).join("dex")));
        let all = self.libraries_dex(app)?; for l in libs { dex.extend(self.library_dex(app, l, &all)?); } Ok(dex)
    }
    /// Everything of a feature that goes into the bundle of its application.
    pub fn feature_part(&self, app: &Module, f: &Module) -> Res<Part> {
        let at = self.at(&f.path); let files = self.file_inputs(f)?; let small = self.minified(app)?; let mut k = vec![f.feature_name().to_string()]; k.extend(files.2.iter().cloned());
        let (dex, layers, resources) = (self.feature_dex(app, f)?, self.asset_layers(f)?, at.join("bundle.ap_"));
        for d in dex.iter().chain(&layers) { k.push(s(d)); if d.starts_with(&self.p.root) || d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } }
        let rest = small.then(|| self.at(&app.path).join("r8/features").join(f.feature_name()).join("java.jar")).filter(|f| f.is_file());
        for f in rest.iter().chain([&resources]) { k.push(self.hashes.of(f)?.to_hex().to_string()); }
        let symbols = self.native_symbols_of(app, f)?; k.push(symbols.key.clone());
        Ok(Part { files, dex, layers, resources, rest, symbols, key: hash([hash(k), small.to_string()]) })
    }
    /// The files of a feature in the layout of a bundle, and its native debug symbols.
    pub fn feature_entries(&self, app: &Module, f: &Module, part: &Part, warnings: &mut Vec<String>) -> Res<(Vec<Entry>, Vec<(String, Vec<u8>)>)> {
        let pk = &self.a(f)?.packaging; let abis = self.a(app)?.abis_for(&self.variant(app)); let rules = android(Rules::new(&pk.native_pick_first, &[], &pk.native_excludes))?;
        let mut n = android(native::merge(&part.files.1, &rules, &native::Options { abis: &abis, compressed: self.a(app)?.packaging.compress_native, threads: self.threads }))?;
        let symbols = part.symbols.process(self, &mut n.entries, &mut n.warnings)?; warnings.append(&mut n.warnings);
        let mut e = android(apk::linked_resources(&part.resources))?;
        if self.minified(app)? { if let Some(f) = &part.rest { e.extend(android(apk::linked_resources(f))?); } } else { e.extend(self.merged_java(f, &part.files.0)?); }
        e.extend(n.entries); e.extend(android(tandoor_android::assets::merge(&part.layers, &pk.no_compress))?);
        e.extend(android(apk::dex_files(&part.dex.iter().filter(|d| d.is_dir()).cloned().collect::<Vec<_>>(), false))?);
        Ok((android(bundle::module(f.feature_name(), e))?, symbols))
    }

    /// The asset packs of an application, each with what its build file says.
    pub fn packs(&self, app: &Module) -> Res<Vec<(&Module, &AssetPack)>> {
        if app.is_synthetic() || crate::instrument::target(app).is_some() { return Ok(vec![]); }
        app.android.iter().flat_map(|a| &a.asset_packs).map(|n| { let m = self.module(n)?; Ok((m, m.features.asset_pack.as_ref().ok_or_else(|| format!("{n} is no asset pack"))?)) }).collect()
    }
    pub fn pack_folder(&self, m: &Module) -> PathBuf { self.p.root.join(&m.dir).join("src/main/assets") }
    /// The files of a pack as they lie in its folder: nothing is left out or unpacked, not even a hidden file, unlike for the assets of an application.
    pub fn pack_files(&self, m: &Module) -> Res<Vec<Entry>> {
        let d = self.pack_folder(m);
        Ok(crate::files::list_all(&d).into_iter().map(|f| Entry { name: format!("assets/{}", s(f.strip_prefix(&d).unwrap())), source: Source::File(f), stored: false }).collect())
    }
    /// The manifest of a pack in the format of a bundle.
    pub fn pack_resources(&self, app: &Module, m: &Module) -> Res {
        let at = self.at(&m.path); let pack = m.features.asset_pack.as_ref().ok_or_else(|| format!("{} is no asset pack", m.path))?;
        let (man, out, txt) = (at.join("AndroidManifest.xml"), at.join("bundle.ap_"), at.join("bundle-R.txt")); let text = pack_manifest(&self.app_id(app)?.0, pack); let sdk = self.sdk(self.a(app)?)?;
        self.keyed(&format!("{} manifest", m.path), hash([text.clone(), s(&sdk.boot), self.tool_sum("aapt2")]), &[&out], || {
            put(&man, text.as_bytes())?;
            android(self.aapt()?.link(&Link { proto: true, keep_rules: None, android_jar: &sdk.boot, manifest: &man, layers: &[], out: &out, r_txt: &txt, stable_ids_out: None, stable_ids_in: None, package: None, no_compress: &[], locales: &[], density: None, split: None }))?; crate::files::remove(&txt)?; Ok(vec![])
        })?; Ok(())
    }
    /// A pack in the layout of a bundle. It has no table of resources.
    pub fn pack_entries(&self, m: &Module, pack: &AssetPack) -> Res<Vec<Entry>> {
        let mut e = android(apk::linked_resources(&self.at(&m.path).join("bundle.ap_")))?; e.retain(|e| e.name == "AndroidManifest.xml"); e.extend(self.pack_files(m)?);
        android(bundle::module(&pack.name, e))
    }
    /// Changes with the packs of an application.
    pub fn packs_key(&self, app: &Module) -> Res<Vec<String>> {
        let mut k = vec![]; for (m, p) in self.packs(app)? { let d = self.pack_folder(m); k.extend([format!("pack {} {}", p.name, p.delivery), s(&d)]); for f in crate::files::list_all(&d) { k.extend([crate::files::below(&f, &d), self.hashes.of(&f)?.to_hex().to_string()]); } } Ok(k)
    }
    /// An APK has the packs that come with the app at once. The others are nothing that an APK by itself can get.
    pub fn packs_in_apk(&self, app: &Module, there: &[Entry]) -> Res<Vec<Entry>> {
        let mut names: BTreeMap<String, String> = there.iter().map(|e| (e.name.clone(), app.path.clone())).collect(); let mut out = vec![];
        for (m, p) in self.packs(app)? {
            if p.delivery != "install-time" { continue; }
            for mut e in self.pack_files(m)? {
                if let Some(other) = names.insert(e.name.clone(), m.path.clone()) { return Err(format!("{} is in {other} and in {}, and an APK can have it only once", e.name, m.path)); }
                e.stored = tandoor_android::packaging::is_stored(&e.name, &self.a(app)?.packaging.no_compress); out.push(e);
            }
        }
        Ok(out)
    }
    pub fn note_packs(&self, app: &Module) -> Res {
        let l: Vec<String> = self.packs(app)?.iter().filter(|x| x.1.delivery != "install-time").map(|x| format!("{} ({})", x.0.path, x.1.delivery)).collect();
        if !l.is_empty() { self.notes.lock().unwrap().insert(format!("{}: only a store delivers the asset packs {}, so the APK does not have them; tandoor build --bundle has all", app.path, l.join(", "))); } Ok(())
    }
    /// For aapt2.
    pub fn split_of<'a>(split: &'a Option<(PathBuf, u8)>) -> Option<Split<'a>> { split.as_ref().map(|(base, id)| Split { base: Path::new(base), id: *id }) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn a_library_is_the_same_in_every_version() {
        assert_eq!(same_thing("a.b:c:1.0"), same_thing("a.b:c:2.0#c-2.0-android.jar")); assert_ne!(same_thing("a.b:c:1.0"), same_thing("a.b:d:1.0")); assert_eq!(same_thing(":core:data"), ":core:data"); assert_eq!(same_thing("./libs/a.jar"), "./libs/a.jar");
    }
    #[test] fn each_feature_has_its_own_numbers_for_resources() {
        assert_eq!([package_id(24, 0), package_id(25, 1), package_id(24, 49)], [0x7e, 0x7d, 0x4d]); assert_eq!([package_id(26, 0), package_id(30, 1), package_id(26, 126)], [0x80, 0x81, 0xfe]);
    }
    #[test] fn a_pack_says_when_it_comes() {
        let t = pack_manifest("a.b", &AssetPack { name: "levels".into(), delivery: "on-demand".into() });
        assert!(t.contains("package=\"a.b\" split=\"levels\"") && t.contains("<dist:on-demand/>") && t.contains("dist:type=\"asset-pack\""), "{t}"); roxmltree::Document::parse(&t).unwrap();
    }
}
