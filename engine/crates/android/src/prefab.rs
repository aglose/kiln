//! Prefab: C and C++ libraries inside an AAR, and the files that let CMake and `ndk-build` find them.
//!
//! The rules, and the text of the files, are those of Google's own `prefab` 2.1, which Android's plugin runs. One thing
//! is stricter: a name or flag of a package that could change the meaning of a CMake file or a makefile is refused.

use crate::aar::check_path;
use crate::error::{At, Error, Result};
use crate::zip::Archive;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What the native code is built for.
#[derive(Debug, Clone, Copy)]
pub struct Want<'a> {
    pub abi: &'a str,
    pub api: i64,
    /// Such as `c++_shared`.
    pub stl: &'a str,
    /// The major version.
    pub ndk: i64,
}

#[derive(Debug, Clone)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    version: Option<String>,
    dependencies: Vec<String>,
    modules: Vec<Module>,
}

#[derive(Debug, Clone)]
struct Module {
    name: String,
    include: PathBuf,
    exports: Vec<Export>,
    libraries: Vec<Library>,
}

/// What else must be linked by whoever links a module.
#[derive(Debug, Clone, PartialEq)]
enum Export {
    Flag(String),
    /// A module of the same package.
    Own(String),
    Other { package: String, module: String },
}

#[derive(Debug, Clone)]
struct Library {
    /// The name of its folder, such as `android.arm64-v8a`.
    id: String,
    file: PathBuf,
    include: PathBuf,
    abi: String,
    api: i64,
    ndk: i64,
    stl: String,
    is_static: bool,
}

/// The files to write, by their path, and what was left out and why.
#[derive(Debug, Default, PartialEq)]
pub struct Made {
    pub files: BTreeMap<String, String>,
    pub skipped: Vec<String>,
    /// The shared libraries that may be linked.
    pub shared: Vec<PathBuf>,
}

/// Unpacks the `prefab` folder of an AAR into `to`, which exists. An AAR without one leaves it empty.
pub fn unpack(aar: &Path, to: &Path) -> Result<()> {
    let zip = Archive::open(aar)?;
    for e in &zip.entries {
        check_path(aar, e)?;
    }
    for e in zip.entries.iter().filter(|e| !e.is_dir() && e.name.starts_with("prefab/")) {
        let path = to.join(&e.name);
        let parent = path.parent().unwrap();
        std::fs::create_dir_all(parent).at(parent)?;
        let mut f = std::fs::File::create_new(&path).map_err(|err| Error::at(aar, format!("cannot unpack {}: {err}", e.name)))?;
        std::io::Write::write_all(&mut f, &zip.read(e)?).at(&path)?;
    }
    Ok(())
}

/// The package in a folder that [`unpack`] filled.
pub fn load(dir: &Path) -> Result<Option<Package>> {
    let dir = dir.join("prefab");
    let about = dir.join("prefab.json");
    if !about.is_file() {
        return Ok(None);
    }
    let json = read(&about)?;
    let schema = json["schema_version"].as_i64();
    let Some(schema @ 1..=2) = schema else {
        return Err(Error::at(&about, "schema_version must be 1 or 2"));
    };
    let name = name_of(&about, json["name"].as_str().unwrap_or(""))?;
    let version = json["version"].as_str().map(String::from);
    if let Some(v) = version.as_ref().filter(|v| !is_version(v)) {
        return Err(Error::at(&about, format!("the version {v:?} is not one to four numbers with dots, which CMake needs")));
    }
    let dependencies = strings(&json["dependencies"]).into_iter().map(|d| name_of(&about, &d)).collect::<Result<_>>()?;
    let mut modules = vec![];
    for (module, path) in folders(&dir.join("modules"))? {
        modules.push(load_module(&module, &path, schema)?);
    }
    Ok(Some(Package { name, dir, version, dependencies, modules }))
}

