//! Data binding: expressions in layouts become Java.
//!
//! Android's own library does the work, in the order of its Gradle plugin:
//! 1. `layouts` takes `<layout>`, variables and expressions out of the layouts and writes down what they said. `aapt2` sees the rest.
//! 2. `binding` writes the classes that the project's code names, such as `ActivityMainBinding`.
//! 3. The annotation processor, in `javac` or `kapt`, writes what makes them work, the class `BR`, and for others what is in a library.
use crate::{engine::{android, hash, s, Engine, Res}, files::{below, err, list, put, remove}, worker::Msg};
use kiln_android::{aapt2::{list_res, ResFile}, symbols::{Table, Type}, zip::Archive};
use kiln_xdl::project::{DataBinding, Module, ModuleKind};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}};

/// A class with this annotation starts the annotation processor. The text is that of Android's plugin.
const TRIGGER: &str = "DataBindingTriggerClass";
/// The endings of the files in which a library tells others of its data binding.
const ARTIFACTS: [&str; 4] = [BR, OLD, "-setter_store.bin", "-setter_store.json"];
const BR: &str = "-br.bin";
/// Layouts with their variables, only from libraries made by the first version of data binding.
const OLD: &str = "-layoutinfo.bin";
/// The ending of the list of layouts with a class.
pub const LOG: &str = "-binding_classes.json";

/// Extra inputs to the compiler step that runs ProcessDataBinding.
#[derive(Default)]
pub struct Processing { pub args: Vec<String>, /// Stands for the content of all files that the arguments name.
    pub key: Vec<String>, /// What an earlier run wrote beside the classes is not there any more, so the step must run.
    pub gone: bool }

