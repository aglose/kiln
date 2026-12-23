//! Reading zip files (jars, AARs, the linked resources) by their central directory, and writing small stored ones.
//! Entries can be read unpacked, or as the raw packed bytes so that they can be copied without packing them again.

use crate::error::{At, Error, Result};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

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

impl Archive {
    pub fn open(path: &Path) -> Result<Archive> {
        let file = File::open(path).at(path)?;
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
        let (count, cd_len, cd) = (u16_at(&tail, 10) as usize, u32_at(&tail, 12) as u64, u32_at(&tail, 16) as u64);
        if count == 0xffff || cd_len == 0xffff_ffff || cd == 0xffff_ffff {
            return Err(Error::at(path, "zip64 files (over 65534 entries or 4 GB) are not supported"));
        }
        if u16_at(&tail, 4) != 0 || u16_at(&tail, 8) as usize != count {
            return Err(bad("it is split over several disks"));
        }
        if cd + cd_len > end {
            return Err(bad("the directory lies outside the file"));
        }
        let mut dir = vec![0; cd_len as usize];
        file.read_exact_at(&mut dir, cd).at(path)?;
        let mut entries = Vec::with_capacity(count);
        let mut index = HashMap::with_capacity(count);
        let mut at = 0;
        for _ in 0..count {
            if at + 46 > dir.len() || u32_at(&dir, at) != 0x0201_4b50 {
                return Err(bad("the directory is damaged"));
            }
            let e = &dir[at..];
            let (n, extra, comment) = (u16_at(e, 28) as usize, u16_at(e, 30) as usize, u16_at(e, 32) as usize);
            if 46 + n + extra + comment > e.len() {
                return Err(bad("the directory is damaged"));
            }
            let name = std::str::from_utf8(&e[46..46 + n])
                .map_err(|_| Error::at(path, format!("the entry name {:?} is not UTF-8", String::from_utf8_lossy(&e[46..46 + n]))))?
                .to_string();
            let method = u16_at(e, 10);
            if u16_at(e, 8) & 1 != 0 {
                return Err(Error::at(path, format!("the entry {name} is encrypted")));
            }
            if method != STORED && method != DEFLATED {
                return Err(Error::at(path, format!("the entry {name} uses the compression method {method}; only stored and deflated are supported")));
            }
            let entry = Entry {
                method,
                crc: u32_at(e, 16),
                packed: u32_at(e, 20) as u64,
                size: u32_at(e, 24) as u64,
                header: u32_at(e, 42) as u64,
                mode: (u32_at(e, 38) >> 16) as u16,
                name,
            };
            if entry.packed == 0xffff_ffff || entry.size == 0xffff_ffff || entry.header == 0xffff_ffff {
                return Err(Error::at(path, format!("the entry {} needs zip64, which is not supported", entry.name)));
            }
            if entry.header + 30 + entry.packed > cd || (method == STORED && entry.packed != entry.size) {
                return Err(bad(&format!("the entry {} has impossible sizes", entry.name)));
            }
            // Some published jars hold a file twice. The same content is harmless; different content hides something.
            if let Some(&old) = index.get(&entry.name) {
                let old: &Entry = &entries[old];
                if !entry.is_dir() && (old.crc, old.size) != (entry.crc, entry.size) {
                    return Err(Error::at(path, format!("the entry {} exists twice with different content", entry.name)));
                }
                at += 46 + n + extra + comment;
                continue;
            }
            index.insert(entry.name.clone(), entries.len());
            entries.push(entry);
            at += 46 + n + extra + comment;
        }
        Ok(Archive { path: path.into(), file, stamp, entries, directory: cd, index })
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.index.get(name).map(|&i| &self.entries[i])
    }

    /// Where the packed bytes of an entry start.
    pub(crate) fn data_offset(&self, e: &Entry) -> Result<u64> {
        let mut h = [0; 30];
        self.file.read_exact_at(&mut h, e.header).at(&self.path)?;
        let start = e.header + 30 + u16_at(&h, 26) as u64 + u16_at(&h, 28) as u64;
        if u32_at(&h, 0) != 0x0403_4b50 || start + e.packed > self.directory {
            return Err(Error::at(&self.path, format!("the entry {} is damaged", e.name)));
        }
        Ok(start)
    }

