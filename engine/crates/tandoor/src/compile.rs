//! From sources to class files: generated sources, KSP, Kotlin, Java, and Hilt's component.
use crate::{databinding, engine::{android, hash, s, Engine, KotlinPlan, Rec, Res, Ver}, files::{below, err, list, put, remove}, ksp, reach, worker::Msg};
use tandoor_android::{generated, symbols::Table, viewbinding};
use tandoor_xdl::project::{upper, Metro, Constant, ConstantValue, GitField, Module, ModuleKind, Project, Variant};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, time::Instant};

/// Marker classes of Hilt. A change of one of them can add to the component or take away from it.
const HILT: [&str; 3] = ["hilt_aggregated_deps/", "dagger/hilt/internal/aggregatedroot/", "dagger/hilt/internal/processedrootsentinel/"];

/// Which variant of a module goes into the variant `v` of an application: a library may have fewer flavors, others, or no such build type, and then the application says what to take.
pub fn variant_of(p: &Project, of: &str, v: &Variant, m: &Module) -> Variant {
    if m.path == of { return v.clone(); } let Some(a) = &m.android else { return Variant { name: String::new(), flavors: vec![], build_type: String::new() } }; let app = p.module(of).and_then(|m| m.android.as_ref());
    let choices = || app.into_iter().chain(p.modules.iter().filter_map(|m| m.android.as_ref()));
    let flavors: Vec<String> = a.dimensions().iter().filter_map(|d| { let has = |n: &&String| a.flavors.iter().any(|f| f.dimension == *d && f.name == **n); v.flavors.iter().find(has).or_else(|| choices().flat_map(|c| c.missing_dimensions.iter().filter(|x| x.0 == *d).flat_map(|x| &x.1)).find(has)).cloned() }).collect();
    let has = |n: &&String| a.build_types.iter().any(|b| b.name == **n); let bt = &v.build_type; let build_type = Some(bt).filter(has).or_else(|| app.and_then(|c| c.build_types.iter().find(|b| b.name == *bt)).and_then(|b| b.fallbacks.iter().find(has))).unwrap_or(bt).clone();
    Variant { name: joined(flavors.iter().chain([&build_type])), flavors, build_type }
}

impl Engine {
    pub fn variant(&self, m: &Module) -> Variant { variant_of(&self.p, &self.app, &self.v, m) }
    /// A list of `tandoor.lock` for a module.
    pub fn libs(&self, kind: &str, m: &Module) -> &[String] { self.lock.list(&crate::lock::key(kind, &m.path, &self.variant(m).name)) }
    /// The names of the source sets, the weakest first. Of two flavors that of the first dimension wins.
    pub fn sets(&self, m: &Module) -> Vec<String> {
        let prefix = if m.tests.is_some() { Some("test") } else if m.fixtures_of.is_some() { Some("testFixtures") } else { crate::instrument::target(m).map(|_| "androidTest") };
        self.source_sets(m, prefix)
    }
    fn source_sets(&self, m: &Module, prefix: Option<&str>) -> Vec<String> {
        if let Some(k) = &m.kotlin.kmp {
            // Android device tests have their own dependency graph. Falling
            // back to host test sources could silently run the wrong suite.
            if prefix == Some("androidTest") {
                return k.device_hierarchy.as_ref().map(|h| h.sets.clone()).unwrap_or_default();
            }
            return k.sets(prefix.is_some());
        }
        let mut sets = vec!["main".to_string()];
        if m.android.is_some() {
            let v = self.variant(m);
            sets.extend(v.flavors.iter().rev().cloned());
            if v.flavors.len() > 1 { sets.push(joined(&v.flavors)); }
            if !v.flavors.is_empty() { sets.push(v.build_type); }
            sets.push(v.name);
        }
        let Some(prefix) = prefix else { return sets };
        sets.into_iter().enumerate().map(|(i, x)| if i == 0 { prefix.into() } else { format!("{prefix}{}", upper(&x)) }).collect()
    }
    pub fn min_sdk(&self, m: &Module) -> i64 { m.android.as_ref().map_or(0, |a| a.min_for(&self.variant(m))) }
    /// Folders of one kind in the source sets of a module, the weakest first.
    pub fn folders(&self, m: &Module, kind: &str) -> Vec<PathBuf> {
        let mut dirs = self.folders_in(m, kind, self.sets(m));
        let attach = match kind {
            "java" => "generatedSources",
            "res" => "generatedResources",
            "assets" => "generatedAssets",
            _ => return dirs,
        };
        dirs.extend(self.step_dirs(m, attach));
        dirs
    }
    fn folders_in(&self, m: &Module, kind: &str, sets: Vec<String>) -> Vec<PathBuf> {
        self.declared_folders(m, kind, sets).into_iter().filter(|d| d.is_dir()).collect()
    }
    /// Source set locations in declaration order, including folders that are currently absent.
    pub fn declared_folders(&self, m: &Module, kind: &str, sets: Vec<String>) -> Vec<PathBuf> {
        let dir = self.p.root.join(&m.dir);
        let mut dirs = vec![];
        let generated = kind == "kotlin" && m.features.compose_resources.is_some();
        for x in sets {
            if generated {
                let at = self.at(&m.path);
                if x == "commonMain" || x == "main" {
                    dirs.push(crate::compose::sources(&at, true));
                }
                if x == "main" || m.kotlin.kmp.as_ref().is_some_and(|k| k.sets(false).last().map(String::as_str) == Some(x.as_str())) {
                    dirs.push(crate::compose::sources(&at, false));
                }
            }
            dirs.push(dir.join("src").join(&x).join(kind));
            for (_, d) in m.sources.iter().filter(|s| s.0 == x).flat_map(|s| &s.1).filter(|d| d.0 == kind) {
                dirs.push(crate::files::plain(&dir.join(d)));
            }
        }
        dirs
    }
    pub fn test_sources(&self, m: &Module) -> BTreeSet<PathBuf> {
        let mut sources = BTreeSet::new();
        for prefix in ["test", "androidTest"] {
            if prefix == "androidTest" && m.android.is_none() { continue; }
            for kind in ["java", "kotlin"] {
                for d in self.folders_in(m, kind, self.source_sets(m, Some(prefix))) {
                    sources.extend(list(&d, &|n| n.ends_with(".java") || n.ends_with(".kt")));
                }
            }
        }
        sources
    }
    pub fn module(&self, path: &str) -> Res<&Module> { self.p.module(path).ok_or_else(|| format!("{} names the module {path}, but the project has none", crate::lock::FILE)) }
    pub fn debuggable(&self, m: &Module) -> bool { let t = self.variant(m).build_type; m.android.as_ref().is_some_and(|a| a.build_types.iter().any(|b| b.name == t && b.debuggable)) }

    /// Java and Kotlin that people wrote. Kotlin and Java may lie in either folder.
    pub fn written(&self, m: &Module) -> Vec<PathBuf> { self.written_with_common(m).0 }
    fn written_with_common(&self, m: &Module) -> (Vec<PathBuf>, std::ops::Range<usize>) {
        let java = self.folders(m, "java");
        if m.kotlin.kmp.is_none() { return collect_sources(java, vec![], self.folders(m, "kotlin")); }
        let mut sets = self.sets(m).into_iter().peekable();
        let common = self.folders_in(m, "kotlin", sets.next_if(|set| matches!(set.as_str(), "commonMain" | "commonTest")).into_iter().collect());
        collect_sources(java, common, self.folders_in(m, "kotlin", sets.collect()))
    }
    fn hashed(&self, f: &[PathBuf], of: impl Fn(&Path) -> Res<String>) -> Res<BTreeMap<String, String>> { f.iter().map(|p| Ok((s(p), of(p)?))).collect() }
    fn content(&self, p: &Path) -> Res<String> { Ok(self.hashes.of(p)?.to_hex()[..32].to_string()) }

    /// A jar on the compiler's class path is warm for later calls. Only the
    /// module's separate "plugin" list turns into -Xplugin arguments.
    fn kotlin_compiler(&self, preload: &[&str]) -> Res<Msg> {
        let mut m = Msg::default();
        for f in self.tool("kotlin")? { m = m.with("compiler", s(&f)); }
        for t in preload {
            for f in self.lock.tool(t, &self.store)? { m = m.with("compiler", s(&f)); }
        }
        Ok(m)
    }

    /// Snapshots, ABI extraction and change analysis use any compatible loaded
    /// Kotlin toolchain (matching `base`), falling back to the pooled classpath
    /// when known-safe or the base compiler otherwise, without dragging Metro
    /// into non-Metro builds.
    pub fn kotlin_tools(&self) -> Res<Msg> {
        let mut m = self.kotlin_compiler(self.kotlin_pool_plugins())?;
        for f in self.tool("kotlin")? { m = m.with("base", s(&f)); }
        Ok(m)
    }

