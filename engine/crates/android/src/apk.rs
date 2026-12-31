//! Writes the APK: packs what is worth packing on several threads, aligns what Android maps into memory, and signs.
//! When only some entries changed, the packed bytes of the others are taken from the last APK. The entries that change
//! most (the dex files) come last, so usually the start of the file stays the same and only its end is new.

use crate::error::{At, Error, Result};
use crate::sign::{Alg, Signer, CHUNK};
use crate::zip::{classic_end_record, Archive, Head, Stamp, DEFLATED, STORED};
use crate::{par_map, temp_beside, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Where the content of an entry comes from.
#[derive(Debug, Clone)]
pub enum Source {
    Bytes(Vec<u8>),
    File(PathBuf),
    /// An entry of another zip file. Packed bytes are copied as they are.
    Zip(Arc<Archive>, usize),
}

impl Source {
    /// The whole content.
    pub fn read(&self) -> Result<Vec<u8>> {
        match self {
            Source::Bytes(b) => Ok(b.clone()),
            Source::File(p) => std::fs::read(p).at(p),
            Source::Zip(a, i) => a.read(&a.entries[*i]),
        }
    }
    fn place(&self) -> String {
        match self {
            Source::Bytes(_) => "a generated file".into(),
            Source::File(p) => p.display().to_string(),
            Source::Zip(a, _) => a.path.display().to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub source: Source,
    /// Not compressed, so that Android can read it in place. Such entries are aligned: native libraries to 16 KB
    /// (memory pages), everything else to 4 bytes.
    pub stored: bool,
}

/// The entries of aapt2's output: the binary manifest, resources.arsc and res/, stored or packed as aapt2 decided.
pub fn linked_resources(path: &Path) -> Result<Vec<Entry>> {
    let zip = Arc::new(Archive::open(path)?);
    let entries = zip.entries.iter().enumerate();
    Ok(entries.map(|(i, e)| Entry { name: e.name.clone(), source: Source::Zip(zip.clone(), i), stored: e.method == STORED }).collect())
}

/// Change only the typed android:versionCode of the root element, after
/// resource shrinking and before compression and signing. AAPT2 does not
/// keep a raw string for this integer. Reject other encodings.
pub fn split_version_code(xml: &mut [u8], base: i32, code: i32) -> Result<()> {
    let at = version_code_position(xml).ok_or_else(|| Error::new("cannot locate integer android:versionCode in linked AndroidManifest.xml"))?;
    if xml[at..at + 4] != base.to_le_bytes() {
        return Err(Error::new("linked AndroidManifest.xml versionCode differs from the variant"));
    }
    xml[at..at + 4].copy_from_slice(&code.to_le_bytes());
    Ok(())
}

// Android ResXMLTree, with attribute names identified by the resource map
// (string pool indexes and attribute order can change between builds).
fn version_code_position(xml: &[u8]) -> Option<usize> {
    fn short(b: &[u8], i: usize) -> Option<usize> {
        Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize)
    }
    fn word(b: &[u8], i: usize) -> Option<usize> {
        Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
    }
    if short(xml, 0)? != 3 || short(xml, 2)? != 8 || word(xml, 4)? != xml.len() { return None; }
    let mut pos = 8;
    let mut ids = None;
    while pos < xml.len() {
        let header = short(xml, pos + 2)?;
        let size = word(xml, pos + 4)?;
        if header < 8 || size < header { return None; }
        let body = xml.get(pos + header..pos + size)?;
        match short(xml, pos)? {
            0x0180 if ids.is_none() => ids = Some(body), // RES_XML_RESOURCE_MAP_TYPE
            0x0102 => { // RES_XML_START_ELEMENT_TYPE
                let ids = ids?;
                let start = short(body, 8)?;
                let count = short(body, 12)?;
                if header != 16 || start != 20 || short(body, 10)? != 20 { return None; }
                let attrs = body.get(start..start + count * 20)?;
                let mut found = None;
                for (i, attr) in attrs.chunks_exact(20).enumerate() {
                    let name = word(attr, 4)?;
                    if word(ids, name.checked_mul(4)?) != Some(0x0101021b) { continue; }
                    if found.is_some() || word(attr, 8)? != 0xffffffff || attr[12..16] != [8, 0, 0, 0x10] { return None; }
                    found = Some(pos + header + start + i * 20 + 16);
                }
                return found;
            }
            0x0001 | 0x0100 => {} // string pool, start namespace
            _ => return None,
        }
        pos += size;
    }
    None
}

/// The dex files of some folders as classes.dex, classes2.dex, … in the order of the folders and, within one,
/// of their numbers. They are numbered anew, because Android stops loading at the first number that is missing.
pub fn dex_files(dirs: &[PathBuf], stored: bool) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for dir in dirs {
        let mut here: Vec<(u32, PathBuf)> = Vec::new();
        for (rel, path) in crate::walk(dir, &|_, _| false)? {
            let number = rel.strip_prefix("classes").and_then(|r| r.strip_suffix(".dex"));
            let number = number.and_then(|n| if n.is_empty() { Some(1) } else { n.parse().ok() });
            here.push((number.ok_or_else(|| Error::at(&path, "a dex file must be named classes.dex, classes2.dex and so on"))?, path));
        }
        here.sort();
        for (_, path) in here {
            out.push(Entry { name: dex_name(out.len() as u32 + 1), source: Source::File(path), stored });
        }
    }
    Ok(out)
}

/// `classes.dex`, `classes2.dex`, …
pub fn dex_name(number: u32) -> String {
    if number == 1 { "classes.dex".into() } else { format!("classes{number}.dex") }
}

/// The level for debug builds. Level 1 of the zlib used here is much weaker than Java's: on the 100 MB of dex files of
/// Now in Android it gave 41.7 MB, level 3 gave 32.3 MB in about 1.5 times the time, Gradle's packager 34.2 MB.
pub const DEBUG_LEVEL: u32 = 3;
/// For an application that people download: made seldom, and every byte counts. From level 10 on libdeflate packs, which
/// makes the code of Now in Android 4 % smaller than Gradle's packager does. It cannot pack a file in pieces.
pub const RELEASE_LEVEL: u32 = 12;

pub struct Options<'a> {
    /// Omit signing for artifacts intended for an external signing step.
    pub signer: Option<&'a Signer>,
    /// The lowest Android version of the app. Below 24 (Android 7) an APK needs the older signature v1, which is not supported.
    pub min_sdk: u32,
    /// 1 (fast) to 9 (small); see [`DEBUG_LEVEL`].
    pub level: u32,
    pub threads: usize,
    /// A file for what the next call needs to reuse this APK. Without it every APK is written from scratch.
    pub state: Option<&'a Path>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    pub entries: usize,
    /// Entries whose bytes came from the last APK, and of these the ones that kept their place at the start.
    pub reused: usize,
    pub unmoved: usize,
    /// Entries that were compressed now.
    pub packed: usize,
    pub bytes: u64,
}

