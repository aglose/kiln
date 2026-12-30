//! `tandoor key`: one hash for everything that a finished APK or bundle is made from, without building it.
//!
//! Two states of a project with the same key build the same file. So the key may change too often, but never too seldom:
//! whatever cannot be judged gives no key, with the reason, and then the only answer is to build. See `engine/CACHE.md`.
//! `tests/build_key.py` checks both directions, and that a build reads nothing which the key leaves out.
use crate::{
    engine::{s, Engine, Res},
    files::{self, plain, Store},
    lock,
    release::self_contained,
    server::Out,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};
use tandoor_android::{par_map, sign};
use tandoor_xdl::{
    outside::{Source, SourceKind},
    project::{ConstantValue, Evaluated, KeepRules, Module, ModuleKind, Sources, FILE},
};

/// Changes when the same parts would have to mean something else.
const FORMAT: &str = "tandoor-key-1";
/// Settings of a module that say how it is tested, checked, published or signed, and not what it contains. Who signs is a
/// part of its own, and must not show in a hash of values that somebody could guess.
const NOT_BUILT: [&str; 8] = ["testDependencies", "testing", "lint", "ktlint", "detekt", "publishing", "signing", "debugKeystore"];
/// The same of the project: where libraries are downloaded from (the lock has their checksums), and what is said per module.
const NOT_OF_ALL: [&str; 3] = ["repositories", "modules", "defaultVariant"];
/// Lists of `tandoor.lock` that only tests on a device or on this computer read.
const OF_TESTS: [&str; 2] = ["helpers", "paparazzi"];
/// What Java, and with native code the C compiler and its tools, take from the environment.
const FOR_JAVA: [&str; 7] = ["TANDOOR_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS", "LC_ALL", "LC_CTYPE", "LANG"];
const FOR_NATIVE: [&str; 13] = ["NDK_MODULE_PATH", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "ASMFLAGS", "LDFLAGS", "CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH",
    "LIBRARY_PATH", "CMAKE_PREFIX_PATH", "CMAKE_BUILD_TYPE", "SOURCE_DATE_EPOCH"];
/// Words of a CMake file or a makefile that run a program, load something or read the machine. Nobody can tell from outside
/// what the result depends on.
const UNKNOWABLE: [&str; 13] = ["execute_process", "exec_program", "add_custom_command", "add_custom_target", "externalproject", "fetchcontent", "find_program",
    "$env{", "file(download", "string(timestamp", "$(shell", "import-module", "cmake_host_system_information"];

/// Where the compilers look in the folder that they are started in, which is the project's: parts of Kotlin that it has in its own
/// jar, settings of the JVM, flags of IntelliJ, and Ninja's file. Nobody has them there. If somebody does, they count.
const LOOKED_FOR: [&str; 9] = ["kotlin-scripting-compiler.jar", "kotlin-scripting-compiler-impl.jar", "kotlin-scripting-common.jar", "kotlin-scripting-jvm.jar",
    "<no_path>", ".hotspotrc", ".hotspot_compiler", "some/non/existent/path/early-access-registry.txt", "build.ninja"];

#[derive(Default)]
struct Asked { module: Option<String>, variant: Option<String>, commit: Option<String>, bundle: bool, unsigned: bool, json: bool, files: bool, ignore_commit: bool }

fn options(args: &[String]) -> Res<Asked> {
    let mut o = Asked::default();
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--module" | "--variant" | "--commit" => {
                let v = args.next().filter(|v| !v.is_empty() && !v.starts_with('-')).ok_or_else(|| format!("{a} needs a value"))?;
                let to = match a.as_str() { "--module" => &mut o.module, "--variant" => &mut o.variant, _ => &mut o.commit };
                if to.replace(v.clone()).is_some() { return Err(format!("pass {a} once")); }
            }
            "--bundle" => o.bundle = true,
            "--unsigned" => o.unsigned = true,
            "--json" => o.json = true,
            "--files" => o.files = true,
            "--ignore-commit" => o.ignore_commit = true,
            // Taken so that a command line can be the one of the build. A key never asks the network or writes the lock.
            "--locked" | "--offline" | "--once" => {}
            flag if flag.starts_with('-') => return Err(format!("unsupported option for key: {flag}")),
            name => if o.module.replace(name.into()).is_some() { return Err("tandoor key is about one module".into()); },
        }
    }
    Ok(o)
}

