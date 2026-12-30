//! Compilation and linking of Kotlin/Native targets. Each compilation has its
//! own locked class path and a content stamp for both its inputs and output.
use crate::{
    engine::{hash, out_dir, s, Res},
    files::{self, Store},
    lock::{self, Lock},
    solve, test, How, Out,
};
use tandoor_xdl::project::{Kmp, Metro, Module, Project};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

pub fn select(p: &Project, module: Option<&str>, target: &str) -> Res<String> {
    let mut matches = p.modules.iter().filter(|m| {
        !m.is_synthetic()
            && m.kotlin
                .kmp
                .as_ref()
                .is_some_and(|k| module.is_none_or(|n| k.project == n) && k.target == target)
    });
    let m = matches
        .next()
        .ok_or_else(|| format!("{} has no {target} target", module.unwrap_or("this project")))?;
    if matches.next().is_some() {
        return Err(format!("choose a module for --target {target}"));
    }
    Ok(m.path.clone())
}

fn distribution(version: &str) -> Res<PathBuf> {
    let host = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "macos-aarch64",
        ("macos", "x86_64") => "macos-x86_64",
        ("linux", "x86_64") => "linux-x86_64",
        _ => "unsupported-host",
    };
    let home = env::var_os("TANDOOR_KONAN_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env::var_os("HOME").unwrap_or_default())
            .join(".konan")
            .join(format!("kotlin-native-prebuilt-{host}-{version}"))
    });
    if !home.join("bin/konanc").is_file() || !home.join("konan/lib").is_dir() {
        return Err(format!("Kotlin/Native {version} missing at {}. Install the {host} prebuilt distribution or set TANDOOR_KONAN_HOME to its directory containing bin/konanc",home.display()));
    }
    home.canonicalize().map_err(files::err(&home))
}

fn digest(paths: &[PathBuf]) -> Res<String> {
    fingerprint(paths, files::sha256)
}

// Re-enumerate the distribution so added and removed files always count.
// Cache only toolchain hashes, never the project inputs or produced KLIBs.
// A cold launcher and the server use the very same digest algorithm.
fn tool_digest(paths: &[PathBuf]) -> Res<String> {
    thread_local! { static TOOLS: files::Hashes = files::Hashes::default(); }
    TOOLS.with(|hashes| fingerprint(paths, |file| Ok(hashes.of(file)?.to_hex().to_string())))
}

fn fingerprint(paths: &[PathBuf], content: impl Fn(&Path) -> Res<String>) -> Res<String> {
    let mut parts = vec![];
    for p in paths {
        for f in if p.is_dir() { files::list_all(p) } else { vec![p.clone()] } {
            parts.extend([s(&f), content(&f)?]);
        }
    }
    Ok(hash(parts))
}

struct Native<'a> {
    p: &'a Project,
    l: &'a Lock,
    store: Store,
    bin: PathBuf,
    tool: String,
    offline: bool,
    built: BTreeMap<String, PathBuf>,
    active: BTreeSet<String>,
    ran: Vec<Value>,
    planned: usize,
}

fn section(k: &Kmp, test: bool) -> String {
    lock::key("klib", &format!("{}{}", k.project, if test { "@test" } else { "" }), k.target)
}

// These options affect the linked runtime. Limit the property lookup to
// supported names. konanc only warns and falls back for unknown values.
fn binary_options(outside: &tandoor_xdl::outside::Outside) -> Res<Vec<String>> {
    use tandoor_xdl::outside::{Source, SourceKind};
    let mut args = Vec::new();
    for key in ["gc", "smallBinary"] {
        let name = format!("kotlin.native.binary.{key}");
        let value = outside.look_up(&Source {
            kind: SourceKind::Property, name: name.clone(),
            otherwise: Some(String::new()), at: "gradle.properties".into(),
        })?;
        match (key, value.as_str()) {
            (_, "") => continue,
            ("smallBinary", "true" | "false") |
            ("gc", "cms" | "pmcs" | "stwms" | "noop" | "concurrent_mark_and_sweep"
                | "parallel_mark_concurrent_sweep" | "stop_the_world_mark_and_sweep") => {}
            _ => return Err(format!("unsupported {name} in gradle.properties")),
        }
        args.push(format!("-Xbinary={key}={value}"));
    }
    Ok(args)
}

