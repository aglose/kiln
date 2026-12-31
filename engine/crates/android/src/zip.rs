//! Reading zip files (jars, AARs, the linked resources) by their central directory, including single-disk ZIP64.
//! Entries can be read unpacked, or as the raw packed bytes so that they can be copied without packing them again.

use crate::error::{At, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const STORED: u16 = 0;
pub const DEFLATED: u16 = 8;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    /// Size in the file.
    pub packed: u64,
    /// Size of the content.
    pub size: u64,
    header: u64,
    /// The upper half of the external attributes: the unix mode, 0 when the writer did not record it.
    pub mode: u16,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// What tells one state of a file from another without reading it. The inode and the change time are part of it
/// because a copy can restore the modification time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub len: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub ino: u64,
}

impl Stamp {
    pub fn of(file: &File) -> std::io::Result<Stamp> {
        let m = file.metadata()?;
        let ns = |s: i64, n: i64| s as i128 * 1_000_000_000 + n as i128;
        Ok(Stamp { len: m.len(), mtime_ns: ns(m.mtime(), m.mtime_nsec()), ctime_ns: ns(m.ctime(), m.ctime_nsec()), ino: m.ino() })
    }
}

#[derive(Debug)]
pub struct Archive {
    pub path: PathBuf,
    pub(crate) file: File,
    pub(crate) stamp: Stamp,
    /// In the order of the central directory.
    pub entries: Vec<Entry>,
    /// The bytes of the central directory start here; entry data ends before it.
    pub(crate) directory: u64,
    index: HashMap<String, usize>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

const LIMIT: u64 = u32::MAX as u64;

/// Returns the entry count, length and offset. Some writers use ZIP64 before
/// reaching a limit, others write exactly 65535 entries without a locator.
fn directory(file: &File, path: &Path, end: u64, tail: &[u8]) -> Result<(u64, u64, u64)> {
    let bad = |what: &str| Error::at(path, format!("not a usable zip file: {what}"));
    let disk = u16_at(tail, 4);
    let start_disk = u16_at(tail, 6);
    let here = u16_at(tail, 8);
    let count = u16_at(tail, 10);
    let len = u32_at(tail, 12) as u64;
    let offset = u32_at(tail, 16) as u64;
    let mut locator = [0; 20];
    if end >= 20 && (offset + len != end || offset == LIMIT || len == LIMIT) {
        file.read_exact_at(&mut locator, end - 20).at(path)?;
    }
    if u32_at(&locator, 0) != 0x0706_4b50 {
        if disk != 0 || start_disk != 0 || here != count {
            return Err(bad("it is split over several disks"));
        }
        if len == LIMIT || offset == LIMIT {
            return Err(bad("missing ZIP64 locator"));
        }
        if offset + len > end {
            return Err(bad("the directory lies outside the file"));
        }
        return Ok((count as u64, len, offset));
    }

    let at = u64_at(&locator, 8);
    if at > end - 20 || end - 20 - at < 56 {
        return Err(bad("invalid ZIP64 end record offset"));
    }
    let mut z = [0; 56];
    file.read_exact_at(&mut z, at).at(path)?;
    if u32_at(&z, 0) != 0x0606_4b50 || u64_at(&z, 4) != end - 20 - at - 12 {
        return Err(bad("invalid ZIP64 end record"));
    }
    let (n, size, cd) = (u64_at(&z, 32), u64_at(&z, 40), u64_at(&z, 48));
    if u32_at(&locator, 4) != 0 || u32_at(&locator, 16) != 1
        || u32_at(&z, 16) != 0 || u32_at(&z, 20) != 0 || u64_at(&z, 24) != n
        || !matches!(disk, 0 | u16::MAX) || !matches!(start_disk, 0 | u16::MAX)
    {
        return Err(bad("it is split over several disks"));
    }
    if (here != u16::MAX && here as u64 != n) || (count != u16::MAX && count as u64 != n)
        || (len != LIMIT && len != size) || (offset != LIMIT && offset != cd)
    {
        return Err(bad("the ZIP64 and ordinary end records disagree"));
    }
    if cd > at || size != at - cd {
        return Err(bad("invalid ZIP64 directory bounds"));
    }
    Ok((n, size, cd))
}

/// PKWARE APPNOTE 4.5.3: only the saturated fields occur, in this order.
fn zip64_entry(entry: &mut Entry, disk: u16, mut extra: &[u8]) -> Option<()> {
    while extra.len() >= 4 {
        let tag = u16_at(extra, 0);
        let len = u16_at(extra, 2) as usize;
        let mut field = extra.get(4..4 + len)?;
        extra = &extra[4 + len..];
        if tag != 1 {
            continue;
        }
        for value in [&mut entry.size, &mut entry.packed, &mut entry.header] {
            if *value == LIMIT {
                let (bytes, rest) = field.split_first_chunk::<8>()?;
                *value = u64::from_le_bytes(*bytes);
                field = rest;
            }
        }
        if disk == u16::MAX {
            let (bytes, rest) = field.split_first_chunk::<4>()?;
            if u32::from_le_bytes(*bytes) != 0 {
                return None;
            }
            field = rest;
        }
        return field.is_empty().then_some(());
    }
    None
}

/// The parts of dependency JAR directories needed for Java resources and
/// native libraries. Never retain handles, file contents, paths or merge decisions.
#[derive(Default)]
pub struct ResourceDirectories(Mutex<Directories>);

type DirectoryKey = ([u8; 32], u64, u64);

#[derive(Default)]
struct Directories {
    rows: HashMap<DirectoryKey, Arc<[Entry]>>,
    bytes: usize,
}

impl Directories {
    fn insert(&mut self, key: DirectoryKey, entries: &[Entry]) {
        // Bound both the map and the retained rows (including their names).
        const BUDGET: usize = 4 << 20;
        let size = std::mem::size_of_val(entries) + entries.iter().map(|e| e.name.len()).sum::<usize>();
        if size > BUDGET || self.rows.contains_key(&key) { return; }
        if self.rows.len() == 2048 || self.bytes + size > BUDGET {
            self.rows.clear();
            self.bytes = 0;
        }
        self.rows.insert(key, entries.into());
        self.bytes += size;
    }
}

impl Archive {
    pub fn open(path: &Path) -> Result<Archive> {
        Self::open_for(path, None)
    }

