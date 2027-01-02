mod aboutlibraries;
mod android_only;
mod archive;
mod arriving;
mod axiom;
mod bsp;
mod build;
mod build_key;
mod cache;
mod cmake;
mod compile;
mod compose;
mod compose_resources;
mod databinding;
mod device;
mod dex_warnings;
mod instrument;
mod edit;
mod engine;
mod features;
mod gaps;
mod files;
mod forks;
mod jvm;
mod lock;
mod ksp;
mod kmp;
mod kmp_edit;
mod konan_worker;
mod kotlin_history;
mod lint;
mod lint_keep;
mod licensee;
mod moving;
mod metro;
mod symbols;
mod native;
mod ndkbuild;
mod package;
mod paparazzi;
mod prefab;
mod maven_metadata;
mod publish;
mod release;
#[allow(dead_code)] mod reach;
mod sched;
mod server;
mod settings;
mod lookups;
mod verify;
mod shape;
mod solve;
mod sqldelight;
mod starlark;
mod steps;
mod style;
mod test;
mod worker;
mod why;
use engine::Engine;
use lock::Lock;
use server::Out;
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}, process::ExitCode, sync::Arc};

const HELP: &str = "\
tandoor benchmark [-p PROJECT] [--quick] [--variant NAME] [--module MODULE] [--rounds N] [--out DIR]
      compare a trusted Android checkout with Gradle in disposable copies (Python 3.9+).
tandoor build [MODULE | --module MODULE] [--target NAME]... [--klib | --framework] [--variant NAME] [--bundle] [--unsigned] [--runtime-classpath] [--steps] [--json] [--once] [--offline] [--locked]
      build an application or library; without a module, builds the application or all libraries when there is no app.
      --unsigned leaves the signature out and needs no key, whatever the build file says about signing. The file ends in -unsigned.
      --steps shows every step that ran, and why, and the threads and heap in use. --once keeps no process alive afterwards (also when CI is set).
      --runtime-classpath requires a single JVM application, --locked and --json, and in an imported project a current comparison. It lists the application JAR and its external runtime JARs in order.
      When the dependencies changed, Tandoor finds the libraries and writes tandoor.lock; with --locked, for CI, it refuses instead.
      Repeat --target to build multiple platforms of a KMP library. --klib skips Apple framework linking.
      --offline uses only what is on this machine.
      TANDOOR_STRICT_IMPORT=1 makes build, test, run, device-test, lint and publish reject stale imports and recorded gaps.
tandoor publish [MODULE | --module MODULE] [--variant NAME] [--group GROUP] [--artifact ARTIFACT] [--version VERSION] [--repo DIR|URL] [--steps] [--json] [--once] [--offline] [--locked]
      publish a JVM (.jar) or Android (.aar) library with POM, maven-metadata.xml, .sha256 and .md5 to Maven (default ~/.m2/repository).
      Set coordinates in XDL `publishing { group; artifact; version }` or on the command line.
      For HTTPS PUT, set TANDOOR_PUBLISH_USER and TANDOOR_PUBLISH_PASSWORD or TANDOOR_PUBLISH_TOKEN in the environment.
tandoor lint [MODULE] [--variant NAME] [--vital] [--json] [--offline] [--locked]
      check the application's sources with Android SDK lint. --vital checks only fatal issues
      TANDOOR_CMDLINE_TOOLS selects an installed SDK command-line tools version for lint (default: latest)
tandoor check-style [MODULE...] [--fix] [--steps] [--json] [--offline] [--locked]
      check the Kotlin sources with ktlint and detekt, in every module that has a `ktlint` or `detekt` block. Modules without
      problems and without changes are not checked again. --fix first lets ktlint correct what it can, and detekt with
      `autoCorrect true`. --variant selects the class path for `typeResolution true`
tandoor format [MODULE...] [--steps] [--json] [--offline] [--locked]
      let ktlint, and detekt with `autoCorrect true`, correct the Kotlin sources, and fail if they cannot correct everything
tandoor run [MODULE] [--variant NAME] [--device SERIAL] [--json] [--once] [--offline] [--locked]
      build an APK, install it with adb and start its launcher activity. Defaults to adb's selected device
tandoor device-test [MODULE...] [--variant NAME] [--device SERIAL | --assemble-only] [--orchestrator] [--helper-apk FILE] [--profile-output NEW_DIR [--keep-profile-inputs]] [--only CLASS[#METHOD]] [--locked] [--offline] [--json]
      build and run Android instrumentation tests for an application, library, or androidTest module, or only build with --assemble-only
      with --assemble-only --locked, list several modules to reuse the compiler. --json returns an array in argument order for multiple modules
      --profile-output saves AndroidX profiles from selected self-instrumenting tests. Use --only Class#method
      --keep-profile-inputs also saves the original dated reports under NEW_DIR/inputs/
      --orchestrator runs application tests in isolation with the declared androidx.test:orchestrator helper (1.5.0 or 1.6.1) and AndroidJUnitRunner
      declared helpers (files, Maven APKs, project apps) and repeated --helper-apk files are installed in order before the tests. Installed packages remain on the device after the run
tandoor build-test MODULE --locked [--variant NAME] [--again] [--json] [--once] [--offline]
      build MODULE, then run all host tests in the same invocation. Always exits without a server.
      --json returns the usual test report, or a build error if tests could not start.
tandoor test [MODULE...] [--target NAME] [--only PATTERN] [--again] [--define NAME=VALUE] [--export-axiom NEW_FILE | --capture-axiom NEW_DIR --axiom-home DIR] [--variant NAME] [--json] [--once] [--offline] [--locked]
      run the tests on this computer, those in src/test; without modules, all of them. Modules whose tests passed and see
      nothing new are not run again, unless --again says so. --only takes names such as FooTest, FooTest.saves or
      com.a.*, and may repeat. --define sets a property for this run, such as roborazzi.test.record=true
      --export-axiom writes a private local classpath manifest after successful unfiltered tests.
      --capture-axiom records fresh full suites with a trusted Axiom distribution supplied by --axiom-home.
      Set TANDOOR_OUT=$PWD/build/classes/tandoor at the project root for capture and prepare-axiom.
      The new private directory contains classpaths.tsv and witnesses/ for Axiom snapshot.
tandoor prepare-axiom [MODULE...] --output NEW_FILE [--target NAME] [--variant NAME] [--once] [--locked] [--offline] [--json]
      compile unfiltered JVM and Android host tests and write their private classpath manifest without running tests
tandoor key [MODULE | --module MODULE] [--variant NAME] [--bundle] [--unsigned] [--commit REV] [--ignore-commit] [--files] [--json]
      print one hash for everything the APK or bundle is made from, without building it: the same key means the same file.
      Fails with the reason where that cannot be told, and then only a build helps. --commit asks for another commit than what
      is checked out. --ignore-commit leaves out the commit that a release notes in itself. --files names the project's files
      in the key. --json lists its parts, to compare two keys. See engine/CACHE.md
tandoor lock [MODULE | --module MODULE] [--variant NAME] [--offline]
      find the libraries again and write tandoor.lock, for all variants it knows and the one named here
tandoor bsp [--variant NAME] [--offline] [--locked]
      serve the Build Server Protocol 2.1 to an editor on standard input and output, without Gradle
tandoor bsp install [--output FILE] [--variant NAME] [--offline] [--locked]
      write .bsp/tandoor.json, by which editors find that server
tandoor why MODULE [--variant NAME] [--json]
      explain work or skipped steps for a module in the last successful build
tandoor check                  read all build files and report every error
tandoor check (--gradle | --model FILE) [--android-only] [--tandoor-only MODULE]... [--variant NAME] [--offline] [--json]
      compare the build files and existing lock with a fresh Gradle model or a saved import, including class path order.
      --tandoor-only names a module that Gradle no longer has, such as :app, and may repeat. All others must be in both
tandoor show [MODULE] [--json] the values in effect and where each comes from
tandoor edit MODULE [--dry-run] [--expect HASH] OPERATIONS
      change a build file by operations, a JSON list such as [{\"op\":\"add\",\"path\":\"dependencies.implementation\",\"value\":\":libs.junit\"}].
      Nothing is written if the result has an error
tandoor fmt [--check] FILE...  bring build files into the usual form
tandoor import (--bazel | --buck2) //package:target (--output NEW_DIR | --dry-run) [--json]
      copy one configured JVM or Android target and its local dependencies to a standalone project.
      --test-target //package:test adds host tests. Libraries from Maven are found in the graph and pinned. Repeat
      --maven LABEL=group:name:version for others, and --query-arg=FLAG for flags of the original tool's queries.
      --repository URL adds a Maven repository, which is asked first.
      --kotlin VERSION selects the compiler (default 2.3.0), --java N the lowest Java level. Android requires --compile-sdk N.
      The query runs your workspace's rules. Compare the result with the original build before switching CI.
tandoor import [--android-only] [--variant NAME] [--accept-gaps]
      move a Gradle project over: run its Gradle once, write the build files that are not there yet and tandoor.lock, and
      compare everything with what Gradle does. Changes nothing of Gradle's. Fails when Tandoor would build something else;
      with --accept-gaps it writes the differences into tandoor.lock instead, and every build names them.
      --android-only imports the Android graph. Repeat it on check --gradle or check --model.
      --model FILE takes what an earlier run saw, such as .tandoor/gradle.json, and does not start Gradle
tandoor cache status [--json]  what the action cache holds, and how much room it takes
tandoor cache gc [--max-bytes N | --max-mb N] [--json]
      remove what was not used for the longest time until the rest fits (default: TANDOOR_CACHE_MAX_BYTES, which also
      makes every build do this). TANDOOR_CACHE=off turns the cache off. TANDOOR_REMOTE_CACHE_URL shares it: see engine/CACHE.md
tandoor stop                   end the process that keeps the compilers warm";

fn main() -> ExitCode {
    // Translate legacy settings before starting threads or extracting secrets.
    for (key, value) in std::env::vars_os() {
        if let Some(suffix) = key.to_str().and_then(|k| k.strip_prefix("KILN_")) {
            let name = format!("TANDOOR_{suffix}");
            if std::env::var_os(&name).is_none() { std::env::set_var(name, value); }
            std::env::remove_var(key);
        }
    }
    if std::env::args().nth(1).as_deref() == Some("benchmark") {
        // Embed the evaluator so a downloaded binary needs no source checkout.
        let mut cmd = std::process::Command::new("python3");
        cmd.args(["-I", "-B", "-c", include_str!("../../../benchmark.py")])
            .arg(std::env::current_exe().expect("path to Tandoor"))
            .args(std::env::args_os().skip(2));
        #[cfg(unix)]
        let error = std::os::unix::process::CommandExt::exec(&mut cmd);
        #[cfg(not(unix))]
        let error = match cmd.status() {
            Ok(s) => return ExitCode::from(s.code().unwrap_or(1) as u8),
            Err(e) => e,
        };
        eprintln!("benchmark needs Python 3.9+: {error}");
        return ExitCode::FAILURE;
    }
    cache::take_secrets();
    let a: Vec<String> = std::env::args().skip(1).collect(); let out: Out = Arc::new(|k, t| if k == 'e' { eprintln!("{t}") } else { println!("{t}") });
    let here = |out: &Out| match run(&a, &mut None, out) { Ok(()) => 0, Err(e) => { if !e.is_empty() { out('e', &e); } 1 } };
    let code = match a.first().map(String::as_str) {
        // A relative export path belongs to the caller's working directory.
        Some("test") if a.iter().any(|x| matches!(x.as_str(), "--export-axiom" | "--capture-axiom" | "--axiom-home")) => here(&out),
        // Keep remote publishing credentials out of the long-lived build server.
        Some("publish") if a.windows(2).any(|w| w[0] == "--repo" && publish::is_remote(&w[1])) => here(&out),
        Some(c @ ("build" | "run" | "test" | "publish" | "stop")) if !a.iter().any(|x| x == "--once") && (c == "stop" || std::env::var_os("CI").is_none_or(|v| v.is_empty())) => match root().and_then(|r| server::ask(&r, &a, c != "stop")) { Ok(Some(c)) => c, Ok(None) if c == "stop" => 0, Ok(None) => here(&out), Err(e) => { eprintln!("{e}"); 1 } },
        Some("serve") => match root().and_then(|r| server::serve(&r, |a, e, out| match run(a, e, out) { Ok(()) => 0, Err(x) => { if !x.is_empty() { out('e', &x); } 1 } })) { Ok(()) => 0, Err(e) => { eprintln!("{e}"); 1 } },
        _ => here(&out),
    };
    ExitCode::from(code)
}
/// With `--json` an error, too, is one JSON value on the usual output.
fn run(a: &[String], held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    match go(a, held, out) {
        Err(e) if !e.is_empty() && a.iter().any(|x| x == "--json") => {
            let mut v = serde_json::json!({ "ok": false, "errors": Problem::all(&root().unwrap_or_default(), &e).iter().map(Problem::json).collect::<Vec<_>>() });
            if a.first().is_some_and(|x| x == "prepare-axiom") {
                v["testsRun"] = false.into();
                v["modulesPrepared"] = serde_json::json!([]);
            }
            out('o', &format!("{v:#}")); Err(String::new())
        }
        r => r,
    }
}
// Keep preparation separate from every flag that can filter tests or change their execution.
fn prepare_options(args: &[String]) -> Result<(Vec<&str>, &Path, How), String> {
    let mut how = How::default();
    let mut modules = vec![];
    let mut output = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--output" | "--target" | "--variant" => {
                let value = args.next().filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("{arg} needs a value"))?;
                let repeated = match arg.as_str() {
                    "--output" => output.replace(Path::new(value)).is_some(),
                    "--target" => how.target.replace(value.clone()).is_some(),
                    _ => how.variant.replace(value.clone()).is_some(),
                };
                if repeated { return Err(format!("pass {arg} once")); }
            }
            "--json" => how.json = true,
            "--once" => {}
            "--offline" => how.offline = true,
            "--locked" => how.locked = true,
            flag if flag.starts_with('-') => return Err(format!("unsupported option for prepare-axiom: {flag}")),
            module => modules.push(module),
        }
    }
    let path = output.ok_or("prepare-axiom requires --output NEW_FILE")?;
    axiom::check_destination(path).map_err(|_| "--output requires a new local file with no .env sidecar")?;
    Ok((modules, path, how))
}