impl<'a> Native<'a> {
    fn classpath(&mut self, k: &Kmp, test: bool) -> Res<Vec<PathBuf>> {
        let key = section(k, test);
        let list = self
            .l
            .lists
            .get(&key)
            .ok_or_else(|| format!("tandoor.lock has no [{key}]. Run tandoor lock"))?;
        solve::fetch(
            self.p,
            self.l,
            list.iter().map(String::as_str).filter(|n| !n.starts_with([':', '.'])),
            &self.store,
            self.offline,
        )?;
        let mut cp = vec![];
        for name in list {
            if name.starts_with(':') {
                let dep = self
                    .p
                    .module(name)
                    .ok_or_else(|| format!("unknown project {name} in [{key}]"))?;
                if dep.konan() != k.konan {
                    return Err(format!("{name} does not provide {}", k.target));
                }
                cp.push(self.library(dep)?);
            } else if name.starts_with("./") {
                cp.push(self.p.root.join(name));
            } else {
                cp.extend(self.verified(name)?);
            }
        }
        for f in &cp {
            if !f.extension().is_some_and(|x| x == "klib") {
                return Err(format!("{}: expected a .klib for {}", f.display(), k.target));
            }
        }
        Ok(cp)
    }

    fn verified(&self, name: &str) -> Res<Vec<PathBuf>> {
        let paths = self.l.files(name, &self.store)?;
        for (f, e) in paths.iter().zip(&self.l.libraries[name]) {
            if files::sha256(f)? != e.sum {
                return Err(format!("{} differs from tandoor.lock", f.display()));
            }
        }
        Ok(paths)
    }

    fn dir(&self, k: &Kmp) -> PathBuf {
        let rel = k.project.trim_start_matches(':').replace(':', "/");
        out_dir(&self.p.root)
            .join(k.target)
            .join(if rel.is_empty() { "@root" } else { &rel })
    }

    fn library(&mut self, m: &'a Module) -> Res<PathBuf> {
        if let Some(f) = self.built.get(&m.path) {
            return Ok(f.clone());
        }
        if !self.active.insert(m.path.clone()) {
            return Err(format!("cyclic native dependency at {}", m.path));
        }
        let k = m.kotlin.kmp.as_ref().unwrap();
        // Native compilation does not use the JVM KSP worker. Do not silently
        // build a klib without the processors declared on this target.
        if m.dependencies.iter().any(|d| d.bucket == tandoor_xdl::project::Bucket::Ksp && d.scope == tandoor_xdl::project::Scope::Main) {
            return Err(format!("{}: Kotlin/Native KSP for {} is not supported", k.project, k.target));
        }
        let cp = self.classpath(k, false)?;
        let name = k.project.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or("root");
        let file = self.dir(k).join(format!("{name}.klib"));
        if m.features.compose_resources.is_some() {
            let start = Instant::now();
            self.planned += 1;
            if crate::compose::prepare(&self.p.root, m, &self.dir(k), &files::Hashes::default())? {
                self.ran.push(json!({"step": format!("{} {} composeResources", k.project, k.target),
                    "seconds":start.elapsed().as_secs_f32(), "why":"Compose resources or outputs changed"}));
            }
        }
        self.compile(m, "library", &file, cp, vec![])?;
        self.active.remove(&m.path);
        self.built.insert(m.path.clone(), file.clone());
        Ok(file)
    }