    pub fn read_raw(&self, e: &Entry) -> Result<Vec<u8>> {
        let mut raw = vec![0; e.packed as usize];
        self.file.read_exact_at(&mut raw, self.data_offset(e)?).at(&self.path)?;
        Ok(raw)
    }

    /// The content, with its size and checksum verified.
    pub fn read(&self, e: &Entry) -> Result<Vec<u8>> {
        let raw = self.read_raw(e)?;
        let data = if e.method == STORED { raw } else { inflate(&raw, e.size as usize).ok_or_else(|| self.damaged(e))? };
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

/// Unpacks raw deflate data that must give exactly `size` bytes. The buffer has one byte more than needed,
/// so data that would grow beyond the declared size is noticed and never written.
fn inflate(raw: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(size + 1);
    let mut d = flate2::Decompress::new(false);
    let status = d.decompress_vec(raw, &mut out, flate2::FlushDecompress::Finish).ok()?;
    (status == flate2::Status::StreamEnd && out.len() == size).then_some(out)
}

/// The fields of an entry as both headers need them. The time is fixed, so equal input gives equal files.
pub(crate) struct Head<'a> {
    pub name: &'a str,
    pub method: u16,
    pub crc: u32,
    pub packed: u32,
    pub size: u32,
}

/// 1 January 1981, 01:01:02: the time that Android's own tools write into packages.
const TIME: [u8; 4] = [0x21, 0x08, 0x21, 0x02];

impl Head<'_> {
    fn common(&self, out: &mut Vec<u8>, extra: usize) {
        let version: u16 = if self.method == STORED { 10 } else { 20 };
        let flags: u16 = if self.name.is_ascii() { 0 } else { 0x800 };
        for v in [version, flags, self.method] {
            out.extend(v.to_le_bytes());
        }
        out.extend(TIME);
        for v in [self.crc, self.packed, self.size] {
            out.extend(v.to_le_bytes());
        }
        out.extend((self.name.len() as u16).to_le_bytes());
        out.extend((extra as u16).to_le_bytes());
    }

    pub fn local(&self, extra: &[u8]) -> Vec<u8> {
        let mut h = Vec::with_capacity(30 + self.name.len() + extra.len());
        h.extend(0x0403_4b50u32.to_le_bytes());
        self.common(&mut h, extra.len());
        h.extend(self.name.as_bytes());
        h.extend(extra);
        h
    }

    pub fn central(&self, offset: u32, out: &mut Vec<u8>) {
        out.extend(0x0201_4b50u32.to_le_bytes());
        out.extend([0, 0]); // made by
        self.common(out, 0);
        out.extend([0; 10]); // comment, disk, attributes
        out.extend(offset.to_le_bytes());
        out.extend(self.name.as_bytes());
    }
}

pub(crate) fn end_record(count: u16, cd_len: u32, cd_offset: u32) -> [u8; 22] {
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
    let total: usize = entries.iter().map(|(n, d)| 76 + 2 * n.len() + d.len()).sum::<usize>() + 22;
    if total > u32::MAX as usize || entries.len() > 65534 {
        return Err(Error::new(format!("a jar with {} entries and {total} bytes needs zip64, which is not supported", entries.len())));
    }
    let mut out = Vec::with_capacity(total);
    let mut cd = Vec::new();
    for (name, data) in entries {
        let head = Head { name, method: STORED, crc: crc32fast::hash(data), packed: data.len() as u32, size: data.len() as u32 };
        head.central(out.len() as u32, &mut cd);
        out.extend(head.local(&[]));
        out.extend(data);
    }
    let at = out.len() as u32;
    out.extend(&cd);
    out.extend(end_record(entries.len() as u16, cd.len() as u32, at));
    Ok(out)
}