    pub(crate) fn open_for(path: &Path, resources: Option<&ResourceDirectories>) -> Result<Archive> {
        let mut file = File::open(path).at(path)?;
        let stamp = Stamp::of(&file).at(path)?;
        let len = stamp.len;
        let bad = |what: &str| Error::at(path, format!("not a usable zip file: {what}"));
        if len < 22 {
            return Err(bad("it is too short"));
        }
        // The end record is the last thing in the file, followed by a comment of at most 65535 bytes.
        // Nearly every file has no comment, so the last 22 bytes are tried first.
        let mut tail = vec![0; 22];
        file.read_exact_at(&mut tail, len - 22).at(path)?;
        if u32_at(&tail, 0) != 0x0605_4b50 || u16_at(&tail, 20) != 0 {
            let n = len.min(22 + 65535) as usize;
            tail = vec![0; n];
            file.read_exact_at(&mut tail, len - n as u64).at(path)?;
            let at = (0..=n - 22)
                .rev()
                .find(|&i| u32_at(&tail, i) == 0x0605_4b50 && i + 22 + u16_at(&tail, i + 20) as usize == n)
                .ok_or_else(|| bad("no end record found"))?;
            tail.drain(..at);
        }
        let end = len - tail.len() as u64;
        let (count, cd_len, cd) = directory(&file, path, end, &tail)?;
        if count > cd_len / 46 {
            return Err(bad("impossible directory entry count"));
        }
        file.seek(SeekFrom::Start(cd)).at(path)?;
        let (entries, index) = if let Some(cache) = resources.filter(|_| cd_len <= 2 << 20) {
            // Recheck the end records above every time. The validated rows
            // depend only on these bytes, the expected count and the offset
            // bounding the local records. Parse the very bytes we hashed.
            let mut bytes = vec![0; cd_len as usize];
            file.read_exact(&mut bytes).at(path)?;
            let key = (Sha256::digest(&bytes).into(), count, cd);
            let old = cache.0.lock().unwrap().rows.get(&key).cloned();
            let entries = match old {
                Some(rows) => rows.to_vec(),
                None => {
                    let (all, _) = Self::parse(path, bytes.as_slice(), count, cd_len, cd)?;
                    // Only filter after validating every record, including
                    // duplicate class names. Neither merger takes classes.
                    let entries: Vec<_> = all.into_iter().filter(|e| !e.is_dir()
                        && !e.name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("class"))).collect();
                    cache.0.lock().unwrap().insert(key, &entries);
                    entries
                }
            };
            let index = entries.iter().enumerate().map(|(i, e)| (e.name.clone(), i)).collect();
            (entries, index)
        } else {
            // Keep streaming large directories even when a cache is available.
            let reader = BufReader::with_capacity(cd_len.min(64 << 10) as usize, &file);
            Self::parse(path, reader, count, cd_len, cd)?
        };
        Ok(Archive { path: path.into(), file, stamp, entries, directory: cd, index })
    }

