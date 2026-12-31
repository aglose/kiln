//! Convert only edges and files selected by the configured targets. Never glob a package.
use super::{
    label_parts,
    maven::{Artifact, Pins},
    query::{Graph, Rule},
    Options, Res,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use tandoor_xdl::{
    format::format,
    project::{Evaluated, Sources, FILE},
    syntax::quote,
};

#[derive(Default)]
pub(super) struct Plan {
    pub modules: BTreeMap<String, String>,
    pub xdl: BTreeMap<String, String>,
    pub sources: BTreeMap<PathBuf, PathBuf>,
    /// Files that the original tool derives from its rules, with their content.
    pub generated: BTreeMap<PathBuf, String>,
    pub pins: Pins,
    /// What the copy leaves out or does differently, for a person to judge.
    pub notes: BTreeSet<String>,
}

fn module(label: &str) -> Res<String> {
    let (package, target) = label_parts(label)?;
    let raw = if package.is_empty() {
        target.to_string()
    } else if package.rsplit('/').next() == Some(target) {
        package.into()
    } else {
        format!("{package}/{target}")
    };
    let parts: Vec<_> = raw
        .split('/')
        .map(|part| {
            let id = part.replace(['-', '.'], "_");
            if id.starts_with(|c: char| !c.is_ascii_alphabetic())
                || matches!(id.as_str(), "build" | "src" | "target" | "node_modules")
            {
                format!("m_{id}")
            } else {
                id
            }
        })
        .collect();
    Ok(parts.join("/"))
}

/// The files of an attribute, with those of local file groups in their place.
fn files(g: &Graph, r: &Rule, key: &str) -> Res<Vec<String>> {
    fn add(
        g: &Graph,
        values: Vec<&str>,
        seen: &mut BTreeSet<String>,
        out: &mut Vec<String>,
    ) -> Res {
        for value in values {
            let label = g.label(value);
            if !seen.insert(label.clone()) {
                continue;
            }
            match g.rules.get(&label).filter(|r| r.kind == "filegroup") {
                Some(_) => add(g, strings(g.rule(&label)?, "srcs")?, seen, out)?,
                None => out.push(value.into()),
            }
        }
        Ok(())
    }
    let mut out = vec![];
    add(g, strings(r, key)?, &mut BTreeSet::new(), &mut out)?;
    Ok(out)
}

fn strings<'a>(r: &'a Rule, key: &str) -> Res<Vec<&'a str>> {
    let Some(value) = r.attrs.get(key) else {
        return Ok(vec![]);
    };
    if value.is_null() {
        return Ok(vec![]);
    }
    let bad = || format!("unsupported {key} in {}", r.kind);
    value
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|s| s.as_str().ok_or_else(bad))
        .collect()
}

