//! Builds the resources, R classes, java resources, native libraries, assets and the APK of an Android app without
//! Gradle and compares every result with what Gradle made of the same project. The dex files are Gradle's.
//!
//! gradle_compare <model.json> <aapt2 jar> <android.jar> <Gradle's APK> <debug keystore> <empty output folder>
//!
//! The project must have been built by Gradle: the order of the resource layers and the merged manifest are read from
//! its build folder. Nothing is written there.

use tandoor_android::aapt2::{list_res, Aapt2, Link};
use tandoor_android::apk::{self, Source};
use tandoor_android::generated::{self, BuildConfigOf, Field};
use tandoor_android::javares::{Input, Scope};
use tandoor_android::packaging::{Rules, APK_EXCLUDES};
use tandoor_android::symbols::{check_duplicates, parse_file, FileSymbols, Table, Type};
use tandoor_android::zip::Archive;
use tandoor_android::{aar, assets, dupclasses, javares, native, par_map, rclass, sign, Error, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

const THREADS: usize = 2;
const PLUGIN: &str = "9.3.2";

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if args.len() != 6 {
        eprintln!("usage: gradle_compare <model.json> <aapt2 jar> <android.jar> <Gradle's APK> <debug keystore> <output folder>");
        std::process::exit(2);
    }
    if let Err(e) = run(&args[0], &args[1], &args[2], &args[3], &args[4], &args[5]) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn io<T>(path: &Path, r: std::io::Result<T>) -> Result<T> {
    r.map_err(|e| Error::at(path, e))
}

/// The only file with this name below `dir`; Gradle puts the name of the task into the path.
fn only(dir: &Path, name: &str) -> Result<PathBuf> {
    fn go(d: &Path, name: &str, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_name() == name {
                out.push(e.path());
            } else if e.path().is_dir() {
                go(&e.path(), name, out);
            }
        }
    }
    let mut out = Vec::new();
    go(dir, name, &mut out);
    if out.len() == 1 { Ok(out.remove(0)) } else { Err(Error::at(dir, format!("expected one {name}, found {}", out.len()))) }
}

/// Counts equal, different and missing, and prints the first names of what is not equal.
#[derive(Default)]
struct Count {
    equal: usize,
    different: Vec<String>,
    missing: Vec<String>,
    extra: Vec<String>,
}

impl Count {
    fn maps<V: PartialEq>(gradle: &BTreeMap<String, V>, ours: &BTreeMap<String, V>) -> Count {
        let mut c = Count::default();
        for (k, v) in gradle {
            match ours.get(k) {
                Some(o) if o == v => c.equal += 1,
                Some(_) => c.different.push(k.clone()),
                None => c.missing.push(k.clone()),
            }
        }
        c.extra = ours.keys().filter(|k| !gradle.contains_key(*k)).cloned().collect();
        c
    }
    fn print(&self, what: &str) {
        println!("{what}: {} equal, {} different, {} missing, {} extra", self.equal, self.different.len(), self.missing.len(), self.extra.len());
        for (kind, l) in [("different", &self.different), ("missing", &self.missing), ("extra", &self.extra)] {
            for n in l.iter().take(12) {
                println!("    {kind}: {n}");
            }
        }
    }
}

struct Module {
    path: String,
    dir: PathBuf,
    namespace: Option<String>,
    source_sets: Value,
}

impl Module {
    /// The folders of one kind of the source sets main, flavor, build type and variant that exist, lowest priority first.
    fn folders(&self, kind: &str, sets: &[&str]) -> Vec<PathBuf> {
        let of = |s: &&str| self.source_sets[*s][kind].as_array().cloned().unwrap_or_default();
        sets.iter().flat_map(of).filter_map(|p| p.as_str().map(PathBuf::from)).filter(|p| p.is_dir()).collect()
    }
}