    fn kotlin_pool_plugins(&self) -> &'static [&'static str] {
        // Compose, Serialization, Parcelize and Metro, in that order. Metro
        // bundles classes also in Kotlin's dependencies, so keep Metro in
        // the loader key only for modules which actually enable it.
        let sums = match self.tool_sum("kotlin").as_str() {
            "47c3660e71861827adc59bf993609e42" => [ // Kotlin 2.4.21
                "1d612c0d410570876beffef26f3985f7", "c1b195547691cde153b11bec73ca7d3b",
                "63e1630e1ae917e439a609db73032b94", "1dc2b31b017d720cbb48ab87aed717a5"],
            "0599bd56b152814b77e65c6a149970f2" => [ // Kotlin 2.5.0
                "6e93ae7e0589d8b9a97ed59647bd94a1", "de67a006f13e340832338355b2d7a56d",
                "b13efb42640fcc481ca6ee368dc73776", "f5d3aa0b6d420773097561d89eee6e76"],
            _ => return &[],
        };
        for (tool, sum) in ["compose", "serialization", "parcelize", "metro"].into_iter().zip(sums) {
            if self.lock.parts(tool).next().is_some() && self.tool_sum(tool) != sum { return &[]; }
        }
        &["compose", "serialization", "parcelize"]
    }

    /// A separate compiler for each subset of the bundled plugins retains a
    /// copy of the compiler classes and caches per combination. Only pool the
    /// tool class paths tested with plugins enabled and disabled in one JVM.
    /// To inspect a new lock, evaluate the following before the guards below:
    /// `["kotlin", "compose", "serialization", "parcelize", "metro"].map(|t| (t, self.tool_sum(t)))`.
    /// These cover the ordered checksums, so a republished tool stays isolated.
    pub(crate) fn kotlin_preload(&self, m: &Module, step: &str) -> &'static [&'static str] {
        if step != "kotlin" || m.features.compiler_plugins.iter().any(|p| !p.tests_only || m.tests.is_some())
            || m.kotlin.arguments.iter().any(|a| !harmless(a)) {
            return &[];
        }
        self.kotlin_pool_plugins()
    }

    /// A debug Metro app with mixed KMP libraries otherwise loads a second
    /// Kotlin compiler on the first edit of a module without Metro. Loading
    /// Metro anew for each operation avoids that, but then every app edit
    /// runs its code cold. Put the jar last in the one warm loader instead.
    /// Kotlin only enables plugins named by -Xplugin, and its own classes
    /// come first, so the other modules compile as they did without the jar.
    fn warm_metro(&self) -> bool {
        self.p.modules.iter().any(|m| m.features.metro.is_some() && self.fragment_ic(m))
    }

    /// Only exact, tested class paths may share a compiler. Additional
    /// plugins can bundle their own copies of classes in the parent loader.
    /// A matching name or version alone does not establish compatibility.
    pub(crate) fn can_share_compiler(&self, m: &Module) -> bool {
        if self.kotlin_pool_plugins().is_empty() || !m.kotlin.arguments.iter().all(|a| harmless(a)) {
            return false;
        }
        let mut plugins = active_plugins(m);
        let Some(plugin) = plugins.next() else { return true };
        plugins.next().is_none() && plugin.jar.is_some() && plugin.dep.is_none()
            && verified_child(&self.p.kotlin_version, &plugin.id, self.lock.list(&crate::lock::local_plugin(m, &plugin.id)))
    }

    /// Only Kotlin, Java and the snapshots they use see the opt-in subset.
    /// Code generators and Android tools still have the original resolved graph.
    pub fn compiler_class_path(&self, m: &Module) -> Res<Path_> {
        self.compile_path(m, false)
    }

    fn compile_path(&self, m: &Module, abi: bool) -> Res<Path_> {
        if !m.features.strict_deps { return self.path_with_abi(m, "compile", abi); }
        let key = crate::lock::key("strictCompile", &m.path, &self.variant(m).name);
        let strict = self.lock.lists.get(&key).ok_or_else(|| format!("tandoor.lock lacks [{key}]. Run `tandoor lock`"))?;
        let mut full = self.libs("compile", m).iter();
        if !strict.iter().all(|n| full.any(|f| f == n)) {
            return Err(format!("[{key}] must be an ordered subset of the compile classpath. Run `tandoor lock`"));
        }
        self.path_with_abi(m, "strictCompile", abi)
    }

    fn compile_error(&self, m: &Module, error: String) -> String {
        if !m.features.strict_deps { return error; }
        let visible: BTreeSet<_> = self.libs("strictCompile", m).iter().collect();
        let hidden: Vec<_> = self.libs("compile", m).iter().filter(|n| !visible.contains(n)).map(String::as_str).collect();
        if hidden.is_empty() { return error; }
        let sample = hidden[..hidden.len().min(8)].join(", ");
        let more = if hidden.len() > 8 { format!(" and {} more", hidden.len() - 8) } else { String::new() };
        format!("{error}\n{}: strictDeps omitted {sample}{more}. If a class is missing, add its library to dependencies.implementation in {}. Compare [compile] with [strictCompile] in tandoor.lock.", m.path, m.file)
    }

    /// The class path of a module: libraries as jars, with the hash that stands for them, and class folders of other modules with their versions.
    pub fn class_path(&self, m: &Module, kind: &str) -> Res<Path_> {
        self.path_with_abi(m, kind, false)
    }

    fn path_with_abi(&self, m: &Module, kind: &str, abi: bool) -> Res<Path_> {
        let mut c = Path_ { jars: vec![], libs: vec![], saw: vec![], key: String::new() }; let mut k = vec![];
        let own = |c: &mut Path_, m: &Module, parts: &[&str]| { for part in parts { let id = format!("{} {part}", m.path); if let Some(v) = self.ver(&id) { let f = self.at(&m.path).join(part); c.jars.push(f); c.saw.push((id, v)); } } };
        if let Some(a) = &m.android { let sdk = self.sdk(a)?; k.push(self.content(&sdk.boot)?); c.libs.push(sdk.boot.clone()); c.jars.push(sdk.boot.clone()); if let Some(l) = &sdk.lambda { c.jars.push(l.clone()); c.libs.push(l.clone()); } }
        let custom = |c: &mut Path_, module: &Module| {
            for s in crate::steps::active(module).filter(|s| s.attach == "classes") {
                own(c, module, &[&format!("steps/{}", s.name)]);
            }
        };
        own(&mut c, m, &["R.jar"]);
        custom(&mut c, m);
        if kind == "strictCompile" { k.push("strictCompile".into()); }
        for n in self.libs(kind, m) {
            k.push(n.clone());
            if n.starts_with(':') {
                let dep = self.module(n)?;
                if abi && self.ver(&format!("{n} abi.jar")).is_some() {
                    // Never consult a pending full class index, or last build's
                    // javac output during a mixed-to-Kotlin transition.
                    own(&mut c, dep, &["R.jar", "abi.jar"]);
                    k.push("abi.jar".into());
                } else {
                    own(&mut c, dep, &["R.jar", "kotlin", "javac", "kapt/classes"]);
                }
                custom(&mut c, dep);
                if m.tests.as_ref() == Some(n) { own(&mut c, dep, &["binding-classes"]); }
                continue;
            }
            k.push(self.sum(n)); let l = self.library(n)?; let r = self.library_r(n, &l)?; for f in l.0.iter().chain(&r) { c.libs.push(f.clone()); c.jars.push(f.clone()); }
        }
        c.key = hash(k); Ok(c)
    }
    /// The class R of a library, for code that names it. In an application its place takes one with the application's numbers.
    fn library_r(&self, n: &str, l: &crate::engine::Library) -> Res<Option<PathBuf>> {
        let Some((a, r)) = l.1.as_ref().and_then(|a| Some((a, a.r_txt.as_ref()?))) else { return Ok(None) }; if std::fs::metadata(r).map_or(0, |m| m.len()) == 0 { return Ok(None); }
        let d = self.shared("library-r", &self.sum(n), |d| { let j = android(tandoor_android::rclass::compile_jar(&a.package, &android(Table::read_library(r))?, false))?; let f = d.join("R.jar"); fs::write(&f, j).map_err(err(&f)) })?; Ok(Some(d.join("R.jar")))
    }
    /// Kotlin's description of a jar from outside.
    pub fn library_snapshot(&self, jar: &Path) -> Res<PathBuf> {
        let id = self.immutable_store_jar_key(jar).map(Ok).unwrap_or_else(|| self.content(jar))?;
        let key = hash([id, self.tool_sum("kotlin")]);
        let d = self.shared_step(&format!("{} snapshot", jar.display()), "snapshots", &key, |d| { let mut m = Msg::step("snapshot"); m.0.extend(self.kotlin_tools()?.0); let a = self.call(m.with("entry", s(jar)).with("to", s(d)))?; let f = PathBuf::from(a.msg.get("file").ok_or("the snapshot step gave no file")?); fs::rename(&f, d.join(format!("{key}.snap"))).map_err(err(&f)) })?;
        Ok(d.join(format!("{key}.snap")))
    }
    /// Immutable JARs under `$TANDOOR_STORE/{files,aar,library-r}` already carry their verified content hash in their path.
    fn immutable_store_jar_key(&self, jar: &Path) -> Option<String> {
        let rel = jar.strip_prefix(&self.store.dir).ok()?.to_str()?;
        if rel.starts_with("files/") || rel.starts_with("aar/") || rel.starts_with("library-r/") {
            return Some(format!("store:{rel}"));
        }
        None
    }

    /// What needs no compiler: BuildConfig and the classes of protobuf.
    pub fn generate(&self, m: &Module) -> Res {
        self.compose_resources(m)?;
        let at = self.at(&m.path).join("generated"); let v = self.variant(m); let mut own = BTreeSet::new();
        if let Some((a, c)) = m.android.as_ref().and_then(|a| Some((a, a.build_config.as_ref()?))) {
            let mut fields: BTreeMap<&str, (&str, String)> = BTreeMap::new();
            let flavors: Vec<_> = v.flavors.iter().filter_map(|n| a.flavors.iter().find(|f| &f.name == n)).collect(); let more = flavors.iter().rev().flat_map(|f| &f.build_config).chain(a.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.build_config));
            for x in c.iter().chain(more) {
                fields.insert(&x.name, (&x.java_type, constant(&self.p, m, &v, x)?));
            }
            let list: Vec<_> = fields.iter().map(|(n, (t, v))| generated::Field { java_type: t, name: n, value: v, comment: None }).collect(); let base = self.base_of(m); let (id, code, name) = self.app_id(base.unwrap_or(m))?;
            let of = if base.is_some() { generated::BuildConfigOf::App { application_id: &id, version_code: None, version_name: None } } else if m.kind == ModuleKind::AndroidApplication { generated::BuildConfigOf::App { application_id: &id, version_code: code.map(|c| c as i32), version_name: name.as_deref() } } else { generated::BuildConfigOf::Library };
            let fl: Vec<(&str, &str)> = flavors.iter().map(|f| (f.dimension.as_str(), f.name.as_str())).collect(); let t = generated::build_config(&a.namespace, &of, self.debuggable(m), &v.build_type, &fl, &list).map_err(|e| e.to_string())?;
            let f = at.join("java").join(a.namespace.replace('.', "/")).join("BuildConfig.java"); put(&f, t.as_bytes())?; own.insert(f);
        }
        if let Some((f, t)) = self.trigger(m) { let f = at.join("java").join(f); put(&f, t.as_bytes())?; own.insert(f); }
        // What a feature made that the module no longer has must not be compiled any more.
        for f in list(&at.join("java"), &|_| true) { if !own.contains(&f) { remove(&f)?; } }
        let mut gone = vec![]; if m.features.protobuf.is_none() { gone.extend([("proto", at.join("proto-java")), ("proto", at.join("proto-kotlin"))]); } if self.data_binding(m).is_none() { gone.extend(["layouts", "binding-old"].map(|d| ("layouts", self.at(&m.path).join(d)))); if m.features.view_binding.is_none() { gone.extend([at.join("binding"), self.at(&m.path).join("binding-log")].map(|d| ("binding", d))); } } if !m.features.aidl { gone.push(("aidl", at.join("aidl"))); } if !self.has_ksp(m) { gone.extend(["ksp", "ksp-previous", "ksp-saving"].map(|d| ("ksp", self.at(&m.path).join(d)))); }
        if m.features.hilt.is_none() && (matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) || m.tests.is_some()) { gone.extend(["hilt", "hilt-source", "hilt-generated"].map(|d| ("hilt", self.at(&m.path).join(d)))); }
        if !self.has_kapt(m) && (self.at(&m.path).join("kapt").exists() || self.ver(&format!("{} kapt/classes", m.path)).is_some()) {
            self.forget(&format!("{} kapt", m.path))?;
            let d = self.at(&m.path).join("kapt");
            remove(&d)?;
            self.look(&format!("{} kapt/classes", m.path), &d.join("classes"), &Msg::default())?;
        }
        if m.features.sql_delight.is_none() { gone.push(("sqldelight", at.join("sqldelight"))); }
        for (step, d) in gone { if d.exists() { self.forget(&format!("{} {step}", m.path))?; remove(&d)?; } }
        if let Some(p) = &m.features.protobuf {
            let step = format!("{} proto", m.path);
            let roots = self.folders(m, "proto"); let files: Vec<PathBuf> = roots.iter().flat_map(|r| list(r, &|n| n.ends_with(".proto"))).collect(); let h = self.hashed(&files, |f| self.content(f))?; let (j, k) = (at.join("proto-java"), at.join("proto-kotlin"));
            let key = hash(h.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).chain([self.tool_sum("protoc"), format!("{} {}", p.lite, p.kotlin)]));
            if self.rec(&step).is_some_and(|r| r.key == key) && j.exists() { return Ok(()); }
            let why = if self.rec(&step).is_some() { "something it reads changed" } else { "first time" };
            self.forget(&step)?; let t = Instant::now();
            let action = (|| -> Option<crate::cache::Action> {
                let mut ak = self.action("proto")?;
                ak.add("tool", [self.tool_sum("protoc"), p.lite.to_string(), p.kotlin.to_string()]);
                let proots: Vec<String> = roots.iter().map(|r| self.portable(&s(r))).collect::<Option<_>>()?;
                ak.add("roots", proots);
                self.add_files(&mut ak, "protos", h.iter().map(|(a, b)| (a.as_str(), b.as_str())))?;
                Some(ak.done())
            })();
            let outs = ["proto-java", "proto-kotlin"];
            if self.recall(&step, action.as_ref(), &at, &outs)?.is_some() && j.exists() {
                self.done(&step, Rec { key, ..Default::default() });
                self.worked(&step, t, crate::cache::RESTORED);
                return Ok(());
            }
            // From Gradle's cache it comes without the right to be run.
            let f = self.tool("protoc")?.remove(0); let exe = self.shared("protoc", &self.tool_sum("protoc"), |d| { use std::os::unix::fs::PermissionsExt; let t = d.join("protoc"); fs::copy(&f, &t).map_err(err(&f))?; fs::set_permissions(&t, fs::Permissions::from_mode(0o755)).map_err(err(&t)) })?.join("protoc");
            for d in [&j, &k] { remove(d)?; fs::create_dir_all(d).map_err(err(d))?; }
            let lite = if p.lite { "lite:" } else { "" }; let mut c = std::process::Command::new(&exe); c.arg(format!("--java_out={lite}{}", j.display())); if p.kotlin { c.arg(format!("--kotlin_out={lite}{}", k.display())); }
            let o = c.args(roots.iter().map(|r| format!("-I{}", r.display()))).args(&files).output().map_err(|e| format!("cannot run protoc: {e}"))?;
            if !o.status.success() { return Err(String::from_utf8_lossy(&o.stderr).trim().to_string()); }
            self.keep(&step, action.as_ref(), &at, &outs, None, files.iter().map(PathBuf::as_path), []);
            self.done(&step, Rec { key, ..Default::default() });
            self.worked(&step, t, why);
        }
        Ok(())
    }
    /// The layouts of a module by folder and name; of several with the same name that of the strongest source set.
    fn layouts(&self, m: &Module) -> Vec<(String, PathBuf)> {
        let mut l: BTreeMap<(String, String), PathBuf> = BTreeMap::new();
        for d in self.folders(m, "res") { for f in list(&d, &|n| n.ends_with(".xml")) { let of = |p: Option<&Path>| p.and_then(|p| p.file_name()).map_or(String::new(), |n| n.to_string_lossy().into_owned()); let dir = of(f.parent()); if dir == "layout" || dir.starts_with("layout-") { l.insert((dir, of(Some(&f))), f); } } }
        l.into_iter().map(|((d, _), f)| (d, f)).collect()
    }
    /// Classes for the layouts. The list of layouts with one is for those who include a layout of this module.
    pub fn binding(&self, m: &Module) -> Res {
        if self.data_binding(m).is_some() { return self.binding_classes(m); }
        let at = self.at(&m.path).join("generated/binding"); let log = self.at(&m.path).join("binding-log"); let logs = self.class_logs(m)?; let ns = &m.android.as_ref().ok_or("no Android module")?.namespace; let l = self.layouts(m); let files: Vec<PathBuf> = l.iter().map(|x| x.1.clone()).collect(); let h = self.hashed(&files, |f| self.content(f))?;
        let near: Vec<&String> = self.libs("compile", m).iter().collect(); let mut k = vec![ns.clone(), format!("{:?}", l.iter().map(|x| &x.0).collect::<Vec<_>>())]; k.extend(h.into_iter().flat_map(|(a, b)| [a, b]));
        for n in &near { k.push(n.to_string()); if n.starts_with(':') { k.push(self.ver(&format!("{n} R.jar")).map_or(String::new(), |v| format!("{v:?}"))); } }
        for f in &logs { k.push(s(f.file_name().unwrap().as_ref())); k.push(self.content(f)?); }
        self.keyed(&format!("{} binding", m.path), hash(k), &[&at, &log], || {
            let mut others = databinding::Log::new(); for f in &logs { others.extend(databinding::read_log(&fs::read(f).map_err(err(f))?).ok_or_else(|| format!("{}: this is not a list of layouts", f.display()))?); }
            let of: Vec<(&str, &Path)> = l.iter().map(|(d, f)| (d.as_str(), f.as_path())).collect(); let mut names = databinding::Log::new(); for (_, f) in &of { if android(viewbinding::wanted(f))? { let n = f.file_stem().unwrap().to_string_lossy().into_owned(); names.insert(n.clone(), databinding::view_only(&viewbinding::full_name(ns, &n))); } }
            let made = android(viewbinding::generate(ns, &of, &Near { e: self, m, near: &near, layouts: &others }))?; let mut keep = BTreeSet::new(); others.extend(names);
            remove(&log)?; put(&log.join(format!("{ns}{}", databinding::LOG)), &databinding::write_log(&others))?; fs::create_dir_all(&at).map_err(err(&at))?;
            for (f, t) in made { let f = at.join(f); put(&f, t.as_bytes())?; keep.insert(f); } for f in list(&at, &|_| true) { if !keep.contains(&f) { remove(&f)?; } } Ok(vec![])
        })?; Ok(())
    }
    /// Compiles `*.aidl` sources in `src/<set>/aidl` (and custom AIDL source dirs) into Java sources,
    /// using own AIDL roots and exported AIDL headers from compile dependencies as `-I` include paths.
    pub fn aidl(&self, m: &Module) -> Res {
        let step = format!("{} aidl", m.path);
        let at = self.at(&m.path).join("generated/aidl");
        let a = m.android.as_ref().ok_or("no Android module")?;
        let own_roots = self.folders(m, "aidl");
        let collected = android(tandoor_android::aidl::collect_sources(&own_roots))?;
        if collected.is_empty() {
            if at.exists() || self.rec(&step).is_some() {
                self.forget(&step)?;
                remove(&at)?;
            }
            return Ok(());
        }
        let sdk_root = self.sdk_root_without_ndk()?;
        let aidl_bin = android(tandoor_android::aidl::find_binary(&sdk_root, self.p.android_build_tools.as_deref(), a.compile_sdk))?;
        let framework = self.sdk(a)?.boot.parent().map(|d| d.join("framework.aidl")).filter(|f| f.is_file());
        // Include roots ordered highest precedence first: own strongest-to-weakest, then compile deps.
        let mut includes: Vec<PathBuf> = own_roots.iter().rev().cloned().collect();
        let mut k = vec![s(&aidl_bin), self.content(&aidl_bin)?];
        if let Some(fw) = &framework {
            k.push(self.content(fw)?);
        }
        for (rel, path) in &collected {
            k.push(rel.clone());
            k.push(self.content(path)?);
        }
        for n in self.libs("compile", m) {
            if n.starts_with(':') {
                let dep = self.module(n)?;
                if !dep.features.aidl || dep.is_synthetic() { continue; }
                let dep_roots = self.folders(dep, "aidl");
                if dep_roots.is_empty() { continue; }
                for (rel, path) in android(tandoor_android::aidl::collect_sources(&dep_roots))? {
                    k.push(format!("{n}:{rel}"));
                    k.push(self.content(&path)?);
                }
                includes.extend(dep_roots.into_iter().rev());
            } else if let Some(aar) = &self.library(n)?.1 {
                let aidl_dir = aar.dir.join("aidl");
                if aidl_dir.is_dir() {
                    k.push(format!("{n}:{}", self.sum(n)));
                    includes.push(aidl_dir);
                }
            }
        }
        let sources: Vec<PathBuf> = collected.iter().map(|(_, p)| p.clone()).collect();
        self.keyed(&step, hash(k), &[&at], || {
            android(tandoor_android::aidl::compile(&tandoor_android::aidl::Request {
                aidl: &aidl_bin,
                framework: framework.as_deref(),
                sources: &sources,
                includes: &includes,
                out: &at,
            }))?;
            fs::create_dir_all(&at).map_err(err(&at))?;
            Ok(vec![])
        })?;
        Ok(())
    }
    /// Application id, version code and version name of this variant.
    pub fn app_id(&self, m: &Module) -> Res<(String, Option<i64>, Option<String>)> {
        if let Some(app) = crate::instrument::target(m) {
            let target = self.app_id(self.module(app)?)?.0;
            let id = m.testing.test_id.clone().unwrap_or_else(|| format!("{target}.test"));
            if id == target { return Err("the test APK must have its own applicationId".into()); }
            return Ok((id, None, None));
        }
        if m.kind == ModuleKind::AndroidTest {
            let (mut id, code, name) = self.a(m)?.identity(&self.variant(m), &self.p.outside)?;
            if let Some(explicit) = &m.testing.test_id { id = explicit.clone(); }
            return Ok((id, code, name));
        }
        self.a(m)?.identity(&self.variant(m), &self.p.outside)
    }

    pub fn has_ksp(&self, m: &Module) -> bool { !self.libs("processors", m).is_empty() }
    pub fn has_apt(&self, m: &Module) -> bool { !self.libs("apt", m).is_empty() }
    /// The files of the code generators of a module, and what stands for their content. A generator may be a module of the project.
    fn processor_classpath(&self, m: &Module, kind: &str) -> Res<(Vec<PathBuf>, Vec<String>)> {
        let (mut f, mut k) = (vec![], vec![]);
        for n in self.libs(kind, m) {
            if !n.starts_with(':') {
                k.push(self.sum(n));
                if matches!(kind, "apt" | "kapt") || n.starts_with("./") {
                    f.extend(self.library(n)?.0.iter().cloned());
                } else {
                    f.extend(self.lock.files(n, &self.store)?);
                }
                continue;
            }
            let p = self.module(n)?; let at = self.at(n).join("ksp"); for d in self.class_folders(p).into_iter().chain(["classes", "resources"].map(|x| at.join(x)).into_iter().filter(|d| d.is_dir())).chain(self.jvm_resources(p)?) { k.push(s(&d)); k.extend(self.hashes.tree(&d)?.into_iter().flat_map(|(a, b)| [a, b.to_hex().to_string()])); f.push(d); }
        }
        Ok((f, k))
    }
    fn processors(&self, m: &Module) -> Res<(Vec<PathBuf>, Vec<String>)> { self.processor_classpath(m, "processors") }
    fn apt_processors(&self, m: &Module) -> Res<(Vec<PathBuf>, Vec<String>)> { self.processor_classpath(m, "apt") }
    /// Android's plugin keeps the names of parameters for Room's generator, whether the feature `room` or a plain dependency brings it. Libraries that only share its name, such as `room-compiler-processing`, do not count.
    fn java_args(&self, m: &Module) -> Vec<String> {
        let mut a = java_args(m); if m.android.is_some() && self.libs("processors", m).iter().chain(self.libs("apt", m)).any(|l| l.starts_with("androidx.room:room-compiler:") || l.starts_with("androidx.room3:room3-compiler:")) { a.push("-parameters".into()); } a
    }
    /// Code generators. They run when what they can see changed, not when any line did.
    pub fn ksp(&self, m: &Module) -> Res {
        let step = format!("{} ksp", m.path); let at = self.at(&m.path); let out = at.join("ksp"); let g = at.join("generated");
        let c = self.class_path(m, "compile")?;
        let (mut src, common) = self.written_with_common(m);
        src.extend(list(&g, &|n| n.ends_with(".kt") || n.ends_with(".java")));
        let mut files = self.hashed(&src, |f| self.content(f))?;
        let version = self.p.kotlin_version.rsplit_once('.').map_or(self.p.kotlin_version.as_str(), |v| v.0); let dir = self.p.root.join(&m.dir); let mut q = Msg::step("ksp"); let mut schemas = None;
        // KSP 2 concatenates sourceRoots and commonSourceRoots; keep commonMain files exclusively in common-source.
        for (i, f) in src.iter().enumerate() {
            if f.extension().is_some_and(|e| e == "kt") {
                q = q.with(if m.kotlin.kmp.is_some() && common.contains(&i) { "common-source" } else { "source" }, s(f));
            }
        }
        let roots: Vec<PathBuf> = ["java", "kotlin"].iter().flat_map(|k| self.folders(m, k)).chain([g.join("java"), g.join("binding"), g.join("aidl"), g.join("proto-java")].into_iter().filter(|d| d.is_dir())).collect();
        for r in roots.iter().filter(|r| src.iter().any(|f| f.starts_with(r))) { q = q.with("java-root", s(r)); }
        let mut o: Vec<(String, String)> = m.processor_options.clone();
        let is_room3 = self.libs("processors", m).iter().any(|l| l.starts_with("androidx.room3:room3-compiler:"));
        if let Some(r) = &m.features.room {
            if is_room3 && !r.generate_kotlin {
                return Err(format!("{}: Room 3 requires Kotlin generation", m.path));
            }
            if !is_room3 { o.push(("room.generateKotlin".into(), r.generate_kotlin.to_string())); }
            if let Some(d) = &r.schema_directory { let (from, to) = (dir.join(d), at.join("schemas")); o.push(("room.internal.schemaInput".into(), s(&from))); o.push(("room.internal.schemaOutput".into(), s(&to))); schemas = Some((from, to)); }
        }
        // Room reads the schemas of earlier versions, and writes that of the present one.
        let json = |f: &Path| list(f, &|n| n.ends_with(".json")); if let Some((from, _)) = &schemas { files.extend(self.hashed(&json(from), |f| self.content(f))?); }
        if m.features.hilt.is_some() && m.android.is_some() { o.extend(hilt_options(m).map(|(a, b)| (a.into(), b.into()))); }
        for (a, b) in &o { q = q.with("option", format!("{a}={b}")); }
        if m.android.is_none() { q = q.with("jdk", s(&self.java)); }
        q = q.with("out", s(&out)).with("cache", s(&at.join("ksp-cache"))).with("project", s(&dir)).with("module", &name(m)).with("language", version).with("api", version).with("jvm-target", jvm(m)).with("incremental", "false");
        let (processors, sums) = self.processors(m)?;
        for f in &c.jars { q = q.with("lib", s(f)); }
        for f in &processors { q = q.with("processor", s(f)); }
        q = q.with("processor-mark", hash(&sums));
        // A policy change must invalidate previous trust, including undo
        // history. Keep it out of the processor's own options.
        let declared = &m.features.ksp_declaration_providers;
        if declared.is_empty() {
            q = q.with("detect-declarations", "true");
            // Match framework classes by their actual origin in the resolved
            // processor path. A project class with the same name is not enough.
            for id in self.libs("processors", m) {
                let kind = match id.rsplit_once(':').map(|p| p.0) {
                    Some("androidx.room:room-compiler") => "room-jar",
                    Some("com.squareup:kotlinpoet" | "com.squareup:kotlinpoet-jvm" | "com.squareup:kotlinpoet-ksp") => "kotlinpoet-jar",
                    _ => continue,
                };
                for file in self.lock.files(id, &self.store)? {
                    q = q.with(kind, s(&file));
                }
            }
        }
        let key = hash(q.0.iter().flat_map(|(k, v)| [k.clone(), v.clone()])
            .chain([c.key.clone(), self.tool_sum("worker"), hash(declared)]));
        let mut r = Rec { key, files, saw: c.saw.clone(), ..Default::default() };
        let dirs: &[&str] = if schemas.is_some() { &["ksp", "schemas"] } else { &["ksp"] };
        let last = self.rec(&step);
        let mut valid = None;
        if let Some(old) = last.as_ref().filter(|o| o.key == r.key) {
            if self.ksp_intact(&at, dirs, old)? {
                let state = old.ksp.as_ref().unwrap();
                valid = Some(old);
                if state.same_sources(old, &r)? && (old.saw == r.saw
                    || state.unchanged_binaries(old, &r, |a, b| self.same_ksp_classes(a, b))
                    || (state.known() && !self.ksp_reached(m, old, &r)?)) {
                    if old.saw != r.saw || old.files != r.files {
                        r.ksp = Some(state.clone());
                        self.done(&step, r);
                    }
                    return Ok(());
                }
            }
        }
        let why = self.why(last.as_ref().filter(|o| o.key == r.key), &r);
        let t = Instant::now();
        self.forget(&step)?;
        let restored = self.rotate_ksp(&at, dirs, valid, &mut r)?;
        let external_only = !self.libs("processors", m).iter().any(|n| n.starts_with(':'));
        let ksp_base_key = |kind: &'static str| -> Option<crate::cache::Key> {
            let mut ak = self.jvm_action(kind)?;
            ak.add("tool", [self.tool_sum("worker")]);
            let mut psums = Vec::with_capacity(sums.len());
            for item in &sums {
                psums.push(self.portable(item)?);
            }
            ak.add("processors", psums);
            ak.add("config", [name(m), version.into(), jvm(m), m.android.is_some().to_string(), schemas.is_some().to_string()]);
            let mut popts = vec![];
            for (a, b) in &o {
                if a == "room.internal.schemaInput" || a == "room.internal.schemaOutput" { continue; }
                popts.push(self.portable(&format!("{a}={b}"))?);
            }
            ak.add("options", popts);
            let mut proots = vec![];
            for jr in roots.iter().filter(|jr| src.iter().any(|f| f.starts_with(jr))) {
                proots.push(self.portable(&s(jr))?);
            }
            ak.add("java_roots", proots);
            ak.add("libraries", [&c.key]);
            for f in c.libs.iter().filter(|f| f.ends_with("core-lambda-stubs.jar")) { ak.add("stubs", [self.content(f).ok()?]); }
            ak.add("modules", r.saw.iter().flat_map(|(id, v)| [id.clone(), v.all.clone()]));
            Some(ak)
        };
        let exact_action = if !restored {
            ksp_base_key("ksp").and_then(|mut ak| {
                self.add_files(&mut ak, "files", r.files.iter().map(|(a, b)| (a.as_str(), b.as_str())))?;
                Some(ak.done())
            })
        } else { None };
        let build_decl_action = || {
            external_only.then(|| {
                ksp::declarations(&r, valid).ok().and_then(|decls| {
                    let mut ak = ksp_base_key("kspdecl")?;
                    self.add_files(&mut ak, "declarations", decls.iter().map(|(a, b)| (a.as_str(), b.as_str())))?;
                    Some(ak.done())
                })
            }).flatten()
        };
        let mut cached = false;
        let known;
        let mut local = false;
        let mut notes = None;
        let mut decl_action = None;
        if restored {
            (known, local) = valid.and_then(|o| o.ksp.as_ref()).unwrap().previous_sources();
        } else if self.recall(&step, exact_action.as_ref(), &at, dirs)?.is_some() {
            cached = true;
            // An exact hit does not establish which KSP providers ran.
            known = false;
        } else {
            decl_action = build_decl_action();
            if self.recall(&step, decl_action.as_ref(), &at, dirs)?.is_some() {
                cached = true;
                // The declaration action includes every classpath input. It
                // does not prove that future dependency changes are harmless.
                known = false;
            } else {
                if let Some((_, to)) = &schemas { fs::create_dir_all(to).map_err(err(to))?; }
                let answer = self.call(q)?;
                fs::create_dir_all(&out).map_err(err(&out))?;
                let providers = answer.msg.list("provider").collect::<Vec<_>>();
                known = external_only && ksp::known(&providers);
                let detected = answer.msg.get("binary-declarations") == Some("true");
                // Neither an explicit binary contract nor a cache hit says
                // whether a processor can observe local function bodies.
                local = declared.is_empty() && detected && !providers.is_empty()
                    && answer.msg.get("local-declarations") == Some("true") && answer.notes.is_empty();
                if ksp::binary_declarations(declared, &providers, detected) {
                    r.ksp.get_or_insert_with(Default::default).trust_binary_declarations();
                }
                let processor_sum = |id: &str| {
                    if !self.libs("processors", m).iter().any(|n| n == id) { return ""; }
                    match self.lock.libraries.get(id).map(|files| files.as_slice()) {
                        Some([file]) => file.sum.as_str(),
                        _ => "",
                    }
                };
                let hilt = external_only && m.features.hilt.is_some() && ksp::hilt_declarations(
                    &providers, processor_sum("com.google.dagger:hilt-compiler:2.59"),
                    processor_sum("com.google.dagger:dagger-compiler:2.59"));
                notes = Some((answer.notes, known || hilt));
            }
        }
        // Room's schemas are part of the project: people commit them.
        if let Some((from, to)) = &schemas { for f in json(to) { let t = from.join(below(&f, to)); if put(&t, &fs::read(&f).map_err(err(&f))?)? { self.hashes.mine(&t); r.files.insert(s(&t), self.content(&t)?); } } }
        if let Some((notes, cache_declarations)) = notes {
            let note_texts: Vec<String> = notes.into_iter().map(|n| n.text).collect();
            let ksp_inputs = || r.files.keys().map(Path::new).chain(c.jars.iter().map(PathBuf::as_path));
            self.keep(&step, exact_action.as_ref(), &at, dirs, None, ksp_inputs(), note_texts.clone());
            if cache_declarations {
                self.keep(&step, decl_action.as_ref(), &at, dirs, None, ksp_inputs(), note_texts);
            }
        }
        self.finish_ksp(&at, dirs, &mut r, valid, known, local)?;
        self.done(&step, r);
        if restored { self.worked(&step, t, "restored previous KSP outputs"); }
        else if cached { self.worked(&step, t, crate::cache::RESTORED); }
        else { self.worked(&step, t, why); }
        Ok(())
    }

    // Room and Hilt walk declaration types. They only care about R when the module names it.
    fn ksp_reached(&self, m: &Module, old: &Rec, r: &Rec) -> Res<bool> {
        if old.saw.iter().chain(&r.saw).any(|(_, v)| v.snap.is_empty() || v.classes.is_empty())
            || ["kotlin", "javac"].iter().filter_map(|p| self.ver(&format!("{} {p}", m.path))).any(|v| v.classes.is_empty()) {
            return Ok(true);
        }
        let names = self.names(&m.path);
        let diff = self.changed_names(&old.saw, &r.saw, &self.kotlin_tools()?)?;
        if names.any(diff.get().unwrap().as_ref().map_err(String::clone)?) { return Ok(true); }
        let but = |l: &[(String, Ver)]| l.iter().filter(|x| !x.0.ends_with(" R.jar")).cloned().collect::<Vec<_>>();
        let cs = self.changed_classes(&but(&old.saw), &but(&r.saw))?;
        if cs.is_empty() { return Ok(false); }
        let seen: Vec<_> = r.saw.iter().map(|x| self.classes(&x.1)).collect::<Res<_>>()?;
        let own = self.own(m, &["kotlin", "javac"])?;
        let walk = reach::Classes::new(seen.iter().chain(&own).flat_map(|c| c.iter().map(|(n, c)| (n.as_str(), c.declared.as_slice()))));
        Ok(walk.reach(seen.iter().flat_map(|c| c.keys()).filter(|c| names.has(reach::class(c))).chain(own.iter().flat_map(|c| c.keys())).map(String::as_str), &cs))
    }

    pub fn own(&self, m: &Module, parts: &[&str]) -> Res<Vec<std::sync::Arc<crate::engine::Classes>>> { parts.iter().filter_map(|p| self.ver(&format!("{} {p}", m.path))).map(|v| self.classes(&v)).collect() }

    /// The worker reuses loaders by class path. Give a local JAR an immutable path
    /// so replacing a plugin in place cannot leave old code in a warm worker.
    fn local_plugin_jar(&self, m: &Module, id: &str, jar: &str) -> Res<PathBuf> {
        let key = crate::lock::local_plugin(m, id);
        let [sum] = self.lock.list(&key) else { return Err(format!("tandoor.lock has no checksum for {key}")) };
        let source = self.p.root.join(&m.dir).join(jar);
        self.hashes.of(&source)?;
        let dir = self.shared("compiler-plugins", sum, |dir| {
            let file = dir.join("plugin.jar");
            fs::copy(&source, &file).map_err(err(&source))?;
            if crate::files::sha256(&file)? != *sum { return Err(format!("{} changed during the build", source.display())); }
            Ok(())
        })?;
        let file = dir.join("plugin.jar");
        if crate::files::sha256(&file)? != *sum { return Err(format!("{} differs from tandoor.lock", file.display())); }
        Ok(file)
    }

    /// Both the stub and ordinary compilation need the same language, friends and plugins.
    fn kotlin_args(&self, m: &Module, at: &Path, step: &str, sources: &[PathBuf], common: std::ops::Range<usize>, fragments: bool) -> Res<(Msg, String)> {
        let mut a: Vec<String> = ["-no-stdlib", "-no-reflect", "-jvm-target", &jvm(m), "-module-name", &name(m)].iter().map(|x| x.to_string()).collect();
        if let Some(k) = &m.kotlin.kmp {
            let sets = self.sets(m);
            a.push("-Xmulti-platform".into());
            if let Some(arg) = common_sources(&sources[common]) { a.push(arg); }
            if sets.len() > 2 || fragments {
                // A shared fragment may itself provide an actual or introduce
                // an expect. Generated sources belong to the platform leaf.
                let dirs: Vec<_> = sets.iter().flat_map(|name| {
                    ["java", "kotlin"].into_iter().flat_map(|kind| self.folders_in(m, kind, vec![name.clone()]))
                        .map(move |dir| (name, dir))
                }).collect();
                let fragments = sources.iter().filter(|f| f.extension().is_some_and(|e| e == "kt")).map(|file| {
                    let set = dirs.iter().find(|(_, dir)| file.starts_with(dir)).map_or(sets.last().unwrap(), |(n,_)| *n);
                    format!("{set}:{}", file.display())
                }).collect::<Vec<_>>();
                a.push(format!("-Xfragments={}", sets.join(",")));
                a.push(format!("-Xfragment-sources={}", fragments.join(",")));
                a.push(format!("-Xfragment-refines={}", k.refines(m.tests.is_some() || crate::instrument::target(m).is_some()).join(",")));
            }
        }
        a.extend(m.kotlin.opt_in.iter().map(|o| format!("-opt-in={o}"))); a.extend(m.kotlin.arguments.iter().cloned()); if m.kotlin.warnings_as_errors.as_ref().map(|w| self.p.outside.switch(w)).transpose()?.unwrap_or(false) { a.push("-Werror".into()); }
        if m.android.is_some() { a.push("-no-jdk".into()); } else { a.extend(["-jdk-home".into(), s(&self.java)]); }
        // The Android plugin adds these two by itself.
        if (matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) || m.is_feature()) && !m.is_synthetic() { a.push("-Xuse-inline-scopes-numbers".into()); }
        // Tests and testFixtures may use what is internal in their module.
        if let Some(t) = m.owner().or_else(|| crate::instrument::target(m)) {
            let mut friends: Vec<String> = ["kotlin", "javac"].map(|p| s(&self.at(t).join(p))).into();
            if m.tests.is_some() {
                let tf = format!("{t}@testFixtures");
                if self.p.module(&tf).is_some() { friends.extend(["kotlin", "javac"].map(|p| s(&self.at(&tf).join(p)))); }
            }
            a.push(format!("-Xfriend-paths={}", friends.join(",")));
        }
        if m.features.compose.is_some() { a.push("-Xallow-unstable-dependencies".into()); }
        let preload = self.kotlin_preload(m, step);
        let mut q = self.kotlin_compiler(preload)?;
        let plugins = |t: &str| -> Res<Vec<String>> { Ok(self.tool(t)?.iter().map(|p| s(p)).collect()) }; let mut own = vec![]; let mut po = vec![];
        if let Some(x) = &m.features.compose { own.extend(plugins("compose")?); let p = "androidx.compose.compiler.plugins.kotlin:"; po.push(format!("{p}sourceInformation=true")); po.push(format!("{p}traceMarkersEnabled=true")); for f in &x.stability_files { let f = self.p.root.join(f); po.push(format!("{p}stabilityConfigurationPath={}", f.display()));}
            for (g, n) in [(&x.metrics, "metricsDestination"), (&x.reports, "reportsDestination")] { if self.p.outside.switch(g)? { po.push(format!("{p}{n}={}", at.join("compose").display())); } } }
        if m.features.kotlin_serialization { own.extend(plugins("serialization")?); } if m.features.parcelize { own.extend(plugins("parcelize")?); }
        if let Some(x) = &m.features.metro { own.extend(plugins("metro")?); po.extend(x.told().map(|(k, v)| format!("{}:{k}={v}", Metro::PLUGIN))); a.extend(Metro::order()); }
        let mut sums = vec![];
        for plugin in m.features.compiler_plugins.iter().filter(|p| !p.tests_only || m.tests.is_some()) {
            if let Some(dep) = &plugin.dep {
                let tool = crate::lock::compiler_plugin(dep);
                sums.push(self.tool_sum(&tool));
                let files = self.tool(&tool)?;
                let entries = self.lock.parts(&tool).flat_map(|name| &self.lock.libraries[name]);
                for (f, entry) in files.iter().zip(entries) {
                    if crate::files::sha256(f)? != entry.sum { return Err(format!("{} differs from tandoor.lock", f.display())); }
                    let path = s(f);
                    if !own.contains(&path) { own.push(path); }
                }
            }
            if let Some(jar) = &plugin.jar {
                let f = s(&self.local_plugin_jar(m, &plugin.id, jar)?);
                if !own.contains(&f) { own.push(f); }
            }
            // The path of a file stays when its content changes.
            for option in &plugin.options { for f in named_files(option).0 { sums.push(self.content(&f)?); } }
            po.extend(plugin.told(&at.join(plugin_folder(step))).0.into_iter().map(|option| format!("{}:{option}", plugin.id)));
        }
        // Only enable this module's plugins, with options in declaration order.
        let stab: Vec<String> = m.features.compose.iter().flat_map(|c| &c.stability_files).map(|f| self.content(&self.p.root.join(f))).collect::<Res<_>>()?;
        // Leave backend threading to the project. With Kotlin 2.5.0 and
        // cross-file inline composables, -Xbackend-threads=2 can report success
        // yet emit a file facade with no methods (see kmp_shared.py).
        let key = hash(a.iter().chain(&own).chain(&po).chain(&stab).chain(&sums).chain([&self.tool_sum("kotlin")]));
        q = q.with("step", step);
        for (key, values) in [("plugin", own), ("plugin-option", po), ("arg", a)] {
            q.0.extend(values.into_iter().map(|v| (key.into(), v)));
        }
        Ok((q, key))
    }

    /// The folders that Tandoor gives the third-party plugins of a step, empty.
    fn plugin_folders(&self, m: &Module, at: &Path) -> Vec<PathBuf> { active_plugins(m).flat_map(|p| p.told(at).1).collect() }
    fn new_plugin_folders(&self, m: &Module, at: &Path) -> Res {
        remove(at)?;
        for d in self.plugin_folders(m, at) { fs::create_dir_all(&d).map_err(err(&d))?; }
        Ok(())
    }

    pub fn has_kapt(&self, m: &Module) -> bool { !self.libs("kapt", m).is_empty() }

    fn before_kapt(&self, m: &Module) -> (Vec<PathBuf>, std::ops::Range<usize>) {
        let (mut src, common) = self.written_with_common(m);
        for dir in ["generated", "ksp"] {
            src.extend(list(&self.at(&m.path).join(dir), &|n| n.ends_with(".kt") || n.ends_with(".java")));
        }
        (src, common)
    }

    /// Processors can inspect every source and every class. Only a complete, intact run
    /// with identical inputs can be reused, even for implementation-only changes.
    pub fn kapt(&self, m: &Module) -> Res {
        let step = format!("{} kapt", m.path);
        let at = self.at(&m.path);
        let out = at.join("kapt");
        let binding = if self.data_binding(m).is_some() { self.binding_processor(m)? } else { databinding::Processing::default() };
        let options = m.kotlin.kapt.clone().unwrap_or_default();
        let (src, common) = self.before_kapt(m);
        let c = self.class_path(m, "compile")?;
        let (processors, sums) = self.processor_classpath(m, "kapt")?;
        let (tools, compiler) = self.kotlin_args(m, &at, "kapt", &src, common, false)?;
        let mut q = tools.with("kapt-dir", s(&out)).with("correct-errors", options.correct_error_types.to_string());
        for f in self.tool("kapt")? { q = q.with("plugin", s(&f)); }
        for arg in self.java_args(m) {
            if arg != "-nowarn" || options.javac_options.is_empty() { q = q.with("javac-arg", arg); }
        }
        for (key, value) in options.javac_options {
            q = q.with("javac-arg", key);
            if !value.is_empty() { q = q.with("javac-arg", value); }
        }
        for arg in binding.args { q = q.with("javac-arg", arg); }
        for (key, value) in options.arguments { q = q.with("option", format!("{key}={value}")); }
        for f in processors { q = q.with("processor", s(&f)); }
        for f in c.jars { q = q.with("lib", s(&f)); }
        for f in &src { q = q.with("source", s(f)); }
        let key = hash(q.0.iter().flat_map(|(k, v)| [k.clone(), v.clone()]).chain(sums)
            .chain(binding.key).chain([c.key, compiler, self.tool_sum("kapt")]));
        let mut r = Rec { key, files: self.hashed(&src, |f| self.content(f))?, saw: c.saw, ..Default::default() };
        let digest = || -> Res<String> {
            let mut parts = vec![];
            for dir in ["kapt", "binding-out", "binding-in"] {
                if dir != "kapt" && self.data_binding(m).is_none() { continue; }
                parts.push(dir.to_string());
                parts.extend(self.hashes.tree(&at.join(dir))?.into_iter().flat_map(|(n, h)| [n, h.to_hex().to_string()]));
            }
            Ok(hash(parts))
        };
        let old = self.rec(&step);
        let previous = old.as_ref().filter(|o| o.key == r.key);
        if let Some(o) = previous.filter(|o| options.use_build_cache && o.files == r.files && o.saw == r.saw) {
            if out.join("classes").is_dir() && !binding.gone && o.gives == [digest()?] {
                let classes_id = format!("{step}/classes");
                if !self.skip_incremental_index() && self.ver(&classes_id).is_none_or(|v| v.snap.is_empty() || v.classes.is_empty()) {
                    self.look(&classes_id, &out.join("classes"), &self.kotlin_tools()?)?;
                }
                return Ok(());
            }
        }
        let t = Instant::now();
        self.forget(&step)?;
        remove(&out)?;
        self.new_plugin_folders(m, &at.join(plugin_folder("kapt")))?;
        if self.data_binding(m).is_some() { self.before_binding(m)?; }
        self.call(q)?;
        let tools = if self.skip_incremental_index() { Msg::default() } else { self.kotlin_tools()? };
        self.look(&format!("{step}/classes"), &out.join("classes"), &tools)?;
        r.gives.push(digest()?);
        let why = if !options.use_build_cache { "kapt cache disabled".into() }
            else if previous.is_some_and(|o| o.saw == r.saw && o.files == r.files) { "generated files changed".into() }
            else { self.why(previous, &r) };
        self.worked(&step, t, why);
        self.done(&step, r);
        Ok(())
    }

    fn kapt_classes(&self, m: &Module, c: &mut Path_) {
        let id = format!("{} kapt/classes", m.path);
        if let Some(version) = self.ver(&id) {
            c.jars.push(self.at(&m.path).join("kapt/classes"));
            c.saw.push((id, version));
        }
    }

    /// Both ends of an early edge must be ordinary Kotlin compilations. Decide
    /// once when wiring the plan, before any generated sources are written.
    pub fn plain_kotlin(&self, m: &Module) -> bool {
        let f = &m.features;
        if m.is_synthetic() || m.is_feature() || crate::instrument::target(m).is_some()
            || !matches!(m.kind, ModuleKind::JvmLibrary | ModuleKind::AndroidLibrary | ModuleKind::AndroidApplication)
            || !m.kotlin.arguments.is_empty() || !m.steps.is_empty()
            || self.has_ksp(m) || self.has_kapt(m) || self.has_apt(m)
            || f.compose.is_some() || f.compose_resources.is_some() || f.metro.is_some() || f.hilt.is_some() || f.room.is_some()
            || f.parcelize || f.kotlin_serialization || !f.compiler_plugins.is_empty()
            || f.view_binding.is_some() || self.data_binding(m).is_some() || f.aidl
            || f.protobuf.is_some() || f.sql_delight.is_some()
            || m.android.as_ref().is_some_and(|a| a.build_config.is_some()) { return false; }
        let files = self.written(m);
        !files.is_empty() && files.iter().all(|p| p.extension().is_some_and(|e| e == "kt"))
    }

    /// Full classes are indexed on the runtime branch of the plan. A failed or
    /// interrupted index leaves the version absent, so a no-op compile retries it.
    pub fn index_kotlin(&self, m: &Module) -> Res {
        let id = format!("{} kotlin", m.path);
        let skip = self.skip_incremental_index();
        if self.ver(&id).is_none_or(|v| !skip && (v.snap.is_empty() || v.classes.is_empty())) {
            let abi = self.ver(&format!("{} abi.jar", m.path)).ok_or_else(|| format!("{id} missing ABI snapshot"))?;
            let snap = (!abi.snap.is_empty()).then_some(abi.snap);
            let tools = if snap.is_none() && !skip { self.kotlin_tools()? } else { Msg::default() };
            self.index(&id, &self.at(&m.path).join("kotlin"), &tools, snap, None)?
                .ok_or_else(|| format!("{id} missing class output"))?;
        }
        Ok(())
    }

    /// Production KMP libraries with known compiler inputs and plugins.
    fn standard_kmp(&self, m: &Module) -> bool {
        m.kotlin.kmp.is_some() && !m.is_synthetic()
            && matches!(m.kind, ModuleKind::JvmLibrary | ModuleKind::AndroidLibrary)
            && m.steps.is_empty() && !self.has_ksp(m) && !self.has_kapt(m) && !self.has_apt(m)
            && m.features.compiler_plugins.iter().all(|p| p.tests_only)
            && m.features.metro.as_ref().is_none_or(|metro| metro.options.is_empty())
            && m.kotlin.arguments.iter().all(|arg| matches!(arg.as_str(), "-Xexpect-actual-classes"
                | "-Xcompiler-plugin-order=org.jetbrains.kotlinx.serialization>androidx.compose.compiler.plugins.kotlin"))
    }

    // KT-86703 needs both the source fragment graph and the corresponding
    // incremental classpath metadata. Keep the path local to Android debug.
    fn fragment_ic(&self, m: &Module) -> bool {
        self.p.kotlin_version == "2.5.0" && self.v.build_type == "debug"
            && m.kotlin.kmp.as_ref().is_some_and(|k| k.target == "android")
            && (m.features.compose.is_some() || m.features.kotlin_serialization)
            && crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed)
            && self.cache_enabled() && self.standard_kmp(m) && m.sources.is_empty()
            // Two-set Metro projects retain their isolated string compiler.
            && m.features.metro.as_ref().is_none_or(|x| x.version == "1.6.1" && self.sets(m).len() > 2)
            && !m.features.parcelize && m.kotlin.kapt.is_none()
            && !self.kotlin_preload(m, "kotlin").is_empty()
            && self.p.module(&self.app).is_some_and(|app| self.debuggable(app))
    }

    // A paired declaration, a generated source or any change in membership
    // still requires the whole module. Include the *previous* hashes as
    // evidence too, so deleting an expect or actual keyword cannot slip by.
    fn fragment_inputs(&self, m: &Module, files: &BTreeMap<String, String>) -> Option<String> {
        let dir = self.p.root.join(&m.dir).join("src");
        let generated = [true, false].map(|common| crate::compose::sources(&self.at(&m.path), common));
        let mut fixed = vec!["fragment-metadata-v1".to_owned()];
        for (file, digest) in files {
            if !file.ends_with(".kt") || file.contains([',', ':']) { return None; }
            let text = fs::read_to_string(file).ok()?;
            if &blake3::hash(text.as_bytes()).to_hex()[..32] != digest { return None; }
            // Our Compose accessors use extension properties delegated to
            // lazy. They cannot delegate an interface, and their content is
            // fixed just like their paired expect/actual declarations.
            if m.features.compose_resources.is_some() && generated.iter().any(|d| Path::new(file).starts_with(d)) {
                fixed.extend([file.clone(), digest.clone()]);
                continue;
            }
            if text.contains("by") && !crate::shape::only_property_delegates(&text) { return None; }
            if text.contains("JvmPackageName") { return None; }
            if m.features.metro.is_some() {
                if Path::new(file).starts_with(dir.join("commonMain/kotlin")) {
                    if let Some(frame) = crate::shape::metro_fragment(&text).or_else(|| crate::shape::metro_fragment_frame(&text)) {
                        fixed.extend([file.clone(), frame]);
                        continue;
                    }
                }
                fixed.extend([file.clone(), digest.clone()]);
            } else if !Path::new(file).starts_with(&dir) || text.contains("actual") || text.contains("expect") {
                fixed.extend([file.clone(), digest.clone()]);
            }
        }
        Some(hash(fixed))
    }

    /// Libraries whose plain files can be compiled alone, see [`crate::kmp_edit`]. All sources are common: with even one
    /// platform source, common code could use its declarations from the classes, which a clean build rejects.
    fn plain_kmp(&self, m: &Module, src: &[PathBuf]) -> bool {
        let f = &m.features;
        let common = self.p.root.join(&m.dir).join("src/commonMain/kotlin");
        self.p.kotlin_version == "2.5.0" && self.standard_kmp(m) && !self.kmp_source_ic(m)
            && m.kotlin.kmp.as_ref().is_some_and(|k| k.target == "jvm") && self.sets(m).len() == 2 && m.sources.is_empty()
            && f.compose.is_none() && f.compose_resources.is_none() && f.metro.is_none() && !f.parcelize
            && f.compiler_plugins.is_empty() && m.kotlin.kapt.is_none()
            && crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed) && !self.kotlin_preload(m, "kotlin").is_empty()
            && src.iter().all(|f| f.starts_with(&common) && f.extension().is_some_and(|e| e == "kt"))
    }

    /// Only let Kotlin reuse the IC graph for plain Kotlin sources. Plugins
    /// and generators can inspect declarations outside Kotlin's lookup graph.
    fn kmp_source_ic(&self, m: &Module) -> bool {
        let f = &m.features;
        self.p.kotlin_version == "2.5.0"
            && m.kotlin.kmp.as_ref().is_some_and(|k| matches!(k.target, "jvm" | "android"))
            && m.sources.is_empty() && m.kotlin.kapt.is_none()
            && f.hilt.is_none() && f.room.is_none() && f.sql_delight.is_none() && f.protobuf.is_none()
            && f.compose.is_none() && f.compose_resources.is_none() && f.metro.is_none()
            && !f.kotlin_serialization && !f.parcelize
            && m.kotlin.arguments.iter().all(|arg| arg == "-Xexpect-actual-classes")
    }

    /// Fingerprint every source that must stay unchanged. An actual
    /// declaration disappearing matters just as much as a new one.
    fn kmp_fixed_sources(&self, m: &Module, r: &Rec) -> Option<(String, &'static str)> {
        let leaf = m.kotlin.kmp.as_ref()?.sets(false).pop()?;
        let src = self.p.root.join(&m.dir).join("src");
        let common = src.join("commonMain/kotlin");
        // Only the standard two-set invocation uses -Xcommon-sources alone.
        // With even one platform source, a partial common compile can resolve
        // a platform-only declaration from old classes that a clean build rejects.
        let common_only = self.sets(m) == ["commonMain", leaf.as_str()]
            && r.files.keys().all(|file| Path::new(file).starts_with(&common));
        let editable = if common_only { common } else { src.join(leaf).join("kotlin") };
        let kind = if common_only { "common-only" } else { "platform-only" };
        let mut fixed: Vec<&str> = vec![kind];
        for (file, digest) in &r.files {
            if !file.ends_with(".kt") { return None; }
            let text = fs::read_to_string(file).ok()?;
            if &blake3::hash(text.as_bytes()).to_hex()[..32] != digest { return None; }
            // A local delegated interface can yield a different method order
            // when Kotlin sees a class file instead of its source.
            if text.contains("by") && !crate::shape::delegates(&text)?.is_empty() { return None; }
            // A JVM package override can put obsolete package parts in a
            // different metadata bucket from the one Kotlin invalidates.
            if text.contains("JvmPackageName") { return None; }
            let paired = text.contains("actual") || text.contains("expect");
            if common_only && paired { return None; }
            if !Path::new(file).starts_with(&editable) || paired {
                fixed.extend([file.as_str(), digest.as_str()]);
            }
        }
        Some((hash(fixed), kind))
    }

    /// A partial compile leaves unrelated classes and lookups in place. Check
    /// these along with the IC graph before trusting a previous compilation.
    fn kotlin_ic_digest(&self, at: &Path) -> Option<String> {
        let ic = at.join("ic");
        if !ic.join("last-build.bin").is_file() || !ic.join("caches-jvm").is_dir() { return None; }
        let tree = |dir: &Path| {
            let files = self.hashes.tree(dir).ok()?;
            Some(hash(files.iter().flat_map(|(name, h)| [name.as_bytes(), h.as_bytes().as_slice()])))
        };
        Some(hash([tree(&ic)?, tree(&at.join("kotlin"))?, self.content(&at.join("names")).ok()?]))
    }

    pub fn kotlin(&self, m: &Module, plain: bool, emit: bool) -> Res {
        let step = format!("{} kotlin", m.path); let at = self.at(&m.path); let out = at.join("kotlin");
        let abi = at.join("abi.jar");
        let abi_id = format!("{} abi.jar", m.path);
        if !emit && (abi.exists() || self.ver(&abi_id).is_some()) {
            remove(&abi)?;
            self.invalidate_output(&abi_id);
        }
        let mut c = self.compile_path(m, plain)?;
        self.kapt_classes(m, &mut c);
        let (mut src, common) = self.before_kapt(m);
        for d in ["kapt/java", "kapt/kotlin"] { src.extend(list(&at.join(d), &|n| n.ends_with(".kt") || n.ends_with(".java"))); }
        if plain && (src.is_empty() || src.iter().any(|f| !f.extension().is_some_and(|e| e == "kt"))) {
            return Err(format!("{}: sources changed while planning Kotlin compilation, build again", m.path));
        }
        if !src.iter().any(|f| f.extension().is_some_and(|e| e == "kt")) { if out.exists() || self.ver(&step).is_some() { remove(&out)?; remove(&at.join(plugin_folder("kotlin")))?; self.look(&step, &out, &Msg::default())?; self.forget(&step)?; } return Ok(()); }
        let files = self.hashed(&src, |f| self.content(f))?;
        let fragment_key = if self.fragment_ic(m) && !emit && m.features.compose.as_ref().is_none_or(|c| {
            matches!(self.p.outside.switch(&c.reports), Ok(false)) && matches!(self.p.outside.switch(&c.metrics), Ok(false))
        }) {
            self.fragment_inputs(m, &files)
        } else { None };
        let fragments = fragment_key.is_some();
        let common_tests = m.tests.is_some() && m.kotlin.kmp.is_some() && common == (0..src.len());
        let (mut q, compiler) = self.kotlin_args(m, &at, "kotlin", &src, common, fragments)?;
        let compiler = if fragments {
            q = q.with("common-ic", "true").with("arg", "-Xuse-metadata-on-incremental-classpath");
            hash([compiler.as_str(), "fragment-metadata-v1"])
        } else { compiler };
        let key = hash([compiler, c.key.clone(), emit.to_string()]);
        let folders = at.join(plugin_folder("kotlin"));
        let reported = self.plugin_folders(m, &folders).iter().all(|d| d.is_dir());
        let skip_index = self.skip_incremental_index();
        let intact = !emit || self.ver(&abi_id).is_some_and(|v| {
            abi.is_file() && (skip_index || Path::new(&v.snap).is_file()) && self.content(&abi).is_ok_and(|sum| sum == v.all)
        });
        let mut r = Rec { key, files, saw: c.saw.clone(), ..Default::default() };
        let busy = at.join("compiling");
        let previous = self.rec(&step);
        let missing_record = previous.is_none();
        let other_key = previous.as_ref().is_some_and(|o| o.key != r.key);
        let plain_kmp = !emit && self.plain_kmp(m, &src);
        let mut alone = None;
        if plain_kmp {
            r.frames = crate::kmp_edit::frames(&r, previous.as_ref());
            if let Some(o) = previous.as_ref().filter(|_| out.is_dir() && !busy.exists()) {
                // The names of the sources are part of the key. Without the added files it has to be the old one.
                let before: Vec<PathBuf> = src.iter().filter(|f| o.files.contains_key(&s(f))).cloned().collect();
                let same = o.key == r.key || before.len() < src.len() && {
                    let (_, compiler) = self.kotlin_args(m, &at, "kotlin", &before, 0..before.len(), false)?;
                    o.key == hash([compiler, c.key.clone(), emit.to_string()])
                };
                if same { alone = self.plain_kmp_plan(&step, &at, o, &r); }
            }
        }
        let old = previous.filter(|o| o.key == r.key && out.is_dir() && !busy.exists());
        let mut reason = (!(intact && reported) && old.is_some()).then(|| {
            if intact { "missing output of a compiler plugin" } else { "missing or damaged Kotlin ABI jar or snapshot" }.to_string()
        });
        let old = old.filter(|_| intact && reported);
        // A third-party plugin can inspect other sources or class bodies without
        // reporting a lookup to Kotlin. Reuse only an entirely unchanged compile.
        let old = old.filter(|o| {
            if active_plugins(m).next().is_none()
                || (o.files == r.files && o.saw == r.saw) { return true; }
            reason = Some(format!("{}, full compilation for compiler plugins", self.why(Some(o), &r)));
            false
        });
        let (mut modified, mut removed) = (vec![], vec![]);
        if let Some(o) = &old {
            modified = r.files.iter().filter(|(p, h)| o.files.get(*p) != Some(*h)).map(|x| x.0.clone()).collect(); removed = o.files.keys().filter(|p| !r.files.contains_key(*p)).cloned().collect();
            if modified.is_empty() && removed.is_empty() {
                let ensure_indexed = || -> Res {
                    let id = if emit { &abi_id } else { &step };
                    if !skip_index && self.ver(id).is_none_or(|v| v.snap.is_empty() || (!emit && v.classes.is_empty())) {
                        let tools = self.kotlin_tools()?;
                        if emit {
                            self.look_abi(&abi_id, &abi, &out, &tools, None)?;
                        } else {
                            self.index(&step, &out, &tools, None, None)?;
                        }
                    }
                    Ok(())
                };
                if o.saw == r.saw {
                    ensure_indexed()?;
                    let ran = self.ran.lock().unwrap();
                    if let Some(dep) = r.saw.iter().filter_map(|(id, _)| id.strip_suffix(" abi.jar"))
                        .find(|dep| ran.contains_key(&format!("{dep} kotlin"))) {
                        self.skipped.lock().unwrap().insert(step.clone(),
                            format!("{dep} ABI jar unchanged, no changed Kotlin names"));
                    }
                    return Ok(());
                }
                if o.saw.iter().chain(&r.saw).all(|(_, v)| !v.snap.is_empty()) {
                    let d = self.changed_names(&o.saw, &r.saw, &self.kotlin_tools()?)?; let ns = d.get().unwrap().as_ref().map_err(String::clone)?;
                    let names = self.names(&m.path);
                    if crate::lookups::enabled() {
                        let prediction = names.index.as_ref().map(|index| index.prediction(ns))
                            .unwrap_or_else(|| serde_json::json!({"unavailable": true}));
                        self.predictions.lock().unwrap().insert(step.clone(), prediction);
                    }
                    let evidence = crate::why::kotlin(o, &r, &names, ns);
                    if !names.any(ns) {
                        ensure_indexed()?;
                        self.skipped.lock().unwrap().insert(step.clone(), evidence);
                        // The compiler didn't run. Preserve the source fingerprints
                        // and cache digest alongside the last compiled snapshots.
                        // A later edit still has to match those exact snapshots.
                        r.compiled = o.compiled.clone();
                        r.gives = o.gives.clone();
                        r.frames = o.frames.clone();
                        self.done(&step, r); return Ok(());
                    }
                    reason = Some(evidence);
                } else {
                    reason = Some(self.why(Some(o), &r));
                }
            }
        }
        // A changed dependency may reach only a few ordinary common sources.
        let readers = match &old {
            Some(o) if fragments && m.features.metro.is_some() && removed.is_empty() && o.saw != r.saw
                && o.saw.iter().chain(&r.saw).all(|(_, v)| !v.snap.is_empty())
                && o.saw.iter().map(|(id, _)| id).eq(r.saw.iter().map(|(id, _)| id)) => {
                let d = self.changed_names(&o.saw, &r.saw, &self.kotlin_tools()?)?;
                let d = d.get().unwrap().as_ref().map_err(String::clone)?;
                // A graph can inherit members of a class, and Metro leaves hints for
                // other modules in functions of a package of its own.
                let plain = (d.is_empty() || d.package_only) && o.saw.iter().zip(&r.saw).filter(|(a, b)| a != b).all(|((id, _), _)|
                    id.split(' ').next().and_then(|path| self.p.module(path)).is_some_and(|dep| dep.features.metro.is_none()));
                let common = self.p.root.join(&m.dir).join("src/commonMain/kotlin");
                plain.then(|| crate::metro::fragment_readers(&at, &common, &r, &modified, d)).flatten()
            }
            _ => None,
        };
        let stays = crate::server::STAYS.load(std::sync::atomic::Ordering::Relaxed);
        let kmp = self.standard_kmp(m);
        let source_ic = fragments || (kmp && self.kmp_source_ic(m));
        // On Kotlin 2.5+ we can collect complete lookup evidence (`names`)
        // without enabling JVM IC. Earlier Kotlin versions only populate
        // LOOKUP_TRACKER under IC, so keep IC on for them (restored modules
        // still skip library snapshots entirely).
        let has_ic = old.is_some() && at.join("ic").is_dir();
        // Fir2IrPluginContext.recordLookupsWithoutSpecificFile attributes plugin
        // reads to every source in this invocation. A partial Metro compile omits
        // reads triggered by unchanged graph files, and cannot retire old reads
        // on untouched files when the graph changes. Require intact IC state
        // and check any reference substitution against fresh compiler scopes.
        let metro = m.features.metro.is_some();
        // Compose metrics and reports describe a complete module. An IC
        // invocation would overwrite them with just the recompiled sources.
        let reports = q.list("plugin-option").any(writes_reports);
        let metro_ic = metro && m.kotlin.kmp.is_none() && !m.is_synthetic()
            // DuckDuckGo's Javax interop changes the annotations Metro recognizes.
            // Their declarations and the plugin options remain part of the keys.
            && m.features.metro.as_ref().is_some_and(|x| x.options.is_empty()
                || (self.p.kotlin_version == "2.4.21" && x.version == "1.6.0"
                    && matches!(x.options.as_slice(), [(key, value)] if key == "interop-include-javax-annotations" && value == "true")))
            && !reports && m.features.compose.as_ref().is_none_or(|c| c.stability_files.is_empty())
            && !m.features.kotlin_serialization && !m.features.parcelize
            && m.features.compiler_plugins.is_empty() && m.kotlin.arguments.is_empty()
            && !self.kotlin_preload(m, "kotlin").is_empty();
        let can_seed = self.cache_enabled() && !metro && !kmp && !emit && src.len() >= 100 && seed_compatible(&q);
        // Host tests with only common Kotlin sources always compile whole.
        // The KMP check below discards their previous graph on every edit.
        // Keep seeds, partial compiles and other toolchains on the old path.
        let whole_test = common_tests && !source_ic && !can_seed && !reports && !metro
            && self.p.kotlin_version == "2.5.0" && !self.kotlin_preload(m, "kotlin").is_empty()
            && m.steps.is_empty() && m.sources.is_empty() && !m.features.parcelize
            && !self.has_ksp(m) && !self.has_kapt(m) && !self.has_apt(m)
            && src.iter().all(|f| f.extension().is_some_and(|e| e == "kt"));
        let non_ic_lookups = kotlin_at_least(&self.p.kotlin_version, 2, 5);
        let incremental = if non_ic_lookups {
            !whole_test && (!metro || metro_ic || fragments) && (stays || (has_ic && !skip_index) || can_seed) && (source_ic || !kmp)
        } else {
            true
        };
        let fill_snapshots = |r: &mut Rec| -> Res {
            if !incremental || !r.compiled.is_empty() { return Ok(()); }
            let mut project = BTreeMap::new();
            for (id, version) in &r.saw {
                project.entry(self.at_of(id)).or_insert(&version.snap);
            }
            let external: Vec<&PathBuf> = c.jars.iter().filter(|jar| !project.contains_key(*jar)).collect();
            let snaps: Vec<String> = tandoor_android::par_map(&external, self.threads.clamp(1, 8), |jar| {
                self.library_snapshot(jar).map(|p| s(&p)).map_err(tandoor_android::Error::new)
            }).map_err(|e| e.to_string())?;
            let mut ext_iter = snaps.into_iter();
            for jar in &c.jars {
                r.compiled.push(match project.get(jar) {
                    Some(snap) => (*snap).clone(),
                    None => ext_iter.next().unwrap(),
                });
            }
            Ok(())
        };
        if old.is_some() {
            fill_snapshots(&mut r)?;
        }
        // Kotlin can emit delegated methods in a different order when the
        // interface comes from a previous class file instead of source. In
        // DuckDuckGo this changes 16 KSP wrappers after an unrelated edit.
        // Keep no-op and lookup skips above. Once a compile is necessary, it
        // includes the wrappers and the sources of their interfaces. The whole
        // module is compiled if it is not certain which ones these are.
        // Restoring a verified whole result never mixes source and binary
        // declarations. Keep it eligible even if partial compilation is unsafe.
        // A failed whole-target KMP compile forgets the step but leaves the
        // last output version. An exact history hit replaces classes and names
        // together, without trusting any files left by the failed compiler.
        // A multiplatform request names its files, so a branch with one file more
        // has another key. The history's own key covers that request in full.
        let can_restore = old.is_some() || (kmp && other_key && !busy.exists())
            || (!incremental && missing_record && !emit && !busy.exists() && self.ver(&step).is_some());
        // Consider one existing, ordinary common source. Keep the standard
        // source sets, known tool versions and whole-target compiler only.
        let edited = match modified.as_slice() {
            [file] if !incremental && !emit && removed.is_empty()
                && old.as_ref().is_some_and(|o| o.files.contains_key(file) && o.saw == r.saw)
                && self.sets(m).len() == 2 && m.sources.is_empty()
                && !self.kotlin_preload(m, "kotlin").is_empty()
                && Path::new(file).starts_with(self.p.root.join(&m.dir).join("src/commonMain/kotlin"))
                && file.ends_with(".kt") && !file.contains([',', ':'])
                && !out.to_string_lossy().contains([',', ':']) => Some(file.clone()),
            _ => None,
        };
        // Only the local debug server can carry an isolated edit reference
        // across sessions. The rest of the eligibility checks are unchanged.
        let edit_reference = old.as_ref().filter(|_| edited.is_some() && m.features.compose.is_some() && self.cache_enabled()
            && self.v.build_type == "debug" && self.p.module(&self.app).is_some_and(|app| self.debuggable(app)))
            .map(|o| o.gives.clone());
        // Kotlin refuses partial changes to non-leaf fragments (KT-62686).
        // Only pass known changes for eligible sources with the same file
        // membership, snapshots and intact compiler state.
        let mut fixed = if let Some(digest) = fragment_key {
            Some((digest, "fragment metadata"))
        } else if source_ic && incremental { self.kmp_fixed_sources(m, &r) } else { None };
        let old = old.filter(|o| {
            if m.kotlin.kmp.is_none() { return true; }
            let why = reason.take().unwrap_or_else(|| self.why(Some(o), &r));
            if let (Some((expected, kind)), [sources, cache]) = (&fixed, o.gives.as_slice()) {
                // Kotlin's metadata-aware compiler also understands changes
                // in project classpath snapshots. Preserve their order and
                // membership, and pass libs-same=false for any pending diff.
                // A different external dependency changes the request key.
                let inputs = if fragments && metro {
                    // A lookup skip has already checked the current classpath
                    // against every old row. Let Kotlin consume any pending
                    // snapshot diff, but accept only the one requested file.
                    // A changed dependency has to name all of its readers.
                    (modified.len() == 1 && o.saw == r.saw || readers.is_some())
                        && o.compiled.len() == r.compiled.len()
                } else if fragments {
                    o.saw.iter().map(|(id, _)| id).eq(r.saw.iter().map(|(id, _)| id))
                        && o.compiled.len() == r.compiled.len()
                        && (!modified.is_empty() || o.compiled != r.compiled)
                } else {
                    !modified.is_empty() && o.saw == r.saw && o.compiled == r.compiled
                };
                if expected == sources && inputs && o.files.keys().eq(r.files.keys())
                    && self.kotlin_ic_digest(&at).as_ref() == Some(cache) {
                    reason = Some(format!("{why}, KMP {kind} changes"));
                    return true;
                }
            }
            reason = Some(format!("{why}, full compilation for Kotlin Multiplatform"));
            false
        });
        // The readers have not changed themselves, but have to be compiled again.
        if let Some(files) = readers.filter(|_| old.is_some()) { modified = files; }
        // The action cache brings the classes without Kotlin's own incremental caches.
        let old = old.filter(|o| {
            if metro || (incremental && at.join("ic").is_dir()) { return true; }
            let why = reason.take().unwrap_or_else(|| self.why(Some(o), &r));
            reason = Some(format!("{why}, full compilation after a restore from the action cache"));
            false
        });
        let metro_inputs = if metro_ic && incremental {
            crate::metro::inputs(&self.p.root.join(&m.dir).join("src"), &r, old.as_ref())
        } else { None };
        if metro_inputs.is_some() {
            r.frames = crate::metro::frames(&self.p.root.join(&m.dir).join("src"), &r, old.as_ref());
        }
        let mut metro_edit = old.as_ref().zip(metro_inputs.as_ref())
            .and_then(|(o, inputs)| crate::metro::eligible(o, &r, inputs));
        // Changes that Metro does not let through still require a whole
        // compile, which wrappers make long. Keep an exact result for undo in the same
        // bounded history as the application.
        let delegated_library = stays && metro_ic && m.kind == ModuleKind::AndroidLibrary && self.has_ksp(m);
        // fragment_inputs already checked every source for interface
        // delegation. Standard KMP has no KSP wrappers to add.
        let together = if !fragments && (old.is_some() || delegated_library || can_seed) {
            self.delegation_index.delegated_sources(&at.join("ksp"), &r, &modified)?
        } else { Ok(ksp::Delegation::default()) };
        let delegation = together.as_ref().map_or(true, |files| !files.is_empty());
        if let (None, Some(o), Ok(files), true) = (&metro_edit, &old, &together, metro_inputs.is_some()) {
            metro_edit = self.outside_metro(&at, o, &r, files)?;
        }
        let reuse_contributions = metro_inputs.is_some() && self.p.kotlin_version == "2.4.21"
            && m.features.metro.as_ref().is_some_and(|x| x.version == "1.6.0");
        let local = old.as_ref().filter(|_| reuse_contributions && metro_edit.is_some())
            .and_then(|o| crate::metro::Local::read(&at, o, &modified));
        let old = match old {
            Some(o) if together.is_err() => {
                let why = reason.unwrap_or_else(|| self.why(Some(&o), &r));
                let file = together.as_ref().unwrap_err();
                reason = Some(format!("{why}, full compilation for generated Kotlin delegation in {file}"));
                None
            }
            Some(o) if metro_edit.is_some() && (!reuse_contributions || local.is_some())
                && o.gives.len() == o.files.len() + 1
                && self.kotlin_ic_digest(&at).as_ref() == o.gives.last() => Some(o),
            Some(o) if metro && !fragments => {
                let why = reason.unwrap_or_else(|| self.why(Some(&o), &r));
                reason = Some(format!("{why}, full compilation for module-wide Metro lookups"));
                None
            }
            other => other,
        };
        // Kotlin takes whatever a plugin generated for a file it is told to
        // compile for changed. With Metro that includes the graph. There it
        // compiles contributed wrappers in any case, so name the interfaces only.
        let own = metro_edit.is_some() && old.is_some();
        let mut extra = 0;
        let mut include = |modified: &mut Vec<String>| {
            let witnesses = metro_edit.iter().filter_map(|e| e.outside.as_ref()).flat_map(|o| &o.witnesses);
            // An interface may simultaneously be a lookup witness. Name it
            // once and distinguish these extra roots from actual edits.
            let before = modified.len();
            for f in together.iter().flat_map(|files| files.sources(own)).chain(witnesses) {
                if !modified.contains(f) { modified.push(f.clone()); }
            }
            // A verified literal publishes a class without touching live
            // compiler state. Refresh its source on the next normal IC run.
            if let Some(f) = local.as_ref().and_then(|l| l.deferred.as_ref()) {
                if !modified.contains(f) { modified.push(f.clone()); }
            }
            extra = modified.len() - before;
        };
        if old.is_none() { modified.clear(); removed.clear(); self.forget(&step)?; } else { include(&mut modified); }
        self.begin(&step)?;
        let mut why = reason.unwrap_or_else(|| self.why(old.as_ref(), &r)); let t = Instant::now();
        // Check exact action cache before seeding or finalizing incremental request flags.
        // `kotlin_action` only reads `plugin`, `arg`, and `plugin-option` from `q`.
        let (mut action, latest, config) = if old.is_none() { self.kotlin_action(m, &q, &c, &src, &r, emit)? } else { (None, None, String::new()) };
        // A rejected Metro trial needs the whole module. An undo may still find it.
        let whole = if fragments && metro && old.is_some() { self.kotlin_action(m, &q, &c, &src, &r, emit)?.0 } else { None };
        let seed_key = (can_seed && incremental && action.is_some()).then(|| {
            hash([s(&self.p.root), s(&self.dir), m.path.clone(), r.key.clone(), config])
        });
        fs::create_dir_all(&at).map_err(err(&at))?;
        fs::write(&busy, b"").map_err(err(&busy))?;
        let mut old = old;
        let mut seeded = false;
        // Compose reports and metrics lie outside the class folder. They are part of the result, so a restore brings
        // exactly those of this compile, and a full compile starts without those of an earlier one.
        let kept: Vec<&str> = ["kotlin", "names"].into_iter().chain(reports.then_some("compose")).chain(emit.then_some("abi.jar"))
            .chain((!self.plugin_folders(m, &folders).is_empty()).then_some(plugin_folder("kotlin"))).collect();
        if old.is_none() && reports { remove(&at.join("compose"))?; }
        let mut hit = if old.is_none() { self.recall(&step, action.as_ref(), &at, &kept)? } else { None };
        if let (None, Some(latest)) = (&hit, &latest) {
            hit = self.recall_latest(&step, latest, &r.saw, &src, &at, &kept)?;
        }
        // A result names no folder that stayed empty.
        if hit.is_some() {
            let own = self.plugin_folders(m, &folders);
            if own.is_empty() { remove(&folders)?; }
            for d in own { fs::create_dir_all(&d).map_err(err(&d))?; }
        }
        else if old.is_none() { self.new_plugin_folders(m, &folders)?; }
        if hit.is_none() {
            fill_snapshots(&mut r)?;
        }
        if hit.is_none() && old.is_none() {
            if let Some(sk) = &seed_key {
                if let Some((seed_dir, seed, tree)) = self.peek_seed("kotlin", sk) {
                    if seed.key == r.key && seed.saw == r.saw && seed.compiled == r.compiled && seed.files != r.files
                        && seed_dir.join("ic").is_dir() && seed_dir.join("kotlin").is_dir()
                    {
                        let seed_mod: Vec<String> = r.files.iter().filter(|(f, h)| seed.files.get(*f) != Some(*h)).map(|(f, _)| f.clone()).collect();
                        let seed_rem: Vec<String> = seed.files.keys().filter(|f| !r.files.contains_key(*f)).cloned().collect();
                        let total_changed = seed_mod.len() + seed_rem.len();
                        if total_changed > 0 && total_changed * 4 <= r.files.len()
                            && together.is_ok()
                            // The initial delegation scan predates the seed diff.
                            // Never restore a seed missing manually edited wrapper roots.
                            && seed_mod.iter().all(|p| !p.ends_with(".kt") || fs::read_to_string(p)
                                .is_ok_and(|s| !s.contains("by") || crate::shape::delegates(&s).is_some_and(|v| v.is_empty())))
                            && self.restore_seed(&seed_dir, &at, &["kotlin", "names", "ic"], &tree)
                        {
                            modified = seed_mod;
                            include(&mut modified);
                            removed = seed_rem;
                            why = format!("incremental Kotlin from local seed ({total_changed} changed files)");
                            old = Some(seed);
                            seeded = true;
                        }
                    }
                }
            }
        }
        let same = old.as_ref().is_some_and(|o| o.compiled == r.compiled);
        for (k, l) in [("modified", &modified), ("removed", &removed), ("snapshot", &r.compiled)] { q = q.all(k, l.iter().map(String::as_str)); }
        for f in &src { q = q.with("source", s(f)); } for j in &c.jars { q = q.with("lib", s(j)); }
        if incremental { q = q.with("ic", s(&at.join("ic"))); }
        q = q.with("out", s(&out)).with("root", s(&self.p.root)).with("module-out", s(&at)).with("names", s(&at.join("names"))).with("changes", if old.is_some() { "known" } else { "unknown" }).with("libs-same", same.to_string());
        // Only remember compilations whose inputs and outputs are fully
        // described by the request. Active user plugins and reports may touch
        // other files. A test-only plugin is absent from a production request.
        let app = m.path == self.app && m.kind == ModuleKind::AndroidApplication
            && m.features.metro.is_some() && m.kotlin.arguments.is_empty() && m.features.compiler_plugins.is_empty();
        let remember = stays && (app || kmp || (delegated_library && delegation)) && !reports;
        let mut source = None;
        let key = if remember {
            let request = crate::kotlin_history::key(&r, &q);
            // For IC the ordered snapshot paths already identify the jars.
            // A full compile still needs their bytes in the undo key.
            Some(if incremental { request } else {
                let jars = c.libs.iter().map(|f| self.content(f)).collect::<Res<Vec<_>>>()?;
                source = edited.and_then(|file| crate::kotlin_history::edit::Source::read(&file, &r, &q, &jars));
                hash(std::iter::once(request).chain(jars))
            })
        } else { None };
        // What the compiler has to say about the sources as they are now.
        let mut warnings = vec![];
        let mut kept_snapshot = None;
        let restored = if hit.is_none() && !seeded {
            if let Some(key) = key.as_ref().filter(|_| can_restore) {
                let known = self.kotlin_history.lock().unwrap().restore(&at, key)?;
                if let Some((known, snap)) = known {
                    self.notes.lock().unwrap().extend(known.iter().cloned());
                    (warnings, kept_snapshot) = (known, snap);
                    true
                } else { false }
            } else { false }
        } else { false };
        // A seed sets old and server history restores its own graph. Neither
        // exact nor lookup-assisted action hits include IC for their classes.
        if old.is_none() && !restored { remove(&at.join("ic"))?; }
        let mut cached = hit.is_some();
        let (mut snapshot, mut restored_classes) = match hit.take() {
            Some(h) => {
                warnings = h.notes;
                (h.snapshot, h.classes)
            }
            None => (None, None),
        };
        // Only the loader changes here, after every key that names the request.
        if !restored && !cached && stays && !metro && !self.kotlin_preload(m, "kotlin").is_empty() && self.warm_metro() {
            for f in self.tool("metro")? { q = q.with("compiler", s(&f)); }
        }
        let mut cache_notes = None;
        let mut edit_tools = None;
        if let Some(input) = source.as_ref().filter(|_| !restored && !cached) {
            if let Some((tools, snap)) = self.kotlin_string_edit(&at, &q, input, edit_reference.as_deref())? { (edit_tools, kept_snapshot) = (Some(tools), snap); }
        }
        let mut plain_edit = false;
        if let Some(plan) = alone.filter(|_| !incremental && !restored && !cached && edit_tools.is_none()) {
            if let Some((tools, same)) = self.plain_kmp_edit(&at, &q, &r, &plan, &c.key)? {
                edit_tools = Some(tools);
                if same { kept_snapshot = self.ver(&step).map(|v| v.snap); }
            }
            plain_edit = edit_tools.is_some();
            if plain_edit {
                why = plan.why();
                self.notes.lock().unwrap().extend(plan.warnings.iter().cloned());
                warnings = plan.warnings;
            }
        }
        let mut compile_tools = None;
        let mut package_before = None;
        let mut valid_ic = true;
        if restored {
            why = "restored previous Kotlin outputs".into();
        } else if cached {
            // We may have filled snapshots before rejecting the previous graph.
            r.compiled.clear();
            why = crate::cache::RESTORED.into();
        } else if plain_edit {
            source = None;
        } else if edit_tools.is_some() {
            // Keep pointing at the original whole compile, never this trial.
            r.gives = edit_reference.unwrap_or_default();
            why = "KMP string edit, compiled one file".into();
            source = None;
        } else {
            if old.is_none() {
                for d in ["kotlin", "names"] { remove(&at.join(d))?; }
            }
            // With this verified toolchain the bundled plugins are already
            // in the parent. Leave Metro in Kotlin's per-operation loader
            // so its dependencies stay out of the shared compiler. Keep the
            // original plugin arguments and order, including in the key above.
            match self.kotlin_plan() {
                KotlinPlan::Long if m.features.metro.is_some() && self.p.kotlin_version == "2.5.0"
                    && !self.kotlin_preload(m, "kotlin").is_empty() => separate_plugins(&mut q),
                KotlinPlan::SharedC1 | KotlinPlan::DebugTiered if self.can_share_compiler(m) => {
                    // Custom plugins normally get just the base compiler.
                    // Adjust the loader only here, after all action keys and
                    // plugin checksum checks, never for kapt or edit sessions.
                    if active_plugins(m).next().is_some() {
                        let pool = self.kotlin_compiler(self.kotlin_pool_plugins())?;
                        q.0.retain(|(key, _)| key != "compiler");
                        q = q.all("compiler", pool.list("compiler"));
                    }
                    separate_plugins(&mut q);
                }
                _ => {}
            }
            compile_tools = Some(Msg::default().all("compiler", q.list("compiler")).all("plugin", q.list("plugin")));
            // Diagnostics must not affect action, seed or exact undo keys.
            let trace = std::env::var("TANDOOR_KOTLIN_FANOUT").as_deref() == Ok("1");
            if trace { q = q.with("fanout", "true"); }
            let e = if let Some(edit) = metro_edit.filter(|_| old.is_some()) {
                // A rejected partial result can be replaced by a fresh compile.
                // Neither attempt may leave a reusable step on failure.
                self.forget(&step)?;
                let version = if emit { &abi_id } else { &step };
                self.metro_compile(&at, q, edit, &mut why, version, local).map(|(answer, checked)| {
                    snapshot = checked;
                    answer
                })
            // Partial KMP compilation can diagnose legal code, including
            // inherited overrides and constructors (KT-93225, KT-93122,
            // KT-93466). Only publish diagnostics from the whole compiler.
            } else if fragments && old.is_some() {
                self.forget(&step)?;
                let trial = if metro {
                    self.metro_fragment_compile(&at, &step, &q).map(|(answer, checked)| {
                        snapshot = Some(checked);
                        why.push_str(", verified Metro fragment");
                        answer
                    })
                } else { self.worker()?.call(q.clone()).ok() };
                match trial {
                    Some(a) if a.notes.is_empty() => Ok(a),
                    _ => if let Some(hit) = self.recall(&step, whole.as_ref(), &at, &kept)? {
                        remove(&at.join("ic"))?;
                        r.compiled.clear();
                        cached = true;
                        why = crate::cache::RESTORED.into();
                        (snapshot, restored_classes) = (hit.snapshot, hit.classes);
                        Ok(Default::default())
                    } else {
                        action = whole;
                        why.push_str(if metro { ", full compilation after Metro lookup check" }
                            else { ", full compilation after fragment diagnostics" });
                        self.retry_kotlin(&at, q)
                    }
                }
            } else if old.is_some() && incremental {
                self.call_unpublished(q.clone()).and_then(|answer| {
                    if ksp::late_delegation(&at, &answer.msg) {
                        self.forget(&step)?;
                        why.push_str(", full compilation after Kotlin delegation check");
                        return self.retry_kotlin(&at, q);
                    }
                    self.publish_warnings(&answer);
                    Ok(answer)
                })
            } else { self.call(q) };
            if e.is_err() && self.worker()?.call(Msg::step("ping")).is_ok() { remove(&busy)?; }
            let a = e.map_err(|error| self.compile_error(m, error))?;
            if trace {
                let mode = if why.contains("full compilation after fragment diagnostics") || why.contains("full compilation after Kotlin delegation check") || why.contains("full compilation after Metro lookup check") || why.contains("isolated body check declined") { "retry" }
                    else if incremental && old.is_some() { "incremental" } else { "full" };
                let report = crate::lookups::fanout(&a.msg, &r.files, &modified, extra, mode, &self.dir);
                self.fanout.lock().unwrap().insert(step.clone(), report);
            }
            // A failed diagnostic cache write must not invalidate a good build
            // or leave stale warnings eligible for IC or exact undo.
            package_before = a.msg.get("package-before").map(str::to_owned);
            if reuse_contributions { valid_ic = crate::metro::Local::save(&at, &r, &a); }
            if fragments && !a.notes.is_empty() { fixed = None; }
            if !a.notes.is_empty() { source = None; }
            if let (Some(_), Some(input), Some(session)) = (&edit_reference, &source, &key) {
                r.gives = input.save_reference(&at, session, self.threads).unwrap_or_default();
            }
            cache_notes = (!cached).then(|| a.notes.into_iter().map(|n| n.text).collect::<Vec<_>>());
            warnings = cache_notes.clone().unwrap_or_default();
        }
        self.new_names(&m.path);
        // Cleaning up may have deleted it. Nobody else can change it: its name is its digest.
        if snapshot.is_none() { snapshot = kept_snapshot.filter(|snap| Path::new(snap).is_file()); }
        if emit {
            let tools = match edit_tools.or(compile_tools) { Some(tools) => tools, None => self.kotlin_tools()? };
            self.invalidate_output(&step);
            if !(cached && abi.is_file()) { self.call(tools.clone().with("step", "abi").with("entry", s(&out)).with("out", s(&abi)))?; }
            self.look_abi(&abi_id, &abi, &out, &tools, snapshot)?;
        } else if skip_index {
            self.index(&step, &out, &Msg::default(), None, None)?;
        } else {
            let tools = match edit_tools.or(compile_tools) { Some(tools) => tools, None => self.kotlin_tools()? };
            self.index(&step, &out, &tools, snapshot, restored_classes)?;
        }
        let id = if emit { &abi_id } else { &step };
        if let Some(before) = package_before {
            if let Some(after) = self.ver(id) {
                self.package_edits.lock().unwrap().insert(id.clone(), (before, after.all));
            }
        }
        // Nobody knows what a third-party plugin writes, in its folders or into the classes.
        let foreign: Vec<&str> = reports.then_some("compose").into_iter()
            .chain(active_plugins(m).next().map(|_| ["kotlin", plugin_folder("kotlin")]).into_iter().flatten()).collect();
        let portable = |_: &&crate::cache::Action| !seeded && !(!foreign.is_empty() && self.names_this_machine(&at, &foreign));
        if let (Some(action), Some(notes)) = (action.as_ref().filter(portable), cache_notes.as_ref()) {
            // Save the original classes and their authoritative member snapshot
            // together, including when an ABI jar is published for consumers.
            let version = self.ver(if emit { &abi_id } else { &step });
            let named: Vec<PathBuf> = active_plugins(m).flat_map(|p| &p.options).flat_map(|o| named_files(o).0).collect();
            self.keep(&step, Some(action), &at, &kept, version.as_ref(),
                src.iter().chain(&c.jars).chain(&named).map(PathBuf::as_path), notes.iter().cloned());
        }
        if !cached && !restored && !seeded {
            if let (Some(base), Some(action)) = (&latest, &action) {
                self.keep_latest(&step, base, action, &r.saw);
            }
        }
        if old.is_none() && !restored && !cached && !seeded && incremental && at.join("ic").is_dir() {
            if let Some(sk) = &seed_key {
                self.save_seed("kotlin", sk, &at, &["kotlin", "names", "ic"], &r);
            }
        }
        remove(&busy)?;
        // A verified edit is complete enough for exact undo. Only the whole
        // compiler can provide a reference for a new string edit.
        if let Some(key) = key.filter(|_| valid_ic && !restored && !cached && (!kmp || old.is_none()) && (!fragments || fixed.is_some())) {
            let snap = self.ver(id).map(|v| v.snap);
            let mut history = self.kotlin_history.lock().unwrap();
            history.remember(&at, key.clone(), incremental, source, warnings.clone());
            if let Some(snap) = snap { history.snapshot(&key, snap); }
        }
        // Action-cache hits do not carry the IC state for these classes.
        if let Some(mut inputs) = metro_inputs.filter(|_| valid_ic && !cached) {
            if let Some(cache) = self.kotlin_ic_digest(&at) { inputs.push(cache); r.gives = inputs; }
        }
        if let Some((sources, _)) = fixed.filter(|_| !cached) {
            if let Some(cache) = self.kotlin_ic_digest(&at) { r.gives = vec![sources, cache]; }
        }
        if plain_kmp { self.plain_kmp_done(&at, &mut r, warnings); }
        self.done(&step, r); self.worked(&step, t, why); Ok(())
    }
    /// What a complete Kotlin compile depends on, or `None` if it may read or write something that is not listed here.
    /// Then the same without what the other modules look like, and last only the compiler and its options.
    fn kotlin_action(&self, m: &Module, q: &Msg, c: &Path_, src: &[PathBuf], r: &Rec, emit: bool) -> Res<(Option<crate::cache::Action>, Option<crate::cache::Key>, String)> {
        // A third-party plugin may write and read what it likes, unless its declaration says where it writes.
        let mut custom = vec![];
        for p in active_plugins(m) {
            if p.outputs.is_none() { return Ok((None, None, String::new())); }
            custom.push(p.id.clone());
            custom.push(match &p.dep { Some(d) => self.tool_sum(&crate::lock::compiler_plugin(d)), None => self.lock.list(&crate::lock::local_plugin(m, &p.id)).concat() });
            for option in &p.options {
                let (files, all) = named_files(option);
                if !all { return Ok((None, None, String::new())); }
                for f in files { custom.push(self.content(&f)?); }
            }
            custom.push(String::new());
        }
        if !m.kotlin.arguments.iter().all(|a| harmless(a)) { return Ok((None, None, String::new())); }
        let mut stability = vec![];
        for f in m.features.compose.iter().flat_map(|c| &c.stability_files) { stability.push(self.content(&self.p.root.join(f))?); }
        let Some(mut k) = self.jvm_action("kotlin") else { return Ok((None, None, String::new())) };
        k.add("tools", ["kotlin", "compose", "serialization", "parcelize", "metro"].map(|t| self.tool_sum(t)));
        // The place of a plugin says nothing, and the checksums above stand for its content.
        k.add("plugins", q.list("plugin").map(|p| p.rsplit('/').next().unwrap()));
        k.add("stability", stability);
        if !custom.is_empty() { k.add("custom-plugins", custom); }
        // Its result has the jar for the modules above, too, so that a restore needs no JVM to make it.
        if emit { k.add("abi", [self.tool_sum("worker")]); }
        for part in ["arg", "plugin-option"] {
            let Some(l) = q.list(part).map(|a| self.portable(a)).collect::<Option<Vec<_>>>() else { return Ok((None, None, String::new())) };
            k.add(part, l);
        }
        let config = k.clone().done().key;
        if r.saw.iter().any(|(_, v)| v.snap.is_empty()) { return Ok((None, None, config)); }
        // Keep every input, including module order, in the prefix. A hint supplies
        // only the old snapshot names, never the key of a different compilation.
        let Some(base) = self.sources_and_libraries(k, c, src, r, |_| String::new()) else { return Ok((None, None, config)) };
        let action = base.clone().with_snapshots(r.saw.iter().map(|(_, v)| v.snap.rsplit('/').next().unwrap()));
        // A third-party plugin may inspect classes without recording a lookup.
        // Check the requested variant too, including for its JVM dependencies.
        let reuse = !r.saw.is_empty() && active_plugins(m).next().is_none()
            && self.v.build_type == "debug"
            && self.p.module(&self.app).is_some_and(|app| self.debuggable(app) && self.minified(app) == Ok(false))
            && (m.android.is_none() || self.debuggable(m) && self.variant(m).build_type == "debug");
        Ok((Some(action), reuse.then_some(base), config))
    }
    fn javac_action(&self, args: &[String], c: &Path_, src: &[PathBuf], r: &Rec) -> Option<crate::cache::Action> {
        if r.saw.iter().any(|(_, v)| v.classes.is_empty()) { return None; }
        let mut k = self.jvm_action("javac")?;
        // The classpath snapshot bundled with javac output is Kotlin's.
        k.add("tools", ["kotlin", "compose", "serialization", "parcelize", "metro"].map(|t| self.tool_sum(t)));
        k.add("arg", args.iter().map(|a| self.portable(a)).collect::<Option<Vec<_>>>()?);
        self.sources_and_libraries(k, c, src, r, |v| v.classes.clone()).map(crate::cache::Key::done)
    }
    /// `sees`: what of a class folder the compiler can see. It is the same test that decides whether a step has to run at all.
    fn sources_and_libraries(&self, mut k: crate::cache::Key, c: &Path_, src: &[PathBuf], r: &Rec, sees: impl Fn(&Ver) -> String) -> Option<crate::cache::Key> {
        k.add("libraries", [&c.key]);
        // The key above goes by the name of this one, because a project has only one version of it.
        for f in c.libs.iter().filter(|f| f.ends_with("core-lambda-stubs.jar")) { k.add("stubs", [self.content(f).ok()?]); }
        k.add("modules", r.saw.iter().flat_map(|(id, v)| [id.clone(), sees(v)]));
        let paths: Vec<String> = src.iter().map(|p| s(p)).collect();
        self.add_files(&mut k, "sources", paths.iter().map(|p| (p.as_str(), r.files[p].as_str())))?;
        Some(k)
    }
    fn at_of(&self, id: &str) -> PathBuf { let (m, p) = id.split_once(' ').unwrap(); self.at(m).join(p) }

    pub fn javac(&self, m: &Module) -> Res {
        let step = format!("{} javac", m.path); let at = self.at(&m.path); let out = at.join("javac"); let apt_gen = at.join("apt-generated"); let is_java = |f: &PathBuf| f.extension().is_some_and(|e| e == "java");
        let binding_kapt = self.has_kapt(m) && self.data_binding(m).is_some();
        let binding = if binding_kapt {
            databinding::Processing { gone: self.hides_binding(m) && !at.join("binding-classes").is_dir(), ..Default::default() }
        } else { self.binding_processor(m)? };
        let hand: Vec<PathBuf> = self.written(m).into_iter().filter(is_java).collect(); let mut src = hand.clone(); for d in [at.join("generated"), at.join("ksp"), at.join("kapt/java"), at.join("kapt/kotlin")] { src.extend(list(&d, &|n| n.ends_with(".java"))); }
        if src.is_empty() {
            if apt_gen.exists() { remove(&apt_gen)?; }
            if self.ver(&step).is_some() { remove(&out)?; self.look(&step, &out, &Msg::default())?; self.forget(&step)?; }
            return Ok(());
        }
        let mut c = self.compiler_class_path(m)?; let id = format!("{} kotlin", m.path); if let Some(v) = self.ver(&id) { c.jars.push(at.join("kotlin")); c.saw.push((id, v)); }
        self.kapt_classes(m, &mut c);
        let (apt, apt_sums) = self.apt_processors(m)?;
        let mut a = self.java_args(m);
        if !apt.is_empty() {
            for (k, v) in &m.processor_options {
                a.push(if v.is_empty() { format!("-A{k}") } else { format!("-A{k}={v}") });
            }
        }
        a.extend(binding.args); let mut r = Rec { key: hash(a.iter().cloned().chain(apt_sums).chain(binding.key).chain([c.key.clone()])), files: self.hashed(&src, |f| self.content(f))?, saw: c.saw.clone(), ..Default::default() };
        let mut reason = None;
        let last = self.rec(&step); if let Some(old) = last.clone().filter(|o| o.key == r.key && o.files == r.files && out.is_dir() && !binding.gone && (apt.is_empty() || apt_gen.is_dir())) {
            if old.saw == r.saw {
                if !self.skip_incremental_index() {
                    let bc = format!("{} binding-classes", m.path);
                    let need_self = self.ver(&step).is_none_or(|v| v.snap.is_empty() || v.classes.is_empty());
                    let need_bc = self.ver(&bc).is_some_and(|v| v.snap.is_empty() || v.classes.is_empty());
                    if need_self || need_bc {
                        let tools = self.kotlin_tools()?;
                        if need_self { self.index(&step, &out, &tools, None, None)?; }
                        if need_bc { self.look(&bc, &at.join("binding-classes"), &tools)?; }
                    }
                }
                return Ok(());
            }
            if apt.is_empty() && old.saw.iter().chain(&r.saw).all(|(_, v)| !v.classes.is_empty()) && self.ver(&step).is_none_or(|v| !v.classes.is_empty()) {
                let cs = self.changed_classes(&old.saw, &r.saw)?; let mut go = !hand.is_empty() && !cs.is_empty();
                if !go && !cs.is_empty() { let (seen, own) = (r.saw.iter().map(|x| self.classes(&x.1)).collect::<Res<Vec<_>>>()?, self.own(m, &["javac"])?); let walk = reach::Classes::new(seen.iter().chain(&own).flat_map(|c| c.iter().map(|(n, c)| (n.as_str(), c.declared.as_slice())))); go = walk.reach(own.iter().flat_map(|c| c.values()).flat_map(|c| &c.mentioned).map(String::as_str), &cs); }
                if !go {
                    let why = if cs.is_empty() { "no dependency class ABI changed" } else { "no changed class was reachable from the compiled Java sources" };
                    self.skipped.lock().unwrap().insert(step.clone(), why.into());
                    r.gives = old.gives; self.done(&step, r); return Ok(());
                }
                reason = Some(format!("{}, {} changed class signatures", self.why(Some(&old), &r), cs.len()));
            }
        }
        let mut why = reason.unwrap_or_else(|| self.why(last.as_ref().filter(|o| o.key == r.key), &r)); let t = Instant::now(); self.forget(&step)?; remove(&out)?; remove(&apt_gen)?;
        remove(&at.join("binding-classes"))?;
        if !binding_kapt { self.before_binding(m)?; }
        // An annotation processor may read anything.
        let action = if apt.is_empty() && self.data_binding(m).is_none() { self.javac_action(&a, &c, &src, &r) } else { None };
        let mut q = Msg::step("javac").all("arg", a.iter().map(String::as_str)).with("out", s(&out));
        if !apt.is_empty() {
            q = q.with("gen", s(&apt_gen));
            for f in &apt { q = q.with("processor", s(f)); }
        }
        for f in &src { q = q.with("source", s(f)); } for j in &c.jars { q = q.with("lib", s(j)); }
        let (snapshot, restored_classes, notes) = if let Some(hit) = self.recall(&step, action.as_ref(), &at, &["javac"])? {
            why = crate::cache::RESTORED.into();
            (hit.snapshot, hit.classes, None)
        } else {
            let done = self.call(q).map_err(|error| self.compile_error(m, error))?;
            (None, None, Some(done.notes))
        };
        self.hide_binding(m, &out)?;
        let tools = if self.skip_incremental_index() { Msg::default() } else { self.kotlin_tools()? };
        let version = self.index(&step, &out, &tools, snapshot, restored_classes)?;
        if let Some(notes) = notes {
            self.keep(&step, action.as_ref(), &at, &["javac"], version.as_ref(),
                src.iter().chain(&c.jars).map(PathBuf::as_path), notes.into_iter().map(|n| n.text));
        }
        self.look(&format!("{} binding-classes", m.path), &at.join("binding-classes"), &tools)?;
        self.done(&step, r); self.worked(&step, t, why); Ok(())
    }

    /// The component of an application: Hilt collects its marker classes from everywhere, and Dagger writes the code that puts everything together.
    pub fn hilt(&self, m: &Module) -> Res {
        let step = format!("{} hilt", m.path); let at = self.at(&m.path); let (out, src) = (at.join("hilt"), at.join("hilt-source")); let mut c = self.class_path(m, "runtime")?;
        for part in ["kotlin", "javac"] { let id = format!("{} {part}", m.path); if let Some(v) = self.ver(&id) { c.jars.push(at.join(part)); c.saw.push((id, v)); } }
        let mut a = self.java_args(m); if !a.contains(&"-parameters".to_string()) { a.push("-parameters".into()); } a.extend(hilt_options(m).filter(|o| !o.0.ends_with("projectType")).map(|(k, v)| format!("-A{k}={v}")));
        // Most modules have tests that never ask Hilt for a component.
        let has_hilt_root = |part: &str| -> Res<bool> {
            let Some(v) = self.ver(&format!("{} {part}", m.path)) else { return Ok(false) };
            if !v.classes.is_empty() {
                return Ok(self.classes(&v)?.keys().any(|n| n.starts_with(HILT[1])));
            }
            Ok(!list(&at.join(part).join(HILT[1]), &|n| n.ends_with(".class")).is_empty())
        };
        if m.tests.is_some() && !has_hilt_root("kotlin")? && !has_hilt_root("javac")? { if out.exists() { self.forget(&step)?; for d in [&out, &src, &at.join("hilt-generated")] { remove(d)?; } } return Ok(()); }
        // The component of the application is on the class path of its tests, and tells Hilt that it is done.
        if let Some(d) = m.tests.as_ref().map(|t| self.at(t).join("hilt")).filter(|d| d.is_dir()) { c.key = hash(self.hashes.tree(&d)?.iter().map(|f| f.1.to_hex().to_string()).chain([c.key.clone()])); c.jars.push(d); }
        let (processors, sums) = self.processors(m)?; let mark = hash(&sums); let key = hash(a.iter().cloned().chain(sums.iter().cloned()).chain([c.key.clone(), self.tool_sum("hilt")])); let r = Rec { key, saw: c.saw.clone(), ..Default::default() };
        let last = self.rec(&step); if let Some(old) = last.clone().filter(|o| o.key == r.key && out.is_dir()) {
            if old.saw == r.saw { return Ok(()); }
            let indexed = old.saw.iter().chain(&r.saw).all(|(_, v)| !v.classes.is_empty())
                && ["kotlin", "javac"].iter().filter_map(|p| self.ver(&format!("{} {p}", m.path))).all(|v| !v.classes.is_empty());
            if indexed {
                let cs = self.changed_classes(&old.saw, &r.saw)?; let mark = |c: &str| HILT.iter().any(|h| c.starts_with(h)); let mut go = cs.iter().any(|c| mark(c));
                if !go && !cs.is_empty() {
                    let all: Vec<_> = r.saw.iter().map(|x| self.classes(&x.1)).collect::<Res<_>>()?; let own = self.own(m, &["kotlin", "javac"])?; let walk = reach::Classes::new(all.iter().flat_map(|c| c.iter().map(|(n, c)| (n.as_str(), c.declared.as_slice()))));
                    go = walk.reach(all.iter().flat_map(|c| c.iter()).filter(|c| mark(c.0)).flat_map(|c| &c.1.mentioned).chain(own.iter().flat_map(|c| c.keys())).map(String::as_str), &cs);
                }
                if !go { self.done(&step, r); return Ok(()); }
            }
        }
        let why = self.why(last.as_ref().filter(|o| o.key == r.key), &r); let t = Instant::now(); self.forget(&step)?;
        let hilt_outs = ["hilt", "hilt-source", "hilt-generated"];
        let action = if !self.libs("processors", m).iter().any(|n| n.starts_with(':')) {
            (|| -> Option<crate::cache::Action> {
                let mut ak = self.jvm_action("hilt")?;
                ak.add("tool", [self.tool_sum("hilt"), self.tool_sum("worker")]);
                ak.add("processors", sums.iter().map(String::as_str));
                let pargs: Vec<String> = a.iter().map(|x| self.portable(x)).collect::<Option<_>>()?;
                ak.add("args", pargs);
                ak.add("libraries", [&c.key]);
                for f in c.libs.iter().filter(|f| f.ends_with("core-lambda-stubs.jar")) { ak.add("stubs", [self.content(f).ok()?]); }
                // Key on exact bytes of Hilt marker classes plus declaration-only class shapes
                // (excluding `mentioned`, which contains method-body string literals).
                let mut mod_sigs = vec![];
                let mut marker_bytes = vec![];
                for (id, v) in &r.saw {
                    mod_sigs.push(id.clone());
                    let dir = self.at_of(id);
                    let classes = self.classes(v).ok()?;
                    for (cname, cls) in classes.iter() {
                        if HILT.iter().any(|h| cname.starts_with(h)) {
                            let file = dir.join(format!("{cname}.class"));
                            marker_bytes.push(format!("{id}:{cname}"));
                            marker_bytes.push(self.hashes.of(&file).ok()?.to_hex().to_string());
                        }
                        mod_sigs.push(format!("{cname}\t{}\t{}\t{}", cls.shape, cls.declared.join(","), cls.supers.join(",")));
                    }
                }
                ak.add("markers", marker_bytes);
                ak.add("shapes", mod_sigs);
                Some(ak.done())
            })()
        } else { None };
        if self.recall(&step, action.as_ref(), &at, &hilt_outs)?.is_some() && out.is_dir() {
            self.done(&step, r);
            self.worked(&step, t, crate::cache::RESTORED);
            return Ok(());
        }
        remove(&out)?; remove(&src)?; let mut q = Msg::step("hilt-aggregate").with("out", s(&src)); for f in self.tool("hilt")? { q = q.with("tool", s(&f)); } for j in c.jars.iter().filter(|j| !self.is_boot(j)) { q = q.with("in", s(j)); } let agg = self.call(q)?;
        let mut q = Msg::step("javac").all("arg", a.iter().map(String::as_str)).with("out", s(&out)).with("gen", s(&at.join("hilt-generated"))); remove(&at.join("hilt-generated"))?;
        for f in list(&src, &|n| n.ends_with(".java")) { q = q.with("source", s(&f)); } for j in &c.jars { q = q.with("lib", s(j)); } for f in &processors { q = q.with("processor", s(f)); } q = q.with("processor-mark", &mark);
        let done = self.call(q)?;
        let notes = agg.notes.into_iter().chain(done.notes).map(|n| n.text);
        self.keep(&step, action.as_ref(), &at, &hilt_outs, None, c.jars.iter().map(PathBuf::as_path), notes);
        self.done(&step, r); self.worked(&step, t, why); Ok(())
    }
    fn is_boot(&self, j: &Path) -> bool { j.file_name().is_some_and(|n| n == "android.jar" || n == "core-lambda-stubs.jar") }
    /// Class folders that go into the application for a module.
    pub fn class_folders(&self, m: &Module) -> Vec<PathBuf> { let at = self.at(&m.path); let mut v = vec!["kotlin", "javac", "kapt/classes"]; if (matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest) || m.tests.is_some()) && m.features.hilt.is_some() { v.push("hilt"); } v.iter().map(|p| at.join(p)).chain(self.step_dirs(m, "classes")).filter(|d| d.is_dir()).collect() }
}