// Bazel reports explicitly supplied attributes. Buck2 also reports defaults.
// Reject unfamiliar work instead of silently dropping plugins or compiler settings.
fn check(r: &Rule, kind: &str) -> Res {
    for (key, value) in &r.attrs {
        if value.is_null()
            || value == false
            || value == ""
            || value.as_array().is_some_and(Vec::is_empty)
            || value.as_object().is_some_and(|o| o.is_empty())
        {
            continue;
        }
        match key.as_str() {
            "name"
            | "buck.type"
            | "buck.package"
            | "visibility"
            | "within_view"
            | "licenses"
            | "labels"
            | "contacts"
            | "tags"
            | "testonly"
            | "tests"
            | "target_compatible_with"
            | "compatible_with"
            | "exec_compatible_with"
            | "default_target_platform"
            | "modifiers"
            | "metadata"
            | "deprecation"
            | "generator_name"
            | "generator_location"
            | "generator_function"
            | "supports_test_execution_caching"
            | "srcs"
            | "resources"
            | "deps"
            | "runtime_deps" => {}
            // Read by their own functions, which refuse what they do not know.
            "javacopts" | "extra_arguments" | "plugins" | "source" | "target" | "java_version" => {}
            "exported_plugins" | "neverlink" if kind != "test" => {}
            "processor_class" | "generates_api" if r.kind == "java_plugin" => {}
            "resources_root" if r.attrs.contains_key("buck.type") => {}
            "extra_kotlinc_arguments" | "module_name" => {}
            "resource_strip_prefix" if !r.attrs.contains_key("buck.type") => {}
            // How Bazel schedules and starts a test. Tandoor runs every test class in the sources.
            "launcher" | "size" | "timeout" | "shard_count" | "flaky" | "test_class"
            | "jvm_flags"
                if kind == "test" => {}
            // Only a release build of an app shrinks.
            "proguard_specs" | "proguard_config" if !kind.starts_with("androidApp") => {}
            "exported_deps" | "exports" | "provided_deps" if kind != "test" => {}
            "manifest" | "custom_package" | "resource_files" if kind.starts_with("android") => {}
            // Buck's debug packaging defaults. The generated app uses Tandoor's
            // debug key and DEX layout. Never copy the original keystore.
            "keystore" if kind == "androidApplication" && r.attrs.contains_key("buck.type") => {}
            "package_type" if value == "debug" => {}
            "cpu_filters" if value == &serde_json::json!(["arm64", "armv7", "x86", "x86_64"]) => {}
            "duplicate_class_checker_enabled" | "strip_libraries" if value == true => {}
            "duplicate_resource_behavior" if value == "allow_by_default" => {}
            "optimization_passes" if value == 1 => {}
            "resource_compression" if value == "disabled" => {}
            "xz_compression_level" if value == 4 => {}
            "primary_dex_patterns"
                if value
                    == &serde_json::json!([
                        "/R^",
                        "/R$",
                        "^com/facebook/buck_generated/AppWithoutResourcesStub^"
                    ]) => {}
            "incremental"
            | "uses_content_based_paths_for_classic_java"
            | "required_for_source_only_abi"
            | "abi_generation_mode"
            | "keep_synthetics_in_class_abi" => {}
            name if name.starts_with('_') && r.attrs.contains_key("buck.type") => {}
            _ => {
                return Err(format!(
                    "unsupported {} attribute {key}. Port its behavior manually",
                    r.kind
                ))
            }
        }
    }
    Ok(())
}

/// The Java level and the processor options of a target. Refuses flags that change the class files in another way.
fn javac(
    r: &Rule,
    label: &str,
    notes: &mut BTreeSet<String>,
) -> Res<(Option<u32>, Vec<(String, String)>)> {
    let level = |v: &str| -> Res<u32> {
        v.strip_prefix("1.")
            .unwrap_or(v)
            .parse()
            .map_err(|_| format!("unsupported Java level {v}"))
    };
    let mut java = None;
    for key in ["java_version", "target", "source"] {
        if let Some(v) = r.attrs.get(key).filter(|v| !v.is_null()) {
            let v = v.as_str().map_or_else(|| v.to_string(), Into::into);
            java = java.max(Some(level(&v)?));
        }
    }
    let mut options = vec![];
    let mut flags = vec![];
    for key in ["javacopts", "extra_arguments"] {
        flags.extend(strings(r, key)?.into_iter().flat_map(str::split_whitespace));
    }
    let mut flags = flags.into_iter();
    while let Some(f) = flags.next() {
        match f {
            "-source" | "--source" | "-target" | "--target" | "--release" | "-release" => {
                let v = flags.next().ok_or_else(|| format!("{f} needs a value"))?;
                java = java.max(Some(level(v)?));
            }
            "-g" => {}
            _ if f.starts_with("-Xlint")
                || f.starts_with("-Xdoclint")
                || f.starts_with("-Xep")
                || matches!(f, "-Werror" | "-nowarn" | "-deprecation") =>
            {
                notes.insert(format!("{label}: compiler check {f} is left out"));
            }
            _ => match f.strip_prefix("-A").filter(|o| !o.is_empty()) {
                Some(o) => {
                    let (k, v) = o.split_once('=').unwrap_or((o, ""));
                    options.push((k.into(), v.into()));
                }
                None => {
                    return Err(format!(
                        "unsupported javac flag {f}. Port its behavior manually"
                    ))
                }
            },
        }
    }
    Ok((java, options))
}

