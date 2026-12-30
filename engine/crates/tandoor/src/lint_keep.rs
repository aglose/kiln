//! Keeps what SDK lint said about one command line, and finds it again while nothing that lint can see has changed.
//!
//! A result is found by the hash of a list, `lint/inputs`, that names every input with the hash of its content. The list
//! holds folders of this machine, because reports do too: a result is only used again where everything lies in the same
//! place. Whatever cannot be listed is a reason to keep nothing and to run lint every time. See `engine/DESIGN.md`.
use crate::{
    cache::Action,
    engine::{android, hash, out_dir, s, Engine, Res},
    files::{self, Hashes},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tandoor_android::{par_map, zip::Archive};

/// Changes when the same list would have to mean something else.
const FORMAT: &str = "tandoor-lint-1";
/// The result, written last. Without it, or with another key in it, lint runs.
pub const KEPT: &str = "kept.json";
/// Versions of the command line tools whose own checks have been read for everything they look at: no clock finer than a
/// day, no network for a project descriptor, and no file that is not in the list. `tests/lint_reads.py` checks the files.
const REVIEWED: &[&str] = &["24.0"];
/// What lint looks for beside and above the files it is given.
const BESIDE: [&str; 6] = ["lint.xml", "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle"];

/// What lint looks for in the folder that it takes for that of a module, and in the project's. Of folders, all files count.
const LOCAL: [&str; 18] = ["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle.properties", "local.properties", "gradle/wrapper/gradle-wrapper.properties",
    "proguard.cfg", "proguard-project.txt", "project.properties", "AndroidManifest.xml", "assets", "res", "libs", "gen", "bin/classes", "target/classes", "lint.jar"];
/// Folders in lint's cache with what it once heard from Maven repositories, such as the newest version of Gradle. The rest
/// of that cache is made from the SDK and lint itself.
const HEARD: [&str; 3] = ["maven-versions", "maven.google", "sdk_index"];

/// Three checks of lint 24.0 look at the date. Two ask whether 2023-08-31 is over, since when a target SDK below 33 is an
/// error. This is a day later, for all time zones. The third is about the end of a `pin-set`, see `expires`.
const TARGETS: &str = "2023-09-01";

fn version(home: &Path) -> String {
    let about = fs::read_to_string(home.join("source.properties")).unwrap_or_default();
    about.lines().find_map(|l| l.trim().strip_prefix("Pkg.Revision=")).unwrap_or("unknown").trim().into()
}
/// Whether somebody has read the lint in this folder of command line tools.
pub fn known(home: &Path) -> bool {
    REVIEWED.contains(&version(home).as_str())
}

/// One command line as this file sees it.
pub struct Job<'a> {
    pub out: &'a Path,
    pub descriptor: &'a Path,
    pub args: Vec<String>,
    pub reports: &'a [PathBuf],
}

/// The inputs of one command line, or why its result must not be kept.
pub type Inputs = Result<String, String>;

#[derive(Serialize, Deserialize)]
struct Kept {
    key: String,
    ok: bool,
    text: String,
    /// The hash of every report by its name.
    reports: BTreeMap<String, String>,
}

/// Looks at files for one run of lint. It has its own memory of hashes: a build must not call its sources changed because
/// of a file that only this looked at.
pub struct Look<'e> {
    e: &'e Engine,
    hashes: Hashes,
}

