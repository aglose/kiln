//! AndroidX Benchmark profile reports from a selected, self-instrumenting test run.
use super::{shell_word, Case};
use crate::{device::Adb, engine::Res, files};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use std::{collections::BTreeSet, fs, os::unix::fs::{DirBuilderExt, PermissionsExt}, path::{Path, PathBuf}};

const ARG: &str = "additionalTestOutputDir";
const KEY: &str = "additionalTestOutputFile_";
const BAD: &str = "missing, ambiguous or invalid AndroidX profile report";

fn prefix(selector: &str) -> Res<String> {
    let (class, method) = selector.split_once('#').ok_or("--profile-output needs --only Class#method")?;
    // BaselineProfileRule uses Class.getSimpleName and the JUnit method name.
    let simple = class.rsplit(['.', '$']).next().unwrap();
    if [simple, method].iter().any(|name| name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
        return Err("unsupported profile generator name".into());
    }
    Ok(format!("{simple}_{method}"))
}

pub(super) fn validate<'a>(dest: &Path, only: &[String], args: impl Iterator<Item=&'a str>) -> Res {
    if only.is_empty() { return Err("--profile-output needs --only Class#method".into()); }
    let mut names = BTreeSet::new();
    for s in only {
        if !names.insert(prefix(s)?) { return Err("ambiguous profile generator names".into()); }
    }
    for arg in args {
        if matches!(arg, ARG | "class") { return Err(format!("--profile-output conflicts with runner argument {arg}")); }
    }
    if dest.file_name().is_none() || !matches!(dest.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Err("--profile-output requires a new directory".into());
    }
    let parent = dest.parent().unwrap();
    if !parent.as_os_str().is_empty() && !parent.is_dir() {
        return Err("--profile-output parent directory must exist".into());
    }
    Ok(())
}

