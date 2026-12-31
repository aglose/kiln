//! One process per project stays alive between builds, so that the compilers stay warm. `tandoor build` starts it when it is not there.
//!
//! The protocol is one connection per command: the client sends who it is and then the arguments, one per line, and an empty line; the server sends lines
//! that start with `o` (output), `e` (error) or `x` (the exit code, last). To a client with another program or another environment it says `n` and ends,
//! so that nothing old answers for something new and no old process stays behind.
use crate::engine::{hash, Engine, Res};
use std::{fs, io::{BufRead, BufReader, Write}, os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}, process::CommandExt}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::{Arc, Mutex}, time::{Duration, Instant}};

/// It ends by itself after this long without work.
const IDLE: Duration = Duration::from_secs(3 * 60 * 60);

/// Short, because a socket's path may have only about 100 characters, and in a folder of Tandoor's own that only this user can enter. None: there is no such place.
fn socket(root: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt}; let private = |d: &Path| { let _ = fs::DirBuilder::new().mode(0o700).create(d); fs::symlink_metadata(d).is_ok_and(|m| m.is_dir() && m.uid() == user() && m.permissions().mode() & 0o077 == 0) };
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("tandoor")).into_iter().chain([std::env::temp_dir().join(format!("tandoor-{}", user()))]).find(|d| private(d))?;
    let f = dir.join(format!("{}.sock", &hash([root.to_string_lossy(), crate::engine::out_dir(root).to_string_lossy()].map(|x| x.into_owned()))[..16])); (f.as_os_str().len() < 100).then_some(f)
}
/// The program and what of the environment has a say in a build.
fn identity() -> Option<String> {
    // An upgrade can preserve mtime. Include the file identity and change
    // time without reading the binary on every command.
    use std::os::unix::fs::MetadataExt;
    let exe = fs::metadata(std::env::current_exe().ok()?).ok()?;
    let file = format!("{}:{}:{}:{}:{}:{}:{}", exe.dev(), exe.ino(), exe.size(),
        exe.mtime(), exe.mtime_nsec(), exe.ctime(), exe.ctime_nsec());
    let mut env: Vec<String> = std::env::vars_os().filter(|(k, _)| {
        let k = k.to_string_lossy();
        k.starts_with("TANDOOR_") || [
            "JAVA_HOME", "JAVA_OPTS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS", "JAVACMD",
            "KONAN_DATA_DIR", "DEVELOPER_DIR", "SDKROOT", "ANDROID_HOME", "ANDROID_SDK_ROOT",
            "ANDROID_SERIAL", "ADB_SERVER_SOCKET", "ANDROID_ADB_SERVER_PORT",
            // sign::default_debug_keystore reads the server process environment.
            "ANDROID_USER_HOME", "ANDROID_PREFS_ROOT", "ANDROID_SDK_HOME", "TEST_TMPDIR", "XDG_CONFIG_HOME",
            "GRADLE_USER_HOME", "HOME", "PATH", "SOURCE_DATE_EPOCH",
        ].contains(&k.as_ref())
    }).map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy())).collect();
    env.sort();
    env.extend(crate::cache::secrets().map(|(k, v)| format!("{k}={}", v.to_string_lossy())));
    Some(hash([file, env.join("\n")]))
}
fn user() -> u32 { fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).or_else(|_| fs::metadata(std::env::var_os("HOME").unwrap_or_default()).map(|m| std::os::unix::fs::MetadataExt::uid(&m))).unwrap_or(0) }

