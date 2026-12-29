//! Small files that Gradle plugins generate. Every function returns the content; the core decides where it goes.

use crate::error::{Error, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

/// Files for a generated `res` folder: (path below it, content).
pub type ResFiles = Vec<(String, String)>;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Scalar Android resources, keyed by type/name as in the variant API.
pub fn resource_values(values: &BTreeMap<&str, String>) -> Result<String> {
    let mut xml = String::from("<resources>\n");
    for (key, text) in values {
        let invalid = || Error::new(format!("invalid resValues key '{key}', expected type/name"));
        let (kind, name) = key.split_once('/').ok_or_else(invalid)?;
        if crate::symbols::Type::from_name(kind).is_none() || name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')) {
            return Err(invalid());
        }
        let text = escape(text);
        match kind {
            "string" => writeln!(xml, r#"  <string name="{name}" translatable="false">{text}</string>"#),
            "color" | "bool" | "integer" | "dimen" | "fraction" => writeln!(xml, r#"  <{kind} name="{name}">{text}</{kind}>"#),
            _ => writeln!(xml, r#"  <item type="{kind}" name="{name}">{text}</item>"#),
        }.unwrap();
    }
    xml.push_str("</resources>\n");
    Ok(xml)
}

fn google_client(client: &Value) -> Option<&str> {
    client["client_info"]["android_client_info"]["package_name"].as_str()
}

/// Whether google-services.json has a client for this application id. A file that has no list of clients is broken, which is no answer.
pub fn has_google_client(path: &Path, json: &str, application_id: &str) -> Result<bool> {
    let root: Value = serde_json::from_str(json).map_err(|e| Error::line(path, e.line() as u32, format!("the JSON is not valid: {e}")))?;
    let clients = root["client"].as_array().ok_or_else(|| Error::at(path, "client is missing"))?;
    Ok(clients.iter().any(|c| google_client(c) == Some(application_id)))
}

/// The resources of the google-services plugin (4.4) from google-services.json, for the client of this application id.
/// `path` is only used in messages.
pub fn google_services(path: &Path, json: &str, application_id: &str) -> Result<ResFiles> {
    let root: Value = serde_json::from_str(json).map_err(|e| Error::line(path, e.line() as u32, format!("the JSON is not valid: {e}")))?;
    let missing = |what: &str| Error::at(path, format!("{what} is missing"));
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    let info = &root["project_info"];
    values.insert("gcm_defaultSenderId", text(&info["project_number"]).ok_or_else(|| missing("project_info/project_number"))?);
    values.insert("project_id", text(&info["project_id"]).ok_or_else(|| missing("project_info/project_id"))?);
    if let Some(v) = text(&info["storage_bucket"]) {
        values.insert("google_storage_bucket", v);
    }
    if let Some(v) = text(&info["firebase_url"]) {
        values.insert("firebase_database_url", v);
    }
    let clients = root["client"].as_array().map_or(&[][..], |a| a);
    let client = clients.iter().find(|c| google_client(c) == Some(application_id)).ok_or_else(|| {
        let known: Vec<String> = clients.iter().filter_map(google_client).map(String::from).collect();
        Error::at(path, format!("there is no client for the application id {application_id}; the file has {}", if known.is_empty() { "none".into() } else { known.join(", ") }))
    })?;
    // Android's plugin ignores services whose status is 1 (off) and reads those with 2 (on).
    let on = |name: &str| Some(&client["services"][name]).filter(|s| text(&s["status"]).as_deref() == Some("2"));
    let mut out = ResFiles::new();
    if let Some(id) = on("analytics_service").and_then(|s| text(&s["analytics_property"]["tracking_id"])) {
        let id = escape(&id);
        out.push(("xml/global_tracker.xml".into(), format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n    <string name=\"ga_trackingId\" translatable=\"false\">{id}</string>\n</resources>\n")));
        values.insert("ga_trackingId", id);
    }
    let key = client["api_key"].as_array().into_iter().flatten().find_map(|k| text(&k["current_key"])).ok_or_else(|| missing(&format!("api_key/current_key of {application_id}")))?;
    if on("maps_service").is_some() {
        values.insert("google_maps_key", key.clone());
    }
    values.insert("google_api_key", key.clone());
    values.insert("google_crash_reporting_api_key", key);
    let app = text(&client["client_info"]["mobilesdk_app_id"]).filter(|a| !a.is_empty());
    values.insert("google_app_id", app.ok_or_else(|| missing(&format!("client_info/mobilesdk_app_id of {application_id}")))?);
    let web = |c: &&Value| text(&c["client_type"]).as_deref() == Some("3");
    if let Some(id) = client["oauth_client"].as_array().into_iter().flatten().filter(web).find_map(|c| text(&c["client_id"])) {
        values.insert("default_web_client_id", id);
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n");
    for (name, value) in values {
        let _ = writeln!(xml, "    <string name=\"{name}\" translatable=\"false\">{}</string>", escape(&value));
    }
    xml.push_str("</resources>\n");
    out.push(("values/values.xml".into(), xml));
    Ok(out)
}

/// What the Crashlytics plugin (3.0) adds to a build that uploads nothing: an empty id of the mapping file and
/// no version control information. A release build with uploads needs a real id, which this does not make.
pub fn crashlytics_debug() -> ResFiles {
    let id = "0".repeat(32);
    vec![
        (
            "values/com_google_firebase_crashlytics_mappingfileid.xml".into(),
            format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources xmlns:tools=\"http://schemas.android.com/tools\">\n<!--\n  \
                 This file is automatically generated by Crashlytics to uniquely \n  \
                 identify the mapping file for your Android application.\n\n  \
                 Do NOT modify or commit to source control!\n-->\n\
                 <string name=\"com.google.firebase.crashlytics.mapping_file_id\" \
                 tools:ignore=\"UnusedResources,TypographyDashes\" translatable=\"false\">{id}</string>\n</resources>\n"
            ),
        ),
        (
            "values/com_google_firebase_crashlytics_versioncontrolinfo.xml".into(),
            "<resources>\n  <string name=\"com.google.firebase.crashlytics.version_control_info\">\"\"</string>\n</resources>".into(),
        ),
    ]
}

/// The resource that tells Crashlytics from which version of the sources an application for users comes.
pub fn crashlytics_version(info: &str) -> String {
    let info = info.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    format!("<resources>\n  <string name=\"com.google.firebase.crashlytics.version_control_info\">\"{info}\"</string>\n</resources>")
}

/// The licences of the libraries as the class `OssLicensesMenuActivity` reads them.
#[derive(Default)]
pub struct Licences {
    text: Vec<u8>,
    /// Where a text is that is there already.
    at: std::collections::HashMap<Vec<u8>, usize>,
    /// What counts as one thing, with the name to show.
    seen: std::collections::HashSet<String>,
    list: String,
}

impl Licences {
    pub fn add(&mut self, key: &str, name: &str, text: &[u8]) {
        if !self.seen.insert(key.into()) {
            return;
        }
        let start = *self.at.entry(text.into()).or_insert_with(|| {
            let start = self.text.len();
            self.text.extend(text);
            self.text.push(b'\n');
            start
        });
        self.list.push_str(&format!("{start}:{} {name}\n", text.len()));
    }

    /// The licences of what is inside a library: a JSON file that says where in a text each of them is.
    pub fn add_embedded(&mut self, path: &Path, json: &[u8], text: &[u8]) -> Result<()> {
        let of: Value = serde_json::from_slice(json).map_err(|e| Error::at(path, format!("the list of licences is not valid: {e}")))?;
        for (name, place) in of.as_object().into_iter().flatten() {
            let (Some(start), Some(length)) = (place["start"].as_u64(), place["length"].as_u64()) else {
                return Err(Error::at(path, format!("the list of licences does not say where the licence of {name} is")));
            };
            let part = usize::try_from(start).ok().zip(usize::try_from(start.saturating_add(length)).ok()).and_then(|(a, b)| text.get(a..b));
            self.add(name, name, part.ok_or_else(|| Error::at(path, format!("the licence of {name} lies outside the file with the texts")))?);
        }
        Ok(())
    }

    pub fn files(self) -> Vec<(&'static str, Vec<u8>)> {
        vec![("raw/third_party_license_metadata", self.list.into_bytes()), ("raw/third_party_licenses", self.text)]
    }
}

/// What the OSS licences plugin writes for a debug build, which has no list of dependencies.
pub fn oss_licenses_debug() -> ResFiles {
    let text = "Licenses are only provided in build variants (e.g. release) where the Android Gradle Plugin generates an app dependency list.";
    vec![
        ("raw/third_party_license_metadata".into(), format!("0:{} Debug License Info\n", text.len())),
        ("raw/third_party_licenses".into(), format!("{text}\n")),
    ]
}

/// A constant of BuildConfig: Java type, name and value as Java code (`"\"text\""`, `42`).
pub struct Field<'a> {
    pub java_type: &'a str,
    pub name: &'a str,
    pub value: &'a str,
    /// Written above the field; Android's build says here which part of the build file it comes from.
    pub comment: Option<&'a str>,
}

/// What the class is generated for.
pub enum BuildConfigOf<'a> {
    Library,
    App { application_id: &'a str, version_code: Option<i32>, version_name: Option<&'a str> },
}