/// What is known about an entry of the last APK.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Old {
    name: String,
    /// Identifies the content and how it was packed; empty when it must not be reused.
    key: String,
    start: u64,
    data: u64,
    method: u16,
    crc: u32,
    packed: u32,
    size: u32,
}

#[derive(Serialize, Deserialize)]
struct State {
    version: u32,
    len: u64,
    mtime: i128,
    ctime: i128,
    ino: u64,
    alg: String,
    entries: Vec<Old>,
    /// The digests of the full pieces of 1 MB from the start, in hex.
    chunks: Vec<String>,
}

const STATE_VERSION: u32 = 2;
const PIECE: usize = 512 << 10;
/// How much unpacked data may wait for its turn to be written.
const WINDOW: usize = 64 << 20;

/// Writes `out` from the entries, whose order does not matter, and signs it when requested. `out` is replaced in one step.
pub fn write(out: &Path, entries: Vec<Entry>, o: &Options) -> Result<Report> {
    write_with_version_deflate(out, entries, o, false)
}

/// AGP 9.6 keeps Java version markers deflated even in debug APKs.
/// Earlier packagers can store a marker when compression makes it larger.
pub fn write_with_version_deflate(out: &Path, mut entries: Vec<Entry>, o: &Options, deflate_versions: bool) -> Result<Report> {
    if o.signer.is_some() && o.min_sdk < 24 {
        return Err(Error::at(out, format!("minSdk {} needs the APK signature v1 (JAR signing), which is not supported; it works from minSdk 24", o.min_sdk)));
    }
    entries.sort_by(|a, b| rank(&a.name).cmp(&rank(&b.name)).then_with(|| a.name.cmp(&b.name)));
    check_names(out, &entries)?;
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
    let keys = par_map(&entries, o.threads, |e| key(e, o.level, started, deflate_versions))?;
    let last = o.state.zip(o.signer).and_then(|(s, signer)| Last::open(out, s, signer.alg));

    let temp = temp_beside(out);
    let file = File::options().read(true).write(true).create_new(true).open(&temp).at(&temp)?;
    let written = write_to(&file, &temp, &entries, &keys, last.as_ref(), o, deflate_versions);
    let (report, olds, chunks) = match written.and_then(|w| crate::replace(&temp, &file, out).at(out).map(|()| w)) {
        Ok(w) => w,
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
    };
    if let Some((path, signer)) = o.state.zip(o.signer) {
        let s = Stamp::of(&file).at(out)?; // after the rename, which changes the change time
        let chunks = chunks.iter().map(|c| c.iter().map(|b| format!("{b:02x}")).collect()).collect();
        let state = State { version: STATE_VERSION, len: s.len, mtime: s.mtime_ns, ctime: s.ctime_ns, ino: s.ino, alg: signer.alg.name().into(), entries: olds, chunks };
        // A damaged entry offset or digest must never be used to sign a new APK.
        let mut bytes = serde_json::to_vec(&state).at(path)?;
        bytes.extend(crc32fast::hash(&bytes).to_le_bytes());
        write_atomic(path, &bytes)?;
    }
    Ok(report)
}

const JAVA_RESOURCE: u8 = 1;