fn load_module(name: &str, dir: &Path, schema: i64) -> Result<Module> {
    let about = dir.join("module.json");
    let name = name_of(&about, name)?;
    let json = if about.is_file() { read(&about)? } else { Value::Null };
    // What is said for Android wins as a whole.
    let said = |key: &str| Some(&json["android"][key]).filter(|v| !v.is_null()).unwrap_or(&json[key]);
    let exports = strings(said("export_libraries")).iter().map(|e| Export::parse(&about, e)).collect::<Result<_>>()?;
    let file = name_of(&about, said("library_name").as_str().unwrap_or(&format!("lib{name}")))?;
    let mut libraries = vec![];
    for (id, path) in folders(&dir.join("libs"))? {
        if !id.strip_prefix("android.").is_some_and(|rest| !rest.is_empty()) {
            return Err(Error::at(&path, "Prefab only knows libraries for Android, in folders like android.arm64-v8a"));
        }
        let about = path.join("abi.json");
        let json = read(&about)?;
        let text = |key: &str| json[key].as_str().map(String::from).ok_or_else(|| Error::at(&about, format!("{key} is missing")));
        let number = |key: &str| json[key].as_i64().ok_or_else(|| Error::at(&about, format!("{key} is missing or no number")));
        let is_static = if schema >= 2 {
            json["static"] == true
        } else {
            match (path.join(format!("{file}.a")).is_file(), path.join(format!("{file}.so")).is_file()) {
                (true, false) => true,
                (false, true) => false,
                (true, true) => return Err(Error::at(&path, format!("both {file}.a and {file}.so are here"))),
                (false, false) => return Err(Error::at(&path, format!("neither {file}.a nor {file}.so is here"))),
            }
        };
        let own = path.join("include");
        let (abi, stl) = (text("abi")?, text("stl")?);
        if family(&stl).is_none() {
            return Err(Error::at(&about, format!("{stl:?} is no C++ library that Prefab knows")));
        }
        libraries.push(Library {
            id,
            file: path.join(format!("{file}.{}", if is_static { "a" } else { "so" })),
            include: if own.exists() { own } else { dir.join("include") },
            api: lowest(&abi, number("api")?),
            ndk: number("ndk")?,
            abi,
            stl,
            is_static,
        });
    }
    Ok(Module { name, include: dir.join("include"), exports, libraries })
}

impl Export {
    fn parse(at: &Path, text: &str) -> Result<Export> {
        if let Some(rest) = text.strip_prefix("//") {
            let (package, module) = rest.split_once(':').ok_or_else(|| Error::at(at, format!("{text:?} names no module; a reference is //package:module")))?;
            return Ok(Export::Other { package: name_of(at, package)?, module: name_of(at, module)? });
        }
        if let Some(module) = text.strip_prefix(':') {
            return Ok(Export::Own(name_of(at, module)?));
        }
        if text.is_empty() || text.contains(|c: char| c.is_control() || c.is_whitespace() || "\"'\\$`;#".contains(c)) {
            return Err(Error::at(at, format!("the flag {text:?} is not allowed here")));
        }
        Ok(Export::Flag(text.into()))
    }
}

impl Library {
    fn refused(&self, want: &Want) -> Option<String> {
        if self.abi != want.abi {
            return Some(format!("it is for {} and not for {}", self.abi, want.abi));
        }
        let api = lowest(want.abi, want.api);
        if api < self.api {
            return Some(format!("it needs minSdk {}, and this module has {api}", self.api));
        }
        let (theirs, ours) = (family(&self.stl).unwrap(), family(want.stl).unwrap_or("none"));
        if theirs == "none" {
            return None;
        }
        if theirs != ours {
            return Some(format!("it uses the C++ library {}, and this module {}", self.stl, want.stl));
        }
        // A static library uses whatever C++ library the user links.
        if self.is_static {
            return None;
        }
        if !self.stl.ends_with("_shared") {
            return Some(format!("it is a shared library that contains {}, which cannot be used with other C++ code", self.stl));
        }
        (!want.stl.ends_with("_shared")).then(|| format!("it needs the shared C++ library {}, and this module uses {}", self.stl, want.stl))
    }
}

