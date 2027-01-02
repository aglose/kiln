//! What an application for users needs beyond a debug build: R8, small resources, the profile for Android's compiler, and few dex files.
use crate::{cache::{Action, Key}, engine::{android, hash, s, Engine, Res}, files::{err, list, put, remove}, worker::Msg};
use tandoor_android::{javares, zip::{stored, Archive}};
use tandoor_xdl::project::{KeepRules, Module};
use std::{cmp::Ordering, fs, path::{Path, PathBuf}};

/// Estimate R8's work from uncompressed program class bytes, excluding the
/// boot class path. Unknown inputs retain the usual tiered compiler. Only
/// directory metadata and ZIP central directories are needed.
pub(crate) fn small_program(request: &Msg, limit: u64) -> Option<bool> {
    if ["res", "split", "hilt", "perf", "jacoco"].iter().any(|k| request.get(k).is_some()) { return None; }
    let mut bytes = 0u64;
    for jar in request.list("lib") {
        for entry in Archive::open(Path::new(jar)).ok()?.entries {
            if entry.name.ends_with(".class") {
                bytes = bytes.saturating_add(entry.size);
                if bytes > limit { return Some(false); }
            }
        }
    }
    let mut dirs: Vec<_> = request.list("app").chain(request.list("in")).map(PathBuf::from).collect();
    while let Some(dir) = dirs.pop() {
        for file in fs::read_dir(dir).ok()? {
            let file = file.ok()?;
            let kind = file.file_type().ok()?;
            if kind.is_dir() {
                dirs.push(file.path());
            } else if !kind.is_file() {
                return None;
            } else if file.path().extension().is_some_and(|e| e == "class") {
                bytes = bytes.saturating_add(file.metadata().ok()?.len());
                if bytes > limit { return Some(false); }
            }
        }
    }
    Some(bytes > 0)
}

/// Rules with the name under which people know them.
type Named = (String, String);

impl Engine {
    fn switch(&self, app: &Module, of: impl Fn(&tandoor_xdl::project::BuildType) -> Option<&tandoor_xdl::outside::Given<bool>>) -> Res<bool> {
        let t = self.variant(app).build_type; let Some(b) = self.a(app)?.build_types.iter().find(|b| b.name == t) else { return Ok(false) }; of(b).map_or(Ok(false), |g| self.p.outside.switch(g))
    }
    /// Whether R8 shrinks the code of the application.
    pub fn minified(&self, app: &Module) -> Res<bool> { self.switch(app, |b| b.minify.as_ref()) }
    /// Whether R8 also takes out resources.
    pub fn shrinks(&self, app: &Module) -> Res<bool> {
        let r = self.switch(app, |b| b.shrink_resources.as_ref())?; if r && !self.minified(app)? { return Err(format!("{}: shrinkResources needs minify, because R8 finds out which resources the code uses", app.path)); } Ok(r)
    }

    /// All rules about what R8 must keep: of the application, of its modules and libraries, and of the resources.
    fn keep_rules(&self, app: &Module) -> Res<Vec<Named>> {
        let a = self.a(app)?; let variant = self.variant(app); let mut out: Vec<Named> = vec![]; let read = |f: &Path| fs::read_to_string(f).map_err(err(f)); let tool = self.tool("android")?;
        let part = |n: &str| -> Res<String> { let b = android(Archive::open(&tool[0]).and_then(|z| z.read_name(&format!("com/android/build/gradle/{n}.txt"))))?.ok_or_else(|| format!("{} has no {n}.txt", tool[0].display()))?; String::from_utf8(b).map_err(|e| e.to_string()) };
        let features = self.features(app)?; let mut own: Vec<(&Module, &KeepRules)> = a.rules_for(&variant).map(|k| (app, k)).collect();
        let theirs = features.iter().map(|f| self.variant(f)).collect::<Vec<_>>(); for (f, v) in features.iter().zip(&theirs) { own.extend(self.a(f)?.rules_for(v).map(|k| (*f, k))); }
        for (of, k) in own {
            out.push(match k {
                KeepRules::File(f) => (if of.dir.is_empty() { f.clone() } else { format!("{}/{f}", of.dir) }, read(&self.p.root.join(&of.dir).join(f))?),
                KeepRules::Sdk(n) => (n.to_string(), [part("proguard-header")?, if n.contains("optimize") { part("proguard-optimizations")? } else { "-dontoptimize\n".into() }, part("proguard-common")?].join("\n")),
            });
        }
        let r8 = self.r8_version()?; for n in std::iter::once(app).chain(features.iter().copied()).flat_map(|m| self.own_libs("runtime", m)) {
            if n.starts_with(':') {
                let m = self.module(n)?; let d = self.p.root.join(&m.dir); let variant = self.variant(m); let mut files: Vec<PathBuf> = m.android.iter().flat_map(|a| a.consumer_rules_for(&variant)).map(|f| d.join(f)).collect(); for d in self.folders(m, "keepRules") { files.extend(list(&d, &|_| true)); } files.extend(self.made_rules(m));
                for f in files { let place = s(f.strip_prefix(&self.p.root).unwrap_or(&f)); let t = read(&f)?; let c = no_globals(&t); if c != t { self.notes.lock().unwrap().insert(format!("{place}: rules that would change the whole application are left out, as in every library")); } out.push((place, c)); } continue;
            }
            let l = self.library(n)?; let aar = l.1.as_ref(); let own = aar.and_then(|a| a.proguard.as_ref()).map(|f| fs::read(f).map_err(err(f))).transpose()?.map(|b| String::from_utf8_lossy(&b).into_owned());
            let mut found = vec![]; for (i, j) in l.0.iter().enumerate() { let mut r = android(javares::keep_rules(j))?; // The jar in an AAR names only rules for versions of R8, and the jars beside it none.
                if aar.is_some() { if i > 0 { break; } r.retain(|x| x.0.starts_with(TARGETED)); } found.append(&mut r); }
            let targeted = found.iter().any(|x| x.0.starts_with(TARGETED)); if targeted { found.retain(|x| x.0.strip_prefix(TARGETED).and_then(|p| p.split_once('/')).is_some_and(|(d, _)| fits(d, &r8))); } else if let Some(t) = own { found = vec![("proguard.txt".into(), t)]; }
            out.extend(found.into_iter().map(|(f, t)| (format!("{n} ({f})"), no_globals(&t))));
        }
        if !self.shrinks(app)? { for m in std::iter::once(app).chain(features.iter().copied()) { let f = self.at(&m.path).join("aapt-rules.txt"); out.push((if m.path == app.path { "the resources and the manifest".into() } else { format!("the resources and the manifest of {}", m.path) }, read(&f)?)); } }
        for m in &features { for f in self.made_rules(m).into_iter().chain(self.folders(m, "keepRules").iter().flat_map(|d| list(d, &|_| true))) { out.push((s(f.strip_prefix(&self.p.root).unwrap_or(&f)), read(&f)?)); } }
        for f in self.made_rules(app) { out.push((s(f.strip_prefix(&self.p.root).unwrap_or(&f)), read(&f)?)); }
        for d in self.folders(app, "keepRules") { for f in list(&d, &|_| true) { out.push((s(f.strip_prefix(&self.p.root).unwrap_or(&f)), read(&f)?)); } } Ok(out)
    }
    /// Rules among the files that a module brings along, such as those that Hilt writes for view models.
    fn made_rules(&self, m: &Module) -> Vec<PathBuf> { self.class_folders(m).into_iter().chain([self.at(&m.path).join("ksp/resources")]).chain(self.folders(m, "resources")).flat_map(|d| list(&d.join("META-INF/proguard"), &|_| true)).collect() }
    fn r8_version(&self) -> Res<String> {
        for j in self.tool("d8")? { if let Some(b) = android(Archive::open(&j).and_then(|z| z.read_name("r8-version.properties")))? { if let Some(v) = String::from_utf8_lossy(&b).lines().find_map(|l| l.strip_prefix("version.version=")) { return Ok(v.trim().into()); } } } Err("the tool d8 does not say which version of R8 it has".into())
    }

