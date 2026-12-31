//! From class files and resources to an installable application.
use crate::{engine::{android, hash, s, Engine, Rec, Res}, files::{err, list, put, remove}, worker::Msg};
use tandoor_android::{aapt2::{list_res, Link, ResFile}, apk::{self, Entry, Source}, assets, bundle::{self, Splits}, dupclasses, generated, javares::{self, Input, Scope}, locale, native, packaging::{Rules, APK_EXCLUDES, DEFAULT_MERGES}, rclass, sign, symbols::{check_duplicates, parse_file, Table}};
use tandoor_xdl::project::{Android, AssetCopy, Module, ModuleKind, Project};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, sync::Arc, time::Instant};

/// The two filters stay separate even when Gradle joins their names in the APK filename.
#[derive(Default)]
pub struct ApkOutput {
    abi: Option<String>,
    density: Option<String>,
    tag: Option<String>,
    pub path: PathBuf,
}

/// Application-only merger settings must not leak into the synthetic test APK
/// or a feature split. Both manifest caches use the resulting worker request.
fn application_manifest(mut q: Msg, m: &Module, a: &Android, build_type: &str) -> Msg {
    if m.kind == ModuleKind::AndroidApplication && !crate::instrument::is_instrumented(m) {
        if a.build_types.iter().any(|b| b.name == build_type && b.profileable == Some(true)) {
            q = q.with("profileable", "true");
        }
        if a.packaging.generate_locale_config {
            q = q.with("localeConfig", locale::MANIFEST_ATTR);
        }
    }
    q
}

/// Include field names as well as values: e.g. versionName "true" and
/// profileable true must never produce the same incremental key.
fn manifest_key(q: &Msg, files: &[String], tool: &str) -> String {
    hash(q.0.iter().flat_map(|(tag, value)| [tag.as_str(), value.as_str()])
        .chain(files.iter().map(String::as_str)).chain([tool]))
}

/// Change the merged text before aapt2 encodes it, preserving namespace declarations and escaping literal version names.
fn split_manifest(xml: &str, name: Option<&str>, density: Option<&str>, screens: &[String]) -> Res<String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    let mut out = xml.to_owned();
    if let Some(d) = density.filter(|_| !screens.is_empty()) {
        let dpi = match d { "tvdpi" => "213", "xxhdpi" => "480", "xxxhdpi" => "640", _ => d };
        let mut rows = String::new();
        for size in screens { rows.push_str(&format!(r#"<screen android:screenSize="{size}" android:screenDensity="{dpi}"/>"#)); }
        if let Some(node) = root.children().find(|n| n.has_tag_name("compatible-screens")) {
            out.replace_range(node.range(), &format!("<compatible-screens>{rows}</compatible-screens>"));
        } else {
            let end = out[..root.range().end].rfind("</manifest>").ok_or("missing manifest end tag")?;
            out.insert_str(end, &format!("<compatible-screens>{rows}</compatible-screens>"));
        }
    }
    if let Some(value) = name {
        let escaped = value.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;").replace('\'', "&apos;");
        if let Some(attr) = root.attribute_node(("http://schemas.android.com/apk/res/android", "versionName")) {
            out.replace_range(attr.range_value(), &escaped);
        } else {
            out.insert_str(root.range().start + "<manifest".len(), &format!(r#" android:versionName="{escaped}""#));
        }
    }
    Ok(out)
}

/// Files that are no classes, native libraries, and what changes with the first kind.
pub type Files = (Vec<Input>, Vec<Input>, Vec<String>);

/// Resolve each rule in declaration order, before plan_copy sorts by destination.
/// Import comparison, BuildConfig and staging must all see the same selection.
pub fn asset_sources(p: &Project, m: &Module, rule: &AssetCopy) -> Res<Vec<PathBuf>> {
    let base = p.root.join(&m.dir);
    let mut out = vec![];
    for entry in &rule.from {
        let text = p.outside.text(entry)?;
        if text.trim().is_empty() {
            return Err(format!("{}: generatedAssets `from` contains an empty path", m.path));
        }
        out.push(crate::files::plain(&base.join(text.trim())));
    }
    if let Some(prop) = &rule.from_property {
        // As in Gradle, a project property wins even when it is empty.
        let raw = match p.outside.property(prop) {
            Some(value) => value.to_string(),
            None => tandoor_xdl::outside::Outside::module_local_property(&p.root, &m.dir, prop)?.unwrap_or_default(),
        };
        if raw.is_empty() { return Ok(out); }
        // Gradle reads *.properties as Latin-1, so such a path can name another file there.
        if !raw.is_ascii() {
            return Err(format!("{}: fromProperty '{prop}' must contain only ASCII paths", m.path));
        }
        let ignored = tandoor_android::packaging::is_ignored;
        if rule.into.split('/').any(|part| ignored(part, true)) {
            return Err(format!("{}: Android ignores the generated asset destination", m.path));
        }
        let root_plain = crate::files::plain(&p.root);
        let mod_build = crate::files::plain(&base.join("build"));
        let mut seen = BTreeSet::new();
        for item in raw.split(',') {
            // What Java's String.trim removes.
            let item = item.trim_matches(|c: char| c <= ' ');
            if item.is_empty() {
                return Err(format!("{}: empty generated asset path in fromProperty", m.path));
            }
            // A script's `new File` resolves a relative path in the Gradle daemon's
            // working directory, which the build files do not determine.
            let path = PathBuf::from(item);
            if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) {
                return Err(format!("{}: generated asset paths in fromProperty must be absolute, without '..'", m.path));
            }
            let path = crate::files::plain(&path);
            if path.starts_with(&mod_build)
                || path.strip_prefix(&root_plain).ok().is_some_and(|rel| {
                    rel.components().any(|c| matches!(c.as_os_str().to_str(), Some("build" | ".tandoor")))
                })
            {
                return Err(format!("{}: generated asset fromProperty cannot read build outputs", m.path));
            }
            if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                return Err(format!("{}: missing generated asset input or not a regular file", m.path));
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                return Err(format!("{}: invalid generated asset filename in fromProperty", m.path));
            };
            if name.is_empty() || name.contains(['/', '\\', ':']) || name.chars().any(char::is_control)
                || ignored(name, false) || name.ends_with(".gz") {
                return Err(format!("{}: invalid generated asset filename in fromProperty", m.path));
            }
            if !seen.insert(name.to_ascii_lowercase()) {
                return Err(format!("{}: duplicate generated asset filename in fromProperty", m.path));
            }
            out.push(path);
        }
        return Ok(out);
    }
    let Some(list) = &rule.from_list else { return Ok(out) };
    let text = p.outside.text(list)?;
    let names = text.split(',').map(str::trim);
    let Some(dir) = &rule.source_dir else {
        out.extend(names.filter(|s| !s.is_empty()).map(|part| crate::files::plain(&base.join(part))));
        return Ok(out);
    };
    if text.trim().is_empty() { return Ok(out); }

    // A property can select files, never another directory or a symlink.
    let mut folder = base;
    for part in dir.split('/') {
        folder.push(part);
        if !folder.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(format!("{}: missing generated asset sourceDir or non-directory component", m.path));
        }
    }
    let ignored = tandoor_android::packaging::is_ignored;
    if rule.into.split('/').any(|part| ignored(part, true)) {
        return Err(format!("{}: Android ignores the generated asset destination", m.path));
    }
    let mut seen = BTreeSet::new();
    for name in names {
        if name.is_empty() || name.contains(['/', '\\', ':']) || name.chars().any(char::is_control)
            || ignored(name, false) || name.ends_with(".gz") {
            return Err(format!("{}: invalid generated asset filename in fromList", m.path));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(format!("{}: duplicate generated asset filename in fromList", m.path));
        }
        let path = folder.join(name);
        if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err(format!("{}: missing generated asset input or not a regular file in sourceDir", m.path));
        }
        out.push(path);
    }
    Ok(out)
}

impl Engine {
    fn deflate_versions(&self) -> bool {
        matches!(self.p.android_plugin, tandoor_xdl::project::AndroidPlugin::V9_6_0Alpha08)
    }