fn run(model: &Path, aapt2_jar: &Path, android_jar: &Path, gradle_apk: &Path, keystore: &Path, out: &Path) -> Result<()> {
    let m: Value = serde_json::from_slice(&io(model, std::fs::read(model))?).map_err(|e| Error::at(model, e))?;
    let root = PathBuf::from(m["root"].as_str().unwrap());
    let variant = m["variant"].as_str().unwrap();
    let task_part = format!("{}{}", variant[..1].to_uppercase(), &variant[1..]);
    let app = m["modules"].as_array().unwrap().iter().find(|x| x["runtime"].is_array()).unwrap();
    let (flavor, build_type) = ("demo", "debug");
    let sets = ["main", flavor, build_type, variant];
    let modules: BTreeMap<String, Module> = m["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            let path = x["path"].as_str().unwrap().to_string();
            let namespace = x["android"]["namespace"].as_str().map(String::from);
            (path.clone(), Module { path, dir: root.join(x["dir"].as_str().unwrap()), namespace, source_sets: x["android"]["sourceSets"].clone() })
        })
        .collect();
    let app_module = &modules[app["path"].as_str().unwrap()];
    let build = app_module.dir.join("build");
    let inter = build.join("intermediates");
    let app_ns = app_module.namespace.clone().unwrap();
    let app_id = format!("{}.demo.debug", app["android"]["applicationId"].as_str().unwrap());

    // 1. The libraries.
    let t = Instant::now();
    let mut libs: Vec<(String, Vec<PathBuf>)> = Vec::new();
    let mut used_modules = Vec::new();
    for r in app["runtime"].as_array().unwrap() {
        match (r["lib"].as_str(), r["module"].as_str()) {
            (Some(l), _) => libs.push((l.into(), r["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().into()).collect())),
            (_, Some(p)) => used_modules.push(p.to_string()),
            _ => {}
        }
    }
    let store = out.join("store");
    let mut seen = BTreeSet::new(); // the model lists a file once per variant of a library that brings it
    let aar_files: Vec<(String, PathBuf)> =
        libs.iter().flat_map(|(n, f)| f.iter().map(move |f| (n.clone(), f.clone()))).filter(|(_, f)| f.extension().is_some_and(|e| e == "aar") && seen.insert(f.clone())).collect();
    let unpacked = par_map(&aar_files, THREADS, |(_, f)| {
        let checksum = f.parent().unwrap().file_name().unwrap(); // Gradle's cache keeps each file in a folder with its checksum
        aar::unpack(f, &store.join("aar").join(checksum))
    })?;
    let aars: Vec<(&str, &aar::Aar)> = aar_files.iter().map(|a| a.0.as_str()).zip(&unpacked).collect();
    println!("unpacked {} AARs in {:?}", aars.len(), t.elapsed());

    // 2. Generated resources and sources.
    let mut generated_res = Vec::new();
    let json = app_module.dir.join("google-services.json");
    let services = generated::google_services(&json, &io(&json, std::fs::read_to_string(&json))?, &app_id)?;
    let (mut gradle_files, mut our_files) = (BTreeMap::new(), BTreeMap::new());
    let crashlytics = generated::crashlytics_debug();
    let sets_of_files = [
        (format!("process{task_part}GoogleServices"), &services[..]),
        (format!("injectCrashlyticsVersionControlInfo{task_part}"), &crashlytics[1..]),
        (format!("injectCrashlyticsMappingFileId{task_part}"), &crashlytics[..1]),
        (format!("{variant}OssLicensesTask"), &generated::oss_licenses_debug()[..]),
    ];
    for (task, files) in &sets_of_files {
        let dir = out.join("generated").join(task);
        for (name, text) in *files {
            let p = dir.join(name);
            io(&p, std::fs::create_dir_all(p.parent().unwrap()).and_then(|()| std::fs::write(&p, text)))?;
            our_files.insert(format!("{task}/{name}"), text.clone().into_bytes());
        }
        generated_res.push(dir);
    }
    for f in walk(&build.join("generated/res"))? {
        gradle_files.insert(f.0, io(&f.1, std::fs::read(&f.1))?);
    }
    let (meta_name, meta) = generated::app_metadata(PLUGIN);
    let p = only(&inter.join("app_metadata"), "app-metadata.properties")?;
    gradle_files.insert("app-metadata".into(), io(&p, std::fs::read(&p))?);
    our_files.insert("app-metadata".into(), meta.clone().into_bytes());
    let p = only(&inter.join("jacoco_config_resources"), "jacoco-agent.properties")?;
    gradle_files.insert("jacoco-agent".into(), io(&p, std::fs::read(&p))?);
    our_files.insert("jacoco-agent".into(), generated::JACOCO_AGENT.1.into());
    let network = &modules[":core:network"];
    let field = [Field { java_type: "String", name: "BACKEND_URL", value: "\"http://example.com\"", comment: None }];
    let config = generated::build_config(network.namespace.as_ref().unwrap(), &BuildConfigOf::Library, true, build_type, &[("contentType", flavor)], &field)?;
    let p = only(&network.dir.join("build/generated"), "BuildConfig.java")?;
    gradle_files.insert("BuildConfig.java".into(), io(&p, std::fs::read(&p))?);
    our_files.insert("BuildConfig.java".into(), config.into_bytes());
    Count::maps(&gradle_files, &our_files).print("generated files, byte for byte");

    // 3. Resources: every file compiled for itself, then linked in the order that Gradle recorded.
    let aapt = Aapt2::new(&tandoor_android::aapt2::unpack(aapt2_jar, &store)?, THREADS);
    let flat = out.join("flat");
    io(&flat, std::fs::create_dir_all(&flat))?;
    let t = Instant::now();
    let with_res: Vec<(&str, &aar::Aar)> = aars.iter().filter(|a| a.1.res.as_ref().is_some_and(|r| has_files(r))).copied().collect();
    let aar_flat: HashMap<&str, PathBuf> = with_res.iter().map(|(n, a)| (*n, flat.join(format!("{}.zip", a.dir.file_name().unwrap().to_string_lossy())))).collect();
    par_map(&with_res, THREADS, |(n, a)| aapt.compile_aar(a.res.as_ref().unwrap(), &aar_flat[n]))?;
    println!("compiled the resources of {} AARs in {:?}", with_res.len(), t.elapsed());

    let t = Instant::now();
    let mut layers_of: HashMap<&str, Vec<PathBuf>> = HashMap::new();
    let mut tables: HashMap<&str, Table> = HashMap::new();
    let mut definitions: BTreeMap<(Type, String, String), Vec<String>> = BTreeMap::new();
    let mut count = 0;
    let own: Vec<&Module> = modules.values().filter(|m| m.namespace.is_some()).collect();
    for module in &own {
        let is_app = module.path == app_module.path;
        let mut parsed: Vec<FileSymbols> = Vec::new();
        for (i, dir) in module.folders("res", &sets).into_iter().chain(generated_res.iter().filter(|_| is_app).cloned()).enumerate() {
            let files = list_res(&dir)?;
            let symbols = par_map(&files, THREADS, parse_file)?;
            check_duplicates(&files.iter().zip(&symbols).collect::<Vec<_>>())?;
            let to = flat.join(format!("{}-{i}", module.path.replace(':', "_")));
            let jobs: Vec<_> = files.iter().map(|f| (f.clone(), to.clone())).collect();
            count += jobs.len();
            if is_app || used_modules.contains(&module.path) {
                layers_of.entry(&module.path).or_default().extend(aapt.compile_all(&jobs, false)?);
                note(&mut definitions, &module.path, &files, &symbols);
            }
            parsed.extend(symbols);
        }
        tables.insert(&module.path, Table::of_files(&parsed));
    }
    println!("compiled and parsed {count} resource files of the modules in {:?}", t.elapsed());

    let merger = inter.join(format!("incremental/{variant}/merge{task_part}Resources/merger.xml"));
    let text = io(&merger, std::fs::read_to_string(&merger))?;
    let order = roxmltree::Document::parse(&text).map_err(|e| Error::at(&merger, e))?;
    let mut layers = Vec::new();
    let mut left: BTreeSet<&str> = aar_flat.keys().copied().chain(layers_of.keys().copied()).collect();
    left.remove(app_module.path.as_str());
    for name in order.descendants().filter(|n| n.has_tag_name("dataSet")).filter_map(|n| n.attribute("config")) {
        if let Some(z) = aar_flat.get(name).filter(|_| left.remove(name)) {
            layers.push(z.clone());
        } else if let Some(l) = layers_of.get(name).filter(|_| left.remove(name)) {
            layers.extend(l.iter().cloned());
        }
    }
    if !left.is_empty() {
        return Err(Error::at(&merger, format!("these libraries have resources but are not in the order: {left:?}")));
    }
    layers.extend(layers_of[app_module.path.as_str()].iter().cloned());
    for (n, a) in &with_res {
        let files = list_res(a.res.as_ref().unwrap())?;
        note(&mut definitions, n, &files, &par_map(&files, THREADS, parse_file)?);
    }
    let shared: Vec<_> = definitions.iter().filter(|d| d.1.len() > 1).collect();
    println!("{} of {} resources are declared by more than one layer; for them the order matters, except for ids", shared.len(), definitions.len());
    for (k, l) in shared.iter().filter(|k| k.0.0 != Type::Id) {
        println!("    {}/{} {}: {}", k.0.name(), k.1, k.2, l.join(", "));
    }

    let manifest = inter.join(format!("packaged_manifests/{variant}/process{task_part}ManifestForPackage/AndroidManifest.xml"));
    let (ap, r_txt, ids) = (out.join("resources.ap_"), out.join("R.txt"), out.join("stableIds.txt"));
    let link = Link {
        android_jar,
        manifest: &manifest,
        layers: &layers,
        out: &ap,
        r_txt: &r_txt,
        stable_ids_out: Some(&ids),
        stable_ids_in: None,
        package: None,
        no_compress: &[],
        locales: &[],
        density: None, proto: false, keep_rules: None,
        split: None,
    };
    let t = Instant::now();
    let linked = aapt.link(&link)?;
    println!("linked {} layers in {:?}, warnings: {:?}", layers.len(), t.elapsed(), linked.warnings);
    for (ours, theirs, what) in [
        (&r_txt, only(&inter.join("runtime_symbol_list"), "R.txt")?, "R.txt"),
        (&ids, only(&inter.join("stable_resource_ids_file"), "stableIds.txt")?, "stableIds.txt"),
    ] {
        let lines = |p: &Path| Ok::<_, Error>(io(p, std::fs::read_to_string(p))?.lines().map(|l| (l.to_string(), ())).collect::<BTreeMap<_, _>>());
        Count::maps(&lines(&theirs)?, &lines(ours)?).print(&format!("lines of {what}"));
    }

    // 4. R classes.
    let mut total = Count::default();
    let mut jars = 0;
    for module in &own {
        let dir = module.dir.join("build/intermediates/compile_r_class_jar");
        if !dir.is_dir() {
            println!("    {}: Gradle made no compile-only R (not part of the app)", module.path);
            continue;
        }
        let ours = out.join("R.jar");
        io(&ours, std::fs::write(&ours, rclass::compile_jar(module.namespace.as_ref().unwrap(), &tables[module.path.as_str()], false)?))?;
        let c = Count::maps(&classes(&only(&dir, "R.jar")?)?, &classes(&ours)?);
        jars += 1;
        total.equal += c.equal;
        for (to, from) in [(&mut total.different, c.different), (&mut total.missing, c.missing), (&mut total.extra, c.extra)] {
            to.extend(from.into_iter().map(|n| format!("{} {n}", module.path)));
        }
    }
    total.print(&format!("classes of {jars} compile-only R.jar files, byte for byte"));

    let final_table = Table::read(&r_txt)?;
    let mut packages: Vec<(&str, Table)> = vec![(&app_ns, tables[app_module.path.as_str()].clone())];
    packages.extend(used_modules.iter().filter_map(|p| Some((modules[p].namespace.as_deref()?, tables[p.as_str()].clone()))));
    for (_, a) in &aars {
        packages.push((&a.package, a.r_txt.as_ref().map_or(Ok(Table::default()), |p| Table::read_names(p))?));
    }
    let t = Instant::now();
    let r_jar = out.join("R.jar");
    let refs: Vec<(&str, &Table)> = packages.iter().map(|p| (p.0, &p.1)).collect();
    io(&r_jar, std::fs::write(&r_jar, rclass::app_jar(&refs, &final_table, false)?))?;
    println!("wrote the R classes of {} packages in {:?}", packages.len(), t.elapsed());
    Count::maps(&classes(&only(&inter.join("compile_and_runtime_r_class_jar"), "R.jar")?)?, &classes(&r_jar)?).print("classes of the app's R.jar, byte for byte");

    // 5. Java resources, native libraries and assets.
    let t = Instant::now();
    let mut inputs = vec![
        Input { path: inter.join(format!("java_res/{variant}/process{task_part}JavaRes/out")), scope: Scope::App },
        Input { path: r_jar.clone(), scope: Scope::App },
    ];
    let mut class_jars: Vec<PathBuf> = vec![r_jar.clone()];
    for p in &used_modules {
        let m = &modules[p];
        let path = if m.namespace.is_some() {
            m.dir.join(format!("build/intermediates/java_res/{variant}/process{task_part}JavaRes/out"))
        } else {
            m.dir.join(format!("build/libs/{}.jar", m.dir.file_name().unwrap().to_string_lossy()))
        };
        if path.exists() {
            inputs.push(Input { path, scope: Scope::Module });
        }
    }
    let lib_jars = libs.iter().flat_map(|l| &l.1).filter(|f| f.extension().is_some_and(|e| e == "jar"));
    for path in lib_jars.chain(aars.iter().flat_map(|a| &a.1.jars)) {
        inputs.push(Input { path: path.clone(), scope: Scope::Library });
        class_jars.push(path.clone());
    }
    let list = |k: &str| app["android"]["packaging"][k].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect::<Vec<_>>();
    let rules = Rules::new(&list("pickFirsts"), &list("merges"), &list("excludes"))?.exclude(APK_EXCLUDES)?;
    let java = javares::merge(&inputs, &rules, &[], THREADS)?;
    println!("merged the java resources of {} inputs in {:?}, warnings: {:?}", inputs.len(), t.elapsed(), java.warnings);

    let native_inputs: Vec<Input> = aars.iter().filter_map(|a| a.1.jni.clone()).map(|path| Input { path, scope: Scope::Library }).collect();
    let native_rules = Rules::new::<&str>(&[], &[], &[])?;
    let native = native::merge(&native_inputs, &native_rules, &native::Options { abis: &[], compressed: false, threads: THREADS })?;
    println!("{} native libraries, warnings: {:?}", native.entries.len(), native.warnings);

    let mut asset_layers: Vec<PathBuf> = aars.iter().filter_map(|a| a.1.assets.clone()).collect();
    asset_layers.extend(used_modules.iter().flat_map(|p| modules[p].folders("assets", &sets)));
    asset_layers.extend(app_module.folders("assets", &sets));
    let assets = assets::merge(&asset_layers, &[])?;

    // 6. Duplicate classes.
    let t = Instant::now();
    let lists = par_map(&class_jars, THREADS, |j| dupclasses::class_list(j))?;
    let names: Vec<String> = class_jars.iter().map(|j| j.display().to_string()).collect();
    dupclasses::check(&names.iter().map(String::as_str).zip(lists.iter().map(Vec::as_slice)).collect::<Vec<_>>())?;
    println!("no duplicate among {} classes of {} jars, {:?}", lists.iter().map(Vec::len).sum::<usize>(), lists.len(), t.elapsed());

    // 7. The APK, with Gradle's dex files.
    let mut entries = apk::linked_resources(&ap)?;
    entries.extend(java.entries);
    entries.extend(native.entries);
    entries.extend(assets);
    entries.push(apk::Entry { name: meta_name.into(), source: Source::Bytes(meta.into_bytes()), stored: false });
    let dex_dir = out.join("dex");
    io(&dex_dir, std::fs::create_dir_all(&dex_dir))?;
    let gradle = Archive::open(gradle_apk)?;
    for e in gradle.entries.iter().filter(|e| e.name.ends_with(".dex") && !e.name.contains('/')) {
        let p = dex_dir.join(&e.name);
        io(&p, std::fs::write(&p, gradle.read(e)?))?;
    }
    entries.extend(apk::dex_files(&[dex_dir], false)?);
    std::thread::sleep(std::time::Duration::from_millis(100)); // files written just now are never reused
    let signer = sign::debug_signer(keystore)?;
    let (ours, state) = (out.join("app.apk"), out.join("app.apk.state"));
    let options = apk::Options { signer: Some(&signer), min_sdk: 24, level: apk::DEBUG_LEVEL, threads: THREADS, state: Some(&state) };
    let t = Instant::now();
    let r = apk::write(&ours, entries.clone(), &options)?;
    println!("wrote the APK in {:?}: {r:?}", t.elapsed());
    compare_apk(gradle_apk, &ours)?;

    // 8. The dump of aapt2 says whether resources.arsc means the same.
    let dump = |apk: &Path| -> Result<Vec<String>> {
        let exe = store.join("aapt2");
        let o = io(&exe, std::process::Command::new(&exe).arg("dump").arg("resources").arg(apk).output())?;
        if !o.status.success() {
            return Err(Error::at(apk, String::from_utf8_lossy(&o.stderr)));
        }
        Ok(String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect())
    };
    let (a, b) = (dump(gradle_apk)?, dump(&ours)?);
    let raw = a.iter().zip(&b).filter(|(x, y)| x != y).count();
    let (a, b) = (sort_flags(a), sort_flags(b));
    let differing = a.iter().zip(&b).filter(|(x, y)| x != y).count() + a.len().abs_diff(b.len());
    println!("aapt2 dump resources: {} lines, {raw} at another place, {differing} different after sorting the values inside each attribute", a.len());

    // 9. One changed dex file: the rest must come from the last APK, and the result must equal one written from scratch.
    let mut changed = entries.clone();
    let last = changed.iter_mut().find(|e| e.name == "classes3.dex").unwrap();
    let mut data = last.source.read()?;
    data.reverse();
    last.source = Source::Bytes(data);
    let t = Instant::now();
    let r = apk::write(&ours, changed.clone(), &options)?;
    println!("wrote it again with one changed dex file in {:?}: {r:?}", t.elapsed());
    let fresh = out.join("fresh.apk");
    apk::write(&fresh, changed, &apk::Options { state: None, ..options })?;
    let same = io(&ours, std::fs::read(&ours))? == io(&fresh, std::fs::read(&fresh))?;
    println!("the incremental APK is {} the one written from scratch", if same { "byte for byte" } else { "NOT" });
    let options = apk::Options { signer: Some(&signer), min_sdk: 24, level: apk::DEBUG_LEVEL, threads: THREADS, state: Some(&state) };
    let r = apk::write(&ours, entries, &options)?;
    println!("back to the original: {r:?}");
    Ok(())
}

fn has_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| e.path().is_dir())
}

