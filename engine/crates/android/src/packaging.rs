//! The packaging rules of the build file: patterns that say what happens to java resources and native libraries,
//! and which files are stored without compression.

use crate::error::{Error, Result};

/// A path pattern as Android's build uses it: `*` within a folder, `**` across folders, `?`, `[a-z]`, `{a,b}` and `\`.
/// A pattern that starts with neither `/` nor `*` means the same path from the root.
#[derive(Debug, Clone)]
pub struct Glob {
    text: String,
    alternatives: Vec<Vec<Part>>,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Char(char),
    Any,
    Star,
    Deep,
    Set(bool, Vec<(char, char)>),
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Glob> {
        let full = if pattern.starts_with(['/', '*']) { pattern.to_string() } else { format!("/{pattern}") };
        let chars: Vec<char> = full.chars().collect();
        let mut out = vec![Vec::new()];
        let mut i = 0;
        parse(&chars, &mut i, false, &mut out).map_err(|e| Error::new(format!("the packaging pattern \"{pattern}\" is not valid: {e}")))?;
        Ok(Glob { text: pattern.into(), alternatives: out })
    }

    /// `path` is the entry name without a leading `/`.
    pub fn matches(&self, path: &str) -> bool {
        self.alternatives.iter().any(|parts| matches(parts, Some('/'), path))
    }
}

fn parse(c: &[char], i: &mut usize, in_group: bool, out: &mut Vec<Vec<Part>>) -> std::result::Result<(), String> {
    fn push(out: &mut [Vec<Part>], p: Part) {
        out.iter_mut().for_each(|a| a.push(p.clone()));
    }
    while *i < c.len() {
        let ch = c[*i];
        *i += 1;
        match ch {
            '\\' => {
                push(out, Part::Char(*c.get(*i).ok_or("it ends with a backslash")?));
                *i += 1;
            }
            '?' => push(out, Part::Any),
            '*' if c.get(*i) == Some(&'*') => {
                *i += 1;
                push(out, Part::Deep);
            }
            '*' => push(out, Part::Star),
            '[' => {
                let not = c.get(*i) == Some(&'!');
                *i += not as usize;
                let mut set = Vec::new();
                loop {
                    let a = *c.get(*i).ok_or("a [ is not closed")?;
                    *i += 1;
                    if a == ']' {
                        break;
                    }
                    if c.get(*i) == Some(&'-') && c.get(*i + 1).is_some_and(|&b| b != ']') {
                        set.push((a, c[*i + 1]));
                        *i += 2;
                    } else {
                        set.push((a, a));
                    }
                }
                push(out, Part::Set(not, set));
            }
            '{' if in_group => return Err("groups { } cannot be nested".into()),
            '{' => {
                let mut all = Vec::new();
                loop {
                    let mut branch = out.clone();
                    parse(c, i, true, &mut branch)?;
                    all.append(&mut branch);
                    match c.get(*i - 1) {
                        Some(',') => continue,
                        _ => break,
                    }
                }
                if all.len() > 1000 {
                    return Err("it has too many alternatives".into());
                }
                *out = all;
            }
            ',' | '}' if in_group => return Ok(()),
            _ => push(out, Part::Char(ch)),
        }
    }
    if in_group { Err("a { is not closed".into()) } else { Ok(()) }
}

/// Matches with one saved position per kind of star, which is enough: a later `**` makes earlier stars irrelevant.
fn matches(parts: &[Part], lead: Option<char>, path: &str) -> bool {
    let text: Vec<char> = lead.into_iter().chain(path.chars()).collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    let mut deep: Option<(usize, usize)> = None;
    loop {
        if p == parts.len() && t == text.len() {
            return true;
        }
        let ok = match parts.get(p) {
            Some(Part::Deep) => {
                (deep, star, p) = (Some((p + 1, t)), None, p + 1);
                continue;
            }
            Some(Part::Star) => {
                (star, p) = (Some((p + 1, t)), p + 1);
                continue;
            }
            Some(part) => text.get(t).is_some_and(|&c| match part {
                Part::Char(x) => *x == c,
                Part::Any => c != '/',
                Part::Set(not, set) => c != '/' && set.iter().any(|&(a, b)| a <= c && c <= b) != *not,
                _ => unreachable!(),
            }),
            None => false,
        };
        if ok {
            (p, t) = (p + 1, t + 1);
        } else if let Some((sp, st)) = star.filter(|&(_, st)| st < text.len() && text[st] != '/') {
            (star, p, t) = (Some((sp, st + 1)), sp, st + 1);
        } else if let Some((dp, dt)) = deep.filter(|&(_, dt)| dt < text.len()) {
            (deep, star, p, t) = (Some((dp, dt + 1)), None, dp, dt + 1);
        } else {
            return false;
        }
    }
}

/// What the build file says about files that several inputs may bring.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pick_first: Vec<Glob>,
    merge: Vec<Glob>,
    exclude: Vec<Glob>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PickFirst,
    Merge,
    Exclude,
    /// No rule: the file may exist only once.
    Single,
}