    pub fn a<'a>(&self, m: &'a Module) -> Res<&'a Android> { m.android.as_ref().ok_or_else(|| format!("{} is no Android module", m.path)) }
    /// Modules and libraries of the application, a consumer before what it uses. Of a feature: those that its application has not.
    pub fn parts(&self, app: &Module) -> Res<(Vec<&Module>, Vec<&str>)> {
        let (mut m, mut l) = (vec![], vec![]); for n in self.own_libs("runtime", app) { if n.starts_with(':') { m.push(self.module(n)?) } else { l.push(n) } } Ok((m, l))
    }

    /// Resources that plugins of an application generate, as folders. Weaker than none: they come after the app's own.
    pub fn generated_res(&self, m: &Module) -> Res<Vec<PathBuf>> {
        if m.is_synthetic() || crate::instrument::target(m).is_some() { return Ok(vec![]); }
        let at = self.at(&m.path).join("generated-res"); let mut out = vec![]; let debug = self.debuggable(m); let bytes = |l: generated::ResFiles| -> Vec<(String, Vec<u8>)> { l.into_iter().map(|(n, t)| (n, t.into_bytes())).collect() };
        let mut add = |n: &str, files: &[(String, Vec<u8>)]| -> Res { let d = at.join(n); let want: BTreeSet<PathBuf> = files.iter().map(|f| d.join(&f.0)).collect(); for f in list(&d, &|_| true) { if !want.contains(&f) { remove(&f)?; } } for (f, t) in files { put(&d.join(f), t)?; } out.push(d); Ok(()) };
        let values = self.a(m)?.res_values_for(&self.variant(m)).into_iter()
            .map(|(name, value)| self.p.outside.text(value).map(|text| (name, text)))
            .collect::<Res<BTreeMap<_, _>>>()?;
        if values.is_empty() {
            remove(&at.join("resValues"))?;
        } else {
            let xml = android(generated::resource_values(&values))?;
            add("resValues", &[("values/gradleResValues.xml".into(), xml.into_bytes())])?;
        }
        if let Some(rel) = self.a(m)?.about_libraries_resource.as_deref() {
            let stem = rel.strip_prefix("raw/").and_then(|s| s.strip_suffix(".json")).unwrap_or(rel);
            let clash = self.folders(m, "res").into_iter().any(|d| {
                let raw = d.join("raw");
                raw.is_dir() && list(&raw, &|_| true).into_iter().any(|f| {
                    f.file_stem().and_then(|s| s.to_str()) == Some(stem)
                })
            });
            if clash {
                return Err(format!("{}: duplicate AboutLibraries resource '{rel}'", m.path));
            }
            let bytes = crate::aboutlibraries::resource(&self.lock, &self.p.root, &m.path, &self.variant(m).name, rel)?;
            add("aboutlibraries", &[(rel.to_string(), bytes)])?;
        } else {
            remove(&at.join("aboutlibraries"))?;
        }
        if m.kind != ModuleKind::AndroidApplication { return Ok(out); }
        if let Some(services) = &m.features.google_services {
            if self.lock.list("import").len() == 2 {
                crate::moving::google_inputs(&self.p.root, m, &self.variant(m).name)?;
            }
            let v = self.variant(m);
            let id = self.app_id(m)?.0;
            let found = match m.google_services_file(&self.p.root, &v) {
                Some(f) => { let text = fs::read_to_string(&f).map_err(err(&f))?; Some((f, text)) }
                None => None,
            };
            // Only what the file does not have may be left out. A broken file fails in every build type.
            let missing = match &found {
                _ if !services.optional_in.contains(&v.build_type) => None,
                None => Some("there is no google-services.json".to_string()),
                Some((f, text)) => (!android(generated::has_google_client(f, text, &id))?).then(|| format!("google-services.json has no client for {id}")),
            };
            if let Some(why) = missing {
                // An earlier build may have had them, and lint reads the folder.
                remove(&at.join("google-services"))?;
                self.notes.lock().unwrap().insert(format!("{}: {why}, so {} is built without Firebase", m.path, v.name));
            } else {
                let (f, text) = found.ok_or_else(|| format!("{}: googleServices needs google-services.json in {}", m.path, m.dir))?;
                add("google-services", &bytes(android(generated::google_services(&f, &text, &id))?))?;
            }
        }
        if m.features.crashlytics.is_some() { if !debug && self.minified(m)? && self.p.outside.switch(&m.features.crashlytics.as_ref().unwrap().upload_mappings)? { self.notes.lock().unwrap().insert(format!("{}: Tandoor does not send R8's mapping to Crashlytics, so crash reports of this build show short names; the mapping is in {}", m.path, self.at(&m.path).join("mapping.txt").display())); } let mut c = bytes(generated::crashlytics_debug()); if !debug { c[1].1 = generated::crashlytics_version(&self.version_control()).into_bytes(); } add("crashlytics-version", &c[1..])?; add("crashlytics-mapping", &c[..1])?; }
        if m.features.oss_licenses { if debug { add("licenses", &bytes(generated::oss_licenses_debug()))?; } else { let d = at.join("licenses"); self.licences(m, &d)?; out.push(d); } }
        Ok(out)
    }
    /// The licences of all libraries, for the screen that shows them to people.
    fn licences(&self, m: &Module, to: &Path) -> Res {
        let list = self.lock.list(&crate::lock::key("licences", &m.path, &self.variant(m).name)); if list.is_empty() { return Err(format!("{} does not have the licences of the libraries: run `tandoor lock`", crate::lock::FILE)); }
        let raw = to.join("raw"); self.keyed(&format!("{} licences", m.path), hash(list), &[&raw], || {
            let mut all = generated::Licences::default();
            for l in list {
                let p: Vec<&str> = l.split('\t').collect(); let Some((key, _)) = p[0].rsplit_once(':') else { continue }; let of = p.get(1).filter(|n| !n.is_empty()).map_or(key, |n| n); let said = p.get(2..).unwrap_or_default(); if let [url] = said { all.add(key, of, url.as_bytes()); }
                for x in said.chunks_exact(2) { all.add(&format!("{key} {}", x[0]), &format!("{of} {}", x[0]), x[1].as_bytes()); }
                // Some libraries, mostly Google's, bring the licences of what is inside them.
                for f in self.lock.files(p[0], &self.store)? { let z = android(tandoor_android::zip::Archive::open(&f))?; if let (Some(j), Some(t)) = (android(z.read_name("third_party_licenses.json"))?, android(z.read_name("third_party_licenses.txt"))?) { android(all.add_embedded(&f, &j, &t))?; } }
            }
            for (n, b) in all.files() { put(&to.join(n), &b)?; } Ok(vec![])
        })?; Ok(())
    }
    /// AGP applies the consuming variant's setting to the entire merged resource set.
    pub(crate) fn pseudo_locales(&self) -> bool {
        self.p.module(&self.app).and_then(|m| m.android.as_ref())
            .is_some_and(|a| a.build_types.iter().any(|b| b.name == self.v.build_type && b.pseudo_locales_enabled))
    }

    /// Checks and compiles the resources of a module, and writes its class R as others compile against it.
    pub fn resources(&self, m: &Module) -> Res {
        let step = format!("{} resources", m.path); let at = self.at(&m.path); let a = self.a(m)?; let mut dirs = self.folders(m, "res"); dirs.extend(self.generated_res(m)?); let (jar, txt) = (at.join("R.jar"), at.join("R.txt"));
        if !a.android_resources {
            if dirs.iter().any(|d| !list(d, &|_| true).is_empty()) {
                return Err(format!("{}: androidResources is false but the library has Android res files", m.path));
            }
            let key = "no Android resources";
            if self.rec(&step).is_some_and(|r| r.key == key) && !jar.exists() && !txt.exists() { return Ok(()); }
            let start = Instant::now();
            self.forget(&step)?;
            remove(&jar)?;
            remove(&txt)?;
            remove(&at.join("res"))?;
            self.tables.lock().unwrap().remove(&m.path);
            self.look(&format!("{} R.jar", m.path), &jar, &Msg::default())?;
            self.done(&step, Rec { key: key.into(), ..Default::default() });
            self.worked(&step, start, "Android resources disabled");
            return Ok(());
        }
        let pseudo = self.pseudo_locales();
        let crunch = self.v.build_type != "debug"; // As in Gradle: it goes by the name.
        let sets: Vec<Vec<ResFile>> = dirs.iter().enumerate().map(|(i, d)| { let mut l = android(list_res(d))?; self.use_stripped(m, i, &mut l); Ok(l) }).collect::<Res<_>>()?; let mut files = BTreeMap::new(); for f in sets.iter().flatten() { files.insert(s(&f.path), self.hashes.of(&f.path)?.to_hex()[..32].to_string()); }
        let mut r = Rec { key: hash([a.namespace.clone(), self.tool_sum("aapt2"), crunch.to_string(), pseudo.to_string()].into_iter().chain(dirs.iter().map(|d| s(d)))), files, ..Default::default() }; let old = self.rec(&step).filter(|o| o.key == r.key && jar.is_file());
        if old.as_ref().is_some_and(|o| o.files == r.files) { return Ok(()); }
        let mut why = self.why(old.as_ref(), &r); let t = Instant::now(); self.forget(&step)?; let flat = at.join("res"); let mut parsed = vec![]; let mut jobs = vec![]; let mut want = BTreeSet::new();
        for (i, set) in sets.iter().enumerate() {
            let sy = android(tandoor_android::par_map(set, 2, parse_file))?; android(check_duplicates(&set.iter().zip(&sy).collect::<Vec<_>>()))?; parsed.extend(sy); let to = flat.join(i.to_string());
            for f in set { let out = to.join(f.flat_name()); let p = s(&f.path); if old.as_ref().is_none_or(|o| o.files.get(&p) != r.files.get(&p)) || !out.is_file() { jobs.push((f.clone(), to.clone())); } r.gives.push(s(&out)); want.insert(out); }
        }
        for f in list(&flat, &|_| true) { if !want.contains(&f) { remove(&f)?; } }
        // Only a whole folder is worth looking up: compiling the few files of an edit takes no longer.
        let action = if old.is_none() && !jobs.is_empty() { self.resources_action(crunch, pseudo, &sets, &r) } else { None };
        if self.recall(&step, action.as_ref(), &at, &["res"])?.is_some() && jobs.iter().all(|(f, to)| to.join(f.flat_name()).is_file()) {
            why = crate::cache::RESTORED.into();
        } else if !jobs.is_empty() {
            android(self.aapt()?.compile_named_resources(&jobs, crunch, pseudo, |p| self.resource_name(p))).map_err(|e| self.name_layouts(m, self.local(e)))?;
            self.keep(&step, action.as_ref(), &at, &["res"], None, jobs.iter().map(|j| j.0.path.as_path()), []);
        }
        let table = Table::of_files(&parsed); put(&txt, table.to_text().as_bytes())?; put(&jar, &android(rclass::compile_jar(&a.namespace, &table, false))?)?; self.tables.lock().unwrap().insert(m.path.clone(), Arc::new(table));
        let (snap, classes) = self.r_jar_index(&jar)?;
        self.index(&format!("{} R.jar", m.path), &jar, &Msg::default(), Some(snap), classes)?; self.done(&step, r); self.worked(&step, t, why); Ok(())
    }
    /// Member-level Kotlin snapshot and class index of a generated `R.jar`, shared across builds in the store.
    fn r_jar_index(&self, jar: &Path) -> Res<(String, Option<(String, String)>)> {
        let all = self.hashes.of(jar)?.to_hex()[..32].to_string();
        let key = hash([&all, &self.tool_sum("kotlin")]);
        let shared = self.shared("r-snapshots", &hash(["in one folder", &key]), |shared| {
            let action = self.jvm_action("rsnapshot").map(|mut k| {
                // The program of Tandoor in every key stands for the step itself.
                k.add("jar", [&all]); k.add("tools", ["kotlin", "compose", "serialization", "parcelize"].map(|t| self.tool_sum(t)));
                k.done()
            });
            let d = &shared.join("r");
            self.restore_or_run(&format!("snapshot of {}", s(jar)), action.as_ref(), shared, &["r"], [jar], || {
            fs::create_dir_all(d).map_err(err(d))?;
            let mut m = Msg::step("snapshot");
            m.0.extend(self.kotlin_tools()?.0);
            let a = self.call(m.with("entry", s(jar)).with("to", s(d)).with("members", "true"))?;
            let file = PathBuf::from(a.msg.get("file").ok_or("the snapshot step gave no file")?);
            let name = file.file_name().and_then(|n| n.to_str()).ok_or("invalid snapshot filename")?;
            fs::write(d.join("name"), name.as_bytes()).map_err(err(d))?;
            let text = self.describe_jar_classes(jar)?;
            fs::write(d.join("classes"), text.as_bytes()).map_err(err(d))?;
            Ok(vec![])
            }).map(|_| ())
        })?;
        let d = shared.join("r");
        let name = fs::read_to_string(d.join("name")).map_err(err(&d))?;
        let snap = s(&d.join(name.trim()));
        let classes = fs::read_to_string(d.join("classes")).ok().and_then(|text| {
            let id = hash([&text]);
            let f = self.dir.join("classes").join(&id);
            if !f.is_file() { crate::files::write(&f, text.as_bytes()).ok()?; }
            Some((all, id))
        });
        Ok((snap, classes))
    }
    /// aapt2 writes the names of the files into what it compiles, so a file without a portable name is never kept.
    fn resources_action(&self, crunch: bool, pseudo: bool, sets: &[Vec<ResFile>], r: &Rec) -> Option<crate::cache::Action> {
        let mut k = self.action("aapt2")?;
        k.add("tool", [self.tool_sum("aapt2"), crunch.to_string(), pseudo.to_string()]);
        for set in sets {
            let paths: Vec<String> = set.iter().map(|f| s(&f.path)).collect();
            self.add_files(&mut k, "resources", paths.iter().map(|p| (p.as_str(), r.files[p].as_str())))?;
        }
        Some(k.done())
    }
    pub fn table(&self, m: &Module) -> Res<Arc<Table>> {
        if let Some(t) = self.tables.lock().unwrap().get(&m.path) { return Ok(t.clone()); }
        let t = Arc::new(android(Table::read(&self.at(&m.path).join("R.txt")))?); self.tables.lock().unwrap().insert(m.path.clone(), t.clone()); Ok(t)
    }
    /// The compiled resources of a library, or nothing if it has none.
    pub fn library_resources(&self, name: &str) -> Res<Option<PathBuf>> {
        let l = self.library(name)?; let Some((a, res)) = l.1.as_ref().and_then(|a| Some((a, a.res.as_ref()?))) else { return Ok(None) }; if android(list_res(res))?.is_empty() { return Ok(None); }
        let pseudo = self.pseudo_locales();
        let key = hash([s(a.dir.file_name().map(Path::new).unwrap()), self.tool_sum("aapt2"), pseudo.to_string()]); Ok(Some(self.shared_step(&format!("{name} res"), "resources", &key, |d| android(self.aapt()?.compile_aar_resources(res, &d.join("res.zip"), pseudo)).map(|_| ()))?.join("res.zip")))
    }

    pub fn manifest(&self, m: &Module) -> Res {
        if let Some(t) = &m.tests { return self.test_manifest(m, self.module(t)?); }
        let a = self.a(m)?; let out = self.at(&m.path).join("AndroidManifest.xml"); let src = self.p.root.join(&m.dir).join("src");
        // A feature has the identity of its application.
        let base = self.base_of(m); let owner = base.unwrap_or(m); let for_base = self.at(&m.path).join("AndroidManifest-for-app.xml");
        let app = (matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) || base.is_some()) && m.fixtures_of.is_none();
        let (id, code, name) = if base.is_some() { self.app_id(owner)? } else if m.fixtures_of.is_some() { (a.namespace.clone(), None, None) } else { self.app_id(m)? };
        let mut files = vec![src.join("main/AndroidManifest.xml")];
        if m.fixtures_of.is_some() {
            let own = src.join("testFixtures/AndroidManifest.xml");
            if own.is_file() { files[0] = own; } else {
                let stub = self.at(&m.path).join("fixtures-manifest.xml");
                put(&stub, b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\"/>\n")?;
                files[0] = stub;
            }
        }
        let instrumented = crate::instrument::is_instrumented(m);
        if instrumented {
            let package = crate::instrument::target_package(self, m)?;
            let runner = crate::instrument::runner(m)?;
            let main = self.at(&m.path).join("instrumentation.xml");
            put(&main, crate::instrument::manifest(&package, runner)?.as_bytes())?;
            files[0] = main;
        }
        let mut q = Msg::step("manifest").with("kind", if app { "application" } else { "library" }).with("namespace", &a.namespace).with("package", if app { &id } else { &a.namespace }).with("main", s(&files[0])).with("out", s(&out)); 
        q = q.with("minSdk", self.min_sdk(m).to_string()); if let Some(t) = self.a(owner)?.target_for(&self.variant(owner)) { q = q.with("targetSdk", t.to_string()); }
        let variant = self.variant(m);
        for (n, x) in a.placeholders_for(&variant) { q = q.with("placeholder", format!("{n}\t{}", self.p.outside.text(x)?)); }
        for x in self.sets(m).iter().skip(usize::from(!instrumented)).rev() { let f = src.join(x).join("AndroidManifest.xml"); if f.is_file() { q = q.with("overlay", s(&f)); files.push(f); } }
        if app {
            q = q.with("compileSdk", a.compile_sdk.to_string()).with("debug", self.debuggable(owner).to_string()).with("legacyJni", a.packaging.compress_native.to_string()); if let Some(c) = code { q = q.with("versionCode", c.to_string()); } if let Some(n) = name { q = q.with("versionName", n); }
            q = application_manifest(q, m, a, &variant.build_type);
            if base.is_some() { q = q.with("featureName", m.feature_name()).with("forBase", s(&for_base)); }
            for n in self.own_libs("manifests", m) { let f = if n.starts_with(':') { let dep = self.module(n)?; if dep.android.is_none() || (dep.fixtures_of.is_some() && !dep.fixtures_android_resources()) { continue; } self.at(n).join("AndroidManifest.xml") } else { match &self.library(n)?.1 { Some(l) => l.manifest.clone(), None => continue } }; q = q.with("dep", format!("{n}\t{}", s(&f))); files.push(f); }
            // Android learns of the components of a feature from the application, before the feature is there. A build has made these already.
            for f in self.features(m)? {
                for x in self.parts(f)?.0.into_iter().filter(|x| x.android.is_some()).chain([f]) { self.manifest(x)?; }
                let file = self.at(&f.path).join("AndroidManifest-for-app.xml"); q = q.with("dep", format!("{}\t{}", f.path, s(&file))); files.push(file);
            }
        }
        let mut file_hashes = Vec::with_capacity(files.len());
        for f in &files {
            file_hashes.push(if f.is_file() { self.hashes.of(f)?.to_hex().to_string() } else { "none".into() });
        }
        let mut outs = vec![out.as_path()]; if base.is_some() { outs.push(&for_base); }
        let step = format!("{} manifest", m.path);
        let key = manifest_key(&q, &file_hashes, &self.tool_sum("manifest"));
        if self.rec(&step).is_some_and(|r| r.key == key) && outs.iter().all(|o| o.exists()) { return Ok(()); }
        if m.kind == ModuleKind::AndroidApplication && self.debuggable(m) {
            if let Ok(xml) = fs::read_to_string(&out) {
                self.previous_manifests.lock().unwrap().insert(out.clone(), xml);
            }
        }
        let why = if self.rec(&step).is_some() { "something it reads changed" } else { "first time" };
        self.forget(&step)?; let t = Instant::now();
        let at = self.at(&m.path);
        let out_names: Vec<&str> = if base.is_some() { vec!["AndroidManifest.xml", "AndroidManifest-for-app.xml"] } else { vec!["AndroidManifest.xml"] };
        let action = (|| -> Option<crate::cache::Action> {
            let mut ak = self.jvm_action("manifest")?;
            ak.add("tool", [self.tool_sum("manifest"), self.tool_sum("worker")]);
            for (tag, val) in &q.0 {
                match tag.as_str() {
                    "main" | "out" | "overlay" | "dep" | "forBase" => {}
                    "placeholder" => { ak.add("placeholder", [self.portable(val)?]); }
                    _ => { ak.add(tag, [val.as_str()]); }
                }
            }
            for dep in q.list("dep") {
                if let Some((name, _)) = dep.split_once('\t') { ak.add("dep", [name]); }
            }
            ak.add("files", file_hashes);
            Some(ak.done())
        })();
        if self.recall(&step, action.as_ref(), &at, &out_names)?.is_some() && outs.iter().all(|o| o.exists()) {
            self.done(&step, Rec { key, ..Default::default() });
            self.worked(&step, t, crate::cache::RESTORED);
            return Ok(());
        }
        for f in self.tool("manifest")? { q = q.with("tool", s(&f)); }
        let answer = self.call(q)?;
        self.keep(&step, action.as_ref(), &at, &out_names, None, files.iter().filter(|f| f.is_file()).map(PathBuf::as_path), answer.notes.into_iter().map(|n| n.text));
        self.done(&step, Rec { key, ..Default::default() });
        self.worked(&step, t, why);
        Ok(())
    }
    /// Whether this application enables `generateLocaleConfig` or still has stale generated outputs to clean.
    pub fn has_locale_config(&self, app: &Module) -> bool {
        if app.kind != ModuleKind::AndroidApplication || app.is_synthetic() || crate::instrument::target(app).is_some() {
            return false;
        }
        app.android.as_ref().is_some_and(|a| a.packaging.generate_locale_config)
            || self.at(&app.path).join("locale-config").exists()
    }

    /// Discovers packaged resource locales (including transitive modules and AARs), generates
    /// `_generated_res_locale_config.xml`, and compiles it to `.flat` files for linking.
    pub fn locale_config(&self, app: &Module) -> Res {
        let step = format!("{} locale config", app.path);
        let at = self.at(&app.path).join("locale-config");
        let a = self.a(app)?;
        if app.kind != ModuleKind::AndroidApplication || app.is_synthetic() || crate::instrument::target(app).is_some() || !a.packaging.generate_locale_config {
            if at.exists() {
                let t = Instant::now();
                self.forget(&step)?;
                remove(&at)?;
                self.worked(&step, t, "disabled generateLocaleConfig");
            }
            return Ok(());
        }
        let own_res = self.folders(app, "res");
        let default_locale = android(locale::resolve_default_locale(&own_res, a.packaging.default_locale.as_deref()))?;
        let mut all_res = vec![];
        for n in self.libs("manifests", app).iter().rev() {
            if n.starts_with(':') {
                let dep = self.module(n)?;
                if dep.android.is_none() || (dep.fixtures_of.is_some() && !dep.fixtures_android_resources()) { continue; }
                all_res.extend(self.folders(dep, "res"));
            } else if let Some(res) = self.library(n)?.1.as_ref().and_then(|aar| aar.res.clone()) {
                all_res.push(res);
            }
        }
        all_res.extend(own_res);
        let mut discovered = android(locale::discover_locales(&all_res))?;
        if self.pseudo_locales() { discovered.extend(["en-XA".into(), "ar-XB".into()]); }
        let locales = android(locale::resolve_locales(&discovered, &default_locale, &a.packaging.locales))?;
        let generated_files = locale::generate_files(&locales, &default_locale, a.compile_sdk, self.min_sdk(app));
        let flat_dir = at.join("flat");
        let res_dir = at.join("res");
        let mut key_parts = vec![
            default_locale,
            a.compile_sdk.to_string(),
            self.min_sdk(app).to_string(),
            self.tool_sum("aapt2"),
        ];
        let mut expected_flats = vec![];
        for (rel, content) in &generated_files {
            key_parts.push(rel.clone());
            key_parts.push(content.clone());
            let (folder, name) = rel.split_once('/').unwrap();
            let rf = ResFile { path: res_dir.join(rel), folder: folder.into(), name: name.into() };
            expected_flats.push(flat_dir.join(rf.flat_name()));
        }
        let out_refs: Vec<&Path> = expected_flats.iter().map(PathBuf::as_path).collect();
        self.keyed(&step, hash(key_parts), &out_refs, || {
            remove(&at)?;
            let mut jobs = vec![];
            for (rel, content) in &generated_files {
                let path = res_dir.join(rel);
                put(&path, content.as_bytes())?;
                let (folder, name) = rel.split_once('/').unwrap();
                jobs.push((ResFile { path, folder: folder.into(), name: name.into() }, flat_dir.clone()));
            }
            let flats = android(self.aapt()?.compile_all(&jobs, false))?;
            Ok(flats.iter().map(|p| s(p)).collect())
        })?;
        Ok(())
    }

    /// The compiled resources of an application or of tests, the strongest last, and what changes with them.
    fn layers(&self, m: &Module) -> Res<(Vec<PathBuf>, Vec<String>)> {
        let (mut layers, mut k): (Vec<PathBuf>, Vec<String>) = (vec![], vec![]);
        // The strongest last: a consumer after what it uses.
        for n in self.own_libs("manifests", m).into_iter().rev().chain(Some(m.path.as_str()).filter(|_| m.tests.is_none())) {
            if n.starts_with(':') { let dep = self.module(n)?; if dep.android.is_none() || (dep.fixtures_of.is_some() && !dep.fixtures_android_resources()) { continue; } let r = self.rec(&format!("{n} resources")).ok_or("the resources of a module are missing")?; layers.extend(r.gives.iter().map(PathBuf::from)); k.push(r.key); k.push(hash(r.files.iter().flat_map(|(a, b)| [a, b]))); } else if let Some(z) = self.library_resources(n)? { k.push(s(&z)); layers.push(z); }
        }
        if m.kind == ModuleKind::AndroidApplication && m.tests.is_none() && m.fixtures_of.is_none()
            && crate::instrument::target(m).is_none()
            && self.a(m)?.packaging.generate_locale_config
        {
            let r = self.rec(&format!("{} locale config", m.path)).ok_or("locale config resources are missing")?;
            layers.extend(r.gives.iter().map(PathBuf::from));
            k.push(r.key);
        }
        Ok((layers, k))
    }
    /// The same resources once more in the format that bundles have, unless R8 already needed them in it.
    pub fn bundle_resources(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let (man, out, txt) = (at.join("AndroidManifest.xml"), at.join("bundle.ap_"), at.join("bundle-R.txt")); let sdk = self.sdk(self.a(app)?)?; let (layers, mut k) = self.layers(app)?; k.extend([s(&sdk.boot), self.hashes.of(&man)?.to_hex().to_string(), self.tool_sum("aapt2")]);
        let pk = &self.a(self.base_of(app).unwrap_or(app))?.packaging; let split = self.split(app)?;
        k.push(format!("{:?} {:?}", pk.no_compress, pk.locales)); if let Some((base, id)) = &split { k.extend([self.hashes.of(base)?.to_hex().to_string(), id.to_string()]); }
        self.keyed(&format!("{} bundle resources", app.path), hash(k), &[&out], || {
            android(self.aapt()?.link(&Link { proto: true, keep_rules: None, android_jar: &sdk.boot, manifest: &man, layers: &layers, out: &out, r_txt: &txt, stable_ids_out: None, stable_ids_in: None, package: None, no_compress: &pk.no_compress, locales: &pk.locales, density: None, split: Self::split_of(&split) })).map_err(|e| self.local(e))?; remove(&txt)?; Ok(vec![])
        })?; Ok(())
    }

    /// Resources of everything in one table, and the classes R of every package.
    pub fn link(&self, m: &Module) -> Res {
        let step = format!("{} link", m.path); let at = self.at(&m.path); let a = self.a(m)?; let (mods, libs) = self.parts(m)?; let (ap, txt, jar, man) = (at.join("linked.ap_"), at.join("R-all.txt"), at.join("R-all.jar"), at.join("AndroidManifest.xml")); let whole = m.tests.is_none(); let owner = self.base_of(m).unwrap_or(m); let split = self.split(m)?; let (proto, rules) = (whole && self.shrinks(owner)?, (whole && self.minified(owner)?).then(|| at.join("aapt-rules.txt")));
        let (layers, mut k) = self.layers(m)?;
        let pk = &self.a(owner)?.packaging;
        k.push(format!("{:?} {:?}", pk.no_compress, pk.locales)); if let Some((base, id)) = &split { k.extend([self.hashes.of(base)?.to_hex().to_string(), id.to_string()]); }
        let sdk = self.sdk(a)?; k.extend([s(&sdk.boot), self.hashes.of(&man)?.to_hex().to_string(), self.tool_sum("aapt2"), format!("{proto} {}", rules.is_some())]); k.extend(libs.iter().map(|l| self.sum(l))); k.push(a.namespace.clone()); k.extend(mods.iter().filter_map(|m| m.android.as_ref()).map(|a| a.namespace.clone()));
        if split.is_some() { k.push(self.hashes.of(&self.at(&owner.path).join("R-all.txt"))?.to_hex().to_string()); }
        // Only the linked R classes have real ids that may be inlined.
        let final_fields = !self.property("android.nonFinalResIds", true)?;
        k.push(final_fields.to_string());
        let mut made: Vec<&Path> = vec![&ap, &txt, &jar]; made.extend(rules.as_deref());
        let key = hash(k);
        let last = self.rec(&step);
        if last.as_ref().is_some_and(|r| r.key == key) && made.iter().all(|o| o.exists()) { return Ok(()); }
        let mut why = if last.is_some() { "something it reads changed" } else { "first time" };
        self.forget(&step)?; let t = Instant::now();
        let mut out_names = vec!["linked.ap_", "R-all.txt", "R-all.jar"];
        if rules.is_some() { out_names.push("aapt-rules.txt"); }
        // Snapshot the action key at the two boundaries where additional
        // inputs become relevant. Never infer stable IDs from an edit kind.
        let mut r_inputs = None;
        let mut resources = None;
        let action = (|| -> Option<crate::cache::Action> {
            let mut ak = self.action("link")?;
            ak.add("tool", [self.tool_sum("aapt2"), self.hashes.of(&sdk.boot).ok()?.to_hex().to_string()]);
            ak.add("config", [
                format!("{:?} {:?}", pk.no_compress, pk.locales),
                format!("{proto} {}", rules.is_some()),
                final_fields.to_string(),
                m.tests.is_none().to_string(),
                a.namespace.clone(),
            ]);
            if let Some((base, id)) = &split {
                ak.add("split", [
                    self.hashes.of(base).ok()?.to_hex().to_string(),
                    id.to_string(),
                    self.hashes.of(&self.at(&owner.path).join("R-all.txt")).ok()?.to_hex().to_string(),
                ]);
            }
            ak.add("libs", libs.iter().map(|l| self.sum(l)));
            let mut mod_tables = vec![];
            if m.tests.is_none() {
                mod_tables.push(a.namespace.clone());
                mod_tables.push(self.hashes.of(&at.join("R.txt")).ok()?.to_hex().to_string());
            }
            for x in &mods {
                if let Some(y) = &x.android {
                    mod_tables.push(y.namespace.clone());
                    if y.android_resources && (x.fixtures_of.is_none() || x.fixtures_android_resources()) {
                        mod_tables.push(self.hashes.of(&self.at(&x.path).join("R.txt")).ok()?.to_hex().to_string());
                    } else {
                        mod_tables.push(String::new());
                    }
                }
            }
            ak.add("mods", mod_tables);
            if m.kind == ModuleKind::AndroidApplication && whole && self.debuggable(m)
                && !proto && rules.is_none() && split.is_none() && a.dynamic_features.is_empty() {
                r_inputs = Some(ak.clone().done().key);
            }
            let mut layer_hashes = Vec::with_capacity(layers.len());
            for layer in &layers {
                layer_hashes.push(self.hashes.of(layer).ok()?.to_hex().to_string());
            }
            ak.add("layers", layer_hashes);
            if r_inputs.is_some() { resources = Some(ak.clone().done().key); }
            ak.add("manifest", [self.hashes.of(&man).ok()?.to_hex().to_string()]);
            Some(ak.done())
        })();
        if self.recall(&step, action.as_ref(), &at, &out_names)?.is_some() && made.iter().all(|o| o.exists()) {
            self.done(&step, Rec { key, ..Default::default() });
            self.worked(&step, t, crate::cache::RESTORED);
            return Ok(());
        }
        let l = Link { proto, keep_rules: rules.as_deref(), android_jar: &sdk.boot, manifest: &man, layers: &layers, out: &ap, r_txt: &txt, stable_ids_out: None, stable_ids_in: None, package: None, no_compress: &pk.no_compress, locales: &pk.locales, density: None, split: Self::split_of(&split) };
        let digest = |p: &Path| self.hashes.of(p).ok().map(|h| h.to_hex().to_string());
        let previous = last.as_ref().map(|r| r.gives.as_slice()).unwrap_or_default();
        // R classes are a pure function of the ordered packages, their own
        // symbol tables, final-field policy and the *linked* symbol table.
        let same_r = || matches!(previous, [inputs, symbols, classes, ..]
            if Some(inputs) == r_inputs.as_ref() && Some(symbols) == digest(&txt).as_ref()
                && Some(classes) == digest(&jar).as_ref());
        let relink = || {
            let [_, _, _, layers, xml, archive, warnings @ ..] = previous else { return None };
            if layers != resources.as_ref()? || !same_r() || archive != &digest(&ap)? { return None; }
            let old = self.previous_manifests.lock().unwrap().remove(&man)?;
            if blake3::hash(old.as_bytes()).to_hex().as_str() != xml { return None; }
            self.aapt().ok()?.relink_metadata(&l, &old).then(|| warnings.to_vec())
        };
        let warnings = if let Some(warnings) = relink() {
            why = "manifest metadata changed";
            warnings
        } else {
            let done = android(self.aapt()?.link(&l)).map_err(|e| mods.iter().fold(self.name_layouts(m, self.local(e)), |e, x| self.name_layouts(x, e)))?;
            if same_r() {
                why = "linked resource symbols unchanged";
            } else {
                let mut all = android(Table::read(&txt))?;
                if split.is_some() { all.fill_from(&android(Table::read(&self.at(&owner.path).join("R-all.txt")))?); }
                let mut own = if m.tests.is_none() { vec![(a.namespace.clone(), self.table(m)?)] } else { vec![] };
                own.extend(self.tables_of(&mods, &libs)?);
                put(&jar, &android(rclass::app_jar(&own.iter().map(|x| (x.0.as_str(), &*x.1)).collect::<Vec<_>>(), &all, final_fields))?)?;
            }
            done.warnings.into_iter().map(|w| self.local(w)).collect()
        };
        self.notes.lock().unwrap().extend(warnings.iter().cloned());
        let gives = (|| {
            let mut proof = vec![r_inputs?, digest(&txt)?, digest(&jar)?];
            // Keep only diagnostics independent of the edited XML. Both
            // standalone links must also be free from diagnostics.
            // On small apps, just loading android.jar twice can take
            // longer than a full link. Avoid even hashing the old archive.
            let large = ap.metadata().is_ok_and(|m| m.len() >= 1_000_000);
            let independent = warnings.iter().all(|w| w.starts_with("warn: removing resource ")
                && w.ends_with(" without required default value."));
            if let Some(layers) = resources.filter(|_| large && independent) {
                proof.extend([layers, digest(&man)?, digest(&ap)?]);
                proof.extend(warnings.iter().cloned());
            }
            Some(proof)
        })().unwrap_or_default();
        self.keep(&step, action.as_ref(), &at, &out_names, None, [&man].into_iter().chain(layers.iter()).map(PathBuf::as_path), warnings);
        self.done(&step, Rec { key, gives, ..Default::default() });
        self.worked(&step, t, why);
        Ok(())
    }

    /// The names of the resources of modules and libraries, with the package of each.
    pub fn tables_of(&self, mods: &[&Module], libs: &[&str]) -> Res<Vec<(String, Arc<Table>)>> {
        let mut own = vec![]; for x in mods { if let Some(y) = &x.android { if y.android_resources && (x.fixtures_of.is_none() || x.fixtures_android_resources()) { own.push((y.namespace.clone(), self.table(x)?)); } } }
        for l in libs { if let Some(y) = &self.library(l)?.1 { own.push((y.package.clone(), Arc::new(y.r_txt.as_ref().map_or(Ok(Table::default()), |p| android(Table::read_names(p)))?))); } } Ok(own)
    }
    /// Whether this module declares generated assets for the selected variant or still has stale outputs to clean.
    pub fn has_generated_assets(&self, m: &Module) -> bool {
        if m.is_synthetic() || crate::instrument::target(m).is_some() { return false; }
        m.android.as_ref().is_some_and(|a| a.licensee_asset.is_some() || !a.generated_assets_for(&self.variant(m)).is_empty())
            || self.at(&m.path).join("generated-assets").exists()
    }

    /// Deterministically copies declared generated asset inputs into `.tandoor/<variant>/<module>/generated-assets`.
    pub fn generated_assets(&self, m: &Module) -> Res {
        if m.is_synthetic() || crate::instrument::target(m).is_some() { return Ok(()); }
        let step = format!("{} assets", m.path);
        let at = self.at(&m.path).join("generated-assets");
        // Serialize staging per module output directory so concurrent callers
        // (e.g. parallel unit test runs reading asset_layers) cannot race.
        let lock = asset_lock(&at);
        let _guard = lock.lock().unwrap();
        let variant = self.variant(m);
        let rules = self.a(m)?.generated_assets_for(&variant);
        let licensee = self.a(m)?.licensee_asset.as_deref();
        if rules.is_empty() && licensee.is_none() {
            if at.exists() {
                let t = Instant::now();
                self.forget(&step)?;
                remove(&at)?;
                self.worked(&step, t, "removed generated assets");
            }
            return Ok(());
        }
        let mut all_planned: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut normalized: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut key_parts: Vec<String> = vec![];
        for (name, rule) in &rules {
            let sources = asset_sources(&self.p, m, rule)?;
            key_parts.push(format!("sources:{}", sources.len()));
            key_parts.extend(sources.iter().map(|path| s(path)));
            key_parts.push(format!("rule:{name}:into={}:flatten={}:inc={:?}:exc={:?}", rule.into, rule.flatten, rule.include, rule.exclude));
            let spec = assets::CopySpec {
                sources,
                into: rule.into.clone(),
                include: rule.include.clone(),
                exclude: rule.exclude.clone(),
                flatten: rule.flatten,
            };
            let planned = android(assets::plan_copy(&spec))?;
            for (dest, src) in planned {
                let norm = dest.strip_suffix(".gz").unwrap_or(&dest).to_string();
                if let Some(prev) = normalized.insert(norm, src.clone()) {
                    return Err(format!("{}: duplicate generated asset '{dest}' from {} and {}", m.path, prev.display(), src.display()));
                }
                key_parts.push(format!("{dest}={}", s(&src)));
                all_planned.insert(dest, src);
            }
        }
        if let Some(name) = licensee {
            if normalized.contains_key(name) || self.folders(m, "assets").iter().any(|d|
                d.join(name).exists() || d.join(format!("{name}.gz")).exists()) {
                return Err(format!("{}: duplicate Licensee asset '{name}'", m.path));
            }
            let bytes = crate::licensee::asset(&self.lock, &m.path, &variant.name, name)?;
            let source = self.at(&m.path).join("licensee/artifacts.json");
            put(&source, &bytes)?;
            key_parts.push(format!("licensee:{name}"));
            all_planned.insert(name.into(), source);
        }
        let mut files = BTreeMap::new();
        for src in all_planned.values() {
            files.insert(s(src), self.hashes.of(src)?.to_hex()[..32].to_string());
        }
        let r = Rec { key: hash(key_parts), files, gives: all_planned.keys().cloned().collect(), ..Default::default() };
        let outputs_ok = if all_planned.is_empty() {
            !at.exists()
        } else {
            at.is_dir() && list(&at, &|_| true).len() == all_planned.len() && all_planned.keys().all(|rel| at.join(rel).is_file())
        };
        let old = self.rec(&step).filter(|o| o.key == r.key && outputs_ok);
        if old.as_ref().is_some_and(|o| o.files == r.files) {
            return Ok(());
        }
        let why = self.why(old.as_ref(), &r);
        let t = Instant::now();
        self.forget(&step)?;
        android(assets::stage_copy(&at, &all_planned))?;
        self.done(&step, r);
        self.worked(&step, t, why);
        Ok(())
    }

    fn generated_asset_dir(&self, m: &Module) -> Res<Option<PathBuf>> {
        if m.android.is_none() || m.is_synthetic() || crate::instrument::target(m).is_some() { return Ok(None); }
        if self.has_generated_assets(m) {
            self.generated_assets(m)?;
        }
        let d = self.at(&m.path).join("generated-assets");
        Ok(d.is_dir().then_some(d))
    }

    // Android reads Compose resources from assets, not from classes.jar.
    // Use the same layers for a published AAR and an in-project dependency.
    pub fn module_assets(&self, m: &Module) -> Res<Vec<PathBuf>> {
        let mut dirs = self.folders(m, "assets");
        dirs.extend(self.generated_asset_dir(m)?);
        if m.android.is_some() { dirs.extend(self.compose_resources(m)?); }
        Ok(dirs)
    }

    /// The JVM classpath should expose the same resources as the packaged JAR.
    pub fn jvm_resources(&self, m: &Module) -> Res<Vec<PathBuf>> {
        let mut dirs = self.folders(m, "resources");
        if m.kind == ModuleKind::JvmLibrary { dirs.extend(self.compose_resources(m)?); }
        Ok(dirs)
    }

    /// The folders with the assets of an application or of tests, the strongest last.
    pub fn asset_layers(&self, m: &Module) -> Res<Vec<PathBuf>> {
        let mut l = vec![];
        for n in self.own_libs("manifests", m).into_iter().rev() {
            if !n.starts_with(':') {
                l.extend(self.library(n)?.1.as_ref().and_then(|a| a.assets.clone()));
            } else {
                l.extend(self.module_assets(self.module(n)?)?);
            }
        }
        l.extend(self.module_assets(m)?);
        Ok(l)
    }

    pub fn measured(&self, app: &Module) -> bool { !app.is_feature() && crate::lock::agent(app, &self.variant(app).build_type).is_some() }
    /// The common part of every request to D8.
    pub fn d8(&self, step: &str, app: &Module) -> Res<(Msg, String)> {
        let a = self.a(app)?; let min = self.min_sdk(app).to_string(); let debug = self.debuggable(app).to_string(); let sdk = self.sdk(a)?; let k = hash([&min, &debug, &self.tool_sum("d8"), &self.hashes.of(&sdk.boot)?.to_hex().to_string(), &self.desugar_sum(a), &self.tool_sum("worker")]);
        Ok((Msg::step(step).all("d8", self.tool("d8")?.iter().map(|f| s(f)).collect::<Vec<_>>().iter().map(String::as_str)).with("minSdk", min).with("debug", debug), k))
    }
    pub fn desugaring(&self) -> &[String] { self.lock.list(&crate::lock::key("desugaring", &self.app, &self.v.name)) }
    pub fn desugar_sum(&self, a: &Android) -> String { if a.desugaring.is_none() { return "none".into(); } hash(self.desugaring().iter().map(|l| self.sum(l))) }
    pub fn desugar_config(&self, a: &Android) -> Res<Option<PathBuf>> {
        if a.desugaring.is_none() { return Ok(None); } let l = self.desugaring().iter().find(|n| n.contains("_configuration")).ok_or("the library for desugaring brings no configuration with it: it must be one of com.android.tools:desugar_jdk_libs")?; Ok(self.library(l)?.0.first().cloned())
    }
    /// What happens to every class of the application on the way to dex.
    pub fn dex_request(&self, app: &Module, hilt: bool) -> Res<(Msg, String)> {
        let a = self.a(app)?; let (mut q, k) = self.d8("dex", app)?; let sdk = self.sdk(a)?; q = q.with("library", s(&sdk.boot)); if !self.debuggable(app) { q = q.with("apiModel", "true"); }
        if let Some(c) = self.desugar_config(a)? { q = q.with("desugarLib", s(&c)); } let (perf, cov) = (app.features.firebase_performance, self.measured(app)); if hilt { q = q.with("hilt", "true"); } if perf { q = q.with("perf", "true"); }
        if cov { for f in self.tool("jacoco")? { q = q.with("jacoco", s(&f)); } } if hilt || perf { for f in self.tool("transform")? { q = q.with("tool", s(&f)); } for f in &sdk.full { q = q.with("boot", s(f)); } }
        Ok((q, hash([k, format!("{hilt} {perf} {cov}{}", if self.debuggable(app) { "" } else { " apiModel" }), if hilt || perf { self.tool_sum("transform") } else { String::new() }, if cov { self.tool_sum("jacoco") } else { String::new() }])))
    }
    /// Classes that an application may have only once: when it is for debugging all of them are there, otherwise each step leaves those that it needs beside its dex files.
    fn globals(&self, app: &Module, out: &Path) -> String { if self.debuggable(app) { "universal".into() } else { s(out) } }
    /// What all libraries of an application have in common on the way to dex: the request, and a hash of it.
    pub fn libraries_dex(&self, app: &Module) -> Res<(Msg, String)> {
        // Firebase asks for superclasses, which may be in any other library.
        let (q, k) = self.dex_request(app, false)?; let (_, libs) = self.parts(app)?; let around = if app.features.firebase_performance { hash(libs.iter().map(|l| self.sum(l))) } else { String::new() }; Ok((q, hash([k, around])))
    }
    /// What a conversion of libraries depends on, for the action cache. `key` stands for the request without its
    /// `android.jar`'s neighbours, which are only read for some of them (`full`).
    fn library_action(&self, app: &Module, kind: &'static str, key: &str, full: bool) -> Option<crate::cache::Action> {
        let mut k = self.jvm_action(kind)?; k.add("request", [key]);
        if full { for f in &self.sdk(self.a(app).ok()?).ok()?.full { k.add("boot", [self.hashes.of(f).ok()?.to_hex().as_str()]); } }
        Some(k.done())
    }
    /// A library's dex files, made once per machine for the same settings.
    pub fn library_dex(&self, app: &Module, l: &str, all: &(Msg, String)) -> Res<Option<PathBuf>> {
        let lib = self.library(l)?; if lib.0.is_empty() { return Ok(None); }
        let key = hash([&self.sum(l), &all.1]); let own = if l.starts_with("./") { &lib.0[..] } else { &[] };
        self.shared_action(&format!("{l} dex"), "dex", &key, || self.library_action(app, "librarydex", &key, app.features.firebase_performance), own, |d| {
            let mut q = all.0.clone(); if app.features.firebase_performance { let (_, libs) = self.parts(app)?; for x in &libs { for j in &self.library(x)?.0 { q = q.with("classpath", s(j)); } } } let big = lib.0.iter().filter_map(|j| fs::metadata(j).ok()).map(|m| m.len()).sum::<u64>() > 2_000_000;
            for j in &lib.0 { q = q.with("in", s(j)); } self.call(q.with("out", s(d)).with("globals", self.globals(app, d)).with("threads", if big && crate::sched::aside(self.threads) == self.threads { self.threads.to_string() } else { "1".into() }))?; Ok(())
        }).map(Some)
    }
    /// The parts of dex that depend only on versions: classes shared by all, and the library that replaces parts of `java.*`.
    pub fn fixed_dex(&self, app: &Module) -> Res<Vec<PathBuf>> {
        let a = self.a(app)?; let sdk = self.sdk(a)?; let (q, k) = self.d8("global-synthetics", app)?; let mut v = vec![self.shared_action(&format!("{} fixed dex", app.path), "synthetics", &k, || self.library_action(app, "synthetics", &k, false), &[], |d| self.call(q.with("library", s(&sdk.boot)).with("out", s(d))).map(|_| ()))?];
        if let Some(c) = self.desugar_config(a)? { let (mut q, k) = self.d8("l8", app)?; v.push(self.shared_action(&format!("{} fixed dex", app.path), "desugaring", &k, || self.library_action(app, "desugaring", &k, true), &[], |d| { for l in self.desugaring() { for j in &self.library(l)?.0 { q = q.with("in", s(j)); } } for f in &sdk.full { q = q.with("library", s(f)); } self.call(q.with("desugarLib", s(&c)).with("out", s(d))).map(|_| ()) })?); }
        Ok(v)
    }
    /// The project's own classes to dex: only those that changed, then joined to one file per module. `below`: the modules this one uses, directly or not.
    pub fn dex(&self, app: &Module, m: &Module, below: &[&Module]) -> Res {
        let step = format!("{} dex", m.path); let at = self.at(&m.path); let (each, out, graph) = (at.join("dex-classes"), at.join("dex"), at.join("dex-graph")); let folders = self.class_folders(m); let hilt = m.features.hilt.is_some() && m.android.is_some(); let (mut q, k) = self.dex_request(app, hilt)?; let request = k.clone();
        let mut files = BTreeMap::new();
        for d in &folders {
            for p in list(d, &|n| n.ends_with(".class")) {
                files.insert(crate::files::below(&p, d), self.hashes.of(&p)?.to_hex()[..32].to_string());
            }
        }
        if m.path == app.path && hilt && app.features.firebase_performance { q = q.with("together", "true"); }
        // Hilt and Firebase ask for superclasses, also those in other modules.
        let mut libs = self.parts(app)?.1; for f in self.features(app)? { libs.extend(self.parts(f)?.1); } let looks = hilt || app.features.firebase_performance; let mut k = vec![k]; k.extend(folders.iter().map(|d| s(d)));
        if looks { k.push(self.hierarchy(below)?); k.extend(libs.iter().map(|l| self.sum(l))); } let r = Rec { key: hash(k), files, ..Default::default() }; let joined = self.debuggable(app);
        // D8 writes no dependency graph for a module without classes. Only reuse
        // that state while it stays empty. Adding the first class needs a full run.
        let old = self.rec(&step).filter(|o| o.key == r.key && each.is_dir() && (!joined || out.is_dir()) &&
            if o.files.is_empty() { r.files.is_empty() } else { !r.files.is_empty() && (!joined || graph.is_file()) });
        if old.as_ref().is_some_and(|o| o.files == r.files) { return Ok(()); }
        let mut why = self.why(old.as_ref(), &r); let t = Instant::now(); self.forget(&step)?;
        let parts = ["dex-classes", "dex", "dex-graph"];
        let mut action = None;
        let mut seed_key = None;
        if (old.is_none() || !joined) && !r.files.is_empty() {
            if let Some(mut k) = self.jvm_action("dex") {
                k.add("request", [&request, &joined.to_string(), q.get("together").unwrap_or("")]);
                if looks {
                    k.add("around", [self.hierarchy(below)?].into_iter().chain(libs.iter().map(|l| self.sum(l))));
                    for f in &self.sdk(self.a(app)?)?.full { k.add("boot", [self.hashes.of(f)?.to_hex().as_str()]); }
                }
                if joined && r.files.len() >= 100 {
                    let mut seed = k.clone();
                    seed.add("module", [&m.path]);
                    seed_key = Some(seed.done().key);
                }
                for d in &folders { k.add("classes", self.hashes.tree(d)?.into_iter().flat_map(|(n, h)| [n, h.to_hex().to_string()])); }
                action = Some(k.done());
            }
        }
        if self.recall(&step, action.as_ref(), &at, &parts)?.is_some() { self.done(&step, r); self.worked(&step, t, crate::cache::RESTORED); return Ok(()); }
        let mut old = old;
        let mut seeded = false;
        if old.is_none() {
            if let Some(sk) = &seed_key {
                if let Some((seed_dir, seed, tree)) = self.peek_seed("dex", sk) {
                    let changed_count = seed.files.keys().chain(r.files.keys()).collect::<BTreeSet<_>>()
                        .into_iter().filter(|n| seed.files.get(*n) != r.files.get(*n)).count();
                    if changed_count > 0 && changed_count * 4 <= r.files.len()
                        && seed_dir.join("dex-classes").is_dir() && seed_dir.join("dex-graph").is_file()
                        && self.restore_seed(&seed_dir, &at, &parts, &tree)
                    {
                        why = format!("incremental dex from local seed ({changed_count} changed classes)");
                        old = Some(seed);
                        seeded = true;
                    }
                }
            }
        }
        // An application for users is made in one piece in the end, so there is nothing to gain from doing single classes, and what they leave behind would stay.
        if let Some(o) = old.as_ref().filter(|_| joined) { for n in o.files.keys().chain(r.files.keys()).collect::<BTreeSet<_>>() { if o.files.get(n) != r.files.get(n) { q = q.with("changed", n.as_str()); } } } else { remove(&each)?; remove(&graph)?; remove(&out)?; }
        if looks { for x in below { for d in self.class_folders(x) { q = q.with("classpath", s(&d)); } } for l in &libs { for j in &self.library(l)?.0 { q = q.with("classpath", s(j)); } } }
        let mut notes = vec![];
        for d in &folders { q = q.with("in", s(d)); } fs::create_dir_all(&each).map_err(err(&each))?; if !r.files.is_empty() { notes.extend(self.call(q.with("out", s(&each)).with("graph", s(&graph)).with("globals", self.globals(app, &each)).with("perClass", "true").with("threads", "2"))?.notes); }
        if joined { fs::create_dir_all(&out).map_err(err(&out))?; } if joined && !r.files.is_empty() { let (q, _) = self.d8("dex-merge", app)?; notes.extend(self.call(q.with("in", s(&each)).with("out", s(&out)))?.notes); }
        self.keep(&step, action.as_ref(), &at, &parts, None, [], notes.into_iter().map(|n| n.text));
        if old.is_none() && !seeded {
            if let Some(sk) = &seed_key {
                self.save_seed("dex", sk, &at, &parts, &r);
            }
        }
        self.done(&step, r); self.worked(&step, t, why); Ok(())
    }
    /// Who extends what in the modules around one.
    fn hierarchy(&self, mods: &[&Module]) -> Res<String> {
        let mut k = vec![]; for m in mods { for p in ["kotlin", "javac", "kapt/classes"] { if let Some(v) = self.ver(&format!("{} {p}", m.path)) { k.push(self.supers(&v)?); } } } Ok(hash(k))
    }
    pub fn supers(&self, v: &crate::engine::Ver) -> Res<String> { Ok(hash(self.classes(v)?.iter().flat_map(|(n, c)| [n.clone(), c.supers.join(",")]))) }
    /// The classes R of an application, or those that a feature of it brings along.
    pub fn r_dex(&self, app: &Module, of: &Module) -> Res {
        let step = format!("{} R dex", of.path);
        let at = self.at(&of.path); let jar = at.join("R-all.jar"); let out = at.join("dex-R"); let (mut q, k) = self.dex_request(app, false)?; let h = self.hashes.of(&jar)?.to_hex().to_string();
        let key = hash([&k, &h]);
        if self.rec(&step).is_some_and(|r| r.key == key) && out.exists() { return Ok(()); }
        let why = if self.rec(&step).is_some() { "something it reads changed" } else { "first time" };
        self.forget(&step)?; let t = Instant::now();
        let action = (|| -> Option<crate::cache::Action> {
            let mut ak = self.jvm_action("rdex")?;
            ak.add("request", [&k, &h, &app.features.firebase_performance.to_string()]);
            if app.features.firebase_performance {
                for f in &self.sdk(self.a(app).ok()?).ok()?.full { ak.add("boot", [self.hashes.of(f).ok()?.to_hex().as_str()]); }
            }
            Some(ak.done())
        })();
        if self.recall(&step, action.as_ref(), &at, &["dex-R"])?.is_some() && out.exists() {
            self.done(&step, Rec { key, ..Default::default() });
            self.worked(&step, t, crate::cache::RESTORED);
            return Ok(());
        }
        remove(&out)?;
        if app.features.firebase_performance { q = q.with("classpath", s(&jar)); }
        let answer = self.call(q.with("in", s(&jar)).with("globals", self.globals(app, &out)).with("out", s(&out)))?;
        self.keep(&step, action.as_ref(), &at, &["dex-R"], None, [jar.as_path()], answer.notes.into_iter().map(|n| n.text));
        self.done(&step, Rec { key, ..Default::default() });
        self.worked(&step, t, why);
        Ok(())
    }

    /// Where files that are no classes and native libraries come from, and a hash of all of the first kind.
    pub fn file_inputs(&self, app: &Module) -> Res<Files> {
        let (mods, libs) = self.parts(app)?; let (mut java, mut natives, mut k) = (vec![], vec![], vec![]);
        for m in [app].into_iter().chain(mods.iter().copied()) {
            let sc = if m.path == app.path { Scope::App } else { Scope::Module };
            let mut add = |d: PathBuf, to: &mut Vec<Input>, classes: bool| -> Res {
                // DEX tracks bytecode separately. Filter before looking up any
                // stamps or hashes in Kotlin's potentially large output tree.
                for p in list(&d, &|n| classes || !n.ends_with(".class")) {
                    k.push(crate::files::below(&p, &d));
                    k.push(self.hashes.of(&p)?.to_hex().to_string());
                }
                k.push(s(&d));
                to.push(Input { path: d, scope: sc });
                Ok(())
            };
            for d in self.class_folders(m).into_iter().chain([self.at(&m.path).join("ksp/resources")].into_iter().filter(|d| d.is_dir())).chain(self.jvm_resources(m)?).chain(if m.features.protobuf.is_some() { self.folders(m, "proto") } else { vec![] }) { add(d, &mut java, false)?; } for d in self.folders(m, "jniLibs").into_iter().chain(m.features.native_code.as_ref().map(|_| self.native_libs(m))) { add(d, &mut natives, true)?; }
        }
        if self.measured(app) { let d = self.at(&app.path).join("jacoco"); put(&d.join(generated::JACOCO_AGENT.0), generated::JACOCO_AGENT.1.as_bytes())?; java.push(Input { path: d, scope: Scope::App }); }
        for l in &libs { let x = self.library(l)?; let inputs = || x.0.iter().map(|j| Input { path: j.clone(), scope: Scope::Library }); java.extend(inputs()); natives.extend(inputs()); if let Some(y) = &x.1 { natives.extend(y.jni.iter().map(|p| Input { path: p.clone(), scope: Scope::Library })); } k.push(self.sum(l)); }
        k.push(format!("{:?} {}", self.a(app)?.packaging, self.measured(app))); Ok((java, natives, k))
    }
    fn java_rules(&self, app: &Module) -> Res<Rules> {
        let pk = &self.a(app)?.packaging; let mut merge: Vec<&str> = DEFAULT_MERGES.to_vec(); merge.extend(pk.resource_merge.iter().map(String::as_str)); let mut no: Vec<&str> = pk.resource_excludes.iter().map(String::as_str).collect(); no.extend(DEFAULT_EXCLUDES); let pick: Vec<&str> = pk.resource_pick_first.iter().map(String::as_str).collect();
        android(Rules::new(&pick, &merge, &no).and_then(|r| r.exclude(APK_EXCLUDES)))
    }
    /// The files that are no classes, as the application gets them.
    pub fn merged_java(&self, app: &Module, java: &[Input]) -> Res<Vec<Entry>> {
        let j = android(javares::merge(java, &self.java_rules(app)?, &self.a(app)?.packaging.no_compress, self.threads))?;
        self.notes.lock().unwrap().extend(j.warnings);
        Ok(j.entries)
    }
    /// Only where the build file or the command line asks for it. A key that cannot be read is an error instead.
    pub fn unsigned(&self, app: &Module) -> bool {
        let variant = self.variant(app);
        self.leave_unsigned || app.android.as_ref().is_some_and(|a| a.signing_for(&variant).is_none())
    }
    /// Path for a single APK (when `abi` is `None`), a per-ABI split APK, or the universal split APK.
    pub fn apk_path(&self, app: &Module, abi: Option<&str>) -> PathBuf {
        let base = app.path.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or(&self.p.name);
        let variant = self.variant(app).name;
        let unsigned = if self.unsigned(app) { "-unsigned" } else { "" };
        match abi {
            Some(abi) => self.at(&app.path).join(format!("{base}-{abi}-{variant}{unsigned}.apk")),
            None => self.at(&app.path).join(format!("{base}-{variant}{unsigned}.apk")),
        }
    }

    /// Density-only splits have a universal APK. With both filters, AGP also builds one all-density APK per ABI.
    pub fn apk_outputs(&self, app: &Module) -> Res<Vec<ApkOutput>> {
        let splits = &self.a(app)?.splits;
        let (abi, density) = (&splits.abi, &splits.density);
        if app.kind != ModuleKind::AndroidApplication || !abi.enable && !density.enable {
            return Ok(vec![ApkOutput { path: self.apk_path(app, None), ..Default::default() }]);
        }
        let mut outputs = vec![];
        let mut add = |abi: Option<&str>, density: Option<&str>| {
            let tag = match (abi, density) {
                (Some(a), Some(d)) => format!("{d}{}", tandoor_xdl::project::upper(a)),
                (Some(t), None) | (None, Some(t)) => t.to_string(),
                (None, None) => "universal".into(),
            };
            outputs.push(ApkOutput { abi: abi.map(String::from), density: density.map(String::from),
                path: self.apk_path(app, Some(&tag)), tag: Some(tag) });
        };
        let abis = abi.abis();
        let densities = density.densities();
        if abi.enable {
            for a in &abis {
                if !density.enable || density.universal_apk { add(Some(a), None); }
                for d in &densities { add(Some(a), Some(d)); }
            }
            if abi.universal_apk { add(None, None); }
        } else {
            for d in &densities { add(None, Some(d)); }
            if density.universal_apk { add(None, None); }
        }
        if outputs.is_empty() { return Err(format!("{}: no enabled APK outputs", app.path)); }
        Ok(outputs)
    }

    fn bundle_path(&self, app: &Module, unsigned: bool) -> PathBuf {
        let base = app.path.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or(&self.p.name);
        self.at(&app.path).join(format!("{base}-{}{}.aab", self.variant(app).name, if unsigned { "-unsigned" } else { "" }))
    }

    /// Prefer the universal APK, otherwise the first sorted split.
    pub fn product(&self, app: &Module, store: bool) -> PathBuf {
        if store {
            return self.bundle_path(app, self.unsigned(app));
        }
        let outputs = self.apk_outputs(app).unwrap_or_default();
        outputs.iter().find(|o| o.tag.as_deref() == Some("universal")).or(outputs.first())
            .map_or_else(|| self.apk_path(app, None), |o| o.path.clone())
    }

    /// Link the split manifest against the same resource layers and IDs as the base APK.
    fn split_resources(&self, app: &Module, output: &ApkOutput, name: Option<&str>, ap: &Path) -> Res<Vec<Entry>> {
        let at = self.at(&app.path);
        let dir = at.join("apk-splits").join(output.tag.as_deref().unwrap());
        let (man, linked, txt) = (dir.join("AndroidManifest.xml"), dir.join("linked.ap_"), dir.join("R.txt"));
        let a = self.a(app)?;
        let density = output.density.as_deref();
        let source = at.join("AndroidManifest.xml");
        let xml = fs::read_to_string(&source).map_err(err(&source))?;
        put(&man, split_manifest(&xml, name, density, &a.splits.density.compatible_screens)?.as_bytes())?;
        let (layers, _) = self.layers(app)?;
        android(self.aapt()?.link(&Link { proto: false, keep_rules: None, android_jar: &self.sdk(a)?.boot,
            manifest: &man, layers: &layers, out: &linked, r_txt: &txt, stable_ids_out: None, stable_ids_in: None,
            package: None, no_compress: &a.packaging.no_compress, locales: &a.packaging.locales, density, split: None }))?;
        let mut entries = android(apk::linked_resources(&linked))?;
        // Keep optimized paths and the result of R8 resource shrinking for release builds.
        if ap.ends_with("small.ap_") {
            let filtered = dir.join("small.ap_");
            let mut small = if let Some(d) = density {
                let result = std::process::Command::new(self.aapt_file()?).arg("optimize").arg(ap)
                    .args(["--target-densities", d, "-o"]).arg(&filtered).output().map_err(|e| e.to_string())?;
                if !result.status.success() { return Err(String::from_utf8_lossy(&result.stderr).into_owned()); }
                android(apk::linked_resources(&filtered))?
            } else { android(apk::linked_resources(ap))? };
            small.retain(|e| e.name != "AndroidManifest.xml");
            entries.retain(|e| e.name == "AndroidManifest.xml");
            entries.extend(small);
            if self.shrinks(app)? {
                for e in &mut entries { e.stored |= tandoor_android::packaging::is_stored(&e.name, &a.packaging.no_compress); }
            }
        }
        Ok(entries)
    }

    /// Where the finished library artifact (`.jar` or `.aar`) goes.
    pub fn library_product(&self, m: &Module) -> PathBuf {
        let base = m.project_path().rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or(&self.p.name);
        match m.kind {
            ModuleKind::JvmLibrary => self.at(&m.path).join(format!("{base}.jar")),
            _ => {
                let v = self.variant(m).name;
                let suffix = if v.is_empty() { String::new() } else { format!("-{v}") };
                self.at(&m.path).join(format!("{base}{suffix}.aar"))
            }
        }
    }

    fn collect_jar_entries(&self, m: &Module) -> Res<(BTreeMap<String, Vec<u8>>, Vec<String>)> {
        let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut key_parts = vec![];
        let mut dirs = self.class_folders(m);
        let ksp_res = self.at(&m.path).join("ksp/resources");
        if ksp_res.is_dir() { dirs.push(ksp_res); }
        dirs.extend(self.jvm_resources(m)?);
        if m.features.protobuf.is_some() { dirs.extend(self.folders(m, "proto")); }
        for d in dirs {
            key_parts.push(s(&d));
            for f in list(&d, &|_| true) {
                let rel = crate::files::below(&f, &d).replace('\\', "/");
                let h = self.hashes.of(&f)?;
                key_parts.push(rel.clone());
                key_parts.push(h.to_hex().to_string());
                let data = fs::read(&f).map_err(err(&f))?;
                if let Some(prev) = entries.get(&rel) {
                    if prev != &data {
                        return Err(format!("{}: duplicate jar entry {rel} with differing content", m.path));
                    }
                } else {
                    entries.insert(rel, data);
                }
            }
        }
        Ok((entries, key_parts))
    }

    /// Packages a deterministic JVM `.jar` or Android `.aar` for a library module.
    pub fn pack_library(&self, m: &Module) -> Res {
        let out = self.library_product(m);
        let (jar_entries, mut k) = self.collect_jar_entries(m)?;
        if m.kind == ModuleKind::JvmLibrary {
            let step = format!("{} jar", m.path);
            self.keyed(&step, hash(k), &[&out], || {
                let bytes = android(tandoor_android::aar::pack_jar(&jar_entries))?;
                put(&out, &bytes)?;
                Ok(vec![])
            })?;
            return Ok(());
        }
        let a = self.a(m)?;
        let v = self.variant(m);
        let at = self.at(&m.path);
        let manifest_path = at.join("AndroidManifest.xml");
        let r_txt_path = at.join("R.txt");
        k.push(self.hashes.of(&manifest_path)?.to_hex().to_string());
        let r_txt = if r_txt_path.is_file() {
            k.push(self.hashes.of(&r_txt_path)?.to_hex().to_string());
            Some(fs::read(&r_txt_path).map_err(err(&r_txt_path))?)
        } else { None };

        let collect_tree = |dirs: &[PathBuf], k: &mut Vec<String>| -> Res<BTreeMap<String, Vec<u8>>> {
            let mut map = BTreeMap::new();
            for d in dirs {
                if !d.is_dir() { continue; }
                k.push(s(d));
                for f in list(d, &|_| true) {
                    let rel = crate::files::below(&f, d).replace('\\', "/");
                    k.push(rel.clone());
                    k.push(self.hashes.of(&f)?.to_hex().to_string());
                    map.insert(rel, fs::read(&f).map_err(err(&f))?);
                }
            }
            Ok(map)
        };

        let mut res_dirs = self.folders(m, "res");
        for sub in ["generated-res/resValues", "generated-res/aboutlibraries"] {
            let gen_res = at.join(sub);
            if gen_res.is_dir() { res_dirs.push(gen_res); }
        }
        let mut res = BTreeMap::new();
        for (i, d) in res_dirs.iter().enumerate() {
            res.extend(collect_tree(&[d.clone()], &mut k)?);
            // Android's plugin publishes layouts without data binding, and says beside them what was in there.
            if self.data_binding(m).is_some() { res.extend(collect_tree(&[at.join("layouts/res").join(i.to_string())], &mut k)?); }
        }
        let (mut data_binding, mut data_binding_log) = (BTreeMap::new(), BTreeMap::new());
        if self.data_binding(m).is_some() {
            data_binding = collect_tree(&[at.join("binding-out")], &mut k)?;
            data_binding_log = collect_tree(&[at.join("binding-log")], &mut k)?;
        }

        let assets = collect_tree(&self.module_assets(m)?, &mut k)?;

        let mut jni_dirs = self.folders(m, "jniLibs");
        if m.features.native_code.is_some() {
            let native_dir = self.native_libs(m);
            if native_dir.is_dir() { jni_dirs.push(native_dir); }
        }
        let jni = collect_tree(&jni_dirs, &mut k)?;

        let prefab = if crate::prefab::published(m).is_empty() { BTreeMap::new() } else { collect_tree(&[self.prefab_dir(m).join("prefab")], &mut k)? };

        let aidl_dirs = self.folders(m, "aidl");
        let aidl = collect_tree(&aidl_dirs, &mut k)?;

        let mod_dir = self.p.root.join(&m.dir);
        let mut proguard_parts = vec![];
        for rel in a.consumer_rules_for(&v) {
            let f = mod_dir.join(rel);
            k.push(s(&f));
            k.push(self.hashes.of(&f)?.to_hex().to_string());
            proguard_parts.push(fs::read_to_string(&f).map_err(err(&f))?);
        }
        for d in self.folders(m, "keepRules") {
            for f in list(&d, &|_| true) {
                k.push(s(&f));
                k.push(self.hashes.of(&f)?.to_hex().to_string());
                proguard_parts.push(fs::read_to_string(&f).map_err(err(&f))?);
            }
        }
        let proguard = (!proguard_parts.is_empty()).then(|| {
            let mut text = proguard_parts.join("\n");
            if !text.ends_with('\n') { text.push('\n'); }
            text.into_bytes()
        });

        let mut bp_parts = vec![];
        let legacy_bp = mod_dir.join("src/main/baseline-prof.txt");
        if legacy_bp.is_file() {
            k.push(s(&legacy_bp));
            k.push(self.hashes.of(&legacy_bp)?.to_hex().to_string());
            bp_parts.push(fs::read_to_string(&legacy_bp).map_err(err(&legacy_bp))?);
        }
        for d in self.folders(m, "baselineProfiles") {
            for f in list(&d, &|_| true) {
                k.push(s(&f));
                k.push(self.hashes.of(&f)?.to_hex().to_string());
                bp_parts.push(fs::read_to_string(&f).map_err(err(&f))?);
            }
        }
        let baseline_prof = (!bp_parts.is_empty()).then(|| {
            let mut text = bp_parts.join("\n");
            if !text.ends_with('\n') { text.push('\n'); }
            text.into_bytes()
        });

        let metadata = format!(
            "aarFormatVersion=1.0\naarMetadataVersion=1.0\nminCompileSdk={}\nminCompileSdkExtension=0\nminAndroidGradlePluginVersion={}\n",
            a.compile_sdk, self.p.android_plugin.version()
        );
        k.push(metadata.clone());

        let step = format!("{} aar", m.path);
        self.keyed(&step, hash(k), &[&out], || {
            let classes_jar = android(tandoor_android::aar::pack_jar(&jar_entries))?;
            let spec = tandoor_android::aar::AarSpec {
                manifest: fs::read(&manifest_path).map_err(err(&manifest_path))?,
                classes_jar,
                r_txt,
                res,
                assets,
                jni,
                proguard,
                aidl,
                baseline_prof,
                metadata: Some(metadata.into_bytes()),
                libs: BTreeMap::new(),
                data_binding,
                data_binding_log,
                prefab,
            };
            let bytes = android(tandoor_android::aar::pack_aar(&spec))?;
            put(&out, &bytes)?;
            Ok(vec![])
        })?;
        Ok(())
    }
    /// Puts everything together: as an APK (or per-ABI split APKs) for devices, or as a bundle for a store.
    pub fn pack(&self, app: &Module, bundle: bool) -> Res {
        let at = self.at(&app.path); let a = self.a(app)?;
        let abis = a.abis_for(&self.variant(app));
        let abi_splits = !bundle && app.kind == ModuleKind::AndroidApplication && a.splits.abi.enable;
        let split_abis = if abi_splits { a.splits.abi.abis() } else { vec![] };
        if abi_splits && !a.splits.abi.accepts_filters(&abis) {
            return Err(format!("{}: cannot combine splits.abi with abiFilters ({})", app.path, abis.join(", ")));
        }
        let splits = &a.splits;
        let base_code = if !bundle && (!splits.abi.version_code_offsets.is_empty() || !splits.density.version_code_offsets.is_empty()) {
            self.app_id(app)?.1.and_then(|n| i32::try_from(n).ok()).filter(|&n| n > 0)
                .ok_or_else(|| format!("{}: versionCodeOffsets require a positive 32-bit versionCode", app.path))?
        } else { 0 };
        let apk_targets = if bundle { vec![] } else { self.apk_outputs(app)? };
        let (mods, libs) = self.parts(app)?; let out = self.product(app, bundle); let rj = at.join("R-all.jar"); let (debug, small) = (self.debuggable(app), self.minified(app)?); let ap = at.join(if bundle { if self.shrinks(app)? { "r8/resources.pb" } else { "bundle.ap_" } } else if debug && !small { "linked.ap_" } else { "small.ap_" });
        let (java, natives, mut k) = self.file_inputs(app)?; let mut classes = vec![rj.clone()]; for l in &libs { classes.extend(self.library(l)?.0.iter().cloned()); }
        if debug && !bundle && self.deflate_versions() { k.push("deflate debug Java version markers".into()); }
        let dex = if debug && !small {
            let mut dex = vec![at.join("dex"), at.join("dex-R")]; dex.extend(mods.iter().map(|m| self.at(&m.path).join("dex"))); let all = self.libraries_dex(app)?; for l in &libs { dex.extend(self.library_dex(app, l, &all)?); } dex.extend(self.fixed_dex(app)?); dex
        } else { self.release_dex(app)? };
        self.check_features(app, bundle)?; let features = if bundle { self.features(app)? } else { vec![] }; let parts = features.iter().map(|f| self.feature_part(app, f)).collect::<Res<Vec<_>>>()?; k.extend(parts.iter().map(|p| p.key.clone())); k.extend(self.packs_key(app)?);
        if bundle { for (m, _) in self.packs(app)? { k.push(self.hashes.of(&self.at(&m.path).join("bundle.ap_"))?.to_hex().to_string()); } } else { self.note_packs(app)?; }
        for f in &features { classes.push(self.at(&f.path).join("R-all.jar")); for l in self.parts(f)?.1 { classes.extend(self.library(l)?.0.iter().cloned()); } }
        let layers = self.asset_layers(app)?; let rest = small.then(|| at.join("r8/java.jar")).filter(|f| f.is_file()); if let Some(f) = &rest { k.push(self.hashes.of(f)?.to_hex().to_string()); }
        let mut more: Vec<(&str, Vec<u8>)> = vec![]; if !debug { more.push(("META-INF/version-control-info.textproto", self.version_control().into_bytes())); if !bundle { for (n, f) in [("assets/dexopt/baseline.prof", "baseline.prof"), ("assets/dexopt/baseline.profm", "baseline.profm")] { let f = at.join("profile").join(f); if f.is_file() { more.push((n, fs::read(&f).map_err(err(&f))?)); } } } } let facts = if bundle { self.bundle_facts(app)? } else { vec![] }; k.extend(more.iter().chain(&facts).map(|m| hash([m.0.to_string(), blake3::hash(&m.1).to_hex().to_string()]))); if bundle { k.push(format!("{:?}", a.bundle)); }
        for d in &layers { k.push(s(d)); if d.starts_with(&self.p.root) || d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } }
        for d in &dex { k.push(s(d)); if d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().map(|f| f.1.to_hex().to_string())); } }
        k.push(format!("abis {abis:?} splits {split_abis:?} {}", abi_splits && a.splits.abi.universal_apk));
        if !bundle {
            k.push(format!("{splits:?}"));
            if splits.density.enable || !splits.abi.version_names.is_empty() {
                k.extend(self.layers(app)?.1);
                k.push(self.hashes.of(&at.join("AndroidManifest.xml"))?.to_hex().to_string());
                k.push(self.tool_sum("aapt2"));
            }
        }
        let symbols = self.native_symbols(app)?;
        k.push(symbols.key.clone());
        if !debug && small {
            if let Some(note) = self.compose_mapping_diagnostic(app) {
                self.notes.lock().unwrap().insert(note);
            }
        }
        // Android's signer also supports JCEKS stores, irrespective of the filename.
        let signed_apk = !bundle && !self.unsigned(app);
        // Read configured release stores with the JDK just as Gradle does. Debug
        // bundles keep the native signer except for the existing JCEKS case.
        let release_bundle = bundle && !self.unsigned(app) && a.signing_for(&self.variant(app)).is_some_and(|name| name != "debug");
        let jceks = !release_bundle && !self.unsigned(app) && self.jceks(app)?;
        let jdk_bundle = release_bundle || (bundle && jceks);
        if jdk_bundle { k.extend(["jdk-bundle-rsa-v2".into(), s(&self.java)]); }
        let apksigner = if signed_apk && (self.min_sdk(app) < 24 || jceks) {
            let version = self.p.android_build_tools.as_deref().unwrap_or("36.0.0");
            if version.is_empty() || !version.starts_with(|c: char| c.is_ascii_digit())
                || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)) {
                return Err("invalid Android Build Tools version".into());
            }
            let jar = self.sdk_root()?.join("build-tools").join(version).join("lib/apksigner.jar");
            if !jar.is_file() {
                return Err(format!("This APK needs apksigner. Install it with sdkmanager \"build-tools;{version}\""));
            }
            k.extend(["sdk-apksigner".into(), self.hashes.of(&jar)?.to_hex().to_string(), s(&self.java)]);
            Some(jar)
        } else { None };
        k.extend([self.hashes.of(&ap)?.to_hex().to_string(), self.min_sdk(app).to_string(), self.p.android_plugin.version().into(), self.signature(app)?]); let id = hash(&k); let step = format!("{} {}", app.path, if bundle { "bundle" } else { "apk" });
        let archive = at.join(crate::symbols::ARCHIVE);
        let mut outputs: Vec<&Path> = if bundle { vec![out.as_path()] } else { apk_targets.iter().map(|o| o.path.as_path()).collect() };
        if !bundle && self.rec(&step).is_some_and(|r| r.gives.iter().any(|s| s == crate::symbols::ARCHIVE)) {
            outputs.push(archive.as_path());
        }
        self.keyed(&step, id, &outputs, || {
            self.keyed(&format!("{} duplicates", app.path), { let mut k: Vec<String> = libs.iter().map(|l| self.sum(l)).chain([self.hashes.of(&rj)?.to_hex().to_string()]).collect(); for f in &features { k.push(self.hashes.of(&self.at(&f.path).join("R-all.jar"))?.to_hex().to_string()); k.extend(self.parts(f)?.1.iter().map(|l| self.sum(l))); } hash(k) }, &[], || {
                let l = android(tandoor_android::par_map(&classes, self.threads, |j| dupclasses::class_list(j)))?; let n: Vec<String> = classes.iter().map(|c| s(c)).collect(); android(dupclasses::check(&n.iter().map(String::as_str).zip(l.iter().map(Vec::as_slice)).collect::<Vec<_>>()))?; Ok(vec![])
            })?;
            let pk = &a.packaging; let nr = android(Rules::new(&pk.native_pick_first, &[], &pk.native_excludes))?;
            let merge_abis: &[String] = if abi_splits && !a.splits.abi.universal_apk {
                &split_abis
            } else {
                &abis
            };
            let options = native::Options { abis: merge_abis, compressed: pk.compress_native, threads: self.threads };
            // R8 already merged Java resources. Otherwise inspect every shared
            // jar only once, even when a single changed dex triggered packaging.
            let (mut n, resources) = if small {
                (android(native::merge(&natives, &nr, &options))?, vec![])
            } else {
                let (n, j) = android(native::merge_with_java(&natives, &nr, &options, &java, &self.java_rules(app)?, &pk.no_compress))?;
                self.notes.lock().unwrap().extend(j.warnings);
                (n, j.entries)
            };
            let mut native_debug = symbols.process(self, &mut n.entries, &mut n.warnings)?;
            if !debug && app.features.crashlytics.is_some() && !n.entries.is_empty() {
                n.warnings.push(format!("{}: Tandoor does not upload native symbols to Crashlytics", app.path));
            }
            let mut base = android(apk::linked_resources(&ap))?; if self.shrinks(app)? { for x in &mut base { x.stored |= tandoor_android::packaging::is_stored(&x.name, &pk.no_compress); } } // R8 packs all of them.
            let resource_count = base.len();
            if small { if let Some(f) = &rest { base.extend(android(apk::linked_resources(f))?.into_iter().map(|x| Entry { stored: tandoor_android::packaging::is_stored(&x.name, &pk.no_compress), ..x })); } } else { base.extend(resources); }
            base.extend(android(assets::merge(&layers, &pk.no_compress))?); let (name, meta) = generated::app_metadata(self.p.android_plugin.version()); base.push(Entry { name: name.into(), source: Source::Bytes(meta.into_bytes()), stored: false });
            // Android reads the profile straight from the package.
            for (n, b) in more { base.push(Entry { name: n.into(), stored: n.starts_with("assets/dexopt/"), source: Source::Bytes(b) }); }
            base.extend(android(apk::dex_files(&dex.iter().filter(|d| d.is_dir()).cloned().collect::<Vec<_>>(), !bundle && !pk.compress_dex.unwrap_or(self.min_sdk(app) < 28)))?);
            let signer = (!jdk_bundle && apksigner.is_none() && !self.unsigned(app)).then(|| self.signer(app)).transpose()?;
            if !bundle { let more = self.packs_in_apk(app, &base)?; base.extend(more); }
            if bundle {
                base.extend(n.entries);
                let b = &a.bundle; let splits = Splits { abi: b.split_abi, density: b.split_density, language: b.split_language, archive: b.archive }; let mut e = android(bundle::module("base", base))?;
                for (f, part) in features.iter().zip(&parts) { let (more, symbols) = self.feature_entries(app, f, part, &mut n.warnings)?; e.extend(more); native_debug.extend(symbols); }
                for (m, p) in self.packs(app)? { e.extend(self.pack_entries(m, p)?); }
                e.push(Entry { name: "BundleConfig.pb".into(), source: Source::Bytes(bundle::config(&splits, pk.compress_native, &pk.no_compress)), stored: false });
                for (name, data) in native_debug {
                    e.push(Entry { name: format!("BUNDLE-METADATA/com.android.tools.build.debugsymbols/{name}"), source: Source::Bytes(data), stored: false });
                }
                for (n, b) in facts { e.push(Entry { name: format!("BUNDLE-METADATA/{n}"), source: Source::Bytes(b), stored: false }); }
                let key = if self.unsigned(app) { None } else { self.key(app)? };
                let alias = key.as_ref().map_or(sign::DEBUG_ALIAS, |k| &k.2);
                let sign_file = |bytes: &[u8]| match (&signer, &key) {
                    (Some(native), _) => native.pkcs7(bytes),
                    (None, Some(key)) => self.sign_bundle_file(key, bytes).map_err(tandoor_android::Error::new),
                    _ => Err(tandoor_android::Error::new("no signing key for this bundle")),
                };
                let signing = (!self.unsigned(app)).then_some((&sign_file as &bundle::SignFile, alias));
                android(bundle::write(&out, e, signing, self.threads))?;
                // As with APKs, no older bundle stays beside this one under the other name.
                remove(&self.bundle_path(app, !self.unsigned(app)))?;
                return Ok(n.warnings);
            }
            if native_debug.is_empty() { remove(&archive)?; } else {
                put(&archive, &android(tandoor_android::zip::stored(&native_debug))?)?;
                n.warnings.push(crate::symbols::ARCHIVE.into());
            }
            // Remove stale APKs and incremental state files when split configuration or signing mode changes.
            remove(&at.join("apk-splits"))?;
            let keep_apks: BTreeSet<PathBuf> = apk_targets.iter().map(|o| o.path.clone()).collect();
            let keep_states: BTreeSet<PathBuf> = apk_targets.iter().map(|o| match &o.tag {
                Some(t) => at.join(format!("apk-state-{t}")),
                None => at.join("apk-state"),
            }).collect();
            if let Ok(entries) = fs::read_dir(&at) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() { continue; }
                    let Some(fname) = path.file_name().and_then(|f| f.to_str()) else { continue };
                    if fname.ends_with(".apk") && !keep_apks.contains(&path) {
                        remove(&path)?;
                    } else if (fname == "apk-state" || fname.starts_with("apk-state-")) && !keep_states.contains(&path) {
                        remove(&path)?;
                    }
                }
            }
            let level = if debug { apk::DEBUG_LEVEL } else { apk::RELEASE_LEVEL };
            let min_sdk = self.min_sdk(app) as u32;
            for output in &apk_targets {
                let (tag, target_out) = (&output.tag, &output.path);
                let (abi, density) = (output.abi.as_ref(), output.density.as_ref());
                let name = density.and_then(|d| splits.density.version_names.get(d))
                    .or_else(|| abi.and_then(|a| splits.abi.version_names.get(a)));
                let mut entries = if density.is_some() || name.is_some() {
                    let mut split = self.split_resources(app, output, name.map(String::as_str), &ap)?;
                    split.extend_from_slice(&base[resource_count..]);
                    split
                } else { base.clone() };
                let mut code = base_code;
                for offset in [abi.and_then(|a| splits.abi.version_code_offsets.get(a)),
                               density.and_then(|d| splits.density.version_code_offsets.get(d))].into_iter().flatten() {
                    code = code.checked_add(*offset).ok_or_else(|| format!("{}: versionCode overflow for {}", app.path, tag.as_deref().unwrap_or_default()))?;
                }
                if code != base_code {
                    let manifest = entries.iter_mut().find(|e| e.name == "AndroidManifest.xml").ok_or("linked APK has no AndroidManifest.xml")?;
                    let mut xml = android(manifest.source.read())?;
                    android(apk::split_version_code(&mut xml, base_code, code))?;
                    manifest.source = Source::Bytes(xml);
                }
                if let Some(a) = abi { entries.extend(native::filter_abi(&n.entries, a)); }
                else { entries.extend(n.entries.clone()); }
                let state = match tag {
                    Some(t) => at.join(format!("apk-state-{t}")),
                    None => at.join("apk-state"),
                };
                let options = apk::Options { signer: signer.as_ref(), min_sdk, level, threads: self.threads, state: Some(&state) };
                if let Some(jar) = &apksigner {
                    self.sign_with_sdk(app, jar, jceks, target_out, entries, &options)?;
                } else {
                    android(apk::write_with_version_deflate(target_out, entries, &options, self.deflate_versions()))?;
                }
            }
            Ok(n.warnings)
        })?;
        if let Some(rec) = self.rec(&step) {
            self.notes.lock().unwrap().extend(rec.gives.into_iter().filter(|s| s != crate::symbols::ARCHIVE));
        }
        Ok(())
    }
    /// Keep the Java keystore and its passwords out of the shared compiler process.
    fn sign_bundle_file(&self, (store, password, alias, key_password): &(PathBuf, String, String, String), bytes: &[u8]) -> Res<Vec<u8>> {
        use std::{io::Write, process::{Command, Stdio}};
        let java = self.java.join("bin/java");
        let store = store.to_str().ok_or("bundle signing needs a UTF-8 keystore path")?;
        let mut child = Command::new(&java)
            .env_clear().env("LC_ALL", "C.UTF-8")
            .arg("-cp").arg(self.java_part()?).arg("tandoor.BundleSign")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(err(&java))?;
        let sent = (|| -> std::io::Result<()> {
            let mut input = child.stdin.take().unwrap();
            for value in [store, alias, password, key_password] {
                let size = i32::try_from(value.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
                input.write_all(&size.to_be_bytes())?;
                input.write_all(value.as_bytes())?;
            }
            input.write_all(bytes)
        })();
        let output = child.wait_with_output().map_err(err(&java))?;
        if sent.is_err() || !output.status.success() {
            let stage = match output.status.code() {
                Some(11) => "store",
                Some(12) => "entry",
                Some(13) => "certificate",
                _ => "operation",
            };
            return Err(format!("JDK bundle signing failed ({stage})"));
        }
        let invalid = "invalid JDK signing result";
        let (size, data) = output.stdout.split_first_chunk::<4>().ok_or(invalid)?;
        let (signature, chain) = data.split_at_checked(u32::from_be_bytes(*size) as usize).ok_or(invalid)?;
        android(sign::pkcs7(signature, chain))
    }

    fn jceks(&self, app: &Module) -> Res<bool> {
        use std::io::Read;
        let Some((path, ..)) = self.key(app)? else { return Ok(false) };
        let mut magic = [0; 4];
        fs::File::open(&path).and_then(|mut file| file.read_exact(&mut magic)).map_err(err(&path))?;
        Ok(magic == [0xce; 4])
    }

    /// Use the SDK implementation for JCEKS and for Android 5 and 6 signing.
    /// The published output is replaced only after both signatures have been made.
    fn sign_with_sdk(&self, app: &Module, jar: &Path, jceks: bool, out: &Path, entries: Vec<Entry>, options: &apk::Options<'_>) -> Res {
        use std::{io::Write, process::{Command, Stdio}};
        let (store, password, alias, key_password) = match self.key(app)? {
            Some(key) => key,
            None => (android(sign::default_debug_keystore())?, sign::DEBUG_PASSWORD.into(),
                     sign::DEBUG_ALIAS.into(), sign::DEBUG_PASSWORD.into()),
        };
        if password.contains(['\r', '\n']) || key_password.contains(['\r', '\n']) {
            return Err("apksigner needs single-line passwords".into());
        }
        let work = out.with_file_name(format!(".sign-{}", crate::files::unique()));
        fs::create_dir(&work).map_err(err(&work))?;
        let result = (|| {
            let input = work.join("input.apk");
            let signed = work.join("signed.apk");
            android(apk::write_with_version_deflate(&input, entries, options, self.deflate_versions()))?;
            let java = self.java.join("bin/java");
            let mut signer = Command::new(&java);
            signer.arg("-jar").arg(jar).args(["sign", "--ks"]).arg(&store).arg("--ks-key-alias").arg(alias);
            if jceks { signer.args(["--ks-type", "JCEKS"]); }
            let v1 = if options.min_sdk < 24 { "true" } else { "false" };
            let mut child = signer.args(["--ks-pass", "stdin", "--key-pass", "stdin", "--v1-signing-enabled", v1,
                       "--v2-signing-enabled", "true", "--v3-signing-enabled", "false", "--v4-signing-enabled", "false",
                       "--alignment-preserved", "true", "--out"]).arg(&signed).arg(&input)
                .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(err(&java))?;
            let sent = writeln!(child.stdin.take().unwrap(), "{password}\n{key_password}");
            let status = child.wait().map_err(err(&java))?;
            if sent.is_err() || !status.success() {
                return Err(format!("apksigner failed ({status}). Check the keystore, alias and passwords and the selected Build Tools"));
            }
            fs::rename(&signed, out).map_err(err(out))
        })();
        let cleanup = remove(&work);
        result.and(cleanup)
    }

    /// The keystore of this variant with its password, the alias, and the password of the key. None: the debug key that Android's tools share.
    pub fn key(&self, app: &Module) -> Res<Option<(PathBuf, String, String, String)>> {
        let a = self.a(app)?; let v = self.variant(app); let name = a.signing_for(&v).ok_or("an unsigned application has no signing key")?;
        if name == "debug" {
            if let Some(file) = &a.debug_keystore {
                // A missing project key must never be replaced with a new identity.
                return Ok(Some((self.p.root.join(&app.dir).join(file), sign::DEBUG_PASSWORD.into(),
                                sign::DEBUG_ALIAS.into(), sign::DEBUG_PASSWORD.into())));
            }
        }
        let Some(k) = a.signing.iter().find(|k| k.name == name) else { return if name == "debug" { Ok(None) } else { Err(format!("{} signs with '{name}', which `signing` does not have", app.path)) } }; let o = &self.p.outside;
        Ok(Some((self.p.root.join(&app.dir).join(o.text(&k.store_file)?), o.text(&k.store_password)?, o.text(&k.key_alias)?, o.text(&k.key_password)?)))
    }
    fn signer(&self, app: &Module) -> Res<sign::Signer> { android(match self.key(app)? { Some((f, p, a, k)) => sign::Signer::load(&f, &p, &a, &k), None => sign::debug_signer(&android(sign::default_debug_keystore())?) }) }
    /// Changes when the application gets another signature.
    fn signature(&self, app: &Module) -> Res<String> {
        if self.unsigned(app) { return Ok("unsigned".into()); }
        let (f, p, a, k) = match self.key(app)? { Some(k) => k, None => { let f = android(sign::default_debug_keystore())?; if !f.is_file() { android(sign::debug_signer(&f))?; } (f, String::new(), String::new(), String::new()) } }; Ok(hash([self.hashes.of(&f)?.to_hex().to_string(), p, a, k]))
    }
}

