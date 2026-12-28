//! Reuse the Kotlin/Native daemon entry point for KLIBs in a project server.
//! The ordinary launcher remains authoritative for links and JVM options.
use crate::{
    engine::{out_dir, Res},
    files, server,
};
use std::{
    cell::RefCell,
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::Ordering,
};

const SOURCE: &str = include_str!("KonanWorker.java");

thread_local! {
    // The server executes project requests serially on one thread. Its exit
    // (including an idle timeout or tandoor stop) closes the child's stdin.
    static ACTIVE: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

struct Worker {
    tool: String,
    child: Child,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn start(root: &Path, bin: &Path, tool: &str) -> Res<Self> {
        let home = bin.parent().unwrap().parent().unwrap();
        let java = env::var_os("JAVA_HOME")
            .map(|d| Path::new(&d).join("bin/java"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| "java".into());
        let mut cmd = Command::new(java);
        // Mirror the release distributions' run_konan environment.
        let blacklist = home.join("tools/env_blacklist");
        for name in fs::read_to_string(&blacklist)
            .map_err(files::err(&blacklist))?
            .lines()
        {
            if !name.is_empty() {
                cmd.env_remove(name);
            }
        }
        let source = out_dir(root).join("KonanWorker.java");
        files::write(&source, SOURCE.as_bytes())?;
        let child = cmd
            .current_dir(root)
            .args([
                "-ea",
                "-Xmx3G",
                "-XX:TieredStopAtLevel=1",
                "-Dfile.encoding=UTF-8",
            ])
            .arg(format!("-Dkonan.home={}", home.display()))
            .arg("-cp")
            .arg(home.join("konan/lib/kotlin-native-compiler-embeddable.jar"))
            .args(["--source", "17"])
            .arg(&source)
            .env("LIBCLANG_DISABLE_CRASH_RECOVERY", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut worker = Self {
            child,
            tool: tool.into(),
        };
        let mut ready = [0; 4];
        worker
            .child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .map_err(|e| e.to_string())?;
        if &ready != b"KLIB" {
            return Err("Kotlin/Native worker failed to start".into());
        }
        Ok(worker)
    }

    fn compile(&mut self, args: &[String]) -> io::Result<Res> {
        let mut request = Vec::new();
        request.extend((args.len() as u32).to_be_bytes());
        for arg in args {
            request.extend((arg.len() as u32).to_be_bytes());
            request.extend(arg.as_bytes());
        }
        self.child.stdin.as_mut().unwrap().write_all(&request)?;
        let reply = self.child.stdout.as_mut().unwrap();
        let mut header = [0; 5];
        reply.read_exact(&mut header)?;
        let size = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        if header[0] > 1 || size > 64 * 1024 * 1024 {
            return Err(io::Error::other("invalid Kotlin/Native worker response"));
        }
        let mut logs = vec![0; size];
        reply.read_exact(&mut logs)?;
        Ok(if header[0] == 1 {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&logs).into_owned())
        })
    }
}

fn eligible(version: &str, args: &[String]) -> bool {
    matches!(version, "2.4.21" | "2.5.0")
        && !args.iter().any(|s| {
            s.starts_with('@') || s.starts_with("-J") || s.starts_with("-D") || s == "--time"
        })
        && ["JAVA_OPTS", "JAVACMD"]
            .iter()
            .all(|k| env::var_os(k).is_none_or(|v| v.is_empty()))
        && match env::var("TANDOOR_KONAN_WORKER").as_deref() {
            Ok("on") => true,
            Err(_) => env::var_os("TANDOOR_KONAN_HOME").is_none(),
            _ => false,
        }
}

/// None means the original launcher must handle this invocation. Once sent
/// to the compiler, errors are final and the failed worker is discarded.
pub fn compile(root: &Path, bin: &Path, version: &str, tool: &str, args: &[String]) -> Option<Res> {
    if !server::STAYS.load(Ordering::Relaxed) || !eligible(version, args) {
        return None;
    }
    ACTIVE.with_borrow_mut(|slot| {
        if slot
            .as_mut()
            .is_some_and(|w| w.tool != tool || !matches!(w.child.try_wait(), Ok(None)))
        {
            *slot = None;
        }
        if slot.is_none() {
            *slot = Some(Worker::start(root, bin, tool).ok()?);
        }
        let result = slot.as_mut().unwrap().compile(args).unwrap_or_else(|e| {
            Err(format!(
                "Kotlin/Native worker: {e}. See .tandoor/server.log or set TANDOOR_KONAN_WORKER=off"
            ))
        });
        if result.is_err() {
            *slot = None;
        }
        Some(result)
    })
}