// AGP keeps Java resources deflated in release APKs even when the deflate
// header costs more than it saves (notably the AndroidX version files).
fn deflate_java(e: &Entry, level: u32, deflate_versions: bool) -> bool {
    let version = deflate_versions && e.name.starts_with("META-INF/") && e.name.ends_with(".version");
    !e.stored && (level == RELEASE_LEVEL || version) && matches!(e.source, Source::Zip(..)) && rank(&e.name).0 == JAVA_RESOURCE
}

/// What changes rarely comes first.
fn rank(name: &str) -> (u8, u32) {
    if let Some(n) = name.strip_prefix("classes").and_then(|n| n.strip_suffix(".dex")) {
        return (6, n.parse().unwrap_or(1));
    }
    let first = match name {
        "AndroidManifest.xml" => 5,
        "resources.arsc" => 4,
        n if n.starts_with("lib/") => 0,
        n if n.starts_with("assets/") => 2,
        n if n.starts_with("res/") => 3,
        _ => JAVA_RESOURCE,
    };
    (first, 0)
}

// Android rejects a ZIP64 locator when verifying the APK Signing Block.
// Unsigned APKs must remain signable by external tools too.
const NO_ZIP64: &str = "Android APK signing does not support ZIP64";

fn check_apk_size(name: &str, size: u64) -> Result<()> {
    if size >= u32::MAX as u64 {
        return Err(Error::new(format!("{name} needs ZIP64 ({size} bytes), but {NO_ZIP64}")));
    }
    Ok(())
}

fn check_names(out: &Path, entries: &[Entry]) -> Result<()> {
    if entries.len() > 65534 {
        return Err(Error::at(out, format!("the app has {} files (maximum 65534), but {NO_ZIP64}", entries.len())));
    }
    let mut seen: HashMap<&str, &Entry> = HashMap::with_capacity(entries.len());
    for e in entries {
        if e.name.is_empty() || e.name.len() > 60000 || e.name.contains(['\\', '\0']) || e.name.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return Err(Error::at(out, format!("{:?} from {} is not a valid name for a file in an APK", e.name, e.source.place())));
        }
        if let Some(old) = seen.insert(&e.name, e) {
            return Err(Error::at(out, format!("{} comes from two places: {} and {}", e.name, old.source.place(), e.source.place())));
        }
    }
    Ok(())
}

/// Equal keys mean equal bytes in the APK. Files are told apart by their stamp, not by reading them.
fn key(e: &Entry, level: u32, started: i128, deflate_versions: bool) -> Result<String> {
    // Two writes within one tick of the file system clock leave the same stamp. So a file that changed just before
    // we look at it gets no key, and the next build reads it again.
    const TICK: i128 = 50_000_000;
    let stamp = |p: &Path, s: &Stamp| {
        (s.ctime_ns.max(s.mtime_ns) < started - TICK).then(|| format!("{} {} {} {} {}", s.len, s.mtime_ns, s.ctime_ns, s.ino, p.display()))
    };
    let what = match &e.source {
        Source::Bytes(b) => {
            check_apk_size(&e.name, b.len() as u64)?;
            Some(Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect())
        }
        Source::File(p) => {
            let f = File::open(p).at(p)?;
            let metadata = Stamp::of(&f).at(p)?;
            check_apk_size(&e.name, metadata.len)?;
            stamp(p, &metadata)
        }
        Source::Zip(a, i) => {
            check_apk_size(&e.name, a.entries[*i].size)?;
            stamp(&a.path, &a.stamp).map(|s| format!("{}!{s}", a.entries[*i].name))
        }
    };
    let how = if e.stored { "stored".to_string() } else if deflate_java(e, level, deflate_versions) { format!("deflate {level}") } else { format!("level {level}") };
    Ok(what.map(|w| format!("{how} {w}")).unwrap_or_default())
}

/// The last APK, if it is still exactly the file that was written then.
struct Last {
    file: File,
    entries: Vec<Old>,
    index: HashMap<String, usize>,
    chunks: Vec<Vec<u8>>,
}

impl Last {
    fn open(apk: &Path, state: &Path, alg: Alg) -> Option<Last> {
        let bytes = std::fs::read(state).ok()?;
        let (data, check) = bytes.split_last_chunk::<4>()?;
        if crc32fast::hash(data) != u32::from_le_bytes(*check) { return None; }
        let s: State = serde_json::from_slice(data).ok()?;
        let file = File::open(apk).ok()?;
        let now = Stamp::of(&file).ok()?;
        let then = Stamp { len: s.len, mtime_ns: s.mtime, ctime_ns: s.ctime, ino: s.ino };
        if s.version != STATE_VERSION || now != then || s.alg != alg.name() {
            return None;
        }
        let hex = |h: &String| (0..h.len() / 2).map(|i| u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>();
        let chunks = s.chunks.iter().map(hex).collect::<Option<Vec<_>>>()?;
        let index = s.entries.iter().enumerate().map(|(i, e)| (e.name.clone(), i)).collect();
        Some(Last { file, entries: s.entries, index, chunks })
    }
}

/// Writes in order through a buffer; `pos` is where the next byte goes.
struct Out<'a> {
    file: &'a File,
    path: &'a Path,
    pos: u64,
    buf: Vec<u8>,
}

