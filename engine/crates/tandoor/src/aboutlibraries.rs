//! AboutLibraries 15.3.0. Its index merges POMs, license texts and custom
//! definitions into a raw Android resource. Preserve the validated records for
//! the selected graph, never the report or a reference to a machine's build/.
use crate::{
    engine::hash,
    files,
    lock::{key, Lock},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
use tandoor_resolve::net::sha256;
use tandoor_xdl::project::{upper, Module};

pub const PLUGINS: [&str; 2] = [
    "com.mikepenz.aboutlibraries.plugin.AboutLibrariesPlugin",
    "com.mikepenz.aboutlibraries.plugin.AboutLibrariesPluginAndroid",
];
// com.mikepenz.aboutlibraries.plugin:aboutlibraries-plugin:15.3.0
const JAR: &str = "2269b1997e687ac020f4323d325863719ac20cb47a1bc0b1802788f1593dcbae";

// Groovy writes properties in declaration order and omits nulls. Refuse any
// record we cannot reproduce exactly.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Developer {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    organisation_url: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Organization {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scm {
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    developer_connection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Funding {
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Library {
    #[serde(skip_serializing_if = "Option::is_none")]
    unique_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    website: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    developers: Option<Vec<Developer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<Organization>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scm: Option<Scm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    licenses: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    funding: Option<Vec<Funding>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct License {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    internal_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spdx_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Container {
    libraries: Vec<Library>,
    licenses: BTreeMap<String, License>,
}

/// Escape non-ASCII characters as lowercase `\uXXXX` (UTF-16 code units),
/// matching Groovy's DefaultJsonGenerator without disableUnicodeEscaping().
fn escape_groovy_json(compact: &str) -> String {
    let mut out = String::with_capacity(compact.len());
    for ch in compact.chars() {
        if (ch as u32) > 0x7f {
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Reproduce `groovy.json.JsonOutput.prettyPrint` (4-space indentation,
/// space after `:`, indented blank line inside empty `[]`/`{}`, no trailing newline).
fn groovy_pretty_print(compact: &str) -> String {
    let mut out = String::with_capacity(compact.len() + compact.len() / 2);
    let mut indent = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let push_indent = |out: &mut String, n: usize| {
        out.push('\n');
        for _ in 0..n * 4 {
            out.push(' ');
        }
    };
    for ch in compact.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            '{' | '[' => {
                out.push(ch);
                indent += 1;
                push_indent(&mut out, indent);
            }
            '}' | ']' => {
                indent = indent.saturating_sub(1);
                push_indent(&mut out, indent);
                out.push(ch);
            }
            ',' => {
                out.push(',');
                push_indent(&mut out, indent);
            }
            ':' => out.push_str(": "),
            c if c.is_ascii_whitespace() => {}
            other => out.push(other),
        }
    }
    out
}

fn generate(pretty: bool, rows: &[String], expected: &str) -> Option<Vec<u8>> {
    let mut libraries = Vec::new();
    let mut licenses = BTreeMap::new();
    for row in rows {
        if let Some(body) = row.strip_prefix("L ") {
            let lib: Library = serde_json::from_str(body).ok()?;
            libraries.push(lib);
        } else if let Some(rest) = row.strip_prefix("C ") {
            let (id, body) = rest.split_once(' ')?;
            let lic: License = serde_json::from_str(body).ok()?;
            if licenses.insert(id.to_string(), lic).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    let container = Container { libraries, licenses };
    let compact = serde_json::to_string(&container).ok()?;
    let escaped = escape_groovy_json(&compact);
    let text = if pretty {
        groovy_pretty_print(&escaped)
    } else {
        escaped
    };
    let bytes = text.into_bytes();
    (sha256(&bytes) == expected).then_some(bytes)
}

fn graph(lock: &Lock, path: &str, variant: &str, resource: &str, config: &[String]) -> Option<String> {
    let mut parts = vec![path, variant, resource];
    let mut has_any = false;
    for kind in ["compile", "runtime"] {
        let k = key(kind, path, variant);
        let Some(list) = lock.lists.get(&k) else {
            continue;
        };
        has_any = true;
        parts.push(kind);
        for id in list {
            parts.push(id);
            if !id.starts_with(':') {
                for entry in lock.libraries.get(id)? {
                    parts.extend([entry.file.as_str(), entry.sum.as_str()]);
                }
            }
        }
    }
    parts.push("definitions");
    parts.extend(config.iter().map(String::as_str));
    has_any.then(|| hash(parts))
}

/// Custom library, license and funding definitions are read while collecting,
/// but Gradle's build files only name their folder. Rows are the folder, then
/// a checksum for each file.
fn config(root: &Path, dir: &str) -> Option<Vec<String>> {
    if dir.is_empty() || dir.contains(['\n', '\r']) { return None; }
    let mut at = root.to_path_buf();
    for c in Path::new(dir).components() {
        let std::path::Component::Normal(part) = c else { return None };
        at.push(part);
        if !at.symlink_metadata().ok()?.is_dir() { return None; }
    }
    // A missing directory entry, symlink or unreadable file must invalidate
    // the snapshot, even if only a newly added definition is affected.
    let mut pending = vec![at];
    let mut files = Vec::new();
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(folder).ok()? {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            let file = entry.path();
            if kind.is_dir() {
                pending.push(file);
            } else if !kind.is_file() {
                return None;
            } else if entry.file_name() != ".DS_Store" {
                let name = file.strip_prefix(root).ok()?.to_str()?;
                if name.contains(['\n', '\r']) { return None; }
                files.push((name.to_string(), files::sha256(&file).ok()?));
            }
        }
    }
    files.sort_unstable();
    let mut rows = vec![format!("D {dir}")];
    rows.extend(files.into_iter().map(|(name, sum)| format!("F {sum} {name}")));
    Some(rows)
}

fn unchanged(root: &Path, rows: &[String]) -> bool {
    match rows.first() {
        None => true,
        Some(first) => first.strip_prefix("D ").and_then(|dir| config(root, dir)).is_some_and(|now| now == rows),
    }
}

/// The rows of the custom definitions, then those of the index.
fn split(rows: &[String]) -> (&[String], &[String]) {
    rows.split_at(rows.iter().take_while(|r| r.starts_with("D ") || r.starts_with("F ")).count())
}

pub fn edges(path: &str, variant: &str) -> [String; 4] {
    let v = upper(variant);
    let task = format!("{path}:prepareLibraryDefinitions{v}");
    [
        format!("task {task} wired to {path}:extractDeepLinks{v}"),
        format!("task {task} wired to {path}:map{v}SourceSetPaths"),
        format!("task {task} wired to {path}:merge{v}Resources"),
        format!("task {task} wired to {path}:package{v}Resources"),
    ]
}

pub fn metadata(x: &Value, m: &Module, lock: &Lock, root: &Path) -> Option<(String, Vec<String>)> {
    let data = &x["aboutLibraries"];
    if !data.is_object() {
        return None;
    }
    let res = m.android.as_ref()?.about_libraries_resource.as_deref()?;
    let v = x["variant"].as_str()?;
    let kind = x["kind"].as_str()?;
    if !matches!(kind, "androidApplication" | "androidLibrary" | "kmpLibrary")
        || x["path"] != m.path
        || m.path == ":"
        || !x["plugins"]
            .as_array()?
            .iter()
            .any(|p| p.as_str().is_some_and(|s| PLUGINS.contains(&s)))
        || data["resource"] != res
        || data["plugin"] != JAR
    {
        return None;
    }
    let task_variant = data["taskVariant"].as_str()?;
    if task_variant != v && !(kind == "kmpLibrary" && task_variant == "androidMain") {
        return None;
    }
    let consumers = data["consumers"].as_array()?;
    let suffix = upper(task_variant);
    let merge = format!("{path}:merge{suffix}Resources", path = m.path);
    let package = format!("{path}:package{suffix}Resources", path = m.path);
    if consumers.is_empty() || consumers.iter().any(|c| c != &merge && c != &package) {
        return None;
    }
    let pretty = data["prettyPrint"].as_bool()?;
    let sum = data["sha256"].as_str()?;
    let definitions = if !data["config"].is_null() {
        let files = data["config"]["files"].as_object()?;
        let now = config(root, data["config"]["dir"].as_str()?)?;
        if now.len() != files.len() + 1
            || !files.iter().all(|(name, sum)| sum.as_str().is_some_and(|sum| now.contains(&format!("F {sum} {name}"))))
        {
            return None;
        }
        now
    } else { vec![] };
    let mut rows = vec![
        graph(lock, &m.path, v, res, &definitions)?,
        sum.to_string(),
        if pretty { "pretty" } else { "compact" }.into(),
    ];
    rows.extend(definitions);
    let start = rows.len();
    for lib in data["libraries"].as_array()? {
        rows.push(format!("L {}", lib));
    }
    for (id, lic) in data["licenses"].as_object()? {
        if id.is_empty() || id.contains([' ', '\n', '\r']) {
            return None;
        }
        rows.push(format!("C {id} {lic}"));
    }
    generate(pretty, &rows[start..], sum)?;
    Some((key("aboutlibraries", &m.path, v), rows))
}

pub fn resource(lock: &Lock, root: &Path, path: &str, variant: &str, name: &str) -> Result<Vec<u8>, String> {
    let rows = lock.list(&key("aboutlibraries", path, variant));
    if let [stamp, sum, style, records @ ..] = rows {
        let pretty = match style.as_str() {
            "compact" => false,
            "pretty" => true,
            _ => return Err(format!("{path}: invalid AboutLibraries format in tandoor.lock")),
        };
        let (config, records) = split(records);
        if !unchanged(root, config) {
            return Err(format!("{path}: AboutLibraries definitions changed. Run `tandoor import --variant {variant}` again"));
        }
        if graph(lock, path, variant, name, config).as_ref() == Some(stamp) {
            if let Some(bytes) = generate(pretty, records, sum) {
                return Ok(bytes);
            }
        }
    }
    Err(format!(
        "{path}: missing or changed AboutLibraries metadata for {variant}. Run `tandoor import --variant {variant}` again"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Entry;

    #[test]
    fn empty_and_populated_indexes_match_groovy_compact_and_pretty_output() {
        let mut lock = Lock::default();
        let id = "org.jetbrains:annotations:13.0";
        let name = "raw/aboutlibraries.json";
        lock.libraries.insert(
            id.into(),
            vec![Entry {
                file: "annotations-13.0.jar".into(),
                sum: sha256(b"jar-bytes"),
                from: "mavenCentral".into(),
                at: None,
            }],
        );
        lock.lists.insert(key("compile", ":app", "debug"), vec![id.into()]);
        lock.lists.insert(key("runtime", ":app", "debug"), vec![id.into()]);

        // Empty index (e.g. KMP Android default androidMain mismatch)
        let empty = br#"{"libraries":[],"licenses":{}}"#;
        let rows = vec![
            graph(&lock, ":app", "debug", name, &[]).unwrap(),
            sha256(empty),
            "compact".into(),
        ];
        lock.lists.insert(key("aboutlibraries", ":app", "debug"), rows);
        assert_eq!(resource(&lock, Path::new("."), ":app", "debug", name).unwrap(), empty);

        // Real library + license record with Unicode escaping (é -> \u00e9)
        let expected_compact = concat!(
            r#"{"libraries":[{"uniqueId":"org.jetbrains:annotations","artifactVersion":"13.0","#,
            r#""name":"Annot\u00e9","developers":[{"name":"JetBrains Team","#,
            r#""organisationUrl":"http://www.jetbrains.com"}],"scm":{"url":"https://example.com"},"#,
            r#""licenses":["Apache-2.0"],"funding":[]}],"licenses":{"Apache-2.0":{"name":"Apache License 2.0","#,
            r#""url":"https://spdx.org/licenses/Apache-2.0.html","content":"Line 1\nLine 2","#,
            r#""internalHash":"Apache-2.0","spdxId":"Apache-2.0","hash":"Apache-2.0"}}}"#,
        );
        let parsed: Value = serde_json::from_str(expected_compact).unwrap();
        let lib_row = format!("L {}", parsed["libraries"][0]);
        let lic_row = format!("C Apache-2.0 {}", parsed["licenses"]["Apache-2.0"]);
        let rows = vec![
            graph(&lock, ":app", "debug", name, &[]).unwrap(),
            sha256(expected_compact.as_bytes()),
            "compact".into(),
            lib_row.clone(),
            lic_row.clone(),
        ];
        lock.lists.insert(key("aboutlibraries", ":app", "debug"), rows);
        let saved = Lock::parse(&lock.text()).unwrap();
        assert_eq!(
            resource(&saved, Path::new("."), ":app", "debug", name).unwrap(),
            expected_compact.as_bytes()
        );

        // Pretty-printed Groovy format (indented empty array + 4-space indent + no trailing newline)
        let expected_pretty = groovy_pretty_print(expected_compact);
        assert!(expected_pretty.contains("\"funding\": [\n                \n            ]"));
        assert!(!expected_pretty.ends_with('\n'));
        let rows_pretty = vec![
            graph(&lock, ":app", "debug", name, &[]).unwrap(),
            sha256(expected_pretty.as_bytes()),
            "pretty".into(),
            lib_row,
            lic_row,
        ];
        lock.lists.insert(key("aboutlibraries", ":app", "debug"), rows_pretty);
        assert_eq!(
            resource(&lock, Path::new("."), ":app", "debug", name).unwrap(),
            expected_pretty.as_bytes()
        );

        // Tampering with destination, variant, runtime classpath, or library checksum fails closed.
        assert!(resource(&lock, Path::new("."), ":app", "debug", "raw/other.json").is_err());
        assert!(resource(&lock, Path::new("."), ":app", "release", name).is_err());
        let mut altered = lock.clone();
        altered.lists.get_mut(&key("runtime", ":app", "debug")).unwrap().push(":extra".into());
        assert!(resource(&altered, Path::new("."), ":app", "debug", name).is_err());
        let mut mutated = lock.clone();
        mutated.libraries.get_mut(id).unwrap()[0].sum = sha256(b"other");
        assert!(resource(&mutated, Path::new("."), ":app", "debug", name).is_err());
    }

    #[test]
    fn custom_definitions_are_inputs() {
        let root = std::env::temp_dir().join(files::unique());
        let dir = root.join("config/libraries");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.json"), "{}").unwrap();
        let rows = config(&root, "config").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(unchanged(&root, &rows));
        std::fs::write(root.join("config/.DS_Store"), "x").unwrap();
        assert!(unchanged(&root, &rows));
        std::fs::write(dir.join("b.json"), "{}").unwrap();
        assert!(!unchanged(&root, &rows), "an added definition");
        std::fs::remove_file(dir.join("b.json")).unwrap();
        let mut lock = Lock::default();
        lock.lists.insert(key("runtime", ":app", "debug"), vec![]);
        let stamp = |defs: &[String]| graph(&lock, ":app", "debug", "raw/about.json", defs).unwrap();
        assert_ne!(stamp(&rows), stamp(&[]), "removing the config section must invalidate the graph");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&dir, dir.join("cycle")).unwrap();
            assert!(!unchanged(&root, &rows), "a new directory symlink");
            std::fs::remove_file(dir.join("cycle")).unwrap();
            symlink(root.join("config"), root.join("link")).unwrap();
            assert!(config(&root, "link/libraries").is_none());
            std::fs::rename(dir.join("a.json"), root.join("same.json")).unwrap();
            symlink(root.join("same.json"), dir.join("a.json")).unwrap();
            assert!(!unchanged(&root, &rows), "a symlink to identical bytes");
            std::fs::remove_file(dir.join("a.json")).unwrap();
        }
        std::fs::write(dir.join("a.json"), "{ }").unwrap();
        assert!(!unchanged(&root, &rows), "a changed definition");
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!unchanged(&root, &rows), "a missing folder");
        for dir in ["", "../config", "/config"] { assert!(config(&root, dir).is_none()); }
    }

    #[test]
    fn refuses_unknown_fields_in_library_or_license_records() {
        let bad = r#"L {"uniqueId":"a:b","unexpected":true}"#;
        let sum = sha256(b"anything");
        assert!(generate(false, &[bad.into()], &sum).is_none());
    }
}