impl<'e> Look<'e> {
    pub fn new(e: &'e Engine) -> Look<'e> {
        Look { e, hashes: Hashes::new(&e.p.root, &out_dir(&e.p.root)) }
    }

    /// The inputs of all command lines. Called once more after lint, it tells whether anything changed meanwhile.
    pub fn at(&self, jobs: &[Job], tool: &Path, sdk: &Path) -> Vec<Inputs> {
        let common = match self.common(tool, sdk) {
            Ok(c) => c,
            Err(why) => return jobs.iter().map(|_| Err(why.clone())).collect(),
        };
        let named: Vec<Res<Named>> = jobs.iter().map(named).collect();
        let modules: BTreeSet<PathBuf> = self.e.p.modules.iter().map(|m| files::plain(&self.e.p.root.join(&m.dir))).collect();
        // Libraries and classes appear in most modules. Each is read once.
        let mut want: BTreeSet<(Kind, PathBuf)> = BTreeSet::new();
        for n in named.iter().flatten() {
            want.extend(n.paths.iter().cloned());
        }
        let want: Vec<_> = want.into_iter().collect();
        let sums = par_map(&want, self.e.threads, |(kind, p)| {
            Ok(match kind {
                Kind::Told => self.sum(p),
                Kind::Module => self.module(p, &modules),
                Kind::Checks => checks(p).and_then(|()| self.sum(p)),
                Kind::Sources => self.sources(p),
                Kind::Local => self.local(p),
            })
        });
        let Ok(sums) = sums else { return jobs.iter().map(|_| Err("its inputs could not be read".into())).collect() };
        let sums: BTreeMap<_, _> = want.iter().zip(sums).collect();
        let days = match days() {
            Ok(d) => d,
            Err(why) => return jobs.iter().map(|_| Err(why.clone())).collect(),
        };
        let expires = par_map(&want, self.e.threads, |(kind, p)| Ok(match kind {
            Kind::Told | Kind::Module => expires(p, *kind == Kind::Module),
            Kind::Local => ["res", "assets", "AndroidManifest.xml"].iter().any(|n| expires(&p.join(n), false)),
            Kind::Checks | Kind::Sources => false,
        }));
        let expires: BTreeMap<_, _> = want.iter().zip(expires.unwrap_or_else(|_| vec![true; want.len()])).collect();
        let mut beside = BTreeMap::new();
        jobs.iter()
            .zip(named)
            .map(|(job, named)| {
                let named = named?;
                let mut text = common.clone();
                for a in &job.args {
                    line(&mut text, "argument", a, "");
                }
                line(&mut text, "descriptor", &s(job.descriptor), &self.sum(job.descriptor)?);
                for p in &named.paths {
                    line(&mut text, p.0.name(), &s(&p.1), sums[p].as_ref().map_err(String::clone)?);
                }
                if named.paths.iter().any(|p| expires[p]) || days.iter().any(|d| d.as_str() <= TARGETS) {
                    for d in &days {
                        line(&mut text, "day", d, "");
                    }
                }
                let mut above: BTreeSet<PathBuf> = named.paths.iter().flat_map(|p| p.1.ancestors()).map(Path::to_path_buf).collect();
                // The files that lint finds by itself lie in folders too, such as `gradle/wrapper`.
                for (_, dir) in named.paths.iter().filter(|p| p.0 == Kind::Local) {
                    above.extend(LOCAL.iter().flat_map(|name| Path::new(name).ancestors().skip(1)).map(|below| dir.join(below)));
                }
                for dir in above {
                    text.push_str(beside.entry(dir.clone()).or_insert_with(|| self.beside(&dir)).as_ref().map_err(|e: &String| e.clone())?);
                }
                after(job, "--config").map_or(Ok(()), settings)?;
                Ok(text)
            })
            .collect()
    }

    /// What every command line of this run shares: lint, Java, the SDK, the environment and the day.
    fn common(&self, tool: &Path, sdk: &Path) -> Res<String> {
        let home = tool.parent().and_then(Path::parent).ok_or("lint has no folder")?;
        let version = version(home);
        if !known(home) {
            return Err(format!("Tandoor does not know what version {version} of the command line tools reads"));
        }
        let mut t = format!("{FORMAT}\n");
        line(&mut t, "tool", &s(home), &version);
        for v in variables(std::env::vars_os())? {
            line(&mut t, "variable", &v.0, &v.1);
        }
        line(&mut t, "root", &s(&fs::canonicalize(&self.e.p.root).map_err(files::err(&self.e.p.root))?), "");
        // A baseline may name libraries below it, by the way that links lead.
        let gradle = std::env::var_os("GRADLE_USER_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".gradle")));
        let gradle = gradle.map(|g| fs::canonicalize(&g).unwrap_or(g)).unwrap_or_default();
        line(&mut t, "gradle", &s(&gradle), "");
        // Java asks the system for the home folder, not the environment.
        let homes: BTreeSet<PathBuf> = std::env::var_os("HOME").map(PathBuf::from).into_iter().chain(home_of_user()).collect();
        let caches = std::env::var_os("ANDROID_SDK_CACHE_DIR").map(PathBuf::from).into_iter().chain(homes.iter().map(|h| h.join(".android/cache")));
        for f in caches.flat_map(|c| HEARD.map(|n| c.join(n))).flat_map(|d| files::list_all(&d)) {
            // After some days, and always whole ones, lint asks again.
            let age = fs::metadata(&f).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|a| a.as_secs() / 86400);
            line(&mut t, "heard", &s(&f), &format!("{} {age:?}", self.sum(&f)?));
        }
        let java = &self.e.java;
        line(&mut t, "java", &s(java), &s(&fs::canonicalize(java).map_err(files::err(java))?));
        let mut read: Vec<PathBuf> = ["release", "lib/modules", "lib/tzdb.dat"].iter().map(|f| java.join(f)).collect();
        read.extend(files::list_all(&home.join("lib")));
        read.extend([home.join("bin/lint"), home.join("source.properties")]);
        read.extend(files::list_all(&sdk.join("platform-tools/api")));
        // Lint takes the newest platform for some questions, whatever the module compiles against. The thousands of
        // drawables and fonts in `data` are left out: lint keeps what it read of them under the name of the platform and
        // never looks again. `package.xml` says which revision of a platform this is.
        for p in fs::read_dir(sdk.join("platforms")).into_iter().flatten().flatten().map(|d| d.path()) {
            for d in [p.clone(), p.join("data")] {
                read.extend(fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path()).filter(|f| f.is_file()));
            }
            read.extend(files::list_all(&p.join("optional")));
        }
        read.sort();
        line(&mut t, "sdk", &s(sdk), "");
        let sums = android(par_map(&read, self.e.threads, |f| Ok(self.sum(f))))?;
        for (f, sum) in read.iter().zip(sums) {
            line(&mut t, "tool", &s(f), &sum?);
        }
        Ok(t)
    }

