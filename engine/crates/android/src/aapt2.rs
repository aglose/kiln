//! aapt2 as a daemon: `aapt2 m` stays loaded and takes one command after the other over its standard input.
//! Resource files are compiled one by one, so that an edit costs one file, and the app is linked from the compiled
//! files in overlay order: what comes later replaces what came before.

mod values;

use crate::error::{At, Error, Result};
use crate::zip::Archive;
use crate::{own_pipes_only, packaging, par_map, temp_beside};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Condvar, Mutex};

/// Takes the program out of Google's jar (`com.android.tools.build:aapt2:<version>:linux`) into `<store>/aapt2`.
/// Does nothing when it is there already.
pub fn unpack(jar: &Path, store: &Path) -> Result<PathBuf> {
    let exe = store.join("aapt2");
    if exe.is_file() {
        return Ok(exe);
    }
    let data = Archive::open(jar)?.read_name("aapt2")?.ok_or_else(|| Error::at(jar, "there is no program named aapt2 in this jar"))?;
    std::fs::create_dir_all(store).at(store)?;
    let temp = temp_beside(&exe);
    std::fs::write(&temp, data).at(&temp)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).at(&temp)?;
    std::fs::rename(&temp, &exe).at(&exe)?;
    Ok(exe)
}

// A concurrent fork can briefly hold a writable descriptor to the newly
// unpacked binary even after rename. Only retry a failed exec, never a
// daemon handshake or a resource command that might already have run.
fn retry_busy<T>(mut spawn: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for ms in [1, 2, 4, 8, 16, 32, 64, 128] {
        match spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            result => return result,
        }
    }
    spawn()
}

struct Daemon {
    child: Child,
    stdin: ChildStdin,
    stderr: BufReader<std::process::ChildStderr>,
}

