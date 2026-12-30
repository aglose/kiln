//! Values that do not stand in the build files: `local.properties`, `gradle.properties`, `-P`, and the environment.
//!
//! They are looked up when a step needs them, not when the files are read: a password for the release must not stop a
//! debug build. What was looked up is part of the step's inputs, so the core asks here and keeps the answer.

use crate::eval::literal;
use crate::syntax::{Kind, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;

/// The environment of the command, when that is not the one of this process: a server works for commands that come from elsewhere.
static ENVIRONMENT: RwLock<Option<HashMap<String, String>>> = RwLock::new(None);
pub fn use_environment(of: Option<HashMap<String, String>>) {
    *ENVIRONMENT.write().unwrap() = of;
}

/// A value that stands in the file, or the place it comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Given<T> {
    Here(T),
    From(Source),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub kind: SourceKind,
    pub name: String,
    /// As text; none makes a missing value an error.
    pub otherwise: Option<String>,
    /// Where the build file says so, as `file:line`.
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    LocalProperty,
    Property,
    Environment,
}

#[derive(Default, Debug)]
pub struct Outside {
    local: HashMap<String, String>,
    properties: HashMap<String, String>,
}

impl Outside {
    /// `given` is what the command says with `-P`; it wins over `gradle.properties`.
    pub fn read(root: &Path, given: &[(String, String)]) -> Result<Outside, String> {
        let file = |name: &str| match std::fs::read_to_string(root.join(name)) {
            Ok(t) => Ok(properties(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(format!("cannot read {name}: {e}")),
        };
        let mut o = Outside { local: file("local.properties")?, properties: file("gradle.properties")? };
        // The file in the user's home counts more than the project's, as in Gradle: that is where logins stand.
        let home = std::env::var_os("GRADLE_USER_HOME").filter(|h| !h.is_empty()).map(std::path::PathBuf::from).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".gradle")));
        if let Some(t) = home.and_then(|h| std::fs::read_to_string(h.join("gradle.properties")).ok()) {
            o.properties.extend(properties(&t));
        }
        // ORG_GRADLE_PROJECT_<name> acts as a Gradle project property, overriding gradle.properties and overridden by -P.
        let named = |k: &str, v: String| k.strip_prefix("ORG_GRADLE_PROJECT_").filter(|n| !n.is_empty()).map(|n| (n.to_string(), v));
        let env_props: Vec<_> = match &*ENVIRONMENT.read().unwrap() {
            Some(e) => e.iter().filter_map(|(k, v)| named(k, v.clone())).collect(),
            None => std::env::vars_os().filter_map(|(k, v)| named(k.to_str()?, v.into_string().ok()?)).collect(),
        };
        o.properties.extend(env_props);
        o.properties.extend(given.iter().cloned());
        Ok(o)
    }

    pub fn from_maps(local: HashMap<String, String>, properties: HashMap<String, String>) -> Outside {
        Outside { local, properties }
    }

    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties.get(name).map(String::as_str)
    }

    /// The properties whose names begin like this, sorted.
    pub fn properties_of(&self, start: &str) -> std::collections::BTreeMap<&str, &str> {
        self.properties.iter().filter(|p| p.0.starts_with(start)).map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    /// A non-empty property of `<module_dir>/local.properties`. Refuses what Java might read differently: Gradle's
    /// `Properties.load` takes the bytes as Latin-1, ends a line at a lone carriage return and knows fewer blanks.
    pub fn module_local_property(root: &Path, module_dir: &str, name: &str) -> Result<Option<String>, String> {
        let path = root.join(module_dir).join("local.properties");
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() => return Err(format!("{}: local.properties must be a regular file", path.display())),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if text.replace("\r\n", "\n").chars().any(|c| !c.is_ascii() || c.is_ascii_control() && !matches!(c, '\n' | '\t')) {
            return Err(format!("{}: only plain ASCII text can be read here", path.display()));
        }
        Ok(properties(&text).remove(name).filter(|v| !v.is_empty()))
    }

    pub fn look_up(&self, s: &Source) -> Result<String, String> {
        let found = match s.kind {
            SourceKind::LocalProperty => self.local.get(&s.name).cloned(),
            SourceKind::Property => self.properties.get(&s.name).cloned(),
            SourceKind::Environment => match &*ENVIRONMENT.read().unwrap() {
                Some(e) => e.get(&s.name).cloned(),
                None => std::env::var(&s.name).ok(),
            },
        };
        found.or_else(|| s.otherwise.clone()).ok_or_else(|| {
            let (what, fix) = match s.kind {
                SourceKind::LocalProperty => ("local.properties has no", format!("add `{}=...` to it", s.name)),
                SourceKind::Property => ("there is no property", format!("add `{}=...` to gradle.properties", s.name)),
                SourceKind::Environment => ("there is no environment variable", "set it".to_string()),
            };
            format!("{}: {what} '{}'; {fix}, or write `otherwise` in the build file", s.at, s.name)
        })
    }

    pub fn text(&self, g: &Given<String>) -> Result<String, String> {
        match g {
            Given::Here(t) => Ok(t.clone()),
            Given::From(s) => self.look_up(s),
        }
    }

    pub fn switch(&self, g: &Given<bool>) -> Result<bool, String> {
        self.parsed(g, "'true' or 'false'")
    }

    pub fn number(&self, g: &Given<i64>) -> Result<i64, String> {
        self.parsed(g, "a whole number")
    }

    fn parsed<T: Copy + std::str::FromStr>(&self, g: &Given<T>, what: &str) -> Result<T, String> {
        match g {
            Given::Here(t) => Ok(*t),
            Given::From(s) => {
                let text = self.look_up(s)?;
                text.trim().parse().map_err(|_| format!("{}: '{}' is '{text}', which is not {what}", s.at, s.name))
            }
        }
    }
}

