//! Exercise the real client/server handshake without resolving a project.
use std::{fs, path::PathBuf, process::Command};

struct Project(PathBuf);

impl Project {
    fn client(&self) -> Command {
        let mut command = Command::new(self.0.join("tandoor"));
        command.current_dir(&self.0).env_remove("CI").env_remove("TANDOOR_OUT");
        command
    }

    fn request(&self) {
        // A missing option value fails inside the server before any build.
        let output = self.client().args(["build", "--variant"]).output().unwrap();
        assert!(!output.status.success() && String::from_utf8_lossy(&output.stderr).contains("--variant"), "{output:?}");
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.client().arg("stop").status();
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn changing_the_debug_keystore_environment_restarts_the_server() {
    let root = std::env::temp_dir().join(format!("tandoor-signing-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let project = Project(root);
    fs::write(project.0.join("tandoor.xdl"), "project { name \"signing\" }").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_tandoor"), project.0.join("tandoor")).unwrap();
    let log = project.0.join(".tandoor/server.log");
    let keys = ["ANDROID_USER_HOME", "ANDROID_PREFS_ROOT", "ANDROID_SDK_HOME", "TEST_TMPDIR", "XDG_CONFIG_HOME"];
    for key in keys {
        for (value, restart) in [("first", true), ("first", false), ("second", true)] {
            let mut command = project.client();
            for other in keys { command.env_remove(other); }
            let output = command.env(key, project.0.join(value)).args(["build", "--variant"]).output().unwrap();
            assert!(String::from_utf8_lossy(&output.stderr).contains("--variant"), "{output:?}");
            assert_eq!(log.exists(), restart, "{key}={value}");
            if restart { fs::remove_file(&log).unwrap(); }
        }
    }
}

#[test]
fn same_timestamp_replacement_restarts_the_server_once() {
    let root = std::env::temp_dir().join(format!("tandoor-replace-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let project = Project(root);
    let exe = project.0.join("tandoor");
    let next = project.0.join("next");
    let log = project.0.join(".tandoor/server.log");
    fs::write(project.0.join("tandoor.xdl"), "project { name \"replace\" }").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_tandoor"), &exe).unwrap();
    let mtime = fs::metadata(&exe).unwrap().modified().unwrap();
    project.request();
    // Each new server creates its log. A reused server keeps the open handle.
    fs::remove_file(&log).unwrap();
    project.request();
    assert!(!log.exists(), "unchanged client caused a restart");

    fs::copy(&exe, &next).unwrap();
    fs::File::open(&next).unwrap().set_modified(mtime).unwrap();
    fs::rename(&next, &exe).unwrap();
    assert_eq!(fs::metadata(&exe).unwrap().modified().unwrap(), mtime);
    project.request();
    assert!(log.is_file(), "old process accepted the replacement binary");
    fs::remove_file(&log).unwrap();
    project.request();
    assert!(!log.exists(), "replacement client could not reuse its server");
}
