//! C and C++, built by the NDK's `ndk-build` as the Android plugin calls it.
//!
//! `ndk-build` is GNU make: it knows only what is newer, and forgets what a makefile no longer names. So Tandoor compares the content of
//! every input with the last build. Changed sources and headers lose the objects made from them; after any other change all is made anew.
use crate::{engine::{s, Engine, Res}, files::{err, list, plain, put, remove, write}, prefab::{explain, major, no_target, published, wanted, Found}};
use tandoor_android::prefab::Want;
use tandoor_xdl::project::Module;
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, process::Command};

/// The files of the last build that ended well, with their hashes. `?`: changed since, so what was made from it is not to be trusted.
#[derive(Default, Serialize, Deserialize)]
struct State { settings: String, own: BTreeMap<String, String>, outside: BTreeMap<String, String> }

/// What is the same for all kinds of processors.
pub struct Job<'a> { pub m: &'a Module, pub file: &'a str, pub ndk: &'a Path, pub prefab: &'a Found, pub jobs: usize, /// The module's files with their hashes.
    pub own: &'a BTreeMap<String, String> }

impl Engine {
    /// Builds for one kind of processor and says what was read. `at` is for the objects, `out` for the libraries.
    pub fn ndk_build(&self, job: &Job, abi: &str, about: &serde_json::Value, at: &Path, out: &Path) -> Res<Vec<PathBuf>> {
        let (m, c) = (job.m, job.m.features.native_code.as_ref().unwrap()); let dir = self.p.root.join(&m.dir);
        let mut script = plain(&dir.join(job.file)); if script.is_dir() { script = script.join("Android.mk"); }
        if !script.is_file() { return Err(format!("{}: nativeCode names {}, which is not there", m.path, script.display())); }
        let api = self.min_sdk(m).max(about["min_os_version"].as_i64().unwrap_or(21)); let application = script.with_file_name("Application.mk");
        let native = at.parent().unwrap(); let modules = native.join("prefab").join(abi); let (objects, libraries) = (at.join("obj"), at.join("lib"));
        let want = Want { abi, api, stl: &stl(&c.arguments, &application, &dir), ndk: major(&c.ndk) };
        let (made, sum) = self.prefab_files(m, job.prefab, &want, true, &modules.join("prefab"))?;

        // The same words as from Android's plugin, in its order.
        let mut a = vec!["NDK_PROJECT_PATH=null".to_string(), format!("APP_BUILD_SCRIPT={}", script.display())];
        if application.is_file() { a.push(format!("NDK_APPLICATION_MK={}", application.display())); }
        if !made.files.is_empty() { a.push(format!("NDK_GRADLE_INJECTED_IMPORT_PATH={}", modules.display())); }
        a.extend([format!("APP_ABI={abi}"), format!("NDK_ALL_ABIS={abi}"), format!("NDK_DEBUG={}", self.debuggable(m) as u8), format!("APP_PLATFORM=android-{api}"), format!("NDK_OUT={}", objects.display()), format!("NDK_LIBS_OUT={}", libraries.display())]);
        a.extend(c.c_flags.iter().map(|f| format!("APP_CFLAGS+={f}"))); a.extend(c.cpp_flags.iter().map(|f| format!("APP_CPPFLAGS+={f}"))); a.extend(c.arguments.iter().cloned());
        // Instead of goals: so the libraries that the targets need are put beside them as well.
        if !c.targets.is_empty() { a.push(format!("APP_MODULES={}", c.targets.join(" "))); }
        // Alone it leaves out a static library that nothing links.
        let wanted = wanted(m)?; if c.targets.is_empty() && !wanted.is_empty() { a.push("all".into()); a.extend(wanted.iter().map(|n| n.to_string())); }
        let settings = format!("{}\n{sum}\n{}", a.join("\n"), module_path());

        let file = at.join("tandoor-state.json"); let old: Option<State> = fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(|o: &State| o.settings == settings);
        let known = old.as_ref().and_then(|o| self.changed(o, job.own)); let stale = known.as_ref().and_then(|c| made_from(c, &objects, &dir));
        match (old, stale) {
            (Some(mut o), Some(stale)) => {
                // First on disk: this build may fail or be killed, and leave objects of a state that nobody knows.
                for (f, h) in o.own.iter_mut().chain(o.outside.iter_mut()) { if known.as_ref().unwrap().contains(Path::new(f)) { *h = "?".into(); } }
                write(&file, &serde_json::to_vec(&o).unwrap())?; for f in stale { remove(&f)?; }
            }
            _ => remove(at)?,
        }
        // Make installs again what is not here, and what it does not install is not built any more.
        remove(&libraries)?; fs::create_dir_all(at).map_err(err(at))?;
        let program = job.ndk.join("ndk-build"); let mut run = Command::new(&program); for v in ["MAKEFLAGS", "MFLAGS", "MAKELEVEL", "MAKEFILES", "GNUMAKE"] { run.env_remove(v); }
        let o = run.current_dir(&dir).arg("-p").arg(format!("-j{}", job.jobs)).args(&a).output().map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        let said = String::from_utf8_lossy(&o.stdout); let (said, about) = said.split_once("# GNU Make ").unwrap_or((&said, ""));
        // The make of the NDK complains about a pipe on macOS, which means nothing.
        if !o.status.success() { let e = String::from_utf8_lossy(&o.stderr);
            if let Some(n) = wanted.iter().find(|n| e.lines().any(|l| l.contains("No rule to make target") && l.split(['`', '\'']).nth(1) == Some(n))) { return Err(format!("{}: prefabPublishing \"{n}\": {}", m.path, no_target(abi))); }
            return Err(explain(&made)(format!("{abi}:\n{said}{}", e.lines().filter(|l| *l != "fcntl(): Bad file descriptor").collect::<Vec<_>>().join("\n")))); }
        let database = about.split_once("# Make data base").map(|x| x.1).ok_or_else(|| format!("{}: {} did not say what it read", m.path, program.display()))?;

        // Packed with their symbols, as Android's plugin does it; those are stripped from the app later.
        let installed = list(&libraries.join(abi), &|n| n.ends_with(".so")); fs::create_dir_all(out).map_err(err(out))?;
        for f in list(out, &|_| true) { if !installed.iter().any(|i| i.file_name() == f.file_name()) { remove(&f)?; } }
        for f in installed { let name = f.file_name().unwrap(); let whole = objects.join("local").join(abi).join(name); let from = if whole.is_file() { whole } else { f.clone() }; put(&out.join(name), &fs::read(&from).map_err(err(&from))?)?; }

        if !published(m).is_empty() { self.publish_libraries(m, &want, |name| Ok(built(&objects.join("local").join(abi), name)))?; }

        let mut read = words(database, &dir); read.extend(depends(&objects, &dir).into_iter().flat_map(|d| d.1).filter(|f| f.is_file()));
        read.retain(|f| !self.from_elsewhere(f, native, job.ndk)); let mut outside = BTreeMap::new();
        for f in &read { let n = s(f); if !job.own.contains_key(&n) { outside.insert(n, self.hashes.of(f)?.to_hex().to_string()); } }
        write(&file, &serde_json::to_vec(&State { settings, own: job.own.clone(), outside }).unwrap())?; Ok(read.into_iter().collect())
    }
    /// Files that cannot change without the settings changing too, and what Tandoor made itself.
    fn from_elsewhere(&self, f: &Path, native: &Path, ndk: &Path) -> bool { f.starts_with(ndk) || f.starts_with(native) || f.starts_with(self.store.dir.join("prefab")) }
    /// The files with another content. `None`: some are new or gone, and a makefile may look for them by a pattern.
    fn changed(&self, o: &State, own: &BTreeMap<String, String>) -> Option<BTreeSet<PathBuf>> {
        if !o.own.keys().eq(own.keys()) { return None; }
        let mut c: BTreeSet<PathBuf> = own.iter().filter(|(f, h)| o.own[*f] != **h).map(|x| x.0.into()).collect();
        for (f, h) in &o.outside { if self.hashes.of(Path::new(f)).ok()?.to_hex().as_str() != h { c.insert(f.into()); } }
        Some(c)
    }
}