fn verified_child(kotlin: &str, id: &str, sums: &[String]) -> bool {
    // Compose Stability Analyzer 0.15.0 includes its own Kotlin libraries.
    // Keep it in the per-compilation loader, never on the shared class path.
    kotlin == "2.5.0" && id == "com.skydoves.compose.stability.compiler"
        && sums == ["c522f110bb8e9d87a19cfa38a4acc7a3920f40bfad6158abf20ee46f9f7aa460"]
}

#[test]
fn changed_or_additional_plugin_bytes_stay_isolated() {
    let id = "com.skydoves.compose.stability.compiler";
    let jar = "c522f110bb8e9d87a19cfa38a4acc7a3920f40bfad6158abf20ee46f9f7aa460".to_owned();
    assert!(verified_child("2.5.0", id, std::slice::from_ref(&jar)));
    assert!(!verified_child("2.4.21", id, std::slice::from_ref(&jar)));
    assert!(!verified_child("2.5.0", "other", std::slice::from_ref(&jar)));
    assert!(!verified_child("2.5.0", id, &["changed".into()]));
    assert!(!verified_child("2.5.0", id, &[jar, "extra".into()]));
}

fn separate_plugins(q: &mut Msg) {
    for (kind, _) in &mut q.0 {
        if kind == "plugin" { *kind = "child-plugin".into(); }
    }
}