pub fn run(root: &Path, args: &[String], out: &Out) -> Res {
    let o = options(args)?;
    let there = o.commit.as_ref().map(|c| Checkout::of(root, c)).transpose();
    let mut found = there.as_ref().map_err(String::clone).and_then(|there| {
        let (at, links) = there.as_ref().map_or((root, &[][..]), |t| (&*t.root, &t.submodules));
        let (mut found, failed) = match find(at, root, links, &o) { Ok(f) => (f, None), Err(e) => (Found::default(), Some(e)) };
        // Messages name files of this machine, and a key may be printed where others read it.
        let places = [(Some(at.to_path_buf()), "the project"), (found.sdk.clone(), "the Android SDK"), (std::env::var_os("HOME").map(PathBuf::from), "~")];
        found.unknown = found.unknown.iter().map(|w| without(w, &places)).collect();
        failed.map_or(Ok(found), |e| Err(without(&e, &places)))
    }).or_else(|e| if o.json { Ok(Found { unknown: BTreeSet::from([e]), ..Default::default() }) } else { Err(e) })?;
    let key = found.unknown.is_empty().then(|| {
        hash([FORMAT.to_string()].into_iter().chain(found.parts.iter().flat_map(|(n, p)| [n.clone(), p.hash.clone()])))
    });
    if o.json {
        if found.module.is_empty() { found.module = o.module.clone().unwrap_or_default(); found.variant = o.variant.clone().unwrap_or_default(); }
        let mut v = json!({
            "ok": key.is_some(), "key": key, "module": found.module, "variant": found.variant, "artifact": if o.bundle { "bundle" } else { "apk" },
            "signed": found.signed, "unknown": found.unknown, "ignored": found.ignored, "values": found.values,
            "parts": found.parts.iter().map(|(n, p)| { let mut v = json!({ "name": n, "hash": p.hash }); if p.files > 0 { v["files"] = p.files.into(); } v }).collect::<Vec<_>>(),
        });
        if o.files { v["files"] = json!(found.files); v["model"] = json!(found.model); }
        out('o', &format!("{v:#}"));
        return if key.is_some() { Ok(()) } else { Err(String::new()) };
    }
    if o.files { for f in found.model.iter().chain(&found.files) { out('o', f); } return Ok(()); }
    match key {
        Some(k) => { out('o', &k); Ok(()) }
        None => Err(format!("there is no key for {} {}, so build it:\n{}", found.module, found.variant, found.unknown.iter().map(|w| format!("  {w}")).collect::<Vec<_>>().join("\n"))),
    }
}

/// A message without the folders of this machine.
fn without(text: &str, places: &[(Option<PathBuf>, &str)]) -> String {
    places.iter().filter_map(|(p, name)| Some((p.as_ref().filter(|p| p.components().count() > 1)?, name))).fold(text.to_string(), |w, (p, name)| {
        let inside = if *name == "the project" { String::new() } else { format!("{name}/") };
        w.replace(&format!("{}/", p.display()), &inside).replace(&s(p), name)
    })
}

fn hash(parts: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts { h.update(&(p.as_ref().len() as u64).to_le_bytes()); h.update(p.as_ref()); }
    h.finalize().to_hex().to_string()
}

/// A commit as a new checkout would have it, in a folder that goes away with this value.
struct Checkout { temp: PathBuf, root: PathBuf, submodules: Vec<PathBuf> }
impl Drop for Checkout { fn drop(&mut self) { let _ = files::remove(&self.temp); } }
impl Checkout {
    fn of(root: &Path, commit: &str) -> Res<Checkout> {
        let git = |args: &[&str], env: &[(&str, &Path)]| -> Res<Vec<u8>> {
            let o = Command::new("git").current_dir(root).args(["-c", "core.sparseCheckout=false", "-c", "core.fsmonitor=false"]).args(args).envs(env.iter().copied())
                .stdin(Stdio::null()).output().map_err(|e| format!("cannot start git: {e}"))?;
            if o.status.success() { Ok(o.stdout) } else { Err(format!("git {} failed for --commit {commit}: {}", args[0], String::from_utf8_lossy(&o.stderr).lines().take(3).collect::<Vec<_>>().join("\n"))) }
        };
        let text = |b: Vec<u8>| String::from_utf8(b).map(|t| t.trim_end_matches('\n').to_string()).map_err(|_| "git gave a path that is not UTF-8".to_string());
        let sha = text(git(&["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{commit}^{{commit}}")], &[])
            .map_err(|_| format!("this checkout does not have the commit {commit}. A shallow one has to fetch it first"))?)?;
        let prefix = text(git(&["rev-parse", "--show-prefix"], &[])?)?;
        let git_dir = PathBuf::from(text(git(&["rev-parse", "--absolute-git-dir"], &[])?)?);
        let temp = std::env::temp_dir().canonicalize().map_err(|e| e.to_string())?.join(format!("tandoor-key-{}", files::unique()));
        fs::DirBuilder::new().mode(0o700).create(&temp).map_err(files::err(&temp))?;
        // From here on the folder is removed whatever happens.
        let mut c = Checkout { root: temp.join("tree").join(&prefix), submodules: vec![], temp };
        let tree = c.temp.join("tree");
        fs::create_dir(&tree).map_err(files::err(&tree))?;
        git(&["read-tree", "--reset", "-u", &sha], &[("GIT_DIR", &git_dir), ("GIT_WORK_TREE", &tree), ("GIT_INDEX_FILE", &c.temp.join("index"))])?;
        for entry in git(&["ls-tree", "-r", "-z", "--full-tree", &sha], &[])?.split(|b| *b == 0).filter(|e| e.starts_with(b"160000 ")) {
            let entry = String::from_utf8_lossy(entry);
            if let Some((_, path)) = entry.split_once('\t') { c.submodules.push(tree.join(path)); }
        }
        if !c.root.join(FILE).is_file() { return Err(format!("the commit {commit} has no {FILE} here")); }
        // What a build of this commit writes down about itself.
        if prefix.is_empty() { files::write(&tree.join(".git/HEAD"), format!("{sha}\n").as_bytes())?; }
        // Nobody commits this file. A build of the other commit on this machine would get the same one.
        let (mine, theirs) = (root.join("local.properties"), c.root.join("local.properties"));
        if mine.is_file() && !theirs.exists() { fs::copy(&mine, &theirs).map_err(files::err(&mine))?; }
        Ok(c)
    }
}