fn walk(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in io(&d, std::fs::read_dir(&d))?.flatten() {
            if e.path().is_dir() {
                todo.push(e.path());
            } else {
                out.push((e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), e.path()));
            }
        }
    }
    Ok(out)
}

fn note(all: &mut BTreeMap<(Type, String, String), Vec<String>>, layer: &str, files: &[tandoor_android::aapt2::ResFile], symbols: &[FileSymbols]) {
    for (f, s) in files.iter().zip(symbols) {
        let config = f.folder.split_once('-').map_or("", |c| c.1);
        for (k, n, _) in &s.definitions {
            let l = all.entry((*k, n.clone(), config.into())).or_default();
            if l.last().map(String::as_str) != Some(layer) {
                l.push(layer.into());
            }
        }
    }
}

fn classes(jar: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let zip = Archive::open(jar)?;
    zip.entries.iter().filter(|e| e.name.ends_with(".class")).map(|e| Ok((e.name.clone(), zip.read(e)?))).collect()
}

/// Binary XML keeps the line of every element; Android's own XML compiler counts lines differently than aapt2.
fn without_lines(data: &[u8]) -> Option<Vec<u8>> {
    let mut d = data.to_vec();
    let u16_at = |d: &[u8], i: usize| Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?));
    let u32_at = |d: &[u8], i: usize| Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize);
    if u16_at(&d, 0)? != 3 {
        return None;
    }
    let mut at = 8;
    while at < d.len() {
        if (0x100..=0x104).contains(&u16_at(&d, at)?) {
            d.get_mut(at + 8..at + 12)?.fill(0);
        }
        at += u32_at(&d, at + 4)?.max(8);
    }
    Some(d)
}