#[test]
fn child_loader_keeps_arguments_in_order_and_plugins_out_of_the_compiler() {
    let mut q = Msg::step("kotlin").with("compiler", "compiler.jar").with("compiler", "compose.jar")
        .with("plugin", "compose.jar").with("plugin", "metro.jar").with("plugin-option", "metro:key=value");
    separate_plugins(&mut q);
    assert!(q.list("compiler").eq(["compiler.jar", "compose.jar"]));
    assert!(q.list("child-plugin").eq(["compose.jar", "metro.jar"]));
    assert_eq!(q.get("plugin"), None);
    assert_eq!(q.get("plugin-option"), Some("metro:key=value"));
}

/// The common Kotlin roots occur together after all Java roots. Remember
/// that slice so -Xcommon-sources needs no second directory walk. Matching
/// paths by prefix would count files twice when custom roots overlap.
fn collect_sources(java: Vec<PathBuf>, common: Vec<PathBuf>, rest: Vec<PathBuf>) -> (Vec<PathBuf>, std::ops::Range<usize>) {
    let mut files = vec![];
    let mut append = |dirs: Vec<PathBuf>| {
        for d in dirs { files.extend(list(&d, &|n| n.ends_with(".kt") || n.ends_with(".java"))); }
        files.len()
    };
    let range = append(java)..append(common);
    append(rest);
    (files, range)
}