struct Part { hash: String, files: usize }
#[derive(Default)]
struct Found {
    module: String,
    variant: String,
    parts: BTreeMap<String, Part>,
    /// Why there is no key.
    unknown: BTreeSet<String>,
    /// What was left out because the command says so.
    ignored: Vec<&'static str>,
    /// `debug`, `unsigned` or `own`: a file with somebody's own signature should not lie around in caches.
    signed: &'static str,
    /// Names of the properties and variables that the model asks for.
    values: Vec<String>,
    /// The files whose bytes count, and those of the model, of which only what they say about this build counts.
    files: BTreeSet<String>,
    model: BTreeSet<String>,
    sdk: Option<PathBuf>,
}

/// The files of a build, by the part of the key they belong to.
struct Inputs<'a> { root: &'a Path, submodules: &'a [PathBuf], parts: BTreeMap<String, BTreeSet<PathBuf>>,
    /// What else belongs to a part, such as the order of its files.
    said: BTreeMap<String, Vec<String>>, also: BTreeSet<PathBuf>, unknown: BTreeSet<String> }
impl Inputs<'_> {
    fn name(&self, p: &Path) -> String { files::below(p, self.root) }
    fn refuse(&mut self, why: String) { self.unknown.insert(why); }
    /// A file, or a folder with all that is in it. What is not there is no input, but `must` says that the build needs it.
    fn add(&mut self, part: &str, p: &Path, must: Option<&str>) {
        let p = plain(p);
        if !p.starts_with(self.root) { return self.refuse(format!("{part} reads something outside the project")); }
        if p == self.root { return self.refuse(format!("{part} reads the whole project")); }
        if self.submodules.iter().any(|d| d.starts_with(&p) || p.starts_with(d)) { return self.refuse(format!("{} is or has a submodule, whose files a commit does not have", self.name(&p))); }
        if fs::symlink_metadata(&p).is_err() {
            if let Some(what) = must { self.refuse(format!("{part}: {what} {} is not there", self.name(&p))); }
            return;
        }
        // A link among the folders above, too, may lead elsewhere.
        match p.parent().map(Path::canonicalize) { Some(Ok(d)) if d.starts_with(self.root) => {} _ => return self.refuse(format!("{} is behind a link that leads out of the project", self.name(&p))) }
        self.walk(part, &p, &mut vec![]);
    }
    fn walk(&mut self, part: &str, p: &Path, above: &mut Vec<PathBuf>) {
        let Ok(mut m) = fs::symlink_metadata(p) else { return self.refuse(format!("{} cannot be read", self.name(p))) };
        if m.is_symlink() {
            let Ok(to) = p.canonicalize() else { return self.refuse(format!("the link {} leads nowhere", self.name(p))) };
            if !to.starts_with(self.root) || self.submodules.iter().any(|d| to.starts_with(d)) { return self.refuse(format!("the link {} leads out of the project", self.name(p))); }
            let Ok(there) = fs::metadata(p) else { return self.refuse(format!("{} cannot be read", self.name(p))) };
            m = there;
            if m.is_file() { self.also.insert(to); }
        }
        if m.is_file() { self.parts.entry(part.into()).or_default().insert(p.into()); return; }
        if !m.is_dir() { return self.refuse(format!("{} is neither a file nor a folder", self.name(p))); }
        let Ok(me) = p.canonicalize() else { return self.refuse(format!("{} cannot be read", self.name(p))) };
        if above.contains(&me) { return self.refuse(format!("the link {} leads back to a folder above it", self.name(p))); }
        above.push(me);
        match fs::read_dir(p).and_then(|d| d.map(|e| e.map(|e| e.path())).collect::<Result<Vec<_>, _>>()) {
            // Git's own files in the folder of a submodule say where it was cloned to.
            Ok(l) => for e in l { if !e.ends_with(".git") { self.walk(part, &e, above); } },
            Err(_) => self.refuse(format!("{} cannot be read", self.name(p))),
        }
        above.pop();
    }
    /// Paths among the options of a compiler or a code generator. What they name is read, or at least may be.
    fn named(&mut self, part: &str, base: &Path, option: &str) {
        for word in option.split(|c: char| matches!(c, '=' | ',' | ';' | ':' | '"' | '\'') || c.is_whitespace()).filter(|w| w.contains('/') || w.contains('.')) {
            let Some(p) = [base, self.root].iter().map(|d| plain(&d.join(word))).find(|p| p.exists()) else { continue };
            if p != plain(base) { self.add(part, &p, None); }
        }
    }
}