impl Engine {
    /// The setting that counts for a module. The APK with a library's tests on a device runs the classes of the library, so it needs what an application has.
    pub fn data_binding<'a>(&'a self, m: &'a Module) -> Option<&'a DataBinding> {
        m.features.data_binding.as_ref().or_else(|| self.p.module(crate::instrument::target(m)?).filter(|t| t.kind == ModuleKind::AndroidLibrary)?.features.data_binding.as_ref())
    }
    /// Whether others use the classes of a module, and it must not give them those that each application makes for itself.
    pub fn hides_binding(&self, m: &Module) -> bool { m.kind == ModuleKind::AndroidLibrary && !m.is_synthetic() && self.data_binding(m).is_some() }
    /// What a module has at run time. Of a library only data binding asks for it.
    pub fn binding_runtime<'a>(&'a self, m: &Module) -> &'a [String] { self.libs(if m.kind == ModuleKind::AndroidLibrary && !m.is_synthetic() { "binding" } else { "runtime" }, m) }
    pub fn trigger(&self, m: &Module) -> Option<(PathBuf, String)> {
        self.data_binding(m)?; let ns = &m.android.as_ref()?.namespace;
        Some((PathBuf::from(ns.replace('.', "/")).join(format!("{TRIGGER}.java")), format!("package {ns};\n\n@androidx.databinding.BindingBuildInfo\npublic class {TRIGGER} {{}}")))
    }

    /// Takes data binding out of the layouts. Those that it changes lie below `layouts/res`, by the place of their source set in the list of folders.
    pub fn strip_layouts(&self, m: &Module) -> Res {
        let at = self.at(&m.path).join("layouts"); let ns = &self.a(m)?.namespace; let mut all: Vec<(String, ResFile)> = vec![]; let mut strongest = BTreeMap::new();
        // Tests on this computer have no resources of their own.
        for (i, d) in self.folders(m, "res").iter().enumerate().filter(|_| m.tests.is_none()) {
            for f in android(list_res(d))?.into_iter().filter(|f| f.kind() == "layout" && f.name.ends_with(".xml")) { strongest.insert((f.folder.clone(), f.name.clone()), i); all.push((i.to_string(), f)); }
        }
        let view = m.features.view_binding.is_some(); let mut k = vec![ns.clone(), view.to_string(), self.tool_sum("databinding")]; let mut asks = vec![];
        for (i, f) in &all {
            let own = strongest[&(f.folder.clone(), f.name.clone())].to_string() == *i; let name = format!("{i}/{}/{}", f.folder, f.name);
            k.extend([own.to_string(), name.clone(), below(&f.path, &self.p.root), self.hashes.of(&f.path)?.to_hex().to_string()]); asks.push(format!("{}\t{name}\t{}", if own { "own" } else { "weak" }, s(&f.path)));
        }
        let (res, info) = (at.join("res"), at.join("info"));
        self.keyed(&format!("{} layouts", m.path), hash(k), &[&res, &info], || {
            if asks.is_empty() { remove(&at)?; for d in [&res, &info] { fs::create_dir_all(d).map_err(err(d))?; } return Ok(vec![]); }
            let mut q = Msg::step("binding-layouts").with("namespace", ns).with("root", s(&self.p.root)).with("viewBinding", view.to_string()).with("out", s(&res)).with("info", s(&info));
            for f in self.tool("databinding")? { q = q.with("tool", s(&f)); } self.call(q.all("layout", asks.iter().map(String::as_str))).map(|_| vec![])
        })?; Ok(())
    }
    /// Puts the layouts without data binding in the place of those with it. `set`: which of the module's folders.
    pub fn use_stripped(&self, m: &Module, set: usize, files: &mut [ResFile]) {
        if self.data_binding(m).is_none() { return; } let d = self.at(&m.path).join("layouts/res").join(set.to_string());
        for f in files.iter_mut().filter(|f| f.kind() == "layout") { let to = d.join(&f.folder).join(&f.name); if to.is_file() { f.path = to; } }
    }
    /// An error of aapt2 in a layout without data binding should name the file that somebody can change. The lines are the same in both.
    pub fn name_layouts(&self, m: &Module, mut text: String) -> String {
        if self.data_binding(m).is_none() { return text; }
        for (i, d) in self.folders(m, "res").iter().enumerate().rev() { text = text.replace(&s(&self.at(&m.path).join("layouts/res").join(i.to_string())), &s(d)); } text
    }

    /// What an AAR has for data binding: a folder with `artifacts` and `log`.
    fn binding_of(&self, library: &str) -> Res<Option<PathBuf>> {
        if self.library(library)?.1.is_none() { return Ok(None); }
        let files = match library.strip_prefix("./") { Some(f) => vec![self.p.root.join(f)], None => self.lock.files(library, &self.store)? };
        self.shared("binding", &self.sum(library), |d| {
            for f in files.iter().filter(|f| f.extension().is_some_and(|e| e == "aar")) { let z = android(Archive::open(f))?;
                for e in z.entries.iter().filter(|e| !e.is_dir()) { for (from, to) in [("data-binding/", "artifacts"), ("data-binding-base-class-log/", "log")] {
                    // Unpacking the AAR has checked all its paths.
                    if e.name.starts_with(from) { let to = d.join(to); fs::create_dir_all(&to).map_err(err(&to))?; let f = to.join(e.name.rsplit('/').next().unwrap()); fs::write(&f, android(z.read(e))?).map_err(err(&f))?; }
                } }
            } Ok(())
        }).map(Some)
    }
    /// The lists of layouts with a class that a module can include, in the order of the plugin: the last one with a layout counts.
    pub fn class_logs(&self, m: &Module) -> Res<Vec<PathBuf>> {
        let mut l = BTreeMap::new();
        for n in self.libs("compile", m) {
            let d = if n.starts_with(':') { let x = self.module(n)?; if x.is_synthetic() || x.features.view_binding.is_none() && self.data_binding(x).is_none() { continue; } self.at(n).join("binding-log") } else { match self.binding_of(n)? { Some(d) => d.join("log"), None => continue } };
            for f in list(&d, &|n| n.ends_with(LOG)) { l.insert(f.file_name().unwrap().to_owned(), f); }
        }
        Ok(l.into_values().collect())
    }
    /// Classes for the layouts of a module with data binding, those for view binding among them. The list of them is for who includes a layout of this module.
    pub fn binding_classes(&self, m: &Module) -> Res {
        let at = self.at(&m.path); let ns = &self.a(m)?.namespace; let (out, log, info, old) = (at.join("generated/binding"), at.join("binding-log"), at.join("layouts/info"), at.join("binding-old")); let logs = self.class_logs(m)?;
        let view = m.features.view_binding.is_some(); let mut k = vec![ns.clone(), view.to_string(), self.tool_sum("databinding")];
        for f in &logs { k.push(s(f.file_name().unwrap().as_ref())); k.push(self.hashes.of(f)?.to_hex().to_string()); } for (n, h) in self.hashes.tree(&info)? { k.extend([n, h.to_hex().to_string()]); }
        // Only view binding names the class R that has an id.
        if view { k.extend(self.binding_tables_key(m)?); }
        let mut from_first = BTreeMap::new();
        for n in self.libs("compile", m).iter().filter(|n| !n.starts_with(':')) { if let Some(d) = self.binding_of(n)? { for f in list(&d.join("artifacts"), &|n| n.ends_with(OLD)) { k.push(self.hashes.of(&f)?.to_hex().to_string()); from_first.insert(f.file_name().unwrap().to_owned(), f); } } }
        self.keyed(&format!("{} binding", m.path), hash(k), &[&out, &log], || {
            remove(&old)?; fs::create_dir_all(&old).map_err(err(&old))?; for (n, f) in &from_first { fs::copy(f, old.join(n)).map_err(err(f))?; }
            let mut ids = vec![]; let mut seen = BTreeSet::new(); let mut add = |package: &str, t: &Table| for n in t.values.get(&Type::Id).into_iter().flat_map(|v| v.keys()) { if seen.insert(n.clone()) { ids.push(format!("{package}\t{n}")); } };
            if view { if m.tests.is_none() { add("", &*self.table(m)?); } self.binding_tables(m, &mut add)?; }
            let mut q = Msg::step("binding-classes").with("namespace", ns).with("info", s(&info)).with("viewBinding", view.to_string()).with("out", s(&out)).with("log", s(&log)).with("old", s(&old));
            for f in self.tool("databinding")? { q = q.with("tool", s(&f)); } for f in &logs { q = q.with("dep", s(f)); } self.call(q.all("r", ids.iter().map(String::as_str))).map(|_| vec![])
        })?; Ok(())
    }
    /// The names in the class R of everything that a module has at run time, in order.
    fn binding_tables(&self, m: &Module, add: &mut dyn FnMut(&str, &Table)) -> Res {
        for n in self.binding_runtime(m) {
            if n.starts_with(':') { let m = self.module(n)?; if let Some(a) = m.android.as_ref().filter(|_| !m.is_synthetic() || m.fixtures_android_resources()) { add(&a.namespace, &*self.table(m)?); } }
            else if let Some(a) = &self.library(n)?.1 { match &a.r_txt { Some(r) if fs::metadata(r).is_ok_and(|m| m.len() > 0) => add(&a.package, &android(Table::read_library(r))?), _ => add(&a.package, &Table::default()) } }
        }
        Ok(())
    }
    /// Stands for all of them, and for the module's own names, without reading them.
    fn binding_tables_key(&self, m: &Module) -> Res<Vec<String>> {
        let mut k = vec![]; let sum = |m: &Module| -> Res<String> { let f = self.at(&m.path).join("R.txt"); Ok(if f.is_file() { self.hashes.of(&f)?.to_hex().to_string() } else { String::new() }) };
        if m.tests.is_none() { k.push(sum(m)?); }
        for n in self.binding_runtime(m) { k.push(n.clone()); if n.starts_with(':') { let m = self.module(n)?; if let Some(a) = &m.android { k.extend([a.namespace.clone(), sum(m)?]); } } else { k.push(self.sum(n)); } } Ok(k)
    }
    /// The files with which modules and libraries tell of their data binding, by name. Of several with a name the last counts.
    fn binding_artifacts(&self, m: &Module, kind: &str) -> Res<BTreeMap<String, PathBuf>> {
        let mut l = BTreeMap::new();
        for n in if kind == "compile" { self.libs(kind, m) } else { self.binding_runtime(m) } {
            let d = if n.starts_with(':') { if !self.hides_binding(self.module(n)?) { continue; } self.at(n).join("binding-out") } else { match self.binding_of(n)? { Some(d) => d.join("artifacts"), None => continue } };
            for f in list(&d, &|n| ARTIFACTS.iter().any(|e| n.ends_with(e))) { l.insert(s(f.file_name().unwrap().as_ref()), f); }
        }
        Ok(l)
    }

    /// The files that the annotation processor reads of others, by name.
    fn binding_deps(&self, m: &Module) -> Res<BTreeMap<String, PathBuf>> {
        // What code may name goes by the compile class path, but every number of a property counts that is there at run time.
        let mut l = self.binding_artifacts(m, "compile")?; l.extend(self.binding_artifacts(m, "runtime")?.into_iter().filter(|f| f.0.ends_with(BR))); Ok(l)
    }
    /// What the annotation processor needs, or nothing if the module has no data binding.
    pub fn binding_processor(&self, m: &Module) -> Res<Processing> {
        let mut p = Processing::default(); let at = self.at(&m.path); let work = at.join("binding-in"); let out = at.join("binding-out");
        if self.data_binding(m).is_none() { for d in [&work, &out, &at.join("binding-classes")] { if d.exists() { remove(d)?; } } return Ok(p); }
        let kapt = self.has_kapt(m);
        let path = if kapt { "kapt" } else { "apt" };
        if !self.libs(path, m).iter().any(|l| l.starts_with("androidx.databinding:databinding-compiler:")) {
            return Err(format!("{}: data binding needs androidx.databinding:databinding-compiler on the {path} path", m.path));
        }
        let a = self.a(m)?; let api = self.sdk(a.compile_sdk)?.boot.with_file_name("data").join("api-versions.xml"); let (info, log) = (at.join("layouts/info"), at.join("binding-log"));
        let test = m.tests.is_some() || crate::instrument::target(m).is_some(); let app = m.kind == ModuleKind::AndroidApplication && !test;
        let mut arg = |k: &str, v: &str| p.args.push(format!("-Aandroid.databinding.{k}={v}")); let min = self.min_sdk(m).to_string();
        for (k, v) in [("incremental", "1"), ("artifactType", if app { "APPLICATION" } else { "LIBRARY" }), ("modulePackage", a.namespace.as_str()), ("minApi", &min), ("enableDebugLogs", "0"), ("printEncodedErrorLogs", "0"), ("isTestVariant", if test { "1" } else { "0" }), ("enableForTests", "0"), ("enableV2", "1")] { arg(k, v); }
        for (k, f) in [("dependencyArtifactsDir", &work.join("deps")), ("layoutInfoDir", &info), ("classLogDir", &log), ("aarOutDir", &out), ("localResourceFile", &work.join("local-R.txt"))] { arg(k, &s(f)); }
        if !kapt || !app { arg("exportClassListOutFile", &s(&work.join("classes.txt"))); }
        if kapt {
            let mut files = vec![];
            self.binding_tables(m, &mut |_, _| files.push(work.join(format!("dependency-{}.txt", files.len()))))?;
            let paths = std::env::join_paths(files).map_err(|e| e.to_string())?;
            arg("dependenciesRFiles", &paths.to_string_lossy());
        } else { arg("mergedDependenciesRFile", &s(&work.join("other-R.txt"))); }
        if api.is_file() { arg("apiFile", &s(&api)); p.key.push(self.hashes.of(&api)?.to_hex().to_string()); }
        for (n, f) in self.binding_deps(m)? { p.key.extend([n, self.hashes.of(&f)?.to_hex().to_string()]); } p.key.extend(self.binding_tables_key(m)?);
        for d in [&info, &log] { for (n, h) in self.hashes.tree(d)? { p.key.extend([n, h.to_hex().to_string()]); } }
        p.gone = !out.is_dir() || self.hides_binding(m) && !at.join("binding-classes").is_dir();
        Ok(p)
    }
    /// Gathers what the annotation processor reads. It writes some files without the compiler knowing, so what an earlier run left goes away first.
    pub fn before_binding(&self, m: &Module) -> Res {
        let at = self.at(&m.path); let (work, out) = (at.join("binding-in"), at.join("binding-out")); let deps = work.join("deps"); for d in [&work, &out] { remove(d)?; }
        if self.data_binding(m).is_none() { return Ok(()); }
        for d in [&deps, &out] { fs::create_dir_all(d).map_err(err(d))?; } for (n, f) in self.binding_deps(m)? { fs::copy(&f, deps.join(n)).map_err(err(&f))?; }
        let own = if m.tests.is_none() { names(&*self.table(m)?) } else { String::new() }; put(&work.join("local-R.txt"), format!("R_DEF: Internal format may change without notice\nlocal\n{own}").as_bytes())?;
        let mut all = vec![];
        self.binding_tables(m, &mut |package, t| all.push(format!("{package}\n{}", names(t))))?;
        if self.has_kapt(m) {
            for (i, table) in all.iter().enumerate() { put(&work.join(format!("dependency-{i}.txt")), table.as_bytes())?; }
        } else { put(&work.join("other-R.txt"), all.join("\n").as_bytes())?; }
        Ok(())
    }
    /// Moves the classes of a library that nobody else may see: each application makes them again, with the numbers of everything it has.
    pub fn hide_binding(&self, m: &Module, classes: &Path) -> Res {
        if !self.hides_binding(m) { return Ok(()); }
        let at = self.at(&m.path); let to = at.join("binding-classes"); let work = at.join("binding-in"); let ns = &self.a(m)?.namespace;
        let mut packages: Vec<String> = list(&work.join("deps"), &|n| n.ends_with(BR)).iter().filter_map(|f| Some(f.file_name()?.to_string_lossy().split('-').next()?.to_string())).collect(); packages.push(ns.clone());
        let exported = fs::read_to_string(work.join("classes.txt")).unwrap_or_default(); let exported: BTreeSet<&str> = exported.lines().filter(|l| !l.is_empty()).collect();
        for f in list(classes, &|n| n.ends_with(".class")) {
            let n = below(&f, classes); if !hidden(&n, ns, &packages, &exported) { continue; }
            let t = to.join(&n); fs::create_dir_all(t.parent().unwrap()).map_err(err(&t))?; fs::rename(&f, &t).map_err(err(&f))?;
            // A folder without a class is not there after a clean build of a module that has none.
            let mut d = f.parent(); while let Some(x) = d.filter(|x| *x != classes) { if fs::remove_dir(x).is_err() { break; } d = x.parent(); }
        }
        Ok(())
    }
}

