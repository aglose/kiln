//! Build-time WebAssembly tools. The guest has no WASI, filesystem, environment,
//! clock or network. Paths are data. Only the host writes declared outputs.
use crate::{
    engine::{Engine, Rec, Res},
    files,
};
use kiln_xdl::project::{BuildStep, Module};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use wasmi::{Caller, Config, Error, Linker, Store, StoreLimits, StoreLimitsBuilder};

const MIB: usize = 1024 * 1024;
const MAX_INPUT: usize = 512 * MIB;
const MAX_OUTPUT: usize = 64 * MIB;

struct Guest<'a> {
    inputs: &'a [(String, Vec<u8>)],
    step: &'a BuildStep,
    output: Vec<Option<Vec<u8>>>,
    limits: StoreLimits,
    remaining: usize,
    read_budget: usize,
}

fn execute(
    tool: &[u8],
    step: &BuildStep,
    inputs: &[(String, Vec<u8>)],
) -> Result<Vec<Vec<u8>>, Error> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = wasmi::Engine::new(&config);
    let module = wasmi::Module::new(&engine, tool)?;
    let guest = Guest {
        inputs,
        step,
        output: vec![None; step.outputs.len()],
        limits: StoreLimitsBuilder::new()
            .memories(1)
            .tables(1)
            .memory_size(MAX_OUTPUT)
            .table_elements(65536)
            .build(),
        remaining: MAX_OUTPUT,
        read_budget: MAX_INPUT * 2,
    };
    let mut store = Store::new(&engine, guest);
    store.limiter(|g| &mut g.limits);
    store.set_fuel(100_000_000)?;
    let mut linker = Linker::new(&engine);
    linker.func_wrap(
        "kiln",
        "count",
        |c: Caller<Guest>, kind: u32| -> Result<u32, Error> {
            let g = c.data();
            Ok(match kind {
                0 | 1 => g.inputs.len(),
                2 => g.step.args.len(),
                3 => g.step.outputs.len(),
                _ => return Err(Error::new("unknown input kind")),
            } as u32)
        },
    )?;
    linker.func_wrap(
        "kiln",
        "read",
        |mut c: Caller<Guest>,
         kind: u32,
         index: u32,
         offset: u32,
         ptr: u32,
         capacity: u32|
         -> Result<u32, Error> {
            let memory = c
                .get_export("memory")
                .and_then(|x| x.into_memory())
                .ok_or_else(|| Error::new("export memory"))?;
            let (mem, g) = memory.data_and_store_mut(&mut c);
            let i = index as usize;
            let bytes = match kind {
                0 => g.inputs.get(i).map(|x| x.0.as_bytes()),
                1 => g.inputs.get(i).map(|x| x.1.as_slice()),
                2 => g.step.args.get(i).map(|v| v.as_bytes()),
                3 => g.step.outputs.get(i).map(|v| v.as_bytes()),
                _ => None,
            }
            .and_then(|b| b.get(offset as usize..))
            .ok_or_else(|| Error::new("invalid input or offset"))?;
            let n = bytes.len().min(capacity as usize);
            g.read_budget = g
                .read_budget
                .checked_sub(n)
                .ok_or_else(|| Error::new("read budget exceeded"))?;
            mem.get_mut(ptr as usize..)
                .and_then(|b| b.get_mut(..n))
                .ok_or_else(|| Error::new("invalid guest buffer"))?
                .copy_from_slice(&bytes[..n]);
            Ok(bytes.len() as u32)
        },
    )?;
    linker.func_wrap(
        "kiln",
        "emit",
        |mut c: Caller<Guest>, index: u32, ptr: u32, size: u32| -> Result<(), Error> {
            let memory = c
                .get_export("memory")
                .and_then(|x| x.into_memory())
                .ok_or_else(|| Error::new("export memory"))?;
            let (mem, g) = memory.data_and_store_mut(&mut c);
            let slot = g
                .output
                .get_mut(index as usize)
                .ok_or_else(|| Error::new("undeclared output"))?;
            if slot.is_some() {
                return Err(Error::new("duplicate output"));
            }
            g.remaining = g
                .remaining
                .checked_sub(size as usize)
                .ok_or_else(|| Error::new("output limit exceeded"))?;
            let data = mem
                .get(ptr as usize..)
                .and_then(|b| b.get(..size as usize))
                .ok_or_else(|| Error::new("invalid guest buffer"))?;
            *slot = Some(data.to_vec());
            Ok(())
        },
    )?;
    let instance = linker.instantiate_and_start(&mut store, &module)?;
    let status = instance
        .get_typed_func::<(), i32>(&store, "run")?
        .call(&mut store, ())?;
    if status != 0 {
        return Err(Error::new(format!("tool returned {status}")));
    }
    store
        .into_data()
        .output
        .into_iter()
        .enumerate()
        .map(|(i, v)| v.ok_or_else(|| Error::new(format!("missing output {}", step.outputs[i]))))
        .collect()
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

