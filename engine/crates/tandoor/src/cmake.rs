//! C and C++, built by CMake and Ninja as the Android plugin calls them, or by `ndk-build`, see [`crate::ndkbuild`].
use crate::{engine::{hash, s, Engine, Res}, files::{err, list, plain, put, remove}, ndkbuild, prefab::{explain, major, published, Found, wanted}};
use tandoor_android::prefab::Want;
use tandoor_xdl::project::Module;
use std::{collections::{BTreeMap, BTreeSet}, os::unix::fs::MetadataExt, path::{Path, PathBuf}, process::Command};

fn mtime_ns(p: &Path) -> Option<i128> {
    let m = std::fs::metadata(p).ok()?;
    Some(m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128)
}

/// Latest output timestamp of a completed ABI build, or `None` if no complete build is recorded.
fn abi_build_time(at: &Path, out: &Path) -> Option<i128> {
    if !out.is_dir() { return None; }
    let mut latest = mtime_ns(&at.join("tandoor-built"))?;
    for extra in [at.join(".ninja_log"), at.join(".ninja_deps"), at.join("build.ninja")].into_iter().chain(list(out, &|_| true)) {
        if let Some(t) = mtime_ns(&extra) { latest = latest.max(t); }
    }
    Some(latest)
}

fn is_cmake_config(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "CMakeLists.txt" || n.ends_with(".cmake"))
}

/// Ninja decides what to recompile by comparing input and output mtimes. When a tracked input
/// changes without advancing past the last build timestamp (for example `git checkout`, backup
/// restore, or coarse filesystem ticks), or when inputs are added/removed or CMake scripts change,
/// clean the ABI build directory rather than mutating user source mtimes.
fn needs_clean_rebuild(
    prev: Option<&BTreeMap<String, String>>,
    cur: &BTreeMap<String, String>,
    last_build_ns: Option<i128>,
    mtime_of: impl Fn(&Path) -> Option<i128>,
) -> bool {
    let (Some(prev), Some(built_at)) = (prev, last_build_ns) else { return true };
    if prev.is_empty() || prev.len() != cur.len() { return true; }
    for (path, cur_hash) in cur {
        match prev.get(path) {
            Some(old_hash) if old_hash == cur_hash => {}
            None => return true,
            Some(_) => {
                let p = Path::new(path);
                if is_cmake_config(p) { return true; }
                if !mtime_of(p).is_some_and(|t| t > built_at) { return true; }
            }
        }
    }
    false
}