// This command always builds one named module and runs the full host suite.
// Reject filters and unrelated flags instead of silently weakening a CI gate.
fn build_test_options(args: &[String]) -> Result<(&str, How, test::Want), String> {
    let mut how = How::default();
    let mut want = test::Want::default();
    let mut module = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--locked" => how.locked = true,
            "--again" => want.again = true,
            "--offline" => how.offline = true,
            "--json" => how.json = true,
            "--once" => {}
            "--variant" => {
                let value = args.next().filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or("--variant needs a value")?;
                if how.variant.replace(value.clone()).is_some() { return Err("pass --variant once".into()); }
            }
            flag if flag.starts_with('-') => return Err(format!("unsupported option for build-test: {flag}")),
            name if !name.is_empty() && module.is_none() => module = Some(name),
            _ => return Err("build-test requires exactly one build module".into()),
        }
    }
    if !how.locked { return Err("build-test requires --locked".into()); }
    Ok((module.ok_or("build-test requires a module such as :app")?, how, want))
}

fn go(a: &[String], held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    if a.first().is_some_and(|x| x == "import") && a.iter().any(|x| matches!(x.as_str(), "--bazel" | "--buck2")) {
        return starlark::run(&a[1..], out);
    }
    if a.first().is_some_and(|x| x == "key") { return build_key::run(&root()?, &a[1..], out); }
    if a.first().is_some_and(|x| x == "build-test") {
        let (module, how, want) = build_test_options(&a[1..])?;
        let root = root()?;
        let guard = alone(&root, out)?;
        // Keep the worker local even when called via an existing server. Drop it before unlocking.
        let mut local = None;
        // Reserve stdout for the ordinary test report. Build errors go through run's JSON handler.
        let log: Out = if how.json {
            let out = out.clone();
            Arc::new(move |_, text| out('e', text))
        } else { out.clone() };
        let build_how = How { json: false, ..how.clone() };
        build_under_lock(&guard, &root, Some(module), &[], &build_how, &mut local, &log)?;
        return tests_under_lock(&guard, &root, &[], &want, &how, &mut local, out, None);
    }
    if a.first().is_some_and(|x| x == "prepare-axiom") {
        let (modules, path, how) = prepare_options(&a[1..])?;
        return run_tests(&root()?, &modules, &test::Want::default(), &how, held, out, Some(path));
    }
    let mut targets = Vec::new();
    let mut tandoor_only = Vec::new();
    let mut helpers = Vec::new();
    let mut plain = vec![]; let mut want = test::Want::default(); let mut opt = std::collections::HashMap::new(); let mut i = a.iter();
    while let Some(x) = i.next() { match x.strip_prefix("--") {
        Some(o @ ("capture-axiom" | "axiom-home")) => {
            let path = i.next().filter(|p| !p.is_empty() && !p.starts_with("--")).ok_or_else(|| format!("--{o} needs a directory"))?;
            if opt.insert(o, path.clone()).is_some() { return Err(format!("pass --{o} once")); }
        }
        Some("export-axiom") => {
            let path = i.next().filter(|p| !p.is_empty() && !p.starts_with("--")).ok_or("--export-axiom needs a new file")?;
            if want.export_axiom.replace(PathBuf::from(path)).is_some() { return Err("pass --export-axiom once".into()); }
        }
        Some(o @ "runtime-classpath") => { opt.insert(o, String::new()); }
        Some("module") if opt.contains_key("module") => return Err("pass --module once".into()),
        Some("helper-apk") => {
            let path = i.next().filter(|p| !p.is_empty() && !p.starts_with("--")).ok_or("--helper-apk needs a file")?;
            helpers.push(PathBuf::from(path));
        }
        Some(o @ ("only" | "define")) => { let v = i.next().ok_or_else(|| format!("--{o} needs a value"))?; if o == "only" { want.only.push(v.clone()) } else { let (a, b) = v.split_once('=').ok_or("--define needs NAME=VALUE")?; want.define.push((a.into(), b.into())) } } Some("again") => want.again = true,
        Some(o @ "keep-profile-inputs") => {
            if opt.insert(o, String::new()).is_some() { return Err("pass --keep-profile-inputs once".into()); }
        }
        Some("profile-output") => {
            let path = i.next().filter(|p| !p.is_empty() && !p.starts_with("--")).ok_or("--profile-output needs a new directory")?;
            if opt.insert("profile-output", path.clone()).is_some() { return Err("pass --profile-output once".into()); }
        }
        Some("target") => {
            let name = i.next().filter(|n| !n.is_empty() && !n.starts_with("--")).ok_or("--target needs a value")?;
            if targets.contains(name) { return Err(format!("duplicate target {name}")); }
            targets.push(name.clone());
        }
        Some("tandoor-only") => {
            let name = i.next().filter(|n| !n.is_empty() && !n.starts_with("--")).ok_or("--tandoor-only needs a module, such as :app")?;
            if tandoor_only.contains(name) { return Err(format!("duplicate --tandoor-only {name}")); }
            tandoor_only.push(name.clone());
        }
        Some(o @ ("variant" | "model" | "expect" | "device" | "module" | "group" | "artifact" | "version" | "repo" | "output" | "max-bytes" | "max-mb")) => { opt.insert(o, i.next().ok_or_else(|| format!("--{o} needs a value"))?.clone()); } Some(o @ ("framework" | "klib" | "steps" | "once" | "offline" | "locked" | "json" | "bundle" | "check" | "dry-run" | "assemble-only" | "orchestrator" | "gradle" | "unsigned" | "vital" | "accept-gaps" | "android-only" | "fix")) => { opt.insert(o, String::new()); } Some(_) => return Err(format!("unknown option {x}\n{HELP}")), None => plain.push(x.as_str()) } }
    if opt.contains_key("capture-axiom") || opt.contains_key("axiom-home") {
        let (Some(dest), Some(home)) = (opt.remove("capture-axiom"), opt.remove("axiom-home")) else {
            return Err("pass --capture-axiom NEW_DIR and --axiom-home DIR together".into());
        };
        if plain.first() != Some(&"test") || !want.only.is_empty() || !want.define.is_empty() || want.export_axiom.is_some()
            || opt.keys().any(|k| !matches!(*k, "variant" | "once" | "offline" | "locked" | "json" | "steps")) {
            return Err("--capture-axiom requires unfiltered tandoor test without --only, --define or --export-axiom".into());
        }
        want.capture = Some(axiom::Capture::new(Path::new(&dest), Path::new(&home))?);
    }
    if let Some(path) = &want.export_axiom {
        if plain.first() != Some(&"test") { return Err("--export-axiom is for tandoor test".into()); }
        if !want.only.is_empty() || !want.define.is_empty() { return Err("--export-axiom cannot be used with --only or --define".into()); }
        axiom::check_destination(path)?;
    }
    if opt.contains_key("gradle") && plain != ["check"] { return Err("--gradle is for tandoor check".into()); }
    if opt.contains_key("model") && plain != ["check"] && plain != ["import"] { return Err("--model is for tandoor check or import".into()); }
    if opt.contains_key("gradle") && opt.contains_key("model") { return Err("choose either --gradle or --model".into()); }
    let android_only = opt.contains_key("android-only");
    if android_only && plain != ["import"] && !(plain == ["check"] && (opt.contains_key("model") || opt.contains_key("gradle"))) {
        return Err("--android-only requires import or check with --gradle or --model".into());
    }
    if android_only && opt.contains_key("accept-gaps") { return Err("--android-only requires a strict comparison".into()); }
    if !tandoor_only.is_empty() && !(plain == ["check"] && (opt.contains_key("model") || opt.contains_key("gradle"))) {
        return Err("--tandoor-only requires check with --gradle or --model".into());
    }
    if opt.contains_key("accept-gaps") && plain != ["import"] { return Err("--accept-gaps is for tandoor import".into()); }
    if opt.contains_key("vital") && plain.first() != Some(&"lint") { return Err("--vital is for tandoor lint".into()); }
    if opt.contains_key("fix") && plain.first() != Some(&"check-style") { return Err("--fix is for tandoor check-style".into()); }
    let unsigned = opt.contains_key("unsigned");
    if unsigned && (plain.first() != Some(&"build") || !targets.is_empty()) { return Err("--unsigned is for tandoor build with an Android application".into()); }
    let publishing = plain.first() == Some(&"publish");
    for o in ["group", "artifact", "version", "repo"] {
        if opt.contains_key(o) && !publishing { return Err(format!("--{o} is for tandoor publish")); }
    }
    if opt.contains_key("output") && plain != ["bsp", "install"] { return Err("--output is for tandoor bsp install".into()); }
    for o in ["max-bytes", "max-mb"] {
        if opt.contains_key(o) && plain != ["cache", "gc"] { return Err(format!("--{o} is for tandoor cache gc")); }
    }
    let instrument = plain.first() == Some(&"device-test");
    let keep_inputs = opt.contains_key("keep-profile-inputs");
    let profile = opt.get("profile-output").map(|dir| instrument::ProfileOutput { dest: Path::new(dir), keep_inputs });
    if keep_inputs && profile.is_none() { return Err("--keep-profile-inputs requires --profile-output".into()); }
    if profile.is_some() && (!instrument || opt.contains_key("assemble-only") || opt.contains_key("orchestrator")) {
        return Err("--profile-output requires device-test without --assemble-only or --orchestrator".into());
    }
    if opt.contains_key("orchestrator") && !instrument { return Err("--orchestrator is for device-test".into()); }
    if !helpers.is_empty() && (!instrument || opt.contains_key("assemble-only")) {
        return Err("--helper-apk is for device-test without --assemble-only".into());
    }
    if opt.contains_key("assemble-only") && (!instrument || opt.contains_key("device") || !want.only.is_empty()) {
        return Err("--assemble-only is for device-test without --device or --only".into());
    }
    if instrument && (opt.contains_key("bundle") || !want.define.is_empty() || want.again) { return Err(HELP.into()); }
    let run = plain.first() == Some(&"run");
    if run && opt.contains_key("bundle") { return Err("tandoor run installs an APK. Remove --bundle".into()); }
    if publishing && opt.contains_key("bundle") { return Err("tandoor publish packages a library (.jar or .aar). Remove --bundle".into()); }
    if !run && !instrument && opt.contains_key("device") { return Err("--device is for tandoor run or device-test".into()); }
    if !targets.is_empty() && !matches!(plain.first(), Some(&"build" | &"test")) { return Err("--target is for build and test".into()); }
    if targets.len() > 1 && plain.first() != Some(&"build") { return Err("repeat --target only with build".into()); }
    let klib = opt.contains_key("klib");
    if klib && opt.contains_key("framework") { return Err("choose either --klib or --framework".into()); }
    if (klib || opt.contains_key("framework")) && (plain.first() != Some(&"build") || targets.is_empty()) {
        return Err("--klib and --framework require build --target".into());
    }
    let runtime_classpath = opt.contains_key("runtime-classpath");
    if runtime_classpath && (plain.first() != Some(&"build") || plain.len() == 1 && !opt.contains_key("module")
        || !opt.contains_key("locked") || !opt.contains_key("json") || !targets.is_empty() || opt.contains_key("bundle") || opt.contains_key("variant")) {
        return Err("use tandoor build MODULE --runtime-classpath --locked --json for one JVM application".into());
    }
    let how = How { verify_args: if verify::enabled() && a.first().is_some_and(|s| s == "build") { a.to_vec() } else { vec![] }, runtime_classpath, target: targets.first().cloned(), klib, framework: opt.contains_key("framework"), run, instrument: BTreeSet::new(), device: opt.get("device").cloned(), variant: opt.get("variant").cloned(), steps: opt.contains_key("steps"), json: opt.contains_key("json"), bundle: opt.contains_key("bundle"), unsigned, offline: opt.contains_key("offline"), locked: opt.contains_key("locked") };
    let pick_module = |pos: &[&str]| -> Result<Option<String>, String> {
        match (pos.first(), opt.get("module")) {
            (Some(_), Some(_)) => Err("pass a module either positionally or with --module, not both".into()),
            (Some(m), None) => Ok(Some((*m).to_string())),
            (None, Some(m)) => Ok(Some(m.clone())),
            (None, None) => Ok(None),
        }
    };
    match plain[..] {
        ["shape", ref f @ ..] => { for f in f { out('o', &fs::read(f).map_or("-".into(), |b| shape::kotlin(&b).to_hex().to_string())); } Ok(()) }
        ["cache", "status"] => cache::status(how.json, out),
        ["cache", "gc"] => cache::gc(opt.get("max-bytes"), opt.get("max-mb"), how.json, out),
        ["import"] => moving::import(android_only, opt.get("model").map(Path::new), opt.contains_key("accept-gaps"), &how, out),
        ["publish", ref m @ ..] if m.len() < 2 => {
            let args = publish::PublishArgs {
                module: pick_module(m)?,
                group: opt.get("group").cloned(),
                artifact: opt.get("artifact").cloned(),
                version: opt.get("version").cloned(),
                repo: opt.get("repo").cloned(),
            };
            publish::run(&root()?, &args, &how, held, out)
        }
        ["device-test", ref modules @ ..] => {
            let assemble = opt.contains_key("assemble-only");
            if modules.len() > 1 {
                if !assemble || !how.locked {
                    return Err("multiple device-test modules require --assemble-only --locked".into());
                }
                if modules.iter().collect::<BTreeSet<_>>().len() != modules.len() {
                    return Err("pass each device-test module only once".into());
                }
            }
            let named = pick_module(modules)?;
            let single = named.as_deref();
            let modules = if modules.len() > 1 { modules } else { single.as_slice() };
            instrument::run(&root()?, modules, &how, &want.only, &helpers, profile, assemble, opt.contains_key("orchestrator"), out)
        }
        ["lint", ref m @ ..] if m.len() < 2 => lint::run(&root()?, pick_module(m)?.as_deref(), &how, opt.contains_key("vital"), out),
        ["check-style", ref m @ ..] => style::run(&root()?, &style::Want { modules: m, fix: opt.contains_key("fix"), only_correcting: false }, &how, out),
        ["format", ref m @ ..] => style::run(&root()?, &style::Want { modules: m, fix: true, only_correcting: true }, &how, out),
        ["bsp"] => bsp::serve(&root()?, &how),
        ["bsp", "install"] => bsp::install(&root()?, opt.get("output").map(Path::new), &how, out),
        ["build" | "run", ref m @ ..] if m.len() < 2 => build(&root()?, pick_module(m)?.as_deref(), &targets, &how, held, out),
        ["test", ref m @ ..] => run_tests(&root()?, m, &want, &how, held, out, None),
        ["lock", ref m @ ..] if m.len() < 2 => lock_cmd(&root()?, pick_module(m)?.as_deref(), &how, out),
        ["why", ref m @ ..] if m.len() < 2 => {
            let module = pick_module(m)?.ok_or("tandoor why needs a module, such as :app")?;
            why::run(&root()?, &module, how.variant.as_deref(), how.json, out)
        }
        ["check"] if opt.contains_key("gradle") || opt.contains_key("model") =>
            moving::verify(android_only, &tandoor_only, &root()?, opt.get("model").map(Path::new), &how, out),
        ["check"] => edit::check(&root()?, opt.contains_key("json"), out),
        ["show", ref m @ ..] if m.len() < 2 => edit::show(&root()?, pick_module(m)?.as_deref(), opt.contains_key("json"), out),
        ["fmt", ref f @ ..] if !f.is_empty() => edit::fmt(f, opt.contains_key("check")),
        ["edit", m, ops] => edit::change(&root()?, m, ops, opt.get("expect").map(String::as_str), opt.contains_key("dry-run"), out),
        _ => Err(HELP.into()),
    }
}
/// The folder of the project: this one or the closest above whose tandoor.xdl holds the project.
fn root() -> Result<PathBuf, String> {
    let d = std::env::current_dir().map_err(|e| e.to_string())?;
    d.ancestors().filter(|d| fs::read_to_string(d.join(tandoor_xdl::project::FILE)).is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("project")))).next().map(Path::to_path_buf).ok_or_else(|| format!("no project here: {} and the folders above have no tandoor.xdl with a `project`", d.display()))
}
fn load(root: &Path) -> Result<tandoor_xdl::project::Project, String> { edit::all(tandoor_xdl::load(root, &[])) }
fn with_referenced_fixtures(p: &mut tandoor_xdl::project::Project) {
    let mut todo: Vec<String> = p.modules.iter().flat_map(|m| &m.dependencies)
        .filter(|d| d.test_fixtures && matches!(d.scope, tandoor_xdl::project::Scope::Main | tandoor_xdl::project::Scope::Device))
        .filter_map(|d| if let tandoor_xdl::project::On::Module(n) = &d.on { Some(n.clone()) } else { None })
        .collect();
    // AGP wires an Android library's own fixtures onto its device test paths.
    todo.extend(p.modules.iter().filter(|m| m.kind == tandoor_xdl::project::ModuleKind::AndroidLibrary
        && !m.is_synthetic() && m.testing.fixtures.as_ref().is_some_and(|f| f.enabled)).map(|m| m.path.clone()));
    let mut needed = BTreeSet::new();
    while let Some(path) = todo.pop() {
        if !needed.insert(path.clone()) { continue; }
        if let Some(m) = p.module(&path) {
            for d in &m.dependencies {
                if d.scope == tandoor_xdl::project::Scope::Fixtures && d.test_fixtures {
                    if let tandoor_xdl::project::On::Module(n) = &d.on { todo.push(n.clone()); }
                }
            }
        }
    }
    let add: Vec<_> = p.modules.iter()
        .filter(|m| !m.is_synthetic() && needed.contains(&m.path) && p.module(&format!("{}@testFixtures", m.path)).is_none())
        .map(|m| m.test_fixtures())
        .collect();
    if !add.is_empty() { p.modules.extend(add); p.modules.sort_by(|a, b| a.path.cmp(&b.path)); }
}
/// Adds the tests and test fixtures of every module that has some, each as a module of its own.
fn with_tests(p: &mut tandoor_xdl::project::Project) {
    let referenced: BTreeSet<String> = p.modules.iter().flat_map(|m| &m.dependencies)
        .filter(|d| d.test_fixtures)
        .filter_map(|d| if let tandoor_xdl::project::On::Module(n) = &d.on { Some(n.clone()) } else { None })
        .collect();
    let has_fixtures_dir = |m: &tandoor_xdl::project::Module| fs::read_dir(p.root.join(&m.dir).join("src")).into_iter().flatten().flatten().any(|d| {
        d.file_name().to_str().and_then(|n| n.strip_prefix("testFixtures"))
            .is_some_and(|n| n.is_empty() || !n.starts_with(|c: char| c.is_ascii_lowercase()))
            && !files::list(&d.path(), &|_| true).is_empty()
    });
    let has_fixtures = |m: &&tandoor_xdl::project::Module| {
        if m.is_synthetic() || m.kind == tandoor_xdl::project::ModuleKind::AndroidTest { return false; }
        if p.module(&format!("{}@testFixtures", m.path)).is_some() { return false; }
        if let Some(f) = &m.testing.fixtures { return f.enabled; }
        referenced.contains(&m.path) || m.dependencies.iter().any(|d| d.scope == tandoor_xdl::project::Scope::Fixtures) || has_fixtures_dir(m)
    };
    let fixtures: Vec<_> = p.modules.iter().filter(has_fixtures).map(|m| m.test_fixtures()).collect();
    let has = |m: &&tandoor_xdl::project::Module| !m.is_synthetic() && m.kind != tandoor_xdl::project::ModuleKind::AndroidTest
        && p.module(&format!("{}@test", m.path)).is_none()
        && m.konan().is_none()
        && if let Some(k) = &m.kotlin.kmp {
            k.sets(true).iter().any(|set| !files::list(&p.root.join(&m.dir).join("src").join(set), &|n| n.ends_with(".kt") || n.ends_with(".java")).is_empty())
        } else { fs::read_dir(p.root.join(&m.dir).join("src")).into_iter().flatten().flatten().any(|d| d.file_name().to_str().and_then(|n| n.strip_prefix("test")).is_some_and(|n| n != "Fixtures" && !n.starts_with(|c: char| c.is_ascii_lowercase())) && !files::list(&d.path(), &|n| n.ends_with(".kt") || n.ends_with(".java")).is_empty()) };
    let l: Vec<_> = p.modules.iter().filter(has).map(|m| m.unit_tests()).collect();
    if !fixtures.is_empty() || !l.is_empty() { p.modules.extend(fixtures); p.modules.extend(l); p.modules.sort_by(|a, b| a.path.cmp(&b.path)); }
}
/// One command at a time may write to a project. Ends with the value or this process.
fn alone(root: &Path, out: &Out) -> Result<fs::File, String> {
    let d = engine::out_dir(root); fs::create_dir_all(&d).map_err(files::err(&d))?; let g = d.join(".gitignore"); if !g.exists() { files::write(&g, b"*\n")?; } let g = d.join("lock"); let guard = fs::File::create(&g).map_err(files::err(&g))?;
    match guard.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            out('e', "waiting for another build of this project");
            guard.lock().map_err(files::err(&g))?;
        }
        Err(fs::TryLockError::Error(e)) => return Err(files::err(&g)(e)),
    }
    Ok(guard)
}
/// How a command was asked for.
#[derive(Default, Clone)] struct How { verify_args: Vec<String>, runtime_classpath: bool, target: Option<String>, klib: bool, framework: bool, run: bool, instrument: BTreeSet<(String, String)>, device: Option<String>, variant: Option<String>, steps: bool, json: bool, offline: bool, locked: bool, /// A bundle for an app store instead of an APK.
    bundle: bool, /// Without a signature, even where the build file names a key.
    unsigned: bool }
