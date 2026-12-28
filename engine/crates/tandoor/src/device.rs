//! Install one finished APK and launch its MAIN/LAUNCHER activity using Android's resolver.
use std::{path::{Path, PathBuf}, process::Command};

/// adb pairs a dex metadata file with its APK by basename in the install session.
pub fn metadata(apk: &Path) -> [PathBuf; 2] {
    let file = apk.with_extension("dm");
    ["28", "31"].map(|api| apk.with_file_name("profile").join(api).join(file.file_name().unwrap()))
}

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
        self.install_with_metadata(apk, test, None)
    }

    fn install_with_metadata(&self, apk: &Path, test: bool, dm: Option<&Path>) -> Result<(), String> {
        let mut args = vec![if dm.is_some() { "install-multiple" } else { "install" }, "-r"];
        if test { args.push("-t"); }
        args.push(apk.to_str().ok_or("APK path is not UTF-8")?);
        if let Some(file) = dm { args.push(file.to_str().ok_or("dex metadata path is not UTF-8")?); }
        let installed = self.run(&args, args[0])?;
        if !installed.lines().any(|l| l.trim() == "Success") {
            return Err(format!("adb did not install {}: {}", apk.display(), installed.trim()));
        }
        Ok(())
    }
}

pub fn launch(adb: &Path, serial: Option<&str>, apk: &Path, package: &str, release: bool) -> Result<(), String> {
    if package.is_empty() || !package.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_')) {
        return Err("invalid applicationId for adb".into());
    }
    let adb = Adb { path: adb, serial };
    let [p, s] = metadata(apk);
    let dm = if release && (p.is_file() || s.is_file()) {
        let version = adb.run(&["shell", "getprop", "ro.build.version.sdk"], "read Android API level")?;
        match version.lines().next().unwrap_or_default().trim().parse::<u32>().map_err(|_| "adb returned no Android API level")? {
            0..=27 => None,
            28..=30 => Some(p.as_path()),
            _ => Some(s.as_path()),
        }
    } else { None };
    adb.install_with_metadata(apk, false, dm)?;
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
    fn one_install_session_with_the_device_profile_format() {
        let d = std::env::temp_dir().join(crate::files::unique());
        let apk = d.join("my app.apk");
        let [p, s] = metadata(&apk);
        for path in [&apk, &p, &s] { crate::files::write(path, b"fixture").unwrap(); }
        let adb = d.join("adb");
        fs::write(&adb, r#"#!/bin/sh
[ "$1" = -s ] || exit 2
case "$3" in
shell) case "$4" in
  getprop) echo "$2" ;;
  cmd) echo a.b/.Main ;;
  am) echo "Status: ok" ;;
esac ;;
install*) printf '%s\n' "$@" > "$(dirname "$0")/args"; echo Success ;;
esac
"#).unwrap();
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
        for (api, release, dm) in [("27", true, None), ("28", true, Some(&p)), ("30", true, Some(&p)),
                                   ("31", true, Some(&s)), ("36", true, Some(&s)), ("36", false, None)] {
            launch(&adb, Some(api), &apk, "a.b", release).unwrap();
            let cmd = if dm.is_some() { "install-multiple" } else { "install" };
            let mut args = format!("-s\n{api}\n{cmd}\n-r\n{}\n", apk.display());
            if let Some(file) = dm { args.push_str(&format!("{}\n", file.display())); }
            assert_eq!(fs::read_to_string(d.join("args")).unwrap(), args);
        }
        fs::remove_dir_all(d).unwrap();
    }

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
        let run = |apk: &str, id: &str| launch(&adb, Some("device"), Path::new(apk), id, false);
        assert!(run("my app.apk", "a.b.debug").is_ok());
        assert!(run("bad.apk", "a.b.debug").unwrap_err().contains("Failure"));
        assert!(run("my app.apk", "a.b").unwrap_err().contains("no launcher"));
        assert!(run("my app.apk", "a.b;").is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