    fn parse(path: &Path, reader: impl Read, count: u64, cd_len: u64, cd: u64) -> Result<(Vec<Entry>, HashMap<String, usize>)> {
        let bad = |what: &str| Error::at(path, format!("not a usable zip file: {what}"));
        let mut dir = reader.take(cd_len);
        let capacity = count.min(65535) as usize;
        let mut entries = Vec::with_capacity(capacity);
        let mut index = HashMap::with_capacity(capacity);
        let mut fields = Vec::new();
        for _ in 0..count {
            let mut header = [0; 46];
            let e = &mut header;
            if dir.read_exact(e).is_err() || u32_at(e, 0) != 0x0201_4b50 {
                return Err(bad("the directory is damaged"));
            }
            let (n, extra, comment) = (u16_at(e, 28) as usize, u16_at(e, 30) as usize, u16_at(e, 32) as usize);
            fields.resize(n + extra + comment, 0);
            dir.read_exact(&mut fields).map_err(|_| bad("the directory is damaged"))?;
            let name = std::str::from_utf8(&fields[..n])
                .map_err(|_| Error::at(path, format!("the entry name {:?} is not UTF-8", String::from_utf8_lossy(&fields[..n]))))?
                .to_string();
            let method = u16_at(e, 10);
            if u16_at(e, 8) & 1 != 0 {
                return Err(Error::at(path, format!("the entry {name} is encrypted")));
            }
            if method != STORED && method != DEFLATED {
                return Err(Error::at(path, format!("the entry {name} uses the compression method {method}; only stored and deflated are supported")));
            }
            let mut entry = Entry {
                method,
                crc: u32_at(e, 16),
                packed: u32_at(e, 20) as u64,
                size: u32_at(e, 24) as u64,
                header: u32_at(e, 42) as u64,
                mode: (u32_at(e, 38) >> 16) as u16,
                name,
            };
            let disk = u16_at(e, 34);
            if disk != 0 && disk != u16::MAX {
                return Err(bad("it is split over several disks"));
            }
            if entry.packed == LIMIT || entry.size == LIMIT || entry.header == LIMIT || disk == u16::MAX {
                zip64_entry(&mut entry, disk, &fields[n..n + extra])
                    .ok_or_else(|| bad(&format!("invalid ZIP64 information for {}", entry.name)))?;
            }
            if entry.header > cd || cd - entry.header < 30 || entry.packed > cd - entry.header - 30
                || (method == STORED && entry.packed != entry.size)
            {
                return Err(bad(&format!("the entry {} has impossible sizes", entry.name)));
            }
            // Some published jars hold a file twice. The same content is harmless; different content hides something.
            if let Some(&old) = index.get(&entry.name) {
                let old: &Entry = &entries[old];
                if !entry.is_dir() && (old.crc, old.size) != (entry.crc, entry.size) {
                    return Err(Error::at(path, format!("the entry {} exists twice with different content", entry.name)));
                }
                continue;
            }
            index.insert(entry.name.clone(), entries.len());
            entries.push(entry);
        }
        if dir.limit() != 0 {
            // The optional central directory signature may follow the entries.
            let mut signature = [0; 6];
            if dir.read_exact(&mut signature).is_err() || u32_at(&signature, 0) != 0x0505_4b50
                || dir.limit() != u16_at(&signature, 4) as u64
            {
                return Err(bad("the directory length and entry count disagree"));
            }
        }
        Ok((entries, index))
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.index.get(name).map(|&i| &self.entries[i])
    }

