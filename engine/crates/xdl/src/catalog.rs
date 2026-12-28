//! Reads `gradle/libs.versions.toml`: the names behind `:libs.x.y`.
//!
//! It takes the part of TOML that version catalogs use: tables, one `key = value` per line, strings, inline tables,
//! and lists of strings, which may span lines. Anything else is an error with its line.

use crate::diag::{mean, Diag};
use std::collections::HashMap;

pub const FILE: &str = "gradle/libs.versions.toml";

#[derive(Default, Debug)]
pub struct Catalog {
    versions: HashMap<String, String>,
    /// By the name after `:libs.`, with dots.
    libraries: HashMap<String, Library>,
    bundles: HashMap<String, Vec<Library>>,
    /// Gradle plugins: id and version. Tandoor runs none; the converter reads them.
    pub plugins: HashMap<String, (String, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Library {
    pub group: String,
    pub name: String,
    /// None when a platform decides it.
    pub version: Option<String>,
}

impl std::fmt::Display for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}:{}", self.group, self.name)?;
        self.version.iter().try_for_each(|v| write!(f, ":{v}"))
    }
}

impl Library {
    /// `group:name` or `group:name:version`.
    pub fn parse(text: &str) -> Option<Library> {
        let mut parts = text.split(':');
        let (group, name, version) = (parts.next()?, parts.next()?, parts.next());
        let clean = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace);
        if parts.next().is_some() || !clean(group) || !clean(name) || version.is_some_and(|v| !clean(v)) {
            return None;
        }
        Some(Library { group: group.into(), name: name.into(), version: version.map(Into::into) })
    }
}

enum Toml {
    Text(String),
    List(Vec<(String, u32)>),
    Table(Vec<(String, String)>),
}

impl Catalog {
    pub fn parse(file: &str, text: &str) -> Result<Catalog, Diag> {
        let at = |line: u32, message: String, hint: &str| Diag { file: file.into(), line, column: 1, message, hint: hint.into() };
        let mut table = "";
        let mut entries: Vec<(&str, String, Toml, u32)> = vec![];
        let mut r = Reader { s: text, i: 0, line: 1, counted: 0 };
        loop {
            r.space(true);
            if r.i == text.len() {
                break;
            }
            let line = r.line();
            if r.take('[') {
                let end = text[r.i..].find([']', '\n']).map_or(text.len(), |e| r.i + e);
                table = text[r.i..end].trim();
                r.i = end;
                if !r.take(']') {
                    return Err(at(line, "expected ']' after the name of a table".into(), ""));
                }
                if !matches!(table, "versions" | "libraries" | "bundles" | "plugins" | "metadata") {
                    return Err(at(line, format!("unknown table [{table}]"), "a version catalog has [versions], [libraries], [bundles] and [plugins]"));
                }
                continue;
            }
            let (key, value) = r.entry().map_err(|m| at(r.line(), m, ""))?;
            if table.is_empty() {
                return Err(at(line, format!("'{key}' stands in no table"), "write it under [versions], [libraries], [bundles] or [plugins]"));
            }
            entries.push((table, key, value, line));
        }
        let mut c = Catalog::default();
        for (table, key, value, line) in &entries {
            if *table != "versions" {
                continue;
            }
            let v = match value {
                Toml::Text(v) => v.clone(),
                // Rich versions: the strictest that is written.
                Toml::Table(t) => match ["strictly", "require", "prefer"].iter().find_map(|k| t.iter().find(|e| e.0 == *k)) {
                    Some(v) => v.1.clone(),
                    None => return Err(at(*line, format!("version '{key}' says no version"), "")),
                },
                Toml::List(_) => return Err(at(*line, format!("version '{key}' is a list"), "")),
            };
            c.versions.insert(dotted(key), v);
        }
        let version = |t: &[(String, String)], key: &str, line: u32| -> Result<Option<String>, Diag> {
            if let Some((_, v)) = t.iter().find(|e| e.0 == "version") {
                return Ok(Some(v.clone()));
            }
            let Some((_, name)) = t.iter().find(|e| e.0 == "version.ref") else { return Ok(None) };
            match c.versions.get(&dotted(name)) {
                Some(v) => Ok(Some(v.clone())),
                None => Err(at(line, format!("'{key}' refers to version '{name}', which [versions] does not have{}", mean(name, c.versions.keys())), "")),
            }
        };
        let (mut libraries, mut plugins, mut names) = (HashMap::new(), HashMap::new(), HashMap::new());
        for (table, key, value, line) in &entries {
            let get = |t: &[(String, String)], k: &str| t.iter().find(|e| e.0 == k).map(|e| e.1.clone());
            match (*table, value) {
                ("libraries", Toml::Text(t)) => {
                    let l = Library::parse(t).ok_or_else(|| at(*line, format!("'{t}' is not a library"), "write \"group:name:version\""))?;
                    libraries.insert(dotted(key), l);
                }
                ("libraries", Toml::Table(t)) => {
                    let module = get(t, "module").and_then(|m| Library::parse(&m)).map(|l| (l.group, l.name));
                    let Some((group, name)) = module.or_else(|| Some((get(t, "group")?, get(t, "name")?))) else {
                        return Err(at(*line, format!("library '{key}' needs a module, or a group and a name"), "write { module = \"group:name\", version = \"1.0\" }"));
                    };
                    libraries.insert(dotted(key), Library { group, name, version: version(t, key, *line)? });
                }
                ("plugins", Toml::Text(t)) => {
                    let (id, v) = t.split_once(':').unwrap_or((t, ""));
                    plugins.insert(dotted(key), (id.to_string(), (!v.is_empty()).then(|| v.to_string())));
                }
                ("plugins", Toml::Table(t)) => {
                    let id = get(t, "id").ok_or_else(|| at(*line, format!("plugin '{key}' has no id"), ""))?;
                    plugins.insert(dotted(key), (id, version(t, key, *line)?));
                }
                ("bundles", Toml::List(l)) => {
                    names.insert(dotted(key), l);
                }
                ("versions" | "metadata", _) => {}
                (table, _) => return Err(at(*line, format!("'{key}' has a kind of value that [{table}] does not take"), "")),
            }
        }
        let mut bundles = HashMap::new();
        for (key, list) in names {
            let mut all = vec![];
            for (name, line) in list {
                match libraries.get(&dotted(name)) {
                    Some(l) => all.push(l.clone()),
                    None => return Err(at(*line, format!("bundle '{key}' names library '{name}', which [libraries] does not have{}", mean(&dotted(name), libraries.keys())), "")),
                }
            }
            bundles.insert(key, all);
        }
        (c.libraries, c.plugins, c.bundles) = (libraries, plugins, bundles);
        Ok(c)
    }