/// `root` has the files, and `built` is where a build of them would run: another folder if they are those of a commit.
fn find(root: &Path, built: &Path, submodules: &[PathBuf], o: &Asked) -> Res<Found> {
    let root = &root.canonicalize().map_err(files::err(root))?;
    let (mut p, l) = (crate::load(root)?, crate::read_lock(root)?.ok_or_else(|| format!("there is no {}: run `tandoor lock`", lock::FILE))?);
    crate::with_referenced_fixtures(&mut p);
    crate::moving::check(root, &l)?;
    let how = crate::How { variant: o.variant.clone(), bundle: o.bundle, ..Default::default() };
    let (app, v) = crate::choose(&p, o.module.as_deref(), &how)?;
    let mut found = Found { module: app.clone(), variant: v.name.clone(), ..Default::default() };
    if p.module(&app).is_none_or(|m| m.kind != ModuleKind::AndroidApplication) { return Err(format!("{app} is not an application, and only an APK or a bundle has a key so far")); }
    if let Some(why) = l.stale(&p) { found.unknown.insert(format!("{} does not fit the build files, so a build would change it: {why}", lock::FILE)); }
    if !l.apps().contains(&(app.clone(), v.name.clone())) { found.unknown.insert(format!("{} does not know {app} {}", lock::FILE, v.name)); }
    if let Err(e) = crate::moving::warnings(&p, &l, &v.name) { found.unknown.insert(e); }
    if !found.unknown.is_empty() { return Ok(found); }
    // The outputs of builds are of no concern here, so the engine gets a folder that does not exist.
    let nowhere = std::env::temp_dir().join(format!("tandoor-no-outputs-{}", files::unique()));
    let mut e = Engine::open_in(p, l, v, &app, Arc::new(Store::open()), nowhere)?;
    e.leave_unsigned = o.unsigned;
    let e = &e;
    let app = e.module(&app)?;
    let (all, packs) = modules(e, app, o.bundle)?;
    let mut i = Inputs { root, submodules, parts: BTreeMap::new(), said: BTreeMap::new(), also: BTreeSet::new(), unknown: BTreeSet::new() };

    let mut set = |name: &str, h: String| { found.parts.insert(name.into(), Part { hash: h, files: 0 }); };
    set("what is built", hash([&*app.path, &e.v.name, if o.bundle { "bundle" } else { "apk" }]));
    set("system", hash([std::env::consts::OS, std::env::consts::ARCH]));
    set("libraries and tools", libraries(e, app, &all, o.bundle, &mut i)?);
    let described: Vec<&Module> = all.iter().chain(&packs).copied().collect();
    for (name, text) in settings(e, root, &described, &mut found.values)? { set(&name, text); }
    let native = all.iter().any(|m| m.features.native_code.is_some());
    let environment = FOR_JAVA.iter().chain(FOR_NATIVE.iter().filter(|_| native));
    set("environment of the tools", hash(environment.flat_map(|n| [n.to_string(), std::env::var_os(n).map_or("-".into(), |v| format!("={}", v.to_string_lossy()))])));
    // The debug information of C and C++ has the folders of the sources and headers in it. It is stripped, but not the build ID,
    // which is a hash of all that.
    if native {
        let built = built.canonicalize().map_err(files::err(built))?;
        set("folders, which native code notes", hash([s(&built), s(&crate::engine::out_dir(&built)), s(&e.sdk_root()?)]));
    }
    // Android's build notes the commit in every application that is not for debugging, and Crashlytics in its resources.
    if !e.debuggable(app) {
        if o.ignore_commit { found.ignored.push("the commit that the application says it was made from"); }
        else { set("commit noted in the application", hash([e.version_control()])); }
    }
    for m in &all { sources(e, app, m, &mut i); }
    for m in &packs { let part = format!("{} assets", m.path); i.add(&part, &e.pack_folder(m), None); }
    for f in LOOKED_FOR { i.add("what compilers look for in the project's folder", &root.join(f), None); }
    let signing = signing(e, app, &mut i);
    found.signed = match e.unsigned(app) {
        true => "unsigned",
        false => match e.key(app) { Ok(None) => "debug", Ok(Some((_, p, a, k))) if [&*p, &*k] == [sign::DEBUG_PASSWORD; 2] && a == sign::DEBUG_ALIAS => "debug", _ => "own" },
    };
    let (tools, versions) = tools(e, app, &all, &mut i);
    set("signing key", signing);
    for (name, text) in versions { set(&name, text); }

    // Files are read last and together: libraries of the SDK are large, and sources are many.
    let work: Vec<(&String, &PathBuf)> = i.parts.iter().chain(&tools).flat_map(|(n, l)| l.iter().map(move |p| (n, p))).collect();
    let sums = par_map(&work, e.threads.max(4), |(_, p)| e.hashes.of(p).map_err(tandoor_android::Error::new));
    let sums = sums.map_err(|e| e.to_string())?;
    let mut texts: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for ((name, p), h) in work.iter().zip(sums) {
        let inside = p.strip_prefix(root).ok();
        if let Some(f) = inside { found.files.insert(s(f)); }
        // Of a tool the name is enough: where it is installed changes nothing.
        texts.entry(name).or_default().extend([inside.map_or_else(|| p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()), s), h.to_hex().to_string()]);
    }
    for (name, t) in texts { let said = i.said.remove(name).unwrap_or_default(); found.parts.insert(name.into(), Part { hash: hash(t.iter().chain(&said)), files: t.len() / 2 }); }
    for (name, said) in std::mem::take(&mut i.said) { found.parts.insert(name, Part { hash: hash(said), files: 0 }); }
    found.files.extend(i.also.iter().map(|p| i.name(p)));
    found.model = ["tandoor.lock", FILE, tandoor_xdl::catalog::FILE, "gradle.properties", "local.properties"].map(String::from).into_iter()
        .chain(e.p.modules.iter().map(|m| m.file.clone())).chain(all.iter().map(|m| Path::new(&m.dir).join("local.properties").to_string_lossy().into_owned())).filter(|f| root.join(f).is_file()).collect();
    found.sdk = e.sdk_root().ok();
    found.unknown.extend(i.unknown);
    Ok(found)
}