    /// Where the packed bytes of an entry start.
    pub(crate) fn data_offset(&self, e: &Entry) -> Result<u64> {
        let mut h = [0; 30];
        self.file.read_exact_at(&mut h, e.header).at(&self.path)?;
        let start = e.header + 30 + u16_at(&h, 26) as u64 + u16_at(&h, 28) as u64;
        if u32_at(&h, 0) != 0x0403_4b50 || start > self.directory || e.packed > self.directory - start {
            return Err(Error::at(&self.path, format!("the entry {} is damaged", e.name)));
        }
        Ok(start)
    }

    pub fn read_raw(&self, e: &Entry) -> Result<Vec<u8>> {
        let start = self.data_offset(e)?;
        let len = usize::try_from(e.packed).map_err(|_| self.damaged(e))?;
        let mut raw = Vec::new();
        raw.try_reserve_exact(len).at(&self.path)?;
        raw.resize(len, 0);
        self.file.read_exact_at(&mut raw, start).at(&self.path)?;
        Ok(raw)
    }

    /// The content, with its size and checksum verified.
    pub fn read(&self, e: &Entry) -> Result<Vec<u8>> {
        let raw = self.read_raw(e)?;
        let data = if e.method == STORED { raw } else { inflate(&raw, e.size).ok_or_else(|| self.damaged(e))? };
        if data.len() as u64 != e.size || crc32fast::hash(&data) != e.crc {
            return Err(self.damaged(e));
        }
        Ok(data)
    }

    pub fn read_name(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.find(name).map(|e| self.read(e)).transpose()
    }

    fn damaged(&self, e: &Entry) -> Error {
        Error::at(&self.path, format!("the content of the entry {} is damaged", e.name))
    }
}

/// Grow with the data, not an unchecked 64-bit size. Leave room for
/// the end marker even if the output fills the last buffer exactly.
fn inflate(raw: &[u8], size: u64) -> Option<Vec<u8>> {
    let size = usize::try_from(size).ok()?;
    let limit = size.checked_add(1)?;
    let mut out = Vec::new();
    let mut d = flate2::Decompress::new(false);
    loop {
        let before = (d.total_in(), out.len());
        let room = (limit - out.len()).min(1 << 20);
        out.try_reserve(room).ok()?;
        let status = d.decompress_vec(&raw[before.0 as usize..], &mut out, flate2::FlushDecompress::None).ok()?;
        if status == flate2::Status::StreamEnd {
            return (out.len() == size).then_some(out);
        }
        if out.len() > size || before == (d.total_in(), out.len()) {
            return None;
        }
    }
}

/// The fields of an entry as both headers need them. The time is fixed, so equal input gives equal files.
pub(crate) struct Head<'a> {
    pub name: &'a str,
    pub method: u16,
    pub crc: u32,
    pub packed: u64,
    pub size: u64,
}

/// 1 January 1981, 01:01:02: the time that Android's own tools write into packages.
const TIME: [u8; 4] = [0x21, 0x08, 0x21, 0x02];