/// The Kotlin settings of a target. The compiler and its flags are the same, so they are passed on. Plugins need more than a flag.
fn kotlinc(g: &Graph, label: &str, r: &Rule, kotlin: bool) -> Res<String> {
    let (mut opt_in, mut other) = (vec![], vec![]);
    for flag in strings(r, "extra_kotlinc_arguments")? {
        if let Some(name) = flag
            .strip_prefix("-Xopt-in=")
            .or_else(|| flag.strip_prefix("-opt-in="))
        {
            opt_in.extend(name.split(',').map(quote));
        } else if flag.starts_with("-X") && !flag.contains("plugin") {
            other.push(quote(flag));
        } else {
            return Err(format!(
                "unsupported Kotlin compiler flag {flag}. Port its behavior manually"
            ));
        }
    }
    let mut body: String = [("optIn", opt_in), ("compilerArguments", other)]
        .iter()
        .filter(|(_, l)| !l.is_empty())
        .map(|(key, l)| format!("{key} [{}]\n", l.join(", ")))
        .collect();
    // Neither tool gives a Java library the Kotlin library.
    if kotlin {
        // It is part of the names of `internal` members in the class files.
        let (package, name) = label_parts(label)?;
        let module = match r.attrs.get("module_name").and_then(Value::as_str) {
            Some(m) if !m.is_empty() => m.to_string(),
            _ if g.buck() && package.is_empty() => name.to_string(),
            _ if g.buck() => format!("{}.{name}", package.replace('/', ".")),
            _ => format!("{}-{}", package.replace('/', "_"), name.replace('/', "_")),
        };
        body.push_str(&format!("moduleName {}\n", quote(&module)));
    } else {
        body.push_str("addStdlib false\n");
    }
    Ok(if body.is_empty() {
        body
    } else {
        format!("kotlin {{\n{body}}}\n")
    })
}

/// `package/root` without `.` and `..`, as Buck2 reads `resources_root`.
fn below(label: &str, root: &str) -> Res<String> {
    let mut parts: Vec<_> = label_parts(label)?
        .0
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    for part in root.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop().ok_or("resources_root leaves the workspace")?;
            }
            p => parts.push(p),
        }
    }
    Ok(parts.join("/"))
}

/// Where Bazel puts a resource in the JAR.
fn resource_path(path: &str, strip: Option<&str>) -> Res<String> {
    if let Some(prefix) = strip {
        return path
            .strip_prefix(prefix.trim_end_matches('/'))
            .and_then(|p| p.strip_prefix('/'))
            .map(Into::into)
            .ok_or_else(|| format!("resource {path} is not below resource_strip_prefix {prefix}"));
    }
    let parts: Vec<_> = path.split('/').collect();
    let after = |i: usize| parts[i..].join("/");
    if let Some(i) = (0..parts.len().saturating_sub(3))
        .find(|&i| parts[i] == "src" && parts[i + 2] == "resources")
    {
        return Ok(after(i + 3));
    }
    let root = |p: &&str| matches!(*p, "java" | "javatests" | "src" | "testsrc");
    let folders = &parts[..parts.len() - 1];
    let Some(first) = folders.iter().position(|p| root(&p)) else {
        return Ok(path.into());
    };
    if folders[first + 1..].iter().any(|p| root(&p)) {
        return Err(format!(
            "cannot tell where resource {path} belongs in the JAR. Set resource_strip_prefix"
        ));
    }
    Ok(after(first + 1))
}

fn input(root: &Path, graph: &Graph, value: &str) -> Res<PathBuf> {
    let relative = graph.source(value)?;
    if relative.split('/').any(|p| {
        matches!(p, "" | "." | "..") || p.contains('\\') || p.chars().any(char::is_control)
    }) {
        return Err(format!("invalid source path {relative}"));
    }
    let file = root.join(relative);
    if file.canonicalize().map_err(crate::files::err(&file))? != file || !file.is_file() {
        return Err(format!(
            "expected a regular source file without symlinks: {value}"
        ));
    }
    Ok(file)
}

impl Plan {
    fn copy(&mut self, dest: PathBuf, src: PathBuf) -> Res {
        if self.sources.insert(dest.clone(), src).is_some() {
            return Err(format!("two inputs map to {}", dest.display()));
        }
        Ok(())
    }