/// Whether this process serves one build after the other.
pub static STAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sends a command to the server and shows its answer. `None`: there is no server and none could be started.
pub fn ask(root: &Path, args: &[String], start: bool) -> Res<Option<u8>> {
    // Without metadata, run this command in the client. Stop does not
    // require a matching identity and still has to reach the old process.
    let me = if start {
        let Some(me) = identity() else { return Ok(None) };
        me
    } else { "stop".into() };
    let Some(at) = socket(root) else { return Ok(None) }; let mut s = match UnixStream::connect(&at) {
        Ok(s) => s, Err(_) if !start => return Ok(None),
        Err(_) => {
            let dir = root.join(".tandoor"); fs::create_dir_all(&dir).map_err(crate::files::err(&dir))?; let log = fs::File::create(dir.join("server.log")).map_err(|e| e.to_string())?; let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            // A group of its own: Ctrl-C in the terminal ends the command, not the server.
            let mut c = Command::new(exe).arg("serve").envs(crate::cache::secrets()).current_dir(root).stdin(Stdio::null()).stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?)).stderr(log).process_group(0).spawn().map_err(|e| format!("cannot start Tandoor's server: {e}"))?;
            let t = Instant::now(); loop { if let Ok(s) = UnixStream::connect(&at) { break s; } if c.try_wait().is_ok_and(|x| x.is_some()) || t.elapsed() > Duration::from_secs(10) { return Ok(None); } std::thread::sleep(Duration::from_millis(5)); }
        }
    };
    if args.iter().any(|a| a.contains('\n')) { return Err("an argument with a line break".into()); }
    // The build files may ask for values of the environment, and that is the one of this command.
    let env: std::collections::HashMap<String, String> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    s.write_all(format!("{}\n{}\n{}\n\n", me, serde_json::to_string(&env).map_err(|e| e.to_string())?, args.join("\n")).as_bytes()).map_err(|e| e.to_string())?;
    for l in BufReader::new(s).lines() { let l = l.map_err(|e| e.to_string())?; match l.split_at_checked(1) { Some(("o", t)) => println!("{t}"), Some(("e", t)) => eprintln!("{t}"), Some(("x", t)) => return Ok(Some(t.parse().unwrap_or(1))), Some(("n", _)) => return ask(root, args, start), _ => {} } }
    Err("Tandoor's server ended in the middle of the work; .tandoor/server.log may say why".into())
}
pub type Out = Arc<dyn Fn(char, &str) + Send + Sync>;
/// Answers commands until it is told to stop or nobody has asked for a long time. One command at a time; only `stop` does not wait.
pub fn serve(root: &Path, run: impl Fn(&[String], &mut Option<Engine>, &Out) -> u8) -> Res {
    let me = identity().ok_or("cannot identify the server executable")?;
    STAYS.store(true, std::sync::atomic::Ordering::Relaxed);
    let at = socket(root).ok_or("there is no private folder for the socket")?; if UnixStream::connect(&at).is_ok() { return Ok(()); } let _ = fs::remove_file(&at); let l = UnixListener::bind(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    // Since when nothing is asked, and how many commands are waiting or at work.
    let last = Arc::new(Mutex::new((Instant::now(), 0usize))); let (tx, rx) = std::sync::mpsc::channel::<(UnixStream, Vec<String>)>();
    { let (last, at) = (last.clone(), at.clone()); std::thread::spawn(move || loop { std::thread::sleep(Duration::from_secs(60)); let g = last.lock().unwrap(); if g.1 == 0 && g.0.elapsed() > IDLE { let _ = fs::remove_file(&at); std::process::exit(0); } }); }
    { let (last, at) = (last.clone(), at.clone()); std::thread::spawn(move || for s in l.incoming() {
        let Ok(mut s) = s else { continue }; let mut args = vec![]; for l in BufReader::new(&s).lines() { match l { Ok(l) if !l.is_empty() => args.push(l), _ => break } } if args.len() < 3 { continue; }
        // The compilers end as soon as nobody speaks to them any more, and what a build had begun is on disk.
        if args[2] == "stop" { let _ = fs::remove_file(&at); let _ = s.write_all(b"x0\n"); std::process::exit(0); }
        let mut g = last.lock().unwrap(); if g.1 > 0 { let _ = s.write_all(b"ewaiting for the build that is running (`tandoor stop` ends it)\n"); } g.1 += 1; drop(g); if tx.send((s, args)).is_err() { return; }
    }); }
    let mut e: Option<Engine> = None;
    for (mut s, mut args) in rx {
        let who = args.remove(0); let env = args.remove(0); if who != me { let _ = fs::remove_file(&at); drop(e); let _ = s.write_all(b"n\n"); return Ok(()); }
        tandoor_xdl::outside::use_environment(serde_json::from_str(&env).ok());
        let w = Arc::new(Mutex::new(s)); let out: Out = { let w = w.clone(); Arc::new(move |k, t| { let mut b = String::new(); for l in t.lines() { b.push(k); b.push_str(l); b.push('\n'); } let _ = w.lock().unwrap().write_all(b.as_bytes()); }) };
        let code = run(&args, &mut e, &out); let _ = w.lock().unwrap().write_all(format!("x{code}\n").as_bytes()); let mut g = last.lock().unwrap(); *g = (Instant::now(), g.1 - 1);
    }
    Ok(())
}