impl Head<'_> {
    fn common(&self, out: &mut Vec<u8>, extra: usize, zip64: bool, local: bool) {
        let version: u16 = if zip64 { 45 } else if self.method == STORED { 10 } else { 20 };
        let flags: u16 = if self.name.is_ascii() { 0 } else { 0x800 };
        for v in [version, flags, self.method] {
            out.extend(v.to_le_bytes());
        }
        out.extend(TIME);
        out.extend(self.crc.to_le_bytes());
        for value in [self.packed, self.size] {
            let field = if local && zip64 { u32::MAX } else { value.min(LIMIT) as u32 };
            out.extend(field.to_le_bytes());
        }
        out.extend((self.name.len() as u16).to_le_bytes());
        out.extend((extra as u16).to_le_bytes());
    }

    pub fn local(&self, extra: &[u8]) -> Vec<u8> {
        // In a local ZIP64 header both sizes are mandatory, even if only one is large.
        let wide = self.size >= LIMIT || self.packed >= LIMIT;
        let len = extra.len() + if wide { 20 } else { 0 };
        let mut h = Vec::with_capacity(30 + self.name.len() + len);
        h.extend(0x0403_4b50u32.to_le_bytes());
        self.common(&mut h, len, wide, true);
        h.extend(self.name.as_bytes());
        if wide {
            h.extend([1, 0, 16, 0]);
            h.extend(self.size.to_le_bytes());
            h.extend(self.packed.to_le_bytes());
        }
        h.extend(extra);
        h
    }

    pub fn central(&self, offset: u64, out: &mut Vec<u8>) {
        let values = [self.size, self.packed, offset].into_iter().filter(|&v| v >= LIMIT);
        let bytes = 8 * values.clone().count();
        out.extend(0x0201_4b50u32.to_le_bytes());
        out.extend([if bytes == 0 { 0 } else { 45 }, 0]); // made by
        self.common(out, if bytes == 0 { 0 } else { bytes + 4 }, bytes != 0, false);
        out.extend([0; 10]); // comment, disk, attributes
        out.extend((offset.min(LIMIT) as u32).to_le_bytes());
        out.extend(self.name.as_bytes());
        if bytes != 0 {
            out.extend([1, 0, bytes as u8, 0]);
            for value in values {
                out.extend(value.to_le_bytes());
            }
        }
    }
}