impl Out<'_> {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        if self.buf.len() + data.len() > 1 << 20 {
            self.flush()?;
        }
        if data.len() > 1 << 20 {
            self.file.write_all_at(data, self.pos).at(self.path)?;
        } else {
            self.buf.extend(data);
        }
        self.pos += data.len() as u64;
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        self.file.write_all_at(&self.buf, self.pos - self.buf.len() as u64).at(self.path)?;
        self.buf.clear();
        Ok(())
    }
    /// Copy packed bytes directly between files where supported. Both
    /// cursors are explicit so a short copy can continue through the buffer.
    fn packed(&mut self, from: &File, name: &Path, at: u64, len: u64) -> Result<()> {
        #[cfg(target_os = "linux")]
        if len >= 128 << 10 {
            self.flush()?;
            let mut src = at;
            let mut left = len;
            while left != 0 {
                match rustix::fs::copy_file_range(from, Some(&mut src), self.file, Some(&mut self.pos), left as usize) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => left -= n as u64,
                }
            }
            return self.copy(from, name, src, left, |_| {});
        }
        self.copy(from, name, at, len, |_| {})
    }

    /// Copies a range of another file.
    fn copy(&mut self, from: &File, name: &Path, mut at: u64, mut len: u64, mut each: impl FnMut(&[u8])) -> Result<()> {
        while len > 0 {
            if self.buf.len() == 1 << 20 { self.flush()?; }
            let start = self.buf.len();
            let n = len.min((1 << 20) - start as u64) as usize;
            self.buf.resize(start + n, 0);
            let data = &mut self.buf[start..];
            from.read_exact_at(data, at).at(name)?;
            each(data);
            self.pos += n as u64;
            at += n as u64;
            len -= n as u64;
        }
        Ok(())
    }
}

type Written = (Report, Vec<Old>, Vec<Vec<u8>>);

fn write_to(file: &File, temp: &Path, entries: &[Entry], keys: &[String], last: Option<&Last>, o: &Options, deflate_versions: bool) -> Result<Written> {
    let reusable = |i: usize| {
        let l = last?;
        let old = &l.entries[*l.index.get(&entries[i].name)?];
        (!old.key.is_empty() && old.key == keys[i]).then_some(old)
    };
    // The entries at the start that are the same and at the same place: copied as one block.
    let unmoved = (0..entries.len()).take_while(|&i| last.is_some_and(|l| l.entries.get(i).is_some_and(|e| e.name == entries[i].name)) && reusable(i).is_some()).count();
    let mut out = Out { file, path: temp, pos: 0, buf: Vec::new() };
    let mut olds: Vec<Old> = Vec::with_capacity(entries.len());
    let mut known = Vec::new();
    if let Some(l) = last.filter(|_| unmoved > 0) {
        olds.extend_from_slice(&l.entries[..unmoved]);
        let e = &olds[unmoved - 1];
        let same_until = e.data + e.packed as u64;
        // std::io::copy lets the kernel copy without a way through this process.
        let n = std::io::copy(&mut std::io::Read::take(&l.file, same_until), &mut &*file).at(temp)?;
        if n != same_until {
            return Err(Error::at(temp, "the last APK became shorter while it was read"));
        }
        out.pos = same_until;
        known.extend_from_slice(&l.chunks[..l.chunks.len().min((same_until / CHUNK) as usize)]);
    }
    let mut report = Report { entries: entries.len(), unmoved, reused: unmoved, ..Default::default() };

    let jobs: Vec<usize> = (unmoved..entries.len()).filter(|&i| reusable(i).is_none() && needs_packing(&entries[i])).collect();
    let packer = Packer::new(entries, &jobs, o.level)?;
    std::thread::scope(|s| {
        let _stop = StopOnDrop(&packer); // also when this function returns early with an error
        for _ in 0..o.threads.clamp(1, packer.tasks.len().max(1)) {
            s.spawn(|| packer.work());
        }
        for (i, e) in entries.iter().enumerate().skip(unmoved) {
            if i < olds.len() { continue; }
            if out.pos >= u32::MAX as u64 {
                return Err(Error::at(out.path, NO_ZIP64));
            }
            if let Some(old) = reusable(i) {
                let last = last.unwrap();
                // Regenerate the first header (its padding can change).
                // A following header is identical when its offset changes
                // by a multiple of its alignment. Copy a whole run at once.
                let first = place(&mut out, e, &keys[i], old.method, old.crc, old.packed as u64, old.size as u64, |_| Ok(()))?;
                olds.push(first);
                let mut end = old.data + old.packed as u64;
                while olds.len() < entries.len() {
                    let Some(next) = reusable(olds.len()) else { break };
                    let start = out.pos + (end - old.data);
                    if next.start != end || next.data < end || next.method == STORED && start.abs_diff(end) % alignment(&next.name) != 0 {
                        break;
                    }
                    if start >= u32::MAX as u64 { return Err(Error::at(temp, NO_ZIP64)); }
                    olds.push(Old { start, data: start + (next.data - end), ..next.clone() });
                    end = next.data + next.packed as u64;
                }
                // Only whole signing chunks inside this exact byte range
                // qualify. Rehash both boundaries and all shifted ranges.
                if old.data == out.pos {
                    let first = old.data.div_ceil(CHUNK) as usize;
                    let limit = last.chunks.len().min((end / CHUNK) as usize);
                    if first < limit {
                        known.resize_with(first, Vec::new);
                        known.extend_from_slice(&last.chunks[first..limit]);
                    }
                }
                out.packed(&last.file, temp, old.data, end - old.data)?;
                report.reused += olds.len() - i;
                continue;
            }
            if needs_packing(e) {
                let p = packer.take(i)?;
                let packed: u64 = p.parts.iter().map(|x| x.len() as u64).sum();
                if packed < p.size || deflate_java(e, o.level, deflate_versions) {
                    olds.push(place(&mut out, e, &keys[i], DEFLATED, p.crc, packed, p.size, |out| p.parts.iter().try_for_each(|x| out.put(x)))?);
                    report.packed += 1;
                    continue;
                }
                // Packing made it larger: stored like the rest below.
            }
            olds.push(match &e.source {
                Source::Zip(a, z) if e.stored == (a.entries[*z].method == STORED) && (e.stored || deflate_java(e, o.level, deflate_versions) || a.entries[*z].packed < a.entries[*z].size) => {
                    let x = &a.entries[*z];
                    let at = a.data_offset(x)?;
                    place(&mut out, e, &keys[i], x.method, x.crc, x.packed, x.size, |out| out.packed(&a.file, &a.path, at, x.packed))?
                }
                Source::File(p) => store_file(&mut out, e, &keys[i], p)?,
                Source::Bytes(b) => store_bytes(&mut out, e, &keys[i], b)?,
                Source::Zip(..) => store_bytes(&mut out, e, &keys[i], &e.source.read()?)?,
            });
        }
        Ok(())
    })?;
    if out.pos >= u32::MAX as u64 {
        return Err(Error::at(temp, NO_ZIP64));
    }
    out.flush()?;
    let chunks = finish(&mut out, &olds, known, o)?;
    report.bytes = out.pos;
    Ok((report, olds, chunks))
}

