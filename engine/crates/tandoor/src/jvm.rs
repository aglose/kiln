//! Standalone Gradle JVM applications use the ordinary JVM library build.
//! In an imported project only a successful comparison authorizes exporting a
//! launch class path. In a project written in XDL the current lock does.
use crate::{
    engine::hash,
    files,
    lock::{key, Entry, Lock},
    Engine,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

const PREFIX: &str = "jvmApplication ";

pub fn applications(model: &Value) -> impl Iterator<Item = &Value> {
    model["modules"].as_array().into_iter().flatten().filter(|x| x["jvmApplication"] == true)
}

fn external(x: &Value) -> bool {
    x["runtime"].as_array().is_some_and(|a| a.iter().all(|e| e["module"].is_null() && e["local"] != true))
}

fn jars<'a>(lock: &'a Lock, path: &str) -> Result<Vec<(&'a str, &'a Entry)>, String> {
    let names = lock
        .lists
        .get(&key("runtime", path, ""))
        .ok_or_else(|| format!("{path}: missing runtime class path in tandoor.lock"))?;
    let mut jars = vec![];
    for name in names {
        let entries = lock
            .libraries
            .get(name)
            .filter(|v| !v.is_empty() && !name.starts_with([':', '.']))
            .ok_or_else(|| format!("{path}: runtime export requires external JARs, found {name}"))?;
        for e in entries {
            if !e.file.ends_with(".jar")
                || Path::new(&e.file).file_name() != Some(e.file.as_ref())
                || e.sum.len() != 64
                || !e.sum.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(format!("{path}: invalid locked runtime JAR for {name}"));
            }
            jars.push((name.as_str(), e));
        }
    }
    Ok(jars)
}

// Also compare Gradle's actual ordered files. Component order alone misses
// failed downloads, transforms and multiple artifacts from one component.
pub fn compare(lock: &Lock, x: &Value) -> Result<(), String> {
    let path = x["path"].as_str().ok_or("missing JVM application path")?;
    if x["kind"] != "jvmLibrary"
        || !x["variant"].as_str().unwrap_or("").is_empty()
        || !x["compile"].is_array()
        || !x["runtime"].is_array()
    {
        return Err(format!("{path}: missing variantless Gradle JVM compile or runtime class path"));
    }
    if !lock.lists.contains_key(&key("runtime", path, ""))
        || !x["compile"].as_array().unwrap().is_empty() && !lock.lists.contains_key(&key("compile", path, ""))
    {
        return Err(format!("{path}: missing JVM application class path in tandoor.lock"));
    }
    // Projects and local files still get a graph comparison, but no export.
    if external(x) {
        let files = x["runtimeFiles"].as_array().ok_or_else(|| format!("{path}: missing Gradle runtime files"))?;
        let ours = jars(lock, path)?;
        if files.len() != ours.len()
            || files.iter().zip(ours).any(|(f, (_, e))| {
                f["sha256"] != e.sum || (f["file"] != e.file && e.at.as_ref().is_none_or(|at| f["file"] != *at))
            })
        {
            return Err(format!("{path}: runtime JAR files, checksums or order differ from Gradle"));
        }
    }
    Ok(())
}

// Include the module, Gradle comparison and complete ordered lock in each
// stamp. An ordinary relock never creates or copies these records.
fn stamp(lock: &Lock, path: &str) -> String {
    let mut base = lock.clone();
    base.lists.retain(|k, _| !k.starts_with(PREFIX));
    hash([path, &base.text()])
}

pub fn record(lock: &mut Lock, model: &Value) {
    for x in applications(model).filter(|x| external(x)) {
        let path = x["path"].as_str().unwrap();
        let value = stamp(lock, path);
        lock.lists.insert(format!("{PREFIX}{path}"), vec![value]);
    }
}