    /// The content of a file, or of everything below a folder. Something that is not there says so.
    fn sum(&self, p: &Path) -> Res<String> {
        let Ok(m) = fs::metadata(p) else { return Ok("missing".into()) };
        if m.is_file() {
            // The same content behind another link may be reported under another name.
            let link = fs::read_link(p).map(|l| format!(" -> {}", s(&l))).unwrap_or_default();
            return Ok(format!("{}{link}", self.hashes.of(p)?.to_hex()));
        }
        if !m.is_dir() {
            return Err(format!("{} is neither a file nor a folder", p.display()));
        }
        let mut parts = vec![];
        for f in files::list_all(p) {
            parts.push(files::below(&f, p));
            parts.push(self.sum(&f)?);
        }
        Ok(format!("folder {}", hash(parts)))
    }

    /// All files of a module, whether lint is told of them or not: it takes source folders from the packages in the files
    /// and looks into them itself. What Gradle or Tandoor made is left out unless the descriptor names it, and so are
    /// the modules below this one.
    fn module(&self, dir: &Path, modules: &BTreeSet<PathBuf>) -> Res<String> {
        let out = files::plain(&out_dir(&self.e.p.root));
        let mut parts = vec![];
        let mut open = vec![dir.to_path_buf()];
        while let Some(d) = open.pop() {
            let Ok(list) = fs::read_dir(&d) else { continue };
            let mut list: Vec<_> = list.flatten().map(|f| f.path()).collect();
            list.sort();
            for p in list {
                let Ok(m) = fs::symlink_metadata(&p) else { continue };
                let name = p.file_name().and_then(OsStr::to_str).unwrap_or_default();
                if p == out || (d == dir && m.is_dir() && (name == "build" || name.starts_with('.'))) || (m.is_dir() && modules.contains(&p)) {
                    continue;
                }
                parts.push(files::below(&p, dir));
                if m.is_dir() {
                    parts.push("folder".into());
                    open.push(p);
                } else if m.is_symlink() && p.is_dir() {
                    // Following it could go round in circles. The descriptor names the sources behind it.
                    parts.push(format!("-> {}", s(&fs::read_link(&p).unwrap_or_default())));
                } else if m.is_file() || p.is_file() {
                    parts.push(self.sum(&p)?);
                } else {
                    parts.push("special".into());
                }
            }
        }
        Ok(format!("module {}", hash(parts)))
    }

    /// Every source below a folder, wherever it is: the only files that lint takes from a folder with sources.
    fn sources(&self, dir: &Path) -> Res<String> {
        if !dir.is_dir() {
            return self.sum(dir);
        }
        let mut found = vec![];
        let mut open = vec![dir.to_path_buf()];
        while let Some(d) = open.pop() {
            for f in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = f.path();
                match f.file_type() {
                    Ok(t) if t.is_dir() => open.push(p),
                    _ if ["java", "kt", "kts"].iter().any(|e| p.extension() == Some(OsStr::new(e))) && p.is_file() => found.push(p),
                    _ => {}
                }
            }
        }
        found.sort();
        let mut parts = vec![];
        for f in found {
            parts.push(files::below(&f, dir));
            parts.push(self.sum(&f)?);
        }
        Ok(format!("sources {}", hash(parts)))
    }

    /// The folder that lint takes for that of a module. It is never listed as a whole: that is what `sources` is for.
    fn local(&self, dir: &Path) -> Res<String> {
        // It names more folders with classes, sources and libraries.
        if dir.join(".classpath").exists() {
            return Err(format!("{} may name other files", dir.join(".classpath").display()));
        }
        let mut parts = vec![];
        for name in LOCAL {
            parts.push(name.to_string());
            parts.push(self.sum(&dir.join(name))?);
            if name.ends_with(".properties") {
                parts.extend(values(&dir.join(name), &self.e.p.root)?);
            }
        }
        for f in files::list(&dir.join("gradle"), &|n| n.ends_with(".versions.toml")) {
            parts.push(files::below(&f, dir));
            parts.push(self.sum(&f)?);
        }
        Ok(format!("local {}", hash(parts)))
    }

    /// Settings that lint finds by itself: it asks for them in every folder above a file.
    fn beside(&self, dir: &Path) -> Res<String> {
        let mut t = String::new();
        for name in BESIDE {
            let f = dir.join(name);
            let Ok(m) = fs::metadata(&f) else { continue };
            if name == "lint.xml" && m.is_file() {
                settings(&f)?;
                line(&mut t, "beside", &s(&f), &self.sum(&f)?);
            } else {
                // Only asked whether it is there: lint reads none of these for a module that comes from a descriptor.
                line(&mut t, "beside", &s(&f), if m.is_dir() { "folder" } else { "file" });
            }
        }
        // Lint resolves links, and reports what it finds then.
        if let Ok(real) = fs::canonicalize(dir) {
            if real != dir {
                line(&mut t, "beside", &s(dir), &format!("-> {}", s(&real)));
            }
        }
        Ok(t)
    }

    /// False if a source changed since this first looked, even if it is by now what it was.
    pub fn still(&self) -> bool {
        self.hashes.moved().is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Told,
    Module,
    Checks,
    Sources,
    Local,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Told => "told",
            Kind::Module => "module",
            Kind::Checks => "checks",
            Kind::Sources => "sources",
            Kind::Local => "local",
        }
    }
}
struct Named {
    paths: BTreeSet<(Kind, PathBuf)>,
}