/// Writes the header with the padding that puts the content at the right place, then the content.
#[allow(clippy::too_many_arguments)]
fn place(out: &mut Out, e: &Entry, key: &str, method: u16, crc: u32, packed: u64, size: u64, content: impl FnOnce(&mut Out) -> Result<()>) -> Result<Old> {
    check_apk_size(&e.name, size.max(packed))?;
    let start = out.pos;
    let extra = padding(start + 30 + e.name.len() as u64, if method == STORED { alignment(&e.name) } else { 1 });
    out.put(&Head { name: &e.name, method, crc, packed, size }.local(&extra))?;
    let data = out.pos;
    content(out)?;
    Ok(Old { name: e.name.clone(), key: key.into(), start, data, method, crc, packed: packed as u32, size: size as u32 })
}

fn alignment(name: &str) -> u64 {
    if name.starts_with("lib/") && name.ends_with(".so") { 16384 } else { 4 }
}

/// An extra field that fills up to the next multiple of `align`, in the form that Android's signer uses (0xd935).
/// Such a field has at least 6 bytes.
fn padding(at: u64, align: u64) -> Vec<u8> {
    let mut n = (align - at % align) % align;
    if n == 0 {
        return Vec::new();
    }
    while n < 6 {
        n += align;
    }
    let mut x = vec![0; n as usize];
    x[..2].copy_from_slice(&0xd935u16.to_le_bytes());
    x[2..4].copy_from_slice(&(n as u16 - 4).to_le_bytes());
    x[4..6].copy_from_slice(&(align as u16).to_le_bytes());
    x
}

fn store_bytes(out: &mut Out, e: &Entry, key: &str, data: &[u8]) -> Result<Old> {
    place(out, e, key, STORED, crc32fast::hash(data), data.len() as u64, data.len() as u64, |out| out.put(data))
}

/// Copies a file without holding it in memory. Its checksum is known at the end, so the header is corrected then.
fn store_file(out: &mut Out, e: &Entry, key: &str, path: &Path) -> Result<Old> {
    let from = File::open(path).at(path)?;
    let before = Stamp::of(&from).at(path)?;
    let mut crc = crc32fast::Hasher::new();
    let mut old = place(out, e, key, STORED, 0, before.len, before.len, |out| out.copy(&from, path, 0, before.len, |b| crc.update(b)))?;
    if Stamp::of(&from).at(path)? != before {
        return Err(changed(path));
    }
    old.crc = crc.finalize();
    out.flush()?;
    out.file.write_all_at(&old.crc.to_le_bytes(), old.start + 14).at(out.path)?;
    Ok(old)
}

fn changed(path: &Path) -> Error {
    Error::at(path, "the file changed while it was written into the APK; build again")
}