    fn compile(&mut self, m: &Module, kind: &str, file: &Path, mut inputs: Vec<PathBuf>, mut args: Vec<String>) -> Res {
        let k = m.kotlin.kmp.as_ref().unwrap();
        let test = kind == "program";
        let target = m.konan().unwrap();
        args.extend([
            "-target".into(),
            target.into(),
            "-produce".into(),
            kind.into(),
            "-o".into(),
            s(file),
        ]);
        for l in &inputs {
            args.extend(["-l".into(), s(l)]);
        }
        if kind != "library" {
            args.extend(binary_options(&self.p.outside)?);
        }
        // Gradle keeps the fully qualified module identity in the KLIB but
        // uses the project basename to prefix Objective-C declarations.
        if kind == "library" && !m.kotlin.arguments.iter().any(|arg| arg.starts_with("-Xshort-module-name=")) {
            let short = k.project.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or("root");
            args.push(format!("-Xshort-module-name={short}"));
        }
        if kind == "framework" || (kind == "library" && !m.kotlin.arguments.iter().any(|arg| arg == "-Xexport-kdoc")) {
            args.push("-Xexport-kdoc".into());
        }
        if kind != "framework" {
            let name = m
                .kotlin
                .module_name
                .clone()
                .unwrap_or_else(|| k.project.trim_start_matches(':').replace(':', "_"));
            args.extend([
                "-module-name".into(),
                format!(
                    "{}{}",
                    if name.is_empty() { "root" } else { &name },
                    if test { "_test" } else { "" }
                ),
                "-Xmulti-platform".into(),
                "-Xexpect-actual-classes".into(),
                format!("-Xklib-relative-path-base={}", self.p.root.display()),
            ]);
            args.extend(m.kotlin.opt_in.iter().map(|o| format!("-opt-in={o}")));
            args.extend(m.kotlin.arguments.iter().cloned());
            if m.kotlin
                .warnings_as_errors
                .as_ref()
                .map(|w| self.p.outside.switch(w))
                .transpose()?
                .unwrap_or(false)
            {
                args.push("-Werror".into());
            }
            let mut tools = vec![];
            if m.features.kotlin_serialization {
                tools.push("serialization".to_string());
            }
            if m.features.compose.is_some() {
                tools.push("compose".to_string());
            }
            if let Some(metro) = &m.features.metro {
                tools.push("metro".to_string());
                for (name, value) in metro.told() {
                    args.extend(["-P".into(), format!("plugin:{}:{name}={value}", Metro::PLUGIN)]);
                }
                args.extend(Metro::order());
            }
            for plugin in m.features.compiler_plugins.iter().filter(|p| !p.tests_only || test) {
                if let Some(d) = &plugin.dep {
                    tools.push(lock::compiler_plugin(d));
                }
                if let Some(jar) = &plugin.jar {
                    let f = self.p.root.join(&m.dir).join(jar);
                    if self.l.list(&lock::local_plugin(m, &plugin.id)) != [files::sha256(&f)?] {
                        return Err(format!("{jar} differs from tandoor.lock"));
                    }
                    args.push(format!("-Xplugin={}", f.display()));
                    inputs.push(f);
                }
                let (options, folders) = plugin.told(&file.with_extension("plugins"));
                for d in folders { fs::create_dir_all(&d).map_err(files::err(&d))?; }
                for opt in options {
                    args.extend(["-P".into(), format!("plugin:{}:{opt}", plugin.id)]);
                }
            }
            for tool in tools {
                if self.l.parts(&tool).next().is_none() {
                    return Err(format!("tandoor.lock has no compiler plugin for [tool {tool}]. Run tandoor lock"));
                }
                solve::fetch(
                    self.p,
                    self.l,
                    self.l.parts(&tool).map(String::as_str),
                    &self.store,
                    self.offline,
                )?;
                for n in self.l.parts(&tool) {
                    for f in self.verified(n)? {
                        args.push(format!("-Xplugin={}", f.display()));
                        inputs.push(f);
                    }
                }
            }
            let base = self.p.root.join(&m.dir);
            let mut common = vec![];
            let mut sources = vec![];
            let sets = k.sets(test);
            let mut fragments = vec![];
            for set in &sets {
                let dirs = std::iter::once(base.join("src").join(&set).join("kotlin")).chain(
                    m.sources
                        .iter()
                        .filter(|(x, _)| x == set)
                        .flat_map(|(_, dirs)| dirs)
                        .filter(|(kind, _)| *kind == "kotlin")
                        .map(|(_, dir)| base.join(dir)),
                );
                let generated = (!test && m.features.compose_resources.is_some()
                    && (set == "commonMain" || Some(set) == sets.last()))
                    .then(|| crate::compose::sources(&self.dir(k), set == "commonMain"));
                for dir in dirs.chain(generated) {
                    for f in files::list(&dir, &|n| n.ends_with(".kt")) {
                        if matches!(set.as_str(), "commonMain" | "commonTest") {
                            common.push(s(&f));
                        }
                        fragments.push(format!("{set}:{}", f.display()));
                        sources.push(f);
                    }
                }
            }
            if sources.is_empty() {
                return Err(format!(
                    "{} has no Kotlin {} sources for {}",
                    k.project,
                    if test { "test" } else { "main" },
                    k.target
                ));
            }
            if !common.is_empty() {
                args.push(format!("-Xcommon-sources={}", common.join(",")));
            }
            // Unlike a two-level common/platform split these edges also allow
            // an intermediate set to provide an actual or introduce an expect.
            args.push(format!("-Xfragments={}", sets.join(",")));
            args.push(format!("-Xfragment-sources={}", fragments.join(",")));
            let edges = k.refines(test);
            args.push(format!("-Xfragment-refines={}", edges.join(",")));
            args.extend(sources.iter().map(|p| s(p)));
            inputs.extend(sources);
        } else {
            inputs.push(self.built[&m.path].clone());
        }
        self.planned += 1;
        let step = format!("{} {} {kind}", k.project, k.target);
        let key = hash([self.tool.clone(), hash(&args), digest(&inputs)?]);
        let stamp = file.with_extension(format!("{kind}.inputs"));
        let result = || digest(&[file.to_path_buf()]);
        if file.exists() && fs::read_to_string(&stamp).is_ok_and(|v| result().is_ok_and(|d| v == format!("{key} {d}"))) {
            return Ok(());
        }
        files::remove(&stamp)?;
        files::remove(file)?;
        fs::create_dir_all(file.parent().unwrap()).map_err(files::err(file))?;
        let start = Instant::now();
        // Keep third-party plugin state, including Metro's, out of the shared compiler.
        let warm = if kind == "library" && m.features.metro.is_none()
            && m.features.compiler_plugins.is_empty()
            && !m.kotlin.arguments.iter().any(|a| a.starts_with("-Xplugin")) {
            crate::konan_worker::compile(&self.p.root, &self.bin, &self.p.kotlin_version, &self.tool, &args)
        } else {
            None
        };
        if let Some(result) = warm {
            result.map_err(|e| format!("{step} failed:\n{e}"))?;
        } else {
            let r = Command::new(&self.bin)
                .current_dir(&self.p.root)
                .args(&args)
                .output()
                .map_err(files::err(&self.bin))?;
            if !r.status.success() {
                return Err(format!(
                    "{step} failed ({}):\n{}{}",
                    r.status,
                    String::from_utf8_lossy(&r.stdout),
                    String::from_utf8_lossy(&r.stderr)
                ));
            }
        }
        if !file.exists() { return Err(format!("{step} did not produce {}", file.display())); }
        if hash([self.tool.clone(), hash(&args), digest(&inputs)?]) != key {
            return Err(format!("{step}: inputs changed during compilation, build again"));
        }
        files::write(&stamp, format!("{key} {}", result()?).as_bytes())?;
        self.ran
            .push(json!({"step":step,"seconds":start.elapsed().as_secs_f32(),"why":"inputs or outputs changed"}));
        Ok(())
    }
}