impl Engine {
    /// Where the libraries of a module are, in a folder for each kind of processor.
    pub fn native_libs(&self, m: &Module) -> PathBuf { self.at(&m.path).join("native/libs") }
    /// What CMake and Ninja, or make, may read of the module itself: everything but what others compile.
    pub fn native_sources(&self, m: &Module) -> Vec<PathBuf> {
        let dir = self.p.root.join(&m.dir); let mut l = vec![];
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let (p, n) = (e.path(), e.file_name().to_string_lossy().into_owned()); if n.starts_with('.') || n == "build" { continue; } if !p.is_dir() { l.push(p); continue; }
            l.extend(list(&p, &|n| !n.ends_with(".kt") && !n.ends_with(".java")).into_iter().filter(|f| { let c: Vec<_> = f.strip_prefix(&dir).unwrap().components().map(|c| c.as_os_str().to_string_lossy()).collect(); !(c[0] == "src" && c.len() > 2 && ["res", "assets", "kotlin", "java"].contains(&&*c[2])) }));
        }
        l.sort(); l
    }
    pub fn native(&self, m: &Module) -> Res {
        let c = m.features.native_code.as_ref().ok_or("no native code")?; let sdk = self.sdk_root()?; let (ndk, tools) = (sdk.join("ndk").join(&c.ndk), sdk.join("cmake").join(&c.cmake_version).join("bin"));
        for (d, what) in [(&ndk, format!("ndk;{}", c.ndk)), (&tools, format!("cmake;{}", c.cmake_version))].into_iter().take(if c.ndk_build.is_some() { 1 } else { 2 }) { if !d.is_dir() { return Err(format!("{} builds native code and needs {}, which is not there. Install it with: sdkmanager \"{what}\"", m.path, d.display())); } }
        let at = self.at(&m.path).join("native"); let out = self.native_libs(m); let known: serde_json::Value = serde_json::from_slice(&std::fs::read(ndk.join("meta/abis.json")).map_err(err(&ndk))?).map_err(|e| format!("{}: {e}", ndk.display()))?;
        let abis: Vec<&String> = known.as_object().into_iter().flatten().filter(|(n, a)| if c.abis.is_empty() { a["default"] == true && a["deprecated"] != true } else { c.abis.contains(n) }).map(|x| x.0).collect();
        if let Some(a) = c.abis.iter().find(|a| !abis.contains(a)) { return Err(format!("{}: the NDK {} does not know the processor {a}", m.path, c.ndk)); }
        // What was read outside the module, as the last build saw it.
        let step = format!("{} native", m.path); let prev = self.rec(&step);
        let files: Vec<PathBuf> = self.native_sources(m).into_iter().chain(prev.iter().flat_map(|r| &r.gives).map(PathBuf::from)).collect::<BTreeSet<_>>().into_iter().collect();
        let kind = if self.debuggable(m) { "Debug" } else { "RelWithDebInfo" }; let prefab = self.prefab(m)?;
        let mut head = vec![format!("{c:?} {abis:?} {kind} {}", self.min_sdk(m)), s(&ndk), s(&tools)]; head.extend(prefab.key.iter().cloned()); if c.ndk_build.is_some() { head.push(ndkbuild::module_path()); }
        // Which libraries are put aside for the Prefab package. The rest of it is of no concern here.
        let aside = self.published_libraries(m); wanted(m)?; if !published(m).is_empty() { head.push(format!("{:?}", published(m).iter().map(|x| (&x.name, &x.library_name, x.header_only)).collect::<Vec<_>>())); }
        let hash_files = |files: &[PathBuf]| -> Res<BTreeMap<String, String>> { let mut map = BTreeMap::new(); for f in files { if f.is_file() { map.insert(s(f), self.hashes.of(f)?.to_hex().to_string()); } } Ok(map) };
        let key = |files: &BTreeMap<String, String>| -> String { let mut k = head.to_vec(); for (p, h) in files { k.push(p.clone()); k.push(h.clone()); } hash(k) };
        let cur_files = hash_files(&files)?; let k = key(&cur_files);
        if prev.as_ref().is_some_and(|r| r.key == k) && out.is_dir() && (published(m).is_empty() || aside.is_dir()) { return Ok(()); }
        let why = if prev.is_some() { "something it reads changed" } else { "first time" }; let prev_files = prev.as_ref().map(|r| &r.files); self.forget(&step)?; let now = std::time::Instant::now();
        // What is not built any more must not stay.
        for d in std::fs::read_dir(&out).into_iter().flatten().flatten() { if !abis.iter().any(|a| d.file_name() == a.as_str()) { remove(&d.path())?; } } if prefab.packages.is_empty() { remove(&at.join("prefab"))?; }
        remove(&aside)?; if !published(m).is_empty() { std::fs::create_dir_all(&aside).map_err(err(&aside))?; }
        let jobs = self.threads.div_ceil(abis.len().max(1)).max(1);
        let mut sums = BTreeMap::new(); if c.ndk_build.is_some() { for f in self.native_sources(m).iter().filter(|f| f.is_file()) { sums.insert(s(f), self.hashes.of(f)?.to_hex().to_string()); } }
        let read = tandoor_android::par_map(&abis, abis.len().max(1), |abi| {
            let (abi_at, abi_out) = (at.join(abi), out.join(abi));
            match &c.ndk_build {
                Some(file) => self.ndk_build(&ndkbuild::Job { m, file, ndk: &ndk, prefab: &prefab, jobs, own: &sums }, abi, &known[abi.as_str()], &abi_at, &abi_out),
                None => {
                    let clean = needs_clean_rebuild(prev_files, &cur_files, abi_build_time(&abi_at, &abi_out), mtime_ns);
                    self.for_one(m, abi, &known[abi.as_str()], kind, &ndk, &tools, jobs, &prefab, &abi_at, &abi_out, clean)
                }
            }.map_err(tandoor_android::Error::new)
        }).map_err(|e| e.to_string())?;
        let own: BTreeSet<PathBuf> = self.native_sources(m).into_iter().collect(); let outside: BTreeSet<PathBuf> = read.into_iter().flatten().filter(|f| !own.contains(f) && !f.starts_with(&sdk) && !f.starts_with(&at) && !f.starts_with(self.store.dir.join("prefab"))).collect();
        let files: Vec<PathBuf> = own.into_iter().chain(outside.iter().cloned()).collect(); let final_files = hash_files(&files)?;
        self.done(&step, crate::engine::Rec { key: key(&final_files), files: final_files, gives: outside.iter().map(|f| s(f)).collect(), ..Default::default() }); self.worked(&step, now, why); Ok(())
    }
    /// Builds for one kind of processor and says what was read.
    #[allow(clippy::too_many_arguments)]
    fn for_one(&self, m: &Module, abi: &str, about: &serde_json::Value, kind: &str, ndk: &Path, tools: &Path, jobs: usize, prefab: &Found, at: &Path, out: &Path, clean: bool) -> Res<Vec<PathBuf>> {
        let c = m.features.native_code.as_ref().unwrap(); let ninja = tools.join("ninja"); let file = plain(&self.p.root.join(&m.dir).join(&c.cmake)); let from = if file.is_dir() { file.as_path() } else { file.parent().unwrap() };
        let api = self.min_sdk(m).max(about["min_os_version"].as_i64().unwrap_or(21)); let mut a: Vec<String> = vec![format!("-H{}", from.display()), "-DCMAKE_SYSTEM_NAME=Android".into(), "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON".into(), format!("-DCMAKE_SYSTEM_VERSION={api}"), format!("-DANDROID_PLATFORM=android-{api}"), format!("-DANDROID_ABI={abi}"), format!("-DCMAKE_ANDROID_ARCH_ABI={abi}"),
            format!("-DANDROID_NDK={}", ndk.display()), format!("-DCMAKE_ANDROID_NDK={}", ndk.display()), format!("-DCMAKE_TOOLCHAIN_FILE={}", ndk.join("build/cmake/android.toolchain.cmake").display()), format!("-DCMAKE_MAKE_PROGRAM={}", ninja.display())];
        for (n, l) in [("C", &c.c_flags), ("CXX", &c.cpp_flags)] { if !l.is_empty() { a.push(format!("-DCMAKE_{n}_FLAGS={}", l.join(" "))); } }
        for n in ["LIBRARY", "RUNTIME"] { a.push(format!("-DCMAKE_{n}_OUTPUT_DIRECTORY={}", out.display())); } a.push(format!("-DCMAKE_BUILD_TYPE={kind}"));
        let stl = c.arguments.iter().rev().find_map(|x| x.strip_prefix("-DANDROID_STL")?.trim_start_matches(":STRING").strip_prefix('=')).unwrap_or("c++_static"); let packages = at.parent().unwrap().join("prefab").join(abi).join("prefab");
        let want = Want { abi, api, stl, ndk: major(&c.ndk) };
        let (made, sum) = self.prefab_files(m, prefab, &want, false, &packages)?; if !made.files.is_empty() { a.push(format!("-DCMAKE_FIND_ROOT_PATH={}", packages.display())); }
        a.extend([format!("-B{}", at.display()), "-GNinja".into()]); a.extend(c.arguments.iter().cloned());
        let run = |program: PathBuf, a: &[String]| -> Res<String> { let o = Command::new(&program).args(a).output().map_err(|e| format!("cannot start {}: {e}", program.display()))?; let said = String::from_utf8_lossy(&o.stdout).into_owned(); if o.status.success() { Ok(said) } else { Err(explain(&made)(format!("{abi}:\n{}{}", said, String::from_utf8_lossy(&o.stderr)))) } };
        // Ninja calls CMake again by itself when one of its files changed; settings changes or stale input timestamps need a fresh start.
        let mark = at.join("tandoor-settings"); let built = at.join("tandoor-built"); let asks = !published(m).is_empty(); let now = format!("{}\n{sum}{}", a.join("\n"), if asks { "\nsays its targets" } else { "" });
        if clean || std::fs::read_to_string(&mark).ok().as_ref() != Some(&now) || !at.join("build.ninja").is_file() { remove(at)?; remove(out)?; if asks { put(&at.join(QUERY), b"")?; } run(tools.join("cmake"), &a)?; std::fs::write(&mark, &now).map_err(err(&mark))?; }
        let d = s(at); let mut b = vec!["-C".to_string(), d.clone(), format!("-j{jobs}")]; b.extend(c.targets.iter().cloned()); run(ninja.clone(), &b)?; std::fs::create_dir_all(out).map_err(err(out))?;
        // The library of a target that is gone or has a new name now. Ninja knows what it once made.
        run(ninja.clone(), &["-C".into(), d.clone(), "-t".into(), "cleandead".into()])?;
        // Shared libraries that ours need go into the app with them.
        let mark = at.join("tandoor-prefab"); let linked = linked(&std::fs::read_to_string(at.join("build.ninja")).map_err(err(at))?, &made.shared, at); let names: Vec<String> = linked.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
        for n in std::fs::read_to_string(&mark).unwrap_or_default().lines().filter(|n| !names.iter().any(|x| x == n)) { remove(&out.join(n))?; }
        for (f, n) in linked.iter().zip(&names) { put(&out.join(n), &std::fs::read(f).map_err(err(f))?)?; } put(&mark, names.join("\n").as_bytes())?;
        if stl == "c++_shared" { let host = std::fs::read_dir(ndk.join("toolchains/llvm/prebuilt")).map_err(err(ndk))?.flatten().next().ok_or("the NDK has no compiler")?.path(); let f = host.join("sysroot/usr/lib").join(about["triple"].as_str().unwrap_or("")).join("libc++_shared.so"); std::fs::copy(&f, out.join("libc++_shared.so")).map_err(err(&f))?; }
        if asks {
            let targets = targets(at)?; let libraries: Vec<String> = wanted(m)?.into_iter().filter(|n| matches!(library_of(&targets, n), Ok(Some(_)))).map(String::from).collect();
            if !libraries.is_empty() { run(ninja.clone(), &[vec!["-C".to_string(), d.clone(), format!("-j{jobs}")], libraries].concat())?; }
            self.publish_libraries(m, &want, |name| library_of(&targets, name))?;
        }
        std::fs::write(&built, b"").map_err(err(&built))?;
        // Headers, and what CMake itself read.
        let mut read: BTreeSet<PathBuf> = run(ninja, &["-C".into(), d, "-t".into(), "deps".into()])?.lines().filter_map(|l| l.strip_prefix("    ")).map(|l| plain(&at.join(l))).collect();
        for l in std::fs::read_to_string(at.join("CMakeFiles/Makefile.cmake")).or_else(|_| std::fs::read_to_string(at.join("build.ninja"))).map_err(err(at))?.lines().filter(|l| l.contains("RERUN_CMAKE")) { read.extend(l.split_whitespace().filter(|w| w.starts_with('/')).map(|w| plain(Path::new(w)))); }
        Ok(read.into_iter().filter(|f| f.is_file()).collect())
    }
}