/// The modules that get into the application or make code for it, as `Engine::build` finds them, and its asset packs.
fn modules<'e>(e: &'e Engine, app: &'e Module, bundle: bool) -> Res<(Vec<&'e Module>, Vec<&'e Module>)> {
    e.check_features(app, bundle)?;
    let features = e.features(app)?;
    let mut roots = e.parts(app)?.0;
    for f in &features { roots.extend(e.parts(f)?.0); }
    roots.push(app);
    roots.extend(&features);
    // Some lists name a module that no class path has, such as one with nothing but a manifest.
    for m in roots.clone() { for n in ["manifests", "runtime"].iter().flat_map(|k| e.libs(k, m)).filter(|n| n.starts_with(':')) { roots.push(e.module(n)?); } }
    let packs = if bundle { e.packs(app)?.into_iter().map(|p| p.0).collect() } else { vec![] };
    let mut seen = BTreeSet::new();
    Ok((e.needed(&roots)?.into_iter().filter(|m| seen.insert(&m.path)).collect(), packs))
}

/// The class paths of these modules in their order, the tools, and the checksum of every file among them.
fn libraries(e: &Engine, app: &Module, all: &[&Module], bundle: bool, i: &mut Inputs) -> Res<String> {
    let mut lists: Vec<(String, Vec<&String>)> = vec![];
    let plugins: BTreeSet<String> = all.iter().flat_map(|m| &m.features.compiler_plugins).filter_map(|p| p.dep.as_ref()).map(lock::compiler_plugin).collect();
    for (name, list) in &e.lock.lists {
        let mut words = name.split(' ');
        let (kind, of, variant) = (words.next().unwrap_or(""), words.next().unwrap_or(""), words.next().unwrap_or(""));
        let used = if kind == "tool" { !lock::for_sources(of) && (!of.starts_with(lock::COMPILER_PLUGIN) || plugins.contains(of)) && of != "paparazzi" }
            else { !OF_TESTS.contains(&kind) && (kind != "dependencies" || bundle) && all.iter().any(|m| m.path == of && (variant.is_empty() || e.variant(m).name == variant)) };
        if used { lists.push((name.clone(), if kind == "tool" { e.lock.parts(of).collect() } else { list.iter().collect() })); }
    }
    let mut k: Vec<String> = vec![];
    let mut names: BTreeSet<&String> = BTreeSet::new();
    for (name, list) in &lists { k.push(name.clone()); k.push(list.len().to_string()); k.extend(list.iter().map(|x| x.to_string())); names.extend(list); }
    for n in names {
        if let Some(f) = n.strip_prefix("./") { i.add("libraries in the project", &e.p.root.join(f), Some("the library")); continue; }
        for x in e.lock.libraries.get(n).into_iter().flatten() { k.extend([n.clone(), x.file.clone(), x.sum.clone()]); if bundle { k.push(x.from.clone()); } }
    }
    // An index of licenses may have definitions of the project in it, and its list says in which folder.
    for rows in lists.iter().filter(|l| l.0.starts_with("aboutlibraries ")) { for d in rows.1.iter().filter_map(|r| r.strip_prefix("D ")) { i.add(&format!("{} license definitions", app.path), &e.p.root.join(d), None); } }
    Ok(hash(k))
}

/// What the build files say about these modules, without comments, order of the file or what other variants do, and the
/// values they take from properties and the environment. Those stand in one hash together, because each alone may be easy to guess.
fn settings(e: &Engine, root: &Path, all: &[&Module], names: &mut Vec<String>) -> Res<Vec<(String, String)>> {
    let read = crate::edit::all(Sources::read(root))?;
    let shown = Evaluated::new(&read);
    let (mut out, mut asked) = (vec![], BTreeMap::new());
    let first = |path: &str| path.split(['.', '[']).next().unwrap_or("").to_string();
    let mut text = |path: String, value: String, k: &mut Vec<String>| {
        for (kind, end) in [(SourceKind::LocalProperty, ".localProperty"), (SourceKind::Property, ".property"), (SourceKind::Environment, ".env")] {
            if path.ends_with(end) { if let Ok(name) = serde_json::from_str::<String>(&value) { asked.insert(name, kind); } }
        }
        let value = match value.strip_prefix(":libs.versions.") { Some(n) => read.catalog.version(n)?.to_string(), None => value };
        k.extend([path, value]);
        Ok::<(), String>(())
    };
    let p = &e.p;
    let mut k = vec![format!("{:?} {:?} {:?} {:?} {:?}", p.kotlin_version, p.ksp_version, p.android_plugin, p.android_builder, p.android_build_tools)];
    for v in shown.shown_project().into_iter().filter(|v| !NOT_OF_ALL.contains(&first(&v.path).as_str())) { text(v.path, v.value, &mut k)?; }
    out.push(("settings of the project".to_string(), hash(k)));
    for m in all {
        let Some(n) = read.modules.iter().position(|x| x.dir == m.dir) else { return Err(format!("{} has no build file", m.path)) };
        let v = e.variant(m);
        let sets: BTreeSet<String> = e.sets(m).into_iter().collect();
        // A build type may stand on others, and only these count.
        let types: Vec<(String, String)> = shown.shown(n).into_iter().filter_map(|v| Some((v.path.strip_prefix("buildTypes[\"")?.strip_suffix("\"].like")?.to_string(), v.value.trim_start_matches(':').to_string()))).collect();
        let mut chosen = BTreeSet::from([v.build_type.clone()]);
        while let Some((_, more)) = types.iter().find(|(t, more)| chosen.contains(t) && !chosen.contains(more)) { chosen.insert(more.clone()); }
        let other = |path: &str| [("buildTypes", &chosen), ("sources", &sets), ("flavors", &v.flavors.iter().cloned().collect())].iter()
            .any(|(of, wanted)| path.strip_prefix(of).and_then(|r| r.strip_prefix("[\"")).and_then(|r| r.split_once("\"]")).is_some_and(|(name, _)| !wanted.contains(name)));
        let mut k = vec![m.dir.clone(), v.name.clone(), format!("{:?}", v.flavors), format!("{sets:?}")];
        // Test fixtures that an application uses are a module of their own, with the build file of the one they belong to.
        for v in shown.shown(n).into_iter().filter(|v| (m.is_synthetic() || !NOT_BUILT.contains(&first(&v.path).as_str())) && !other(&v.path)) { text(v.path, v.value, &mut k)?; }
        out.push((format!("{} settings", m.path), hash(k)));
    }
    let mut k = vec![];
    for (name, kind) in asked {
        let what = match kind { SourceKind::LocalProperty => "local.properties", SourceKind::Property => "property", SourceKind::Environment => "environment" };
        k.extend([what.to_string(), name.clone(), p.outside.look_up(&Source { kind, name: name.clone(), otherwise: None, at: String::new() }).map_or("-".into(), |v| format!("={v}"))]);
        names.push(format!("{name} ({what})"));
    }
    for (name, value) in p.outside.properties_of("android.") { k.extend([name.to_string(), value.to_string()]); }
    out.push(("properties and environment that the build files read".into(), hash(k)));
    Ok(out)
}