pub fn run(root: &Path, mut p: Project, paths: &[String], want: Option<&test::Want>, how: &How, out: &Out) -> Res {
    let l = crate::locked_targets(root, &mut p, &[], how, out)?;
    let result = execute(root, &p, &l, paths, want, how, out)?;
    if how.json && want.is_none() { out('o', &result.to_string()); }
    Ok(())
}

pub fn build_native(root: &Path, p: &Project, l: &Lock, paths: &[String], how: &How, out: &Out) -> Res<Vec<Value>> {
    paths.iter().map(|path| execute(root, p, l, std::slice::from_ref(path), None, how, out)).collect()
}

pub fn combine(result: &mut Value, reports: Vec<Value>, start: Instant) {
    for mut report in reports {
        let target = report["target"].take();
        for key in ["artifacts", "steps", "warnings"] {
            let list = result[key].as_array_mut().unwrap();
            for mut item in report[key].as_array_mut().unwrap().drain(..) {
                if key == "artifacts" { item["target"] = target.clone(); }
                if key != "warnings" || !list.contains(&item) { list.push(item); }
            }
        }
        result["planned"] = json!(result["planned"].as_u64().unwrap() + report["planned"].as_u64().unwrap());
    }
    result["seconds"] = json!(start.elapsed().as_secs_f32());
}