/// A file with this name makes CMake say what its targets are, in a folder `reply` beside it.
const QUERY: &str = ".cmake/api/v1/query/codemodel-v2";

/// The kind of each target and the file it makes, by its name in CMake. A library may have another name on disk.
fn targets(at: &Path) -> Res<BTreeMap<String, (String, PathBuf)>> {
    let dir = at.join(".cmake/api/v1/reply"); let read = |n: &str| -> Res<serde_json::Value> { let f = dir.join(n); serde_json::from_slice(&std::fs::read(&f).map_err(err(&f))?).map_err(|e| format!("{}: {e}", f.display())) };
    let named = |v: &serde_json::Value| v["jsonFile"].as_str().map(String::from).ok_or_else(|| format!("{}: CMake did not say what its targets are", dir.display()));
    // The last one is the current one.
    let index = list(&dir, &|n| n.starts_with("index-")).pop().ok_or_else(|| format!("{}: CMake did not say what its targets are", dir.display()))?; let index = read(&index.file_name().unwrap().to_string_lossy())?;
    let model = read(&named(index["objects"].as_array().into_iter().flatten().find(|o| o["kind"] == "codemodel").unwrap_or(&serde_json::Value::Null))?)?; let mut all = BTreeMap::new();
    for t in model["configurations"][0]["targets"].as_array().into_iter().flatten() {
        let t = read(&named(t)?)?; let (Some(name), Some(kind), Some(file)) = (t["name"].as_str(), t["type"].as_str(), t["artifacts"][0]["path"].as_str()) else { continue };
        all.insert(name.to_string(), (kind.to_string(), plain(&at.join(file))));
    }
    Ok(all)
}
/// What to publish for a target with this name.
fn library_of(targets: &BTreeMap<String, (String, PathBuf)>, name: &str) -> Res<Option<PathBuf>> {
    match targets.get(name) { None => Ok(None), Some((kind, file)) if matches!(kind.as_str(), "SHARED_LIBRARY" | "STATIC_LIBRARY") => Ok(Some(file.clone())), Some((kind, _)) => Err(format!("the target of that name is of the kind {kind}, and only a shared or static library can be published")) }
}