// A saved model may predate JVM application support. Missing evidence
// must not silently turn a locked application back into an ordinary library.
pub fn check_model(lock: &Lock, model: &Value) -> Result<(), String> {
    for path in lock.lists.keys().filter_map(|k| k.strip_prefix(PREFIX)) {
        if !applications(model).any(|x| x["path"] == path && external(x)) {
            return Err(format!("{path}: missing Gradle JVM application runtime comparison"));
        }
        verified(lock, path)?;
    }
    Ok(())
}

/// Any trace of an import keeps the rule for imports, so that a relock, a
/// refused comparison or an application that Gradle has not confirmed cannot
/// pass for a project that never had one. Without a trace there is nothing to
/// be stale against but the build files, which the caller has already checked.
pub fn verified(lock: &Lock, path: &str) -> Result<(), String> {
    if !lock.lists.keys().any(|k| k == "import" || k == "gaps" || k.starts_with(PREFIX)) {
        return jars(lock, path).map(|_| ());
    }
    if !matches!(lock.list("import"), [_, stamp] if stamp != "unknown")
        || !lock.list("gaps").is_empty()
        || lock.list(&format!("{PREFIX}{path}")) != [stamp(lock, path)]
    {
        return Err(format!("{path}: runtime export needs a current Gradle JVM application comparison with external JARs only. Run `tandoor import` again"));
    }
    Ok(())
}