/// BuildConfig.java. `flavors` are the product flavors in the order of their dimensions, as (dimension, flavor).
/// `fields` come last, sorted by name.
pub fn build_config(package: &str, of: &BuildConfigOf, debug: bool, build_type: &str, flavors: &[(&str, &str)], fields: &[Field]) -> Result<String> {
    let quote = |s: &str| serde_json::to_string(s).unwrap();
    let mut out = format!("/**\n * Automatically generated file. DO NOT MODIFY\n */\npackage {package};\n\npublic final class BuildConfig {{\n");
    let mut names = std::collections::HashSet::new();
    let mut commented = |java_type: &str, name: &str, value: &str, comment: Option<&str>| {
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') || name.starts_with(|c: char| c.is_numeric()) {
            return Err(Error::new(format!("BuildConfig of {package}: \"{name}\" is not a valid Java name")));
        }
        if !names.insert(name.to_string()) {
            return Err(Error::new(format!("BuildConfig of {package}: the field {name} is declared twice")));
        }
        if let Some(c) = comment {
            let _ = writeln!(out, "  // {}", c.replace(['\n', '\r'], " "));
        }
        let _ = writeln!(out, "  public static final {java_type} {name} = {value};");
        Ok(())
    };
    let mut field = |java_type: &str, name: &str, value: &str| commented(java_type, name, value, None);
    // Parsed at run time so that javac does not copy the value into other classes.
    field("boolean", "DEBUG", if debug { "Boolean.parseBoolean(\"true\")" } else { "false" })?;
    match of {
        BuildConfigOf::Library => field("String", "LIBRARY_PACKAGE_NAME", &quote(package))?,
        BuildConfigOf::App { application_id, .. } => field("String", "APPLICATION_ID", &quote(application_id))?,
    }
    field("String", "BUILD_TYPE", &quote(build_type))?;
    if !flavors.is_empty() {
        let mut all = String::new();
        for (i, (_, f)) in flavors.iter().enumerate() {
            let mut c = f.chars();
            match c.next() {
                Some(first) if i > 0 => all.extend(first.to_uppercase().chain(c)),
                _ => all.push_str(f),
            }
        }
        field("String", "FLAVOR", &quote(&all))?;
        if flavors.len() > 1 {
            for (dimension, f) in flavors {
                field("String", &format!("FLAVOR_{dimension}"), &quote(f))?;
            }
        }
    }
    if let BuildConfigOf::App { version_code, version_name, .. } = of {
        if let Some(v) = version_code {
            field("int", "VERSION_CODE", &v.to_string())?;
        }
        if let Some(v) = version_name {
            field("String", "VERSION_NAME", &quote(v))?;
        }
    }
    let mut fields: Vec<&Field> = fields.iter().collect();
    fields.sort_by_key(|f| f.name);
    for f in fields {
        commented(f.java_type, f.name, f.value, f.comment)?;
    }
    out.push_str("}\n");
    Ok(out)
}