impl Module {
    /// The best library, or why there is none.
    fn library(&self, package: &str, want: &Want) -> Result<std::result::Result<&Library, String>> {
        let mut fit: Vec<&Library> = self.libraries.iter().filter(|l| l.refused(want).is_none()).collect();
        if fit.is_empty() {
            let reasons: String = self.libraries.iter().filter_map(|l| Some(format!("\n  {}: {}", l.id, l.refused(want)?))).collect();
            return Ok(Err(format!("no library of the Prefab module {package}::{} fits {}:{reasons}", self.name, want.abi)));
        }
        // One for a newer Android may use more of it.
        let api = fit.iter().map(|l| l.api).max().unwrap();
        fit.retain(|l| l.api == api);
        if fit.len() > 1 {
            let (low, high) = (fit.iter().map(|l| l.ndk).min().unwrap(), fit.iter().map(|l| l.ndk).max().unwrap());
            let ndk = want.ndk.clamp(low, high);
            let ids: Vec<String> = fit.iter().map(|l| l.id.clone()).collect();
            fit.retain(|l| l.ndk == ndk);
            if fit.len() != 1 {
                return Err(Error::new(format!("{package}::{}: cannot tell which of these to use with NDK {}: {}", self.name, want.ndk, ids.join(", "))));
            }
        }
        if !fit[0].file.is_file() {
            return Err(Error::at(&fit[0].file, format!("the Prefab module {package}::{} lacks this file", self.name)));
        }
        Ok(Ok(fit[0]))
    }
}

/// Every package once, and everything they need there.
fn check(packages: &[Package]) -> Result<()> {
    let mut seen: BTreeMap<&str, &Package> = BTreeMap::new();
    for p in packages {
        if let Some(o) = seen.insert(&p.name, p) {
            return Err(Error::new(format!("two libraries bring a Prefab package {}: {} and {}", p.name, o.dir.display(), p.dir.display())));
        }
    }
    for p in packages {
        if let Some(d) = p.dependencies.iter().find(|d| !seen.contains_key(d.as_str())) {
            return Err(Error::new(format!("the Prefab package {} needs {d}, which no library brings", p.name)));
        }
    }
    Ok(())
}

/// The files for CMake's `find_package`, below a folder for `CMAKE_FIND_ROOT_PATH`.
pub fn cmake(packages: &[Package], want: &Want) -> Result<Made> {
    use std::fmt::Write;
    check(packages)?;
    let mut made = Made::default();
    for p in packages {
        // Before r19 the toolchain file of the NDK did not say for which processor CMake looks.
        let at = if want.ndk >= 19 { format!("lib/{}/cmake/{}/", triple(want.abi)?, p.name) } else { String::new() };
        let mut text = String::new();
        for d in sorted(&p.dependencies) {
            let _ = write!(text, "find_package({d} REQUIRED CONFIG)\n\n");
        }
        for m in &p.modules {
            let target = format!("{}::{}", p.name, m.name);
            // Flags first, then the modules of this package, then others.
            let mut links: Vec<String> = m.exports.iter().filter_map(|e| if let Export::Flag(f) = e { Some(f.clone()) } else { None }).collect();
            links.extend(m.exports.iter().filter_map(|e| if let Export::Own(n) = e { Some(format!("{}::{n}", p.name)) } else { None }));
            links.extend(m.exports.iter().filter_map(|e| if let Export::Other { package, module } = e { Some(format!("{package}::{module}")) } else { None }));
            let (kind, file, include) = if m.libraries.is_empty() {
                ("INTERFACE", None, &m.include)
            } else {
                match m.library(&p.name, want)? {
                    Err(why) => {
                        made.skipped.push(why);
                        continue;
                    }
                    Ok(l) => (if l.is_static { "STATIC" } else { "SHARED" }, Some(l), &l.include),
                }
            };
            let _ = write!(text, "if(NOT TARGET {target})\nadd_library({target} {kind} IMPORTED)\nset_target_properties({target} PROPERTIES\n");
            if let Some(l) = file {
                let _ = writeln!(text, "    IMPORTED_LOCATION \"{}\"", l.file.display());
                made.shared.extend((!l.is_static).then(|| l.file.clone()));
            }
            if include.is_dir() {
                let _ = writeln!(text, "    INTERFACE_INCLUDE_DIRECTORIES \"{}\"", include.display());
            }
            let _ = write!(text, "    INTERFACE_LINK_LIBRARIES \"{}\"\n)\nendif()\n\n", links.join(";"));
        }
        made.files.insert(format!("{at}{}Config.cmake", p.name), text);
        if let Some(v) = &p.version {
            made.files.insert(format!("{at}{}ConfigVersion.cmake", p.name), VERSION.replace("@", v));
        }
    }
    Ok(made)
}