/// The text of a literal, as `otherwise` gives it.
pub(crate) fn plain(v: &Value) -> String {
    match &v.kind {
        Kind::Str(s) | Kind::Ident(s) => s.to_string(),
        _ => literal(v),
    }
}

/// Java's format for `*.properties`.
pub fn properties(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut lines = text.lines();
    while let Some(first) = lines.next() {
        let mut line = first.trim_start().to_string();
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        // An odd number of backslashes at the end continues the line.
        while (line.len() - line.trim_end_matches('\\').len()) % 2 == 1 {
            line.pop();
            match lines.next() {
                Some(l) => line.push_str(l.trim_start()),
                None => break,
            }
        }
        let mut escaped = false;
        let end = line.char_indices().find(|&(_, c)| {
            let end = !escaped && (c == '=' || c == ':' || c.is_whitespace());
            escaped = c == '\\' && !escaped;
            end
        });
        let end = end.map_or(line.len(), |(i, _)| i);
        let value = line[end..].trim_start();
        let value = value.strip_prefix(['=', ':']).unwrap_or(value).trim_start();
        out.insert(unescape(&line[..end]), unescape(value));
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut c = text.chars();
    while let Some(x) = c.next() {
        if x != '\\' {
            out.push(x);
            continue;
        }
        match c.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = c.by_ref().take(4).collect();
                out.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
            }
            Some(x) => out.push(x),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_properties() {
        let p = properties("# c\n a = b c \nkey\\ x:1\nurl=http\\://x\nlong=a\\\n   b\nempty\nu=\\u0041\nwin=C\\:\\\\sdk\n");
        let get = |k: &str| p.get(k).map(String::as_str);
        assert_eq!(get("a"), Some("b c "));
        assert_eq!(get("key x"), Some("1"));
        assert_eq!(get("url"), Some("http://x"));
        assert_eq!(get("long"), Some("ab"));
        assert_eq!(get("empty"), Some(""));
        assert_eq!(get("u"), Some("A"));
        assert_eq!(get("win"), Some("C:\\sdk"));
        assert_eq!(p.len(), 7);
    }

    #[test]
    fn project_properties_from_the_environment_yield_to_the_command() {
        let root = std::env::temp_dir().join(format!("tandoor-outside-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("gradle.properties"), "tandoor.test=file\ntandoor.kept=file\n").unwrap();
        let env = [("ORG_GRADLE_PROJECT_tandoor.test", "environment"), ("ORG_GRADLE_PROJECT_", "nameless")];
        use_environment(Some(env.map(|(k, v)| (k.to_string(), v.to_string())).into()));
        let read = |given: &[(String, String)]| Outside::read(&root, given).unwrap();
        let (plain, given) = (read(&[]), read(&[("tandoor.test".into(), "command".into())]));
        use_environment(None);
        assert_eq!((plain.property("tandoor.test"), plain.property("tandoor.kept"), plain.property("")), (Some("environment"), Some("file"), None));
        assert_eq!(given.property("tandoor.test"), Some("command"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lookups() {
        let o = Outside::from_maps(HashMap::from([("a".into(), "1".into())]), HashMap::from([("b".into(), "maybe".into())]));
        let from = |kind, name: &str, otherwise: Option<&str>| Source { kind, name: name.into(), otherwise: otherwise.map(Into::into), at: "app/tandoor.xdl:3".into() };
        assert_eq!(o.number(&Given::From(from(SourceKind::LocalProperty, "a", None))), Ok(1));
        assert_eq!(o.switch(&Given::From(from(SourceKind::Property, "c", Some("true")))), Ok(true));
        let e = o.switch(&Given::From(from(SourceKind::Property, "b", None))).unwrap_err();
        assert_eq!(e, "app/tandoor.xdl:3: 'b' is 'maybe', which is not 'true' or 'false'");
        let e = o.look_up(&from(SourceKind::LocalProperty, "z", None)).unwrap_err();
        assert_eq!(e, "app/tandoor.xdl:3: local.properties has no 'z'; add `z=...` to it, or write `otherwise` in the build file");
    }
}