    /// The libraries behind the text after `:libs.`; several for a bundle.
    pub fn libraries(&self, name: &str) -> Result<&[Library], String> {
        if let Some(bundle) = name.strip_prefix("bundles.") {
            return match self.bundles.get(bundle) {
                Some(b) => Ok(b),
                None => Err(format!(":libs.{name} is not in {FILE}{}", mean(name, self.bundles.keys().map(|k| format!("bundles.{k}"))))),
            };
        }
        if let Some(l) = self.libraries.get(name) {
            return Ok(std::slice::from_ref(l));
        }
        let near = |all: &mut dyn Iterator<Item = &String>| mean(&format!(":libs.{name}"), all.map(|k| format!(":libs.{k}")));
        let hint = near(&mut self.libraries.keys());
        let hint = if self.libraries.contains_key(&dotted(name)) { format!("; write :libs.{}", dotted(name)) } else { hint };
        Err(format!(":libs.{name} is not in {FILE}{hint}"))
    }

    /// The version behind the text after `:libs.versions.`.
    pub fn version(&self, name: &str) -> Result<&str, String> {
        self.versions.get(name).map(String::as_str).ok_or_else(|| {
            format!(":libs.versions.{name} is not in {FILE}{}", mean(name, self.versions.keys()))
        })
    }

    /// The names of a library, for the converter.
    pub fn names_of<'a>(&'a self, group: &'a str, name: &'a str) -> impl Iterator<Item = (&'a str, &'a Library)> {
        self.libraries.iter().filter(move |(_, l)| l.group == group && l.name == name).map(|(k, l)| (k.as_str(), l))
    }
}

/// `-` and `_` separate the parts of a name in the catalog, and `.` in a build file.
fn dotted(name: &str) -> String {
    name.replace(['-', '_'], ".")
}

struct Reader<'a> {
    s: &'a str,
    i: usize,
    /// The line of `counted`.
    line: u32,
    counted: usize,
}