/// Which of these libraries go into something that Ninja built: `build <outputs>: <rule> <inputs>`, with `$` before a space, a colon and itself.
fn linked<'a>(ninja: &str, libraries: &'a [PathBuf], at: &Path) -> Vec<&'a PathBuf> {
    let mut used = BTreeSet::new();
    for l in ninja.lines().filter_map(|l| l.strip_prefix("build ")) {
        let (mut words, mut word, mut inputs, mut chars) = (vec![], String::new(), None, l.chars());
        while let Some(c) = chars.next() { match c { '$' => word.extend(chars.next()), ':' if inputs.is_none() => { words.push(std::mem::take(&mut word)); inputs = Some(words.len()); } ' ' => words.push(std::mem::take(&mut word)), c => word.push(c) } } words.push(word);
        let Some(n) = inputs else { continue }; if words[..n].iter().any(|o| !o.is_empty() && at.join(o).is_file()) { used.extend(words[n..].iter().map(PathBuf::from)); }
    }
    libraries.iter().filter(|f| used.contains(*f)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    #[test]
    fn only_libraries_of_what_was_built_are_linked() {
        let d = std::env::temp_dir().join(format!("tandoor-cmake-{}", crate::files::unique())); crate::files::write(&d.join("libours.so"), b"x").unwrap();
        let all: Vec<PathBuf> = ["/my store/liba.so", "/s/libb.so", "/s/libc.so"].iter().map(PathBuf::from).collect();
        let ninja = "rule X\nbuild libours.so: LINK a.o | /my$ store/liba.so || order\n  LINK_LIBRARIES = /s/libc.so\nbuild libnot.so: LINK b.o | /s/libb.so\n";
        assert_eq!(linked(ninja, &all, &d), [&all[0]]); remove(&d).unwrap();
    }

    #[test]
    fn clean_rebuild_triggers_on_stale_or_regressed_timestamps_and_structural_changes() {
        let base = map(&[("/p/CMakeLists.txt", "h0"), ("/p/a.cpp", "h1"), ("/p/a.h", "h2")]);
        let built = 1_000_000_000_000i128;

        // First build, missing build timestamp, or pre-upgrade empty file map must rebuild cleanly.
        assert!(needs_clean_rebuild(None, &base, Some(built), |_| Some(built + 1)));
        assert!(needs_clean_rebuild(Some(&BTreeMap::new()), &base, Some(built), |_| Some(built + 1)));
        assert!(needs_clean_rebuild(Some(&base), &base, None, |_| Some(built + 1)));

        // Normal forward-mtime edit to a C++ source or header can run Ninja incrementally.
        let edited_cpp = map(&[("/p/CMakeLists.txt", "h0"), ("/p/a.cpp", "h1-new"), ("/p/a.h", "h2")]);
        assert!(!needs_clean_rebuild(Some(&base), &edited_cpp, Some(built), |p| {
            Some(if p == Path::new("/p/a.cpp") { built + 1_000_000 } else { built - 10_000_000_000 })
        }));

        // Replacing a C++ source or header with different content and older or equal mtime forces clean rebuild.
        assert!(needs_clean_rebuild(Some(&base), &edited_cpp, Some(built), |_| Some(built - 60_000_000_000)));
        assert!(needs_clean_rebuild(Some(&base), &edited_cpp, Some(built), |_| Some(built)));
        let edited_hdr = map(&[("/p/CMakeLists.txt", "h0"), ("/p/a.cpp", "h1"), ("/p/a.h", "h2-new")]);
        assert!(needs_clean_rebuild(Some(&base), &edited_hdr, Some(built), |_| Some(built - 1)));
        assert!(needs_clean_rebuild(Some(&base), &edited_hdr, Some(built), |_| None));

        // CMakeLists.txt / *.cmake edits, added files, and deleted files always rebuild cleanly.
        let edited_cmake = map(&[("/p/CMakeLists.txt", "h0-new"), ("/p/a.cpp", "h1"), ("/p/a.h", "h2")]);
        assert!(needs_clean_rebuild(Some(&base), &edited_cmake, Some(built), |_| Some(built + 5_000_000_000)));
        let added = map(&[("/p/CMakeLists.txt", "h0"), ("/p/a.cpp", "h1"), ("/p/a.h", "h2"), ("/p/b.cpp", "h3")]);
        assert!(needs_clean_rebuild(Some(&base), &added, Some(built), |_| Some(built + 5_000_000_000)));
        let removed = map(&[("/p/CMakeLists.txt", "h0"), ("/p/a.cpp", "h1")]);
        assert!(needs_clean_rebuild(Some(&base), &removed, Some(built), |_| Some(built + 5_000_000_000)));
    }

    #[test]
    fn abi_build_time_requires_outputs_and_marker_and_tracks_latest_artifact() {
        let dir = std::env::temp_dir().join(format!("tandoor-cmake-stamp-{}", crate::files::unique()));
        let at = dir.join("at");
        let out = dir.join("out");
        std::fs::create_dir_all(&at).unwrap();
        assert_eq!(abi_build_time(&at, &out), None);
        std::fs::create_dir_all(&out).unwrap();
        assert_eq!(abi_build_time(&at, &out), None);
        let built = at.join("tandoor-built");
        std::fs::write(&built, b"").unwrap();
        let t_built = mtime_ns(&built).unwrap();
        assert_eq!(abi_build_time(&at, &out), Some(t_built));
        let so = out.join("libdemo.so");
        std::fs::write(&so, b"elf").unwrap();
        let t_so = mtime_ns(&so).unwrap();
        assert_eq!(abi_build_time(&at, &out), Some(t_built.max(t_so)));
        remove(&dir).unwrap();
    }
}