    /// The files with the rules of the baseline profile, the libraries' first, and those of the startup profile.
    fn profile_rules(&self, app: &Module) -> Res<(Vec<PathBuf>, Vec<PathBuf>)> {
        let (mut l, mut start) = (vec![], vec![]);
        for n in self.libs("runtime", app) {
            if n.starts_with(':') {
                let m = self.module(n)?;
                if m.android.is_none() { continue; }
                let legacy = self.p.root.join(&m.dir).join("src/main/baseline-prof.txt");
                if legacy.is_file() { l.push(legacy); }
                // AGP prepares one baseline profile from all of the library's
                // selected source sets, including any startup rules.
                for d in self.folders(m, "baselineProfiles") { l.extend(list(&d, &|_| true)); }
            } else if let Some(a) = &self.library(n)?.1 {
                let f = a.dir.join("baseline-prof.txt");
                if f.is_file() { l.push(f); }
            }
        }
        // The application's startup-prof.txt controls R8's dex layout.
        // It is separate from the rules installed on the device.
        let made = app.features.baseline_profile.as_ref();
        let mut dirs = self.folders(app, "baselineProfiles");
        if made.is_some() { dirs.extend(self.folders(app, "generated/baselineProfiles")); }
        for f in dirs.iter().flat_map(|d| list(d, &|_| true)) {
            if f.file_name().is_some_and(|n| n == "startup-prof.txt") {
                if made.is_none_or(|b| b.dex_layout_optimization) { start.push(f); }
            } else { l.push(f); }
        }
        let f = self.p.root.join(&app.dir).join("src/main/baseline-prof.txt"); if f.is_file() { l.push(f); } Ok((l, start))
    }
    fn sums(&self, files: &[PathBuf]) -> Res<String> { files.iter().map(|f| Ok(self.hashes.of(f)?.to_hex().to_string())).collect::<Res<Vec<_>>>().map(hash) }
    /// Every class of the application, for R8: folders of the application, folders of its modules, jars.
    fn program(&self, app: &Module) -> Res<(Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>)> {
        let (mods, libs) = self.parts(app)?; let mut jars = vec![self.at(&app.path).join("R-all.jar")]; for l in libs { jars.extend(self.library(l)?.0.iter().cloned()); } Ok((self.class_folders(app), mods.iter().flat_map(|m| self.class_folders(m)).collect(), jars))
    }
    fn program_sum(&self, app: &Module) -> Res<String> {
        let mut k = vec![]; for m in std::iter::once(app).chain(self.features(app)?) { k.push(self.program_part(m)?); } if k.len() == 1 { Ok(k.remove(0)) } else { Ok(hash(k)) }
    }
    fn program_part(&self, app: &Module) -> Res<String> {
        let (own, mods, _) = self.program(app)?; let (_, libs) = self.parts(app)?; let mut k = vec![self.hashes.of(&self.at(&app.path).join("R-all.jar"))?.to_hex().to_string()]; for d in own.iter().chain(&mods) { k.push(s(d)); for (n, h) in self.hashes.tree(d)? { if n.ends_with(".class") { k.push(n); k.push(h.to_hex().to_string()); } } } k.extend(libs.iter().map(|l| self.sum(l))); Ok(hash(k))
    }
    /// Adds what [`Engine::program`] gives to the key of an action: the same content as `program_part`, but without a
    /// folder of this machine, and with what R8 is told about each part. `None`: something lies elsewhere.
    fn add_program(&self, k: &mut Key, app: &Module) -> Option<()> {
        for m in std::iter::once(app).chain(self.features(app).ok()?) {
            let (own, mods, _) = self.program(m).ok()?;
            k.add("program", [&m.path, &if m.is_feature() { m.feature_name().to_string() } else { String::new() }]);
            k.add("R", [self.hashes.of(&self.at(&m.path).join("R-all.jar")).ok()?.to_hex().as_str()]);
            for (kind, dirs) in [("app", own), ("in", mods)] { for d in dirs {
                k.add(kind, [self.portable(&s(&d))?]);
                k.add("classes", self.hashes.tree(&d).ok()?.into_iter().filter(|f| f.0.ends_with(".class")).flat_map(|(n, h)| [n, h.to_hex().to_string()]));
            } }
            k.add("libraries", self.parts(m).ok()?.1.iter().map(|l| self.sum(l)));
        }
        Some(())
    }
    /// Files by their content alone, in their order.
    fn add_contents(&self, k: &mut Key, name: &str, files: &[PathBuf]) -> Option<()> {
        let sums = files.iter().map(|f| Ok(self.hashes.of(f)?.to_hex().to_string())).collect::<Res<Vec<_>>>().ok()?;
        k.add(name, sums); Some(())
    }
    /// Folders with dex files. Those in the store have the hash of what they were made from as their name.
    fn add_dex(&self, k: &mut Key, name: &str, dirs: &[PathBuf]) -> Option<()> {
        for d in dirs {
            k.add(name, [self.portable(&s(d))?]);
            k.add("files", self.hashes.tree(d).ok()?.into_iter().flat_map(|(n, h)| [n, h.to_hex().to_string()]));
        }
        Some(())
    }
    /// Runs a step of the worker for its warnings.
    fn noted(&self, q: Msg) -> Res<Vec<String>> { self.call(q).map(|a| texts(a.notes)) }
    /// The rules of the profile with one line for each class and method: R8 gives them other names and can only follow what is named.
    pub fn whole_profile(&self, app: &Module) -> Res {
        let out = self.at(&app.path).join("profile-rules.txt"); let (rules, _) = self.profile_rules(app)?; if rules.is_empty() { return remove(&out); }
        let step = format!("{} profile rules", app.path);
        self.keyed_or_restored(&step, hash([self.sums(&rules)?, self.program_sum(app)?, self.tool_sum("android")]), &[&out], || {
            let action = (|| -> Option<Action> { let mut k = self.jvm_action("profilerules")?; k.add("tools", ["android", "worker"].map(|t| self.tool_sum(t))); self.add_contents(&mut k, "rules", &rules)?; self.add_program(&mut k, app)?; Some(k.done()) })();
            let (own, mods, jars) = self.program(app)?;
            let (_, libs) = self.parts(app)?;
            let android_tool = self.tool("android")?;
            let hit = self.restore_or_run(&step, action.as_ref(), &self.at(&app.path), &["profile-rules.txt"], rules.iter().chain(&jars).map(PathBuf::as_path), || {
                let (r_jar, ext_jars) = jars.split_first().ok_or("missing R-all.jar")?;
                if ext_jars.is_empty() {
                    let mut q = Msg::step("profile").with("out", s(&out));
                    for f in &android_tool { q = q.with("tool", s(f)); }
                    for f in &rules { q = q.with("rules", s(f)); }
                    for f in own.iter().chain(&mods).chain(&jars) { q = q.with("classes", s(f)); }
                    return self.noted(q);
                }
                // External library JARs rarely change across clean builds or app edits.
                // Cache their wildcard expansion in the shared store by rules and library hashes,
                // then feed the exact expanded lines with the original rules for project classes.
                let ext_key = hash([
                    self.sums(&rules)?,
                    hash(libs.iter().map(|l| self.sum(l))),
                    self.tool_sum("android"),
                ]);
                let cached = self.shared("profile-rules", &ext_key, |d| {
                    let mut q = Msg::step("profile").with("out", s(&d.join("rules.txt")));
                    for f in &android_tool { q = q.with("tool", s(f)); }
                    for f in &rules { q = q.with("rules", s(f)); }
                    for f in ext_jars { q = q.with("classes", s(f)); }
                    self.noted(q)?;
                    Ok(())
                })?.join("rules.txt");
                let mut q = Msg::step("profile").with("out", s(&out));
                for f in &android_tool { q = q.with("tool", s(f)); }
                for f in &rules { q = q.with("rules", s(f)); }
                q = q.with("rules", s(&cached));
                for f in own.iter().chain(&mods).chain(std::iter::once(r_jar)) { q = q.with("classes", s(f)); }
                self.noted(q)
            })?; Ok((vec![], hit))
        })?; Ok(())
    }
    /// The profile as Android reads it, for the dex files as they are packed.
    pub fn profile(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let out = at.join("profile"); let rules = if self.minified(app)? { let mut l = vec![at.join("r8/profile.txt"), at.join("profile-library.txt")]; l.retain(|f| f.is_file()); l } else { self.profile_rules(app)?.0 }; if rules.is_empty() { return remove(&out); }
        let dex = self.release_dex(app)?; let mut k = vec![self.sums(&rules)?, self.tool_sum("android")]; for d in &dex { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); }
        let [p, s_plus] = crate::device::metadata(&self.product(app, false));
        let (prof, meta) = (out.join("baseline.prof"), out.join("baseline.profm"));
        let step = format!("{} profile", app.path);
        self.keyed_or_restored(&step, hash(k), &[&prof, &meta, &p, &s_plus], || {
            remove(&out)?;
            let action = (|| -> Option<Action> { let mut k = self.jvm_action("profile")?; k.add("tools", ["android", "worker"].map(|t| self.tool_sum(t))); self.add_contents(&mut k, "rules", &rules)?; self.add_dex(&mut k, "dex", &dex)?; Some(k.done()) })();
            let mut q = Msg::step("profile").with("out", s(&out)); for f in self.tool("android")? { q = q.with("tool", s(&f)); } for f in &rules { q = q.with("rules", s(f)); } for d in &dex { q = q.with("dex", s(d)); }
            let hit = self.restore_or_run(&step, action.as_ref(), &at, &["profile"], rules.iter().map(PathBuf::as_path), || self.noted(q))?;
            // Match profgen's dex metadata entries with reproducible ZIP timestamps.
            let metadata = fs::read(&meta).map_err(err(&meta))?;
            for (dm, f) in [(&p, &prof), (&s_plus, &out.join("baseline-s.prof"))] {
                let bytes = fs::read(f).map_err(err(f))?;
                put(dm, &android(stored(&[("primary.prof".into(), bytes), ("primary.profm".into(), metadata.clone())]))?)?;
            }
            Ok((vec![], hit))
        })?; Ok(())
    }
    /// The folders with the dex files of an application that is not for debugging, in their order.
    pub fn release_dex(&self, app: &Module) -> Res<Vec<PathBuf>> { let at = self.at(&app.path); Ok([if self.minified(app)? { "r8/dex" } else { "dex-all" }, "dex-library"].iter().map(|d| at.join(d)).filter(|d| d.is_dir()).collect()) }

    /// Code, files and resources of the whole application through R8.
    pub fn shrink(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let a = self.a(app)?; let to = at.join("r8"); let rules = self.keep_rules(app)?; let res = self.shrinks(app)?; let (own, mods, jars) = self.program(app)?; let (_, libs) = self.parts(app)?; let sdk = self.sdk(a)?; let (java, ap) = (at.join("java.jar"), at.join("linked.ap_"));
        let features = self.features(app)?; if !features.is_empty() && self.measured(app) { return Err(format!("{}: coverage of a build type with minify does not work together with dynamic features", app.path)); }
        let (_, start) = self.profile_rules(app)?; let profile = Some(at.join("profile-rules.txt")).filter(|f| f.is_file()); let (mut q, k) = self.dex_request(app, app.features.hilt.is_some() || mods_with_hilt(self, app)?)?; q.0[0].1 = "shrink".into();
        // Files with tools:keep say what R8 must not take out.
        let mut keep = vec![]; if res { for n in self.libs("manifests", app).iter().map(String::as_str).chain([app.path.as_str()]) { if n.starts_with(':') { for d in self.folders(self.module(n)?, "res") { keep.extend(list(&d, &|n| n.ends_with(".xml"))); } } else if let Some(d) = self.library(n)?.1.as_ref().and_then(|a| a.res.clone()) { keep.extend(list(&d, &|n| n.ends_with(".xml"))); } } }
        let mut mine = vec![]; for f in keep { let b = fs::read(&f).map_err(err(&f))?; if b.windows(10).any(|w| w == b"tools:keep") || b.windows(13).any(|w| w == b"tools:discard") || b.windows(16).any(|w| w == b"tools:shrinkMode") { mine.push(f); } }
        let mut key = vec![k.clone(), self.program_sum(app)?, self.hashes.of(&java)?.to_hex().to_string(), self.sums(&start)?, self.sums(&mine)?, res.to_string()]; if res { key.push(self.hashes.of(&ap)?.to_hex().to_string()); } if let Some(p) = &profile { key.push(self.hashes.of(p)?.to_hex().to_string()); } key.extend(rules.iter().flat_map(|r| [r.0.clone(), r.1.clone()]));
        let (strict, full, optimize) = (self.property("android.r8.strictFullModeForKeepRules", true)?, self.property("android.enableR8.fullMode", true)?, self.property("android.r8.optimizedResourceShrinking", true)?); key.push(format!("{strict} {full} {optimize}"));
        for f in &features { key.extend([f.path.clone(), self.hashes.of(&self.at(&f.path).join("java.jar"))?.to_hex().to_string()]); }
        let step = format!("{} shrink", app.path);
        self.keyed_or_restored(&step, hash(key), &[&to], || {
            let action = rules.iter().all(|r| self_contained(&r.1)).then(|| -> Option<Action> {
                let mut a = self.jvm_action("shrink")?;
                a.add("request", [&k, &format!("{res} {strict} {full} {optimize}")]);
                self.add_program(&mut a, app)?;
                // `k` stands for android.jar only.
                self.add_contents(&mut a, "boot", &sdk.full.iter().chain(&sdk.lambda).cloned().collect::<Vec<_>>())?;
                self.add_contents(&mut a, "java", std::slice::from_ref(&java))?;
                for f in &features { self.add_contents(&mut a, "splitJava", &[self.at(&f.path).join("java.jar")])?; }
                if res { self.add_contents(&mut a, "resources", std::slice::from_ref(&ap))?; }
                for f in &mine { a.add("resKeep", [self.portable(&s(f))?]); }
                self.add_contents(&mut a, "resKeep", &mine)?; self.add_contents(&mut a, "startup", &start)?;
                self.add_contents(&mut a, "profile", &profile.iter().cloned().collect::<Vec<_>>())?;
                a.add("rules", rules.iter().flat_map(|r| [&r.0, &r.1]));
                Some(a.done())
            }).flatten();
            let read: Vec<PathBuf> = jars.iter().chain([&java, &ap]).chain(&mine).chain(&start).chain(&profile).cloned().collect();
            let hit = self.restore_or_run(&step, action.as_ref(), &at, &["r8"], read.iter().map(PathBuf::as_path), || {
            remove(&to)?; let texts = to.join("rules"); fs::create_dir_all(&texts).map_err(err(&texts))?; q = q.with("out", s(&to.join("dex"))).with("reports", s(&to)).with("threads", self.threads.to_string()).with("java", s(&java)).with("javaOut", s(&to.join("java.jar"))).with("lenient", (!strict).to_string()).with("compat", (!full).to_string()).with("optimizeRes", optimize.to_string());
            for (i, (n, t)) in rules.iter().enumerate() { let f = texts.join(format!("{i:03}.txt")); put(&f, t.as_bytes())?; q = q.with("rules", format!("{n}\t{}", s(&f))); }
            for f in &own { q = q.with("app", s(f)); } for f in &mods { q = q.with("in", s(f)); } for f in &jars { q = q.with("lib", s(f)); }
            for f in &features {
                let n = f.feature_name(); let (own, mods, jars) = self.program(f)?; q = q.with("split", n).with("splitJava", format!("{n}\t{}", s(&self.at(&f.path).join("java.jar"))));
                for x in own.iter().chain(&mods).chain(&jars) { q = q.with("splitIn", format!("{n}\t{}", s(x))); }
            }
            if app.features.hilt.is_some() || app.features.firebase_performance { for d in own.iter().chain(&mods) { q = q.with("classpath", s(d)); } for l in &libs { for j in &self.library(l)?.0 { q = q.with("classpath", s(j)); } } }
            if !start.is_empty() { let f = to.join("startup.txt"); let l = start.iter().map(|f| fs::read_to_string(f).map_err(err(f))).collect::<Res<Vec<_>>>()?; put(&f, l.join("\n").as_bytes())?; q = q.with("startup", s(&f)); } if let Some(p) = &profile { q = q.with("profile", s(p)).with("profileOut", s(&to.join("profile.txt"))); } if res { q = q.with("res", s(&ap)).with("resOut", s(&to.join("resources.pb"))); for f in &mine { q = q.with("resKeep", s(f)); } }
            for f in sdk.full.iter().skip(1).chain(sdk.lambda.iter()) { q = q.with("library", s(f)); } let notes = self.noted(q)?;
            // R8's threads add to this list as they come. Its order says nothing, but the same inputs must give the same file.
            let seeds = to.join("seeds.txt");
            if seeds.is_file() { let t = fs::read_to_string(&seeds).map_err(err(&seeds))?; let mut l: Vec<&str> = t.lines().collect(); l.sort_unstable(); l.push(""); put(&seeds, l.join("\n").as_bytes())?; }
            Ok(notes)
            })?; Ok((vec![], hit))
        })?; Ok(())
    }

    /// The dex files of an application or of a feature of it, before they are joined.
    fn dex_parts(&self, app: &Module, of: &Module) -> Res<Vec<PathBuf>> {
        let at = self.at(&of.path); let (mods, libs) = self.parts(of)?; let all = self.libraries_dex(app)?; let mut from = vec![at.join("dex-classes"), at.join("dex-R")]; from.extend(mods.iter().map(|m| self.at(&m.path).join("dex-classes"))); for l in libs { from.extend(self.library_dex(app, l, &all)?); } from.retain(|d| d.is_dir()); Ok(from)
    }
    /// The same for a feature. What an application holds once is in the application, also when only a feature needs it.
    pub fn one_feature_dex(&self, app: &Module, f: &Module) -> Res {
        let out = self.at(&f.path).join("dex-all"); let from = self.dex_parts(app, f)?; let (mut q, k) = self.d8("dex-merge", app)?;
        let mut k = vec![k]; for d in &from { k.push(s(d)); if d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } }
        self.keyed(&format!("{} one dex", f.path), hash(k), &[&out], || { for d in &from { q = q.with("in", s(d)); } self.call(q.with("out", s(&out)).with("threads", self.threads.to_string())).map(|_| vec![]) })?; Ok(())
    }
    /// Without R8: the dex files of everything in as few files as possible.
    pub fn one_dex(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let out = at.join("dex-all"); let from = self.dex_parts(app, app)?; let mut theirs = vec![]; for f in self.features(app)? { theirs.extend(self.dex_parts(app, f)?); }
        let (mut q, request) = self.d8("dex-merge", app)?; let mut k = vec![request.clone()]; for d in &theirs { let l = if d.starts_with(&self.dir) { self.hashes.tree(d)? } else { vec![] }; k.push(s(d)); k.extend(l.into_iter().filter(|f| f.0.ends_with(".globals")).flat_map(|f| [f.0, f.1.to_hex().to_string()])); } for d in &from { k.push(s(d)); if d.starts_with(&self.dir) { k.extend(self.hashes.tree(d)?.into_iter().flat_map(|f| [f.0, f.1.to_hex().to_string()])); } }
        let step = format!("{} one dex", app.path);
        self.keyed_or_restored(&step, hash(k), &[&out, &at.join("d8.json")], || {
            let action = (|| -> Option<Action> { let mut k = self.jvm_action("onedex")?; k.add("request", [&request]); self.add_dex(&mut k, "in", &from)?; self.add_dex(&mut k, "globals", &theirs)?; Some(k.done()) })();
            let hit = self.restore_or_run(&step, action.as_ref(), &at, &["dex-all", "d8.json"], [], || { for d in &from { q = q.with("in", s(d)).with("globals", s(d)); } for d in &theirs { q = q.with("globals", s(d)); } self.call(q.with("out", s(&out)).with("about", s(&at.join("d8.json"))).with("threads", self.threads.to_string())).map(|a| texts(a.notes)) })?; Ok((vec![], hit))
        })?; Ok(())
    }
    /// Whether the application or any reachable runtime library module enables Compose.
    pub fn has_compose(&self, app: &Module) -> bool {
        self.features(app).is_ok_and(|l| l.iter().any(|f| self.has_compose(f)))
            || app.features.compose.is_some()
            || self.parts(app).is_ok_and(|(mods, _)| mods.iter().any(|m| m.features.compose.is_some()))
    }
    pub fn compose_mapping_enabled(&self, app: &Module) -> bool {
        self.has_compose(app) && self.lock.parts("compose-mapping").next().is_some()
    }
    /// Clear diagnostic when a minified Compose build cannot emit stack-trace metadata.
    pub fn compose_mapping_diagnostic(&self, app: &Module) -> Option<String> {
        if !self.has_compose(app) || self.compose_mapping_enabled(app) { return None; }
        let artifact = crate::lock::compose_mapping_artifact(&self.p.kotlin_version);
        Some(format!(
            "{}: mapping.txt lacks Compose stack trace metadata (Kotlin {} does not ship {artifact} in the configured repositories)",
            app.path, self.p.kotlin_version
        ))
    }

    /// Scan pre-R8 runtime classes into the Compose stack-trace fragment.
    /// Runs before R8 because none of its inputs depend on shrinking.
    pub fn compose_groups(&self, app: &Module) -> Res {
        let at = self.at(&app.path);
        let out = at.join("compose-mapping.txt");
        let key = hash([self.program_sum(app)?, self.tool_sum("compose-mapping")]);
        let step = format!("{} compose groups", app.path);
        self.keyed_or_restored(&step, key, &[&out], || {
            let action = (|| -> Option<Action> {
                let mut k = self.jvm_action("composegroups")?;
                k.add("tools", ["compose-mapping", "worker"].map(|t| self.tool_sum(t)));
                self.add_program(&mut k, app)?;
                Some(k.done())
            })();
            let mut q = Msg::step("compose-mapping").with("out", s(&out)).with("threads", self.threads.to_string());
            for jar in self.tool("compose-mapping")? { q = q.with("tool", s(&jar)); }
            let mut inputs = vec![];
            for of in std::iter::once(app).chain(self.features(app)?) {
                let (own, mods, jars) = self.program(of)?;
                for file in mods.iter().chain(&jars).chain(&own).filter(|f| f.exists()) {
                    q = q.with("in", s(file));
                    inputs.push(file.clone());
                }
            }
            let hit = self.restore_or_run(&step, action.as_ref(), &at, &["compose-mapping.txt"], inputs.iter().map(PathBuf::as_path), || self.noted(q))?;
            Ok((vec![], hit))
        })?;
        Ok(())
    }

    /// Merge Compose group names into the complete R8/L8 map. Never append
    /// to a previous output, even when rerunning only this step.
    pub fn compose_mapping(&self, app: &Module) -> Res {
        let at = self.at(&app.path);
        let input = at.join("mapping-base.txt");
        let compose = at.join("compose-mapping.txt");
        let out = at.join("mapping.txt");
        let key = hash([
            self.hashes.of(&input)?.to_hex().to_string(),
            self.hashes.of(&compose)?.to_hex().to_string(),
        ]);
        let step = format!("{} compose mapping", app.path);
        self.keyed(&step, key, &[&out], || {
            merge_compose_mapping(&input, &compose, &out)?;
            Ok(vec![])
        })?;
        Ok(())
    }

    /// Java's newer library classes for older Android versions: those that the application uses.
    pub fn used_desugaring(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let enabled = self.compose_mapping_enabled(app); let names = at.join(if enabled { "mapping-base.txt" } else { "mapping.txt" });
        if !enabled { remove(&at.join("mapping-base.txt"))?; remove(&at.join("compose-mapping.txt"))?; }
        let (out, profile) = (at.join("dex-library"), at.join("profile-library.txt")); let a = self.a(app)?; let small = self.minified(app)?; let map = at.join("r8/mapping.txt");
        let Some(config) = self.desugar_config(a)? else { remove(&out)?; remove(&profile)?; if small { fs::copy(&map, &names).map_err(err(&names))?; } return Ok(()) };
        let mut dex = vec![at.join(if small { "r8/dex" } else { "dex-all" })]; for f in self.features(app)? { dex.extend(self.feature_dex(app, f)?); } let sdk = self.sdk(a)?; let (mut q, k) = self.d8("l8-shrink", app)?; let id = k.clone(); let mut k = vec![k, small.to_string(), enabled.to_string()]; for d in &dex { k.extend(self.hashes.tree(d)?.into_iter().map(|f| f.1.to_hex().to_string())); } if small { k.push(self.hashes.of(&map)?.to_hex().to_string()); }
        let (rules, _) = self.profile_rules(app)?; k.push(self.sums(&rules)?); let made: Vec<&Path> = if small { vec![&out, &names] } else { vec![&out] };
        let step = format!("{} library dex", app.path);
        self.keyed_or_restored(&step, hash(k), &made, || {
            let action = (|| -> Option<Action> {
                let mut k = self.jvm_action("l8")?; k.add("request", [&id, &small.to_string()]); self.add_dex(&mut k, "dex", &dex)?;
                self.add_contents(&mut k, "boot", &sdk.full)?; self.add_contents(&mut k, "rules", &rules)?;
                if small { self.add_contents(&mut k, "mapping", std::slice::from_ref(&map))?; k.add("names", [if enabled { "mapping-base.txt" } else { "mapping.txt" }]); }
                Some(k.done())
            })();
            let kept = ["dex-library", "profile-library.txt", "profile-library-rules.txt", if enabled { "mapping-base.txt" } else { "mapping.txt" }];
            let hit = self.restore_or_run(&step, action.as_ref(), &at, &kept[..if small { 4 } else { 3 }], rules.iter().map(PathBuf::as_path), || {
            remove(&profile)?; remove(&at.join("profile-library-rules.txt"))?; let mut notes = vec![]; let (mut c, _) = self.d8("l8-classes", app)?;
            for l in self.desugaring() { for j in &self.library(l)?.0 { q = q.with("in", s(j)); c = c.with("in", s(j)); } } for f in &sdk.full { q = q.with("library", s(f)); c = c.with("library", s(f)); }
            let whole = self.shared("desugared", &id, |d| self.call(c.with("desugarLib", s(&config)).with("threads", self.threads.to_string()).with("out", s(&d.join("classes.jar")))).map(|_| ()))?.join("classes.jar"); if small { q = q.with("mapping", s(&map)).with("mappingOut", s(&names)); } else { q = q.with("keepNames", "true"); }
            if !rules.is_empty() {
                let lines = at.join("profile-library-rules.txt"); let mut p = Msg::step("profile").with("out", s(&lines)).with("classes", s(&whole)); for f in self.tool("android")? { p = p.with("tool", s(&f)); } for f in &rules { p = p.with("rules", s(f)); } notes = self.noted(p)?; q = q.with("profile", s(&lines)).with("profileOut", s(&profile));
            }
            for d in &dex { q = q.with("dex", s(d)); }
            fs::create_dir_all(&out).map_err(err(&out))?; notes.extend(self.noted(q.with("desugarLib", s(&config)).with("whole", s(&whole)).with("threads", self.threads.to_string()).with("out", s(&out)))?); Ok(notes)
            })?; Ok((vec![], hit))
        })?; Ok(())
    }
    /// The resources as they are packed: in Android's own format, and with short names for the files.
    pub fn small_resources(&self, app: &Module) -> Res {
        let at = self.at(&app.path); let out = at.join("small.ap_"); let shrunk = self.shrinks(app)?; let from = if shrunk { at.join("r8/resources.pb") } else { at.join("linked.ap_") }; let debug = self.debuggable(app);
        self.keyed(&format!("{} small resources", app.path), hash([self.hashes.of(&from)?.to_hex().to_string(), self.tool_sum("aapt2"), format!("{shrunk} {debug}")]), &[&out], || {
            let mut now = from.clone(); let tool = self.aapt_file()?; let run = |a: &[&str]| -> Res { let o = std::process::Command::new(&tool).args(a).output().map_err(|e| format!("cannot start {}: {e}", tool.display()))?; if o.status.success() { Ok(()) } else { Err(format!("aapt2 {} failed: {}", a[0], String::from_utf8_lossy(&o.stderr).trim())) } };
            let (plain, small) = (at.join("binary.ap_"), at.join("short.ap_")); if shrunk { run(&["convert", "-o", &s(&plain), "--output-format", "binary", &s(&from)])?; now = plain.clone(); }
            if !debug { run(&["optimize", &s(&now), "--shorten-resource-paths", &format!("--resource-path-shortening-map={}", s(&at.join("resource-names.txt"))), "-o", &s(&small)])?; let size = |f: &Path| fs::metadata(f).map(|m| m.len()).map_err(err(f)); if size(&small)? < size(&now)? { now = small.clone(); } }
            if now == from { fs::copy(&now, &out).map_err(err(&out))?; } else { fs::rename(&now, &out).map_err(err(&out))?; } remove(&plain)?; remove(&small)?; Ok(vec![])
        })?; Ok(())
    }
    /// External runtime dependencies with their checksums and the libraries that brought them in. A feature adds those that only it has.
    pub fn library_list(&self, app: &Module) -> Res<Vec<u8>> {
        let repos = crate::solve::repos(&self.p); let address = |n: &str| repos.iter().position(|r| r.name == n);
        let mut l = vec![]; let mut place = std::collections::HashMap::new(); let mut modules = vec![]; let mut edges = vec![]; let bad = "invalid bundle dependency in tandoor.lock. Run tandoor lock";
        for m in std::iter::once(app).chain(self.features(app)?) {
            // The rows of the lock count the whole class path of a module.
            let mut mine = vec![]; let known = l.len();
            for n in self.libs("runtime", m).iter().filter(|n| !n.starts_with(':')) {
                let p: Vec<&str> = n.split(':').collect(); let [g, a, v, ..] = p[..] else { continue };
                let at = if m.is_feature() { place.get(&(g, a)).copied() } else { None };
                mine.push(at.unwrap_or_else(|| {
                    let e = self.lock.libraries.get(n).and_then(|e| e.first()); l.push(tandoor_android::bundle::Library { group: g, name: a, version: v, sha256: e.map_or("", |e| &e.sum), repository: e.and_then(|e| address(&e.from)) });
                    place.insert((g, a), l.len() - 1); l.len() - 1
                }));
            }
            let index = |s: &str| s.parse::<usize>().ok().and_then(|i| mine.get(i).copied()).ok_or(bad);
            let rows = self.libs("dependencies", m); let mut direct = vec![];
            for row in rows {
                let mut parts = row.split_whitespace();
                let parent = parts.next().ok_or("empty bundle dependency in tandoor.lock")?;
                let children = parts.map(index).collect::<Result<Vec<_>, _>>()?;
                // What the application says about its libraries counts.
                if parent == "base" { direct = children; } else { let parent = index(parent)?; if parent >= known { edges.push((parent, children)); } }
            }
            if rows.is_empty() && !mine.is_empty() {
                self.notes.lock().unwrap().insert("tandoor.lock lacks bundle dependency edges. Run tandoor lock to record them".into());
                direct = mine;
            }
            modules.push((if m.is_feature() { m.feature_name() } else { "base" }, direct));
        }
        Ok(tandoor_android::bundle::libraries(&l, &repos.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), &modules, &edges))
    }
    /// What a bundle says about how it was made; none of it reaches a device but the profile.
    pub fn bundle_facts(&self, app: &Module) -> Res<Vec<(&'static str, Vec<u8>)>> {
        let at = self.at(&app.path); let small = self.minified(app)?; let mut out = vec![("com.android.tools.build.gradle/app-metadata.properties", tandoor_android::generated::app_metadata(self.p.android_plugin.version()).1.into_bytes())];
        if self.a(app)?.bundle.libraries != Some(false) { out.push(("com.android.tools.build.libraries/dependencies.pb", self.library_list(app)?)); }
        let files = [(small, "com.android.tools.build.obfuscation/proguard.map", "mapping.txt"), (small, "com.android.tools/r8.json", "r8/r8.json"), (!small && !self.debuggable(app), "com.android.tools/d8.json", "d8.json"), (!self.debuggable(app), "com.android.tools.build.profiles/baseline.prof", "profile/baseline.prof"), (!self.debuggable(app), "com.android.tools.build.profiles/baseline.profm", "profile/baseline.profm")];
        for (_, n, f) in files.into_iter().filter(|f| f.0) { let f = at.join(f); if f.is_file() { out.push((n, fs::read(&f).map_err(err(&f))?)); } } Ok(out)
    }
    /// Files that are no classes, as one jar for R8.
    pub fn java_files(&self, app: &Module) -> Res {
        let out = self.at(&app.path).join("java.jar"); let (inputs, _, k) = self.file_inputs(app)?; self.keyed(&format!("{} java files", app.path), hash(k), &[&out], || { let j = self.merged_java(app, &inputs)?; let l = j.into_iter().map(|e| Ok((e.name, android(e.source.read())?))).collect::<Res<Vec<_>>>()?; put(&out, &android(stored(&l))?)?; Ok(vec![]) })?; Ok(())
    }
    /// Which version of the sources the application was made from, as Android's build notes it.
    pub fn version_control(&self) -> String {
        let git = self.p.root.join(".git"); let none = |why: &str| format!("generate_error_reason: {why}\n"); if !git.exists() { return none("NO_SUPPORTED_VCS_FOUND"); } let Ok(h) = fs::read_to_string(git.join("HEAD")) else { return none("NO_VALID_GIT_FOUND") }; let h = h.trim();
        let id = match h.strip_prefix("ref: ") { None => h.to_string(), Some(r) => match fs::read_to_string(git.join(r)) { Ok(t) => t.trim().into(), Err(_) => return none("NO_VALID_GIT_FOUND") } }; format!("repositories {{\n  system: GIT\n  local_root_path: \"$PROJECT_DIR\"\n  revision: \"{id}\"\n}}\n")
    }
}
/// Merge an R8/L8 mapping with a pre-scanned Compose fragment while preserving
/// `# pg_map_id` and recomputing `# pg_map_hash: SHA-256 ` over the normalized body.
/// Matches `ComposeMapping.merge` byte for byte.
fn merge_compose_mapping(source: &Path, compose: &Path, target: &Path) -> Res {
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
    const HASH: &[u8] = b"# pg_map_hash: SHA-256 ";

    let parent = target.parent().ok_or_else(|| format!("no parent for {}", target.display()))?;
    fs::create_dir_all(parent).map_err(err(parent))?;
    let tmp = target.with_file_name(format!(".{}.new", crate::files::unique()));
    let write_merged = (|| -> Res {
        let mut reader = BufReader::with_capacity(64 << 10, fs::File::open(source).map_err(err(source))?);
        let mut file = fs::File::create_new(&tmp).map_err(err(&tmp))?;
        let mut out = BufWriter::with_capacity(64 << 10, &mut file);
        let mut offsets = Vec::new();
        let mut pos = 0u64;
        let mut digest = Sha256::new();
        let mut in_header = true;
        let mut raw = Vec::new();

        // Match Java BufferedReader.readLine() semantics: split on \n, \r\n, or \r,
        // and write each line terminated with \n.
        let mut pending: Option<Vec<u8>> = None;
        let next_line = |reader: &mut BufReader<fs::File>, raw: &mut Vec<u8>, pending: &mut Option<Vec<u8>>| -> Res<Option<Vec<u8>>> {
            let buf = if let Some(rest) = pending.take() {
                rest
            } else {
                raw.clear();
                let n = reader.read_until(b'\n', raw).map_err(err(source))?;
                if n == 0 { return Ok(None); }
                if raw.last() == Some(&b'\n') { raw.pop(); }
                if raw.last() == Some(&b'\r') { raw.pop(); }
                std::mem::take(raw)
            };
            if let Some(cr) = buf.iter().position(|&b| b == b'\r') {
                *pending = Some(buf[cr + 1..].to_vec());
                return Ok(Some(buf[..cr].to_vec()));
            }
            Ok(Some(buf))
        };

        while let Some(line) = next_line(&mut reader, &mut raw, &mut pending)? {
            if in_header && line.starts_with(b"#") {
                if line.starts_with(HASH) {
                    out.write_all(HASH).map_err(err(&tmp))?;
                    pos += HASH.len() as u64;
                    offsets.push(pos);
                    out.write_all(&[0u8; 64]).map_err(err(&tmp))?;
                    pos += 64;
                } else {
                    out.write_all(&line).map_err(err(&tmp))?;
                    pos += line.len() as u64;
                }
                out.write_all(b"\n").map_err(err(&tmp))?;
                pos += 1;
            } else {
                in_header = false;
                out.write_all(&line).map_err(err(&tmp))?;
                out.write_all(b"\n").map_err(err(&tmp))?;
                digest.update(&line);
                digest.update(b"\n");
            }
        }
        let compose_bytes = fs::read(compose).map_err(err(compose))?;
        out.write_all(&compose_bytes).map_err(err(&tmp))?;
        digest.update(&compose_bytes);
        out.flush().map_err(err(&tmp))?;
        drop(out);

        if !offsets.is_empty() {
            let hex = format!("{:x}", digest.finalize());
            for offset in offsets {
                file.seek(SeekFrom::Start(offset)).map_err(err(&tmp))?;
                file.write_all(hex.as_bytes()).map_err(err(&tmp))?;
            }
            file.flush().map_err(err(&tmp))?;
        }
        drop(file);
        fs::rename(&tmp, target).map_err(err(target))
    })();
    if let Err(e) = write_merged {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// False if these rules may make R8 read or write another file, which no key would have. Rather too often than too seldom.
pub fn self_contained(rules: &str) -> bool {
    const OTHER_FILES: [&str; 16] = ["include", "basedirectory", "injars", "outjars", "libraryjars", "applymapping", "obfuscationdictionary",
        "classobfuscationdictionary", "packageobfuscationdictionary", "printconfiguration", "printmapping", "printusage", "printseeds", "dump",
        "printblastradius", "whyareyoukeeping"];
    let mut depth = 0i32;
    rules.lines().all(|line| {
        // A quoted name may contain the sign of a comment.
        let line = if line.contains(['"', '\'']) { line } else { line.split('#').next().unwrap() };
        // At the start of a rule, and not in one, `@` includes a file.
        if depth <= 0 && line.trim_start().starts_with('@') { return false; }
        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        line.split('-').skip(1).all(|t| { let word = t.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap(); !OTHER_FILES.contains(&word) })
    })
}
fn texts(notes: Vec<crate::worker::Note>) -> Vec<String> { notes.into_iter().map(|n| n.text).collect() }
fn mods_with_hilt(e: &Engine, app: &Module) -> Res<bool> { Ok(e.parts(app)?.0.iter().any(|m| m.features.hilt.is_some())) }

/// Rules for some versions of R8 only, in a jar.
const TARGETED: &str = "META-INF/com.android.tools/";
/// Whether the rules in a folder such as `r8-from-8.2.0-upto-9.0.0` are for this version of R8.
fn fits(folder: &str, r8: &str) -> bool {
    let f = folder.to_ascii_lowercase(); let Some(rest) = f.strip_prefix("r8") else { return false }; if rest.is_empty() { return true; }
    let (from, upto) = match rest.strip_prefix("-from-") { Some(r) => r.split_once("-upto-").map_or((Some(r), None), |(a, b)| (Some(a), Some(b))), None => match rest.strip_prefix("-upto-") { Some(b) => (None, Some(b)), None => return false } };
    let known = |v: Option<&str>| v.filter(|v| v.contains('.')).map(String::from); known(from).is_none_or(|v| compare(r8, &v) != Ordering::Less) && known(upto).is_none_or(|v| compare(&v, r8) == Ordering::Greater)
}
/// `9.3.16` comes after `9.3.2` and after `9.3.16-dev`.
fn compare(a: &str, b: &str) -> Ordering {
    let split = |v: &str| { let (n, more) = v.split_once('-').map_or((v, None), |(n, m)| (n, Some(m.to_string()))); (n.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>(), more) }; let ((mut x, p), (mut y, q)) = (split(a), split(b)); let n = x.len().max(y.len()); x.resize(n, 0); y.resize(n, 0);
    x.cmp(&y).then_with(|| match (p, q) { (None, None) => Ordering::Equal, (None, _) => Ordering::Greater, (_, None) => Ordering::Less, (Some(p), Some(q)) => p.cmp(&q) })
}
/// Options about the whole application, which a library must not set.
const GLOBAL: &[&str] = &["include", "libraryjars", "packageobfuscationdictionary", "dontoptimize", "dontshrink", "renamesourcefileattribute", "obfuscationdictionary", "printusage", "dontobfuscate", "outjars", "printmapping", "processkotlinnullchecks", "printseeds", "overloadaggressively", "printconfiguration", "injars", "basedirectory", "dontrepackage", "allowaccessmodification", "printblastradius", "applymapping", "ignorewarnings", "addconfigurationdebugging", "classobfuscationdictionary"];
fn no_globals(rules: &str) -> String {
    let banned = |l: &str| { let l = l.split('#').next().unwrap().trim(); let Some(l) = l.strip_prefix('-') else { return false }; let (o, arg) = l.split_once(char::is_whitespace).map_or((l, ""), |(o, a)| (o, a.trim())); GLOBAL.contains(&o) || matches!(o, "repackageclasses" | "flattenpackagehierarchy") && arg.is_empty() };
    if !rules.lines().any(banned) { return rules.into(); } rules.lines().map(|l| if banned(l) { format!("# left out: {l}\n") } else { format!("{l}\n") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shrink_size_counts_only_program_classes_and_falls_back_on_unknown_inputs() {
        let root = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir_all(root.join("app/p")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("app/p/A.class"), [1; 10]).unwrap();
        fs::write(root.join("app/p/data"), [1; 100]).unwrap();
        fs::write(root.join("lib/B.class"), [2; 20]).unwrap();
        let jar = root.join("dep.jar");
        fs::write(&jar, stored(&[("C.class".into(), vec![3; 30]), ("data".into(), vec![0; 90])]).unwrap()).unwrap();
        let m = Msg::step("shrink").with("app", s(&root.join("app"))).with("in", s(&root.join("lib")))
            .with("lib", s(&jar)).with("library", "android.jar");
        assert_eq!(small_program(&m, 60), Some(true));
        assert_eq!(small_program(&m, 59), Some(false));
        for key in ["res", "split", "hilt", "perf", "jacoco"] {
            assert_eq!(small_program(&m.clone().with(key, "value"), 60), None);
        }
        fs::write(&jar, b"invalid").unwrap();
        assert_eq!(small_program(&m, 60), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test] fn rules_for_versions() {
        for (f, yes) in [("r8", true), ("r8-from-8.2.0", true), ("r8-upto-9.0.0", false), ("r8-from-8.0.0-upto-9.4.0", true), ("r8-from-9.4.0", false), ("R8-UPTO-10.0.0", true), ("proguard", false), ("r8-from-9.3.16", true), ("r8-upto-9.3.16", false), ("r8-upto-9.3.16-dev", false)] { assert_eq!(fits(f, "9.3.16"), yes, "{f}"); }
    }
    #[test] fn rules_that_name_other_files_are_not_kept() {
        for yes in ["", "-keep,includedescriptorclasses class a.B { *; }", "# -include x\n-dontwarn a.**", "-keep class a.B {\n  @a.C <init>();\n}", "-keep @a.C class *", "-keepattributes *Annotation*"] {
            assert!(self_contained(yes), "{yes}");
        }
        for no in ["-include more.pro", "  @more.pro", "-dontwarn a.** -include more.pro", "-applymapping old.txt", "-obfuscationdictionary words", "-printmapping", "-printusage /tmp/x",
            "-keep class a.B { *; } -include x", "-libraryjars <java.home>/lib/rt.jar", "-keep class 'a#b' -include x", "-basedirectory ..", "-keep class a.B {\n}\n@x"] { assert!(!self_contained(no), "{no}"); }
    }
    #[test] fn libraries_set_nothing_for_all() {
        let t = "-keep class a.B { *; }\n -dontobfuscate # no\n-repackageclasses\n-repackageclasses x\n-dontwarn a.**\n"; assert_eq!(no_globals(t), "-keep class a.B { *; }\n# left out:  -dontobfuscate # no\n# left out: -repackageclasses\n-repackageclasses x\n-dontwarn a.**\n"); assert_eq!(no_globals("-keep class c"), "-keep class c");
    }

    #[test]
    fn benchmark_uses_release_profiles_only_when_the_source_set_names_them() {
        use crate::{files::{unique, write, Store}, lock::Lock};
        use std::sync::Arc;
        let root = std::env::temp_dir().join(format!("tandoor-profile-paths-{}", unique()));
        write(&root.join("tandoor.xdl"), br#"project { name "sample", tools { kotlin "2.5.0" } }"#).unwrap();
        write(&root.join("app/tandoor.xdl"), br#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 24
  buildTypes [benchmarkRelease: { profileable true }, nonMinifiedRelease: {}]
  baselineProfile { automaticGeneration false, dexLayoutOptimization true }
  sources [benchmarkRelease: { baselineProfiles ["src/release/generated/baselineProfiles"] }]
}"#).unwrap();
        let dir = root.join("app/src/release/generated/baselineProfiles");
        let baseline = dir.join("baseline-prof.txt");
        let startup = dir.join("startup-prof.txt");
        write(&baseline, b"Lexample/App;").unwrap();
        write(&startup, b"Lexample/Startup;").unwrap();
        let rules = |name: &str| {
            let p = tandoor_xdl::load(&root, &[]).unwrap();
            let variant = p.module(":app").unwrap().variants().into_iter().find(|v| v.name == name).unwrap();
            let e = Engine::open(p, Lock::default(), variant, ":app", Arc::new(Store::open())).unwrap();
            e.profile_rules(e.module(":app").unwrap()).unwrap()
        };
        assert_eq!(rules("nonMinifiedRelease"), (vec![], vec![]));
        assert_eq!(rules("benchmarkRelease"), rules("release"));
        assert_eq!(rules("benchmarkRelease"), (vec![baseline], vec![startup]));
        remove(&root).unwrap();
    }

    #[test]
    fn compose_mapping_detects_reachable_libraries_and_reports_missing_tool() {
        use crate::{files::Store, lock::{key, Lock}};
        use tandoor_xdl::{outside::Given, project::{Android, BuildType, Compose, Features, ModuleKind, Project, Variant}};
        use std::sync::Arc;
        let root = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir_all(&root).unwrap();
        let make_module = |path: &str, kind: ModuleKind, compose: bool| Module {
            replace: vec![], path: path.into(), dir: path.trim_start_matches(':').into(),
            file: format!("{}/tandoor.xdl", path.trim_start_matches(':')), kind, tests: None, fixtures_of: None, preset: None,
            java: 17, kotlin: Default::default(), steps: vec![], processor_options: vec![], dependencies: vec![],
            sources: vec![], testing: Default::default(), lint: Default::default(),
            android: (kind != ModuleKind::JvmLibrary).then(|| Android {
                build_types: vec![BuildType { name: "release".into(), debuggable: false, minify: Some(Given::Here(true)), ..Default::default() }],
                ..Default::default()
            }),
            features: Features {
                compose: compose.then(|| Compose {
                    stability_files: vec![], metrics: Given::Here(false), reports: Given::Here(false),
                }),
                ..Default::default()
            },
        };
        let open = |kotlin: &str, runtime: Vec<&str>, has_tool: bool, modules: Vec<Module>| {
            let mut mods = modules;
            mods.sort_by(|a, b| a.path.cmp(&b.path));
            let p = Project { root: root.clone(), kotlin_version: kotlin.into(), modules: mods, ..Default::default() };
            let mut lock = Lock::default();
            lock.lists.insert(key("runtime", ":app", "release"), runtime.into_iter().map(Into::into).collect());
            if has_tool {
                lock.lists.insert("tool compose-mapping".into(), vec![format!("org.jetbrains.kotlin:compose-group-mapping:{kotlin}")]);
            }
            let v = Variant { name: "release".into(), flavors: vec![], build_type: "release".into() };
            Engine::open(p, lock, v, ":app", Arc::new(Store::open())).unwrap()
        };

        // Library-only Compose (reachable transitively through :feature -> :ui) enables mapping.
        let e = open("2.3.0", vec![":feature", ":ui"], true, vec![
            make_module(":app", ModuleKind::AndroidApplication, false),
            make_module(":feature", ModuleKind::AndroidLibrary, false),
            make_module(":ui", ModuleKind::AndroidLibrary, true),
        ]);
        let app = e.module(":app").unwrap();
        assert!(e.has_compose(app));
        assert!(e.compose_mapping_enabled(app));
        assert_eq!(e.compose_mapping_diagnostic(app), None);

        // When a Kotlin compiler version does not ship compose-group-mapping, emit a clear diagnostic.
        let e = open("2.3.0-dev", vec![":ui"], false, vec![
            make_module(":app", ModuleKind::AndroidApplication, false),
            make_module(":ui", ModuleKind::AndroidLibrary, true),
        ]);
        let app = e.module(":app").unwrap();
        assert!(e.has_compose(app));
        assert!(!e.compose_mapping_enabled(app));
        let diag = e.compose_mapping_diagnostic(app).unwrap();
        assert!(diag.contains("Kotlin 2.3.0-dev") && diag.contains("org.jetbrains.kotlin:compose-group-mapping:2.3.0-dev"), "{diag}");

        // An unreachable Compose library does not trigger mapping or diagnostics.
        let e = open("2.3.0-dev", vec![":plain"], false, vec![
            make_module(":app", ModuleKind::AndroidApplication, false),
            make_module(":plain", ModuleKind::AndroidLibrary, false),
            make_module(":unused-ui", ModuleKind::AndroidLibrary, true),
        ]);
        let app = e.module(":app").unwrap();
        assert!(!e.has_compose(app));
        assert!(!e.compose_mapping_enabled(app));
        assert_eq!(e.compose_mapping_diagnostic(app), None);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn merge_compose_mapping_preserves_map_id_and_updates_sha256() {
        use sha2::{Digest, Sha256};
        let root = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir_all(&root).unwrap();
        let source = root.join("mapping-base.txt");
        let compose = root.join("compose-mapping.txt");
        let target = root.join("mapping.txt");
        fs::write(
            &source,
            "# compiler: R8\r\n# pg_map_id: deadbeef\n# pg_map_hash: SHA-256 0000000000000000000000000000000000000000000000000000000000000000\r\ncom.example.App -> a.a:\r\n    void run() -> a",
        ).unwrap();
        let fragment = "ComposeStackTrace -> $$compose:\n    1:1:void Screen():10:10 -> m$1\n";
        fs::write(&compose, fragment).unwrap();
        merge_compose_mapping(&source, &compose, &target).unwrap();
        let merged = fs::read_to_string(&target).unwrap();
        let expected_body = format!("com.example.App -> a.a:\n    void run() -> a\n{fragment}");
        let expected_hash = format!("{:x}", Sha256::digest(expected_body.as_bytes()));
        let expected = format!(
            "# compiler: R8\n# pg_map_id: deadbeef\n# pg_map_hash: SHA-256 {expected_hash}\n{expected_body}"
        );
        assert_eq!(merged, expected);

        // Match BufferedReader.readLine() on \r\r\n and \r\r at EOF (empty line preserved).
        for raw_src in [
            "# pg_map_hash: SHA-256 0\na -> b:\r\r\n",
            "# pg_map_hash: SHA-256 0\na -> b:\r\r",
        ] {
            fs::write(&source, raw_src).unwrap();
            fs::write(&compose, "frag\n").unwrap();
            merge_compose_mapping(&source, &compose, &target).unwrap();
            let merged = fs::read_to_string(&target).unwrap();
            let body = "a -> b:\n\nfrag\n";
            let h = format!("{:x}", Sha256::digest(body.as_bytes()));
            assert_eq!(merged, format!("# pg_map_hash: SHA-256 {h}\n{body}"), "{raw_src:?}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