/// Keep the classic end record last, saturating only fields that need ZIP64.
pub(crate) fn end_record(count: usize, cd_len: usize, cd_offset: u64) -> Vec<u8> {
    let count = count as u64;
    let cd_len = cd_len as u64;
    let mut out = Vec::new();
    if count >= u16::MAX as u64 || cd_len >= LIMIT || cd_offset >= LIMIT {
        out.extend(0x0606_4b50u32.to_le_bytes());
        out.extend(44u64.to_le_bytes());
        out.extend([45, 0, 45, 0]);
        out.extend([0; 8]); // single disk
        for value in [count, count, cd_len, cd_offset] {
            out.extend(value.to_le_bytes());
        }
        out.extend(0x0706_4b50u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend((cd_offset + cd_len).to_le_bytes());
        out.extend(1u32.to_le_bytes());
    }
    out.extend(classic_end_record(count.min(u16::MAX as u64) as u16, cd_len.min(LIMIT) as u32, cd_offset.min(LIMIT) as u32));
    out
}

pub(crate) fn classic_end_record(count: u16, cd_len: u32, cd_offset: u32) -> [u8; 22] {
    let mut e = [0; 22];
    e[..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    e[8..10].copy_from_slice(&count.to_le_bytes());
    e[10..12].copy_from_slice(&count.to_le_bytes());
    e[12..16].copy_from_slice(&cd_len.to_le_bytes());
    e[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    e
}

/// A jar with uncompressed entries, in memory: for the R classes, which only the next build steps read.
pub fn stored(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        if name.len() > u16::MAX as usize {
            return Err(Error::new("jar entry name exceeds 65535 bytes"));
        }
        let head = Head { name, method: STORED, crc: crc32fast::hash(data), packed: data.len() as u64, size: data.len() as u64 };
        head.central(out.len() as u64, &mut cd);
        out.extend(head.local(&[]));
        out.extend(data);
    }
    let at = out.len() as u64;
    out.extend(&cd);
    out.extend(end_record(entries.len(), cd.len(), at));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_cache_bounds_row_storage_and_empty_directories() {
        let mut dirs = Directories::default();
        let entry = Entry { name: "x".repeat(1024), method: STORED, crc: 0, packed: 0, size: 0, header: 0, mode: 0 };
        dirs.insert(([0; 32], 0, 0), &vec![entry.clone(); 4096]);
        assert!(dirs.rows.is_empty());
        for n in 0..=2048 {
            dirs.insert(([0; 32], n, 0), &[]);
        }
        assert_eq!(dirs.rows.len(), 1);
        let many = vec![entry; 2048];
        for n in 0..2 {
            dirs.insert(([1; 32], n, 0), &many);
        }
        assert_eq!(dirs.rows.len(), 1);
        assert!(dirs.bytes <= 4 << 20);
    }

    #[test]
    fn zip64_end_fields_saturate_independently() {
        assert_eq!(end_record(65534, 46, LIMIT - 1).len(), 22);
        for (count, len, at) in [(65535, 46, 1), (65536, 46, 1), (1, LIMIT as usize, 1), (1, 46, LIMIT), (1, 46, LIMIT + 3)] {
            let b = end_record(count, len, at);
            assert_eq!(b.len(), 98);
            assert_eq!(u32_at(&b, 0), 0x0606_4b50);
            assert_eq!(u64_at(&b, 4), 44);
            assert_eq!((u64_at(&b, 24), u64_at(&b, 32)), (count as u64, count as u64));
            assert_eq!((u64_at(&b, 40), u64_at(&b, 48)), (len as u64, at));
            assert_eq!(u32_at(&b, 56), 0x0706_4b50);
            assert_eq!(u64_at(&b, 64), at + len as u64);
            assert_eq!(u32_at(&b, 76), 0x0605_4b50);
            assert_eq!(u16_at(&b, 86) as usize, count.min(65535));
            assert_eq!(u32_at(&b, 88) as u64, (len as u64).min(LIMIT));
            assert_eq!(u32_at(&b, 92) as u64, at.min(LIMIT));
        }
    }

    #[test]
    fn zip64_headers_use_both_local_sizes_and_only_the_required_central_fields() {
        for (size, packed, offset, fields) in [
            (LIMIT - 1, 7, LIMIT - 1, vec![]),
            (LIMIT, 7, 0, vec![LIMIT]),
            (7, LIMIT, 0, vec![LIMIT]),
            (7, 7, LIMIT + 1, vec![LIMIT + 1]),
            (LIMIT, 7, LIMIT + 2, vec![LIMIT, LIMIT + 2]),
            (LIMIT, LIMIT + 1, LIMIT + 2, vec![LIMIT, LIMIT + 1, LIMIT + 2]),
        ] {
            let h = Head { name: "x", method: DEFLATED, crc: 0, size, packed };
            let local = h.local(&[]);
            if size >= LIMIT || packed >= LIMIT {
                assert_eq!(u16_at(&local, 4), 45);
                assert_eq!(&local[18..26], &[255; 8]);
                assert_eq!(&local[31..35], &[1, 0, 16, 0]);
                assert_eq!((u64_at(&local, 35), u64_at(&local, 43)), (size, packed));
            } else {
                assert_eq!(local.len(), 31);
            }
            let mut cd = Vec::new();
            h.central(offset, &mut cd);
            assert_eq!(u32_at(&cd, 20) as u64, packed.min(LIMIT));
            assert_eq!(u32_at(&cd, 24) as u64, size.min(LIMIT));
            assert_eq!(u32_at(&cd, 42) as u64, offset.min(LIMIT));
            if fields.is_empty() {
                assert_eq!(cd.len(), 47);
            } else {
                assert_eq!(u16_at(&cd, 6), 45);
                assert_eq!(u16_at(&cd, 30) as usize, 4 + fields.len() * 8);
                assert_eq!(&cd[47..51], &[1, 0, fields.len() as u8 * 8, 0]);
                assert_eq!(cd[51..], fields.into_iter().flat_map(u64::to_le_bytes).collect::<Vec<_>>());
            }
        }
    }
}