/// Never follow links, including in intermediate path components.
fn checked(base: &Path, name: &str) -> Res<PathBuf> {
    let mut p = base.to_path_buf();
    for part in name.split('/') {
        p.push(part);
        if fs::symlink_metadata(&p)
            .map_err(files::err(&p))?
            .is_symlink()
        {
            return Err(format!("symbolic link in declared path: {}", p.display()));
        }
    }
    Ok(p)
}

fn tree(p: &Path, base: &Path, files: &mut BTreeMap<String, PathBuf>) -> Res {
    let meta = fs::symlink_metadata(p).map_err(files::err(p))?;
    if meta.is_dir() {
        for f in fs::read_dir(p).map_err(files::err(p))? {
            let child = f.map_err(files::err(p))?.path();
            if child.ends_with(".kiln") || child.ends_with(".git") {
                return Err("build and VCS directories are not step inputs".into());
            }
            tree(&child, base, files)?;
        }
    } else if meta.is_file() {
        let name = p
            .strip_prefix(base)
            .unwrap()
            .to_str()
            .ok_or("step paths must be UTF-8")?
            .to_owned();
        if files.insert(name.clone(), p.into()).is_some() {
            return Err(format!("duplicate step input {name}"));
        }
    } else {
        return Err(format!(
            "expected regular file or directory: {}",
            p.display()
        ));
    }
    Ok(())
}

fn read(p: &Path, budget: &mut usize) -> Res<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![];
    fs::File::open(p)
        .and_then(|f| f.take(*budget as u64 + 1).read_to_end(&mut bytes))
        .map_err(files::err(p))?;
    *budget = budget
        .checked_sub(bytes.len())
        .ok_or("build step size limit exceeded")?;
    Ok(bytes)
}

fn intact(dir: &Path, outputs: &[String], hashes: &[String]) -> bool {
    let mut found = BTreeMap::new();
    outputs.len() == hashes.len()
        && tree(dir, dir, &mut found).is_ok()
        && outputs.len() == found.len()
        && outputs.iter().zip(hashes).all(|(name, sum)| {
            found
                .get(name)
                .is_some_and(|p| files::sha256(p).as_ref() == Ok(sum))
        })
}

pub fn active(m: &Module) -> impl Iterator<Item = &BuildStep> {
    m.steps
        .iter()
        .filter(move |_| !m.is_synthetic() && crate::instrument::target(m).is_none())
}

impl Engine {
    // Project paths never enter the key. The guest only sees relative input
    // names, bytes, ordered arguments and declared output names.
    fn cached_generator(
        &self,
        step: &BuildStep,
        rec: &Rec,
        run: impl Fn() -> Res<Vec<Vec<u8>>>,
    ) -> Res<(Vec<Vec<u8>>, bool)> {
        if !step.cache {
            return run().map(|v| (v, false));
        }
        let key = digest(&serde_json::to_vec(&("wasm-v1", &rec.key, &rec.files)).unwrap());
        let mut generated = None;
        let cache = self.shared("generators", &key, |tmp| {
            let files = run()?;
            let mut sums = vec![];
            for (i, data) in files.iter().enumerate() {
                files::write(&tmp.join(i.to_string()), data)?;
                sums.push(digest(data));
            }
            files::write(
                &tmp.join("manifest"),
                &serde_json::to_vec(&(&key, sums)).unwrap(),
            )?;
            generated = Some(files);
            Ok(())
        })?;
        if let Some(result) = generated {
            return Ok((result, false));
        }
        let restore = || -> Option<Vec<Vec<u8>>> {
            let manifest = checked(&cache, "manifest").ok()?;
            let (saved, sums): (String, Vec<String>) =
                serde_json::from_slice(&read(&manifest, &mut (4 * MIB)).ok()?).ok()?;
            if saved != key || sums.len() != step.outputs.len() {
                return None;
            }
            let mut budget = MAX_OUTPUT;
            sums.iter()
                .enumerate()
                .map(|(i, hash)| {
                    let file = checked(&cache, &i.to_string()).ok()?;
                    let data = read(&file, &mut budget).ok()?;
                    (digest(&data) == *hash).then_some(data)
                })
                .collect()
        };
        if let Some(data) = restore() {
            return Ok((data, true));
        }
        // Leave a concurrently used store untouched. A bad entry must never
        // supply even part of the result.
        self.notes.lock().unwrap().insert(format!(
            "ignored damaged generator cache entry for {}",
            step.name
        ));
        run().map(|v| (v, false))
    }