fn common_sources(files: &[PathBuf]) -> Option<String> {
    let mut paths = files.iter().filter(|p| p.extension().is_some_and(|e| e == "kt"));
    let mut arg = format!("-Xcommon-sources={}", paths.next()?.display());
    for p in paths { arg.push(','); arg.push_str(&p.to_string_lossy()); }
    Some(arg)
}

#[test]
fn common_kotlin_files_keep_source_root_order_even_with_overlapping_roots() {
    let dir = std::env::temp_dir().join(crate::files::unique());
    for path in ["java/J.kt", "res/Z.kt", "common/A.kt", "common/B.java", "common/inner/C.kt"] {
        put(&dir.join(path), b"source").unwrap();
    }
    let (files, range) = collect_sources(vec![dir.join("java")], vec![dir.join("res"), dir.join("common")], vec![dir.join("common/inner")]);
    assert_eq!(files, ["java/J.kt", "res/Z.kt", "common/A.kt", "common/B.java", "common/inner/C.kt", "common/inner/C.kt"].map(|p| dir.join(p)));
    assert_eq!(common_sources(&files[range]), Some(format!("-Xcommon-sources={0}/res/Z.kt,{0}/common/A.kt,{0}/common/inner/C.kt", dir.display())));
    assert_eq!(common_sources(&[dir.join("common/B.java")]), None);
    remove(&dir).unwrap();
}