/// Per-directory lock guarding concurrent `generated_assets` staging on the same module.
fn asset_lock(dir: &Path) -> Arc<std::sync::Mutex<()>> {
    use std::sync::{Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<std::collections::HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(Default::default).lock().unwrap().entry(dir.to_path_buf()).or_default().clone()
}

/// What Android's build leaves out of every application unless the build file says otherwise.
const DEFAULT_EXCLUDES: &[&str] = &["/META-INF/LICENSE", "/META-INF/LICENSE.txt", "/META-INF/MANIFEST.MF", "/META-INF/**/MANIFEST.MF", "/META-INF/NOTICE", "/META-INF/NOTICE.txt", "/META-INF/*.DSA", "/META-INF/*.EC", "/META-INF/*.SF", "/META-INF/*.RSA", "/META-INF/maven/**", "/META-INF/proguard/*", "/META-INF/com.android.tools/**",
    "/NOTICE", "/NOTICE.txt", "/LICENSE.txt", "/LICENSE", "**/.svn/**", "**/CVS/**", "**/SCCS/**", "**/.*/**", "**/.*", "**/*~", "**/thumbs.db", "**/picasa.ini", "**/about.html", "**/package.html", "**/overview.html", "**/protobuf.meta", "**/_*", "**/_*/**", "**/*.kotlin_metadata"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::{unique, write, Store}, lock::Lock};

    fn open_engine(root: &Path, props: &[(String, String)]) -> Engine {
        let p = tandoor_xdl::load(root, props).unwrap_or_else(|e| panic!("{e:?}"));
        let v = p.module(":app").unwrap().variants().into_iter().next().unwrap();
        let store = Arc::new(Store::open());
        Engine::open(p, Lock::default(), v, ":app", store).unwrap()
    }

    #[test]
    fn google_services_may_be_missing_only_where_the_build_file_says_so() {
        let root = std::env::temp_dir().join(format!("tandoor-services-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.5.0" } }"#).unwrap();
        let app = |services: &str| write(&root.join("app/tandoor.xdl"), format!(r#"androidApplication {{
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
  buildTypes [debug: {{ applicationIdSuffix ".debug" }}, preview: {{ like :release, applicationIdSuffix ".preview" }}, nightly: {{ like :debug }}]
  googleServices {{ {services} }}
}}"#).as_bytes()).unwrap();
        let open = |variant: &str, lock: &Lock| {
            let p = tandoor_xdl::load(&root, &[]).unwrap_or_else(|e| panic!("{e:?}"));
            let v = p.module(":app").unwrap().variants().into_iter().find(|v| v.name == variant).unwrap();
            Engine::open(p, lock.clone(), v, ":app", Arc::new(Store::open())).unwrap()
        };
        // The files that the variant gets, and what the build says about it.
        let build = |e: &Engine| {
            e.notes.lock().unwrap().clear();
            let dirs = e.generated_res(e.module(":app").unwrap())?;
            let notes = e.notes.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("; ");
            let made = e.at(":app").join("generated-res/google-services");
            assert_eq!(dirs.contains(&made), made.exists(), "a folder that no build uses must not stay for lint");
            Ok::<_, String>((dirs.len(), notes))
        };
        let json = |ids: &[&str]| {
            let clients: Vec<_> = ids.iter().map(|id| serde_json::json!({"client_info": {"mobilesdk_app_id": "1:2:3",
                "android_client_info": {"package_name": id}}, "api_key": [{"current_key": "K"}]})).collect();
            let text = serde_json::json!({"project_info": {"project_number": "1", "project_id": "p"}, "client": clients}).to_string();
            write(&root.join("app/google-services.json"), text.as_bytes()).unwrap();
        };
        let hand = Lock::default();
        let mut imported = Lock::default();
        imported.lists.insert("import".into(), vec!["debug".into(), "gradle-inputs".into()]);

        app("");
        for variant in ["debug", "release"] {
            assert!(build(&open(variant, &hand)).unwrap_err().contains("needs google-services.json"), "{variant}");
        }
        app("optionalIn [:debug, :preview]");
        let [debug, preview, release, nightly] = ["debug", "preview", "release", "nightly"].map(|v| open(v, &hand));
        for (variant, e) in [("debug", &debug), ("preview", &preview), ("debug", &open("debug", &imported))] {
            let (dirs, note) = build(e).unwrap();
            assert!(dirs == 0 && note.contains("no google-services.json") && note.contains(variant) && note.contains("without Firebase"), "{note}");
        }
        for e in [&release, &nightly] {
            assert!(build(e).unwrap_err().contains("needs google-services.json"));
        }

        // A client for the store's application ID only, then one for each, then back.
        json(&["sample.app"]);
        assert_eq!(build(&release).unwrap(), (1, String::new()));
        assert!(build(&debug).unwrap().1.contains("no client for sample.app.debug"));
        assert!(build(&nightly).unwrap_err().contains("no client for the application id sample.app.debug"));
        json(&["sample.app", "sample.app.debug"]);
        assert_eq!(build(&debug).unwrap(), (1, String::new()));
        json(&["sample.app.debug"]);
        assert!(build(&release).unwrap_err().contains("no client for the application id sample.app;"));
        json(&["sample.app"]);
        assert_eq!(build(&debug).unwrap().0, 0);

        // Optional is not careless: a file that cannot be read as one fails everywhere.
        for broken in ["{", "{}"] {
            write(&root.join("app/google-services.json"), broken.as_bytes()).unwrap();
            for e in [&debug, &release] { assert!(build(e).is_err(), "{broken}"); }
        }
        // The file of the variant counts before that of the module.
        json(&["sample.app.debug"]);
        write(&root.join("app/src/debug/google-services.json"), br#"{"client": []}"#).unwrap();
        assert_eq!(build(&debug).unwrap().0, 0);
        remove(&root).unwrap();
    }

    #[test]
    fn profiling_changes_the_manifest_request_and_incremental_key_for_the_app_only() {
        let root = std::env::temp_dir().join(format!("tandoor-profileable-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.5.0" } }"#).unwrap();
        write(&root.join("app/tandoor.xdl"), br#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
  buildTypes [
    benchmarkRelease: { like :release, profileable true },
    disabled: { like :benchmarkRelease, profileable false },
  ]
}"#).unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let mut app = p.module(":app").unwrap().clone();
        let request = |m: &Module, ty: &str| {
            let q = Msg::step("manifest").with("compileSdk", "36").with("debug", "false");
            application_manifest(q, m, m.android.as_ref().unwrap(), ty)
        };
        let key = |q: &Msg| manifest_key(q, &[], "test");
        let before = request(&app, "release");
        assert_eq!(before.get("profileable"), None);
        assert_eq!(key(&request(&app, "disabled")), key(&before));
        let enabled = request(&app, "benchmarkRelease");
        assert_eq!(enabled.get("profileable"), Some("true"));
        assert_ne!(key(&enabled), key(&before));
        assert_ne!(key(&enabled), key(&before.with("versionName", "true")));
        let android = app.android.as_mut().unwrap();
        android.tested_app = Some(":app".into());
        assert_eq!(request(&app, "benchmarkRelease").get("profileable"), None);
        remove(&root).unwrap();
    }

    #[test]
    #[ignore = "requires the example's locked worker jars locally and TANDOOR_CACHE=off"]
    fn incremental_profileable_manifest_matches_clean_worker_output() {
        assert_eq!(std::env::var("TANDOOR_CACHE").as_deref(), Ok("off"));
        assert!(std::env::var_os("TANDOOR_OUT").is_none());
        let root = std::env::temp_dir().join(format!("tandoor-profileable-worker-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.3.0" } }"#).unwrap();
        write(&root.join("app/src/main/AndroidManifest.xml"),
            br#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application/></manifest>"#).unwrap();
        let merge = |setting: &str, incremental: bool| {
            write(&root.join("app/tandoor.xdl"), format!(r#"androidApplication {{
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
  buildTypes [benchmarkRelease: {{ {setting} }}]
}}"#).as_bytes()).unwrap();
            let p = tandoor_xdl::load(&root, &[]).unwrap();
            let v = p.module(":app").unwrap().variants().into_iter().find(|v| v.name == "benchmarkRelease").unwrap();
            let mut lock = Lock::parse(include_str!("../../../example/tandoor.lock")).unwrap();
            lock.lists.retain(|k, _| k.starts_with("tool "));
            let e = Engine::open(p, lock, v, ":app", Arc::new(Store::open())).unwrap();
            assert_eq!(e.rec(":app manifest").is_some(), incremental);
            e.manifest(e.module(":app").unwrap()).unwrap();
            e.save().unwrap();
            fs::read_to_string(e.at(":app").join("AndroidManifest.xml")).unwrap()
        };
        let original = merge("", false);
        assert!(!original.contains("<profileable"));
        let edited = merge("profileable true", true);
        assert!(edited.contains("android:shell=\"true\"") && edited.contains("android:enabled=\"true\""));
        assert_eq!(merge("profileable false", true), original);
        remove(&root.join(".tandoor")).unwrap();
        assert_eq!(merge("profileable true", false), edited);
        remove(&root).unwrap();
    }

    #[test]
    #[ignore = "requires platform 36, the example's worker and aapt2 jars locally, and TANDOOR_CACHE=on"]
    fn incremental_metadata_and_values_match_full_links() {
        let root = std::env::temp_dir().join(format!("tandoor-link-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.3.0" } }"#).unwrap();
        write(&root.join("app/tandoor.xdl"), br#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
}"#).unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let v = p.module(":app").unwrap().variants().into_iter().find(|v| v.name == "debug").unwrap();
        let mut lock = Lock::parse(include_str!("../../../example/tandoor.lock")).unwrap();
        lock.lists.retain(|k, _| k.starts_with("tool "));
        let e = Engine::open_in(p, lock, v, ":app", Arc::new(Store::open()), root.join("out")).unwrap();
        e.actions.begin(true).unwrap();
        let app = e.module(":app").unwrap();
        let at = e.at(":app");
        let res = root.join("app/src/main/res");
        let tag = unique();
        let manifest = |value: &str| {
            let xml = format!(r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android">
              <application android:label="@string/label"><meta-data android:name="example.{tag}" android:value="{value}"/></application>
            </manifest>"#);
            write(&root.join("app/src/main/AndroidManifest.xml"), xml.as_bytes()).unwrap();
            e.manifest(app).unwrap();
        };
        let resources = |value: &str, add: bool| {
            let more = if add { "<string name=\"first\">additional</string>" } else { "" };
            let xml = format!("<resources><string name=\"label\">{value}</string>{more}</resources>");
            write(&res.join("values/v.xml"), xml.as_bytes()).unwrap();
            write(&res.join("values-fr/v.xml"), b"<resources><string name=\"french\">oui</string></resources>").unwrap();
            // Cross the small-archive cutoff without a large fixture.
            write(&res.join("raw/data.mp3"), &vec![1; 1_000_000]).unwrap();
            let zip = at.join("layer.zip");
            e.aapt().unwrap().compile_aar(&res, &zip).unwrap();
            let table = Table::of_files(&list_res(&res).unwrap().iter().map(parse_file).collect::<Result<Vec<_>, _>>().unwrap());
            write(&at.join("R.txt"), table.to_text().as_bytes()).unwrap();
            e.tables.lock().unwrap().clear();
            e.done(":app resources", Rec { key: hash([xml]), gives: vec![s(&zip)], ..Default::default() });
        };
        let link = |why: &str| {
            e.notes.lock().unwrap().clear();
            e.link(app).unwrap();
            assert_eq!(e.ran.lock().unwrap()[":app link"], why);
            let notes = e.notes.lock().unwrap().clone();
            assert!(notes.iter().any(|w| w.contains("french")), "{notes:?}");
            (["linked.ap_", "R-all.txt", "R-all.jar"].map(|name| fs::read(at.join(name)).unwrap()), notes)
        };
        let check = |why: &str| {
            let warm = link(why);
            // A new engine, empty outputs and no action cache. Reuse only
            // the input layers and merged XML for the independent full link.
            let clean = Engine::open_in(tandoor_xdl::load(&root, &[]).unwrap(), e.lock.clone(),
                e.v.clone(), ":app", e.store.clone(), root.join(unique())).unwrap();
            let dir = clean.at(":app");
            for name in ["AndroidManifest.xml", "R.txt"] {
                write(&dir.join(name), &fs::read(at.join(name)).unwrap()).unwrap();
            }
            clean.done(":app resources", e.rec(":app resources").unwrap());
            clean.link(clean.module(":app").unwrap()).unwrap();
            assert_eq!(clean.ran.lock().unwrap()[":app link"], "first time");
            assert_eq!(warm.1, *clean.notes.lock().unwrap());
            for (name, bytes) in ["linked.ap_", "R-all.txt", "R-all.jar"].into_iter().zip(&warm.0) {
                assert!(*bytes == fs::read(dir.join(name)).unwrap(), "{why}: {name}");
            }
            warm.0
        };
        manifest("before");
        resources("one", false);
        let initial = link("first time").0;
        manifest("after");
        let edited = check("manifest metadata changed");
        assert_ne!(initial[0], edited[0]);
        assert_eq!(initial[1..], edited[1..]);
        resources("two", false);
        let changed = check("linked resource symbols unchanged");
        assert_ne!(edited[0], changed[0]);
        assert_eq!(edited[1..], changed[1..]);
        // The same layers in a different overlay order can change the
        // resource value without changing any IDs or either layer's bytes.
        let overlay = root.join("overlay");
        write(&overlay.join("values/v.xml"), br#"<resources><string name="label">override</string></resources>"#).unwrap();
        let zip = at.join("overlay.zip");
        e.aapt().unwrap().compile_aar(&overlay, &zip).unwrap();
        let mut layers = e.rec(":app resources").unwrap();
        layers.gives.push(s(&zip));
        layers.key = hash(&layers.gives);
        e.done(":app resources", layers.clone());
        let overridden = check("linked resource symbols unchanged");
        layers.gives.reverse();
        layers.key = hash(&layers.gives);
        e.done(":app resources", layers);
        manifest("reordered");
        let reordered = check("linked resource symbols unchanged");
        assert_ne!(overridden[0], reordered[0]);
        assert_eq!(overridden[1..], reordered[1..]);
        resources("three", true);
        manifest("again");
        assert_ne!(check("something it reads changed")[2], changed[2]);
        write(&at.join("linked.ap_"), b"bad").unwrap();
        manifest("repair");
        check("linked resource symbols unchanged");
        write(&at.join("R-all.jar"), b"bad").unwrap();
        manifest("more");
        check("something it reads changed");
        manifest("@string/missing");
        assert!(e.link(app).unwrap_err().contains("string/missing"));
        remove(&root).unwrap();
    }

    #[test]
    fn kotlin_output_contributes_resources_but_not_bytecode_to_packaging_key() {
        if std::env::var_os("TANDOOR_OUT").is_some() { return; }
        let root = std::env::temp_dir().join(format!("tandoor-pack-key-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.5.0" } }"#).unwrap();
        write(&root.join("app/tandoor.xdl"), br#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
}"#).unwrap();
        let e = open_engine(&root, &[]);
        let output = e.at(":app").join("kotlin");
        let class = output.join("sample/Screen.class");
        let module = output.join("META-INF/app.kotlin_module");
        write(&class, b"first").unwrap();
        write(&module, b"meta").unwrap();
        let key = || e.file_inputs(e.module(":app").unwrap()).unwrap().2;
        let before = key();
        write(&class, b"second").unwrap();
        assert_eq!(key(), before);
        write(&module, b"edit").unwrap();
        assert_ne!(key(), before);
        write(&module, b"meta").unwrap();
        assert_eq!(key(), before);
        remove(&root).unwrap();
    }

    #[test]
    fn compose_payloads_follow_the_target_across_edits_and_removals() {
        use tandoor_android::zip::Archive;
        let root = std::env::temp_dir().join(format!("tandoor-compose-pack-{}", unique()));
        let w = |f: &str, b: &[u8]| write(&root.join(f), b).unwrap();
        w("tandoor.xdl", br#"project { name "sample", tools { kotlin "2.5.0" } }"#);
        w("app/tandoor.xdl", br#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
  dependencies { implementation [:projects.shared] }
}"#);
        w("shared/tandoor.xdl", br#"kmpLibrary {
  jvm {}
  android { namespace "sample.shared", compileSdk 36, minSdk 24 }
  compose {}
  composeResources { packageOfResClass "org.sample.resources", nameOfResClass "UiRes", publicResClass true }
}"#);
        let input = "shared/src/commonMain/composeResources/files/payload.txt";
        let resource = "composeResources/org.sample.resources/files/payload.txt";
        let asset = format!("assets/{resource}");
        let mut e = open_engine(&root, &[]);
        e.lock.lists.insert(crate::lock::key("manifests", ":app", &e.v.name), vec![":shared".into()]);
        w("shared/src/commonMain/composeResources/files/keep.txt", b"keep");
        let mut baseline = None;
        for payload in [Some("one"), Some("two"), None, Some("one")] {
            if let Some(text) = payload { w(input, text.as_bytes()); } else { fs::remove_file(root.join(input)).unwrap(); }
            e.again(tandoor_xdl::load(&root, &[]).unwrap(), e.lock.clone(), ":app").unwrap();
            write(&e.at(":shared").join("AndroidManifest.xml"), br#"<manifest package="sample.shared"/>"#).unwrap();
            let expected = payload.map(|text| text.as_bytes().to_vec());
            let jvm = e.module(":shared@jvm").unwrap();
            let android = e.module(":shared").unwrap();
            e.pack_library(jvm).unwrap();
            e.pack_library(android).unwrap();
            let jar = Archive::open(&e.library_product(jvm)).unwrap();
            let aar = Archive::open(&e.library_product(android)).unwrap();
            assert_eq!(jar.read_name(resource).unwrap(), expected);
            assert_eq!(aar.read_name(&asset).unwrap(), expected);
            assert!(!e.collect_jar_entries(android).unwrap().0.contains_key(resource));
            let layers = e.asset_layers(e.module(":app").unwrap()).unwrap();
            let entries = assets::merge(&layers, &[]).unwrap();
            let file = entries.iter().find(|x| x.name == asset);
            assert_eq!(file.map(|x| x.source.read().unwrap()), expected);
            if payload == Some("one") {
                let bytes = [jvm, android].map(|m| fs::read(e.library_product(m)).unwrap());
                if let Some(original) = baseline.replace(bytes.clone()) { assert_eq!(original, bytes); }
            }
            e.save().unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ordered_asset_names_are_confined_to_regular_files_in_the_selected_folder() {
        let root = std::env::temp_dir().join(format!("tandoor-asset-list-{}", unique()));
        let w = |path: &str, text: &str| write(&root.join(path), text.as_bytes()).unwrap();
        w("tandoor.xdl", r#"project { name "assets", tools { kotlin "2.3.0" } }"#);
        w("app/tandoor.xdl", r#"androidApplication {
          namespace "a.b"
          applicationId "a.b"
          compileSdk 36
          minSdk 24
          generatedAssets [selected: { sourceDir "data", into "cfg", fromList { property "selection", otherwise "" } }]
          buildConfig [FILES: { assetNames "selected" }]
        }"#);
        w("app/data/a", "A");
        w("app/data/b", "B");
        w("app/data/nested/file", "C");
        w("app/other", "outside");
        let select = |value: &str| {
            let p = tandoor_xdl::load(&root, &[("selection".into(), value.into())]).unwrap();
            let m = p.module(":app").unwrap();
            let a = m.android.as_ref().unwrap();
            let v = &m.variants()[0];
            let rule = a.generated_assets_for(v)["selected"];
            let field = &a.build_config.as_ref().unwrap()[0];
            let result = crate::compile::constant(&p, m, v, field);
            assert_eq!(asset_sources(&p, m, rule).is_ok(), result.is_ok());
            result
        };
        assert_eq!(select(" b, a ").unwrap(), r#""b,a""#);
        assert_eq!(select("a,b").unwrap(), r#""a,b""#);
        assert_eq!(select("").unwrap(), r#""""#);
        for value in ["a,a", "a,A", "a,,b", ",b", "a,", "nested", "nested/file", "../other",
                      "/other", ".", "..", "a\\b", "missing", ".hidden", "file.gz"] {
            assert!(select(value).is_err(), "{value}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../other", root.join("app/data/link")).unwrap();
            assert!(select("link").is_err());
            fs::rename(root.join("app/data"), root.join("app/elsewhere")).unwrap();
            std::os::unix::fs::symlink("elsewhere", root.join("app/data")).unwrap();
            assert!(select("a").is_err());
        }
        remove(&root).unwrap();
    }

    #[test]
    fn assets_named_by_a_property_follow_gradles_precedence_and_refuse_ambiguous_paths() {
        let root = crate::files::plain(&std::env::temp_dir().join(format!("tandoor-asset-property-{}", unique())));
        let w = |path: &str, text: &str| write(&root.join(path), text.as_bytes()).unwrap();
        w("tandoor.xdl", r#"project { name "assets", tools { kotlin "2.3.0" } }"#);
        w("app/tandoor.xdl", r#"androidLibrary {
          namespace "a.b"
          compileSdk 36
          minSdk 24
          generatedAssets [selected: { fromProperty "tandoor.test.items" }]
          buildConfig [FILES: { assetNames "selected" }]
        }"#);
        for file in ["data/a", "data/b", "data/.hidden", "data/x.gz", "other/a", "app/build/a", "lib/build/a"] { w(file, file); }
        let select = |given: Option<&str>| {
            let given: Vec<_> = given.map(|v| ("tandoor.test.items".to_string(), v.to_string())).into_iter().collect();
            let p = tandoor_xdl::load(&root, &given).unwrap();
            let m = p.module(":app").unwrap();
            let a = m.android.as_ref().unwrap();
            let v = &m.variants()[0];
            let field = crate::compile::constant(&p, m, v, &a.build_config.as_ref().unwrap()[0]);
            assert_eq!(asset_sources(&p, m, a.generated_assets_for(v)["selected"]).is_ok(), field.is_ok());
            field
        };
        let at = |file: &str| root.join(file).to_str().unwrap().to_string();
        let (a, b) = (at("data/a"), at("data/b"));
        assert_eq!(select(None).unwrap(), r#""""#);
        w("app/local.properties", &format!("# items\ntandoor.test.items={b} , {a}\n"));
        assert_eq!(select(None).unwrap(), r#""b,a""#);
        assert_eq!(select(Some(&a)).unwrap(), r#""a""#);
        assert_eq!(select(Some("")).unwrap(), r#""""#);
        for bad in ["data/a".to_string(), at("data/../data/a"), at("missing"), at("data"), at("data/.hidden"), at("data/x.gz"),
                    at("app/build/a"), at("lib/build/a"), format!("{a},{}", at("other/a")), format!("{a},,{b}"),
                    format!("{a},"), " ".into(), at("data/\u{e9}")] {
            assert!(select(Some(&bad)).is_err(), "{bad}");
        }
        for bad in ["tandoor.test.items=/\u{e9}", "# \u{e9}\n", "a=b\rtandoor.test.items=/x"] {
            w("app/local.properties", bad);
            assert!(select(None).unwrap_err().contains("plain ASCII"), "{bad:?}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a", root.join("data/link")).unwrap();
            assert!(select(Some(&at("data/link"))).is_err());
            w("real.properties", "");
            remove(&root.join("app/local.properties")).unwrap();
            std::os::unix::fs::symlink("../real.properties", root.join("app/local.properties")).unwrap();
            assert!(select(None).is_err());
        }
        remove(&root).unwrap();
    }

    #[test]
    fn generated_assets_step_tracks_edits_reverts_and_collisions() {
        let root = std::env::temp_dir().join(format!("tandoor-gen-assets-{}", unique()));
        let w = |f: &str, b: &[u8]| write(&root.join(f), b).unwrap();
        w("tandoor.xdl", b"project {\n  name \"assets-test\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/tandoor.xdl", br#"androidApplication {
  applicationId "a.b"
  versionCode 1
  versionName "1"
  namespace "a.b"
  compileSdk 36
  minSdk 24
  generatedAssets [
    configPatches: { fromList { property "config_patches", otherwise "" } },
  ]
}
"#);
        w("app/src/main/assets/static.txt", b"static");
        w("app/patches/first.json", b"{\"v\":1}\n");
        w("app/patches/second.json", b"{\"v\":2}\n");

        let props = vec![("config_patches".into(), "patches/second.json,patches/first.json".into())];
        let e = open_engine(&root, &props);
        let app = e.module(":app").unwrap();
        assert!(e.has_generated_assets(app));
        e.generated_assets(app).unwrap();
        assert!(e.ran.lock().unwrap().contains_key(":app assets"));
        let out = e.at(":app").join("generated-assets");
        assert_eq!(fs::read(out.join("first.json")).unwrap(), b"{\"v\":1}\n");
        assert_eq!(fs::read(out.join("second.json")).unwrap(), b"{\"v\":2}\n");

        // Unchanged run skips the step completely.
        e.ran.lock().unwrap().clear();
        e.generated_assets(app).unwrap();
        assert!(e.ran.lock().unwrap().is_empty());

        // Editing an input file re-runs and updates staged bytes; reverting restores them.
        w("app/patches/second.json", b"{\"v\":42}\n");
        e.hashes.fresh();
        e.ran.lock().unwrap().clear();
        e.generated_assets(app).unwrap();
        assert!(e.ran.lock().unwrap().contains_key(":app assets"));
        assert_eq!(fs::read(out.join("second.json")).unwrap(), b"{\"v\":42}\n");

        w("app/patches/second.json", b"{\"v\":2}\n");
        e.hashes.fresh();
        e.ran.lock().unwrap().clear();
        e.generated_assets(app).unwrap();
        assert!(e.ran.lock().unwrap().contains_key(":app assets"));
        assert_eq!(fs::read(out.join("second.json")).unwrap(), b"{\"v\":2}\n");

        // Stray files inside the generated-assets directory are detected and cleaned.
        write(&out.join("rogue.json"), b"rogue").unwrap();
        e.ran.lock().unwrap().clear();
        e.generated_assets(app).unwrap();
        assert!(e.ran.lock().unwrap().contains_key(":app assets"));
        assert!(!out.join("rogue.json").exists());

        // asset_layers exposes both static assets and generated assets in order.
        let layers = e.asset_layers(app).unwrap();
        assert_eq!(layers.len(), 2);
        assert!(layers[0].ends_with("src/main/assets") && layers[1] == out);

        // Clearing config_patches removes the generated-assets directory cleanly.
        e.save().unwrap();
        let e2 = open_engine(&root, &[]);
        e2.generated_assets(e2.module(":app").unwrap()).unwrap();
        assert!(!e2.at(":app").join("generated-assets").exists());

        // Duplicate destination filenames across two paths are refused.
        w("app/dup/second.json", b"dup");
        let e3 = open_engine(&root, &[("config_patches".into(), "patches/second.json,dup/second.json".into())]);
        assert!(e3.generated_assets(e3.module(":app").unwrap()).unwrap_err().contains("duplicate generated asset"));

        // Missing source files are refused instead of silently skipped.
        let e4 = open_engine(&root, &[("config_patches".into(), "patches/missing.json".into())]);
        assert!(e4.generated_assets(e4.module(":app").unwrap()).unwrap_err().contains("missing generated asset"));

        // Concurrent callers on the same module serialize cleanly without racing.
        let e5 = Arc::new(open_engine(&root, &props));
        let mut threads = vec![];
        for _ in 0..8 {
            let e = e5.clone();
            threads.push(std::thread::spawn(move || {
                let app = e.module(":app").unwrap();
                e.generated_assets(app).unwrap();
                let layers = e.asset_layers(app).unwrap();
                assert_eq!(layers.len(), 2);
            }));
        }
        for t in threads { t.join().unwrap(); }

        remove(&root).unwrap();
    }

    #[test]
    fn apk_outputs_and_product_reflect_abi_splits_deterministically() {
        let root = std::env::temp_dir().join(format!("tandoor-splits-out-{}", unique()));
        let w = |f: &str, b: &[u8]| write(&root.join(f), b).unwrap();
        w("tandoor.xdl", b"project {\n  name \"splits\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("app/tandoor.xdl", br#"androidApplication {
  applicationId "a.b"
  versionCode 1
  versionName "1"
  namespace "a.b"
  compileSdk 36
  minSdk 24
  splits { abi { enable true, include ["x86_64", "arm64-v8a"], universalApk true } }
}
"#);
        let e = open_engine(&root, &[]);
        let app = e.module(":app").unwrap();
        let outs = e.apk_outputs(app).unwrap();
        let names: Vec<(Option<&str>, String)> = outs.iter().map(|o| (o.tag.as_deref(), o.path.file_name().unwrap().to_string_lossy().into_owned())).collect();
        assert_eq!(names, [
            (Some("arm64-v8a"), "app-arm64-v8a-debug.apk".into()),
            (Some("x86_64"), "app-x86_64-debug.apk".into()),
            (Some("universal"), "app-universal-debug.apk".into()),
        ]);
        assert_eq!(e.product(app, false).file_name().unwrap(), "app-universal-debug.apk");
        assert_eq!(e.product(app, true).file_name().unwrap(), "app-debug.aab");

        // Without universalApk, product returns the first sorted split APK.
        w("app/tandoor.xdl", br#"androidApplication {
  applicationId "a.b"
  versionCode 1
  versionName "1"
  namespace "a.b"
  compileSdk 36
  minSdk 24
  splits { abi { enable true, include ["x86_64", "arm64-v8a"], universalApk false } }
}
"#);
        let e2 = open_engine(&root, &[]);
        let app2 = e2.module(":app").unwrap();
        assert_eq!(e2.product(app2, false).file_name().unwrap(), "app-arm64-v8a-debug.apk");

        // Variant-level abiFilters combined with splits.abi is refused in pack().
        w("app/tandoor.xdl", br#"androidApplication {
  applicationId "a.b"
  versionCode 1
  versionName "1"
  namespace "a.b"
  compileSdk 36
  minSdk 24
  buildTypes [debug: { abiFilters ["arm64-v8a"] }]
  splits { abi { enable true, include ["arm64-v8a"] } }
}
"#);
        let e3 = open_engine(&root, &[]);
        let app3 = e3.module(":app").unwrap();
        assert!(e3.pack(app3, false).unwrap_err().contains("cannot combine splits.abi with abiFilters"));

        remove(&root).unwrap();
    }
}