    pub fn step_dirs(&self, m: &Module, attach: &str) -> Vec<PathBuf> {
        active(m)
            .filter(|s| s.attach == attach)
            .map(|s| self.at(&m.path).join("steps").join(&s.name))
            .collect()
    }

    pub fn declared_step(&self, m: &Module, step: &BuildStep, apks: &[PathBuf]) -> Res {
        let start = Instant::now();
        let name = format!("{} step {}", m.path, step.name);
        let base = self.p.root.join(&m.dir);
        let steps = self.at(&m.path).join("steps");
        if fs::symlink_metadata(&steps).is_ok_and(|meta| meta.is_symlink()) {
            return Err(format!("symbolic link in step output path: {}", steps.display()));
        }
        let dir = steps.join(&step.name);
        let tool = checked(&base, &step.tool)?;
        if !tool.is_file() {
            return Err("step tool must be a regular file".into());
        }
        let bytes = read(&tool, &mut (16 * MIB))?;
        if digest(&bytes) != step.sha256 {
            return Err(format!("tool SHA-256 mismatch for {}", step.tool));
        }
        let mut paths = BTreeMap::new();
        for input in &step.inputs {
            tree(&checked(&base, input)?, &base, &mut paths)?;
        }
        let mut inputs = vec![];
        let mut budget = MAX_INPUT;
        let mut rec = Rec {
            key: crate::engine::hash([format!("{step:?}")]),
            ..Default::default()
        };
        for (path, file) in paths.into_iter().chain(apks.iter().map(|p| {
            (
                format!("@apk/{}", p.file_name().unwrap().to_string_lossy()),
                p.clone(),
            )
        })) {
            let data = read(&file, &mut budget)?;
            if rec.files.insert(path.clone(), digest(&data)).is_some() {
                return Err(format!("duplicate input {path}"));
            }
            inputs.push((path, data));
        }
        let old = self.rec(&name);
        let check = step.attach == "apkCheck";
        if let Some(o) = old
            .as_ref()
            .filter(|o| o.key == rec.key && o.files == rec.files)
        {
            if check || intact(&dir, &step.outputs, &o.gives) {
                return Ok(());
            }
        }
        let (results, restored) = self.cached_generator(step, &rec, || {
            execute(&bytes, step, &inputs).map_err(|e| format!("{}: {e}", step.tool))
        })?;
        self.begin(&name)?;
        if !check {
            files::remove(&dir)?;
            for (path, data) in step.outputs.iter().zip(results) {
                rec.gives.push(digest(&data));
                files::write(&dir.join(path), &data)?;
            }
            if !intact(&dir, &step.outputs, &rec.gives) {
                return Err("step outputs differ from the declaration".into());
            }
            if step.attach == "classes" {
                self.look(
                    &format!("{} steps/{}", m.path, step.name),
                    &dir,
                    &self.kotlin_tools()?,
                )?;
            }
        }
        let why = if restored {
            "restored verified generator outputs".into()
        } else if old
            .as_ref()
            .is_some_and(|o| o.key == rec.key && o.files == rec.files)
        {
            "output files changed".into()
        } else {
            self.why(old.as_ref(), &rec)
        };
        self.done(&name, rec);
        self.worked(&name, start, why);
        Ok(())
    }
}