fn timestamp(s: &str) -> bool {
    let parts: Vec<_> = s.split('-').collect();
    if parts.len() != 6 || parts.iter().enumerate().any(|(i,p)| p.len() != if i == 0 {4} else {2} || !p.bytes().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let n: Vec<u32> = parts.iter().map(|v| v.parse().unwrap()).collect();
    let leap = n[0] % 4 == 0 && (n[0] % 100 != 0 || n[0] % 400 == 0);
    let days = [0,31,28 + u32::from(leap),31,30,31,30,31,31,30,31,30,31];
    n[0] > 0 && n[1] <= 12 && (1..=days[n[1] as usize]).contains(&n[2]) && n[3] < 24 && n[4] < 60 && n[5] < 60
}

// The ordinary instrumentation parser already checked the final code and case count.
// Require the fileRecord status (2) inside the corresponding successful test, never
// a path embedded in a stream, summary, other result or another test's report.
fn artifacts(dir: &str, log: &str, cases: &[Case], only: &[String]) -> Res<Vec<(String, bool)>> {
    let mut expected: BTreeSet<_> = only.iter().cloned().collect();
    let mut found = vec![];
    let mut completed = 0;
    let mut active = None;
    let mut pending = None;
    let mut seen = BTreeSet::new();
    let mut finished = false;
    let mut class = None;
    let mut method = None;
    for line in log.lines() {
        if finished && line.starts_with("INSTRUMENTATION_") { return Err(BAD.into()); }
        if let Some(field) = line.strip_prefix("INSTRUMENTATION_STATUS: ") {
            if let Some(v) = field.strip_prefix("class=") {
                if class.replace(v).is_some() { return Err(BAD.into()); }
            } else if let Some(v) = field.strip_prefix("test=") {
                if method.replace(v).is_some() { return Err(BAD.into()); }
            } else if let Some(pair) = field.strip_prefix(KEY) {
                if pending.replace(pair).is_some() { return Err(BAD.into()); }
            } else if field.starts_with("additionalTestOutputFile") {
                return Err(BAD.into());
            }
        } else if let Some(code) = line.strip_prefix("INSTRUMENTATION_STATUS_CODE: ") {
            if pending.is_some() && code != "2" { return Err(BAD.into()); }
            match code {
                "1" => {
                    let c = cases.get(completed).ok_or(BAD)?;
                    let selector = format!("{}#{}", c.class, c.name);
                    if active.is_some() || c.status != 0 || class != Some(&c.class) || method != Some(&c.name)
                        || !expected.remove(&selector) { return Err(BAD.into()); }
                    active = Some(prefix(&selector)?);
                    seen.clear();
                }
                "2" => {
                    if class.is_some() || method.is_some() { return Err(BAD.into()); }
                    if let Some(pair) = pending.take() {
                        let (name, path) = pair.split_once('=').ok_or(BAD)?;
                        if path != format!("{dir}/{name}") { return Err(BAD.into()); }
                        let suffix = name.strip_prefix(active.as_deref().ok_or(BAD)?)
                            .and_then(|v| v.strip_suffix(".txt")).ok_or(BAD)?;
                        let (startup, rest) = if let Some(s) = suffix.strip_prefix("-startup-prof") {
                            (true, s)
                        } else { (false, suffix.strip_prefix("-baseline-prof").ok_or(BAD)?) };
                        // AndroidX also advertises a stable alias. Gradle only consumes dated files.
                        if !seen.insert((startup, rest.is_empty())) { return Err(BAD.into()); }
                        if !rest.is_empty() {
                            if !timestamp(rest.strip_prefix('-').ok_or(BAD)?) { return Err(BAD.into()); }
                            found.push((path.to_string(), startup));
                        }
                    }
                }
                "0" => {
                    let c = cases.get(completed).ok_or(BAD)?;
                    if active.take().is_none() || class != Some(&c.class) || method != Some(&c.name)
                        || !seen.iter().any(|(_, alias)| !alias)
                        || seen.iter().any(|(kind, _)| !seen.contains(&(*kind, false))) { return Err(BAD.into()); }
                    completed += 1;
                }
                _ => return Err(BAD.into()),
            }
            class = None;
            method = None;
        } else if line.starts_with("INSTRUMENTATION_CODE: ") {
            finished = line == "INSTRUMENTATION_CODE: -1";
            if !finished { return Err(BAD.into()); }
        }
    }
    if !finished || class.is_some() || method.is_some() || pending.is_some() || active.is_some() || !expected.is_empty() || completed != cases.len() || found.is_empty() {
        return Err(BAD.into());
    }
    Ok(found)
}

fn valid_method(method: &str) -> bool {
    fn after_type(s: &str) -> Option<&str> {
        let s = s.trim_start_matches('[');
        match s.as_bytes().first()? {
            b'L' => s[1..].split_once(';').filter(|(name, _)| !name.is_empty()).map(|(_, rest)| rest),
            b'Z'|b'B'|b'C'|b'S'|b'I'|b'J'|b'F'|b'D' => Some(&s[1..]),
            _ => None,
        }
    }
    let Some((name, signature)) = method.split_once('(') else { return false };
    let Some((mut args, result)) = signature.split_once(')') else { return false };
    if name.is_empty() || (result != "V" && after_type(result) != Some("")) { return false; }
    while !args.is_empty() {
        let Some(rest) = after_type(args) else { return false };
        args = rest;
    }
    true
}

// MergeBaselineProfileTask sorts raw lines first and keeps the first rule per
// concatenated descriptor key. Kotlin compares strings as UTF-16 code units.
fn merge(mut lines: Vec<&str>) -> Res<(String, usize)> {
    lines.sort_unstable_by(|a,b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut seen = BTreeSet::new();
    let mut rules = vec![];
    for line in lines {
        if line.is_empty() { continue; }
        let (flags, rest) = line.split_once('L').ok_or("invalid AndroidX profile rule")?;
        let (class, suffix) = rest.split_once(';').ok_or("invalid AndroidX profile descriptor")?;
        let method = suffix.strip_prefix("->").unwrap_or(suffix);
        if !matches!(flags, ""|"H"|"S"|"P"|"HS"|"HP"|"SP"|"HSP") || class.is_empty()
            || class.contains(['.', '[', '(', ')']) || class.split('/').any(str::is_empty)
            || line.chars().any(char::is_control) || (!suffix.is_empty() && (!suffix.starts_with("->") || !valid_method(method))) {
            return Err("invalid AndroidX profile rule".into());
        }
        if seen.insert(format!("{class}{method}")) { rules.push((class, method, line)); }
    }
    if rules.is_empty() { return Err("empty AndroidX profile".into()); }
    rules.sort_unstable_by(|a,b| a.0.encode_utf16().cmp(b.0.encode_utf16()).then_with(|| a.1.encode_utf16().cmp(b.1.encode_utf16())));
    Ok((rules.iter().map(|r| r.2).collect::<Vec<_>>().join("\n"), rules.len()))
}

#[derive(serde::Serialize)]
pub(super) struct Saved { pub path: PathBuf, pub rules: usize }

pub(super) struct Capture<'a> {
    adb: &'a Adb<'a>,
    dest: &'a Path,
    stage: PathBuf,
    remote: String,
    keep_inputs: bool,
}

impl<'a> Capture<'a> {
    pub fn start(adb: &'a Adb<'a>, dest: &'a Path, id: &str, extras: &mut Vec<(String, String)>, keep_inputs: bool) -> Res<Self> {
        if !super::valid_name(id) || id.contains('$') { return Err("invalid profile test package".into()); }
        let base = format!("/sdcard/Android/media/{id}");
        let remote = format!("{base}/tandoor-{}", files::unique());
        let stage = std::env::current_dir().map_err(files::err(dest))?
            .join(dest).with_file_name(format!(".tandoor-{}", files::unique()));
        fs::DirBuilder::new().mode(0o700).create(&stage).map_err(files::err(&stage))?;
        if let Err(e) = adb.run(&["shell", "mkdir", "-p", &base, "&&", "mkdir", &remote], "create profile output") {
            let _ = fs::remove_dir(&stage);
            return Err(e);
        }
        let capture = Self { adb, dest, stage, remote, keep_inputs };
        extras.push((shell_word(ARG)?, shell_word(&capture.remote)?));
        Ok(capture)
    }

    fn clean(&mut self) -> Res {
        if !self.remote.is_empty() {
            self.adb.run(&["shell", "rm", "-rf", &self.remote], "clean profile output")?;
            self.remote.clear();
        }
        Ok(())
    }

    pub fn finish(mut self, log: &str, cases: &[Case], only: &[String]) -> Res<Vec<Saved>> {
        let mut inputs = vec![];
        let local = self.stage.join("input");
        let originals = self.stage.join("inputs");
        if self.keep_inputs {
            fs::DirBuilder::new().mode(0o700).create(&originals).map_err(|_| "cannot stage AndroidX profile inputs")?;
        }
        for (remote, startup) in artifacts(&self.remote, log, cases, only)? {
            self.adb.run(&["shell", "test", "-f", &remote, "&&", "test", "!", "-L", &remote], "check profile file")?;
            self.adb.run(&["pull", &remote, local.to_str().ok_or("invalid staging path")?], "pull profile")?;
            if !local.symlink_metadata().map_err(files::err(&local))?.is_file() { return Err(BAD.into()); }
            let text = fs::read_to_string(&local).map_err(files::err(&local))?;
            if text.trim().is_empty() { return Err("empty AndroidX profile file".into()); }
            inputs.push((text, startup));
            if self.keep_inputs {
                // artifacts accepts only dated basenames. Keep the actual bytes pulled,
                // but publish them only once all the rules below have been validated.
                let name = Path::new(&remote).file_name().ok_or(BAD)?;
                fs::set_permissions(&local, fs::Permissions::from_mode(0o600)).map_err(|_| "cannot protect AndroidX profile input")?;
                renameat_with(CWD, &local, CWD, originals.join(name), RenameFlags::NOREPLACE)
                    .map_err(|_| "cannot retain AndroidX profile input")?;
            } else {
                fs::remove_file(&local).map_err(files::err(&local))?;
            }
        }
        self.clean()?;
        let mut saved = vec![];
        for (name, startup) in [("baseline-prof.txt", false), ("startup-prof.txt", true)] {
            let lines: Vec<_> = inputs.iter().filter(|(_, s)| !startup || *s).flat_map(|(text, _)| text.lines()).collect();
            if lines.is_empty() && startup { continue; }
            let (text, rules) = merge(lines)?;
            let file = self.stage.join(name);
            fs::write(&file, text).map_err(files::err(&file))?;
            saved.push(Saved { path: self.dest.join(name), rules });
        }
        renameat_with(CWD, &self.stage, CWD, self.dest, RenameFlags::NOREPLACE)
            .map_err(|e| format!("publish {}: {e}", self.dest.display()))?;
        self.stage.clear();
        Ok(saved)
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        if !self.stage.as_os_str().is_empty() { let _ = fs::remove_dir_all(&self.stage); }
        if let Err(e) = self.clean() { eprintln!("{e}"); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const SELECT: &str = "demo.Outer$Generator#collect";
    const NAME: &str = "Generator_collect-startup-prof-2026-12-25-12-30-59.txt";

    fn log(dir: &str, names: &[&str]) -> String {
        let case = "INSTRUMENTATION_STATUS: class=demo.Outer$Generator\nINSTRUMENTATION_STATUS: test=collect\n";
        let mut text = format!("{case}INSTRUMENTATION_STATUS_CODE: 1\n");
        for name in names {
            text.push_str(&format!("INSTRUMENTATION_STATUS: {KEY}{name}={dir}/{name}\nINSTRUMENTATION_STATUS_CODE: 2\n"));
        }
        format!("{text}{case}INSTRUMENTATION_STATUS_CODE: 0\nINSTRUMENTATION_CODE: -1\n")
    }

    #[test]
    fn selected_success_and_matching_timestamped_status_required() {
        let good = log("/dir", &[NAME]);
        let read = |s: &str| artifacts("/dir", s, &super::super::parse(s)?, &[SELECT.into()]);
        assert_eq!(read(&good).unwrap(), vec![(format!("/dir/{NAME}"), true)]);
        for invalid in [
            log("/dir", &[]), log("/dir", &[NAME, NAME]), log("/dir", &[NAME, &NAME.replace("59.", "58.")]),
            log("/dir", &["Generator_collect-startup-prof.txt"]), log("/dir", &[&NAME.replace("25-", "99-")]),
            log("/dir", &[&NAME.replace("collect", "else")]), log("/dir", &[&format!("../{NAME}")]),
            log("/dir", &[&NAME.replace("59.", "59;id.")]), log("/other", &[NAME]),
            good.replace("=/dir/", "=/dir/../"), good.replace("=/dir/Generator", "=/dir/Other"),
            good.replace("CODE: 2", "CODE: 0"), good.replace("CODE: 0", "CODE: -3"),
            good.replace("CODE: 0", "CODE: -2"), good.replace("CODE: -1", "CODE: 0"),
            good.replace("STATUS: additional", "RESULT: additional"), good.replace("test=collect", "test=other"),
            good.replacen("test=collect", "test=other", 1), format!("{good}INSTRUMENTATION_CODE: -1\n"),
        ] { assert!(read(&invalid).is_err(), "{invalid}"); }
    }

    #[test]
    fn sorted_first_rule_wins_and_class_precedes_methods() {
        let lines = vec!["Lz;", "PLa;->z()V", "HSLa;->z()V", "SLa;->a()V", "La;", "La;"];
        assert_eq!(merge(lines).unwrap(), ("La;\nSLa;->a()V\nHSLa;->z()V\nLz;".into(), 4));
        assert!(valid_method("read([ILpkg/Item;[[Z)[Lpkg/Item;"));
        for line in ["", "not a profile", "L;", "Lbad", "LA;->", "LA;->m(V)V", "LA;->m()JX", "Lbad\0;", "LA;xyz"] {
            assert!(merge(vec![line]).is_err());
        }
    }

    #[test]
    fn reject_overrides_ambiguous_names_and_existing_paths() {
        let dest = std::env::temp_dir().join(files::unique());
        let only = [SELECT.into()];
        for key in [ARG, "class"] { assert!(validate(&dest, &only, [key].into_iter()).is_err()); }
        for selectors in [vec![], vec!["demo.Generator".into()], vec![SELECT.into(), "other.Generator#collect".into()]] {
            assert!(validate(&dest, &selectors, std::iter::empty()).is_err());
        }
        validate(&dest, &only, std::iter::empty()).unwrap();
        symlink("nonexistent", &dest).unwrap();
        assert!(validate(&dest, &only, std::iter::empty()).is_err());
        fs::remove_file(dest).unwrap();
    }

    #[test]
    fn fake_adb_pulls_only_dated_files_and_publishes_together() {
        let root = std::env::temp_dir().join(files::unique());
        fs::create_dir(&root).unwrap();
        let path = root.join("adb");
        fs::write(&path, r#"#!/bin/sh
set -eu
[ "$1" = -s ] && [ "$2" = selected ] || exit 3
shift 2
base=$(dirname "$0")
echo "$*" >> "$base/log"
case "$1 $2" in
  "shell mkdir") [ "$4" = /sdcard/Android/media/demo.test ] || exit 4
    case "$7" in "$4"/tandoor-*) ;; *) exit 5 ;; esac ;;
  "shell rm"|"shell test") ;;
  "pull "*/Generator_collect-startup-prof-*.txt) printf 'Lstartup;\r\nLstartup;\r\n' > "$3" ;;
  "pull "*/Generator_collect-baseline-prof-*.txt)
    [ ! -f "$base/fail" ] || exit 6
    if [ -f "$base/invalid-marker" ]; then echo 'invalid' > "$3"; exit; fi
    echo 'Lbaseline;' > "$3" ;;
  *) exit 7 ;;
