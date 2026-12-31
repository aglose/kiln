//! Packages of the Android SDK that another process installs while a build already runs, as `actions/engine` does with the NDK.
//!
//! `TANDOOR_SDK_ARRIVING` names a folder with one file for each package, such as `ndk;28.2.13676358`. The installer holds a lock on
//! the file until the package is there or the installer has ended, however it ends, so nobody waits for a process that is gone. Then
//! the file says `installed`, or why it is not, which fails the build: a package that did not come must not look like one that nobody asked for.
use crate::engine::Res;
use std::{fs::{self, File}, path::Path};

pub const VARIABLE: &str = "TANDOOR_SDK_ARRIVING";

/// Waits for the packages whose name `wanted` accepts. Without the variable there is nothing to wait for.
pub fn wait(wanted: impl Fn(&str) -> bool) -> Res {
    match std::env::var_os(VARIABLE) { Some(dir) if !dir.is_empty() => wait_in(Path::new(&dir), wanted), _ => Ok(()) }
}

fn wait_in(dir: &Path, wanted: impl Fn(&str) -> bool) -> Res {
    let bad = |e: std::io::Error| format!("{VARIABLE}: {}: {e}", dir.display());
    let mut files: Vec<_> = fs::read_dir(dir).map_err(bad)?.collect::<Result<_, _>>().map_err(bad)?;
    files.sort_by_key(|f| f.file_name());
    for f in files {
        let name = f.file_name().to_string_lossy().into_owned();
        if !wanted(&name) { continue; }
        File::open(f.path()).and_then(|f| f.lock_shared()).map_err(bad)?;
        let said = fs::read_to_string(f.path()).map_err(bad)?;
        if said.trim() != "installed" { return Err(format!("the Android SDK package {name} could not be installed: {}", if said.is_empty() { "its installation was stopped" } else { said.trim() })); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, time::{Duration, Instant}};

    #[test] fn waits_for_what_is_wanted_only_and_fails_with_the_installer() {
        let dir = std::env::temp_dir().join(crate::files::unique()); fs::create_dir(&dir).unwrap();
        let ndk = |n: &str| n.starts_with("ndk;");
        fs::write(dir.join("cmake;4.1.2"), "installed").unwrap();
        wait_in(&dir, |_| true).unwrap();
        let mut held = File::create(dir.join("ndk;1")).unwrap(); held.lock().unwrap();
        wait_in(&dir, |n| !ndk(n)).unwrap();
        let start = Instant::now();
        let other = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(200)); held.write_all(b"installed\n").unwrap(); });
        wait_in(&dir, ndk).unwrap(); assert!(start.elapsed() >= Duration::from_millis(190)); other.join().unwrap();
        // An installer that was killed says nothing.
        fs::write(dir.join("ndk;1"), "").unwrap();
        assert!(wait_in(&dir, ndk).unwrap_err().contains("ndk;1"));
        assert!(wait_in(&dir.join("none"), ndk).is_err());
        crate::files::remove(&dir).unwrap();
    }
}
