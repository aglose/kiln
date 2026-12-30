//! Axiomatic 0.14 classpaths.tsv for local `axiom run`. No selection or baseline is implied.
use crate::{engine::{Engine, Res}, files::{list, unique}};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Write, os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt}, path::{Path, PathBuf}};
use tandoor_resolve::net::base64;
use tandoor_xdl::project::{upper, Module, ModuleKind, Testing};

pub struct Launch {
    cp: Vec<PathBuf>,
    heap: String,
    flags: Vec<String>,
    props: String,
}

impl Launch {
    // Reject unsupported options before passing them to Java, which may echo them on error.
    pub fn prepare(t: &Module, cp: &[PathBuf], args: &[String], platform: bool) -> Res<Self> {
        unfiltered(&t.testing)?;
        if t.features.paparazzi || t.features.roborazzi { return Err(UNSUPPORTED.into()); }
        let (heap, args) = args.split_first().ok_or(INCOMPLETE)?;
        let heap = field(heap.strip_prefix("-Xmx").ok_or(INCOMPLETE)?)?.to_owned();
        let framework = if platform { "platform" } else { "junit4" };
        let mut flags = vec![format!("testFramework={framework}"), format!("forkEvery={}", t.testing.fork_every)];
        let props = arguments(args, &mut flags)?;
        Ok(Self { cp: cp.to_vec(), heap, flags, props })
    }
}

const INCOMPLETE: &str = "incomplete or invalid Axiom launch or classpath";
const UNSUPPORTED: &str = "Axiom export cannot reproduce these test settings";
const DESTINATION: &str = "--export-axiom requires a new local file with no .env sidecar";

pub fn check_destination(path: &Path) -> Res {
    let mut sidecar = path.as_os_str().to_owned();
    sidecar.push(".env");
    for p in [path, Path::new(&sidecar)] {
        if !matches!(p.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            return Err(DESTINATION.into());
        }
    }
    Ok(())
}

