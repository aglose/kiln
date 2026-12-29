//! Axiomatic 0.14 classpaths.tsv for local `axiom run`. No selection or baseline is implied.
use crate::{engine::{Engine, Res}, files::{list, unique}};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::OpenOptionsExt, path::{Path, PathBuf}};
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
    pub fn export_axiom(&self, path: &Path, tests: &[&Module], launches: &BTreeMap<String, Launch>) -> Res {
        if tests.is_empty() || tests.len() != launches.len() { return Err(INCOMPLETE.into()); }
        let mut rows = BTreeMap::new();
        for t in tests {
            let run = launches.get(&t.path).ok_or(INCOMPLETE)?;
            let m = self.module(t.tests.as_deref().ok_or(INCOMPLETE)?)?;
            let project = field(m.project_path())?;
            let target = m.kotlin.kmp.as_ref().map(|k| (k.target, k.target_name.as_str(), k.host_test));
            let name = task(m.kind, &self.variant(m).name, target)?;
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
}