const VERSION: &str = "\
set(PACKAGE_VERSION @)
if(\"${PACKAGE_VERSION}\" VERSION_LESS \"${PACKAGE_FIND_VERSION}\")
    set(PACKAGE_VERSION_COMPATIBLE FALSE)
else()
    set(PACKAGE_VERSION_COMPATIBLE TRUE)
    if(\"${PACKAGE_VERSION}\" VERSION_EQUAL \"${PACKAGE_FIND_VERSION}\")
        set(PACKAGE_VERSION_EXACT TRUE)
    endif()
endif()";

/// The makefiles for `$(call import-module,prefab/<package>)`, below a folder that `ndk-build` looks for modules in.
pub fn ndk_build(packages: &[Package], want: &Want) -> Result<Made> {
    use std::fmt::Write;
    check(packages)?;
    triple(want.abi)?;
    let mut names: BTreeMap<&str, &str> = BTreeMap::new();
    for (p, m) in packages.iter().flat_map(|p| p.modules.iter().map(move |m| (p, m))) {
        if let Some(o) = names.insert(&m.name, &p.name) {
            return Err(Error::new(format!("the Prefab packages {o} and {} both have a module {}, and ndk-build knows modules only by that name", p.name, m.name)));
        }
    }
    let find = |package: &str, module: &str| packages.iter().find(|p| p.name == package).and_then(|p| Some((p, p.modules.iter().find(|m| m.name == module)?)));
    let mut made = Made::default();
    for p in packages {
        let mut text = format!("LOCAL_PATH := $(call my-dir)\n\nifeq ($(TARGET_ARCH_ABI),{})\n\n", want.abi);
        'modules: for m in &p.modules {
            let (mut flags, mut shared, mut fixed) = (String::new(), String::new(), String::new());
            for e in &m.exports {
                let (package, module) = match e {
                    Export::Flag(f) => {
                        let _ = write!(flags, " {f}");
                        continue;
                    }
                    Export::Own(n) => (&p.name, n),
                    Export::Other { package, module } => (package, module),
                };
                let (q, used) = find(package, module).ok_or_else(|| Error::new(format!("the Prefab module {}::{} exports {package}::{module}, which no library brings", p.name, m.name)))?;
                let is_shared = if used.libraries.is_empty() {
                    false
                } else {
                    match used.library(&q.name, want)? {
                        Ok(l) => !l.is_static,
                        Err(why) => {
                            made.skipped.push(format!("the Prefab module {}::{} needs another one that does not fit: {why}", p.name, m.name));
                            continue 'modules;
                        }
                    }
                };
                let _ = write!(if is_shared { &mut shared } else { &mut fixed }, " {}", used.name);
            }
            let (file, include, build) = if m.libraries.is_empty() {
                (None, &m.include, "BUILD_STATIC_LIBRARY")
            } else {
                match m.library(&p.name, want)? {
                    Err(why) => {
                        made.skipped.push(why);
                        continue;
                    }
                    Ok(l) => (Some(l), &l.include, if l.is_static { "PREBUILT_STATIC_LIBRARY" } else { "PREBUILT_SHARED_LIBRARY" }),
                }
            };
            let _ = writeln!(text, "include $(CLEAR_VARS)\nLOCAL_MODULE := {}", m.name);
            if let Some(l) = file {
                let _ = writeln!(text, "LOCAL_SRC_FILES := {}", l.file.display());
                made.shared.extend((!l.is_static).then(|| l.file.clone()));
            }
            let _ = write!(
                text,
                "LOCAL_EXPORT_C_INCLUDES := {}\nLOCAL_EXPORT_SHARED_LIBRARIES :={shared}\nLOCAL_EXPORT_STATIC_LIBRARIES :={fixed}\nLOCAL_EXPORT_LDLIBS :={flags}\ninclude $({build})\n\n",
                include.display()
            );
        }
        let _ = write!(text, "endif  # {}\n\n", want.abi);
        for d in sorted(&p.dependencies) {
            let _ = writeln!(text, "$(call import-module,prefab/{d})");
        }
        made.files.insert(format!("{}/Android.mk", p.name), text);
    }
    Ok(made)
}

/// The parts of a version that CMake can compare: up to four numbers at its start. Android's plugin cuts it the same way.
pub fn package_version(version: &str) -> Option<String> {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let mut end = digits(version);
    if end == 0 {
        return None;
    }
    for _ in 0..3 {
        match version[end..].strip_prefix('.').map(digits) {
            Some(n) if n > 0 => end += 1 + n,
            _ => break,
        }
    }
    Some(version[..end].into())
}

// The three files of a package, with the keys and their order as Android's plugin writes them.

/// `prefab.json`. Which other packages the modules refer to is left to those who use them, as in Android's plugin.
pub fn package_json(name: &str, version: Option<&str>) -> Result<String> {
    #[derive(Serialize)]
    struct About<'a> {
        name: &'a str,
        schema_version: i64,
        dependencies: [&'a str; 0],
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<&'a str>,
    }
    let at = Path::new("prefab.json");
    name_of(at, name)?;
    if let Some(v) = version.filter(|v| !is_version(v)) {
        return Err(Error::at(at, format!("the version {v:?} is not one to four numbers with dots, which CMake needs")));
    }
    Ok(json(&About { name, schema_version: 2, dependencies: [], version }))
}

/// `modules/<name>/module.json`.
pub fn module_json(name: &str, library_name: Option<&str>, export_libraries: &[String]) -> Result<String> {
    #[derive(Serialize)]
    struct About<'a> {
        export_libraries: &'a [String],
        #[serde(skip_serializing_if = "Option::is_none")]
        library_name: Option<&'a str>,
        android: Empty,
    }
    #[derive(Serialize)]
    struct Empty {}
    let at = PathBuf::from(format!("{name}/module.json"));
    name_of(&at, name)?;
    library_name.map(|n| name_of(&at, n)).transpose()?;
    for e in export_libraries {
        Export::parse(&at, e)?;
    }
    Ok(json(&About { export_libraries, library_name, android: Empty {} }))
}