/// The directory, the signature between the entries and it, and the end record. Gives the digests of the full pieces.
fn finish(out: &mut Out, olds: &[Old], mut digests: Vec<Vec<u8>>, o: &Options) -> Result<Vec<Vec<u8>>> {
    let entries_end = out.pos;
    let mut cd = Vec::with_capacity(olds.len() * 100);
    for e in olds {
        Head { name: &e.name, method: e.method, crc: e.crc, packed: e.packed.into(), size: e.size.into() }.central(e.start, &mut cd);
    }
    let end_record = |at: u64| {
        if at >= u32::MAX as u64 || cd.len() >= u32::MAX as usize || at + cd.len() as u64 > u32::MAX as u64 {
            return Err(Error::at(out.path, NO_ZIP64));
        }
        Ok(classic_end_record(olds.len() as u16, cd.len() as u32, at as u32))
    };
    let unsigned_end = end_record(entries_end)?;
    let Some(signer) = o.signer else {
        out.put(&cd)?;
        out.put(&unsigned_end)?;
        out.flush()?;
        return Ok(vec![]);
    };
    let alg = signer.alg;
    digests.resize_with(entries_end.div_ceil(CHUNK) as usize, Vec::new);
    let starts: Vec<u64> = digests.iter().enumerate().filter(|(_, d)| d.is_empty()).map(|(i, _)| i as u64 * CHUNK).collect();
    let (file, path) = (out.file, out.path);
    // Reuse one 1 MiB buffer per worker thread instead of allocating per chunk.
    let new = if starts.is_empty() {
        vec![]
    } else {
        let workers = o.threads.clamp(1, starts.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<Mutex<Option<Vec<u8>>>> = (0..starts.len()).map(|_| Mutex::new(None)).collect();
        let failed: Mutex<Option<Error>> = Mutex::new(None);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    let mut buf = vec![0u8; CHUNK as usize];
                    loop {
                        if failed.lock().unwrap().is_some() { return; }
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= starts.len() { return; }
                        let at = starts[i];
                        let len = CHUNK.min(entries_end - at) as usize;
                        if let Err(e) = file.read_exact_at(&mut buf[..len], at).at(path) {
                            *failed.lock().unwrap() = Some(e);
                            return;
                        }
                        *slots[i].lock().unwrap() = Some(alg.chunk(&buf[..len]));
                    }
                });
            }
        });
        if let Some(e) = failed.into_inner().unwrap() { return Err(e); }
        slots.into_iter().map(|slot| slot.into_inner().unwrap().unwrap()).collect()
    };
    for (at, digest) in starts.into_iter().zip(new) { digests[(at / CHUNK) as usize] = digest; }
    let full = (entries_end / CHUNK) as usize;
    let keep = digests[..full].to_vec();
    digests.extend(alg.chunks(&cd));
    // For the digest, the end record points at the signing block, as if it were not there.
    digests.extend(alg.chunks(&unsigned_end));
    let block = signer.block(&alg.top(&digests))?;
    let cd_at = entries_end + block.len() as u64;
    let signed_end = end_record(cd_at)?;
    out.put(&block)?;
    out.put(&cd)?;
    out.put(&signed_end)?;
    out.flush()?;
    Ok(keep)
}

fn needs_packing(e: &Entry) -> bool {
    !e.stored && !matches!(&e.source, Source::Zip(a, i) if a.entries[*i].method == DEFLATED)
}

/// Packs entries on several threads in pieces, so that one large dex file does not keep one thread busy
/// while the others wait. Pieces end on a byte boundary, so together they are one valid deflate stream.
struct Packer<'a> {
    entries: &'a [Entry],
    level: u32,
    tasks: Vec<Task>,
    /// Entry to its tasks, their total size and the stamp of the file.
    of: HashMap<usize, (std::ops::Range<usize>, u64, Option<Stamp>)>,
    state: Mutex<PackState>,
    wake: Condvar,
}

struct Task {
    entry: usize,
    at: u64,
    len: usize,
    is_last: bool,
}

/// Packed bytes and the checksum of what went in.
type Piece = (Vec<u8>, crc32fast::Hasher);

struct PackState {
    next: usize,
    /// Size of the pieces that are packed or being packed and not written yet.
    waiting: usize,
    wanted: usize,
    stop: bool,
    done: Vec<Option<Result<Piece>>>,
}

struct Packed {
    parts: Vec<Vec<u8>>,
    crc: u32,
    size: u64,
}