/// The library that ndk-build made for a module, before it is stripped. One without objects only was copied from elsewhere.
fn built(local: &Path, name: &str) -> Option<PathBuf> {
    let compiled = ["objs", "objs-debug"].iter().any(|d| !list(&local.join(d).join(name), &|n| n.ends_with(".o")).is_empty());
    ["so", "a"].iter().map(|e| local.join(format!("lib{name}.{e}"))).find(|f| compiled && f.is_file())
}

/// Where a person's own modules are, which make reads from the environment.
pub fn module_path() -> String { std::env::var("NDK_MODULE_PATH").unwrap_or_default() }

/// The C++ library: from the arguments or Application.mk, as Android's plugin looks for it.
fn stl(arguments: &[String], application: &Path, dir: &Path) -> String {
    let given = |name: &str| arguments.iter().rev().find_map(|a| a.strip_prefix(name)?.trim_start_matches(':').strip_prefix('=').map(|v| v.trim().to_string()));
    if let Some(v) = given("APP_STL") { return v; }
    let file = given("NDK_APPLICATION_MK").map_or_else(|| application.to_path_buf(), |f| dir.join(f)); let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().rev().find_map(|l| { let v = l.split('#').next()?.trim().strip_prefix("APP_STL")?.trim_start().trim_start_matches([':', '?']).strip_prefix('=')?.trim(); (!v.is_empty()).then(|| v.to_string()) }).unwrap_or_else(|| "system".into())
}

