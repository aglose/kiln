//! AAPT2 puts the binary manifest first and aligns only resources.arsc.
//! Accept just that classic ZIP layout. Keep the compressed bytes, entry
//! order and headers of every resource, moving the directory and its offsets.
use super::{classic_end_record, u16_at, u32_at, Archive, STORED};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

fn read(file: &File, at: u64, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, at).ok()?;
    Some(bytes)
}

fn manifest(z: &Archive) -> Option<(Vec<u8>, Vec<u8>)> {
    let e = z.entries.first()?;
    let end = z.data_offset(e).ok()? + e.packed;
    if e.name != "AndroidManifest.xml" || e.header != 0 || end > 16 << 20 {
        return None;
    }
    let local = read(&z.file, 0, end as usize)?;
    let central = read(&z.file, z.directory, 46 + e.name.len())?;
    Some((local, central))
}

fn copy(file: &mut File, start: u64, len: u64, out: &mut File) -> Option<()> {
    file.seek(SeekFrom::Start(start)).ok()?;
    (std::io::copy(&mut file.take(len), out).ok()? == len).then_some(())
}

/// Verify the original manifest using the same standalone link before
/// accepting its replacement. A different ZIP writer is a cache miss.
pub(crate) fn replace_manifest(path: &Path, before: &Path, after: &Path, out: &mut File) -> Option<()> {
    let mut z = Archive::open(path).ok()?;
    let (old, header) = manifest(&z)?;
    if (old, header) != manifest(&Archive::open(before).ok()?)? {
        return None;
    }
    let (new, new_header) = manifest(&Archive::open(after).ok()?)?;
    let table = z.entries.last()?;
    let count = u16::try_from(z.entries.len()).ok()?;
    let len = z.stamp.len.checked_sub(z.directory + 22)?;
    if table.name != "resources.arsc" || table.method != STORED || table.packed % 4 != 0 || len > 16 << 20
        || z.stamp.len >= u32::MAX as u64 || count == u16::MAX {
        return None;
    }
    let mut cd = read(&z.file, z.directory, len as usize + 22)?;
    if cd[len as usize..] != classic_end_record(count, len as u32, z.directory as u32) {
        return None;
    }
    cd.truncate(len as usize);
    let first_end = z.entries.get(1)?.header;
    let mut pos = 0;
    let mut offset = 0;
    for (i, e) in z.entries.iter().enumerate() {
        let end = pos + 46 + e.name.len();
        let row = cd.get_mut(pos..end)?;
        if row[30..34] != [0; 4] || u32_at(row, 42) as u64 != offset || offset != e.header {
            return None;
        }
        if i == 0 {
            row.copy_from_slice(&new_header);
        } else {
            let moved = u32::try_from(offset.checked_sub(first_end)? + new.len() as u64).ok()?;
            row[42..46].copy_from_slice(&moved.to_le_bytes());
        }
        offset += 30 + e.name.len() as u64 + e.packed;
        pos = end;
    }
    let pad = (4 - offset % 4) % 4;
    if pos != cd.len() || offset + pad != z.directory {
        return None;
    }
    let mut local = read(&z.file, table.header, 30 + table.name.len() + pad as usize)?;
    if u16_at(&local, 28) as u64 != pad || !local[30 + table.name.len()..].iter().all(|&b| b == 0) {
        return None;
    }
    let start = table.header + local.len() as u64;
    let moved = start - pad - first_end + new.len() as u64;
    let padding = (4 - moved % 4) % 4;
    let directory = u32::try_from(moved + padding + table.packed).ok()?;
    if directory as u64 + len + 22 >= u32::MAX as u64 { return None; }
    local[28..30].copy_from_slice(&(padding as u16).to_le_bytes());
    local.resize(30 + table.name.len() + padding as usize, 0);
    out.write_all(&new).ok()?;
    copy(&mut z.file, first_end, table.header - first_end, out)?;
    out.write_all(&local).ok()?;
    copy(&mut z.file, start, table.packed, out)?;
    out.write_all(&cd).ok()?;
    out.write_all(&classic_end_record(count, len as u32, directory)).ok()?;
    Some(())
}