impl Daemon {
    fn start(exe: &Path) -> Result<Daemon> {
        let mut command = Command::new(exe);
        own_pipes_only(&mut command)
            .arg("m")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = retry_busy(|| command.spawn())
            .map_err(|e| Error::at(exe, format!("cannot start aapt2: {e}")))?;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).at(exe)?;
        if line.trim_end() != "Ready" {
            let _ = child.kill();
            let status = child.wait().at(exe)?;
            let mut text = String::new();
            let _ = child.stderr.take().unwrap().take(4000).read_to_string(&mut text);
            return Err(Error::at(exe, format!("aapt2 did not start as a daemon ({status}): {}{}", line.trim(), text.trim())));
        }
        // Nothing we need comes on stdout after this, but a full pipe would stop aapt2.
        std::thread::spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
        Ok(Daemon { stdin: child.stdin.take().unwrap(), stderr: BufReader::new(child.stderr.take().unwrap()), child })
    }

    /// Sends one command. The outer error means that the daemon is gone, the inner one that the command failed.
    fn run(&mut self, request: &str) -> std::io::Result<std::result::Result<Vec<String>, String>> {
        self.stdin.write_all(request.as_bytes())?;
        self.stdin.flush()?;
        let (mut lines, mut failed, mut line) = (Vec::new(), false, Vec::new());
        loop {
            line.clear();
            if self.stderr.read_until(b'\n', &mut line)? == 0 {
                return Err(std::io::Error::other(lines.join("\n")));
            }
            match String::from_utf8_lossy(&line).trim_end() {
                "Done" => break,
                "Error" => failed = true,
                "" => {}
                l if l.starts_with("note: ") => {}
                l => lines.push(l.to_string()),
            }
        }
        Ok(if failed { Err(lines.join("\n")) } else { Ok(lines) })
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // An empty line or a closed pipe is not enough while a command runs, and there is nothing to save.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Up to `limit` loaded aapt2 processes, started when they are needed. Safe to use from many threads.
pub struct Aapt2 {
    exe: PathBuf,
    limit: usize,
    state: Mutex<(Vec<Daemon>, usize)>,
    free: Condvar,
}

// AGP generates the two pseudo-locales without extra grammatical-gender configurations.
const PSEUDO: [&str; 3] = ["--pseudo-localize", "--pseudo-localize-gender-ratio", "0"];

impl Aapt2 {
    pub fn new(exe: &Path, limit: usize) -> Aapt2 {
        Aapt2 { exe: exe.into(), limit: limit.max(1), state: Mutex::new((Vec::new(), 0)), free: Condvar::new() }
    }

    /// Runs `c` (compile) or `l` (link) with these arguments and returns aapt2's warnings.
    pub fn run(&self, command: &str, args: &[String]) -> Result<Vec<String>> {
        let mut request = String::with_capacity(args.iter().map(|a| a.len() + 1).sum::<usize>() + 4);
        for a in std::iter::once(command).chain(args.iter().map(String::as_str)) {
            if a.is_empty() || a.contains(['\n', '\r', '\0']) {
                return Err(Error::new(format!("aapt2 cannot take the argument {a:?}: it is empty or contains a line break")));
            }
            request.push_str(a);
            request.push('\n');
        }
        request.push('\n');
        let mut daemon = {
            let mut s = self.state.lock().unwrap();
            while s.0.is_empty() && s.1 >= self.limit {
                s = self.free.wait(s).unwrap();
            }
            match s.0.pop() {
                Some(d) => Some(d),
                None => {
                    s.1 += 1;
                    None
                }
            }
        };
        let result = match daemon.as_mut() {
            Some(d) => d.run(&request),
            None => match Daemon::start(&self.exe) {
                Ok(d) => daemon.insert(d).run(&request),
                Err(e) => {
                    self.give_back(None);
                    return Err(e);
                }
            },
        };
        match result {
            Ok(r) => {
                self.give_back(daemon);
                r.map_err(|e| Error::new(if e.is_empty() { format!("aapt2 failed without a message: {}", args.join(" ")) } else { e }))
            }
            Err(e) => {
                // A daemon that stopped in the middle of a command is not used again.
                let status = daemon.as_mut().and_then(|d| d.child.wait().ok()).map(|s| s.to_string()).unwrap_or_default();
                self.give_back(None);
                let last = args.last().map(String::as_str).unwrap_or("");
                Err(Error::new(format!("aapt2 stopped ({status}) while it ran the command \"{command}\" for {last}: {e}")))
            }
        }
    }

    fn give_back(&self, daemon: Option<Daemon>) {
        let mut s = self.state.lock().unwrap();
        match daemon {
            Some(d) => s.0.push(d),
            None => s.1 -= 1,
        }
        self.free.notify_one();
    }

    /// Stops the loaded processes; the next command starts new ones. For an engine that has been idle for long.
    pub fn stop_idle(&self) {
        let mut s = self.state.lock().unwrap();
        let idle = std::mem::take(&mut s.0);
        s.1 -= idle.len();
        drop(s);
        drop(idle);
        self.free.notify_all();
    }

    /// Compiles one resource file into `out_dir`, which must exist, and returns the `.flat` file and the warnings.
    /// `crunch` makes PNG files smaller; Android's build does so for libraries from outside and for release builds,
    /// not for the project's own files in a debug build.
    /// `name`: what the `.flat` file and aapt2's messages call the resource file, instead of its path on this machine.
    pub fn compile(&self, file: &ResFile, out_dir: &Path, crunch: bool, name: Option<String>) -> Result<(PathBuf, Vec<String>)> {
        self.compile_resource(file, out_dir, crunch, false, name)
    }

    fn compile_resource(&self, file: &ResFile, out_dir: &Path, crunch: bool, pseudo: bool, name: Option<String>) -> Result<(PathBuf, Vec<String>)> {
        if let Some(xml) = values::adjusted(file)? {
            let scratch = Scratch::new(out_dir)?;
            return self.compile_values(file, &xml, &scratch.0, out_dir, pseudo, name);
        }
        self.compile_input(file, out_dir, crunch, pseudo, name)
    }

    fn compile_values(&self, file: &ResFile, xml: &str, scratch: &Path, out_dir: &Path, pseudo: bool, name: Option<String>) -> Result<(PathBuf, Vec<String>)> {
        let dir = scratch.join(&file.folder);
        std::fs::create_dir_all(&dir).at(&dir)?;
        let input = ResFile { path: dir.join(&file.name), ..file.clone() };
        std::fs::write(&input.path, xml).at(&input.path)?;
        self.compile_input(&input, out_dir, true, pseudo, Some(name.unwrap_or(text(&file.path)?)))
    }

    fn compile_input(&self, file: &ResFile, out_dir: &Path, crunch: bool, pseudo: bool, name: Option<String>) -> Result<(PathBuf, Vec<String>)> {
        let mut args = Vec::with_capacity(10);
        if pseudo { args.extend(PSEUDO.map(String::from)); }
        if !crunch && file.name.ends_with(".png") && !file.name.ends_with(".9.png") {
            args.push("--no-crunch".into());
        }
        args.extend(name.into_iter().flat_map(|n| ["--source-path".into(), n]));
        args.extend(["--legacy".into(), "-o".into(), text(out_dir)?, text(&file.path)?]);
        let warnings = self.run("c", &args)?;
        let flat = out_dir.join(file.flat_name());
        if !flat.is_file() {
            return Err(Error::at(&file.path, format!("aapt2 reported success but did not write {}", flat.display())));
        }
        Ok((flat, warnings))
    }

    /// Compiles many files at once, each into the folder that belongs to it. The order of the results is the order of the files.
    /// A file that is gone from the sources leaves its `.flat` file behind; what counts is the list given to [`Aapt2::link`].
    pub fn compile_all(&self, files: &[(ResFile, PathBuf)], crunch: bool) -> Result<Vec<PathBuf>> {
        self.compile_named_resources(files, crunch, false, |_| None)
    }

    /// Pseudo-localization is a compile flag. The linker consumes the extra configurations in the flat files.
    pub fn compile_resources(&self, files: &[(ResFile, PathBuf)], crunch: bool, pseudo: bool) -> Result<Vec<PathBuf>> {
        self.compile_named_resources(files, crunch, pseudo, |_| None)
    }

    /// The same with a name for every file, see [`Aapt2::compile`].
    pub fn compile_named(&self, files: &[(ResFile, PathBuf)], crunch: bool, name: impl Fn(&Path) -> Option<String> + Sync) -> Result<Vec<PathBuf>> {
        self.compile_named_resources(files, crunch, false, name)
    }

    /// Compiles many resource files with optional pseudo-localization and portable source names.
    pub fn compile_named_resources(&self, files: &[(ResFile, PathBuf)], crunch: bool, pseudo: bool, name: impl Fn(&Path) -> Option<String> + Sync) -> Result<Vec<PathBuf>> {
        let mut dirs: Vec<&PathBuf> = files.iter().map(|f| &f.1).collect();
        dirs.dedup();
        for d in dirs {
            std::fs::create_dir_all(d).at(d)?;
        }
        par_map(files, self.limit, |(f, dir)| self.compile_resource(f, dir, crunch, pseudo, name(&f.path)).map(|r| r.0))
    }

    /// Compiles the whole `res` folder of an unpacked AAR into one zip file that [`Aapt2::link`] takes as a layer.
    /// The AAR never changes, so this runs once per AAR and is kept.
    pub fn compile_aar(&self, res: &Path, out: &Path) -> Result<Vec<String>> {
        self.compile_aar_resources(res, out, false)
    }

    /// Use the consuming application's pseudo-locales for library resources as well.
    pub fn compile_aar_resources(&self, res: &Path, out: &Path, pseudo: bool) -> Result<Vec<String>> {
        let files = list_res(res)?; // names the file when a name is not valid, which aapt2 does not always do
        let temp = temp_beside(out);
        let mut args = vec!["--legacy".into(), "--dir".into(), text(res)?, "-o".into(), text(&temp)?];
        if pseudo { args.extend(PSEUDO.map(String::from)); }
        let warnings = self.run("c", &args)?;
        // Keep the single --dir invocation and its source paths. Only an AAR
        // with affected values needs replacement flats. Copy all other entries
        // with their original packed bytes, without editing the unpacked AAR.
        let mut changes = Vec::new();
        for file in &files {
            if let Some(xml) = values::adjusted(file)? {
                changes.push((file, xml));
            }
        }
        if !changes.is_empty() {
            use crate::apk::{self, Source};
            let scratch = Scratch::new(out.parent().unwrap())?;
            let mut entries = apk::linked_resources(&temp)?;
            for (file, xml) in changes {
                let (flat, _) = self.compile_values(file, &xml, &scratch.0, &scratch.0, pseudo, None)?;
                let name = file.flat_name();
                let entry = entries.iter_mut().find(|e| e.name == name)
                    .ok_or_else(|| Error::at(&file.path, format!("aapt2 omitted {name}")))?;
                entry.source = Source::File(flat);
            }
            apk::write(&temp, entries, &apk::Options { signer: None, min_sdk: 24, level: apk::DEBUG_LEVEL, threads: 1, state: None })?;
        }
        std::fs::rename(&temp, out).at(out)?;
        Ok(warnings)
    }

    /// Links the app. On success `out` is a zip with AndroidManifest.xml, resources.arsc and res/.
    pub fn link(&self, l: &Link) -> Result<Linked> {
        let out = temp_beside(l.out);
        let (r_txt, ids) = (temp_beside(l.r_txt), l.stable_ids_out.map(temp_beside));
        let mut a: Vec<String> = Vec::with_capacity(24 + 2 * l.layers.len());
        for (flag, path) in [("-I", l.android_jar), ("--manifest", l.manifest), ("-o", &out), ("--output-text-symbols", &r_txt)] {
            a.extend([flag.into(), text(path)?]);
        }
        // One -R per file instead of a list file: no file to write, and paths may contain spaces.
        if let Some(s) = &l.split {
            a.extend(["-I".into(), text(s.base)?, "--package-id".into(), format!("{:#04x}", s.id)]);
            // Below 0x7f are the numbers that Android versions before 8 can read.
            if s.id < 0x7f {
                a.push("--allow-reserved-package-id".into());
            }
        }
        for file in l.layers {
            a.extend(["-R".into(), text(file)?]);
        }
        // Android's build replaces a style of a library as a whole; plain aapt2 would add the items together.
        a.extend(["--auto-add-overlay", "--override-styles-instead-of-overlaying", "-0", "apk"].map(String::from));
        a.extend(["--no-version-vectors", "--no-proguard-location-reference"].map(String::from));
        for e in l.no_compress {
            a.extend(["-0".into(), e.clone()]);
        }
        if let Some(p) = l.package {
            a.extend(["--custom-package".into(), p.into()]);
        }
        if !l.locales.is_empty() {
            a.extend(["-c".into(), l.locales.join(",")]);
        }
        if let Some(d) = l.density {
            a.extend(["--preferred-density".into(), d.into()]);
        }
        if l.proto {
            // Without the names of the source files, which are folders of this machine.
            a.extend(["--proto-format", "--exclude-sources"].map(String::from));
        }
        if let Some(p) = l.keep_rules {
            a.extend(["--proguard-minimal-keep-rules".into(), "--proguard".into(), text(p)?]);
        }
        if let Some(p) = l.stable_ids_in {
            a.extend(["--stable-ids".into(), text(p)?]);
        }
        if let Some(p) = &ids {
            a.extend(["--emit-ids".into(), text(p)?]);
        }
        let warnings = match self.run("l", &a) {
            Ok(w) => w,
            Err(e) => {
                for f in [Some(&out), Some(&r_txt), ids.as_ref()].into_iter().flatten() {
                    let _ = std::fs::remove_file(f);
                }
                return Err(e);
            }
        };
        std::fs::rename(&r_txt, l.r_txt).at(l.r_txt)?;
        if let (Some(from), Some(to)) = (&ids, l.stable_ids_out) {
            std::fs::rename(from, to).at(to)?;
        }
        std::fs::rename(&out, l.out).at(l.out)?;
        Ok(Linked { warnings })
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> Result<Self> {
        let path = temp_beside(&parent.join("values"));
        std::fs::create_dir(&path).at(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Link<'a> {
    /// `platforms/android-<n>/android.jar`.
    pub android_jar: &'a Path,
    /// The merged manifest of the app. minSdk is read from it.
    pub manifest: &'a Path,
    /// Compiled files (`.flat`, or a zip of an AAR), lowest priority first. For the same result as Gradle:
    /// libraries and modules so that a user comes after what it uses, then the app's own folders main, flavor,
    /// build type, then generated resources, then the variant's folder.
    pub layers: &'a [PathBuf],
    pub out: &'a Path,
    /// aapt2's R.txt with the final ids of everything.
    pub r_txt: &'a Path,
    /// Where to write name-to-id pairs, and the pairs of the last build to keep: ids that do not move
    /// keep the R classes and thus the dex files of an incremental build unchanged.
    pub stable_ids_out: Option<&'a Path>,
    pub stable_ids_in: Option<&'a Path>,
    pub package: Option<&'a str>,
    /// Endings that aapt2 leaves uncompressed on top of its own list.
    pub no_compress: &'a [String],
    /// Keep only these configurations (`resourceConfigurations` of the build file); empty keeps all.
    pub locales: &'a [String],
    /// Keep one density, for a build for one device.
    pub density: Option<&'a str>,
    /// Write the format that R8 reads to shrink resources, instead of Android's own.
    pub proto: bool,
    /// Where to write what R8 must keep because the manifest and the resources name it.
    pub keep_rules: Option<&'a Path>,
    /// The resources belong to a feature of an app and get a number of their own.
    pub split: Option<Split<'a>>,
}

/// A feature may use the resources of its app, so they are linked against.
pub struct Split<'a> {
    /// What `link` wrote for the app, in Android's own format.
    pub base: &'a Path,
    /// The first byte of the ids of the feature's resources.
    pub id: u8,
}

#[derive(Debug)]
pub struct Linked {
    pub warnings: Vec<String>,
}

fn text(p: &Path) -> Result<String> {
    p.to_str().map(String::from).ok_or_else(|| Error::at(p, "the path is not valid UTF-8, which aapt2 needs"))
}

/// One source file below a `res` folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResFile {
    pub path: PathBuf,
    /// For example `drawable-night-v24`.
    pub folder: String,
    pub name: String,
}

impl ResFile {
    /// The name aapt2 gives to the compiled file: `values-nl_strings.arsc.flat`, `layout_main.xml.flat`.
    pub fn flat_name(&self) -> String {
        match self.name.strip_suffix(".xml") {
            Some(stem) if self.is_values() => format!("{}_{stem}.arsc.flat", self.folder),
            _ => format!("{}_{}.flat", self.folder, self.name),
        }
    }
    pub fn kind(&self) -> &str {
        self.folder.split('-').next().unwrap()
    }
    pub fn is_values(&self) -> bool {
        self.kind() == "values"
    }
}

const FOLDERS: &[&str] = &[
    "anim", "animator", "color", "drawable", "font", "interpolator", "layout", "menu", "mipmap", "navigation", "raw", "transition", "values", "xml",
];

/// The files of a `res` folder in name order, with the rules for names checked as Android's build checks them.
pub fn list_res(res: &Path) -> Result<Vec<ResFile>> {
    let mut out = Vec::new();
    for (rel, path) in crate::walk(res, &packaging::is_ignored)? {
        if crate::locale::is_resources_properties(&rel) {
            continue;
        }
        let mut parts = rel.split('/');
        let (folder, name) = match (parts.next(), parts.next(), parts.next()) {
            (Some(f), Some(n), None) => (f.to_string(), n.to_string()),
            (_, None, _) => return Err(Error::at(&path, "a resource file must lie in a folder such as values or drawable")),
            _ => return Err(Error::at(&path, "folders inside a resource folder are not supported by Android")),
        };
        let file = ResFile { path, folder, name };
        check_name(&file)?;
        out.push(file);
    }
    Ok(out)
}

fn check_name(f: &ResFile) -> Result<()> {
    let fail = |m: String| Err(Error::at(&f.path, m));
    let kind = f.kind();
    if !FOLDERS.contains(&kind) {
        return fail(format!("\"{}\" is not a kind of resource folder; Android knows {}", kind, FOLDERS.join(", ")));
    }
    let lower = f.name.to_ascii_lowercase();
    let allowed: &[&str] = match kind {
        "raw" => &[""],
        "drawable" | "mipmap" => &[".xml", ".png", ".9.png", ".gif", ".jpg", ".jpeg", ".webp", ".heif", ".heic", ".avif", ".bmp"],
        "font" => &[".xml", ".ttf", ".otf", ".ttc"],
        "xml" => &[".xml", ".xsd"],
        _ => &[".xml"],
    };
    if !allowed.iter().any(|e| lower.ends_with(e)) {
        return fail(format!("a file in {} must end in {}", f.folder, allowed.join(" or ")));
    }
    if f.is_values() {
        return Ok(()); // the file's name is not the name of a resource
    }
    let stem = stem(&f.name);
    if let Some(c) = stem.chars().find(|c| !matches!(c, 'a'..='z' | '0'..='9' | '_')) {
        return fail(format!("'{c}' is not allowed in the name of a resource file: only a-z, 0-9 and _"));
    }
    if !stem.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') {
        return fail("the name of a resource file must start with a letter".into());
    }
    if JAVA_WORDS.contains(&stem) {
        return fail(format!("\"{stem}\" is a word of the Java language and cannot be the name of a resource"));
    }
    Ok(())
}

/// The resource name of a file: everything up to the first dot.
pub(crate) fn stem(name: &str) -> &str {
    name.split('.').next().unwrap()
}

const JAVA_WORDS: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const", "continue", "default", "do", "double",
    "else", "enum", "extends", "false", "final", "finally", "float", "for", "goto", "if", "implements", "import", "instanceof", "int",
    "interface", "long", "native", "new", "null", "package", "private", "protected", "public", "return", "short", "static", "strictfp",
    "super", "switch", "synchronized", "this", "throw", "throws", "transient", "true", "try", "void", "volatile", "while",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn file(folder: &str, name: &str) -> ResFile {
        ResFile { path: format!("res/{folder}/{name}").into(), folder: folder.into(), name: name.into() }
    }

    #[test]
    fn names() {
        assert_eq!(file("values-nl", "strings.xml").flat_name(), "values-nl_strings.arsc.flat");
        assert_eq!(file("drawable-v24", "a.9.png").flat_name(), "drawable-v24_a.9.png.flat");
        assert!(check_name(&file("drawable", "ic_a.xml")).is_ok() && check_name(&file("raw", "keep")).is_ok());
        for (f, n) in [("drawable", "Ic.xml"), ("drawable", "a.svg"), ("layout", "class.xml"), ("layouts", "a.xml"), ("menu", "1a.xml")] {
            let e = check_name(&file(f, n)).unwrap_err();
            assert!(e.0.starts_with(&format!("res/{f}/{n}: ")), "{e}");
        }
    }

    #[test]
    fn only_busy_executables_are_retried_and_retries_are_bounded() {
        use std::io::ErrorKind::{ExecutableFileBusy, PermissionDenied};
        let mut attempts = 0;
        let result = retry_busy(|| {
            attempts += 1;
            if attempts < 3 { Err(ExecutableFileBusy.into()) } else { Ok(42) }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 3);
        for (kind, expected) in [(PermissionDenied, 1), (ExecutableFileBusy, 9)] {
            let mut attempts = 0;
            let error = retry_busy::<()>(|| { attempts += 1; Err(kind.into()) }).unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(attempts, expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exec_recovers_when_a_writer_releases_the_program() {
        let exe = temp_beside(&std::env::current_exe().unwrap());
        std::fs::copy("/bin/true", &exe).unwrap();
        let mut writer = Some(std::fs::OpenOptions::new().write(true).open(&exe).unwrap());
        let mut command = Command::new(&exe);
        let mut attempts = 0;
        let mut child = retry_busy(|| {
            attempts += 1;
            let result = command.spawn();
            drop(writer.take());
            result
        }).unwrap();
        assert!(child.wait().unwrap().success());
        std::fs::remove_file(exe).unwrap();
        assert!(attempts >= 2);
    }

    #[test]
    fn missing_program_is_named() {
        let e = Aapt2::new(Path::new("/nonexistent/aapt2"), 1).run("c", &["x".into()]).unwrap_err();
        assert!(e.0.contains("/nonexistent/aapt2") && e.0.contains("cannot start"), "{e}");
    }

    #[test]
    fn list_res_ignores_resources_properties_only() {
        let dir = std::env::temp_dir().join(format!("tandoor-aapt2-resprops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("values")).unwrap();
        std::fs::write(dir.join("values/strings.xml"), "<resources/>").unwrap();
        std::fs::write(dir.join("resources.properties"), "unqualifiedResLocale=en-US\n").unwrap();
        let files = list_res(&dir).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].folder, "values");
        std::fs::write(dir.join("stray.txt"), "bad").unwrap();
        assert!(list_res(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