// Publish only a complete file. A hard link, unlike rename, cannot clobber an existing name.
fn publish(path: &Path, contents: &[u8]) -> Res {
    check_destination(path)?;
    let tmp = path.with_file_name(format!(".{}.tmp", unique()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(&tmp).map_err(|_| DESTINATION)?;
    let result = file.write_all(contents).and_then(|_| file.sync_all())
        .and_then(|_| fs::hard_link(&tmp, path));
    let _ = fs::remove_file(tmp);
    result.map_err(|_| DESTINATION.into())
}

fn field(value: &str) -> Res<&str> {
    if value.trim().is_empty() || value.contains(char::is_control) { return Err(INCOMPLETE.into()); }
    Ok(value)
}

fn absolute(path: &Path) -> Res<&str> {
    if !path.is_absolute() { return Err(INCOMPLETE.into()); }
    field(path.to_str().ok_or(INCOMPLETE)?)
}

fn task(kind: ModuleKind, variant: &str, target: Option<(&str, &str, bool)>) -> Res<String> {
    use ModuleKind::*;
    match (kind, target) {
        (JvmLibrary, None) => Ok("test".into()),
        (JvmLibrary, Some(("jvm", name, false))) => Ok(format!("{}Test", field(name)?)),
        (AndroidLibrary, Some(("android", "android", true))) => Ok("testAndroidHostTest".into()),
        (AndroidApplication | AndroidLibrary, None | Some(("android", "android", false))) =>
            Ok(format!("test{}UnitTest", upper(field(variant)?))),
        _ => Err(UNSUPPORTED.into()),
    }
}

fn unfiltered(t: &Testing) -> Res {
    if [&t.include_classes, &t.exclude_classes, &t.include_tests, &t.exclude_tests, &t.include_tags,
        &t.exclude_tags, &t.include_categories, &t.exclude_categories].iter().any(|v| !v.is_empty()) {
        return Err("Axiom export requires unfiltered test modules".into());
    }
    Ok(())
}

// Keep JVM arguments in launch order. Axiom expects properties separately, sorted by name.
// Reject overrides that could replace the worker, select a different class path or be silently dropped.
fn arguments(args: &[String], launch: &mut Vec<String>) -> Res<String> {
    let mut props = BTreeMap::new();
    for arg in args {
        field(arg)?;
        if let Some(pair) = arg.strip_prefix("-D") {
            let (key, value) = pair.split_once('=').ok_or(UNSUPPORTED)?;
            if key.trim().is_empty() || key.starts_with("axiom.") || key == "java.class.path"
                || props.insert(key, value).is_some() { return Err(UNSUPPORTED.into()); }
        } else if matches!(arg.as_str(), "-ea" | "-XX:TieredStopAtLevel=1" | "-XX:+UseSerialGC")
            || arg.starts_with("--add-opens=") || arg.starts_with("--add-exports=") {
            launch.push(format!("jvmArg={arg}"));
        } else { return Err(UNSUPPORTED.into()); }
    }
    let text = props.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
    Ok(base64(text.as_bytes()))
}

impl Engine {
    pub fn axiom_task(&self, m: &Module) -> Res<String> {
        let target = m.kotlin.kmp.as_ref().map(|k| (k.target, k.target_name.as_str(), k.host_test));
        task(m.kind, &self.variant(m).name, target)
    }

    pub fn export_axiom(&self, path: &Path, tests: &[&Module], launches: &BTreeMap<String, Launch>) -> Res {
        if tests.is_empty() || tests.len() != launches.len() { return Err(INCOMPLETE.into()); }
        let mut rows = BTreeMap::new();
        for t in tests {
            let run = launches.get(&t.path).ok_or(INCOMPLETE)?;
            let m = self.module(t.tests.as_deref().ok_or(INCOMPLETE)?)?;
            let project = field(m.project_path())?;
            let name = self.axiom_task(m)?;
            let dir = self.p.root.join(&m.dir);
            let java = self.java.join("bin/java");
            let at = self.at(&t.path);
            let tmp = at.join("tmp");
            if !dir.is_dir() || !java.is_file() { return Err(INCOMPLETE.into()); }
            // The native runner removes its temporary directory at the end of every run.
            fs::create_dir_all(&tmp).map_err(|_| INCOMPLETE)?;
            let mut launch = vec![
                format!("workingDir={}", absolute(&dir)?),
                format!("javaExecutable={}", absolute(&java)?),
                format!("tmpDir={}", absolute(&tmp)?),
            ];
            let cp = classpath(&run.cp, &at, &mut launch)?;
            launch.extend_from_slice(&run.flags);
            let (heap, props) = (&run.heap, &run.props);
            let encoded = base64(launch.join("\n").as_bytes());
            let row = format!("{project}\t{name}\t{}\t{cp}\t{props}\t{heap}\t{encoded}\n", absolute(&dir)?);
            if rows.insert((project, name), row).is_some() { return Err(INCOMPLETE.into()); }
        }
        publish(path, rows.into_values().collect::<String>().as_bytes())
    }
}

fn classpath(cp: &[PathBuf], at: &Path, launch: &mut Vec<String>) -> Res<String> {
    let mut paths = Vec::new();
    for path in cp {
        let value = absolute(path)?;
        if value.contains(':') || !(path.is_dir() || path.is_file()) { return Err(INCOMPLETE.into()); }
        paths.push(value);
    }
    let mut found = false;
    for root in crate::test::discovery_roots(at) {
        if !cp.contains(&root) { return Err(INCOMPLETE.into()); }
        found |= !list(&root, &|n| n.ends_with(".class")).is_empty();
        launch.push(format!("testClassesDir={}", absolute(&root)?));
    }
    if !found { return Err(INCOMPLETE.into()); }
    Ok(paths.join(":"))
}

// Axiom 0.14 indexes build/classes, but silently sees zero classes under
// the usual .tandoor tree. The output may not exist before the first build.
pub fn check_output(root: &Path, out: &Path) -> Res {
    const ERROR: &str = "--capture-axiom requires an absolute TANDOOR_OUT under this project's build/classes. Set TANDOOR_OUT=$PWD/build/classes/tandoor at the project root and keep it for prepare-axiom";
    let root = root.canonicalize().map_err(|_| ERROR)?;
    if !out.is_absolute() || out.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(ERROR.into());
    }
    for dir in out.ancestors() {
        if dir.ends_with("build/classes") {
            let project = dir.parent().and_then(Path::parent).ok_or(ERROR)?;
            if project.canonicalize().ok().as_ref() == Some(&root)
                && !out.ancestors().take_while(|p| *p != project).any(Path::is_symlink) {
                return Ok(());
            }
        }
    }
    Err(ERROR.into())
}

const NEW_DIR: &str = "--capture-axiom requires a new directory under an existing local directory";
const HOME: &str = "--axiom-home requires a trusted distribution with libexec/axiom-agent-all.jar and libexec/axiom-boot.jar";
const MISSING: &str = "incomplete Axiom recording or test identities do not match JUnit results";

fn encode(value: &str) -> String {
    base64(value.as_bytes()).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn private_dir(path: &Path) -> Res {
    fs::DirBuilder::new().mode(0o700).create(path).map_err(|_| NEW_DIR.into())
}

#[derive(Debug)]
pub struct Capture {
    destination: PathBuf,
    staging: PathBuf,
    agent: String,
}

impl Drop for Capture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.staging); }
}