/// Today, here and in UTC. Java may find another zone than the system, but whichever that is, it is one of these days.
fn days() -> Res<Vec<String>> {
    let zones = [&["+%Y-%m-%d"][..], &["-u", "+%Y-%m-%d"]];
    zones.iter().map(|zone| {
        let day = Command::new("date").args(*zone).output().map_err(|e| format!("cannot tell the day: {e}"))?;
        let text = String::from_utf8_lossy(&day.stdout).trim().to_string();
        if day.status.success() && text.len() == 10 { Ok(text) } else { Err("cannot tell the day".into()) }
    }).collect()
}

/// Whether what lint says about the XML files here may be something else tomorrow: a network security configuration can say
/// until when its `pin-set` is good. A name of an element has no other spelling, except in another encoding.
fn expires(p: &Path, module: bool) -> bool {
    if p.is_dir() {
        // What builds leave in a module is only looked at where the descriptor names it.
        return fs::read_dir(p).into_iter().flatten().flatten().any(|f| {
            let name = f.file_name().to_string_lossy().into_owned();
            !(module && (name == "build" || name.starts_with('.') || f.file_type().is_ok_and(|t| t.is_symlink()))) && expires(&f.path(), module)
        });
    }
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")) && p.is_file() && {
        fs::read(p).map_or(true, |b| {
            let head = &b[..b.len().min(200)];
            let other = head.contains(&0) || head.windows(8).any(|w| w.eq_ignore_ascii_case(b"encoding")) && !head.to_ascii_lowercase().windows(5).any(|w| w == b"utf-8");
            other || b.windows(7).any(|w| w == b"pin-set")
        })
    }
}

/// Every file and folder that a descriptor or an argument names.
fn named(job: &Job) -> Res<Named> {
    let text = fs::read_to_string(job.descriptor).map_err(files::err(job.descriptor))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| e.to_string())?;
    let top = doc.root_element().children().find(|n| n.has_tag_name("root")).and_then(|n| n.attribute("dir")).ok_or("the descriptor has no root")?;
    let top = fs::canonicalize(top).map_err(files::err(Path::new(top)))?;
    let mut paths: BTreeSet<_> = [after(job, "--baseline"), after(job, "--config")].into_iter().flatten().map(|p| (Kind::Told, p.into())).collect();
    for n in doc.root_element().descendants().filter(|n| n.is_element()) {
        // The folders of the project and of the SDK are looked at elsewhere.
        if matches!(n.tag_name().name(), "project" | "root" | "sdk" | "dep") {
            continue;
        }
        let Some(p) = n.attribute("file").or(n.attribute("dir")).map(PathBuf::from) else {
            return Err(format!("<{}> names no file", n.tag_name().name()));
        };
        if n.has_tag_name("module") {
            let children = || n.children().filter(|c| c.is_element());
            // Lint does not read `dir`. It looks for a folder with the name of the module, and else takes the project's.
            let taken = top.join(n.attribute("name").unwrap_or_default().trim_start_matches(':'));
            let taken = if taken.is_dir() { taken } else { top.clone() };
            // Without sources of its own, lint takes every one below that folder, also what a build left there.
            if !children().any(|c| c.has_tag_name("src") && c.attribute("generated") != Some("true") && c.attribute("test") != Some("true")) || n.attribute("test") == Some("true") {
                paths.insert((Kind::Sources, taken.clone()));
            }
            paths.insert((Kind::Local, taken));
            paths.insert((Kind::Local, top.clone()));
            // The app next to one library: it has no files of its own here, only a manifest.
            if children().all(|c| matches!(c.tag_name().name(), "merged-manifest" | "dep")) {
                continue;
            }
        }
        if n.has_tag_name("src") {
            // Where a module has its sources, some checks look at all files.
            let kind = if n.attribute("generated") == Some("true") || n.attribute("test") == Some("true") { Kind::Sources } else { Kind::Told };
            paths.extend(roots(&p).into_iter().map(|r| (kind, r)));
        }
        if n.has_tag_name("resource") {
            // Lint takes a resource for a file in a folder like `values`, and looks at all that lies beside that folder.
            paths.extend(p.ancestors().nth(2).map(|r| (Kind::Told, r.to_path_buf())));
        }
        paths.insert(match n.tag_name().name() {
            "module" => (Kind::Module, p),
            "lint-checks" => (Kind::Checks, p),
            _ => (Kind::Told, p),
        });
    }
    Ok(Named { paths })
}

/// The folders that lint may take for the root of the packages when it is given this source. It looks at all sources below.
/// Lint reads the first `package` that is not in a comment. This takes every one, which gives a folder too many at worst.
fn roots(source: &Path) -> BTreeSet<PathBuf> {
    let Some(parent) = source.parent() else { return BTreeSet::new() };
    let mut found = BTreeSet::from([parent.to_path_buf()]);
    let kotlin = source.extension() == Some(OsStr::new("kt"));
    if !kotlin && source.extension() != Some(OsStr::new("java")) {
        return found;
    }
    let text = fs::read(source).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let folder: Vec<char> = parent.to_string_lossy().chars().collect();
    for (at, word) in text.match_indices("package") {
        let name: Vec<char> = text[at + word.len()..].chars().take_while(|&c| c != ';' && !(c == '\n' && kotlin))
            .filter(|&c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.')).take(folder.len() + 1).collect();
        // A dot stands for any character, as it does there.
        let Some(start) = folder.len().checked_sub(name.len()) else { continue };
        if name.iter().zip(&folder[start..]).all(|(a, b)| a == b || *a == '.') {
            found.insert(PathBuf::from(folder[..start].iter().collect::<String>()));
        }
    }
    found
}

/// The file that follows an argument.
fn after<'a>(job: &'a Job, name: &str) -> Option<&'a Path> {
    job.args.iter().position(|a| a == name).and_then(|i| job.args.get(i + 1)).map(Path::new)
}

