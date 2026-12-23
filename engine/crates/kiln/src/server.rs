//! One process per project stays alive between builds, so that the compilers stay warm. `kiln build` starts it when it is not there.
//!
//! The protocol is one connection per command: the client sends who it is and then the arguments, one per line, and an empty line; the server sends lines
//! that start with `o` (output), `e` (error) or `x` (the exit code, last). To a client with another program or another environment it says `n` and ends,
//! so that nothing old answers for something new and no old process stays behind.
use crate::engine::{hash, Engine, Res};
use std::{fs, io::{BufRead, BufReader, Write}, os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}, process::CommandExt}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::{Arc, Mutex}, time::{Duration, Instant}};

/// It ends by itself after this long without work.
const IDLE: Duration = Duration::from_secs(3 * 60 * 60);

/// Short, because a socket's path may have only about 100 characters, and in a folder that only this user can enter.
fn socket(root: &Path) -> Res<PathBuf> {
    let d = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("kiln-{}", user()))); fs::create_dir_all(&d).map_err(crate::files::err(&d))?;
    let m = fs::metadata(&d).map_err(crate::files::err(&d))?; if std::os::unix::fs::MetadataExt::uid(&m) != user() { return Err(format!("{} belongs to another user", d.display())); }
    if m.permissions().mode() & 0o077 != 0 { fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).map_err(crate::files::err(&d))?; }
    let out = std::env::var_os("KILN_OUT").unwrap_or_default(); Ok(d.join(format!("kiln-{}.sock", &hash([root.to_string_lossy(), out.to_string_lossy()].map(|x| x.into_owned()))[..16])))
}
/// The program and what of the environment has a say in a build.
fn identity() -> String {
    let exe = std::env::current_exe().ok().and_then(|e| fs::metadata(e).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let mut env: Vec<String> = std::env::vars_os().filter(|(k, _)| { let k = k.to_string_lossy(); k.starts_with("KILN_") || ["JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "GRADLE_USER_HOME", "HOME", "PATH"].contains(&k.as_ref()) }).map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy())).collect(); env.sort();
    hash([exe.to_string(), env.join("\n")])
}
fn user() -> u32 { fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).or_else(|_| fs::metadata(std::env::var_os("HOME").unwrap_or_default()).map(|m| std::os::unix::fs::MetadataExt::uid(&m))).unwrap_or(0) }

/// Sends a command to the server and shows its answer. `None`: there is no server and none could be started.
pub fn ask(root: &Path, args: &[String], start: bool) -> Res<Option<u8>> {
    let at = socket(root)?; let mut s = match UnixStream::connect(&at) {
        Ok(s) => s, Err(_) if !start => return Ok(None),
        Err(_) => {
            let dir = root.join(".kiln"); fs::create_dir_all(&dir).map_err(crate::files::err(&dir))?; let log = fs::File::create(dir.join("server.log")).map_err(|e| e.to_string())?; let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            // A group of its own: Ctrl-C in the terminal ends the command, not the server.
            let mut c = Command::new(exe).arg("serve").current_dir(root).stdin(Stdio::null()).stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?)).stderr(log).process_group(0).spawn().map_err(|e| format!("cannot start Kiln's server: {e}"))?;
            let t = Instant::now(); loop { if let Ok(s) = UnixStream::connect(&at) { break s; } if c.try_wait().is_ok_and(|x| x.is_some()) || t.elapsed() > Duration::from_secs(10) { return Ok(None); } std::thread::sleep(Duration::from_millis(5)); }
        }
    };
    if args.iter().any(|a| a.contains('\n')) { return Err("an argument with a line break".into()); }
    s.write_all(format!("{}\n{}\n\n", identity(), args.join("\n")).as_bytes()).map_err(|e| e.to_string())?;
    for l in BufReader::new(s).lines() { let l = l.map_err(|e| e.to_string())?; match l.split_at_checked(1) { Some(("o", t)) => println!("{t}"), Some(("e", t)) => eprintln!("{t}"), Some(("x", t)) => return Ok(Some(t.parse().unwrap_or(1))), Some(("n", _)) => return ask(root, args, start), _ => {} } }
    Err("Kiln's server ended in the middle of the work; .kiln/server.log may say why".into())
}
pub type Out = Arc<dyn Fn(char, &str) + Send + Sync>;
/// Answers commands until it is told to stop or nobody has asked for a long time. One command at a time.
pub fn serve(root: &Path, run: impl Fn(&[String], &mut Option<Engine>, &Out) -> u8) -> Res {
    let at = socket(root)?; if UnixStream::connect(&at).is_ok() { return Ok(()); } let _ = fs::remove_file(&at); let l = UnixListener::bind(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    let last = Arc::new(Mutex::new((Instant::now(), false)));
    { let (last, at) = (last.clone(), at.clone()); std::thread::spawn(move || loop { std::thread::sleep(Duration::from_secs(60)); let g = last.lock().unwrap(); if !g.1 && g.0.elapsed() > IDLE { let _ = fs::remove_file(&at); std::process::exit(0); } }); }
    let mut e: Option<Engine> = None; let me = identity();
    for s in l.incoming() {
        let Ok(s) = s else { continue }; last.lock().unwrap().1 = true; let mut args = vec![]; for l in BufReader::new(&s).lines() { match l { Ok(l) if !l.is_empty() => args.push(l), _ => break } }
        if args.is_empty() { continue; } let who = args.remove(0); if who != me && args.first().is_none_or(|a| a != "stop") { let _ = fs::remove_file(&at); drop(e); let _ = (&s).write_all(b"n\n"); return Ok(()); }
        let w = Arc::new(Mutex::new(s)); let out: Out = { let w = w.clone(); Arc::new(move |k, t| { let mut b = String::new(); for l in t.lines() { b.push(k); b.push_str(l); b.push('\n'); } let _ = w.lock().unwrap().write_all(b.as_bytes()); }) };
        let stop = args.first().is_some_and(|a| a == "stop"); let code = if stop { let _ = fs::remove_file(&at); 0 } else { run(&args, &mut e, &out) }; let _ = w.lock().unwrap().write_all(format!("x{code}\n").as_bytes());
        if stop { drop(e); return Ok(()); } *last.lock().unwrap() = (Instant::now(), false);
    }
    Ok(())
}