/// `modules/<name>/libs/android.<abi>/abi.json`.
pub fn abi_json(want: &Want, is_static: bool) -> Result<String> {
    #[derive(Serialize)]
    struct About<'a> {
        abi: &'a str,
        api: i64,
        ndk: i64,
        stl: &'a str,
        #[serde(rename = "static")]
        is_static: bool,
    }
    triple(want.abi)?;
    if family(want.stl).is_none() {
        return Err(Error::new(format!("{:?} is no C++ library that Prefab knows", want.stl)));
    }
    Ok(json(&About { abi: want.abi, api: want.api, ndk: want.ndk, stl: want.stl, is_static }))
}

fn json(v: &impl Serialize) -> String {
    serde_json::to_string_pretty(v).unwrap()
}

fn read(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).at(path)?;
    serde_json::from_str(&text).map_err(|e| Error::line(path, e.line() as u32, format!("the JSON is not valid: {e}")))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn sorted(names: &[String]) -> BTreeSet<&String> {
    names.iter().collect()
}

/// The folders in a folder, by name. Hidden ones and files are what file managers leave behind.
fn folders(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for e in std::fs::read_dir(dir).at(dir)? {
        let path = e.at(dir)?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if path.is_dir() && !name.starts_with('.') {
            out.push((name, path));
        }
    }
    out.sort();
    Ok(out)
}

/// Names end up in CMake files, makefiles and paths.
fn name_of(at: &Path, name: &str) -> Result<String> {
    let fine = !name.is_empty() && !matches!(name, "." | "..") && name.chars().all(|c| c.is_alphanumeric() || "_-.+".contains(c));
    if fine { Ok(name.into()) } else { Err(Error::at(at, format!("{name:?} is not a name that Prefab can use"))) }
}