// A fresh workspace must not mix plugin-generated classes from a seed
// with a partial compile. The Compose + Metro Android comparison produced
// different bytes for an edited activity's inner class. Keep exact action
// hits eligible, and check the actual request so built-in plugins count too.
fn seed_compatible(request: &Msg) -> bool {
    request.get("plugin").is_none() && request.get("plugin-option").is_none()
}

#[test]
fn kotlin_seeds_require_a_plugin_free_request() {
    let plain = Msg::step("kotlin").with("compiler", "compiler.jar").with("arg", "-progressive");
    assert!(seed_compatible(&plain));
    assert!(!seed_compatible(&plain.clone().with("plugin", "compose.jar")));
    assert!(!seed_compatible(&plain.clone().with("plugin-option", "example:key=value")));
    assert!(!seed_compatible(&plain.with("plugin", "compose.jar").with("plugin", "metro.jar")));
}

/// Whether a Kotlin version string is at least `major.minor`.
pub(crate) fn kotlin_at_least(version: &str, major: u32, minor: u32) -> bool {
    let mut parts = version.split(['.', '-']);
    let Some(a) = parts.next().and_then(|p| p.parse::<u32>().ok()) else { return false };
    let Some(b) = parts.next().and_then(|p| p.parse::<u32>().ok()) else { return false };
    (a, b) >= (major, minor)
}