fn write_lock(root: &Path, p: &mut tandoor_xdl::project::Project, old: &Lock, apps: BTreeSet<(String, String)>, how: &How, out: &Out) -> Result<Lock, String> {
    // Licensee and AboutLibraries also resolve POM-only components and apply project policy.
    // Only a fresh import can refresh that part of the lock.
    if old.list("import").first().is_none_or(|s| s != "pending") &&
        (old.lists.keys().any(|k| k.starts_with("licensee ")) ||
         p.modules.iter().any(|m| m.android.as_ref().is_some_and(|a| a.licensee_asset.is_some()))) {
        return Err("Licensee assets require a fresh `tandoor import` to update the lock".into());
    }
    if old.list("import").first().is_none_or(|s| s != "pending") &&
        (old.lists.keys().any(|k| k.starts_with("aboutlibraries ")) ||
         p.modules.iter().any(|m| m.android.as_ref().is_some_and(|a| a.about_libraries_resource.is_some()))) {
        return Err("AboutLibraries resources require a fresh `tandoor import` to update the lock".into());
    }
    // Who once asked for the libraries of tests keeps getting them.
    let before: BTreeSet<String> = p.modules.iter().map(|m| m.path.clone()).collect();
    if old.tests() || p.modules.iter().any(|m| m.kotlin.kmp.is_some()) { with_tests(p); }
    let t = std::time::Instant::now(); let store = files::Store::open(); let r = solve::open(p, &store, how.offline)?; let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut devices = instrument::locked_targets(old, p);
    devices.extend(how.instrument.iter().cloned());
    let mut l = solve::solve(p, &apps, &devices, &r, &store, threads)?; for k in ["gaps", "import", "included builds", "import scope"] { if let Some(g) = old.lists.get(k) { l.lists.insert(k.into(), g.clone()); } } p.modules.retain(|m| before.contains(&m.path));
    files::put(&root.join(lock::FILE), l.text().as_bytes())?; let (n, b) = r.requests(); if !how.json { out('o', &format!("wrote {} with {} libraries in {:.2} s ({n} requests, {:.1} MB)", lock::FILE, l.libraries.len(), t.elapsed().as_secs_f32(), b as f32 / 1e6)); } Ok(l)
}
fn read_lock(root: &Path) -> Result<Option<Lock>, String> {
    let f = root.join(lock::FILE);
    match fs::read_to_string(&f) {
        Ok(t) => Lock::from_file(t).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", f.display())),
    }
}
/// `tandoor.lock` as it must be for these build files and this variant. Tandoor finds the libraries itself when it is not so.
fn locked(root: &Path, p: &mut tandoor_xdl::project::Project, app: &str, v: &str, how: &How, out: &Out) -> Result<Lock, String> {
    if !how.instrument.is_empty() {
        let old = read_lock(root)?; moving::check(root, old.as_ref().unwrap_or(&Lock::default()))?; let me = (app.to_string(), v.to_string());
        let why = match &old {
            None => "there is none yet".to_string(),
            Some(l) => match l.stale(p) {
                Some(w) => w,
                None => {
                    if instrument::in_lock(p, l, app, v) { return Ok(old.unwrap()); }
                    if how.locked { return Err("tandoor.lock has no device tests for this variant. Run tandoor device-test --assemble-only first".into()); }
                    format!("it has no device tests for {app} {v}")
                }
            },
        };
        if how.locked { return Err(format!("{} does not fit the build files: {why}. With --locked Tandoor leaves it as it is: run `tandoor lock` and add the file to your change", lock::FILE)); }
        if !how.json { out('o', &format!("{}: {why}; looking for the libraries", lock::FILE)); }
        let old = old.unwrap_or_default();
        let mut all_apps = known(p, &old);
        if p.module(app).is_some_and(|m| m.kind == tandoor_xdl::project::ModuleKind::AndroidApplication) { all_apps.insert(me); }
        return write_lock(root, p, &old, all_apps, how, out);
    }
    locked_targets(root, p, &[(app.to_string(), v.to_string())], how, out)
}
/// Ensures `tandoor.lock` is current and contains every `(module, variant)` in `targets`.
fn locked_targets(root: &Path, p: &mut tandoor_xdl::project::Project, targets: &[(String, String)], how: &How, out: &Out) -> Result<Lock, String> {
    let old = read_lock(root)?; moving::check(root, old.as_ref().unwrap_or(&Lock::default()))?;
    let why = match &old {
        None => "there is none yet".to_string(),
        Some(l) => match l.stale(p) {
            Some(w) => w,
            None => {
                let have = l.apps();
                if let Some((m, v)) = targets.iter().find(|t| !have.contains(*t)) {
                    if v.is_empty() { format!("it does not know {m}") } else { format!("it does not know {m} {v}") }
                } else {
                    return Ok(old.unwrap());
                }
            }
        },
    };
    if how.locked { return Err(format!("{} does not fit the build files: {why}. With --locked Tandoor leaves it as it is: run `tandoor lock` and add the file to your change", lock::FILE)); }
    if !how.json { out('o', &format!("{}: {why}; looking for the libraries", lock::FILE)); }
    let old = old.unwrap_or_default();
    let mut all = known(p, &old);
    for (m, v) in targets {
        if p.module(m).is_some_and(|x| !x.is_synthetic()) { all.insert((m.clone(), v.clone())); }
    }
    write_lock(root, p, &old, all, how, out)
}
/// The variants a lock was made for, without those that the build files do not have any more.
fn known(p: &tandoor_xdl::project::Project, l: &Lock) -> BTreeSet<(String, String)> {
    l.apps().into_iter().filter(|(a, v)| p.module(a).is_some_and(|m| !m.is_synthetic() && m.variants().iter().any(|x| x.name == *v))).collect()
}
/// Selects the variant of one module from `--variant`, `defaultVariant`, or its first variant.
fn pick_variant(p: &tandoor_xdl::project::Project, m: &tandoor_xdl::project::Module, how: &How) -> Result<tandoor_xdl::project::Variant, String> {
    let all = m.variants();
    let v = match how.variant.as_ref().or(p.default_variant.as_ref().filter(|d| all.iter().any(|v| v.name == **d))) {
        Some(n) => all.iter().find(|v| v.name == *n).ok_or_else(|| {
            if m.android.is_none() { format!("{} is a JVM library and has no variant {n}", m.path) }
            else { format!("{} has no variant {n}. There are: {}", m.path, all.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", ")) }
        })?,
        None => all.first().ok_or_else(|| format!("{} has no variants", m.path))?,
    };
    Ok(v.clone())
}
/// For a library-only project, selects an anchor `(module, variant)` and every non-synthetic library's `(path, variant)`.
fn library_targets(p: &tandoor_xdl::project::Project, how: &How) -> Result<(String, tandoor_xdl::project::Variant, Vec<(String, String)>), String> {
    let libs: Vec<&tandoor_xdl::project::Module> = p.modules.iter().filter(|m| m.konan().is_none() && !m.is_synthetic() && !m.is_feature() && !m.is_asset_pack() && matches!(m.kind, tandoor_xdl::project::ModuleKind::AndroidLibrary | tandoor_xdl::project::ModuleKind::JvmLibrary)).collect();
    if libs.is_empty() { return Err("this project has no application".into()); }
    let android_libs: Vec<_> = libs.iter().copied().filter(|m| m.android.is_some()).collect();
    let (anchor, v) = if !android_libs.is_empty() {
        let pick = if let Some(req) = how.variant.as_deref() {
            android_libs.iter().copied().find(|m| m.variants().iter().any(|x| x.name == req)).unwrap_or(android_libs[0])
        } else if let Some(def) = p.default_variant.as_deref() {
            android_libs.iter().copied().find(|m| m.variants().iter().any(|x| x.name == def)).unwrap_or(android_libs[0])
        } else {
            android_libs[0]
        };
        (pick.path.clone(), pick_variant(p, pick, how)?)
    } else {
        (libs[0].path.clone(), pick_variant(p, libs[0], how)?)
    };
    let targets: Vec<(String, String)> = libs.iter().map(|m| {
        let mv = compile::variant_of(p, &anchor, &v, m);
        (m.path.clone(), mv.name)
    }).collect();
    Ok((anchor, v, targets))
}
/// The application and variant that stand for the whole project, and what the lock must know so that each of the modules `of` has
/// a class path in the variant that goes with them. A module that no application uses is asked for by itself.
fn whole(p: &tandoor_xdl::project::Project, how: &How, of: impl Fn(&tandoor_xdl::project::Module) -> bool) -> Result<(String, tandoor_xdl::project::Variant, Vec<(String, String)>), String> {
    use tandoor_xdl::project::{Module, ModuleKind, On, Scope};
    let apps = solve::apps(p);
    if apps.is_empty() { return library_targets(p, how); }
    // Of several applications any will do: only the variant counts.
    let (app, v) = choose(p, (apps.len() > 1 && !apps.contains(&":app")).then(|| apps[0]), how)?;
    let mut seen = BTreeSet::new();
    let walk = |root: &Module, seen: &mut BTreeSet<String>| {
        let rv = compile::variant_of(p, &app, &v, root);
        let mut todo = vec![root];
        while let Some(m) = todo.pop() {
            let own = compile::variant_of(p, &root.path, &rv, m);
            if own.name != compile::variant_of(p, &app, &v, m).name || !seen.insert(m.path.clone()) { continue; }
            todo.extend(m.dependencies_in(Scope::Main, &own).filter_map(|d| if let On::Module(n) = &d.on { p.module(&if d.test_fixtures { format!("{n}@testFixtures") } else { n.clone() }) } else { None }));
            todo.extend(m.android.iter().flat_map(|a| &a.dynamic_features).filter_map(|n| p.module(n)));
        }
    };
    let mut targets = vec![(app.clone(), v.name.clone())];
    walk(p.module(&app).unwrap(), &mut seen);
    let mut rest: Vec<&Module> = p.modules.iter().filter(|m| !m.is_synthetic() && !m.is_asset_pack() && of(m)).collect();
    // Those bring most of the others with them.
    rest.sort_by_key(|m| m.kind != ModuleKind::AndroidApplication);
    for m in rest {
        let own = compile::variant_of(p, &app, &v, m).name;
        if seen.contains(&m.path) || !m.variants().iter().any(|x| x.name == own) { continue; }
        walk(m, &mut seen);
        targets.push((m.path.clone(), own));
    }
    Ok((app, v, targets))
}
fn lock_cmd(r: &Path, module: Option<&str>, how: &How, out: &Out) -> Result<(), String> {
    let _guard = alone(r, out)?; let mut p = load(r)?; with_referenced_fixtures(&mut p);
    let old = read_lock(r)?.unwrap_or_default(); moving::check(r, &old)?;
    let mut targets = known(&p, &old);
    if let Some(m) = module {
        let found = p.module(m).ok_or_else(|| format!("there is no module {m}"))?;
        let v = pick_variant(&p, found, how)?;
        targets.insert((found.path.clone(), v.name));
    } else if !solve::apps(&p).is_empty() {
        if targets.is_empty() || how.variant.is_some() {
            let (a, v) = choose(&p, None, how)?;
            targets.insert((a, v.name));
        }
    } else if targets.is_empty() || how.variant.is_some() {
        match library_targets(&p, how) {
            Ok((_, _, libs)) => targets.extend(libs),
            Err(_) if how.variant.is_none() && (style::used(&p) || p.modules.iter().any(|m| m.konan().is_some())) => {}
            Err(e) => return Err(e),
        }
    }
    if module.is_none() && p.modules.iter().any(|m| m.kotlin.kmp.is_some()) {
        for m in p.modules.iter().filter(|m| !m.is_synthetic() && m.konan().is_none() && m.kind == tandoor_xdl::project::ModuleKind::JvmLibrary) {
            targets.insert((m.path.clone(), String::new()));
        }
    }
    targets.extend(style::targets(&p, how)?);
    write_lock(r, &mut p, &old, targets, how, out).map(|_| ())
}
/// The application and the variant that a command is about.
fn choose(p: &tandoor_xdl::project::Project, module: Option<&str>, how: &How) -> Result<(String, tandoor_xdl::project::Variant), String> {
    let all = solve::apps(p); let app = match (module, &all[..]) { (Some(m), _) => m.to_string(), (None, [x]) => x.to_string(), (None, l) if l.contains(&":app") => ":app".into(), (None, []) => return Err("this project has no application".into()), _ => return Err(format!("which application? There are: {}", all.join(", "))) }; let m = p.module(&app).ok_or_else(|| format!("there is no module {app}"))?;
    let v = pick_variant(p, m, how)?; Ok((app, v))
}
fn build(root: &Path, module: Option<&str>, targets: &[String], how: &How, held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    let guard = alone(root, out)?;
    build_under_lock(&guard, root, module, targets, how, held, out)
}
fn build_under_lock(_guard: &fs::File, root: &Path, module: Option<&str>, targets: &[String], how: &How, held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    let t = std::time::Instant::now(); let (steps, json) = (how.steps, how.json);
    why::begin(root)?; let mut p = load(root)?; with_referenced_fixtures(&mut p);
    if !how.verify_args.is_empty() && (targets.len() > 1 || how.klib || how.framework) {
        return Err("incremental verification needs a single JVM or Android target".into());
    }
    if targets.len() > 1 {
        return build_platforms(root, p, module, targets, how, held, out, t);
    }
    let selection;
    let module = if let Some(target) = how.target.as_deref() {
        if how.bundle { return Err("--target cannot produce an Android app bundle".into()); }
        selection = kmp::select(&p, module, target)?;
        if p.module(&selection).unwrap().konan().is_some() {
            if !how.verify_args.is_empty() { return Err("Kotlin/Native incremental verification is unavailable".into()); }
            return kmp::run(root, p, &[selection], None, how, out);
        }
        if how.framework { return Err("--framework requires an Apple target".into()); }
        if how.klib { return Err("--klib requires a Kotlin/Native target".into()); }
        Some(selection.as_str())
    } else { module };
    if module.and_then(|n| p.module(n)).is_some_and(|m| m.konan().is_some()) {
        return Err("choose a Kotlin/Native target with --target".into());
    }
    // Dispatch library builds when a library module is requested explicitly or the project has no application (and not `tandoor run` / `--bundle`).
    if !how.run {
        if let Some(m) = module {
            let found = p.module(m).ok_or_else(|| format!("there is no module {m}"))?;
            if how.runtime_classpath && (found.kind != tandoor_xdl::project::ModuleKind::JvmLibrary ||
                found.is_synthetic() || found.kotlin.kmp.is_some() || found.features.desktop_application.is_some()) {
                return Err("--runtime-classpath needs an ordinary JVM application".into());
            }
            if !found.is_feature() && !found.is_asset_pack() && matches!(found.kind, tandoor_xdl::project::ModuleKind::AndroidLibrary | tandoor_xdl::project::ModuleKind::JvmLibrary) {
                if how.bundle { return Err(format!("{} is not an application and cannot build an app bundle", found.path)); }
                if how.unsigned { return Err(format!("{} is a library, which has no signature. Remove --unsigned", found.path)); }
                let path = found.path.clone();
                let v = pick_variant(&p, found, how)?;
                return build_libraries(root, p, path.clone(), v.clone(), vec![(path, v.name)], vec![], how, held, out, t);
            }
        } else if solve::apps(&p).is_empty() {
            if how.bundle || how.unsigned { return Err("this project has no application".into()); }
            let (anchor, v, targets) = library_targets(&p, how)?;
            return build_libraries(root, p, anchor, v, targets, vec![], how, held, out, t);
        }
    }
    let (app, v) = choose(&p, module, how)?;
    if how.run && p.module(&app).is_some_and(|m| m.kind != tandoor_xdl::project::ModuleKind::AndroidApplication) {
        return Err(format!("{app} is not an application; tandoor run needs an androidApplication"));
    }
    let l = locked(root, &mut p, &app, &v.name, how, out)?;
    let notes = moving::warnings(&p, &l, &v.name)?; let e = engine(p, l, v, &app, held)?; e.leave_unsigned = how.unsigned; e.notes.lock().unwrap().extend(notes);
    let min = e.min_sdk(e.module(&app)?);
    let unsigned = e.unsigned(e.module(&app)?);
    if unsigned && how.run { return Err("tandoor run needs a signed APK. Select a signed variant".into()); }
    if !unsigned && !how.bundle && min < 21 { return Err(format!("minSdk {min}: Tandoor supports signed APKs from minSdk 21")); }
    let (n, b) = e.fetch(&[e.module(&app)?], how.offline)?; if n > 0 && !json { out('o', &format!("got {n} files, {:.1} MB, in {:.2} s", b as f32 / 1e6, t.elapsed().as_secs_f32())); }
    let vital = lint::before_release(e, e.module(&app)?, how.offline)?;
    let r = e.build_checked(&app, how.bundle, vital.as_ref());
    // Keep the original lint diagnostic, including when another step also failed,
    // without running lint after an earlier compile error stopped the build.
    if let Some(check) = vital {
        if r.is_ok() { check.check(e)?; } else { check.failed()?; }
    }
    let mut launched = None;
    if how.run {
        if let Ok(b) = &r {
            let id = e.app_id(e.module(&app)?)?.0;
            let adb = e.sdk_root()?.join("platform-tools/adb");
            device::launch(if adb.is_file() { &adb } else { Path::new("adb") }, how.device.as_deref(), &b.file, &id, !e.debuggable(e.module(&app)?))?;
            launched = Some(id);
        }
    }
    if let Ok(b) = &r {
        verify::check(e, how, &b.modules, [b.file.as_path()], out)?;
        why::record(e, &[&app], &b.modules, &b.ran)?;
    }
    let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect(); let secs = t.elapsed().as_secs_f32();
    let symbols = r.as_ref().ok().filter(|_| !how.bundle)
        .map(|b| b.file.with_file_name(symbols::ARCHIVE)).filter(|p| p.is_file());
    if json {
        let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
        let mut v = match &r {
            Ok(b) => serde_json::json!({ "ok": true, "signed": !unsigned, "seconds": secs, (if how.bundle { "bundle" } else { "apk" }): b.file, "planned": b.planned, "steps": b.ran.iter().map(|w| serde_json::json!({ "step": w.step, "why": w.why, "start": w.start, "seconds": w.took })).collect::<Vec<_>>(), "warnings": list(&notes) }),
            Err(f) => serde_json::json!({ "ok": false, "seconds": secs, "failed": f.iter().map(|(s, e)| serde_json::json!({ "step": s, "errors": list(&Problem::all(root, e)) })).collect::<Vec<_>>(), "warnings": list(&notes) }),
        };
        v["settings"] = e.settings().json();
        if let Some(stats) = e.native_r8().stats() { v["nativeR8"] = stats; }
        if let Some(stats) = e.native_d8().stats() { v["nativeD8"] = stats; }
        if !how.verify_args.is_empty() && r.is_ok() { v["incrementalVerified"] = true.into(); }
        if steps && r.is_ok() { v["libraryDexKeys"] = serde_json::json!(e.library_dex_keys()); }
        if let Some(path) = symbols { v["nativeSymbols"] = path.to_string_lossy().into_owned().into(); }
        if let Some(id) = launched { v["started"] = id.into(); }
        out('o', &format!("{v:#}")); return if r.is_ok() { Ok(()) } else { Err(String::new()) };
    }
    for n in &notes { out('o', &format!("warning: {n}")); }
    let b = r.map_err(|f| f.iter().map(|(s, e)| format!("{s} failed:\n{}", Problem::all(root, e).iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n"))?;
    if let Some(path) = symbols { out('o', &format!("native debug symbols in {}", path.display())); }
    if steps { for w in &b.ran { out('o', &format!("{:7.2} {:7.2}  {:44} {}", w.start, w.took, w.step, w.why)); } out('o', &e.settings().to_string()); }
    out('o', &format!("{} steps ran of {}, {secs:.2} s\n{}", b.ran.len(), b.planned, b.file.display()));
    if let Some(id) = launched { out('o', &format!("started {id}")); } Ok(())
}
/// Resolve the entire request before building anything. JVM and Android
/// share one compilation plan, including the same warm compiler worker.
fn build_platforms(root: &Path, mut p: tandoor_xdl::project::Project, module: Option<&str>, names: &[String],
                   how: &How, held: &mut Option<Engine>, out: &Out, t: std::time::Instant) -> engine::Res {
    if how.bundle { return Err("--target cannot produce an Android app bundle".into()); }
    let mut project = module;
    let mut libraries = vec![];
    let mut native = vec![];
    for name in names {
        let path = kmp::select(&p, project, name)?;
        let m = p.module(&path).unwrap();
        project = Some(&m.kotlin.kmp.as_ref().unwrap().project);
        if let Some(target) = m.konan() {
            if how.framework && target == "linux_x64" { return Err("frameworks require an Apple target".into()); }
            native.push(path);
        } else {
            libraries.push(m);
        }
    }
    if native.is_empty() && (how.klib || how.framework) { return Err("select a Kotlin/Native target for --klib or --framework".into()); }
    let Some(anchor) = libraries.iter().find(|m| m.android.is_some()).or(libraries.first()) else {
        let l = locked_targets(root, &mut p, &[], how, out)?;
        let reports = kmp::build_native(root, &p, &l, &native, how, out)?;
        if how.json {
            let mut result = serde_json::json!({"ok":true, "artifacts":[], "steps":[], "planned":0, "warnings":[]});
            kmp::combine(&mut result, reports, t);
            out('o', &result.to_string());
        }
        return Ok(());
    };
    let v = pick_variant(&p, anchor, how)?;
    let targets = libraries.iter().map(|m| (m.path.clone(), compile::variant_of(&p, &anchor.path, &v, m).name)).collect();
    let anchor = anchor.path.clone();
    build_libraries(root, p, anchor, v, targets, native, how, held, out, t)
}

fn build_libraries(root: &Path, mut p: tandoor_xdl::project::Project, anchor: String, v: tandoor_xdl::project::Variant, targets: Vec<(String, String)>, native: Vec<String>, how: &How, held: &mut Option<Engine>, out: &Out, t: std::time::Instant) -> Result<(), String> {
    let (steps, json) = (how.steps, how.json);
    let l = locked_targets(root, &mut p, &targets, how, out)?;
    let notes = if how.runtime_classpath {
        jvm::verified(&l, &anchor)?;
        // A lock written from XDL has no compared variant, and JVM modules have none either.
        moving::import_notes(&p, &l, l.list("import").first().map_or("", String::as_str), true)?
    } else { moving::warnings(&p, &l, &v.name)? };
    let e: &Engine = engine(p, l, v, &anchor, held)?;
    e.notes.lock().unwrap().extend(notes);
    let mods: Vec<_> = targets.iter().map(|(m, _)| e.module(m)).collect::<Result<Vec<_>, _>>()?;
    let (n, b) = e.fetch(&mods, how.offline)?;
    if n > 0 && !json { out('o', &format!("got {n} files, {:.1} MB, in {:.2} s", b as f32 / 1e6, t.elapsed().as_secs_f32())); }
    let target_paths: Vec<&str> = targets.iter().map(|(m, _)| m.as_str()).collect();
    // Native products have a separate output tree. Keep the native worker
    // on the server thread so the next request can reuse its compiler.
    let build_native = || kmp::build_native(root, &e.p, &e.lock, &native, how, out);
    let (r, reports) = if !native.is_empty() && e.threads > 1 {
        std::thread::scope(|scope| {
            let managed = scope.spawn(|| e.build_libraries(&target_paths));
            let native = build_native();
            (managed.join().unwrap(), native)
        })
    } else {
        (e.build_libraries(&target_paths), build_native())
    };
    let reports = reports?;
    if let Ok(b) = &r {
        verify::check(e, how, &b.modules, b.artifacts.iter().map(|(_, _, p)| p.as_path()), out)?;
        why::record(e, &target_paths, &b.modules, &b.ran)?;
    }
    let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect();
    let secs = t.elapsed().as_secs_f32();
    if json {
        let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
        let mut v = match &r {
            Ok(b) => {
                let mut obj = serde_json::json!({
                    "ok": true,
                    "seconds": secs,
                    "artifacts": b.artifacts.iter().map(|(m, k, f)| serde_json::json!({ "module": m, "kind": k, "file": f })).collect::<Vec<_>>(),
                    "planned": b.planned,
                    "steps": b.ran.iter().map(|w| serde_json::json!({ "step": w.step, "why": w.why, "start": w.start, "seconds": w.took })).collect::<Vec<_>>(),
                    "warnings": list(&notes),
                });
                if !how.verify_args.is_empty() { obj["incrementalVerified"] = true.into(); }
                if how.runtime_classpath {
                    let [(_, "jar", jar)] = &b.artifacts[..] else { return Err("expected one JVM application JAR".into()) };
                    obj["runtimeClasspath"] = serde_json::json!(jvm::classpath(e, &anchor, jar)?);
                }
                if !reports.is_empty() {
                    kmp::combine(&mut obj, reports, t);
                } else if let [(m, k, f)] = &b.artifacts[..] {
                    obj["module"] = serde_json::json!(m);
                    obj[*k] = serde_json::json!(f);
                    obj["artifact"] = serde_json::json!(f);
                }
                obj
            }
            Err(f) => serde_json::json!({ "ok": false, "seconds": secs, "failed": f.iter().map(|(s, e)| serde_json::json!({ "step": s, "errors": list(&Problem::all(root, e)) })).collect::<Vec<_>>(), "warnings": list(&notes) }),
        };
        v["settings"] = e.settings().json();
        out('o', &format!("{v:#}"));
        return if r.is_ok() { Ok(()) } else { Err(String::new()) };
    }
    for n in &notes { out('o', &format!("warning: {n}")); }
    let b = r.map_err(|f| f.iter().map(|(s, e)| format!("{s} failed:\n{}", Problem::all(root, e).iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n"))?;
    if steps { for w in &b.ran { out('o', &format!("{:7.2} {:7.2}  {:44} {}", w.start, w.took, w.step, w.why)); } out('o', &e.settings().to_string()); }
    let paths: Vec<String> = b.artifacts.iter().map(|(_, _, f)| f.display().to_string()).collect();
    out('o', &format!("{} steps ran of {}, {secs:.2} s\n{}", b.ran.len(), b.planned, paths.join("\n")));
    Ok(())
}
/// An engine that knows this project as it is now, in this variant: the one from last time if it can still be used.
fn engine<'e>(p: tandoor_xdl::project::Project, l: Lock, v: tandoor_xdl::project::Variant, app: &str, held: &'e mut Option<Engine>) -> Result<&'e mut Engine, String> {
    if held.as_ref().is_some_and(|e| e.v != v && e.lock == l && e.usable(&l)) { let e = held.take().unwrap().in_variant(p, v, app)?; return Ok(held.insert(e)); }
    // A build type and a flavor/build type combination can share a name but select different source sets.
    if held.as_ref().is_none_or(|e| e.v != v || !e.usable(&l)) { *held = None; return Ok(held.insert(Engine::open(p, l, v, app, Arc::new(files::Store::open()))?)); }
    let e = held.as_mut().unwrap(); e.again(p, l, app)?; Ok(e)
}
fn many(n: usize, what: &str) -> String { format!("{n} {what}{}", if n == 1 { "" } else { "s" }) }
/// The three tests of a module that took longest.
fn slowest(o: &test::Outcome) -> Vec<serde_json::Value> {
    let mut c: Vec<_> = o.cases.iter().collect(); c.sort_by_key(|c| std::cmp::Reverse(c.ms));
    c.iter().take(3).map(|c| serde_json::json!({ "class": c.class, "name": c.name, "seconds": c.ms as f64 / 1000.0 })).collect()
}
fn run_tests(root: &Path, of: &[&str], want: &test::Want, how: &How, held: &mut Option<Engine>, out: &Out, prepare: Option<&Path>) -> Result<(), String> {
    if want.capture.is_some() { axiom::check_output(root, &engine::out_dir(root))?; }
    let guard = alone(root, out)?;
    tests_under_lock(&guard, root, of, want, how, held, out, prepare)
}
fn tests_under_lock(_guard: &fs::File, root: &Path, of: &[&str], want: &test::Want, how: &How, held: &mut Option<Engine>, out: &Out, prepare: Option<&Path>) -> Result<(), String> {
    use test::How as H; let t = std::time::Instant::now(); let json = how.json; let mut p = load(root)?; with_tests(&mut p);
    let selected;
    let names;
    let of = if let Some(target) = how.target.as_deref() {
        selected = if of.is_empty() {
            // with_tests already found the JVM and Android host modules, including Java-only suites.
            // Native targets have no synthetic @test module and still discover Kotlin sources here.
            p.modules.iter().filter_map(|m| {
                let k = m.kotlin.kmp.as_ref().filter(|k| k.target == target)?;
                if m.konan().is_none() { return m.tests.clone(); }
                (!m.is_synthetic() && k.sets(true).iter().any(|set|
                    !files::list(&root.join(&m.dir).join("src").join(set), &|n| n.ends_with(".kt")).is_empty()))
                    .then(|| m.path.clone())
            }).collect::<Vec<_>>()
        } else { of.iter().map(|m| kmp::select(&p, Some(m), target)).collect::<Result<Vec<_>,_>>()? };
        if selected.is_empty() { return Err(format!("no KMP tests for {target}")); }
        if p.module(&selected[0]).unwrap().konan().is_some() {
            if prepare.is_some() { return Err("prepare-axiom requires JVM or Android host tests".into()); }
            if want.capture.is_some() { return Err("--capture-axiom requires JVM or Android host tests".into()); }
            if want.export_axiom.is_some() { return Err("--export-axiom requires JVM or Android host tests".into()); }
            return kmp::run(root, p, &selected, Some(want), how, out);
        }
        names = selected.iter().map(String::as_str).collect::<Vec<_>>();
        &names[..]
    } else { of };
    let (app, v, lock_targets) = if !solve::apps(&p).is_empty() {
        let (a, v) = choose(&p, None, how)?;
        let targets = vec![(a.clone(), v.name.clone())];
        (a, v, targets)
    } else {
        library_targets(&p, how)?
    };
    let all: Vec<String> = p.modules.iter().filter(|m| m.tests.is_some()).map(|m| m.path.clone()).collect(); for m in of { p.module(m).ok_or_else(|| format!("there is no module {m}"))?; if !all.contains(&format!("{m}@test")) { return Err(format!("{m} has no tests in src/test")); } }
    let of: Vec<String> = if of.is_empty() { all } else { of.iter().map(|m| format!("{m}@test")).collect() }; if of.is_empty() { return Err("this project has no tests in src/test".into()); } let of: Vec<&str> = of.iter().map(String::as_str).collect();
    let l = locked_targets(root, &mut p, &lock_targets, how, out)?; let notes = moving::warnings(&p, &l, &v.name)?; let e = engine(p, l, v, &app, held)?; e.notes.lock().unwrap().extend(notes);
    let mut need = of.iter().map(|m| e.module(m)).collect::<Result<Vec<_>, _>>()?; let apps: Vec<_> = need.iter().filter(|m| m.kind == tandoor_xdl::project::ModuleKind::AndroidApplication).map(|m| e.module(m.tests.as_ref().unwrap())).collect::<Result<_, _>>()?; need.extend(apps);
    let (n, b) = e.fetch(&need, how.offline)?; if n > 0 && !json { out('o', &format!("got {n} files, {:.1} MB, in {:.2} s", b as f32 / 1e6, t.elapsed().as_secs_f32())); }
    if let Some(path) = prepare {
        e.prepare_axiom(&of, path)?;
        let notes: Vec<_> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect();
        if json {
            let v = serde_json::json!({ "ok": true, "testsRun": false, "modulesPrepared": of,
                "seconds": t.elapsed().as_secs_f32(), "warnings": notes.iter().map(Problem::json).collect::<Vec<_>>() });
            out('o', &format!("{v:#}"));
        } else {
            for n in &notes { out('o', &format!("warning: {n}")); }
            out('o', &format!("prepared {} for Axiom without running tests", many(of.len(), "module")));
        }
        return Ok(());
    }
    let show = |c: &test::Case| { let at = test::place(c).map_or(String::new(), |p| format!(" ({p})")); format!("  FAILED {}.{}{at}\n    {}", c.class, c.name, c.message.trim_end().replace('\n', "\n    ")) };
    let r = e.test(&of, want, &|o| if !json && !o.same && !o.cases.is_empty() { let (bad, skipped) = (o.count(H::Failed), o.count(H::Skipped)); out('o', &format!("{:6.2} s  {}: {} passed{}{}", o.seconds, o.module, o.count(H::Passed), if bad > 0 { format!(", {bad} failed") } else { String::new() }, if skipped > 0 { format!(", {skipped} skipped") } else { String::new() })); for c in o.cases.iter().filter(|c| c.how == H::Failed) { out('o', &show(c)); } })?;
    let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect(); let secs = t.elapsed().as_secs_f32(); let sum = |h: H| r.outcomes.iter().map(|o| o.count(h.clone())).sum::<usize>(); let (good, bad, skipped) = (sum(H::Passed), sum(H::Failed), sum(H::Skipped)); let none = good + bad + skipped == 0 && !want.only.is_empty() && r.broken.is_empty();
    if json {
        let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
        let v = serde_json::json!({ "ok": bad == 0 && r.broken.is_empty() && !none, "seconds": secs, "passed": good, "failed": bad, "skipped": skipped,
            "failures": r.outcomes.iter().flat_map(|o| o.cases.iter().filter(|c| c.how == H::Failed).map(|c| serde_json::json!({ "module": o.module, "class": c.class, "name": c.name, "at": test::place(c), "message": c.message, "trace": c.trace }))).collect::<Vec<_>>(),
            "modules": r.outcomes.iter().map(|o| serde_json::json!({ "module": o.module, "passed": o.count(H::Passed), "failed": o.count(H::Failed), "skipped": o.count(H::Skipped), "seconds": o.seconds, "same": o.same, "xml": o.xml, "slowest": slowest(o) })).collect::<Vec<_>>(),
            "broken": r.broken.iter().map(|(s, e)| serde_json::json!({ "step": s, "errors": list(&Problem::all(root, e)) })).collect::<Vec<_>>(), "warnings": list(&notes) });
        out('o', &format!("{v:#}")); return if v["ok"] == true { Ok(()) } else { Err(String::new()) };
    }
    for n in &notes { out('o', &format!("warning: {n}")); }
    let same: Vec<_> = r.outcomes.iter().filter(|o| o.same).collect(); if !same.is_empty() { out('o', &format!("nothing new for {} with {}, which passed before", many(same.len(), "module"), many(same.iter().map(|o| o.cases.len()).sum(), "test"))); }
    if how.steps { let ran = e.ran.lock().unwrap(); for (s, why) in ran.iter() { out('o', &format!("{:7.2}  {s:44} {why}", e.took(s).unwrap_or(0.0))); } }
    if none { return Err(format!("no test has a name like {}", want.only.join(" or "))); }
    let text = format!("{}: {good} passed{}{}, {secs:.2} s ({} steps ran of {})", many(good + bad + skipped, "test"), if bad > 0 { format!(", {bad} failed") } else { String::new() }, if skipped > 0 { format!(", {skipped} skipped") } else { String::new() }, r.worked, r.planned);
    if !r.broken.is_empty() { return Err(format!("{}\n\n{text}, not counting the modules above", r.broken.iter().map(|(s, e)| format!("{s} failed:\n{}", Problem::all(root, e).iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n"))); }
    if bad > 0 { Err(text) } else { out('o', &text); Ok(()) }
}
/// A message, taken apart: a compiler writes `file:///root/a/B.kt:59:38 text`, Tandoor itself `a/tandoor.xdl:5:3: text` and perhaps `  fix: ...` below.
struct Problem { file: Option<String>, line: Option<u32>, column: Option<u32>, text: String, fix: Option<String> }
impl Problem {
    fn of(root: &Path, t: &str) -> Problem {
        let none = || Problem { file: None, line: None, column: None, text: t.into(), fix: None };
        if let [f, l, c, m] = t.splitn(4, ':').collect::<Vec<_>>()[..] { if let (false, Ok(l), Ok(c), Some(m)) = (f.is_empty() || f.contains(' '), l.parse(), c.parse(), m.strip_prefix(' ')) { return Problem { file: Some(f.into()), line: Some(l), column: Some(c), text: m.into(), fix: None }; } }
        // A path may have spaces, too. It ends with a line, or with the name of a source file.
        let Some(r) = t.strip_prefix("file://") else { return none() };
        let ends = |a: &str| a.rsplit_once(':').is_some_and(|x| x.1.parse::<u32>().is_ok()) || [".kt", ".kts", ".java", ".xml"].iter().any(|e| a.ends_with(e));
        let first = r.lines().next().unwrap_or("");
        let Some((at, text)) = first.match_indices(' ').map(|x| x.0).find(|i| ends(&r[..*i])).map(|i| (&r[..i], &r[i + 1..])).or_else(|| r.split_once(' ')) else { return none() };
        let mut p = at.rsplitn(3, ':'); let (a, b, c) = (p.next().and_then(|x| x.parse().ok()), p.next(), p.next());
        let (file, line, column) = match (a, b.and_then(|x| x.parse().ok()), b, c) { (Some(col), Some(l), _, Some(f)) => (f.to_string(), Some(l), Some(col)), (Some(l), None, Some(f), None) => (f.to_string(), Some(l), None), (Some(l), None, Some(x), Some(f)) => (format!("{f}:{x}"), Some(l), None), _ => (at.to_string(), None, None) };
        // Kotlin writes the address of the file, javac its path.
        let file = if file.contains('%') && !Path::new(&file).exists() { bsp::path(&format!("file://{file}")).map_or(file, |f| engine::s(&f)) } else { file };
        Problem { file: Some(Path::new(&file).strip_prefix(root).map_or(file.clone(), |f| f.to_string_lossy().into_owned())), line, column, text: text.into(), fix: None }
    }
    /// One for each message; lines that belong to the message above stay with it.
    fn all(root: &Path, t: &str) -> Vec<Problem> {
        let mut v: Vec<Problem> = vec![]; for l in t.lines() { match (l.strip_prefix("  fix: "), v.last_mut()) { (Some(f), Some(p)) => p.fix = Some(f.into()), (None, Some(p)) if l.starts_with([' ', '\t']) => { p.text.push('\n'); p.text.push_str(l); } _ if l.trim().is_empty() => {} _ => v.push(Problem::of(root, l)) } } v
    }
    fn json(&self) -> serde_json::Value { serde_json::json!({ "file": self.file, "line": self.line, "column": self.column, "message": self.text, "fix": self.fix }) }
}
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { if let Some(x) = &self.file { write!(f, "{x}:")?; for n in [self.line, self.column].into_iter().flatten() { write!(f, "{n}:")?; } write!(f, " ")?; } write!(f, "{}", self.text)?; self.fix.iter().try_for_each(|x| write!(f, "\n  fix: {x}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_test_requires_one_locked_build_and_unfiltered_tests() {
        let args = [":app", "--locked", "--variant", "debug", "--again", "--offline", "--json", "--once"].map(String::from);
        let (module, how, want) = build_test_options(&args).unwrap();
        assert_eq!(module, ":app");
        assert_eq!(how.variant.as_deref(), Some("debug"));
        assert!(how.locked && how.offline && how.json && want.again);
        for bad in [":app", "--locked", ":app :lib --locked", ":app --locked --variant",
            ":app --variant --locked", ":app --locked --variant debug --variant release",
            ":app --locked --only Foo", ":app --locked --target ios", ":app --locked --bundle"] {
            let args: Vec<_> = bad.split_whitespace().map(String::from).collect();
            assert!(build_test_options(&args).is_err(), "{bad}");
        }
    }

    #[test]
    fn preparation_accepts_only_build_options_and_one_new_output() {
        let path = std::env::temp_dir().join(files::unique());
        let args = [":lib", "--output", path.to_str().unwrap(), "--target", "android",
            "--variant", "debug", "--once", "--locked", "--offline", "--json"].map(String::from);
        let (modules, output, how) = prepare_options(&args).unwrap();
        assert_eq!(modules, [":lib"]);
        assert_eq!(output, path);
        assert_eq!(how.target.as_deref(), Some("android"));
        assert_eq!(how.variant.as_deref(), Some("debug"));
        assert!(how.locked && how.offline && how.json);
        assert!(prepare_options(&[]).is_err());
        assert!(prepare_options(&args[..2]).is_err());
        for flag in ["--output", "--variant", "--target", "--only", "--define", "--again", "--steps", "--export-axiom", "--bundle"] {
            let mut invalid = args.to_vec();
            invalid.extend([flag.into(), "extra".into()]);
            assert!(prepare_options(&invalid).is_err(), "{flag}");
        }
        fs::write(&path, "existing").unwrap();
        assert!(prepare_options(&args).is_err());
        fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unsupported_project_lock_is_an_error() {
        if std::env::var_os("TANDOOR_OUT").is_some() { return; }
        let root = std::env::temp_dir().join(files::unique());
        let dir = engine::out_dir(&root);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lock");
        // macOS accepts opening a FIFO for writing but rejects flock on it.
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        let _reader = fs::File::options().read(true).write(true).open(&path).unwrap();
        let out: Out = Arc::new(|_, _| panic!("unexpected lock contention"));
        let error = alone(&root, &out).unwrap_err();
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        files::remove(&root).unwrap();
    }

    #[test]
    fn warm_engine_updates_source_sets_when_variant_keeps_its_name() {
        // This test owns only its temporary project, never an external output directory.
        if std::env::var_os("TANDOOR_OUT").is_some() { return; }
        let root = std::env::temp_dir().join(format!("tandoor-variant-{}", files::unique()));
        files::write(&root.join("tandoor.xdl"), b"project { name \"variants\", tools { kotlin \"2.3.0\" } }\n").unwrap();
        let mut held = None;
        for (config, sets) in [
            ("buildTypes [demoDebug: {}]", vec!["main", "demoDebug"]),
            ("flavors [demo: { dimension :tier }]", vec!["main", "demo", "debug", "demoDebug"]),
        ] {
            let module = format!("androidLibrary {{ namespace \"com.example.ui\", compileSdk 36, minSdk 24, {config} }}\n");
            files::write(&root.join("ui/tandoor.xdl"), module.as_bytes()).unwrap();
            let p = tandoor_xdl::load(&root, &[]).unwrap();
            let v = p.module(":ui").unwrap().variants().into_iter().find(|v| v.name == "demoDebug").unwrap();
            let e = engine(p, Lock::default(), v, ":ui", &mut held).unwrap();
            assert_eq!(e.sets(e.p.module(":ui").unwrap()), sets);
        }
        files::remove(&root).unwrap();
    }

    #[test]
    fn device_batches_require_distinct_locked_assembly_targets() {
        let out: Out = Arc::new(|_, _| panic!("unexpected output"));
        for (args, message) in [
            ("", "--assemble-only --locked"),
            ("--locked", "--assemble-only --locked"),
            ("--assemble-only", "--assemble-only --locked"),
            ("--assemble-only --locked :app", "only once"),
            ("--assemble-only --locked --module :other", "positionally"),
            ("--assemble-only --locked --device emulator", "without --device"),
            ("--assemble-only --locked --only Test", "without --device"),
            ("--assemble-only --locked --profile-output dir", "--profile-output"),
            ("--assemble-only --locked --helper-apk file.apk", "--helper-apk"),
        ] {
            let args = format!("device-test :app :lib {args}").split_whitespace().map(String::from).collect::<Vec<_>>();
            assert!(go(&args, &mut None, &out).unwrap_err().contains(message), "{args:?}");
        }
    }

    #[test]
    fn profile_output_requires_a_single_device_run_destination() {
        let out: Out = Arc::new(|_, _| panic!("unexpected output"));
        for args in [
            "device-test --keep-profile-inputs", "build --keep-profile-inputs",
            "device-test --profile-output", "device-test --profile-output --json",
            "device-test --profile-output a --profile-output b", "device-test --profile-output a --assemble-only",
            "device-test --profile-output a --orchestrator", "build --profile-output a",
        ] {
            let args = args.split_whitespace().map(String::from).collect::<Vec<_>>();
            assert!(go(&args, &mut None, &out).unwrap_err().contains("--profile-output"));
        }
    }

    #[test] fn takes_messages_apart() {
        let t = |m: &str| Problem::of(Path::new("/p"), m).to_string();
        assert_eq!(t("file:///p/a/B.kt:59:38 Type: wrong"), "a/B.kt:59:38: Type: wrong"); assert_eq!(t("file:///p/a/B.java:7 no"), "a/B.java:7: no"); assert_eq!(t("file:///q/B.kt no"), "/q/B.kt: no"); assert_eq!(t("something else"), "something else");
        assert_eq!(t("file:///p/a b/B.kt:59:38 Type: wrong"), "a b/B.kt:59:38: Type: wrong"); assert_eq!(t("file:///p/a b/B.kt wrong:3 no"), "a b/B.kt: wrong:3 no"); assert_eq!(t("file:///p/a%20b/B.kt:5:3 no"), "a b/B.kt:5:3: no");
        let p = Problem::all(Path::new("/p"), "a/tandoor.xdl:5:3: no such word\n  fix: write it\nmore"); assert_eq!((p.len(), p[0].line, p[0].fix.as_deref(), p[1].text.as_str()), (2, Some(5), Some("write it"), "more"));
    }
    #[test]
    fn referenced_fixtures_walk_transitively_and_preserve_tests() {
        let root = std::env::temp_dir().join(format!("tandoor-main-tf-{}", files::unique()));
        let write = |f: &str, text: &str| files::write(&root.join(f), text.as_bytes()).unwrap();
        write("tandoor.xdl", "project {\n  name \"tf\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        write("core/tandoor.xdl", "jvmLibrary { java 17, testing { fixtures {} } }\n");
        write("mid/tandoor.xdl", "jvmLibrary {\n  java 17\n  testing { fixtures {} }\n  testDependencies { fixtures { api [{ testFixtures :projects.core }] } }\n}\n");
        write("app/tandoor.xdl", "jvmLibrary {\n  java 17\n  dependencies { implementation [{ testFixtures :projects.mid }] }\n}\n");
        write("app/src/test/java/AppTest.java", "public class AppTest {}\n");
        write("other/tandoor.xdl", "jvmLibrary { java 17, testing { fixtures {} } }\n");

        let mut p = tandoor_xdl::load(&root, &[]).unwrap();
        with_referenced_fixtures(&mut p);
        fn paths(p: &tandoor_xdl::project::Project) -> Vec<&str> { p.modules.iter().map(|m| m.path.as_str()).collect() }
        // Transitive closure adds both :mid@testFixtures and :core@testFixtures, but not unrelated :other@testFixtures or @test.
        assert_eq!(paths(&p), [":app", ":core", ":core@testFixtures", ":mid", ":mid@testFixtures", ":other"]);

        // Calling with_tests afterwards still adds :app@test and :other@testFixtures without duplicating existing fixtures.
        let before: BTreeSet<String> = p.modules.iter().map(|m| m.path.clone()).collect();
        with_tests(&mut p);
        assert_eq!(paths(&p), [":app", ":app@test", ":core", ":core@testFixtures", ":mid", ":mid@testFixtures", ":other", ":other@testFixtures"]);

        // Lock recorded with tests + fixtures stays fresh for both build (with referenced fixtures) and test runs.
        let mut l = Lock::default();
        l.note(&p);
        assert!(l.tests());
        assert_eq!(l.stale(&p), None);

        // Restoring `before` (as write_lock does during build/lock) keeps referenced fixtures and drops test-only modules.
        p.modules.retain(|m| before.contains(&m.path));
        assert_eq!(paths(&p), [":app", ":core", ":core@testFixtures", ":mid", ":mid@testFixtures", ":other"]);
        assert_eq!(l.stale(&p), None);

        // A lock recorded WITHOUT tests does not claim `tests()` just because it has referenced `@testFixtures`.
        let mut build_only = Lock::default();
        build_only.note(&p);
        assert!(!build_only.tests());
        assert_eq!(build_only.stale(&p), None);
        with_tests(&mut p);
        assert!(build_only.stale(&p).unwrap().contains("no libraries for tests"));

        files::remove(&root).unwrap();
    }

    #[test]
    fn library_only_and_root_projects_select_targets_and_preserve_run_error() {
        let root = std::env::temp_dir().join(format!("tandoor-libonly-{}", files::unique()));
        let w = |f: &str, text: &str| files::write(&root.join(f), text.as_bytes()).unwrap();
        w("tandoor.xdl", "project {\n  name \"libs\"\n  tools { kotlin \"2.3.0\" }\n}\n");
        w("core/tandoor.xdl", "jvmLibrary { java 17 }\n");
        w("ui/tandoor.xdl", "androidLibrary { namespace \"com.example.ui\", compileSdk 36, minSdk 24 }\n");

        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let how = How::default();
        // APK-only `choose` still reports exact error when no application exists.
        assert_eq!(choose(&p, None, &how).unwrap_err(), "this project has no application");
        let (anchor, v, targets) = library_targets(&p, &how).unwrap();
        assert_eq!((anchor.as_str(), v.name.as_str()), (":ui", "debug"));
        assert_eq!(targets, [(":core".into(), String::new()), (":ui".into(), "debug".into())]);

        // Root androidApplication is selected automatically by `choose`.
        w("tandoor.xdl", "project {\n  name \"solo\"\n  tools { kotlin \"2.3.0\" }\n}\n\nandroidApplication {\n  applicationId \"com.example.solo\"\n  namespace \"com.example.solo\"\n  compileSdk 36\n  minSdk 24\n}\n");
        let p2 = tandoor_xdl::load(&root, &[]).unwrap();
        let (app, v2) = choose(&p2, None, &how).unwrap();
        assert_eq!((app.as_str(), v2.name.as_str()), (":", "debug"));

        files::remove(&root).unwrap();
    }
}
