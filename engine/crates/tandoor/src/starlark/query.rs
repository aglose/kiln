//! Translate the two configured-query formats, keeping file labels distinct from targets.
use super::maven::Artifact;
use super::{Options, Res};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Debug, PartialEq)]
pub(super) struct Rule {
    pub kind: String,
    pub attrs: Map<String, Value>,
}

#[derive(Default)]
pub(super) struct Graph {
    pub rules: BTreeMap<String, Rule>,
    ambiguous: BTreeSet<String>,
    // Bazel file labels use a colon. Buck2 uses cell-relative file paths.
    sources: BTreeSet<String>,
    cell: Option<String>,
}

fn query(tool: &str, args: &[&str], extra: &[String]) -> Res<Value> {
    let result = Command::new(tool)
        .args(args)
        .args(extra)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start {tool}: {e}"))?;
    if !result.status.success() {
        let message = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "{tool} {} failed ({}): {}",
            args[0],
            result.status,
            message
                .lines()
                .rev()
                .take(15)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    serde_json::from_slice(&result.stdout)
        .map_err(|e| format!("invalid {tool} {} JSON: {e}", args[0]))
}

pub(super) fn read(opt: &Options, root: &Path) -> Res<Graph> {
    let of = match &opt.test {
        Some(t) => format!("set({} {t})", opt.target),
        None => opt.target.clone(),
    };
    if opt.tool == "bazel" {
        if !["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]
            .iter()
            .any(|name| root.join(name).is_file())
        {
            return Err("run --bazel at the Bazel workspace root".into());
        }
        bazel(query(
            "bazel",
            &[
                "cquery",
                &format!("deps({of})"),
                "--output=jsonproto",
                "--noimplicit_deps",
                "--noproto:default_values",
            ],
            &opt.query,
        )?)
    } else {
        let cells = query("buck2", &["audit", "cell", "--json"], &[])?;
        let cell = cells
            .as_object()
            .ok_or("invalid Buck2 cell list")?
            .iter()
            .find(|(_, v)| v.as_str().is_some_and(|d| Path::new(d) == root))
            .ok_or("run --buck2 at the root of the owning cell")?
            .0;
        // Toolchains and exec tools carry thousands of unrelated targets, and can need a platform the library does not.
        buck(
            query(
                "buck2",
                &[
                    "cquery",
                    &format!("deps({of}, 10000, target_deps())"),
                    "--output-basic-attributes",
                    "--json",
                ],
                &opt.query,
            )?,
            cell,
        )
    }
}

/// The Java level that Bazel's own flags and toolchain give the target, which no attribute of the rule says.
pub(super) fn java_level(opt: &Options) -> Res<Option<u32>> {
    let t = &opt.target;
    // Nothing runs the Java compiler for a Kotlin library or a list of exports, but for what is below it.
    for of in [t.clone(), format!("deps({t}, 2)")] {
        let actions = query(
            "bazel",
            &[
                "aquery",
                &format!("mnemonic(\"^Javac$\", {of})"),
                "--output=jsonproto",
            ],
            &opt.query,
        )?;
        if let Some(found) = level(&actions) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// The first one comes from the toolchain. Flags of the target follow it, and the importer reads those from the rule.
/// Tools of the build, such as annotation processors, have a level of their own.
pub(super) fn level(actions: &Value) -> Option<u32> {
    let list = |key: &str| actions[key].as_array().into_iter().flatten();
    let tools: Vec<_> = list("configuration")
        .filter(|c| c["isTool"] == true)
        .map(|c| &c["id"])
        .collect();
    let action = list("actions").find(|a| !tools.contains(&&a["configurationId"]))?;
    let mut words = action["arguments"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str);
    words.find(|w| matches!(*w, "-source" | "--release"))?;
    words.next()?.trim_start_matches("1.").parse().ok()
}

impl Graph {
    fn insert(&mut self, name: String, rule: Rule) {
        // One target in two configurations is only a problem when they differ. Whatever it depends on is checked the same way.
        if self.rules.get(&name).is_some_and(|old| *old != rule) {
            self.ambiguous.insert(name);
        } else {
            self.rules.insert(name, rule);
        }
    }

    pub fn buck(&self) -> bool {
        self.cell.is_some()
    }

    /// The Maven artifact that a target stands for, as the original build pinned it.
    pub fn artifact(&self, name: &str) -> Res<Option<Artifact>> {
        let Some(rule) = self.rules.get(name) else {
            return Ok(None);
        };
        if self.buck() {
            let Some(file) = ["binary_jar", "aar"]
                .iter()
                .find_map(|k| rule.attrs.get(*k)?.as_str())
            else {
                return Ok(None);
            };
            if !matches!(rule.kind.as_str(), "prebuilt_jar" | "android_prebuilt_aar") {
                return Ok(None);
            }
            let Some(file) = self.rules.get(file).filter(|r| r.kind == "remote_file") else {
                return Ok(None);
            };
            let Some(url) = file.attrs.get("url").and_then(Value::as_str) else {
                return Ok(None);
            };
            return Ok(Artifact::from_url(url).map(|a| Artifact {
                sha256: file
                    .attrs
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(Into::into),
                ..a
            }));
        }
        // A library of the workspace has such a tag to say how it is published, not what it is.
        if name.starts_with("//") {
            return Ok(None);
        }
        let tags = rule.attrs.get("tags").and_then(Value::as_array);
        let tag = |key: &str| {
            tags?
                .iter()
                .filter_map(Value::as_str)
                .find_map(|t| t.strip_prefix(key)?.strip_prefix('='))
        };
        let Some(coordinates) = tag("maven_coordinates") else {
            return Ok(None);
        };
        Artifact::from_bazel(coordinates, tag("maven_url"), tag("maven_repository"))
            .map(|a| {
                Some(Artifact {
                    sha256: tag("maven_sha256").map(Into::into),
                    ..a
                })
            })
            .ok_or_else(|| format!("{name}: cannot read Maven coordinates {coordinates}. Map it with --maven {name}=group:name:version"))
    }

    pub fn rule(&self, name: &str) -> Res<&Rule> {
        if self.ambiguous.contains(name) {
            return Err(format!(
                "{name} has multiple configurations. Import one configuration at a time"
            ));
        }
        self.rules.get(name).ok_or_else(|| format!("missing configured target {name}. Map a pinned library with --maven {name}=group:name:version"))
    }

    pub fn label(&self, value: &str) -> String {
        if let Some(cell) = &self.cell {
            let label = value.split_once(" (").map_or(value, |(s, _)| s);
            if let Some((name, rest)) = label.split_once("//") {
                if name == cell {
                    return format!("//{rest}");
                }
            }
            return label.to_owned();
        }
        value.to_owned()
    }

    pub fn source(&self, value: &str) -> Res<String> {
        let label = self.label(value);
        let invalid = || {
            format!("{value} is not a local source file. Generated files and foreign cells require a manual port")
        };
        let local = label.strip_prefix("//").ok_or_else(invalid)?;
        if self.cell.is_some() {
            if local.contains(':') {
                return Err(invalid());
            }
            return Ok(local.into());
        }
        if !self.sources.contains(&label) {
            return Err(invalid());
        }
        let (package, file) = local.split_once(':').ok_or_else(invalid)?;
        Ok(if package.is_empty() {
            file.into()
        } else {
            format!("{package}/{file}")
        })
    }
}

/// `cell//a:b (configuration)` in every attribute becomes the plain label, so that two configurations can be compared.
fn plain(graph: &Graph, value: &Value) -> Value {
    match value {
        Value::String(s) if s.contains("//") && !s.contains("://") => graph.label(s).into(),
        Value::Array(a) => a.iter().map(|v| plain(graph, v)).collect(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (graph.label(k), plain(graph, v)))
            .collect::<Map<_, _>>()
            .into(),
        _ => value.clone(),
    }
}

pub(super) fn buck(data: Value, cell: &str) -> Res<Graph> {
    let mut graph = Graph {
        cell: Some(cell.into()),
        ..Graph::default()
    };
    for (label, attrs) in data.as_object().ok_or("expected Buck2 cquery object")? {
        let name = graph.label(label);
        let kind = attrs["buck.type"]
            .as_str()
            .ok_or_else(|| format!("missing buck.type for {name}"))?;
        graph.insert(
            name.clone(),
            Rule {
                kind: kind.into(),
                attrs: match plain(&graph, attrs) {
                    Value::Object(o) => o,
                    _ => return Err(format!("missing attributes for {name}")),
                },
            },
        );
    }
    Ok(graph)
}

pub(super) fn bazel(data: Value) -> Res<Graph> {
    let mut graph = Graph::default();
    for result in data["results"]
        .as_array()
        .ok_or("expected Bazel cquery results")?
    {
        let target = &result["target"];
        if let Some(file) = target["sourceFile"]["name"].as_str() {
            graph.sources.insert(file.into());
        }
        let Some(rule) = target.get("rule") else {
            continue;
        };
        let name = rule["name"].as_str().ok_or("missing Bazel rule label")?;
        let kind = rule["ruleClass"]
            .as_str()
            .ok_or("missing Bazel ruleClass")?;
        let mut attrs = Map::new();
        for a in rule["attribute"]
            .as_array()
            .ok_or("missing Bazel rule attributes")?
        {
            if a["explicitlySpecified"] != true {
                continue;
            }
            let key = a["name"].as_str().ok_or("unnamed Bazel attribute")?;
            let value = match a["type"].as_str() {
                Some("LABEL_LIST" | "STRING_LIST") => a
                    .get("stringListValue")
                    .cloned()
                    .unwrap_or(Value::Array(vec![])),
                Some("STRING" | "LABEL") => a["stringValue"].clone(),
                Some("BOOLEAN") => a["booleanValue"].clone(),
                Some("INTEGER") => a["intValue"].clone(),
                Some("STRING_DICT") => a["stringDictValue"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| Some((e["key"].as_str()?.to_string(), e["value"].clone())))
                    .collect::<Map<_, _>>()
                    .into(),
                _ => a.clone(),
            };
            if attrs.insert(key.into(), value).is_some() {
                return Err(format!("{name}: ambiguous attribute {key}"));
            }
        }
        graph.insert(
            name.into(),
            Rule {
                kind: kind.into(),
                attrs,
            },
        );
    }
    Ok(graph)
}