pub fn classpath(engine: &Engine, path: &str, jar: &Path) -> Result<Vec<PathBuf>, String> {
    let mut result = vec![jar.canonicalize().map_err(files::err(jar))?];
    for (name, entry) in jars(&engine.lock, path)? {
        let file = engine.store.find(name, entry)?;
        let file = file.canonicalize().map_err(files::err(&file))?;
        if files::sha256(&file)? != entry.sum {
            return Err(format!("{name}: runtime JAR checksum differs from tandoor.lock"));
        }
        result.push(file);
    }
    for file in &result {
        if !file.is_file() || file.to_str().is_none() || std::env::join_paths([file]).is_err() {
            return Err(format!("{path}: invalid JVM class path entry"));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn application() -> (Lock, Value) {
        let mut lock = Lock::default();
        let mut deps = vec![];
        let mut files = vec![];
        for n in ["a", "b"] {
            let lib = format!("g:{n}:1");
            let file = format!("{n}.jar");
            let sum = n.repeat(64);
            deps.push(json!({"lib":lib, "files":[file]}));
            files.push(json!({"file":file, "sha256":sum}));
            lock.lists.entry("runtime :server".into()).or_default().push(lib.clone());
            lock.libraries.insert(lib, vec![Entry { file, sum, from: "repo".into(), at: None }]);
        }
        lock.lists.insert("import".into(), vec!["debug".into(), "gradle-inputs".into()]);
        let model = json!({"modules":[{"path":":server","kind":"jvmLibrary","jvmApplication":true,
            "compile":[], "runtime":deps, "runtimeFiles":files}]});
        (lock, model)
    }

    #[test]
    fn empty_runtime_survives_round_trip() {
        let (mut lock, mut model) = application();
        lock.lists.get_mut("runtime :server").unwrap().clear();
        lock.libraries.clear();
        model["modules"][0]["runtime"] = json!([]);
        model["modules"][0]["runtimeFiles"] = json!([]);
        assert_eq!(lock.against(&model), (vec![], vec![]));
        record(&mut lock, &model);
        let lock = Lock::parse(&lock.text()).unwrap();
        verified(&lock, ":server").unwrap();
        assert!(jars(&lock, ":server").unwrap().is_empty());
    }

    #[test]
    fn project_and_local_dependencies_can_import_without_runtime_export() {
        for (dep, name) in [
            (json!({"module":":lib"}), ":lib"),
            (json!({"local":true,"lib":"local.jar","files":["/sample/server/libs/local.jar"]}), "./server/libs/local.jar"),
        ] {
            let (mut lock, mut model) = application();
            model["root"] = json!("/sample");
            model["modules"][0]["runtime"] = json!([dep]);
            model["modules"][0]["runtimeFiles"] = Value::Null;
            lock.lists.insert("runtime :server".into(), vec![name.into()]);
            assert_eq!(lock.against(&model), (vec![], vec![]));
            record(&mut lock, &model);
            assert!(verified(&lock, ":server").is_err());
        }
    }

    #[test]
    fn runtime_needs_both_ordered_views_and_locked_files() {
        let (mut lock, model) = application();
        assert_eq!(lock.against(&model), (vec![], vec![]));
        for k in ["runtime", "runtimeFiles"] {
            let mut changed = model.clone();
            changed["modules"][0][k].as_array_mut().unwrap().reverse();
            assert!(!lock.against(&changed).0.is_empty());
            changed["modules"][0][k] = Value::Null;
            assert!(!lock.against(&changed).0.is_empty());
        }
        lock.libraries.get_mut("g:a:1").unwrap()[0].sum = "c".repeat(64);
        assert!(!lock.against(&model).0.is_empty());
        lock.lists.remove("runtime :server");
        assert!(!lock.against(&model).0.is_empty());
    }

    #[test]
    fn only_an_import_of_this_application_and_lock_authorizes_export() {
        let (mut lock, model) = application();
        assert!(verified(&lock, ":server").is_err());
        record(&mut lock, &model);
        let mut lock = Lock::parse(&lock.text()).unwrap();
        verified(&lock, ":server").unwrap();
        check_model(&lock, &model).unwrap();
        let old_model = json!({"modules":[{"path":":server","kind":"jvmLibrary","compile":[]}]});
        assert!(check_model(&lock, &old_model).is_err());
        assert!(verified(&lock, ":other").is_err());
        lock.lists.get_mut("runtime :server").unwrap().reverse();
        assert!(verified(&lock, ":server").is_err());
        lock.lists.get_mut("runtime :server").unwrap().reverse();
        lock.lists.get_mut("import").unwrap()[1].push('!');
        assert!(verified(&lock, ":server").is_err());
    }

    #[test]
    fn a_lock_without_an_import_exports_its_own_external_runtime() {
        let (mut lock, model) = application();
        lock.lists.remove("import");
        // The scope alone does not say that Gradle was compared.
        lock.lists.insert("import scope".into(), vec!["android".into()]);
        let hand = Lock::parse(&lock.text()).unwrap();
        verified(&hand, ":server").unwrap();
        assert!(verified(&hand, ":other").unwrap_err().contains("missing runtime class path"));

        // Whatever an import left behind still needs its comparison.
        for (key, value) in [("import", vec![]), ("import", vec!["pending"]), ("import", vec!["debug", "unknown"]),
            ("import", vec!["debug", "gradle-inputs"]), ("gaps", vec!["a plugin"]), ("jvmApplication :server", vec!["old"]),
            ("jvmApplication :other", vec!["old"])] {
            let mut left = hand.clone();
            left.lists.insert(key.into(), value.iter().map(|v| v.to_string()).collect());
            assert!(verified(&left, ":server").unwrap_err().contains("tandoor import"), "{key} {value:?}");
        }
        // Dropping only the record of the import does not free the application's.
        let (mut imported, _) = application();
        record(&mut imported, &model);
        imported.lists.remove("import");
        assert!(verified(&imported, ":server").is_err());

        for name in [":lib", "./server/libs/local.jar", "g:unlocked:1"] {
            let mut other = hand.clone();
            other.lists.get_mut("runtime :server").unwrap().push(name.into());
            assert!(verified(&other, ":server").unwrap_err().contains("external JARs"), "{name}");
        }
        let mut aar = hand.clone();
        aar.libraries.get_mut("g:a:1").unwrap()[0].file = "a.aar".into();
        assert!(verified(&aar, ":server").unwrap_err().contains("invalid locked runtime JAR"));
    }
}