/// Every file of the project that the steps of one module may read.
fn sources(e: &Engine, app: &Module, m: &Module, i: &mut Inputs) {
    let dir = plain(&e.p.root.join(&m.dir));
    let part = |what: &str| format!("{} {what}", m.path);
    let v = e.variant(m);
    // Whole source sets, whatever kinds of folders the steps look for in them, one part for each kind.
    let sets = e.sets(m);
    for set in &sets {
        let at = dir.join("src").join(set);
        let Ok(l) = fs::read_dir(&at) else { continue };
        if fs::symlink_metadata(&at).is_ok_and(|m| m.is_symlink()) { i.add(&part(&format!("src/{set}")), &at, None); continue; }
        for x in l.flatten() { i.add(&part(&format!("src/{set}/{}", x.file_name().to_string_lossy())), &x.path(), None); }
    }
    for (_, folders) in m.sources.iter().filter(|x| sets.contains(&x.0)) { for (_, d) in folders { i.add(&part(d), &dir.join(d), None); } }
    // Two files that Android's steps look for in `src/main` even if the module has other source sets, as in Kotlin Multiplatform.
    if m.android.is_some() { for f in ["AndroidManifest.xml", "baseline-prof.txt"] { i.add(&part(&format!("src/main/{f}")), &dir.join("src/main").join(f), None); } }
    if m.is_synthetic() { return; }
    let f = &m.features;
    if let Some(d) = f.compose_resources.as_ref().and_then(|c| c.source_directory.as_ref()) { i.add(&part(d), &dir.join(d), None); }
    if let Some(d) = f.room.as_ref().and_then(|r| r.schema_directory.as_ref()) { i.add(&part(d), &dir.join(d), None); }
    for x in f.compose.iter().flat_map(|c| &c.stability_files) { i.add(x, &e.p.root.join(x), Some("the stability configuration")); }
    for x in f.compiler_plugins.iter().filter(|x| !x.tests_only) {
        if let Some(jar) = &x.jar { i.add(&part(jar), &dir.join(jar), Some("the compiler plugin")); }
        for o in &x.options { i.named(&part("compiler options"), &dir, o); }
    }
    let kapt = m.kotlin.kapt.iter().flat_map(|k| k.arguments.values().chain(k.javac_options.values()));
    let metro = f.metro.iter().flat_map(|x| &x.options).map(|o| &o.1);
    for o in m.kotlin.arguments.iter().chain(m.processor_options.iter().map(|o| &o.1)).chain(kapt).chain(metro) { i.named(&part("compiler options"), &dir, o); }
    for x in crate::steps::active(m) {
        let name = part(&format!("step {}", x.name));
        i.add(&name, &dir.join(&x.tool), Some("the tool"));
        for f in &x.inputs { i.add(&name, &dir.join(f), Some("the input")); }
    }
    for x in crate::prefab::published(m) { if let Some(h) = &x.headers { i.add(&part(h), &dir.join(h), Some("the folder")); } }
    if let Some(a) = &m.android {
        let selected = a.flavors.iter().filter(|x| v.flavors.contains(&x.name)).flat_map(|x| &x.build_config).chain(a.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.build_config));
        for x in a.build_config.iter().flatten().chain(selected) {
            if matches!(x.value, ConstantValue::Git(_)) { i.refuse(format!("{}: BuildConfig.{} comes from git, and each checkout may have another answer", m.path, x.name)); }
        }
        for (name, rule) in a.generated_assets_for(&v) {
            match crate::package::asset_sources(&e.p, m, rule) {
                // Their order is the order of the names in BuildConfig, and may come from a property.
                Ok(l) => { let name = part(&format!("generated assets {name}")); for f in l { let shown = i.name(&f); i.said.entry(name.clone()).or_default().push(shown); i.add(&name, &f, Some("the source")); } }
                Err(why) => i.refuse(why),
            }
        }
        if f.google_services.is_some() { if let Some(x) = m.google_services_file(&e.p.root, &v) { i.add(&part("google-services.json"), &x, None); } }
        // Without R8 nobody reads the rules.
        if e.minified(app).unwrap_or(true) {
            let own = a.rules_for(&v).filter(|_| m.path == app.path || m.is_feature()).filter_map(|k| if let KeepRules::File(f) = k { Some(f) } else { None });
            for x in own.chain(a.consumer_rules_for(&v)) { i.add(&part(x), &dir.join(x), Some("the file with keep rules")); rules(&dir.join(x), i); }
            for d in e.folders(m, "keepRules") { for x in files::list(&d, &|_| true) { rules(&x, i); } }
        }
    }
    if f.native_code.is_some() { native(e, m, &dir, i); }
}