fn execute(root: &Path, p: &Project, l: &Lock, paths: &[String], want: Option<&test::Want>, how: &How, out: &Out) -> Res<Value> {
    let start = Instant::now();
    let first = p.module(&paths[0]).unwrap().kotlin.kmp.as_ref().unwrap().clone();
    let target = first.konan.unwrap();
    if want.is_some()
        && !matches!(
            (env::consts::OS, env::consts::ARCH, target),
            ("macos", "aarch64", "macos_arm64") | ("linux", "x86_64", "linux_x64")
        )
    {
        return Err(format!("{} tests require a matching native host", first.target));
    }
    if how.framework && target == "linux_x64" {
        return Err("frameworks require an Apple target".into());
    }
    let home = distribution(&p.kotlin_version)?;
    let bin = home.join("bin/konanc");
    let tool = tool_digest(&[
        bin.clone(),
        home.join("bin/run_konan"),
        home.join("konan/lib"),
        home.join("konan/konan.properties"),
        home.join("klib/common/stdlib"),
        home.join("klib/platform").join(target),
    ])?;
    let warnings = crate::moving::warnings(p, l, p.default_variant.as_deref().unwrap_or(""))?;
    let mut n = Native {
        p,
        l,
        store: Store::open(),
        bin,
        tool,
        offline: how.offline,
        built: BTreeMap::new(),
        active: BTreeSet::new(),
        ran: vec![],
        planned: 0,
    };
    let mut modules = vec![];
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    let mut failures = vec![];
    for path in paths {
        let m = p.module(path).unwrap();
        let k = m.kotlin.kmp.as_ref().unwrap();
        let lib = n.library(m)?;
        if let Some(w) = want {
            if !w.define.is_empty() {
                return Err("--define is only for JVM tests".into());
            }
            let mut cp = n.classpath(k, true)?;
            cp.push(lib.clone());
            let exe = n.dir(k).join("tests.kexe");
            n.compile(m, "program", &exe, cp, vec!["-tr".into(), "-friend-modules".into(), s(&lib)])?;
            let mut cmd = Command::new(&exe);
            if !w.only.is_empty() {
                cmd.arg(format!("--ktest_gradle_filter={}", w.only.join(",")));
            }
            let r = cmd.current_dir(root.join(&m.dir)).output().map_err(files::err(&exe))?;
            let report = String::from_utf8_lossy(&r.stdout);
            let (ok, bad, ignored) = counts(&report)?;
            if !r.status.success() || bad > 0 {
                let message = format!("{report}{}", String::from_utf8_lossy(&r.stderr));
                if bad == 0 {
                    return Err(message);
                }
                failures.push(json!({"module":k.project,"message":message}));
                if !how.json {
                    out('e', &message);
                }
            }
            passed += ok;
            failed += bad;
            skipped += ignored;
            modules.push(json!({"module":k.project,"passed":ok,"failed":bad,"skipped":ignored}));
        } else {
            let mut result =
                json!({"ok":true,"module":k.project,"klib":lib,"artifact":lib,"target":k.target,"warnings":warnings});
            let mut artifacts = vec![json!({"kind":"klib","module":k.project,"file":lib})];
            if !how.klib && (how.framework || k.framework.is_some()) {
                let (name, static_link) = k.framework.clone().unwrap_or_else(|| ("Shared".into(), false));
                let file = n.dir(k).join(format!("{name}.framework"));
                let mut args = vec![format!("-Xinclude={}", lib.display())];
                // Request the Kotlin/Native debugger runtime only on explicit
                // debug links. Keep ordinary KLIBs free of debug link flags.
                if how.variant.as_deref() == Some("debug") {
                    args.push("-g".into());
                }
                if static_link {
                    args.push("-Xstatic-framework".into());
                }
                let cp = n.classpath(k, false)?;
                n.compile(m, "framework", &file, cp, args)?;
                result["framework"] = json!(file);
                artifacts.push(json!({"kind":"framework","module":k.project,"file":file}));
            }
            let roots: Vec<_> = n.built.keys().filter_map(|name| {
                let dep = p.module(name)?;
                dep.features.compose_resources.as_ref()?;
                Some(n.dir(dep.kotlin.kmp.as_ref()?).join("compose-generated/resources"))
            }).collect();
            let resources = n.dir(k).join("compose-resources");
            if !roots.is_empty() {
                let since = Instant::now();
                n.planned += 1;
                if crate::compose::stage_native(&resources, &roots)? {
                    n.ran.push(json!({"step":format!("{} {} stageComposeResources", k.project, k.target),
                        "seconds":since.elapsed().as_secs_f32(), "why":"native resource payload changed"}));
                }
                result["composeResources"] = json!(resources);
                artifacts.push(json!({"kind":"composeResources","module":k.project,"file":resources}));
            } else {
                files::remove(&resources)?;
            }
            result["artifacts"] = json!(artifacts);
            result["steps"] = json!(n.ran);
            result["planned"] = json!(n.planned);
            result["seconds"] = json!(start.elapsed().as_secs_f32());
            if how.json {
                return Ok(result);
            } else {
                for note in &warnings {
                    out('o', note);
                }
                if how.steps {
                    for step in &n.ran {
                        out('o', step["step"].as_str().unwrap());
                    }
                }
                out('o', &format!("{} steps ran of {}", n.ran.len(), n.planned));
                for a in artifacts {
                    out('o', a["file"].as_str().unwrap());
                }
            }
        }
    }
    if want.is_some() {
        if passed + failed + skipped == 0 {
            return Err("no native tests matched".into());
        }
        if how.json {
            out('o',&json!({"ok":failed==0,"modules":modules,"passed":passed,"failed":failed,"skipped":skipped,"failures":failures,"seconds":start.elapsed().as_secs_f32(),"warnings":warnings}).to_string());
        } else {
            out('o', &format!("{passed} passed, {failed} failed, {skipped} skipped"));
        }
        if failed > 0 {
            return Err(String::new());
        }
    }
    Ok(Value::Null)
}

