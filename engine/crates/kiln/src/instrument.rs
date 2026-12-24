//! An instrumented test is a second application. It compiles against the first,
//! but Android loads the target's code from its own APK when the runner starts.
use crate::{engine::{Engine, Res}, files, lock::{key, Lock}, server::Out, How};
use kiln_xdl::project::{Bucket, Features, Module, ModuleKind, On, Scope};
use std::{collections::BTreeSet, path::{Path, PathBuf}, process::Command, sync::Arc};

pub fn target(m: &Module) -> Option<&str> {
    if m.kind != ModuleKind::AndroidApplication { return None; }
    m.android.as_ref()?.tested_app.as_deref()
}

pub fn runner(m: &Module) -> Res<&str> {
    let name = m.testing.runner.as_deref().ok_or("set testing.device.runner and include its library in testDependencies.device")?;
    if !valid_name(name) { return Err("invalid instrumentation runner".into()); }
    Ok(name)
}

fn valid_name(name: &str) -> bool {
    name.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')))
}

pub fn manifest(package: &str, runner: &str) -> Res<String> {
    if !valid_name(package) || !valid_name(runner) { return Err("invalid instrumentation target or runner".into()); }
    Ok(format!(r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application android:debuggable="true" android:testOnly="true"/>
    <instrumentation android:name="{runner}" android:targetPackage="{package}"/>
</manifest>
"#))
}

// adb shell joins its arguments with spaces before passing them to the
// device shell. Quote each token, including embedded apostrophes.
fn shell_word(value: &str) -> Res<String> {
    if value.contains('\0') { return Err("invalid NUL in instrumentation argument".into()); }
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

fn tests(m: &Module, variant: &kiln_xdl::project::Variant) -> Res<Module> {
    let mut t = m.clone();
    t.path.push_str("@androidTest");
    let a = t.android.as_mut().ok_or("device tests need an Android application")?;
    a.tested_app = Some(m.path.clone());
    t.testing = a.device_for(variant, &m.testing);
    let namespace = t.testing.test_namespace.clone().unwrap_or_else(|| format!("{}.test", a.namespace));
    if namespace == a.namespace || !valid_name(&namespace) { return Err("invalid or conflicting test namespace".into()); }
    a.namespace = namespace;
    a.build_config = None;
    t.kotlin.module_name = Some(format!("{}_androidTest", crate::compile::name(m)));
    t.dependencies.retain(|d| d.scope == Scope::Device);
    t.features = Features { compose: m.features.compose.clone(), kotlin_serialization: m.features.kotlin_serialization,
        parcelize: m.features.parcelize, ..Default::default() };
    Ok(t)
}

pub fn in_lock(lock: &Lock, app: &str, variant: &str) -> bool {
    lock.list(&key("compile", &format!("{app}@androidTest"), variant)).first().is_some_and(|n| n == app)
}

/// Do not put a second copy of a target class, resource or manifest in the test APK.
pub fn split(lock: &mut Lock, app: &str, variant: &str) -> Res {
    let test = format!("{app}@androidTest");
    let runtime = lock.list(&key("runtime", app, variant));
    let mut supplied = runtime.iter().cloned().collect::<BTreeSet<_>>();
    supplied.insert(app.into());
    let id = |n: &str| n.split_once(':').and_then(|(group, tail)| {
        let (name, _) = tail.split_once(':')?;
        Some(format!("{group}:{name}"))
    });
    let coordinates: BTreeSet<_> = runtime.iter().filter(|n| !n.starts_with([':', '.'])).filter_map(|n| id(n)).collect();
    for n in lock.list(&key("runtime", &test, variant)) {
        if !supplied.contains(n) && !n.starts_with([':', '.']) && id(n).is_some_and(|x| coordinates.contains(&x)) {
            return Err(format!("{app}: device tests select {n} but the app packages another version. Align the dependencies"));
        }
    }
    for kind in ["runtime", "manifests"] {
        if let Some(list) = lock.lists.get_mut(&key(kind, &test, variant)) { list.retain(|n| !supplied.contains(n)); }
    }
    let mut compile = vec![app.to_string()];
    let mut seen = BTreeSet::from([app.to_string()]);
    // The test compiler resolves the target dependencies together with the
    // runner. Prepending the target graph would reintroduce older versions.
    for n in lock.list(&key("compile", &test, variant)).iter()
        .chain(lock.list(&key("compile", app, variant)).iter().filter(|n| n.starts_with("./"))) {
        if seen.insert(n.clone()) { compile.push(n.clone()); }
    }
    lock.lists.insert(key("compile", &test, variant), compile);
    Ok(())
}

// Inspect the whole list before changing the device. An install with -r could
// otherwise silently replace the target, runner, or an earlier helper.
fn check_helpers(aapt: &Path, helpers: &[PathBuf], app: &str, test: &str) -> Res {
    let mut packages = BTreeSet::new();
    for apk in helpers {
        let result = Command::new(aapt).args(["dump", "packagename"]).arg(apk).output().map_err(files::err(aapt))?;
        let package = String::from_utf8_lossy(&result.stdout).trim().to_owned();
        if !result.status.success() || !valid_name(&package) {
            return Err(format!("--helper-apk {}: cannot read APK package name: {}", apk.display(), String::from_utf8_lossy(&result.stderr).trim()));
        }
        if package == app || package == test || !packages.insert(package.clone()) {
            return Err(format!("--helper-apk {}: package {package} conflicts with the app, test APK or another helper", apk.display()));
        }
    }
    Ok(())
}

pub fn run(root: &Path, module: Option<&str>, how: &How, only: &[String], extra_helpers: &[PathBuf], assemble: bool, out: &Out) -> Res {
    for pattern in only {
        let (class, method) = pattern.split_once('#').map_or((pattern.as_str(), None), |(c,m)| (c, Some(m)));
        if !valid_name(class) || method.is_some_and(|m| !valid_name(m) || m.contains('.')) {
            return Err("--only needs a fully qualified class or Class#method".into());
        }
    }
    let _guard = crate::alone(root, out)?;
    let mut p = crate::load(root)?;
    let (name, variant) = crate::choose(&p, module, how)?;
    let m = p.module(&name).ok_or("missing target")?;
    if m.kind != ModuleKind::AndroidApplication { return Err("device-test needs an application module".into()); }
    let mut helpers = vec![];
    for helper in &m.testing.helpers {
        let On::File(file) = helper else {
            return Err("device-test needs prebuilt androidTestUtil APK files. Use Gradle for project or Maven helpers and Orchestrator".into());
        };
        helpers.push(root.join(&m.dir).join(file));
    }
    helpers.extend_from_slice(extra_helpers);
    if !assemble {
        for p in &mut helpers {
            if p.extension().is_none_or(|s| s != "apk") || !p.is_file() {
                return Err(format!("testing.device.helpers or --helper-apk needs an existing .apk file: {}", p.display()));
            }
            *p = std::path::absolute(&*p).map_err(files::err(p))?;
        }
    }
    if m.dependencies_in(Scope::Device, &variant).any(|d| d.bucket == Bucket::Ksp) {
        return Err("device-test cannot run device-test annotation processors".into());
    }
    let t = tests(m, &variant)?;
    runner(&t)?;
    let test = t.path.clone();
    let how = How { instrument: BTreeSet::from([(name.clone(), variant.name.clone())]), ..how.clone() };
    let lock = crate::locked(root, &mut p, &name, &variant.name, &how, out)?;
    let notes = crate::moving::warnings(&p, &lock, &variant.name)?;
    if p.module(&test).is_some() { return Err(format!("module path {test} is reserved for device tests")); }
    p.modules.push(t);
    p.modules.sort_by(|x,y| x.path.cmp(&y.path));
    let e = Engine::open(p, lock, variant, &name, Arc::new(files::Store::open()))?;
    e.notes.lock().unwrap().extend(notes);
    let (app, t) = (e.module(&name)?, e.module(&test)?);
    if e.unsigned(app) { return Err("device-test needs a signed application variant".into()); }
    if !e.debuggable(app) || e.minified(app)? || e.min_sdk(app) < 24 {
        return Err("device-test needs an unminified, debuggable variant with minSdk 24 or newer".into());
    }
    let results = e.at(&test).join("results");
    let xml = results.join("TEST-instrumentation.xml");
    let transcript = results.join("instrumentation.txt");
    if !assemble {
        files::remove(&xml)?;
        files::remove(&transcript)?;
    }
    if e.written(t).is_empty() {
        return Err(format!("{name}: no androidTest Java or Kotlin sources for {}", e.v.name));
    }
    let test_id = e.app_id(t)?.0;
    let runner = runner(t)?;
    if !valid_name(&test_id) { return Err("invalid test applicationId".into()); }
    e.fetch(&[app,t], how.offline)?;
    let build = |path: &str| e.build(path, false).map_err(|failures| failures.into_iter()
        .map(|(step, msg)| format!("{step}: {msg}")).collect::<Vec<_>>().join("\n"));
    let apk = build(&name)?.file;
    let test_apk = build(&test)?.file;
    let mut report = serde_json::json!({"ok":true, "apk":apk, "testApk":test_apk, "warnings": *e.notes.lock().unwrap()});
    if !how.json {
        for n in e.notes.lock().unwrap().iter() { out('o', &format!("warning: {n}")); }
        out('o', &format!("{}\n{}", apk.display(), test_apk.display()));
    }
    if !assemble {
        let mut extras = vec![];
        for (key, source) in &t.testing.runner_arguments {
            if key == "class" && !only.is_empty() { continue; }
            if key.is_empty() { return Err("empty instrumentation argument name".into()); }
            extras.push((shell_word(key)?, shell_word(&e.p.outside.text(source)?)?));
        }
        let adb = e.sdk_root()?.join("platform-tools/adb");
        let adb = crate::device::Adb { path: if adb.is_file() { &adb } else { Path::new("adb") }, serial: how.device.as_deref() };
        if !helpers.is_empty() {
            check_helpers(&e.aapt_file()?, &helpers, &e.app_id(app)?.0, &test_id)?;
            for helper in &helpers {
                adb.install(helper, true).map_err(|err| format!("--helper-apk {}: {err}", helper.display()))?;
            }
            report["helperApks"] = serde_json::json!(helpers);
        }
        adb.install(&apk, false)?;
        adb.install(&test_apk, true)?;
        let mut args = vec!["shell", "am", "instrument", "-w", "-r"];
        if t.testing.animations_disabled { args.push("--no-window-animation"); }
        for (key, value) in &extras { args.extend(["-e", key, value]); }
        let selector = format!("'{}'", only.join(","));
        if !only.is_empty() { args.extend(["-e", "class", &selector]); }
        let component = format!("'{test_id}/{runner}'");
        args.push(&component);
        let log = adb.run(&args, "instrument")?;
        files::put(&transcript, log.as_bytes())?;
        let cases = parse(&log).map_err(|e| format!("{e}\nSee {}", transcript.display()))?;
        let failed = cases.iter().filter(|c| matches!(c.status, -1 | -2)).count();
        let skipped = cases.iter().filter(|c| matches!(c.status, -3 | -4)).count();
        let passed = cases.len() - failed - skipped;
        files::put(&xml, junit(&cases, failed, skipped).as_bytes())?;
        report["ok"] = (failed == 0).into();
        report["passed"] = passed.into();
        report["failed"] = failed.into();
        report["skipped"] = skipped.into();
        report["xml"] = serde_json::json!(xml);
        report["failures"] = serde_json::json!(cases.iter().filter(|c| matches!(c.status, -1 | -2))
            .map(|c| serde_json::json!({"class": c.class, "name": c.name, "trace": c.trace})).collect::<Vec<_>>());
        if !how.json {
            for c in cases.iter().filter(|c| matches!(c.status,-1 | -2)) { out('e', &format!("{}#{}\n{}",c.class,c.name,c.trace)); }
            out('o', &format!("{passed} passed, {failed} failed, {skipped} skipped\n{}",xml.display()));
        }
    }
    if how.json { out('o', &report.to_string()); }
    if report["ok"] == true { Ok(()) } else { Err(String::new()) }
}

#[derive(Default, Debug)]
struct Case { class: String, name: String, status: i32, trace: String }

fn parse(log: &str) -> Res<Vec<Case>> {
    let mut cases = vec![];
    let mut case = Case::default();
    let (mut stack, mut finished, mut running) = (false, false, false);
    let mut count = None;
    for line in log.lines() {
        if let Some(field) = line.strip_prefix("INSTRUMENTATION_STATUS: ") {
            stack = false;
            if let Some((key, value)) = field.split_once('=') {
                match key {
                    "class" => case.class = value.into(),
                    "test" => case.name = value.into(),
                    "stack" => { stack = true; case.trace = value.into(); }
                    "numtests" => {
                        let n = value.parse::<usize>().map_err(|_| "bad instrumentation test count")?;
                        if count.replace(n).is_some_and(|prev| prev != n) { return Err("instrumentation test count changed".into()); }
                    }
                    "Error" => return Err(format!("instrumentation error: {value}")),
                    _ => {}
                }
            }
        } else if let Some(code) = line.strip_prefix("INSTRUMENTATION_STATUS_CODE: ") {
            stack = false;
            case.status = code.trim().parse().map_err(|_| "invalid instrumentation status")?;
            match case.status {
                1 if !running => running = true,
                2 => {}
                -4..=0 if (running || case.status < 0) && !case.class.is_empty() && !case.name.is_empty() => {
                    running = false;
                    cases.push(std::mem::take(&mut case));
                }
                _ => return Err(format!("unexpected instrumentation status: {line}")),
            }
        } else if let Some(code) = line.strip_prefix("INSTRUMENTATION_CODE: ") {
            finished = code.trim() == "-1";
        } else if line.starts_with("INSTRUMENTATION_FAILED") || line.starts_with("INSTRUMENTATION_RESULT: shortMsg=") {
            return Err(line.into());
        } else if stack {
            case.trace.push('\n');
            case.trace.push_str(line);
        }
    }
    if !finished || running || cases.is_empty() || count.is_some_and(|n| n != cases.len()) {
        return Err(format!("incomplete instrumentation run ({} completed, expected {count:?}):\n{}", cases.len(), log.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")));
    }
    Ok(cases)
}

fn junit(cases: &[Case], failed: usize, skipped: usize) -> String {
    let esc = |s: &str| s.chars().filter(|c| !c.is_control() || matches!(c,'\n'|'\t'|'\r')).collect::<String>()
        .replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;").replace('"',"&quot;");
    let mut text = format!("<testsuite name=\"instrumentation\" tests=\"{}\" failures=\"{failed}\" skipped=\"{skipped}\">\n", cases.len());
    for c in cases {
        text.push_str(&format!("  <testcase classname=\"{}\" name=\"{}\">",esc(&c.class),esc(&c.name)));
        if matches!(c.status, -1 | -2) { text.push_str(&format!("<failure>{}</failure>",esc(&c.trace))); }
        if matches!(c.status, -3 | -4) { text.push_str("<skipped/>"); }
        text.push_str("</testcase>\n");
    }
    text + "</testsuite>\n"
}

#[cfg(test)]
mod checks {
    use super::*;

    const START: &str = "INSTRUMENTATION_STATUS: class=p.Suite\nINSTRUMENTATION_STATUS: numtests=1\nINSTRUMENTATION_STATUS: test=example\nINSTRUMENTATION_STATUS_CODE: 1\n";
    const END: &str = "INSTRUMENTATION_CODE: -1\n";

    #[test]
    fn status_codes_and_multiline_failures() {
        for code in [-4, -3, -2, -1, 0] {
            let log = format!("{START}INSTRUMENTATION_STATUS: stack=expected <a&b>\n  at p.Suite\nINSTRUMENTATION_STATUS_CODE: {code}\n{END}");
            let cases = parse(&log.replace('\n', "\r\n")).unwrap();
            assert_eq!(cases[0].status, code);
            assert_eq!(cases[0].class, "p.Suite");
            assert_eq!(cases[0].name, "example");
            let xml = junit(&cases, usize::from(matches!(code, -1 | -2)), usize::from(code < -2));
            assert_eq!(xml.contains("<failure>expected &lt;a&amp;b&gt;\n  at p.Suite"), matches!(code, -1 | -2));
            assert_eq!(xml.contains("<skipped/>"), code < -2);
        }
    }

    #[test]
    fn an_aborted_or_empty_run_cannot_pass() {
        let passed = format!("{START}INSTRUMENTATION_STATUS_CODE: 0\n");
        for log in [END.to_string(), format!("{START}{END}"), passed.clone(),
            format!("{passed}INSTRUMENTATION_CODE: 0"), format!("{passed}INSTRUMENTATION_RESULT: shortMsg=Process crashed.\n{END}"),
            format!("{passed}{END}").replace("numtests=1", "numtests=2"), format!("{START}{passed}{END}")] {
            assert!(parse(&log).is_err(), "{log}");
        }
    }

    #[test]
    fn target_is_compile_only_and_versions_must_match() {
        let mut lock = Lock::default();
        let id = |kind| key(kind, ":app@androidTest", "demoDebug");
        lock.lists.insert(key("runtime", ":app", "demoDebug"), vec![":lib".into(), "g:shared:1".into()]);
        for kind in ["manifests", "runtime", "compile"] {
            lock.lists.insert(id(kind), vec![":lib".into(), "g:shared:1".into(), "g:test:1".into()]);
        }
        split(&mut lock, ":app", "demoDebug").unwrap();
        assert!(in_lock(&lock, ":app", "demoDebug"));
        assert!(!in_lock(&lock, ":app", "fullDebug"));
        assert_eq!(lock.list(&id("compile")), [":app", ":lib", "g:shared:1", "g:test:1"]);
        for kind in ["manifests", "runtime"] { assert_eq!(lock.list(&id(kind)), ["g:test:1"]); }
        lock.lists.insert(id("runtime"), vec!["g:shared:2".into()]);
        assert!(split(&mut lock, ":app", "demoDebug").is_err());
    }

    #[test]
    fn runner_arguments_are_single_shell_words() {
        assert_eq!(shell_word("it's $here").unwrap(), r"'it'\''s $here'");
        assert_eq!(shell_word("").unwrap(), "''");
        assert!(shell_word("a\0b").is_err());
    }

    #[test]
    fn only_component_names_reach_the_device_shell() {
        assert!(valid_name("p.Suite$Nested"));
        for bad in ["", "a.b'", "a..b", "a/b", "a b", "a\nb", "a;echo"] { assert!(!valid_name(bad)); }
    }
}