esac
"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let adb = Adb { path: &path, serial: Some("selected") };
        let base = NAME.replace("startup", "baseline");
        for mode in ["mixed", "startup", "baseline", "kept", "race", "bad", "invalid", "failed"] {
            let dest = root.join(mode);
            let mut args = vec![];
            let keep = !matches!(mode, "mixed" | "startup" | "baseline");
            let cap = Capture::start(&adb, &dest, "demo.test", &mut args, keep).unwrap();
            let dir = cap.remote.clone();
            assert_eq!(args, [(format!("'{ARG}'"), format!("'{dir}'"))]);
            let names = match mode {
                "mixed" | "failed" | "invalid" => vec![NAME, base.as_str()],
                "kept" => vec!["Generator_collect-startup-prof.txt", NAME, base.as_str()],
                "baseline" => vec![base.as_str()],
                "bad" => vec!["../bad.txt"],
                _ => vec!["Generator_collect-startup-prof.txt", NAME],
            };
            if mode == "race" { fs::create_dir(&dest).unwrap(); }
            if mode == "invalid" { fs::write(root.join("invalid-marker"), "").unwrap(); }
            if mode == "failed" { fs::write(root.join("fail"), "").unwrap(); }
            let text = log(&dir, &names);
            let result = cap.finish(&text, &super::super::parse(&text).unwrap(), &[SELECT.into()]);
            let calls = fs::read_to_string(root.join("log")).unwrap();
            assert!(calls.contains(&format!("shell rm -rf {dir}\n")));
            assert!(!calls.contains("startup-prof.txt"));
            assert!(!calls.contains("bad.txt"));
            assert!(!root.read_dir().unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".tandoor-")));
            if matches!(mode, "race" | "bad" | "invalid" | "failed") {
                assert!(result.is_err());
                if mode == "race" { assert_eq!(dest.read_dir().unwrap().count(), 0); }
                else { assert!(!dest.exists()); }
                continue;
            }
            let saved = result.unwrap();
            let originals = dest.join("inputs");
            if keep {
                assert_eq!(originals.metadata().unwrap().permissions().mode() & 0o777, 0o700);
                assert_eq!(originals.read_dir().unwrap().count(), 2);
                assert_eq!(fs::read(originals.join(NAME)).unwrap(), b"Lstartup;\r\nLstartup;\r\n");
                assert_eq!(fs::read(originals.join(&base)).unwrap(), b"Lbaseline;\n");
                for name in [NAME, base.as_str()] {
                    assert_eq!(originals.join(name).metadata().unwrap().permissions().mode() & 0o777, 0o600);
                }
                assert_eq!(saved.len(), 2);
                let json = serde_json::to_string(&saved).unwrap();
                assert!(!json.contains("inputs") && !json.contains("Generator_collect"));
            } else {
                assert!(!originals.exists());
            }
            assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(saved[0].rules, if matches!(mode, "mixed" | "kept") {2} else {1});
            assert_eq!(fs::read_to_string(dest.join("baseline-prof.txt")).unwrap(), match mode {
                "mixed" | "kept" => "Lbaseline;\nLstartup;", "baseline" => "Lbaseline;", _ => "Lstartup;",
            });
            if mode != "baseline" { assert_eq!(fs::read_to_string(dest.join("startup-prof.txt")).unwrap(), "Lstartup;"); }
            else { assert!(!dest.join("startup-prof.txt").exists()); }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