impl<'a> Packer<'a> {
    fn new(entries: &'a [Entry], jobs: &[usize], level: u32) -> Result<Packer<'a>> {
        let (mut tasks, mut of) = (Vec::new(), HashMap::new());
        for &i in jobs {
            let (size, stamp) = match &entries[i].source {
                Source::Bytes(b) => (b.len() as u64, None),
                Source::File(p) => {
                    let s = File::open(p).and_then(|f| Stamp::of(&f)).at(p)?;
                    (s.len, Some(s))
                }
                Source::Zip(a, z) => (a.entries[*z].size, None),
            };
            check_apk_size(&entries[i].name, size)?;
            let first = tasks.len();
            // An entry of another zip file is read as a whole; there it was not worth packing, so it is rare.
            let piece = if level > 9 || matches!(entries[i].source, Source::Zip(..)) { size.max(1) } else { PIECE as u64 };
            let count = size.div_ceil(piece).max(1);
            tasks.extend((0..count).map(|n| Task { entry: i, at: n * piece, len: piece.min(size - n * piece) as usize, is_last: n + 1 == count }));
            of.insert(i, (first..tasks.len(), size, stamp));
        }
        let state = PackState { next: 0, waiting: 0, wanted: 0, stop: false, done: tasks.iter().map(|_| None).collect() };
        Ok(Packer { entries, level, tasks, of, state: Mutex::new(state), wake: Condvar::new() })
    }

    fn work(&self) {
        let mut deflate = flate2::Compress::new(flate2::Compression::new(self.level.min(9)), false);
        loop {
            let i = {
                let mut s = self.state.lock().unwrap();
                loop {
                    if s.stop || s.next == self.tasks.len() {
                        return;
                    }
                    // What the writer waits for is always packed, however much is waiting already.
                    if s.waiting < WINDOW || self.tasks[s.next].entry <= s.wanted {
                        break;
                    }
                    s = self.wake.wait(s).unwrap();
                }
                s.next += 1;
                s.waiting += self.tasks[s.next - 1].len;
                s.next - 1
            };
            let r = self.pack(&self.tasks[i], &mut deflate);
            self.state.lock().unwrap().done[i] = Some(r);
            self.wake.notify_all();
        }
    }

    fn pack(&self, t: &Task, deflate: &mut flate2::Compress) -> Result<Piece> {
        let read;
        let data: &[u8] = match &self.entries[t.entry].source {
            Source::Bytes(b) => &b[t.at as usize..t.at as usize + t.len],
            Source::File(p) => {
                let mut b = vec![0; t.len];
                File::open(p).and_then(|f| f.read_exact_at(&mut b, t.at)).at(p)?;
                read = b;
                &read
            }
            s => {
                read = s.read()?;
                &read
            }
        };
        let mut crc = crc32fast::Hasher::new();
        crc.update(data);
        if self.level > 9 {
            let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(self.level as i32).map_err(|_| Error::new("no such level"))?);
            let mut out = vec![0; c.deflate_compress_bound(data.len())];
            let n = c.deflate_compress(data, &mut out).map_err(|e| Error::new(format!("cannot compress: {e}")))?;
            out.truncate(n);
            out.shrink_to_fit();
            return Ok((out, crc));
        }
        deflate.reset();
        let mut out = Vec::with_capacity(data.len() / 2 + 64);
        let flush = if t.is_last { flate2::FlushCompress::Finish } else { flate2::FlushCompress::Sync };
        loop {
            let used = deflate.total_in() as usize;
            let status = deflate.compress_vec(&data[used..], &mut out, flush).map_err(|e| Error::new(format!("cannot compress: {e}")))?;
            let all_in = deflate.total_in() as usize == data.len();
            // A sync flush is complete when it leaves room in the output.
            if status == flate2::Status::StreamEnd || (!t.is_last && all_in && out.len() < out.capacity()) {
                return Ok((out, crc));
            }
            out.reserve(out.capacity().max(4096));
        }
    }

    /// Waits for all pieces of an entry.
    fn take(&self, entry: usize) -> Result<Packed> {
        let (range, size, stamp) = &self.of[&entry];
        let mut s = self.state.lock().unwrap();
        s.wanted = entry;
        self.wake.notify_all();
        let mut p = Packed { parts: Vec::with_capacity(range.len()), crc: 0, size: *size };
        let mut crc = crc32fast::Hasher::new();
        for i in range.clone() {
            while s.done[i].is_none() {
                s = self.wake.wait(s).unwrap();
            }
            let (data, c) = s.done[i].take().unwrap()?;
            s.waiting -= self.tasks[i].len;
            crc.combine(&c);
            p.parts.push(data);
        }
        drop(s);
        self.wake.notify_all();
        p.crc = crc.finalize();
        if let (Source::File(path), Some(before)) = (&self.entries[entry].source, stamp) {
            if &File::open(path).and_then(|f| Stamp::of(&f)).at(path)? != before {
                return Err(changed(path));
            }
        }
        Ok(p)
    }
}

struct StopOnDrop<'a, 'b>(&'a Packer<'b>);