/// Whether an argument from a build file only changes what the compiler does with what it was given. Some write a report or read a file.
fn harmless(arg: &str) -> bool {
    if arg == "-progressive" { return true; }
    if let Some(order) = arg.strip_prefix("-Xcompiler-plugin-order=") {
        return !order.is_empty() && order.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-,>".contains(&b));
    }
    let t = arg.to_ascii_lowercase();
    t.starts_with("-x") && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=+.:,*".contains(&b))
        && !["dump", "report", "profile", "plugin", "path", "file", "dir", "root", "output", "script"].iter().any(|w| t.contains(w))
}

#[test]
fn harmless_allows_plugin_order_and_progressive_but_rejects_paths() {
    assert!(harmless("-progressive"));
    assert!(harmless("-Xcompiler-plugin-order=org.jetbrains.kotlinx.serialization>androidx.compose.compiler.plugins.kotlin"));
    assert!(harmless("-Xno-param-assertions"));
    assert!(!harmless("-Xcompiler-plugin-order="));
    assert!(!harmless("-Xcompiler-plugin-order=a/b"));
    assert!(!harmless("-Xplugin=/tmp/p.jar"));
    assert!(!harmless("-Xdump-perf=perf.txt"));
}

/// A class path in order.
pub struct Path_ { pub jars: Vec<PathBuf>, /// Those from outside.
    pub libs: Vec<PathBuf>, /// The parts of other modules, with the version at hand.
    pub saw: Vec<(String, Ver)>, /// Stands for everything but the content of the modules.
    pub key: String }