fn line(t: &mut String, what: &str, name: &str, value: &str) {
    // Debug form: a name with a line break cannot look like two lines.
    writeln!(t, "{what} {name:?} {value}").unwrap();
}

/// The home folder in the system's list of users.
fn home_of_user() -> Option<PathBuf> {
    let r = Command::new("sh").args(["-c", "eval echo ~$(id -un)"]).output().ok()?;
    let home = String::from_utf8(r.stdout).ok()?;
    home.starts_with('/').then(|| PathBuf::from(home.trim_end()))
}

/// Lint looks whether a value with a backslash or a colon is the path of something, such as the address in Gradle's wrapper.
/// Its process runs in the project's folder. It reads every `.gitignore` above a file with the password of a proxy.
fn values(f: &Path, cwd: &Path) -> Res<Vec<String>> {
    let text = fs::read(f).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let mut there = vec![];
    for (key, value) in text.split('\n').filter_map(|l| l.split_once('=')) {
        if key.trim().ends_with(".proxyPassword") {
            return Err(format!("{} has the password of a proxy", f.display()));
        }
        if value.contains(['\\', ':']) || key.contains(['\\', ':']) {
            // Of two backslashes in a row lint takes one, and none at the end.
            let (mut path, mut escaped, mut rest) = (String::new(), false, value.chars().peekable());
            while let Some(c) = rest.next() {
                escaped = c == '\\' && !escaped;
                if c != '\\' || escaped && rest.peek().is_some() {
                    path.push(c);
                }
            }
            there.push(format!("{path:?} {}", !path.is_empty() && cwd.join(&path).exists()));
        }
    }
    Ok(there)
}

/// A lint.xml can name rule jars and a baseline of its own, which are not in the list.
fn settings(f: &Path) -> Res {
    let text = fs::read_to_string(f).map_err(files::err(f))?;
    if text.contains("lintJars") || text.contains("baseline") {
        return Err(format!("{} may name other files", f.display()));
    }
    Ok(())
}