impl Capture {
    pub fn new(destination: &Path, home: &Path) -> Res<Self> {
        let lib = home.join("libexec").canonicalize().map_err(|_| HOME)?;
        let jar = lib.join("axiom-agent-all.jar");
        let boot = lib.join("axiom-boot.jar");
        if !jar.is_file() || !boot.is_file() || absolute(&lib)?.contains([',', '=']) { return Err(HOME.into()); }
        let agent = format!("-javaagent:{}=boot={}", absolute(&jar)?, absolute(&boot)?);
        if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            return Err(NEW_DIR.into());
        }
        let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
            .canonicalize().map_err(|_| NEW_DIR)?;
        let destination = parent.join(destination.file_name().ok_or(NEW_DIR)?);
        if absolute(&destination)?.contains(',') { return Err(NEW_DIR.into()); }
        let staging = parent.join(format!(".axiom-{}", unique()));
        private_dir(&staging)?;
        let capture = Self { destination, staging, agent };
        private_dir(&capture.staging.join("witnesses"))?;
        Ok(capture)
    }

    pub fn manifest(&self) -> PathBuf { self.staging.join("classpaths.tsv") }

    pub fn record(&self, dir: &Path, name: &str, module: &str) -> Res<Recording> {
        let directory = absolute(dir)?.to_owned();
        let identity = encode(&format!("{directory}\n{name}"));
        let id = blake3::hash(module.as_bytes());
        let file = self.staging.join("witnesses").join(format!("{id}.jsonl"));
        let agent = format!("{},out={},isolation=class,taskB64={identity}", self.agent, absolute(&file)?);
        publish(&file, b"")?;
        Ok(Recording { file, directory, name: name.into(), agent })
    }

    // Reserve the final name exclusively, including against concurrent captures.
    // The manifest is the last link, after the complete witness directory.
    pub fn publish(&self, recordings: &[Option<Recording>], outcomes: &[crate::test::Outcome]) -> Res {
        if recordings.is_empty() || recordings.len() != outcomes.len() { return Err(MISSING.into()); }
        let witnesses = self.staging.join("witnesses");
        // Only the requested tasks can contribute witnesses. Reject links, extra files
        // and incomplete sets before reading data or changing permissions.
        let mut expected: BTreeSet<_> = recordings.iter().flatten().map(|r| r.file.clone()).collect();
        if expected.len() != outcomes.len() { return Err(MISSING.into()); }
        let mut lists: BTreeSet<_> = expected.iter().map(|f| f.with_extension("jsonl.loads")).collect();
        for entry in fs::read_dir(&witnesses).map_err(|_| MISSING)? {
            let entry = entry.map_err(|_| MISSING)?;
            let path = entry.path();
            if !entry.file_type().map_err(|_| MISSING)?.is_file() { return Err(MISSING.into()); }
            // Since 0.14.2 the agent also lists the classes each JVM loaded, beside its witnesses.
            if lists.remove(&path) { fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|_| MISSING)?; }
            else if !expected.remove(&path) { return Err(MISSING.into()); }
        }
        if !expected.is_empty() { return Err(MISSING.into()); }
        for (r, o) in recordings.iter().zip(outcomes) {
            if o.same { return Err(MISSING.into()); }
            let r = r.as_ref().ok_or(MISSING)?;
            fs::set_permissions(&r.file, fs::Permissions::from_mode(0o600)).map_err(|_| MISSING)?;
            r.finish(&o.cases)?;
        }
        private_dir(&self.destination)?;
        let target = self.destination.join("witnesses");
        let manifest = self.destination.join("classpaths.tsv");
        let result = fs::rename(&witnesses, &target).map_err(|_| NEW_DIR.to_string()).and_then(|_| {
            let linked = check_destination(&manifest)
                .and_then(|_| fs::hard_link(self.manifest(), &manifest).map_err(|_| NEW_DIR.to_string()));
            if linked.is_err() { let _ = fs::rename(&target, &witnesses); }
            linked
        });
        if result.is_err() { let _ = fs::remove_dir(&self.destination); }
        result
    }
}