/// What the compiler wrote down for every object: the object and the files it was made from.
fn depends(objects: &Path, dir: &Path) -> Vec<(PathBuf, BTreeSet<PathBuf>)> {
    list(objects, &|n| n.ends_with(".d")).into_iter().map(|f| { let text = fs::read_to_string(&f).unwrap_or_default(); (f.with_extension(""), rule(&text).iter().map(|n| plain(&dir.join(n))).collect()) }).collect()
}
/// The files after the colon of the first rule. Those after it only say that a header may be gone.
fn rule(text: &str) -> Vec<String> {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " "); let Some((_, files)) = joined.lines().next().and_then(|l| l.split_once(": ")) else { return vec![] };
    let (mut out, mut word, mut chars) = (vec![], String::new(), files.chars().peekable());
    while let Some(c) = chars.next() {
        match c { '\\' if matches!(chars.peek(), Some(' ' | '#')) => word.push(chars.next().unwrap()), '$' if chars.peek() == Some(&'$') => { chars.next(); word.push('$'); }
            c if c.is_whitespace() => if !word.is_empty() { out.push(std::mem::take(&mut word)); }, c => word.push(c) }
    }
    if !word.is_empty() { out.push(word); } out
}
/// The objects made from these files. `None` if one of the files is read by something else than the compiler alone, such as a makefile.
fn made_from(changed: &BTreeSet<PathBuf>, objects: &Path, dir: &Path) -> Option<Vec<PathBuf>> {
    let all = depends(objects, dir); let mut out = vec![];
    for f in changed { let mut of = all.iter().filter(|d| d.1.contains(f)).peekable(); of.peek()?; for (o, _) in of { if o.extension().is_none_or(|e| e != "o") { return None; } out.push(o.clone()); } }
    Some(out)
}