fn counts(text: &str) -> Res<(usize, usize, usize)> {
    let mut counts = [0; 3];
    let mut summary = false;
    for line in text.lines() {
        if line.starts_with("[==========]") && line.contains(" ran.") {
            summary = true;
        }
        if !summary {
            continue;
        }
        for (i, prefix) in ["[  PASSED  ] ", "[  FAILED  ] ", "[  SKIPPED ] "].iter().enumerate() {
            if let Some(n) = line
                .strip_prefix(prefix)
                .and_then(|x| x.split_whitespace().next()?.parse().ok())
            {
                counts[i] = n;
            }
        }
    }
    if !summary {
        return Err(format!("missing Kotlin/Native test summary:\n{text}"));
    }
    Ok((counts[0], counts[1], counts[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_binary_options_are_validated_and_scoped() {
        use tandoor_xdl::outside::Outside;
        assert!(binary_options(&Outside::default()).unwrap().is_empty());
        let opts = |gc: &str, small: &str| binary_options(&Outside::from_maps(Default::default(), [
            ("kotlin.native.binary.gc".into(), gc.into()),
            ("kotlin.native.binary.smallBinary".into(), small.into()),
            ("kotlin.native.binary.other".into(), "unrelated".into()),
        ].into()));
        assert_eq!(opts("cms", "true").unwrap(), ["-Xbinary=gc=cms", "-Xbinary=smallBinary=true"]);
        assert!(opts("unknown", "true").is_err());
        assert!(opts("pmcs", "yes").is_err());
    }

    #[test]
    fn native_counts_require_a_complete_summary_and_ignore_repeated_names() {
        let output = "[ RUN      ] Check.failed\n\
                      [  FAILED  ] Check.failed (0 ms)\n\
                      [==========] 3 tests from 1 test cases ran. (2 ms total)\n\
                      [  PASSED  ] 1 tests.\n\
                      [  SKIPPED ] 1 test, listed below:\n\
                      [  SKIPPED ] Check.skipped\n\
                      [  FAILED  ] 1 test, listed below:\n\
                      [  FAILED  ] Check.failed\n";
        assert_eq!(counts(output), Ok((1, 1, 1)));
        assert!(counts("[  PASSED  ] 1 tests.").is_err());
    }

    #[test]
    fn import_checks_every_target_and_its_files() {
        let mut lock = Lock::default();
        let mut model = json!({"modules":[{
            "kind":"kmpLibrary", "path":":shared", "variant":"debug",
            "kmp":{"targets":{
                "android":{"compile":[],"runtime":[]},
                "jvm":{"compile":[],"runtime":[]},
                "macosArm64":{"compile":[{"lib":"g:lib:1","files":["/cache/mac.klib"]}]}
            }}
        }]});
        for kind in ["compile", "runtime"] {
            for (path, variant) in [(":shared", "debug"), (":shared@jvm", "")] {
                lock.lists.insert(lock::key(kind, path, variant), vec![]);
            }
        }
        lock.lists.insert("klib :shared macosArm64".into(), vec!["g:lib:1".into()]);
        lock.libraries.insert(
            "g:lib:1".into(),
            vec![lock::Entry {
                file: "mac.klib".into(),
                sum: "f".repeat(64),
                from: "mavenCentral".into(),
                at: None,
            }],
        );
        assert!(lock.against(&model).0.is_empty());
        let targets = &mut model["modules"][0]["kmp"]["targets"];
        targets["macosArm64"]["compile"][0]["files"][0] = json!("ios.klib");
        targets["android"]["runtime"] = json!([{"module":":other"}]);
        targets["jvm"]["compile"] = json!([{"module":":another"}]);
        let gaps = lock.against(&model).0;
        for expected in ["ios.klib", ":other", ":another"] {
            assert!(gaps.iter().any(|g| g.contains(expected)), "{gaps:?}");
        }
    }
}