/// The variables that lint 24.0 and the libraries in it ask for, and those that Java takes the user, the language and the
/// zone from. Those that name files or turn on what nobody has looked at are a reason to keep nothing.
fn variables(all: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Res<BTreeMap<String, String>> {
    let mut list = BTreeMap::new();
    for (name, value) in all.map(|(n, v)| (n.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())) {
        let options = matches!(name.as_str(), "JAVA_OPTS" | "LINT_OPTS" | "JAVA_TOOL_OPTIONS" | "JDK_JAVA_OPTIONS" | "_JAVA_OPTIONS");
        if options {
            if let Some(o) = value.split_whitespace().find(|o| !harmless(o)) {
                return Err(format!("{name} has the option {o}"));
            }
        } else if ["LINT_", "ANDROID_LINT_", "SDK_ANNOTATIONS", "SDK_INDEX_", "KOTLIN_", "com.android.tools.lint."].iter().any(|p| name.starts_with(p)) {
            return Err(format!("{name} is set"));
        }
        let read = ["ANDROID_HOME", "ANDROID_SDK_ROOT", "ANDROID_SDK_CACHE_DIR", "JAVA_HOME", "GRADLE_USER_HOME", "HOME", "USER", "LOGNAME", "LANG", "LANGUAGE", "TZ"];
        if options {
            // They may hold the password of a proxy.
            list.insert(name, hash([value]));
        } else if read.contains(&name.as_str()) || name.starts_with("LC_") {
            list.insert(name, value);
        }
    }
    Ok(list)
}

/// Java options that change how fast something runs or where it finds the network, but not what lint reads.
fn harmless(o: &str) -> bool {
    let starts = |l: &[&str]| l.iter().any(|p| o.starts_with(p));
    starts(&["-Xmx", "-Xms", "-Xmn", "-Xss", "-Dfile.encoding=", "-Djava.awt.headless=", "-Djava.io.tmpdir=", "-Dhttp.", "-Dhttps."])
        || o.starts_with("-XX:") && !o.contains("Flags") && !o.contains("File") && !o.contains("Path")
}

/// Checks from outside may do anything. Those whose code asks for the time, for chance, for another process, or for files
/// and addresses by itself are never kept: nobody can tell from outside what their result depends on.
fn checks(jar: &Path) -> Res {
    let a = android(Archive::open(jar))?;
    for e in &a.entries {
        let bytes = if e.name.ends_with(".class") || e.name == "META-INF/MANIFEST.MF" { android(a.read(e))? } else { continue };
        let found = if e.name.ends_with(".class") {
            calls(&bytes).ok_or_else(|| format!("{}: {} is not a class", jar.display(), e.name))?.into_iter().find(|c| outside(&c.0, &c.1, &c.2)).map(|c| format!("{}.{}", c.0.replace('/', "."), c.1))
        } else {
            String::from_utf8_lossy(&bytes).contains("Class-Path").then(|| "a Class-Path".into())
        };
        if let Some(what) = found {
            return Err(format!("the check in {} ({}) uses {what}", jar.file_name().unwrap_or_default().to_string_lossy(), e.name));
        }
    }
    Ok(())
}

fn outside(class: &str, name: &str, kind: &str) -> bool {
    let folder = ["java/net/", "java/nio/file/Files", "java/nio/file/FileSystem", "java/nio/channels/", "java/util/zip/ZipFile", "java/util/jar/JarFile",
        "java/util/Scanner", "java/lang/ProcessBuilder", "java/lang/ProcessHandle", "java/util/concurrent/ThreadLocalRandom", "java/util/random/",
        "java/security/SecureRandom", "java/time/Clock", "kotlin/io/FilesKt", "kotlin/io/path/", "kotlin/random/", "kotlin/time/", "kotlin/system/",
        "com/google/common/io/", "org/apache/commons/io/", "okio/", "okhttp3/", "com/intellij/openapi/vfs/", "com/android/ide/common/repository/",
        "sun/", "jdk/internal/", "java/lang/foreign/", "com/sun/jna/"];
    if folder.iter().any(|p| class.starts_with(p)) {
        return true;
    }
    match class {
        "java/lang/System" => matches!(name, "currentTimeMillis" | "nanoTime" | "getenv" | "load" | "loadLibrary"),
        "java/lang/Runtime" => true,
        "java/lang/Math" | "java/lang/StrictMath" => name == "random",
        "java/util/Random" | "java/util/SplittableRandom" => name == "<init>",
        "java/util/UUID" => name == "randomUUID",
        "java/util/Date" | "java/util/GregorianCalendar" => name == "<init>" && kind == "()V",
        "java/util/Calendar" => name == "getInstance",
        "java/io/FileInputStream" | "java/io/FileReader" | "java/io/RandomAccessFile" => true,
        // Names of files are harmless.
        "java/io/File" => matches!(name, "exists" | "isFile" | "isDirectory" | "isHidden" | "length" | "lastModified" | "list" | "listFiles" | "listRoots"
            | "canRead" | "canWrite" | "canExecute" | "getCanonicalPath" | "getCanonicalFile" | "getTotalSpace" | "getFreeSpace" | "getUsableSpace"),
        _ if class.starts_with("java/time/") => name == "now",
        // What a check asks lint for beyond the file it looks at.
        _ if class.starts_with("com/android/tools/lint/") => matches!(name, "readFile" | "readBytes" | "readUrlData" | "readUrlDataAsString" | "openConnection"
            | "getCacheDir" | "findResource"),
        _ => false,
    }
}

/// Class, name and descriptor of every method and field that a class file mentions. `None`: it cannot be read.
fn calls(b: &[u8]) -> Option<Vec<(String, String, String)>> {
    let short = |at: usize| Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize);
    (b.get(..4)? == [0xca, 0xfe, 0xba, 0xbe]).then_some(())?;
    let count = short(8)?;
    let (mut texts, mut pairs, mut members) = (BTreeMap::new(), BTreeMap::new(), vec![]);
    let (mut at, mut i) = (10, 1);
    while i < count {
        let next = match *b.get(at)? {
            1 => {
                let l = short(at + 1)?;
                texts.insert(i, b.get(at + 3..at + 3 + l)?);
                3 + l
            }
            3 | 4 => 5,
            5 | 6 => {
                i += 1;
                9
            }
            7 | 8 | 16 | 19 | 20 => {
                pairs.insert(i, (short(at + 1)?, 0));
                3
            }
            tag @ (9..=12 | 17 | 18) => {
                let pair = (short(at + 1)?, short(at + 3)?);
                pairs.insert(i, pair);
                if tag < 12 {
                    members.push(pair);
                }
                5
            }
            15 => 4,
            _ => return None,
        };
        at += next;
        i += 1;
    }
    let text = |i: &usize| Some(String::from_utf8_lossy(texts.get(i)?).into_owned());
    members.iter().map(|(class, member)| { let m = pairs.get(member)?; Some((text(&pairs.get(class)?.0)?, text(&m.0)?, text(&m.1)?)) }).collect()
}

fn reports(paths: &[PathBuf]) -> Res<BTreeMap<String, String>> {
    paths
        .iter()
        .map(|p| Ok((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), blake3::hash(&fs::read(p).map_err(files::err(p))?).to_hex().to_string())))
        .collect()
}
fn load(job: &Job, key: &str) -> Option<(bool, String)> {
    let k: Kept = serde_json::from_slice(&fs::read(job.out.join(KEPT)).ok()?).ok()?;
    (k.key == key && reports(job.reports).ok()? == k.reports).then_some((k.ok, k.text))
}