/// Dagger's settings that the Hilt plugin makes.
fn hilt_options(m: &Module) -> impl Iterator<Item = (&'static str, &'static str)> {
    let app = matches!(m.kind, ModuleKind::AndroidApplication | ModuleKind::AndroidTest);
    [("dagger.fastInit", "enabled"), ("dagger.hilt.android.internal.disableAndroidSuperclassValidation", "true"), ("dagger.hilt.android.internal.projectType", if app { "APP" } else { "LIBRARY" }), ("dagger.hilt.internal.useAggregatingRootProcessor", "false")].into_iter()
}
/// `demo` and `debug` to `demoDebug`.
fn joined<'a>(parts: impl IntoIterator<Item = &'a String>) -> String { parts.into_iter().fold(String::new(), |n, p| if n.is_empty() { p.clone() } else { n + &upper(p) }) }
/// The name Kotlin puts into its class files: that of the folder, as in Gradle.
pub fn name(m: &Module) -> String {
    let n = |p: &str| m.kotlin.module_name.clone().unwrap_or_else(|| m.kotlin.kmp.as_ref().map_or(p, |k| k.project.as_str()).rsplit(':').next().unwrap_or(p).to_string());
    if let Some(t) = &m.tests { if m.android.is_some() { n(t) } else { format!("{}_test", n(t)) } }
    else if let Some(t) = &m.fixtures_of { if m.android.is_some() { n(t) } else { format!("{}_testFixtures", n(t)) } }
    else { n(&m.path) }
}
/// The third-party compiler plugins that run when this module compiles.
fn active_plugins(m: &Module) -> impl Iterator<Item = &tandoor_xdl::project::CompilerPlugin> { m.features.compiler_plugins.iter().filter(|p| !p.tests_only || m.tests.is_some()) }
/// Where a step's third-party plugins write, below the module's folder. Stubs for kapt are another compilation.
fn plugin_folder(step: &str) -> &'static str { if step == "kotlin" { "plugins" } else { "plugins-kapt" } }
/// The files that an option of a compiler plugin names, alone or in a list, as the plugin would find them from the folder that Tandoor runs
/// in. False: it may also name something else that the plugin could read, such as a folder or a file that is not there.
fn named_files(option: &str) -> (Vec<PathBuf>, bool) {
    let value = option.split_once('=').map_or(option, |x| x.1);
    let (mut files, mut all) = (vec![], true);
    for part in std::iter::once(value).chain(value.split([',', ';', ':', '|', '=']).filter(|p| *p != value)).filter(|p| !p.is_empty()) {
        match fs::metadata(part) {
            Ok(m) if m.is_file() => files.push(PathBuf::from(part)),
            Ok(_) => all = false,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => all = false,
            // A list as a whole is no path. Its parts are looked at by themselves.
            Err(_) => all &= !part.contains(['/', '\\', '~']) || part == value && value.contains([',', ';', ':', '|', '=']),
        }
    }
    (files, all)
}
#[test]
fn files_in_the_options_of_plugins() {
    let d = std::env::temp_dir().join(format!("tandoor-options-{}", crate::files::unique()));
    let (a, b) = (d.join("a.conf"), d.join("b"));
    for f in [&a, &b] { crate::files::write(f, b"x").unwrap(); }
    let (dir, x, y) = (s(&d), s(&a), s(&b));
    for plain in ["annotation=sample.Open", "enabled=true", "mode=a=b", "empty=", "list=One,Two"] { assert_eq!(named_files(plain), (vec![], true), "{plain}"); }
    assert_eq!(named_files(&format!("conf={x}")), (vec![a.clone()], true));
    for sep in [',', ';', ':'] { assert_eq!(named_files(&format!("conf={x}{sep}{y}")), (vec![a.clone(), b.clone()], true)); }
    assert_eq!(named_files(&format!("conf=main={x}")), (vec![a.clone()], true));
    for other in [dir.clone(), format!("{dir}/gone"), format!("{x},{dir}/gone"), "~/x".into(), "some/where".into(), ".".into(), "https://example.com/x".into()] {
        assert!(!named_files(&format!("conf={other}")).1, "{other}");
    }
    remove(&d).unwrap();
}

#[test]
fn unindexed_dependency_versions_disable_action_cache_keys() {
    let root = std::env::temp_dir().join(format!("tandoor-unindexed-action-{}", crate::files::unique()));
    let out = root.join("out");
    crate::files::write(&root.join("tandoor.xdl"), b"project { name \"demo\", tools { kotlin \"2.5.0\" } }\n").unwrap();
    crate::files::write(&root.join("lib/tandoor.xdl"), b"jvmLibrary {}\n").unwrap();
    crate::files::write(&root.join("lib/src/main/kotlin/A.kt"), b"fun a() = 1\n").unwrap();
    let p = tandoor_xdl::load(&root, &[]).unwrap();
    let m = p.module(":lib").unwrap().clone();
    let v = m.variants().remove(0);
    let store = std::sync::Arc::new(crate::files::Store::open());
    let e = Engine::open_in(p, crate::lock::Lock::default(), v, ":lib", store, out).unwrap();
    let c = Path_ { jars: vec![], libs: vec![], saw: vec![], key: "k".into() };
    let src = vec![root.join("lib/src/main/kotlin/A.kt")];
    let mut files = BTreeMap::new();
    files.insert(s(&src[0]), "deadbeef".into());
    let unindexed = Ver { all: "abc".into(), snap: String::new(), classes: String::new() };
    let r = Rec { key: "k".into(), files, saw: vec![(":dep kotlin".into(), unindexed)], ..Default::default() };
    let (action, base, _) = e.kotlin_action(&m, &Msg::default(), &c, &src, &r, false).unwrap();
    assert!(action.is_none() && base.is_none());
    assert!(e.javac_action(&[], &c, &src, &r).is_none());
    remove(&root).unwrap();
}
/// The Compose compiler also writes to the folder that such an option names.
fn writes_reports(option: &str) -> bool { option.contains(":reportsDestination=") || option.contains(":metricsDestination=") }
fn jvm(m: &Module) -> String { if m.java <= 8 { format!("1.{}", m.java) } else { m.java.to_string() } }
fn java_args(m: &Module) -> Vec<String> {
    let v = m.java.to_string(); let mut a: Vec<String> = ["-source", &v, "-target", &v, "-encoding", "UTF-8", "-g", "-nowarn"].iter().map(|x| x.to_string()).collect();
    if m.android.is_some() { a.push("-XDstringConcat=inline".into()); } a
}
/// Compare exactly the Java expression that generation will use. Git values
/// are read again on each build, even if no source file changed.
pub fn constant(p: &Project, m: &Module, v: &Variant, field: &Constant) -> Res<String> {
    match &field.value {
        ConstantValue::Java(j) => Ok(j.clone()),
        ConstantValue::Plain(g) => {
            let t = p.outside.text(g)?;
            Ok(if field.java_type == "String" { java_text(&t) } else { t })
        }
        ConstantValue::AssetNames(name) => {
            let rule = m.android.as_ref().and_then(|a| a.generated_assets_for(v).get(name.as_str()).copied())
                .filter(|r| r.source_dir.is_some() || r.from_property.is_some())
                .ok_or_else(|| format!("{}: assetNames '{name}' needs a generatedAssets rule with sourceDir or fromProperty", m.path))?;
            let files = crate::package::asset_sources(p, m, rule)?;
            let names = files.iter().map(|f| f.file_name().and_then(|s| s.to_str())
                .ok_or("invalid generated asset filename")).collect::<Result<Vec<_>, _>>()?;
            Ok(java_text(&names.join(",")))
        }
        ConstantValue::Git(git) => {
            let mut command = std::process::Command::new("git");
            command.current_dir(&p.root).arg("rev-parse");
            match git {
                GitField::Branch => { command.arg("--abbrev-ref"); }
                GitField::Revision(Some(n)) => { command.arg(format!("--short={n}")); }
                GitField::Revision(None) => {}
            }
            let failed = || format!("cannot read Git HEAD for BuildConfig field {}", field.name);
            let output = command.arg("HEAD").output().map_err(|_| failed())?;
            let value = std::str::from_utf8(&output.stdout).map_err(|_| failed())?.trim();
            if !output.status.success() || !output.stderr.is_empty() || value.is_empty() || value.contains(['\r', '\n']) {
                return Err(failed());
            }
            Ok(java_text(value))
        }
    }
}

/// A text as Java writes it.
pub fn java_text(t: &str) -> String { let mut o = String::from('"'); for c in t.chars() { match c { '"' => o.push_str("\\\""), '\\' => o.push_str("\\\\"), '\n' => o.push_str("\\n"), '\r' => o.push_str("\\r"), '\t' => o.push_str("\\t"), c => o.push(c) } } o.push('"'); o }

/// What the layouts of a module take from the modules and libraries it is compiled against.
struct Near<'a> { e: &'a Engine, m: &'a Module, near: &'a [&'a String], layouts: &'a databinding::Log }
impl viewbinding::Others for Near<'_> {
    fn layout(&self, name: &str) -> tandoor_android::Result<Option<String>> { Ok(self.layouts.get(name).and_then(|c| c["qualified_name"].as_str()).map(String::from)) }
    fn id(&self, name: &str) -> tandoor_android::Result<Option<String>> {
        let no = tandoor_android::Error::new; let has = |t: &Table| t.values.get(&tandoor_android::symbols::Type::Id).is_some_and(|v| v.contains_key(name)); if has(&*self.e.table(self.m).map_err(no)?) { return Ok(None); }
        for n in self.near {
            if n.starts_with(':') { let m = self.e.module(n).map_err(no)?; if let Some(a) = &m.android { if has(&*self.e.table(m).map_err(no)?) { return Ok(Some(a.namespace.clone())); } } }
            else if let Some(a) = &self.e.library(n).map_err(no)?.1 { if let Some(r) = &a.r_txt { if has(&Table::read_names(r)?) { return Ok(Some(a.package.clone())); } } }
        }
        Ok(None)
    }
}
