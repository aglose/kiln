//! Install one finished APK and launch its MAIN/LAUNCHER activity using Android's resolver.
use std::{path::Path, process::Command};

pub struct Adb<'a> { pub path: &'a Path, pub serial: Option<&'a str> }

impl Adb<'_> {
    pub fn run(&self, args: &[&str], step: &str) -> Result<String, String> {
        let mut c = Command::new(self.path);
        if let Some(s) = self.serial { c.args(["-s", s]); }
        let r = c.args(args).output().map_err(|e| format!("{} {step}: {e}", self.path.display()))?;
        let text = format!("{}\n{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
        if !r.status.success() { return Err(format!("adb {step} failed: {}", text.trim())); }
        Ok(text)
    }

    pub fn install(&self, apk: &Path, test: bool) -> Result<(), String> {
        let mut args = vec!["install", "-r"];
        if test { args.push("-t"); }
        args.push(apk.to_str().ok_or("APK path is not UTF-8")?);
        let installed = self.run(&args, "install")?;
        if !installed.lines().any(|l| l.trim() == "Success") {
            return Err(format!("adb did not install {}: {}", apk.display(), installed.trim()));
        }
        Ok(())
    }
}

pub fn launch(adb: &Path, serial: Option<&str>, apk: &Path, package: &str) -> Result<(), String> {
    if package.is_empty() || !package.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_')) {
        return Err("invalid applicationId for adb".into());
    }
    let adb = Adb { path: adb, serial };
    adb.install(apk, false)?;
    // A launcher filter need not declare CATEGORY_DEFAULT. Resolve without that
    // restriction first, then start the explicit component (possibly an alias).
    let resolved = adb.run(&["shell", "cmd", "package", "query-activities", "--components",
        "-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER", package], "query-activities")?;
    let activity = resolved.lines().find_map(|l| l.trim().strip_prefix(package)?.strip_prefix('/'))
        .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'$')))
        .ok_or_else(|| format!("{package} has no launcher activity: {}", resolved.trim()))?;
    let component = format!("'{package}/{activity}'");
    let started = adb.run(&["shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
        "-c", "android.intent.category.LAUNCHER", "-n", &component], "start")?;
    if !started.lines().any(|l| l.trim() == "Status: ok") {
        return Err(format!("Android did not start {package}: {}", started.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn install_and_start_on_the_same_device() {
        let d = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir_all(&d).unwrap();
        let adb = d.join("adb");
        fs::write(&adb, r#"#!/bin/sh
[ "$1" = -s ] && [ "$2" = device ] || exit 2
case "$3" in
install) [ "$4" = -r ] && [ "$5" = "my app.apk" ] && echo Success || echo Failure ;;
shell) if [ "$4" = cmd ]; then echo "a.b.debug/.Main"; echo "a.b.debug/.Other"; else
  [ "$6" = -W ] && [ "${12}" = "'a.b.debug/.Main'" ] && echo "Status: ok" || echo "Error: no launcher"
fi ;;
esac
"#).unwrap();
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
        let run = |apk: &str, id: &str| launch(&adb, Some("device"), Path::new(apk), id);
        assert!(run("my app.apk", "a.b.debug").is_ok());
        assert!(run("bad.apk", "a.b.debug").unwrap_err().contains("Failure"));
        assert!(run("my app.apk", "a.b").unwrap_err().contains("no launcher"));
        assert!(run("my app.apk", "a.b;").is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