fn is_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() <= 4 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Which C++ libraries are the same but for being static or shared.
fn family(stl: &str) -> Option<&'static str> {
    Some(match stl {
        "c++_shared" | "c++_static" => "c++",
        "gnustl_shared" | "gnustl_static" => "gnustl",
        "stlport_shared" | "stlport_static" => "stlport",
        "none" | "system" => "none",
        _ => return None,
    })
}

/// Whether [`Want::stl`] may be this.
pub fn knows_stl(stl: &str) -> bool {
    family(stl).is_some()
}

/// There was no Android for some processors before a certain version.
fn lowest(abi: &str, api: i64) -> i64 {
    match abi {
        "arm64-v8a" | "x86_64" => api.max(21),
        "riscv64" => api.max(35),
        _ => api,
    }
}

fn triple(abi: &str) -> Result<&'static str> {
    Ok(match abi {
        "armeabi-v7a" => "arm-linux-androideabi",
        "arm64-v8a" => "aarch64-linux-android",
        "riscv64" => "riscv64-linux-android",
        "x86" => "i686-linux-android",
        "x86_64" => "x86_64-linux-android",
        _ => return Err(Error::new(format!("Prefab does not know the processor {abi}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_cut_as_androids_plugin_does_it() {
        for (whole, cut) in [("1.2-SNAPSHOT", Some("1.2")), ("1.2.3.4.5", Some("1.2.3.4")), ("7", Some("7")), ("1.", Some("1")), ("1..2", Some("1")), ("2.0rc1", Some("2.0")), ("unspecified", None), ("v1", None), ("", None)] {
            assert_eq!(package_version(whole).as_deref(), cut, "{whole}");
        }
    }

    #[test]
    fn a_written_package_can_be_used() {
        let d = std::env::temp_dir().join(format!("tandoor-prefab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let want = Want { abi: "x86_64", api: 24, stl: "c++_shared", ndk: 27 };
        let abi = abi_json(&want, false).unwrap();
        assert_eq!(abi, "{\n  \"abi\": \"x86_64\",\n  \"api\": 24,\n  \"ndk\": 27,\n  \"stl\": \"c++_shared\",\n  \"static\": false\n}");
        let flags = ["-llog".to_string(), ":head".into(), "//other:one".into()];
        for (file, text) in [
            ("prefab.json", package_json("mine", Some("1.2")).unwrap()),
            ("modules/head/module.json", module_json("head", None, &[]).unwrap()),
            ("modules/head/include/h.h", String::new()),
            ("modules/one/module.json", module_json("one", Some("libuno"), &flags).unwrap()),
            ("modules/one/libs/android.x86_64/abi.json", abi),
            ("modules/one/libs/android.x86_64/libuno.so", String::new()),
        ] {
            let f = d.join("prefab").join(file);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        let p = load(&d).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.version.as_deref(), p.modules[1].exports.len()), ("mine", Some("1.2"), 3));
        let made = cmake(&[p.clone()], &want).unwrap();
        let text = &made.files["lib/x86_64-linux-android/cmake/mine/mineConfig.cmake"];
        assert!(text.contains("add_library(mine::head INTERFACE IMPORTED)") && text.contains("libuno.so") && text.contains("-llog;mine::head;other::one"), "{text}");
        assert!(made.skipped.is_empty() && made.shared.len() == 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_no_reader_would_take_is_not_written() {
        assert!(package_json("a b", None).is_err() && package_json("a", Some("1-SNAPSHOT")).is_err());
        assert!(module_json("..", None, &[]).is_err() && module_json("a", Some("a/b"), &[]).is_err() && module_json("a", None, &["-l$(X)".into()]).is_err());
        let want = Want { abi: "x86", api: 24, stl: "mine", ndk: 27 };
        assert!(abi_json(&want, true).is_err() && abi_json(&Want { abi: "mips", stl: "none", ..want }, true).is_err());
    }
}