/// Rules can include other files or take names from them. Those that only write a report change nothing.
fn rules(f: &Path, i: &mut Inputs) {
    let Ok(text) = fs::read_to_string(f) else { return };
    let said: String = text.lines().filter(|l| !["-print", "-whyareyoukeeping", "-dump"].iter().any(|w| l.trim_start().starts_with(w))).flat_map(|l| [l, "\n"]).collect();
    if !self_contained(&said) { i.refuse(format!("the keep rules in {} name another file", i.name(f))); }
}

/// CMake and make read whatever their files say. All of the module counts, and of what lies outside only what can be told for sure.
fn native(e: &Engine, m: &Module, dir: &Path, i: &mut Inputs) {
    let part = format!("{} native code", m.path);
    let c = m.features.native_code.as_ref().unwrap();
    let script = plain(&dir.join(c.ndk_build.as_ref().unwrap_or(&c.cmake)));
    let own = e.native_sources(m);
    for f in &own { i.add(&part, f, None); }
    let mut todo: Vec<PathBuf> = own.clone();
    let mut roots = vec![dir.to_path_buf()];
    let mut reach = |p: PathBuf, from: &str, todo: &mut Vec<PathBuf>, i: &mut Inputs| {
        if roots.iter().any(|r| p.starts_with(r)) { return; }
        // A file brings its neighbours along, because it can name them without a folder.
        let d = if p.is_dir() { p } else { p.parent().unwrap_or(&p).to_path_buf() };
        if !d.is_dir() || !d.starts_with(i.root) || dir.starts_with(&d) { return i.refuse(format!("{part}: {from} reads files outside its module, and not from a folder of the project")); }
        i.add(&part, &d, None);
        todo.extend(files::list_all(&d));
        roots.push(d);
    };
    reach(script.clone(), "the build file", &mut todo, i);
    for o in c.arguments.iter().chain(&c.c_flags).chain(&c.cpp_flags) {
        if o.contains("..") || o.split('=').any(|w| w.trim_start_matches("-I").trim_start_matches("-L").starts_with('/')) { i.refuse(format!("{part}: the argument {} may lead out of the module", o.split('=').next().unwrap_or(""))); }
    }
    if std::env::var_os("NDK_MODULE_PATH").is_some_and(|v| !v.is_empty()) { i.refuse(format!("{part}: NDK_MODULE_PATH names more modules")); }
    let mut seen = BTreeSet::new();
    while let Some(f) = todo.pop() {
        if !seen.insert(f.clone()) { continue; }
        let name = f.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let build = name == "cmakelists.txt" || [".cmake", ".mk", ".in"].iter().any(|x| name.ends_with(x)) || f == script;
        let code = [".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".hxx", ".inc", ".inl", ".s", ".asm", ".m", ".mm", ".ipp", ".tcc"].iter().any(|x| name.ends_with(x));
        if !build && !code { continue; }
        let Ok(text) = fs::read(&f) else { continue };
        let text = String::from_utf8_lossy(&text);
        let (shown, at) = (i.name(&f), f.parent().unwrap_or(&f).to_path_buf());
        for line in text.lines() {
            if build {
                let line = line.split('#').next().unwrap_or("");
                let flat: String = line.to_lowercase().split_whitespace().collect();
                if let Some(w) = UNKNOWABLE.iter().find(|w| flat.contains(*w)) { i.refuse(format!("{part}: {shown} uses {w}, which can depend on anything")); }
                for w in line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '(' | ')' | ';' | '=' | '\'')).filter(|w| w.contains("..") || w.starts_with('/') && w.len() > 1) {
                    // The folder of the file itself, however it is written. Another variable may be anything.
                    let rest = ["${CMAKE_CURRENT_SOURCE_DIR}/", "${CMAKE_CURRENT_LIST_DIR}/", "$(LOCAL_PATH)/", "-I"].iter().find_map(|v| w.strip_prefix(v)).unwrap_or(w);
                    let rest = if rest == w && w.starts_with("${CMAKE_SOURCE_DIR}/") { match script.parent() { Some(d) => s(&d.join(&w["${CMAKE_SOURCE_DIR}/".len()..])), None => w.into() } } else { rest.into() };
                    if rest.contains('$') || rest.contains('*') { i.refuse(format!("{part}: {shown} names files outside its folder in a way that cannot be followed")); continue; }
                    reach(plain(&at.join(rest)), &shown, &mut todo, i);
                }
            } else {
                let line = line.trim_start();
                let Some(rest) = line.strip_prefix('#').map(str::trim_start).and_then(|l| ["include", "import", "embed"].iter().find_map(|w| l.strip_prefix(w))).or_else(|| line.strip_prefix(".incbin")).or_else(|| line.strip_prefix(".include")) else { continue };
                let Some(w) = rest.split(['"', '<', '>']).nth(1) else { continue };
                if !w.contains("..") && !w.starts_with('/') { continue; }
                let p = plain(&at.join(w));
                // It may be relative to a folder that the compiler gets with -I. All of those are in the module or known already.
                if !p.exists() && !Path::new(w).is_absolute() && Path::new(w).components().filter(|c| *c == Component::ParentDir).count() < 2 { continue; }
                reach(p, &shown, &mut todo, i);
            }
        }
    }
    // Most of it is in the source sets of the module, and one name for a change is enough.
    let known: BTreeSet<PathBuf> = i.parts.iter().filter(|(n, _)| **n != part && n.starts_with(&format!("{} ", m.path))).flat_map(|x| x.1).cloned().collect();
    if let Some(l) = i.parts.get_mut(&part) { l.retain(|p| !known.contains(p)); if l.is_empty() { i.parts.remove(&part); } }
}

