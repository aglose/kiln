//! Licensee 1.14.1. Its resolution includes POM-only modules and ignores
//! configured coordinates. Preserve validated metadata for the selected graph,
//! never the report file or a reference to the importing machine's build/.
use crate::{
    engine::hash,
    lock::{key, Lock},
};
use tandoor_resolve::net::sha256;
use tandoor_xdl::project::{upper, Module};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PLUGIN: &str = "app.cash.licensee.LicenseePlugin";
const JAR: &str = "91212c82306ffdbd908788c1cf7a68bd9aff18dc41c972bd367a15a8fbb0f3e8";
const COPY: &str = "046c2c603330421c9db3e59dfc5ca9097d7547d0c41fc8e3a7c9b0f0e4cea42f";

// Field order, omitted defaults, indentation and the trailing newline all
// affect APK bytes. Refuse any input we cannot reproduce exactly.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Artifact {
    group_id: String,
    artifact_id: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spdx_licenses: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unknown_licenses: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scm: Option<Value>,
}

fn generate(rows: &[String], expected: &str) -> Option<Vec<u8>> {
    if rows.is_empty() {
        return None;
    }
    let artifacts: Vec<Artifact> = rows
        .iter()
        .map(|s| serde_json::from_str(s))
        .collect::<Result<_, _>>()
        .ok()?;
    let mut bytes = vec![];
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    artifacts
        .serialize(&mut serde_json::Serializer::with_formatter(&mut bytes, fmt))
        .ok()?;
    bytes.push(b'\n');
    (sha256(&bytes) == expected).then_some(bytes)
}

fn graph(lock: &Lock, path: &str, variant: &str, asset: &str) -> Option<String> {
    let runtime = lock.lists.get(&key("runtime", path, variant))?;
    let mut parts = vec![path, variant, asset];
    for id in runtime {
        parts.push(id);
        if !id.starts_with(':') {
            for entry in lock.libraries.get(id)? {
                parts.extend([entry.file.as_str(), entry.sum.as_str()]);
            }
        }
    }
    Some(hash(parts))
}

pub fn edges(path: &str, variant: &str) -> [String; 2] {
    let v = upper(variant);
    let copy = format!("{path}:copy{v}LicenseeReportToAssets");
    [
        format!("task {copy} wired to {path}:merge{v}Assets"),
        format!("task {path}:licenseeAndroid{v} wired to {copy}"),
    ]
}

pub fn metadata(x: &Value, m: &Module, lock: &Lock) -> Option<(String, Vec<String>)> {
    let data = &x["licensee"];
    let asset = m.android.as_ref()?.licensee_asset.as_deref()?;
    let v = x["variant"].as_str()?;
    if x["kind"] != "androidApplication"
        || x["path"] != m.path
        || m.path == ":"
        || !x["plugins"].as_array()?.iter().any(|p| p == PLUGIN)
        || data["asset"] != asset
        || data["plugin"] != JAR
        || !matches!(data["copy"].as_str(), Some(COPY | JAR))
        || !edges(&m.path, v).iter().all(|e| {
            x["extraWork"]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s == e))
        })
    {
        return None;
    }
    let sum = data["sha256"].as_str()?;
    let mut rows = vec![graph(lock, &m.path, v, asset)?, sum.to_string()];
    rows.extend(data["artifacts"].as_array()?.iter().map(Value::to_string));
    generate(&rows[2..], sum)?;
    Some((key("licensee", &m.path, v), rows))
}

pub fn asset(lock: &Lock, path: &str, variant: &str, name: &str) -> Result<Vec<u8>, String> {
    let rows = lock.list(&key("licensee", path, variant));
    if let [stamp, sum, artifacts @ ..] = rows {
        if graph(lock, path, variant, name).as_ref() == Some(stamp) {
            if let Some(bytes) = generate(artifacts, sum) {
                return Ok(bytes);
            }
        }
    }
    Err(format!("{path}: missing or changed Licensee metadata for {variant}. Run `tandoor import --variant {variant}` again"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Entry;

    #[test]
    fn report_is_bound_to_the_variant_destination_and_runtime_bytes() {
        let mut lock = Lock::default();
        let id = "example:lib:1";
        let name = "licenses.json";
        lock.libraries.insert(
            id.into(),
            vec![Entry {
                file: "lib-1.jar".into(),
                sum: sha256(b"original"),
                from: "repo".into(),
                at: None,
            }],
        );
        let runtime = key("runtime", ":app", "debug");
        lock.lists.insert(runtime.clone(), vec![id.into()]);
        let expected = br#"[
    {
        "groupId": "example",
        "artifactId": "lib",
        "version": "1",
        "unknownLicenses": [
            {
                "name": "Example"
            }
        ]
    }
]
"#;
        let data = serde_json::from_slice::<Value>(expected).unwrap();
        let rows = vec![
            graph(&lock, ":app", "debug", name).unwrap(),
            sha256(expected),
            data[0].to_string(),
        ];
        lock.lists.insert(key("licensee", ":app", "debug"), rows);
        let mut saved = Lock::parse(&lock.text()).unwrap();
        assert_eq!(asset(&saved, ":app", "debug", name).unwrap(), expected);
        assert!(asset(&saved, ":app", "debug", "other.json").is_err());
        assert!(asset(&saved, ":app", "release", name).is_err());
        saved.lists.get_mut(&runtime).unwrap().push(":new".into());
        assert!(asset(&saved, ":app", "debug", name).is_err());
        lock.libraries.get_mut(id).unwrap()[0].sum = sha256(b"changed");
        assert!(asset(&lock, ":app", "debug", name).is_err());
    }
}