    fn sources(
        &mut self,
        root: &Path,
        g: &Graph,
        label: &str,
        r: &Rule,
        dir: &str,
        set: &str,
    ) -> Res {
        for value in files(g, r, "srcs")? {
            let file = input(root, g, &value)?;
            let lang = match file.extension().and_then(|s| s.to_str()) {
                Some("kt") => "kotlin",
                Some("java") => "java",
                _ => return Err(format!("unsupported source {value}")),
            };
            let rel = file
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .ok_or("invalid source name")?;
            let marker = format!("src/{set}/{lang}/");
            let suffix = rel.rsplit_once(&marker).map_or(rel, |(_, s)| s);
            self.copy(Path::new(dir).join(marker).join(suffix), file)?;
        }
        for value in files(g, r, "resources")? {
            let file = input(root, g, &value)?;
            let rel = file
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .ok_or("invalid resource name")?;
            let text = |key: &str| r.attrs.get(key).and_then(Value::as_str);
            let path = if g.buck() {
                text("resources_root")
                    .map(|at| below(label, at))
                    .transpose()?
                    .and_then(|at| Some(Path::new(rel).strip_prefix(at).ok()?.to_str()?.to_string()))
                    .ok_or_else(|| format!("resource {value} depends on the src_roots of the workspace. Port it manually"))?
            } else {
                resource_path(rel, text("resource_strip_prefix").filter(|s| !s.is_empty()))?
            };
            let dest = Path::new(dir)
                .join(format!("src/{set}/resources"))
                .join(path);
            self.copy(dest, file)?;
        }
        Ok(())
    }

    fn android(
        &mut self,
        root: &Path,
        g: &Graph,
        r: &Rule,
        dir: &str,
        app: bool,
        sdk: u32,
    ) -> Res<String> {
        let value = r
            .attrs
            .get("manifest")
            .and_then(Value::as_str)
            .ok_or("Android import needs a source manifest")?;
        let file = input(root, g, value)?;
        let text = fs::read_to_string(&file).map_err(crate::files::err(&file))?;
        let doc = roxmltree::Document::parse(&text).map_err(|e| e.to_string())?;
        let manifest = doc.root_element();
        if !manifest.has_tag_name("manifest") {
            return Err("expected Android manifest".into());
        }
        let namespace = r
            .attrs
            .get("custom_package")
            .and_then(Value::as_str)
            .or_else(|| manifest.attribute("package"))
            .ok_or("missing manifest package or custom_package")?;
        let android = "http://schemas.android.com/apk/res/android";
        let uses = manifest.children().find(|n| n.has_tag_name("uses-sdk"));
        let level = |key: &str| -> Res<u32> {
            uses.and_then(|n| n.attribute((android, key)))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| format!("need an explicit numeric {key} in the source manifest"))
        };
        let min = level("minSdkVersion")?;
        let mut settings = format!(
            "namespace {}\ncompileSdk {sdk}\nminSdk {min}\n",
            quote(namespace)
        );
        if app {
            let id = manifest
                .attribute("package")
                .ok_or("missing application package in manifest")?;
            let code = manifest
                .attribute((android, "versionCode"))
                .unwrap_or("1")
                .parse::<u32>()
                .map_err(|_| "expected numeric android:versionCode")?;
            let name = manifest
                .attribute((android, "versionName"))
                .unwrap_or("1.0");
            settings.push_str(&format!(
                "applicationId {}\ntargetSdk {}\nversionCode {code}\nversionName {}\n",
                quote(id),
                level("targetSdkVersion")?,
                quote(name)
            ));
        }
        let base = Path::new(dir).join("src/main");
        self.copy(base.join("AndroidManifest.xml"), file)?;
        for value in strings(r, "resource_files")? {
            let file = input(root, g, value)?;
            let parent = file
                .parent()
                .and_then(Path::file_name)
                .ok_or("missing resource directory")?;
            self.copy(
                base.join("res")
                    .join(parent)
                    .join(file.file_name().unwrap()),
                file,
            )?;
        }
        Ok(settings)
    }
}

const LIBRARIES: [&str; 5] = [
    "kt_jvm_library",
    "java_library",
    "kotlin_library",
    "android_library",
    "kt_android_library",
];

#[derive(Clone, PartialEq)]
enum Dep {
    Module(String),
    Library(Artifact),
    Mapped(String),
}