/// The java resource that keeps the coverage agent quiet when an app is built with test coverage on.
pub const JACOCO_AGENT: (&str, &str) = ("jacoco-agent.properties", "#Injected by the Android Gradle Plugin\noutput=none\n");

/// `META-INF/com/android/build/gradle/app-metadata.properties`: which version of Android's build made the app.
/// Tandoor writes the version whose behaviour it follows, because Google's services read this file.
pub fn app_metadata(plugin_version: &str) -> (&'static str, String) {
    ("META-INF/com/android/build/gradle/app-metadata.properties", format!("appMetadataVersion=1.1\nandroidGradlePluginVersion={plugin_version}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r#"{"project_info": {"project_number": "12", "project_id": "p"}, "client": [
      {"client_info": {"mobilesdk_app_id": "1:2:3", "android_client_info": {"package_name": "a.b"}}, "api_key": [{"current_key": "K&1"}],
       "oauth_client": [{"client_id": "no", "client_type": 1}, {"client_id": "web", "client_type": 3}],
       "services": {"analytics_service": {"status": 2, "analytics_property": {"tracking_id": "UA"}}, "maps_service": {"status": 1}}}]}"#;

    #[test]
    fn generated_values_are_data_and_keys_are_checked() {
        let data = BTreeMap::from([("string/label", "A & B < C".into()), ("integer/count", "5".into())]);
        let text = resource_values(&data).unwrap();
        assert!(text.contains(r#"<string name="label" translatable="false">A &amp; B &lt; C</string>"#));
        assert!(text.contains(r#"<integer name="count">5</integer>"#));
        for key in ["label", "/name", "no_such_type/name", "string/a/b", "string/", "string/bad\""] {
            assert!(resource_values(&BTreeMap::from([(key, "private".into())])).is_err());
        }
    }

    #[test]
    fn google_services_values() {
        let files = google_services(Path::new("g.json"), JSON, "a.b").unwrap();
        let line = |n: &str, v: &str| format!("    <string name=\"{n}\" translatable=\"false\">{v}</string>\n");
        let want = [
            ("default_web_client_id", "web"), ("ga_trackingId", "UA"), ("gcm_defaultSenderId", "12"), ("google_api_key", "K&amp;1"),
            ("google_app_id", "1:2:3"), ("google_crash_reporting_api_key", "K&amp;1"), ("project_id", "p"),
        ];
        let want: String = want.iter().map(|(n, v)| line(n, v)).collect();
        assert_eq!(files[1].1, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n{want}</resources>\n"));
        assert_eq!(files[0].0, "xml/global_tracker.xml");
        let e = google_services(Path::new("g.json"), JSON, "a.c").unwrap_err();
        assert_eq!(e.0, "g.json: there is no client for the application id a.c; the file has a.b");
        assert!(google_services(Path::new("g.json"), "{\n]", "a").unwrap_err().0.starts_with("g.json:2: "));
        assert_eq!(has_google_client(Path::new("g.json"), JSON, "a.b"), Ok(true));
        assert_eq!(has_google_client(Path::new("g.json"), JSON, "a.c"), Ok(false));
        for broken in ["{\n]", "{}", r#"{"client": {}}"#] {
            assert!(has_google_client(Path::new("g.json"), broken, "a.b").is_err());
        }
    }

    #[test]
    fn build_config_of_an_app() {
        let of = BuildConfigOf::App { application_id: "a.b", version_code: Some(3), version_name: Some("1\"") };
        let f = Field { java_type: "int", name: "X", value: "4", comment: Some("Field from default config.") };
        let text = build_config("p", &of, false, "release", &[("tier", "free"), ("store", "play")], &[f]).unwrap();
        for l in [
            "  public static final boolean DEBUG = false;\n  public static final String APPLICATION_ID = \"a.b\";",
            "FLAVOR = \"freePlay\";\n  public static final String FLAVOR_tier = \"free\";",
            "VERSION_CODE = 3;\n  public static final String VERSION_NAME = \"1\\\"\";\n  // Field from default config.\n  public static final int X = 4;\n}\n",
        ] {
            assert!(text.contains(l), "{text}");
        }
        let twice = Field { java_type: "int", name: "DEBUG", value: "4", comment: None };
        assert!(build_config("p", &of, false, "release", &[], &[twice]).unwrap_err().0.contains("DEBUG is declared twice"));
    }
}