impl Rules {
    pub fn new<S: AsRef<str>>(pick_first: &[S], merge: &[S], exclude: &[S]) -> Result<Rules> {
        let all = |l: &[S]| l.iter().map(|s| Glob::new(s.as_ref())).collect::<Result<Vec<_>>>();
        Ok(Rules { pick_first: all(pick_first)?, merge: all(merge)?, exclude: all(exclude)? })
    }

    /// Adds patterns to exclude. An APK also drops `/META-INF/*.kotlin_module`, which is not in the list
    /// that Gradle's model shows; use [`APK_EXCLUDES`].
    pub fn exclude(mut self, patterns: &[&str]) -> Result<Rules> {
        for p in patterns {
            self.exclude.push(Glob::new(p)?);
        }
        Ok(self)
    }

    /// The first of pick first, merge and exclude that matches decides, in this order.
    pub fn action(&self, path: &str) -> Action {
        let hit = |l: &[Glob]| l.iter().any(|g| g.matches(path));
        if hit(&self.pick_first) {
            Action::PickFirst
        } else if hit(&self.merge) {
            Action::Merge
        } else if hit(&self.exclude) {
            Action::Exclude
        } else {
            Action::Single
        }
    }

    pub fn patterns(&self) -> impl Iterator<Item = &str> {
        self.pick_first.iter().chain(&self.merge).chain(&self.exclude).map(|g| g.text.as_str())
    }
}

/// What Android's build excludes from every APK on top of the rules of the build file.
pub const APK_EXCLUDES: &[&str] = &["/META-INF/*.kotlin_module"];

/// The default rules for java resources (Android Gradle plugin 9.3), for a build file that says nothing.
pub const DEFAULT_MERGES: &[&str] = &["/META-INF/services/**", "jacoco-agent.properties"];

/// File types that are packed already; Android's build stores them, some because apps open them without unpacking.
pub(crate) const NO_COMPRESS: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".gif", ".opus", ".wav", ".mp2", ".mp3", ".ogg", ".aac", ".mpg", ".mpeg", ".mid", ".midi", ".smf", ".jet",
    ".rtttl", ".imy", ".xmf", ".mp4", ".m4a", ".m4v", ".3gp", ".3gpp", ".3g2", ".3gpp2", ".amr", ".awb", ".wma", ".wmv", ".webm", ".mkv",
    ".webp", ".tflite",
];

/// Whether an APK entry is stored without compression. `extra` are the noCompress endings of the build file
/// (an empty one means every file). Native libraries are decided separately, see [`crate::native`].
pub fn is_stored(name: &str, extra: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    NO_COMPRESS.iter().any(|e| lower.ends_with(e))
        || extra.iter().any(|e| lower.ends_with(&e.to_ascii_lowercase()))
        || file == "baseline.prof"
        || file == "baseline.profm"
        || name == "resources.arsc"
}

/// Files and folders that every Android source folder may hold but no app wants:
/// `!.svn:!.git:!.ds_store:!*.scc:.*:<dir>_*:!CVS:!thumbs.db:!picasa.ini:!*~`.
pub fn is_ignored(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.ends_with(".scc")
        || lower.ends_with('~')
        || matches!(lower.as_str(), "cvs" | "thumbs.db" | "picasa.ini")
        || (is_dir && lower.starts_with('_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let m = |p: &str, t: &str| Glob::new(p).unwrap().matches(t);
        assert!(m("/META-INF/LICENSE", "META-INF/LICENSE"));
        assert!(m("META-INF/LICENSE", "META-INF/LICENSE"));
        assert!(!m("META-INF/LICENSE", "a/META-INF/LICENSE"));
        assert!(m("**/*.txt", "a/b/c.txt") && m("**/*.txt", "c.txt"));
        assert!(!m("/*.txt", "a/c.txt"));
        assert!(m("/META-INF/{AL2.0,LGPL2.1}", "META-INF/LGPL2.1") && !m("/META-INF/{AL2.0,LGPL2.1}", "META-INF/AL2"));
        assert!(m("/META-INF/services/**", "META-INF/services/a.B"));
        assert!(m("**/.*/**", "a/.git/x/y") && !m("**/.*/**", "a/b/x"));
        assert!(m("/a/[!b-d]?z", "a/xyz") && !m("/a/[!b-d]?z", "a/cyz"));
        assert!(m("**/a*c/d*f", "x/abbc/zc/a1c/deef") && !m("**/a*c/d*f", "x/a/c/def"));
        assert!(Glob::new("/a/{b").is_err() && Glob::new("[a").is_err());
    }

    #[test]
    fn ignored_and_stored() {
        assert!(is_ignored(".DS_Store", false) && is_ignored("_x", true) && !is_ignored("_x", false) && is_ignored("a~", false));
        assert!(is_stored("res/a.PNG", &[]) && !is_stored("a.json", &[]) && is_stored("a.json", &[".json".into()]));
    }
}