struct Deps<'a> {
    graph: &'a Graph,
    opt: &'a Options,
    todo: Vec<String>,
    mapped: BTreeSet<String>,
    pins: Pins,
    pinned: BTreeSet<String>,
}
impl Deps<'_> {
    /// Follows aliases and the wrappers around external libraries to modules and Maven artifacts. `true` marks run time only.
    fn resolve(
        &mut self,
        name: &str,
        runtime: bool,
        seen: &mut BTreeSet<(String, bool)>,
        out: &mut Vec<(Dep, bool)>,
    ) -> Res {
        let label = self.graph.label(name);
        if !seen.insert((label.clone(), runtime)) {
            return Ok(());
        }
        if let Some(coord) = self.opt.maven.get(&label) {
            self.mapped.insert(label);
            out.push((Dep::Mapped(coord.clone()), runtime));
            return Ok(());
        }
        let needs =
            || format!("external dependency {label} needs --maven {label}=group:name:version");
        if let Some(a) = self.graph.artifact(&label)? {
            self.pins.repository(&a);
            self.pin(&label)?;
            out.push((Dep::Library(a), runtime));
            // Buck compiles against what a prebuilt JAR names, whatever its POM says.
            if self.graph.buck() {
                for dep in strings(self.graph.rule(&label)?, "deps")? {
                    self.resolve(dep, runtime, seen, out)?;
                }
            }
            return Ok(());
        }
        let local = label.starts_with("//");
        if !self.graph.rules.contains_key(&label) {
            return Err(if local {
                self.graph.rule(&label).unwrap_err()
            } else {
                needs()
            });
        }
        let rule = self.graph.rule(&label)?;
        if rule.kind == "alias" {
            let actual = rule
                .attrs
                .get("actual")
                .and_then(Value::as_str)
                .ok_or_else(needs)?;
            return self.resolve(actual, runtime, seen, out);
        }
        if local {
            out.push((Dep::Module(label), runtime));
            return Ok(());
        }
        let wrapper = rule.kind == "java_library"
            && ["srcs", "resources"]
                .iter()
                .all(|k| strings(rule, k).is_ok_and(|v| v.is_empty()));
        if self.graph.buck() || !wrapper {
            return Err(needs());
        }
        let exports = strings(rule, "exports")?;
        for dep in &exports {
            self.resolve(dep, runtime, seen, out)?;
        }
        for key in ["deps", "runtime_deps"] {
            for dep in strings(rule, key)?
                .into_iter()
                .filter(|d| !exports.contains(d))
            {
                self.resolve(dep, true, seen, out)?;
            }
        }
        Ok(())
    }

    /// Records an external library and everything below it.
    fn pin(&mut self, name: &str) -> Res {
        let label = self.graph.label(name);
        if !self.pinned.insert(label.clone()) {
            return Ok(());
        }
        if let Some(a) = self.graph.artifact(&label)? {
            self.pins.repository(&a);
            self.pins.add(a);
        }
        let Some(rule) = self.graph.rules.get(&label) else {
            return Ok(());
        };
        for key in ["deps", "exports", "runtime_deps", "exported_deps"] {
            for dep in strings(rule, key)? {
                self.pin(dep)?;
            }
        }
        if let Some(actual) = rule.attrs.get("actual").and_then(Value::as_str) {
            self.pin(actual)?;
        }
        Ok(())
    }

    fn entry(&mut self, dep: Dep) -> Res<String> {
        Ok(match dep {
            Dep::Mapped(coord) => quote(&coord),
            // Buck lists every library that it uses, and its rules stand for them here.
            Dep::Library(a) => a.xdl(self.graph.buck()),
            Dep::Module(label) => {
                let name = format!(":projects.{}", module(&label)?.replace('/', "."));
                self.todo.push(label);
                name
            }
        })
    }

    /// Annotation processors of the target itself and those that its direct dependencies export.
    fn processors(
        &mut self,
        own: &str,
        r: &Rule,
        notes: &mut BTreeSet<String>,
    ) -> Res<Vec<String>> {
        let graph = self.graph;
        let mut plugins: Vec<String> = strings(r, "plugins")?.into_iter().map(Into::into).collect();
        let mut todo: Vec<String> = vec![];
        for key in ["deps", "exports"] {
            todo.extend(strings(r, key)?.into_iter().map(Into::into));
        }
        let mut seen = BTreeSet::new();
        while let Some(name) = todo.pop() {
            let label = graph.label(&name);
            if !seen.insert(label.clone()) || self.opt.maven.contains_key(&label) {
                continue;
            }
            let Some(rule) = graph.rules.get(&label) else {
                continue;
            };
            plugins.extend(
                strings(rule, "exported_plugins")?
                    .into_iter()
                    .map(Into::into),
            );
            todo.extend(strings(rule, "exports")?.into_iter().map(Into::into));
            todo.extend(
                rule.attrs
                    .get("actual")
                    .and_then(Value::as_str)
                    .map(Into::into),
            );
        }
        plugins.sort();
        plugins.dedup();
        let mut out = vec![];
        for name in plugins {
            let mut label = graph.label(&name);
            while let Some(actual) = graph
                .rules
                .get(&label)
                .filter(|r| r.kind == "alias")
                .and_then(|r| r.attrs.get("actual")?.as_str())
            {
                label = graph.label(actual);
            }
            // What a processor itself is made of cannot need that processor.
            if label == own {
                continue;
            }
            let Some(rule) = graph.rules.get(&label) else {
                return Err(format!(
                    "unsupported plugins entry {label}. Port it manually"
                ));
            };
            if rule.kind != "java_plugin" {
                return Err(format!(
                    "unsupported plugins entry {label} ({}). Port it manually",
                    rule.kind
                ));
            }
            let Some(class) = rule.attrs.get("processor_class").and_then(Value::as_str) else {
                notes.insert(format!(
                    "{label}: a check inside the Java compiler, which is left out"
                ));
                continue;
            };
            let mut deps = vec![];
            for dep in strings(rule, "deps")? {
                self.resolve(dep, false, &mut BTreeSet::new(), &mut deps)?;
            }
            // Part of this workspace: a module of its own, which names the processor for the compiler.
            if !files(graph, rule, "srcs")?.is_empty()
                || deps.iter().any(|(d, _)| matches!(d, Dep::Module(_)))
            {
                if !label.starts_with("//") {
                    return Err(format!("annotation processor {label} is built in another workspace. Port it manually"));
                }
                deps = vec![(Dep::Module(label.clone()), false)];
            }
            for (dep, _) in deps {
                let entry = self.entry(dep)?;
                if !out.contains(&entry) {
                    out.push(entry);
                }
            }
            notes.insert(format!(
                "{label}: runs {class} and any other processor that the same libraries declare"
            ));
        }
        Ok(out)
    }

    fn block(&mut self, r: &Rule, test: bool, processors: Vec<String>) -> Res<String> {
        let mut linked = false;
        let mut scopes: [(&str, Vec<String>); 5] = [
            "implementation",
            "api",
            "runtimeOnly",
            "compileOnly",
            "annotationProcessor",
        ]
        .map(|s| (s, vec![]));
        for (scope, keys) in [
            (0, &["deps"][..]),
            (1, &["exports", "exported_deps"][..]),
            (2, &["runtime_deps"][..]),
            (3, &["provided_deps"][..]),
        ] {
            for key in keys {
                for dep in strings(r, key)? {
                    let mut found = vec![];
                    self.resolve(dep, false, &mut BTreeSet::new(), &mut found)?;
                    for (dep, runtime) in found {
                        if test && scope == 0 && dep == Dep::Module(self.opt.target.clone()) {
                            linked = true;
                            continue;
                        }
                        let never = matches!(&dep, Dep::Module(l) if self.graph.rules.get(l).is_some_and(|r| r.attrs.get("neverlink").is_some_and(|v| v == true || v == 1)));
                        // Bazel compiles against everything below `deps`, not only against what they export.
                        let through = !test && !self.graph.buck();
                        let to = match scope {
                            _ if never => 3,
                            0 | 1 if runtime => 2,
                            0 if through => 1,
                            _ => scope,
                        };
                        let entry = self.entry(dep)?;
                        if !scopes[to].1.contains(&entry) {
                            scopes[to].1.push(entry);
                        }
                    }
                }
            }
        }
        scopes[4].1 = processors;
        if test && !linked {
            return Err(format!(
                "host test must depend directly on {}",
                self.opt.target
            ));
        }
        let body: String = scopes
            .iter()
            .filter(|(_, e)| !e.is_empty())
            .map(|(scope, e)| format!("{scope} [{}]\n", e.join(", ")))
            .collect();
        Ok(if body.is_empty() {
            String::new()
        } else if test {
            format!("testDependencies {{ unit {{\n{body}}} }}\n")
        } else {
            format!("dependencies {{\n{body}}}\n")
        })
    }
}

