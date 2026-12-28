//! Strip the copies that go into the APK. Keep separate crash symbols next
//! to an APK or in the bundle's metadata, never in the app's class path.
use crate::{engine::{android, hash, Engine, Res}, files::{err, remove, write}};
use tandoor_android::{apk::{Entry, Source}, native, packaging::Glob};
use tandoor_xdl::project::Module;
use std::{fs, path::{Path, PathBuf}, process::Command};

pub const ARCHIVE: &str = "native-debug-symbols.zip";

pub struct Symbols {
    tools: Option<PathBuf>,
    version: Option<String>,
    keep: Vec<Glob>,
    level: String,
    pub key: String,
}

impl Engine {
    pub fn native_symbols(&self, app: &Module) -> Res<Symbols> { self.native_symbols_of(app, app) }
    /// The same for a part of the application, which has its own native code and rules for it.
    pub fn native_symbols_of(&self, app: &Module, part: &Module) -> Res<Symbols> {
        let a = self.a(part)?;
        let v = self.variant(app);
        let level = self.a(app)?.build_types.iter().find(|b| b.name == v.build_type)
            .and_then(|b| b.debug_symbol_level.clone())
            .unwrap_or_else(|| if self.debuggable(app) { "NONE" } else { "SYMBOL_TABLE" }.into());
        let version = [part, app].iter().find_map(|m| m.android.as_ref().and_then(|a| a.packaging.ndk.clone()).or_else(|| m.features.native_code.as_ref().map(|c| c.ndk.clone())));
        let keep = a.packaging.keep_debug_symbols.iter().map(|p| android(Glob::new(p))).collect::<Res<_>>()?;
        let mut tools = None;
        let mut inputs = vec![format!("{version:?} {level}")];
        if let Some(ndk) = &version {
            if ndk.is_empty() || !ndk.starts_with(|c: char| c.is_ascii_digit())
                || !ndk.bytes().all(|b| b.is_ascii_alphanumeric() || b".- ".contains(&b)) {
                return Err("expected an NDK version in packaging.nativeLibraries.ndk".into());
            }
            let host = if cfg!(target_os = "macos") { "darwin-x86_64" } else { "linux-x86_64" };
            let bin = self.sdk_root()?.join("ndk").join(ndk).join("toolchains/llvm/prebuilt").join(host).join("bin");
            if bin.join("llvm-strip").is_file() && bin.join("llvm-objcopy").is_file() {
                for tool in ["llvm-strip", "llvm-objcopy"] {
                    inputs.push(self.hashes.of(&bin.join(tool))?.to_hex().to_string());
                }
                tools = Some(bin);
            }
        }
        Ok(Symbols { tools, version, level, keep, key: hash(inputs) })
    }
}

impl Symbols {
    pub fn process(&self, e: &Engine, entries: &mut [Entry], warnings: &mut Vec<String>) -> Res<Vec<(String, Vec<u8>)>> {
        let mut symbols = vec![];
        let mut retained = vec![];
        for entry in entries {
            if !entry.name.ends_with(".so") || self.keep.iter().any(|g| g.matches(&entry.name))
                || !android(native::has_symbols(&entry.source))? { continue; }
            let Some(bin) = &self.tools else { retained.push(entry.name.clone()); continue };
            let sum = match &entry.source {
                Source::File(f) => e.hashes.of(f)?,
                s => blake3::hash(&android(s.read())?),
            };
            let key = hash([&self.key, &sum.to_hex().to_string()]);
            let full = self.level == "FULL";
            let dir = e.shared("stripped", &key, |dir| {
                let input = dir.join("original");
                write(&input, &android(entry.source.read())?)?;
                run(bin, "llvm-strip", "--strip-unneeded", &input, &dir.join("lib.so"))?;
                if self.level != "NONE" {
                    let flag = if full { "--only-keep-debug" } else { "--strip-debug" };
                    run(bin, "llvm-objcopy", flag, &input, &dir.join("symbols"))?;
                }
                remove(&input)
            }).map_err(|why| format!("{}: {why}", entry.name))?;
            entry.source = Source::File(dir.join("lib.so"));
            if self.level != "NONE" {
                let ext = if full { "dbg" } else { "sym" };
                let file = dir.join("symbols");
                symbols.push((format!("{}.{ext}", entry.name.trim_start_matches("lib/")), fs::read(&file).map_err(err(&file))?));
            }
        }
        if !retained.is_empty() {
            let fix = self.version.as_ref().map_or_else(|| "set packaging.nativeLibraries.ndk".into(),
                |v| format!("install the NDK with sdkmanager \"ndk;{v}\""));
            warnings.push(format!("kept native symbols in {}. To strip them, {fix}", retained.join(", ")));
        }
        Ok(symbols)
    }
}

fn run(bin: &Path, tool: &str, flag: &str, input: &Path, output: &Path) -> Res {
    let path = bin.join(tool);
    let mut cmd = Command::new(&path);
    cmd.arg(flag).arg(input);
    if tool == "llvm-strip" { cmd.arg("-o"); }
    let result = cmd.arg(output).output().map_err(err(&path))?;
    if !result.status.success() { return Err(format!("{tool} failed: {}", String::from_utf8_lossy(&result.stderr).trim())); }
    Ok(())
}