#[derive(Clone)]
pub struct Recording {
    pub agent: String,
    file: PathBuf,
    directory: String,
    name: String,
}

impl Recording {
    // The native runner supplies the result ledger. A witness cannot create a passing result.
    fn finish(&self, cases: &[crate::test::Case]) -> Res {
        use std::io::{BufRead, BufReader};
        #[derive(serde::Deserialize)]
        struct Witness { test: String, task_dir: String, task_name: String, passed: bool, capture_v: u32 }

        let mut ledger = format!("AXIOM1\t{}\t{}\n", encode(&self.directory), encode(&self.name));
        if cases.is_empty() { return Err(MISSING.into()); }
        let mut remaining = BTreeMap::new();
        for c in cases {
            if c.how != crate::test::How::Passed { return Err(MISSING.into()); }
            let id = format!("{}#{}", c.class, c.name);
            ledger += &format!("SUCCESS\t{}\n", encode(&id));
            // Jupiter's default display name includes (), while its listener reports the method.
            let key = id.strip_suffix("()").unwrap_or(&id);
            *remaining.entry(key.to_owned()).or_insert(0usize) += 1;
        }
        ledger += &format!("END\t{}\n", cases.len());
        let file = fs::File::open(&self.file).map_err(|_| MISSING)?;
        for row in BufReader::new(file).lines() {
            let w: Witness = serde_json::from_str(&row.map_err(|_| MISSING)?).map_err(|_| MISSING)?;
            if !w.passed || w.capture_v != 5 || w.task_dir != self.directory || w.task_name != self.name {
                return Err(MISSING.into());
            }
            let count = remaining.get_mut(&w.test).ok_or(MISSING)?;
            *count = count.checked_sub(1).ok_or(MISSING)?;
        }
        if remaining.values().any(|&n| n != 0) { return Err(MISSING.into()); }
        let identity = encode(&format!("{}\n{}", self.directory, self.name));
        publish(&self.file.with_extension("jsonl.expected"), format!("EXPECTED\t{identity}\tREQUESTED").as_bytes())?;
        publish(&self.file.with_extension("jsonl.gradle"), ledger.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn gradle_task_names() {
        use ModuleKind::*;
        assert_eq!(task(JvmLibrary, "", None).unwrap(), "test");
        assert_eq!(task(JvmLibrary, "", Some(("jvm", "desktop", false))).unwrap(), "desktopTest");
        assert_eq!(task(AndroidApplication, "demoDebug", None).unwrap(), "testDemoDebugUnitTest");
        assert_eq!(task(AndroidLibrary, "debug", Some(("android", "android", true))).unwrap(), "testAndroidHostTest");
        assert!(task(AndroidLibrary, "", None).is_err());
        assert!(task(JvmLibrary, "", Some(("ios", "ios", false))).is_err());
        assert!(task(AndroidTest, "debug", None).is_err());
    }

    #[test]
    fn preserves_flags_and_sorts_properties() {
        let args = ["-Dz=last", "-ea", "-Da=one=two", "--add-opens=java.base/java.io=ALL-UNNAMED"].map(String::from);
        let mut flags = vec![];
        assert_eq!(arguments(&args, &mut flags).unwrap(), base64(b"a=one=two\nz=last"));
        assert_eq!(flags, ["jvmArg=-ea", "jvmArg=--add-opens=java.base/java.io=ALL-UNNAMED"]);
        for invalid in ["-Dz=private", "-Daxiom.key=private", "-Dk=private\njvmArg=x", "-D=private", "-Xmx2g", "-javaagent:private", "@private"] {
            let error = arguments(&["-Dz=one".into(), invalid.into()], &mut vec![]).unwrap_err();
            assert!(!error.contains("private"));
        }
        let mut config = Testing::default();
        assert!(unfiltered(&config).is_ok());
        config.exclude_tags.push("slow".into());
        assert!(unfiltered(&config).is_err());
    }

    #[test]
    fn requires_real_test_classes_and_ordered_complete_classpath() {
        let dir = std::env::temp_dir().join(unique());
        let root = dir.join("kotlin");
        let dep = dir.join("dependency with spaces.jar");
        fs::create_dir_all(&root).unwrap();
        let generated = dir.join("kapt/classes");
        fs::create_dir_all(&generated).unwrap();
        fs::write(generated.join("Helper.class"), []).unwrap();
        let cp = [dep.clone(), root.clone(), generated.clone()];
        fs::write(&dep, []).unwrap();
        assert!(classpath(&cp, &dir, &mut vec![]).is_err());
        fs::write(root.join("Foo.class"), []).unwrap();
        let mut launch = vec![];
        assert_eq!(classpath(&cp, &dir, &mut launch).unwrap(), format!("{}:{}:{}", dep.display(), root.display(), generated.display()));
        assert_eq!(launch, [format!("testClassesDir={}", root.display())]);
        assert!(classpath(&cp[..1], &dir, &mut vec![]).is_err());
        fs::remove_file(dep).unwrap();
        assert!(classpath(&cp, &dir, &mut vec![]).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_no_clobber_and_no_sidecar() {
        let dir = std::env::temp_dir().join(unique());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("manifest");
        let sidecar = dir.join("manifest.env");
        symlink(dir.join("missing"), &sidecar).unwrap();
        assert!(publish(&path, b"first").is_err());
        assert!(!path.exists());
        fs::remove_file(sidecar).unwrap();
        publish(&path, b"first").unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(publish(&path, b"second").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn capture_requires_a_project_class_tree() {
        let root = std::env::temp_dir().join(unique());
        fs::create_dir(&root).unwrap();
        assert!(check_output(&root, &root.join("build/classes/tandoor")).is_ok());
        for invalid in [PathBuf::from("build/classes/tandoor"), root.join(".tandoor"),
            root.join("build/classes/../other"), root.join("nested/build/classes/tandoor")] {
            assert!(check_output(&root, &invalid).is_err());
        }
        symlink(root.join("external"), root.join("build")).unwrap();
        assert!(check_output(&root, &root.join("build/classes/tandoor")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    fn capture_fixture() -> (PathBuf, Capture, Recording, crate::test::Outcome) {
        use crate::test::{Case, How, Outcome};
        let dir = std::env::temp_dir().join(unique());
        let lib = dir.join("libexec");
        fs::create_dir_all(&lib).unwrap();
        let destination = dir.join("capture");
        assert!(Capture::new(&destination, &dir).is_err());
        for jar in ["axiom-agent-all.jar", "axiom-boot.jar"] { fs::write(lib.join(jar), []).unwrap(); }
        let capture = Capture::new(&destination, &dir).unwrap();
        let record = capture.record(Path::new("/repo/app"), "test", ":app@test").unwrap();
        let cases = vec![Case { class: "C".into(), name: "method()".into(), how: How::Passed,
            ms: 0, message: String::new(), trace: String::new() }];
        let out = Outcome { module: ":app".into(), cases, seconds: 0.0, same: false, xml: dir.clone() };
        (dir, capture, record, out)
    }

    const ROW: &str = r#"{"test":"C#method","passed":true,"task_dir":"/repo/app","task_name":"test","capture_v":5}"#;

    #[test]
    fn ledger_comes_from_the_runner_and_requires_matching_witnesses() {
        let (dir, capture, record, out) = capture_fixture();
        let file = record.file.clone();
        let recordings = [Some(record)];
        let outcomes = [out];
        publish(&capture.manifest(), b"manifest").unwrap();
        for bad in [String::new(), "{".into(), ROW.replace("true", "false"), ROW.replace("/app", "/other"),
                    ROW.replace("method", "wrong"), format!("{ROW}\n{ROW}")] {
            fs::write(&file, bad).unwrap();
            assert!(capture.publish(&recordings, &outcomes).is_err());
            assert!(!capture.destination.exists());
        }
        fs::write(&file, ROW).unwrap();
        let stale = file.with_file_name("other.jsonl");
        fs::write(&stale, ROW).unwrap();
        assert!(capture.publish(&recordings, &outcomes).is_err());
        fs::remove_file(stale).unwrap();
        // A list of loaded classes belongs to one recorded task and is a plain file.
        let list = file.with_extension("jsonl.loads");
        for other in [file.with_file_name("other.jsonl.loads"), file.with_extension("jsonl.more")] {
            fs::write(&other, "S\t1\n").unwrap();
            assert!(capture.publish(&recordings, &outcomes).is_err());
            fs::remove_file(other).unwrap();
        }
        symlink(&file, &list).unwrap();
        assert!(capture.publish(&recordings, &outcomes).is_err());
        fs::remove_file(&list).unwrap();
        fs::write(&list, "S\t1\nE\t1\t0\n").unwrap();
        fs::set_permissions(&list, fs::Permissions::from_mode(0o644)).unwrap();
        capture.publish(&recordings, &outcomes).unwrap();
        let dest = &capture.destination;
        let witness = dest.join("witnesses").join(file.file_name().unwrap());
        assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(witness.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let list = witness.with_extension("jsonl.loads");
        assert_eq!(list.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(list).unwrap(), "S\t1\nE\t1\t0\n");
        assert_eq!(fs::read_to_string(witness.with_extension("jsonl.gradle")).unwrap(),
            "AXIOM1\tL3JlcG8vYXBw\tdGVzdA\nSUCCESS\tQyNtZXRob2QoKQ\nEND\t1\n");
        assert_eq!(fs::read_to_string(witness.with_extension("jsonl.expected")).unwrap(),
            "EXPECTED\tL3JlcG8vYXBwCnRlc3Q\tREQUESTED");
        assert!(Capture::new(dest, &dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_publication_rolls_back_only_the_new_directory() {
        for raced in [false, true] {
            let (dir, capture, record, out) = capture_fixture();
            let dest = &capture.destination;
            fs::write(&record.file, ROW).unwrap();
            if raced {
                private_dir(dest).unwrap();
                fs::write(dest.join("existing"), b"keep").unwrap();
                publish(&capture.manifest(), b"manifest").unwrap();
            }
            // Without the race the missing staged manifest forces the last link to fail.
            assert!(capture.publish(&[Some(record)], &[out]).is_err());
            assert!(!dest.join("classpaths.tsv").exists());
            assert!(!dest.join("witnesses").exists());
            if raced { assert_eq!(fs::read(dest.join("existing")).unwrap(), b"keep"); }
            else { assert!(!dest.exists()); }
            let staging = capture.staging.clone();
            drop(capture);
            assert!(!staging.exists());
            fs::remove_dir_all(dir).unwrap();
        }
    }
}