/// The files that make names anywhere in the list of all it knows (`-p`): makefiles, prebuilt libraries, scripts for the linker.
/// Variables from the environment differ from shell to shell, and those built in are no input.
fn words(database: &str, dir: &Path) -> BTreeSet<PathBuf> {
    let (mut seen, mut skip) = (BTreeSet::new(), false);
    for l in database.lines() {
        if let Some(c) = l.strip_prefix("# ") { skip = ["environment", "default", "automatic"].iter().any(|k| c.starts_with(k)); continue; }
        if skip || l.starts_with('#') { continue; }
        seen.extend(l.split(|c: char| c.is_whitespace() || ",=:;\"'()".contains(c)).filter(|w| w.len() > 2 && w.contains(['/', '.'])));
    }
    seen.into_iter().map(|w| plain(&dir.join(w))).filter(|f| f.is_file()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn place() -> PathBuf { std::env::temp_dir().join(format!("tandoor-ndk-{}", crate::files::unique())) }

    #[test]
    fn finds_the_cpp_library_where_androids_plugin_does() {
        let d = place(); let app = d.join("jni/Application.mk"); let a = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(stl(&[], &app, &d), "system");
        write(&app, b"APP_ABI := all\nAPP_STL := c++_static\nAPP_STL?=c++_shared # why\n#APP_STL := none\nAPP_STLX := none\n").unwrap();
        assert_eq!(stl(&[], &app, &d), "c++_shared");
        assert_eq!(stl(&a(&["APP_STL=c++_shared", "APP_STL:=none"]), &app, &d), "none");
        write(&d.join("other.mk"), b"APP_STL=c++_static\n").unwrap();
        assert_eq!(stl(&a(&["NDK_APPLICATION_MK=other.mk"]), &app, &d), "c++_static"); remove(&d).unwrap();
    }
    #[test]
    fn reads_the_rules_of_the_compiler() {
        assert_eq!(rule("/o/a.o: \\\n  jni/a.c \\\n  /x/my\\ file.h /x/a$$b.h\n/x/a.h:\n"), ["jni/a.c", "/x/my file.h", "/x/a$b.h"]); assert!(rule("").is_empty());
    }
    #[test]
    fn only_what_the_compiler_alone_reads_keeps_other_objects() {
        let d = place(); let o = d.join("obj"); let w = |f: &str, t: &str| write(&d.join(f), t.as_bytes()).unwrap();
        w("obj/local/x86/a.o.d", "x: jni/a.c jni/both.h\n"); w("obj/local/x86/b.o.d", "x: jni/b.c jni/../jni/both.h\n"); w("obj/local/x86/pre.pch.d", "x: jni/pre.h\n");
        let of = |l: &[&str]| made_from(&l.iter().map(|f| d.join(f)).collect(), &o, &d).map(|l| l.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>());
        assert_eq!(of(&[]).unwrap(), [""; 0]); assert_eq!(of(&["jni/a.c"]).unwrap(), ["a.o"]); assert_eq!(of(&["jni/both.h"]).unwrap(), ["a.o", "b.o"]);
        assert!(of(&["jni/a.c", "jni/Android.mk"]).is_none() && of(&["jni/pre.h"]).is_none()); remove(&d).unwrap();
    }
    #[test]
    fn finds_what_make_read_but_not_the_environment() {
        let d = place(); let w = |f: &str| write(&d.join(f), b"x").unwrap(); for f in ["m/shared/more.mk", "m/lib/libz.a", "m/exports.map", "m/env.txt", "m/jni/a.c"] { w(f); } let m = d.join("m/app"); fs::create_dir_all(&m).unwrap();
        let text = format!(", printed on\n# environment\nX = ../env.txt\n# makefile\nMAKEFILE_LIST := ../shared/more.mk gone.mk\nLD := -Wl,--version-script={}\n# Files\nobj/libz.a: ../lib/libz.a\n#  Implicit rule\n", d.join("m/exports.map").display());
        assert_eq!(words(&text, &m), ["m/exports.map", "m/lib/libz.a", "m/shared/more.mk"].iter().map(|f| d.join(f)).collect()); remove(&d).unwrap();
    }
}
