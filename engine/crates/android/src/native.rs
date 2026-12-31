//! Native libraries: the `lib/<abi>/*.so` files of the app.

use crate::apk::{Entry, Source};
use crate::error::{Error, Result};
use crate::javares::{self, find, Found, Input, Merged, Scope};
use crate::packaging::{Action, Rules};
use std::collections::BTreeMap;
use std::os::unix::fs::FileExt;

pub struct Options<'a> {
    /// Keep only these ABIs (`abiFilters`); empty keeps all.
    pub abis: &'a [String],
    /// `useLegacyPackaging`: compressed in the APK and unpacked at installation. The manifest must then say
    /// `extractNativeLibs="true"`. Otherwise the files are stored, aligned to 16 KB and loaded out of the APK.
    pub compressed: bool,
    pub threads: usize,
}

/// Merges native libraries. A folder holds `<abi>/<file>` (the jni folder of an AAR, `src/main/jniLibs`);
/// of a jar the entries `lib/<abi>/<file>` count.
pub fn merge(inputs: &[Input], rules: &Rules, options: &Options) -> Result<Merged<Entry>> {
    let [found] = find([(inputs, &|rel, jar| keep(rel, jar, options.abis))], options.threads, None)?;
    merge_found(found, rules, options.compressed)
}

/// Both sets of inputs typically contain the same dependency jars. Keep
/// directory membership, scope, ordering and merge rules independent.
pub fn merge_with_java(
    inputs: &[Input], rules: &Rules, options: &Options,
    java: &[Input], java_rules: &Rules, no_compress: &[String],
) -> Result<(Merged<Entry>, Merged<Entry>)> {
    merge_with_directories(inputs, rules, options, java, java_rules, no_compress, None)
}

/// Reuse validated JAR directories across edits. Input order, rules, ABI
/// selection, warnings and merged contents are evaluated for every call.
pub fn merge_with_directories(
    inputs: &[Input], rules: &Rules, options: &Options,
    java: &[Input], java_rules: &Rules, no_compress: &[String],
    cache: Option<&crate::zip::ResourceDirectories>,
) -> Result<(Merged<Entry>, Merged<Entry>)> {
    let [libs, resources] = find([
        (inputs, &|rel, jar| keep(rel, jar, options.abis)),
        (java, &javares::keep),
    ], options.threads, cache)?;
    Ok((merge_found(libs, rules, options.compressed)?, javares::merge_found(resources, java_rules, no_compress)?))
}

fn keep(rel: &str, in_jar: bool, abis: &[String]) -> Option<String> {
    let rel = if in_jar { rel.strip_prefix("lib/")? } else { rel };
    let (abi, file) = rel.split_once('/')?;
    let wanted = file.to_ascii_lowercase().ends_with(".so") || file == "gdbserver" || file == "gdb.setup";
    let abi_wanted = abis.is_empty() || abis.iter().any(|a| a == abi);
    (wanted && abi_wanted && !file.contains('/')).then(|| format!("lib/{rel}"))
}

fn merge_found(found: Vec<Found>, rules: &Rules, compressed: bool) -> Result<Merged<Entry>> {
    let mut by_name: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    for f in found {
        by_name.entry(f.name.clone()).or_default().push(f);
    }
    let (mut entries, mut warnings, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for (name, mut list) in by_name {
        match rules.action(&name) {
            Action::Exclude => continue,
            Action::PickFirst => list.truncate(1),
            Action::Merge | Action::Single => {}
        }
        // The same file from two places, as libraries often bring libc++_shared.so, is one file.
        let mut kept: Vec<(Vec<u8>, Found)> = Vec::new();
        if list.len() > 1 {
            for f in list {
                let data = f.source.read()?;
                if !kept.iter().any(|k| k.0 == data) {
                    kept.push((data, f));
                }
            }
            list = kept.into_iter().map(|k| k.1).collect();
        }
        if list.len() > 1 {
            let own = list.iter().filter(|f| f.scope < Scope::Library).count();
            let places: String = list.iter().map(|f| format!("\n  {}", f.place())).collect();
            if own != 1 {
                errors.push(format!("{} different files want to be {name} in the app:{places}", list.len()));
                continue;
            }
            warnings.push(format!("{name}: the project's own file {} replaces the one of a library", list[0].place()));
        }
        let source = list.swap_remove(0).source;
        entries.push(Entry { name, source, stored: !compressed });
    }
    if !errors.is_empty() {
        errors.push("Say in the packaging section of the build file which one to use: jniLibs pickFirsts or excludes.".into());
        return Err(Error::new(errors.join("\n")));
    }
    Ok(Merged { entries, warnings })
}

/// Returns the ABI of a native library APK entry (`lib/<abi>/<file>`).
pub fn entry_abi(name: &str) -> Option<&str> {
    name.strip_prefix("lib/")?.split_once('/').map(|(abi, _)| abi)
}

/// Filters merged native library entries to those belonging to `abi`.
pub fn filter_abi(entries: &[Entry], abi: &str) -> Vec<Entry> {
    entries.iter().filter(|e| entry_abi(&e.name) == Some(abi)).cloned().collect()
}

/// Whether an ELF file still has a symbol table (a section of type SHT_SYMTAB). Something that is not ELF has none.
pub fn has_symbols(source: &Source) -> Result<bool> {
    let read: Box<dyn Fn(u64, usize) -> Option<Vec<u8>>> = match source {
        Source::File(p) => {
            let f = std::fs::File::open(p).map_err(|e| Error::at(p, e))?;
            Box::new(move |at, n| {
                let mut b = vec![0; n];
                f.read_exact_at(&mut b, at).ok().map(|()| b)
            })
        }
        _ => {
            let data = source.read()?;
            Box::new(move |at, n| data.get(at as usize..(at as usize).checked_add(n)?).map(<[u8]>::to_vec))
        }
    };
    let look = || {
        let h = read(0, 64)?;
        if h[..4] != *b"\x7fELF" || h[5] != 1 {
            return None;
        }
        let num = |b: &[u8]| b.iter().rev().fold(0u64, |v, x| v << 8 | *x as u64);
        let (table, size, count) = if h[4] == 2 {
            (num(&h[40..48]), num(&h[58..60]), num(&h[60..62]))
        } else {
            (num(&h[32..36]), num(&h[46..48]), num(&h[48..50]))
        };
        let sections = read(table, (size * count) as usize)?;
        Some(size >= 40 && sections.chunks_exact(size as usize).any(|s| num(&s[4..8]) == 2))
    };
    Ok(look().unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_entries_by_abi() {
        let mk = |name: &str| Entry { name: name.into(), source: Source::Bytes(vec![1]), stored: true };
        let entries = vec![
            mk("lib/arm64-v8a/liba.so"),
            mk("lib/arm64-v8a/libb.so"),
            mk("lib/x86_64/liba.so"),
            mk("lib/armeabi-v7a/liba.so"),
        ];
        assert_eq!(entry_abi("lib/arm64-v8a/liba.so"), Some("arm64-v8a"));
        assert_eq!(entry_abi("assets/foo.so"), None);
        let arm64: Vec<_> = filter_abi(&entries, "arm64-v8a").into_iter().map(|e| e.name).collect();
        assert_eq!(arm64, ["lib/arm64-v8a/liba.so", "lib/arm64-v8a/libb.so"]);
        assert!(filter_abi(&entries, "x86").is_empty());
    }
}