/// Which class files of a library Android's plugin keeps out of what others get. `packages`: those with a class `BR` in the library or below it.
fn hidden(class: &str, namespace: &str, packages: &[String], exported: &BTreeSet<&str>) -> bool {
    let name = class.trim_end_matches(".class").replace('/', "."); let (package, simple) = name.rsplit_once('.').unwrap_or(("", &name));
    (package == namespace && simple == TRIGGER) || matches!(package, "android.databinding.layouts" | "androidx.databinding.layouts") || (simple == "BR" && packages.iter().any(|p| p == package)) || exported.contains(name.as_str())
}
/// The names of resources as Android's plugin writes them for others, a line for each.
fn names(t: &Table) -> String {
    let mut o = String::new(); for (kind, v) in &t.values { if *kind == Type::Styleable { continue; } for n in v.keys() { o.push_str(&format!("{} {n}\n", kind.name())); } }
    for (n, children) in &t.styleables { o.push_str(&format!("styleable {n}")); for (c, _) in children { o.push(' '); o.push_str(c); } o.push('\n'); } o
}

/// Layouts with what is known of their classes.
pub type Log = BTreeMap<String, serde_json::Value>;
/// What there is to know of a class for view binding only.
pub fn view_only(class: &str) -> serde_json::Value { serde_json::json!({ "qualified_name": class, "module_package": class.rsplit_once('.').map_or("", |x| x.0), "variables": {}, "implementations": [] }) }
/// Reads such a list. It has a mark for the order of its bytes, as Java writes UTF-16.
pub fn read_log(b: &[u8]) -> Option<Log> {
    let text = match b { [0xfe, 0xff, x @ ..] => String::from_utf16(&x.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok()?, [0xff, 0xfe, x @ ..] => String::from_utf16(&x.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok()?, _ => String::from_utf8(b.to_vec()).ok()? };
    let j: serde_json::Value = serde_json::from_str(&text).ok()?; Some(j["mappings"].as_object()?.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}
/// Writes one for a module with only view binding: its layouts, and those that it can include itself.
pub fn write_log(classes: &Log) -> Vec<u8> {
    let text = serde_json::json!({ "mappings": classes }).to_string(); [0xfe, 0xff].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_classes_are_utf16_and_keep_what_they_do_not_know() {
        let data = serde_json::json!({ "qualified_name": "a.lib.databinding.CardBinding", "module_package": "a.lib", "variables": { "user": "a.lib.User" }, "implementations": [{ "tag": "layout/card", "merge": false, "qualified_name": "a.lib.databinding.CardBindingImpl" }] });
        let l: Log = [("card".into(), data), ("plain_row".into(), view_only("a.plain.databinding.PlainRowBinding"))].into(); let b = write_log(&l);
        assert_eq!(b[..4], [0xfe, 0xff, 0, b'{']); assert_eq!(read_log(&b).unwrap(), l);
        assert_eq!(l["plain_row"]["module_package"], "a.plain.databinding");
        let text = String::from_utf16(&b[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap();
        let other: Vec<u8> = [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(); assert_eq!(read_log(&other).unwrap(), l);
        assert_eq!(read_log(text.as_bytes()).unwrap(), l); assert!(read_log(b"{}").is_none() && read_log(b"").is_none());
    }
    #[test]
    fn a_library_hides_only_what_applications_make_again() {
        let packages = ["a.lib".to_string(), "androidx.databinding.library.baseAdapters".into()]; let exported = ["androidx.databinding.DataBindingComponent"].into();
        for (class, gone) in [("a/lib/BR.class", true), ("a/lib/DataBindingTriggerClass.class", true), ("androidx/databinding/library/baseAdapters/BR.class", true), ("androidx/databinding/DataBindingComponent.class", true), ("androidx/databinding/layouts/X.class", true),
            ("a/lib/databinding/CardBinding.class", false), ("a/lib/databinding/CardBindingImpl.class", false), ("a/lib/DataBinderMapperImpl.class", false), ("a/other/BR.class", false), ("a/lib/BR$Inner.class", false), ("a/lib/sub/DataBindingTriggerClass.class", false), ("BR.class", false)] {
            assert_eq!(hidden(class, "a.lib", &packages, &exported), gone, "{class}");
        }
    }
    #[test]
    fn resources_are_listed_by_name_with_the_children_of_styleables() {
        let mut t = Table::default(); t.values.entry(Type::String).or_default().insert("title".into(), 1); t.values.entry(Type::Id).or_default().insert("name".into(), 2);
        t.styleables.insert("Card".into(), vec![("android_text".into(), 0), ("badge".into(), 3)]); t.styleables.insert("Empty".into(), vec![]);
        assert_eq!(names(&t).lines().collect::<Vec<_>>(), ["id name", "string title", "styleable Card android_text badge", "styleable Empty"]);
        assert_eq!(names(&Table::default()), "");
    }
}