fn compare_apk(gradle: &Path, ours: &Path) -> Result<()> {
    let (a, b) = (Archive::open(gradle)?, Archive::open(ours)?);
    let mut kinds: BTreeMap<&str, (Count, usize)> = BTreeMap::new();
    let mut methods = Vec::new();
    let kind = |n: &str| match n {
        n if n.ends_with(".dex") && !n.contains('/') => "dex (Gradle's own)",
        n if n.starts_with("lib/") => "native libraries",
        n if n.starts_with("assets/") => "assets",
        n if n.starts_with("res/") && n.ends_with(".xml") => "res/ XML",
        n if n.starts_with("res/") => "res/ other files",
        "resources.arsc" | "AndroidManifest.xml" => "manifest and table",
        _ => "java resources",
    };
    for e in &a.entries {
        let (c, lines) = kinds.entry(kind(&e.name)).or_default();
        let Some(o) = b.find(&e.name) else {
            c.missing.push(e.name.clone());
            continue;
        };
        if o.method != e.method {
            methods.push(format!("{} ({} here, {} there)", e.name, o.method, e.method));
        }
        let (x, y) = (a.read(e)?, b.read(o)?);
        if x == y {
            c.equal += 1;
        } else if without_lines(&x).is_some_and(|x| Some(x) == without_lines(&y)) {
            *lines += 1;
        } else {
            c.different.push(format!("{} ({} bytes here, {} there)", e.name, y.len(), x.len()));
        }
    }
    for o in b.entries.iter().filter(|o| a.find(&o.name).is_none()) {
        kinds.entry(kind(&o.name)).or_default().0.extra.push(o.name.clone());
    }
    println!("the APK: {} entries here, {} there", b.entries.len(), a.entries.len());
    for (k, (c, lines)) in &kinds {
        c.print(&format!("  {k}{}", if *lines > 0 { format!(", {lines} equal except for line numbers and") } else { String::new() }));
    }
    println!("  stored or compressed differently: {}", methods.len());
    methods.iter().take(12).for_each(|m| println!("    {m}"));
    Ok(())
}

/// aapt2 sorts the names of enum and flag values, Android's build keeps the order of the source file.
fn sort_flags(lines: Vec<String>) -> Vec<String> {
    let id_type = lines.iter().find_map(|l| l.strip_prefix("  type id id=")).and_then(|l| l.get(..2)).unwrap_or("??");
    let id_type = format!("(0x7f{id_type}");
    let is_flag = |l: &str| l.starts_with("        ") && l.contains(&id_type) && l.contains(")=0x");
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut start = 0;
    for l in lines {
        if !is_flag(&l) {
            out[start..].sort();
            out.push(l);
            start = out.len();
        } else {
            out.push(l);
        }
    }
    out[start..].sort();
    out
}