impl Drop for StopOnDrop<'_, '_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.state.lock() {
            s.stop = true;
        }
        self.0.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_code_requires_the_linked_root_integer_and_expected_base() {
        // ResXMLTree, resource map, start element, one integer attribute.
        let mut xml = vec![
            3,0,8,0,76,0,0,0,
            128,1,8,0,12,0,0,0,27,2,1,1,
            2,1,16,0,56,0,0,0,1,0,0,0,255,255,255,255,
            255,255,255,255,3,0,0,0,20,0,20,0,1,0,0,0,0,0,0,0,
            2,0,0,0,0,0,0,0,255,255,255,255,8,0,0,16,7,0,0,0,
        ];
        for n in 0..xml.len() {
            assert!(split_version_code(&mut xml[..n], 7, 9).is_err());
        }
        for i in [4, 12, 16, 24, 44, 46, 48, 60, 64, 71] {
            let mut bad = xml.clone();
            bad[i] ^= 1;
            assert!(split_version_code(&mut bad, 7, 9).is_err(), "byte {i}");
        }
        assert!(split_version_code(&mut xml, 8, 9).is_err());
        let mut expected = xml.clone();
        expected[72..].copy_from_slice(&202612034_i32.to_le_bytes());
        split_version_code(&mut xml, 7, 202612034).unwrap();
        assert_eq!(xml, expected);
    }

    #[test]
    fn split_apks_align_sign_and_reuse_state_deterministically() {
        let dir = std::env::temp_dir().join(format!("tandoor-apk-splits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ks = dir.join("debug.keystore");
        let signer = crate::sign::debug_signer(&ks).unwrap();
        let jar = dir.join("library.jar");
        let marker = "META-INF/androidx.sample.version";
        std::fs::write(&jar, crate::zip::stored(&[(marker.into(), b"1.0.0".to_vec())]).unwrap()).unwrap();
        let source = Source::Zip(Arc::new(Archive::open(&jar).unwrap()), 0);
        let common = vec![
            Entry { name: marker.into(), source, stored: false },
            Entry { name: "AndroidManifest.xml".into(), source: Source::Bytes(b"<manifest/>".to_vec()), stored: false },
            Entry { name: "resources.arsc".into(), source: Source::Bytes(b"arsc-data".to_vec()), stored: true },
            Entry { name: "classes.dex".into(), source: Source::Bytes(b"dex-payload".repeat(200)), stored: false },
        ];
        let natives = vec![
            Entry { name: "lib/arm64-v8a/libdemo.so".into(), source: Source::Bytes(b"arm64".repeat(64)), stored: true },
            Entry { name: "lib/x86_64/libdemo.so".into(), source: Source::Bytes(b"x86_64".repeat(64)), stored: true },
        ];
        let build_one = |out: &Path, state: Option<&Path>, extra: Vec<Entry>| {
            let mut entries = common.clone();
            entries.extend(extra);
            write_with_version_deflate(out, entries, &Options { signer: Some(&signer), min_sdk: 24, level: DEBUG_LEVEL, threads: 2, state }, true).unwrap()
        };

        let arm_apk = dir.join("app-arm64-v8a-debug.apk");
        let arm_state = dir.join("apk-state-arm64-v8a");
        let univ_apk = dir.join("app-universal-debug.apk");
        let univ_state = dir.join("apk-state-universal");
        build_one(&arm_apk, Some(&arm_state), crate::native::filter_abi(&natives, "arm64-v8a"));
        build_one(&univ_apk, Some(&univ_state), natives.clone());

        let check_apk = |path: &Path, expected_libs: &[&str]| {
            let z = Archive::open(path).unwrap();
            let libs: Vec<&str> = z.entries.iter().filter(|e| e.name.starts_with("lib/")).map(|e| e.name.as_str()).collect();
            assert_eq!(libs, expected_libs);
            assert_eq!(z.entries.iter().find(|e| e.name == marker).unwrap().method, DEFLATED);
            for e in &z.entries {
                if e.name.starts_with("lib/") && e.name.ends_with(".so") {
                    assert_eq!(z.data_offset(e).unwrap() % 16384, 0, "{} not 16KB aligned", e.name);
                }
            }
        };
        check_apk(&arm_apk, &["lib/arm64-v8a/libdemo.so"]);
        check_apk(&univ_apk, &["lib/arm64-v8a/libdemo.so", "lib/x86_64/libdemo.so"]);

        // Clean write without state matches incremental write with state byte-for-byte.
        let clean_arm = dir.join("clean-arm64-v8a.apk");
        build_one(&clean_arm, None, crate::native::filter_abi(&natives, "arm64-v8a"));
        assert_eq!(std::fs::read(&arm_apk).unwrap(), std::fs::read(&clean_arm).unwrap());

        // Changing the policy must invalidate even an otherwise identical
        // entry in the previous signed APK, in both directions.
        // A newly created jar can be too recent for a reusable stamp.
        // Exercise the stable-stamp key independently of filesystem timing.
        let marker_key = |level, force| key(&common[0], level, i128::MAX, force).unwrap();
        assert_ne!(marker_key(DEBUG_LEVEL, false), marker_key(DEBUG_LEVEL, true));
        assert_eq!(marker_key(RELEASE_LEVEL, false), marker_key(RELEASE_LEVEL, true));
        let mut legacy = common.clone();
        legacy.extend(crate::native::filter_abi(&natives, "arm64-v8a"));
        let options = Options { signer: Some(&signer), min_sdk: 24, level: DEBUG_LEVEL, threads: 2, state: Some(&arm_state) };
        write(&arm_apk, legacy.clone(), &options).unwrap();
        let z = Archive::open(&arm_apk).unwrap();
        assert_eq!(z.entries.iter().find(|e| e.name == marker).unwrap().method, STORED);
        let clean_legacy = dir.join("legacy.apk");
        write(&clean_legacy, legacy, &Options { state: None, ..options }).unwrap();
        assert_eq!(std::fs::read(&arm_apk).unwrap(), std::fs::read(&clean_legacy).unwrap());
        build_one(&arm_apk, Some(&arm_state), crate::native::filter_abi(&natives, "arm64-v8a"));
        assert_eq!(std::fs::read(&arm_apk).unwrap(), std::fs::read(&clean_arm).unwrap());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