/// Who signs, by the file with the key and the name of the key in it. The passwords are left out: a wrong one signs nothing.
fn signing(e: &Engine, app: &Module, i: &mut Inputs) -> String {
    if e.unsigned(app) { return hash(["unsigned"]); }
    let (store, alias) = match e.key(app) {
        Ok(Some((f, _, alias, _))) => (f, alias.to_lowercase()),
        Ok(None) => match sign::default_debug_keystore() {
            // A build would make one, and each machine its own.
            Ok(f) if !f.is_file() => { i.refuse(format!("{} is signed with the debug key of this machine, and there is none yet. Set debugKeystore to a key in the project", app.path)); return String::new(); }
            Ok(f) => (f, sign::DEBUG_ALIAS.to_string()),
            Err(e) => { i.refuse(e.to_string()); return String::new(); }
        },
        Err(why) => { i.refuse(format!("signing: {why}")); return String::new(); }
    };
    let Ok(h) = e.hashes.of(&store) else { i.refuse(format!("signing: the keystore of {} {} is not there", app.path, e.v.name)); return String::new() };
    if let Ok(f) = store.canonicalize() { if f.starts_with(i.root) { i.also.insert(plain(&store)); } }
    hash([h.to_hex().as_str(), &alias])
}

type Tools = (BTreeMap<String, BTreeSet<PathBuf>>, Vec<(String, String)>);
/// What is installed on this machine: Tandoor itself, the JDK and the packages of the Android SDK, as files whose content counts and
/// as texts that stand for a whole package.
fn tools(e: &Engine, app: &Module, all: &[&Module], i: &mut Inputs) -> Tools {
    let (mut l, mut texts) = (BTreeMap::new(), vec![]);
    let mut put = |name: &str, f: Vec<PathBuf>| { l.entry(name.to_string()).or_insert_with(BTreeSet::new).extend(f); };
    match std::env::current_exe() { Ok(f) => put("Tandoor", vec![f]), Err(_) => i.refuse("the program tandoor cannot be read".into()) }
    let jdk: Vec<PathBuf> = ["release", "lib/modules"].iter().map(|f| e.java.join(f)).collect();
    if jdk.iter().all(|f| f.is_file()) { put("JDK", jdk) } else { i.refuse("the JDK has no file `release` or `lib/modules` that says which one it is".into()) }
    for a in all.iter().filter_map(|m| m.android.as_ref()) {
        match e.sdk(a) { Ok(x) => put(&format!("SDK platform {}", a.platform()), x.full.iter().chain(&x.lambda).cloned().collect()), Err(why) => i.refuse(why) }
    }
    let Ok(sdk) = e.sdk_root() else { i.refuse("there is no Android SDK: set ANDROID_HOME".into()); return (l, texts) };
    let mut packages: BTreeSet<(&str, String)> = e.p.android_build_tools.iter().map(|v| ("build-tools", v.clone())).collect();
    for m in all { if let Some(c) = &m.features.native_code { packages.insert(("ndk", c.ndk.clone())); if c.ndk_build.is_none() { packages.insert(("cmake", c.cmake_version.clone())); } } }
    for m in all.iter().filter(|m| m.path == app.path || m.is_feature()) { packages.extend(m.android.iter().filter_map(|a| a.packaging.ndk.clone()).map(|v| ("ndk", v))); }
    for (kind, version) in packages {
        // A package that is not there is an answer, too: without the NDK, for example, nothing is stripped.
        let about = fs::read_to_string(sdk.join(kind).join(&version).join("source.properties")).unwrap_or_else(|_| "not installed".into());
        texts.push((format!("SDK {kind} {version}"), hash([about])));
    }
    (l, texts)
}

#[cfg(test)]
#[path = "build_key_tests.rs"]
mod tests;