impl Reader<'_> {
    fn line(&mut self) -> u32 {
        self.line += self.s[self.counted..self.i].bytes().filter(|b| *b == b'\n').count() as u32;
        self.counted = self.i;
        self.line
    }

    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn take(&mut self, c: char) -> bool {
        let yes = self.rest().starts_with(c);
        if yes {
            self.i += c.len_utf8();
        }
        yes
    }

    fn space(&mut self, newlines: bool) {
        loop {
            let rest = self.rest();
            self.i += rest.len() - rest.trim_start_matches(|c: char| c == ' ' || c == '\t' || newlines && (c == '\n' || c == '\r')).len();
            if !self.rest().starts_with('#') {
                return;
            }
            self.i += self.rest().find('\n').unwrap_or(self.rest().len());
        }
    }

    fn key(&mut self) -> Result<String, String> {
        if self.rest().starts_with(['"', '\'']) {
            return self.text();
        }
        let len = self.rest().find(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c))).unwrap_or(self.rest().len());
        if len == 0 {
            return Err(format!("expected a name, got '{}'", self.rest().chars().next().unwrap_or(' ')));
        }
        self.i += len;
        Ok(self.s[self.i - len..self.i].into())
    }

    fn text(&mut self) -> Result<String, String> {
        let quote = self.rest().chars().next().unwrap_or(' ');
        if !matches!(quote, '"' | '\'') {
            return Err("expected text in quotes".into());
        }
        let end = self.rest()[1..].find([quote, '\n']).map(|e| e + 1);
        match end.filter(|&e| self.rest()[e..].starts_with(quote)) {
            Some(e) => {
                let text = self.rest()[1..e].to_string();
                if quote == '"' && text.contains('\\') {
                    return Err("escapes in text are not supported here".into());
                }
                self.i += e + 1;
                Ok(text)
            }
            None => Err("the text has no closing quote".into()),
        }
    }

    fn equals(&mut self) -> Result<(), String> {
        self.space(false);
        if !self.take('=') {
            return Err("expected '=' after a name".into());
        }
        self.space(false);
        Ok(())
    }

    fn entry(&mut self) -> Result<(String, Toml), String> {
        let key = self.key()?;
        self.equals()?;
        let value = if self.take('[') {
            let mut list = vec![];
            loop {
                self.space(true);
                if self.take(']') {
                    break;
                }
                list.push((self.text()?, self.line()));
                self.space(true);
                if !self.take(',') && !self.rest().starts_with(']') {
                    return Err("expected ',' or ']' in a list".into());
                }
            }
            Toml::List(list)
        } else if self.take('{') {
            Toml::Table(self.table()?)
        } else {
            Toml::Text(self.text()?)
        };
        self.space(false);
        if !self.rest().is_empty() && !self.rest().starts_with(['\n', '\r']) {
            return Err(format!("unexpected text after the value of '{key}'"));
        }
        Ok((key, value))
    }

    /// `{ a = "x", version = { strictly = "1" } }`; the inner table becomes `version.strictly`.
    fn table(&mut self) -> Result<Vec<(String, String)>, String> {
        let mut table = vec![];
        loop {
            self.space(true);
            if self.take('}') {
                return Ok(table);
            }
            let key = self.key()?;
            self.equals()?;
            if self.take('{') {
                for (k, v) in self.table()? {
                    // The strictest version stands for all; a reference stays one.
                    let k = if k == "ref" { format!("{key}.ref") } else { key.clone() };
                    table.push((k, v));
                }
            } else {
                table.push((key, self.text()?));
            }
            self.space(true);
            if !self.take(',') && !self.rest().starts_with('}') {
                return Err("expected ',' or '}' in a table".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
[versions]
hilt = "2.59" # a comment
pinned = { strictly = "1.2" }

[libraries]
hilt-android = { group = "com.google.dagger", name = "hilt-android", version.ref = "hilt" }
javax-inject = { module = "javax.inject:javax.inject", version = "1" }
ui-test = { group = "androidx.compose.ui", name = "ui-test" }
short = "a:b:3"
other = { module = "c:d", version = { ref = "pinned" } }

[bundles]
tests = [
  "ui-test",
  "short",
]

[plugins]
ksp = { id = "com.google.devtools.ksp", version = "2.3" }
"#;

    #[test]
    fn names() {
        let c = Catalog::parse("x.toml", TEXT).unwrap();
        let one = |n: &str| c.libraries(n).unwrap().iter().map(|l| l.to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(one("hilt.android"), "com.google.dagger:hilt-android:2.59");
        assert_eq!(one("javax.inject"), "javax.inject:javax.inject:1");
        assert_eq!(one("ui.test"), "androidx.compose.ui:ui-test");
        assert_eq!(one("other"), "c:d:1.2");
        assert_eq!(one("bundles.tests"), "androidx.compose.ui:ui-test a:b:3");
        assert_eq!(c.version("hilt"), Ok("2.59"));
        assert_eq!(c.plugins["ksp"], ("com.google.devtools.ksp".into(), Some("2.3".into())));
        assert_eq!(c.libraries("hilt.andriod").unwrap_err(), ":libs.hilt.andriod is not in gradle/libs.versions.toml; did you mean ':libs.hilt.android'?");
        assert!(c.libraries("hilt-android").unwrap_err().ends_with("write :libs.hilt.android"));
    }

    #[test]
    fn errors_have_their_line() {
        let bad = |t: &str| Catalog::parse("x.toml", t).unwrap_err().to_string();
        assert_eq!(bad("[libraries]\na = { group = \"g\", name = \"n\", version.ref = \"x\" }"), "x.toml:2:1: 'a' refers to version 'x', which [versions] does not have");
        assert_eq!(bad("[versions]\n\na = \"1"), "x.toml:3:1: the text has no closing quote");
        assert_eq!(bad("[tools]"), "x.toml:1:1: unknown table [tools]\n  fix: a version catalog has [versions], [libraries], [bundles] and [plugins]");
        assert_eq!(bad("[bundles]\nb = [\n \"q\"]"), "x.toml:3:1: bundle 'b' names library 'q', which [libraries] does not have");
    }
}