impl Engine {
    fn lint_action(&self, key: &str) -> Option<Action> {
        let mut k = self.jvm_action("lint")?;
        k.add("lint", [key]);
        Some(k.done())
    }
    /// What lint said when it last had these very inputs, with its reports in their place: here, or in the action cache.
    pub fn kept_lint(&self, step: &str, job: &Job, inputs: &str) -> Res<Option<(bool, String)>> {
        let key = hash([inputs]);
        if let Some(r) = load(job, &key) {
            return Ok(Some(r));
        }
        let outs = names(job);
        self.recall(step, self.lint_action(&key).as_ref(), job.out, &outs.iter().map(String::as_str).collect::<Vec<_>>())?;
        Ok(load(job, &key))
    }
    /// From here until `keep_lint` nothing is known of this command line, also if this process dies.
    pub fn forget_lint(&self, job: &Job) -> Res {
        files::remove(&job.out.join(KEPT))?;
        files::remove(&job.out.join("inputs"))?;
        for r in job.reports {
            files::remove(r)?;
        }
        Ok(())
    }
    pub fn keep_lint(&self, step: &str, job: &Job, inputs: &str, ok: bool, text: &str) -> Res {
        let key = hash([inputs]);
        // Lint promises its reports only if nothing is wrong.
        let written: Vec<PathBuf> = job.reports.iter().filter(|p| p.is_file()).cloned().collect();
        if written.len() != job.reports.len() {
            return Ok(());
        }
        let k = Kept { key: key.clone(), ok, text: text.into(), reports: reports(&written)? };
        // For people who ask why lint ran again.
        files::write(&job.out.join("inputs"), inputs.as_bytes())?;
        files::write(&job.out.join(KEPT), &serde_json::to_vec(&k).map_err(|e| e.to_string())?)?;
        let outs = names(job);
        self.keep(step, self.lint_action(&key).as_ref(), job.out, &outs.iter().map(String::as_str).collect::<Vec<_>>(), None, [], []);
        Ok(())
    }
}
fn names(job: &Job) -> Vec<String> {
    [KEPT.to_string()].into_iter().chain(job.reports.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn vars(l: &[(&str, &str)]) -> Res<BTreeMap<String, String>> {
        variables(l.iter().map(|(n, v)| (OsString::from(n), OsString::from(v))))
    }

    #[test]
    fn variables_that_lint_reads_count_and_secrets_are_never_written_down() {
        let list = vars(&[("HOME", "/me"), ("LC_ALL", "C"), ("ANDROID_KEYSTORE_PASSWORD", "secret"), ("GITHUB_RUN_ID", "1"), ("JAVA_OPTS", "-Xmx2g -XX:+UseG1GC")]).unwrap();
        assert_eq!(list.keys().collect::<Vec<_>>(), ["HOME", "JAVA_OPTS", "LC_ALL"]);
        for (n, v) in [("LINT_API_DATABASE", "/x"), ("ANDROID_LINT_JARS", "/x.jar"), ("SDK_ANNOTATIONS", "/x"), ("KOTLIN_PERF_REPORT", "/x"), ("com.android.tools.lint.workdir", "/x"),
            ("LINT_OPTS", "-Dlint.configuration.override=/x"), ("JAVA_TOOL_OPTIONS", "-javaagent:/x.jar"), ("JDK_JAVA_OPTIONS", "@/x"), ("_JAVA_OPTIONS", "-Dx=y"), ("JAVA_OPTS", "-Xmx1g -XX:Flags=/x"), ("JAVA_OPTS", "-Duser.timezone=UTC")] {
            assert!(vars(&[(n, v)]).is_err(), "{n}={v}");
        }
    }

    #[test]
    fn checks_that_look_outside_are_told_from_those_that_do_not() {
        for (class, name, kind) in [("java/lang/System", "currentTimeMillis", "()J"), ("java/time/LocalDate", "now", "()Ljava/time/LocalDate;"), ("java/util/Date", "<init>", "()V"),
            ("java/net/URL", "<init>", "(Ljava/lang/String;)V"), ("java/io/File", "exists", "()Z"), ("kotlin/io/FilesKt__FileReadWriteKt", "readText", "()V"),
            ("com/android/tools/lint/client/api/LintClient", "readFile", "()V"), ("java/lang/ProcessBuilder", "start", "()V"), ("java/lang/System", "getenv", "()V")] {
            assert!(outside(class, name, kind), "{class}.{name}");
        }
        for (class, name, kind) in [("java/lang/System", "arraycopy", "()V"), ("java/io/File", "getName", "()Ljava/lang/String;"), ("java/util/Date", "<init>", "(J)V"),
            ("java/time/LocalDate", "parse", "()V"), ("com/android/tools/lint/detector/api/Context", "report", "()V"), ("java/lang/RuntimeException", "<init>", "()V")] {
            assert!(!outside(class, name, kind), "{class}.{name}");
        }
    }

    #[test]
    fn calls_are_read_from_a_class_file() {
        // class A { long t = System.currentTimeMillis(); } reduced to its constant pool, with a long before it.
        let mut b = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 61, 0, 9];
        b.extend([5, 0, 0, 0, 0, 0, 0, 0, 1]); // 1 and 2
        for t in ["java/lang/System", "currentTimeMillis", "()J"] {
            b.extend([1, 0, t.len() as u8]);
            b.extend(t.as_bytes());
        } // 3 to 5
        b.extend([7, 0, 3, 12, 0, 4, 0, 5, 10, 0, 6, 0, 7]); // 6 to 8
        assert_eq!(calls(&b).unwrap(), [("java/lang/System".into(), "currentTimeMillis".into(), "()J".into())]);
        assert!(calls(&b[..b.len() - 1]).is_none());
        assert!(calls(b"PK").is_none());
    }

    #[test]
    fn sources_lead_to_every_folder_that_lint_may_look_into() {
        let d = std::env::temp_dir().join(files::unique());
        let of = |path: &str, text: &str| {
            let f = d.join(path);
            files::write(&f, text.as_bytes()).unwrap();
            roots(&f).into_iter().map(|r| r.strip_prefix(&d).unwrap().to_string_lossy().trim_end_matches('/').to_string()).collect::<Vec<_>>()
        };
        assert_eq!(of("src/a/b/C.kt", "// package x\n@file:Suppress(\"x\")\npackage a.b\nclass C"), ["src", "src/a/b"]);
        assert_eq!(of("src/a/b/D.java", "/* package b; */ package a . b;\nclass D {}"), ["src", "src/a", "src/a/b"]);
        assert_eq!(of("src/a/b/E.kt", "package other\n"), ["src/a/b"]);
        assert_eq!(of("src/a/b/build.gradle.kts", "package a.b\n"), ["src/a/b"]);
        files::remove(&d).unwrap();
    }

    #[test]
    fn only_a_pin_set_makes_the_day_count() {
        let d = std::env::temp_dir().join(files::unique());
        let f = d.join("res/xml/net.xml");
        for (text, counts) in [(&b"<?xml version='1.0' encoding='UTF-8'?>\n<network-security-config/>"[..], false), (b"<a/>", false),
            (b"<a><pin-set expiration='2030-01-01'/></a>", true), (b"<?xml version='1.0' encoding='IBM037'?>", true), (b"\xff\xfe<\0a\0/\0>\0", true)] {
            files::write(&f, text).unwrap();
            assert_eq!(expires(&d, false), counts, "{text:?}");
            assert_eq!(expires(&d, true), counts, "{text:?}");
        }
        fs::rename(&f, d.join("res/xml/net.txt")).unwrap();
        assert!(!expires(&d, false) && !expires(&d.join("none"), false));
        files::remove(&d).unwrap();
        assert!(days().unwrap().iter().all(|d| d.as_str() > TARGETS));
    }

    #[test]
    fn a_value_that_may_be_a_path_counts_with_what_is_there() {
        let d = std::env::temp_dir().join(files::unique());
        let f = d.join("gradle.properties");
        files::write(&f, b"# a\na=b\nurl=https\\://x/y.zip\nc=C:\\\\d\\").unwrap();
        let missing = [r#""https\\://x/y.zip" false"#, r#""C:\\d" false"#];
        assert_eq!(values(&f, &d).unwrap(), missing);
        files::write(&d.join(r"https\:/x/y.zip"), b"").unwrap();
        assert_eq!(values(&f, &d).unwrap(), [r#""https\\://x/y.zip" true"#, missing[1]]);
        assert!(values(&d.join("none"), &d).unwrap().is_empty());
        files::write(&f, b"systemProp.https.proxyPassword=a").unwrap();
        assert!(values(&f, &d).is_err());
        files::remove(&d).unwrap();
    }

    #[test]
    fn settings_that_name_other_files_are_refused() {
        let d = std::env::temp_dir().join(files::unique());
        let f = d.join("lint.xml");
        files::write(&f, br#"<lint><issue id="A" severity="error"/></lint>"#).unwrap();
        settings(&f).unwrap();
        for text in [r#"<lint lintJars="a.jar"/>"#, r#"<lint baseline="b.xml"/>"#] {
            files::write(&f, text.as_bytes()).unwrap();
            assert!(settings(&f).is_err());
        }
        files::remove(&d).unwrap();
    }

    #[test]
    fn a_result_counts_only_with_its_key_and_untouched_reports() {
        let d = std::env::temp_dir().join(files::unique());
        let xml = d.join("results.xml");
        let paths = [xml.clone()];
        let job = Job { out: &d, descriptor: &d, args: vec![], reports: &paths };
        files::write(&xml, b"<issues/>").unwrap();
        let k = Kept { key: "k".into(), ok: false, text: "1 error".into(), reports: reports(&paths).unwrap() };
        files::write(&d.join(KEPT), &serde_json::to_vec(&k).unwrap()).unwrap();
        assert_eq!(load(&job, "k"), Some((false, "1 error".into())));
        assert_eq!(load(&job, "other"), None);
        assert_eq!(load(&Job { reports: &[], ..job }, "k"), None);
        let job = Job { out: &d, descriptor: &d, args: vec![], reports: &paths };
        files::write(&xml, b"<issues> </issues>").unwrap();
        assert_eq!(load(&job, "k"), None);
        files::remove(&xml).unwrap();
        assert_eq!(load(&job, "k"), None);
        files::write(&xml, b"<issues/>").unwrap();
        let text = fs::read(d.join(KEPT)).unwrap();
        files::write(&d.join(KEPT), &text[..text.len() / 2]).unwrap();
        assert_eq!(load(&job, "k"), None);
        files::remove(&d).unwrap();
    }
}