/// Bazel and Buck run these processors in the Java compiler. On Kotlin sources they need stubs, which work differently.
fn java_only(g: &Graph, r: &Rule, processors: &[String]) -> Res {
    if !processors.is_empty() && files(g, r, "srcs")?.iter().any(|f| f.ends_with(".kt")) {
        return Err(
            "annotation processors on Kotlin sources need kapt or KSP. Port them manually".into(),
        );
    }
    Ok(())
}

pub(super) fn plan(root: &Path, g: &Graph, opt: &Options, level: Option<u32>) -> Res<Plan> {
    let mut result = Plan::default();
    if opt.java.or(level).is_none() {
        result.notes.insert(
            "Java 17 is assumed where a target names no level. Set --java N to change it".into(),
        );
    }
    if !g.buck() {
        result.notes.insert("Bazel compiles Java with -parameters. Tandoor does not, so reflection finds no parameter names".into());
    }
    let level = opt.java.or(level).unwrap_or(17);
    let mut dirs = BTreeSet::new();
    let mut deps = Deps {
        graph: g,
        opt,
        todo: vec![opt.target.clone()],
        mapped: BTreeSet::new(),
        pins: Pins::default(),
        pinned: BTreeSet::new(),
    };
    while let Some(label) = deps.todo.pop() {
        if result.modules.contains_key(&label) {
            continue;
        }
        let dir = module(&label)?;
        if !dirs.insert(dir.to_ascii_lowercase()) {
            return Err(format!("{label} collides with another module at {dir}"));
        }
        let r = g.rule(&label)?;
        let kind = match r.kind.as_str() {
            "android_library" | "kt_android_library" => "androidLibrary",
            "java_plugin" if label != opt.target => "jvmLibrary",
            k if LIBRARIES.contains(&k) => "jvmLibrary",
            "android_binary" | "kt_android_binary" if label == opt.target => "androidApplication",
            _ => {
                return Err(format!("{label}: unsupported rule {}. Port it manually or map a pinned library with --maven", r.kind))
            }
        };
        let mut generate = || -> Res<String> {
            check(r, kind)?;
            result.sources(root, g, &label, r, &dir, "main")?;
            if r.kind == "java_plugin" {
                let class = r
                    .attrs
                    .get("processor_class")
                    .and_then(Value::as_str)
                    .ok_or("missing processor_class")?;
                let service =
                    "src/main/resources/META-INF/services/javax.annotation.processing.Processor";
                result
                    .generated
                    .insert(Path::new(&dir).join(service), format!("{class}\n"));
            }
            let (own, mut options) = javac(r, &label, &mut result.notes)?;
            let java = match (own, opt.java) {
                (Some(own), Some(least)) if own < least => {
                    result.notes.insert(format!(
                        "{label}: Java {least} instead of {own}, because of --java"
                    ));
                    least
                }
                (own, _) => own.unwrap_or(level),
            };
            let mut body = format!("{kind} {{\njava {}\n", java);
            if kind.starts_with("android") {
                body.push_str(&result.android(
                    root,
                    g,
                    r,
                    &dir,
                    kind == "androidApplication",
                    opt.sdk.ok_or("pass --compile-sdk N for Android targets")?,
                )?);
            }
            let mut sources = files(g, r, "srcs")?;
            if let Some(t) = opt.test.as_ref().filter(|_| label == opt.target) {
                sources.extend(files(g, g.rule(t)?, "srcs")?);
            }
            body.push_str(&kotlinc(
                g,
                &label,
                r,
                sources.iter().any(|f| f.ends_with(".kt")),
            )?);
            let processors = deps.processors(&label, r, &mut result.notes)?;
            java_only(g, r, &processors)?;
            body.push_str(&deps.block(r, false, processors)?);
            if let Some(t) = opt.test.as_ref().filter(|_| label == opt.target) {
                let test = g.rule(t)?;
                if !matches!(
                    test.kind.as_str(),
                    "java_test" | "kt_jvm_test" | "kotlin_test"
                ) || strings(test, "srcs")?.is_empty()
                {
                    return Err(format!("{t}: expected a JVM host test with sources"));
                }
                check(test, "test").map_err(|e| format!("{t}: {e}"))?;
                result.sources(root, g, t, test, &dir, "test")?;
                let (level, more) = javac(test, t, &mut result.notes)?;
                if level.is_some_and(|l| l > java) {
                    return Err(format!(
                        "{t}: the test needs Java {} and its library another level",
                        level.unwrap()
                    ));
                }
                options.extend(more);
                let processors = deps.processors(t, test, &mut result.notes)?;
                java_only(g, test, &processors)?;
                body.push_str(&deps.block(test, true, processors)?);
                if strings(test, "jvm_flags")?.iter().any(|f| f.contains("$(")) {
                    return Err(format!(
                        "{t}: jvm_flags name files of the build. Port them manually"
                    ));
                }
                let flags: Vec<_> = strings(test, "jvm_flags")?
                    .into_iter()
                    .flat_map(str::split_whitespace)
                    .map(quote)
                    .collect();
                let mut settings = String::new();
                if !flags.is_empty() {
                    settings.push_str(&format!("jvmArguments [{}]\n", flags.join(", ")));
                }
                // Bazel starts this one class. Without it, or with a suite from elsewhere, all classes in the sources count.
                let class = test.attrs.get("test_class").and_then(Value::as_str);
                if let Some(class) = class.filter(|c| {
                    let file = format!("/{}", c.replace('.', "/"));
                    sources.iter().any(|f| {
                        f.replace(':', "/")
                            .rsplit_once('.')
                            .is_some_and(|(f, _)| f.ends_with(&file))
                    })
                }) {
                    settings.push_str(&format!("includeTests [{}]\n", quote(class)));
                }
                if !settings.is_empty() {
                    body.push_str(&format!("testing {{ unit {{\n{settings}}} }}\n"));
                }
            }
            options.sort();
            options.dedup();
            if !options.is_empty() {
                let list: Vec<_> = options
                    .iter()
                    .map(|(k, v)| format!("{}: {}", quote(k), quote(v)))
                    .collect();
                body.push_str(&format!("processorOptions [{}]\n", list.join(", ")));
            }
            body.push_str("}\n");
            format(FILE, &body).map_err(|e| e.to_string())
        };
        let xdl = generate().map_err(|e| format!("{label}: {e}"))?;
        result
            .modules
            .insert(label, format!(":{}", dir.replace('/', ":")));
        result.xdl.insert(format!("{dir}/{FILE}"), xdl);
    }
    for name in opt.maven.keys() {
        if !deps.mapped.contains(name) {
            return Err(format!("unused --maven mapping {name}"));
        }
    }
    let kotlin = opt.kotlin.as_deref().unwrap_or("2.3.0");
    if opt.kotlin.is_none()
        && result
            .sources
            .values()
            .any(|f| f.extension().is_some_and(|e| e == "kt"))
    {
        result.notes.insert(format!("Kotlin {kotlin} is assumed. The toolchain of the original sets its own version and Java level. Set --kotlin and --java to match it"));
    }
    let project = format!(
        "project {{\nname {}\n{}tools {{ kotlin {} }}\n}}\n",
        quote(&module(&opt.target)?.replace('/', "-")),
        deps.pins.xdl(),
        quote(kotlin)
    );
    for c in deps.pins.conflicts() {
        result.notes.insert(format!(
            "the original has several versions of {c}. Tandoor picks one"
        ));
    }
    result.pins = deps.pins;
    let files = result
        .xdl
        .iter()
        .map(|(path, text)| {
            (
                path.strip_suffix("/tandoor.xdl").unwrap().into(),
                text.clone(),
            )
        })
        .collect();
    let src = crate::edit::all(Sources::parse(root, project.clone(), None, files))?;
    crate::edit::all(Evaluated::new(&src).project())?;
    result.xdl.insert(
        FILE.into(),
        format(FILE, &project).map_err(|e| e.to_string())?,
    );
    Ok(result)
}
