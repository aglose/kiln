//! Android App Bundles (`.aab`): what an app store takes, to make a fitting APK for each device.
//! The parts are those of an APK in another layout, with resources in aapt2's proto format; the whole is signed like a jar.

use crate::apk::Entry;
use crate::error::{At, Error, Result};
use crate::packaging::NO_COMPRESS;
use crate::zip::{end_record, Head, DEFLATED};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

/// The version of bundletool whose rules a store follows to make APKs from the bundle; this is the one of Android's plugin 9.3.
const BUNDLETOOL: &str = "1.18.3";

/// The store packs everything again for each device, so more work here would only make the upload a little smaller.
const LEVEL: i32 = 6;

/// Which parts the store may leave out of the APK for a device. Nothing said: it may.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Splits {
    pub abi: Option<bool>,
    pub density: Option<bool>,
    pub language: Option<bool>,
    /// The store may put an app that nobody opens to sleep and leave only its data.
    pub archive: Option<bool>,
}

/// The few parts of the protobuf format that are needed here.
#[derive(Default)]
struct Proto(Vec<u8>);

impl Proto {
    fn varint(&mut self, mut v: u64) {
        while v > 127 {
            self.0.push(v as u8 | 128);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn number(mut self, field: u64, v: u64) -> Proto {
        if v != 0 {
            self.varint(field << 3);
            self.varint(v);
        }
        self
    }
    fn bytes(mut self, field: u64, b: &[u8]) -> Proto {
        self.varint(field << 3 | 2);
        self.varint(b.len() as u64);
        self.0.extend(b);
        self
    }
}

/// `BundleConfig.pb`: how the store makes APKs.
pub fn config(splits: &Splits, compress_native: bool, no_compress: &[String]) -> Vec<u8> {
    let mut dimensions = Proto::default();
    for (id, on) in [(1, splits.abi), (2, splits.density), (3, splits.language)] {
        if let Some(on) = on {
            dimensions = dimensions.bytes(1, &Proto::default().number(1, id).number(2, !on as u64).0);
        }
    }
    let native = Proto::default().number(1, !compress_native as u64).number(2, 2); // pages of 16 KB
    let archive = Proto::default().number(1, splits.archive.unwrap_or(true) as u64);
    let optimizations = Proto::default().bytes(1, &dimensions.0).bytes(2, &native.0).bytes(6, &archive.0);
    let glob = |e: &str| e.chars().fold("**".to_string(), |s, c| if c.is_ascii_alphabetic() { format!("{s}[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()) } else { s + &c.to_string() });
    let globs: BTreeSet<String> = NO_COMPRESS.iter().map(|e| glob(e)).chain(no_compress.iter().map(|e| glob(e))).collect();
    let compression = globs.iter().fold(Proto::default(), |p, g| p.bytes(1, g.as_bytes()));
    Proto::default().bytes(1, &Proto::default().bytes(2, BUNDLETOOL.as_bytes()).0).bytes(2, &optimizations.0).bytes(3, &compression.0).0
}

pub struct Library<'a> {
    pub group: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    /// In hexadecimal; empty if it is not known.
    pub sha256: &'a str,
    /// Its place among the repositories.
    pub repository: Option<usize>,
}

/// `dependencies.pb`: the libraries in the application, by which a store warns of versions with known faults.
/// `modules`: each part of the bundle with the places in `all` of what it names itself, `base` first.
pub fn libraries(all: &[Library], repositories: &[&str], modules: &[(&str, Vec<usize>)], dependencies: &[(usize, Vec<usize>)]) -> Vec<u8> {
    let mut out = Proto::default();
    for l in all {
        let mut p = Proto::default().bytes(1, &Proto::default().bytes(1, l.group.as_bytes()).bytes(2, l.name.as_bytes()).bytes(5, l.version.as_bytes()).0);
        let sum: Vec<u8> = (0..l.sha256.len() / 2).filter_map(|i| u8::from_str_radix(l.sha256.get(2 * i..2 * i + 2)?, 16).ok()).collect();
        if sum.len() == 32 {
            p = p.bytes(2, &Proto::default().bytes(1, &sum).0);
        }
        if let Some(r) = l.repository {
            p = p.bytes(3, &Proto::default().number(1, r as u64).0);
        }
        out = out.bytes(1, &p.0);
    }
    let packed = |indices: &[usize]| {
        let mut numbers = Proto::default();
        for &i in indices { numbers.varint(i as u64); }
        numbers.0
    };
    for (index, children) in dependencies {
        out = out.bytes(2, &Proto::default().number(1, *index as u64).bytes(2, &packed(children)).0);
    }
    for (name, direct) in modules {
        let mut module = Proto::default().bytes(1, name.as_bytes());
        if !direct.is_empty() { module = module.bytes(2, &packed(direct)); }
        out = out.bytes(3, &module.0);
    }
    repositories.iter().fold(out, |p, r| p.bytes(4, &Proto::default().bytes(1, &Proto::default().bytes(1, r.as_bytes()).0).0)).0
}

/// Brings the entries of an APK whose resources are in proto format into the layout of a bundle's module, and describes its folders.
/// The application itself is the module `base`.
pub fn module(name: &str, entries: Vec<Entry>) -> Result<Vec<Entry>> {
    let (mut out, mut native, mut assets) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for mut e in entries {
        let n = e.name.as_str();
        let to = if n == "AndroidManifest.xml" {
            "manifest/AndroidManifest.xml".into()
        } else if n.starts_with("res/") || n == "resources.pb" {
            n.into()
        } else if n.starts_with("classes") && n.ends_with(".dex") && !n.contains('/') {
            format!("dex/{n}")
        } else if n.starts_with("lib/") && n.ends_with(".so") {
            native.insert(n.rsplit_once('/').unwrap().0.to_string());
            n.into()
        } else if n.starts_with("assets/") {
            let folder = n.rsplit_once('/').unwrap().0;
            // `#lang_de`, `#tcf_astc`: folders for some devices only.
            if folder.contains('#') {
                return Err(Error::new(format!("{n}: folders of assets for certain devices (`#`) are not supported in a bundle")));
            }
            assets.insert(folder.to_string());
            n.into()
        } else {
            format!("root/{n}")
        };
        e.name = format!("{name}/{to}");
        out.push(e);
    }
    let mut made = |file: &str, p: Proto| out.push(Entry { name: format!("{name}/{file}"), source: crate::apk::Source::Bytes(p.0), stored: false });
    if !native.is_empty() {
        let mut p = Proto::default();
        for d in &native {
            let abi = match &d[4..] {
                "armeabi" => 1,
                "armeabi-v7a" => 2,
                "arm64-v8a" => 3,
                "x86" => 4,
                "x86_64" => 5,
                "mips" => 6,
                "mips64" => 7,
                "riscv64" => 8,
                o => return Err(Error::new(format!("lib/{o}: this is no kind of processor that Android knows"))),
            };
            let targeting = Proto::default().bytes(1, &Proto::default().number(1, abi).0);
            p = p.bytes(1, &Proto::default().bytes(1, d.as_bytes()).bytes(2, &targeting.0).0);
        }
        made("native.pb", p);
    }
    if !assets.is_empty() {
        made("assets.pb", assets.iter().fold(Proto::default(), |p, d| p.bytes(1, &Proto::default().bytes(1, d.as_bytes()).bytes(2, &[]).0)));
    }
    Ok(out)
}

struct Packed {
    name: String,
    data: Vec<u8>,
    crc: u32,
    size: u32,
    sum: String,
}

fn pack(name: &str, data: &[u8]) -> Result<Packed> {
    if data.len() > u32::MAX as usize {
        return Err(Error::new(format!("{name} is larger than 4 GB")));
    }
    let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(LEVEL).map_err(|_| Error::new("no such level"))?);
    let mut out = vec![0; c.deflate_compress_bound(data.len())];
    let n = c.deflate_compress(data, &mut out).map_err(|e| Error::new(format!("cannot compress {name}: {e}")))?;
    out.truncate(n);
    out.shrink_to_fit();
    Ok(Packed { name: name.into(), data: out, crc: crc32fast::hash(data), size: data.len() as u32, sum: base64(&Sha256::digest(data)) })
}

/// Produces a detached PKCS #7 signature for the JAR signature file.
pub type SignFile<'a> = dyn Fn(&[u8]) -> Result<Vec<u8>> + 'a;

/// Writes a bundle, optionally signing it with a key and its alias.
pub fn write(out: &Path, mut entries: Vec<Entry>, signing: Option<(&SignFile<'_>, &str)>, threads: usize) -> Result<()> {
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(w) = entries.windows(2).find(|w| w[0].name == w[1].name) {
        return Err(Error::new(format!("{} would be in the bundle twice", w[0].name)));
    }
    if entries.len() > 65000 {
        return Err(Error::new(format!("a bundle with {} files needs zip64, which is not supported", entries.len())));
    }
    let mut all = crate::par_map(&entries, threads, |e| pack(&e.name, &e.source.read()?))?;
    let mut first = if let Some((signer, alias)) = signing {
        let mut manifest = String::from("Manifest-Version: 1.0\r\nCreated-By: Kiln\r\n\r\n");
        let mut sections = String::new();
        for p in &all {
            let part = section(&p.name, &p.sum);
            sections += &section(&p.name, &base64(&Sha256::digest(&part)));
            manifest += &part;
        }
        let sf = format!("Signature-Version: 1.0\r\nCreated-By: Kiln\r\nSHA-256-Digest-Manifest: {}\r\n\r\n{sections}", base64(&Sha256::digest(&manifest)));
        let name: String = alias.to_uppercase().chars().take(8).map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let signature = signer(sf.as_bytes())?;
        // Java wants the manifest first.
        vec![pack("META-INF/MANIFEST.MF", manifest.as_bytes())?, pack(&format!("META-INF/{name}.SF"), sf.as_bytes())?, pack(&format!("META-INF/{name}.RSA"), &signature)?]
    } else { vec![] };
    first.append(&mut all);

    let temp = crate::temp_beside(out);
    let done = (|| {
        let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&temp)?);
        let (mut at, mut cd) = (0u64, Vec::new());
        for p in &first {
            let head = Head { name: &p.name, method: DEFLATED, crc: p.crc, packed: p.data.len() as u32, size: p.size };
            head.central(at as u32, &mut cd);
            let local = head.local(&[]);
            f.write_all(&local)?;
            f.write_all(&p.data)?;
            at += (local.len() + p.data.len()) as u64;
        }
        if at + cd.len() as u64 > u32::MAX as u64 {
            return Err(std::io::Error::other("the bundle would be larger than 4 GB"));
        }
        f.write_all(&cd)?;
        f.write_all(&end_record(first.len() as u16, cd.len() as u32, at as u32))?;
        f.flush()?;
        drop(f);
        std::fs::rename(&temp, out)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    done.at(out)
}

/// One file in the manifest of a jar. Lines have at most 72 bytes and go on after a space.
fn section(name: &str, sum: &str) -> String {
    let mut s = String::new();
    let mut length = 0;
    for c in format!("Name: {name}").chars() {
        if length + c.len_utf8() > 70 {
            s += "\r\n ";
            length = 1;
        }
        s.push(c);
        length += c.len_utf8();
    }
    format!("{s}\r\nSHA-256-Digest: {sum}\r\n\r\n")
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        (0..4).map(move |i| if i <= c.len() { A[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_go_on_in_the_next_line() {
        let s = section(&format!("base/{}é.txt", "a".repeat(150)), "x");
        assert!(s.lines().all(|l| l.len() <= 72), "{s}");
        assert_eq!(s.split("\r\nSHA").next().unwrap().replace("\r\n ", ""), format!("Name: base/{}é.txt", "a".repeat(150)));
    }

    #[test]
    fn base64_with_every_ending() {
        for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] {
            assert_eq!(base64(a.as_bytes()), b);
        }
    }

    #[test]
    fn modules_have_folders_of_their_own() {
        let e = |n: &str| Entry { name: n.into(), source: crate::apk::Source::Bytes(vec![]), stored: false };
        let all = ["AndroidManifest.xml", "resources.pb", "res/a.xml", "classes2.dex", "lib/x86/a.so", "assets/a/b.txt", "META-INF/a"];
        let mut names: Vec<_> = module("maps", all.map(e).into()).unwrap().into_iter().map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, ["maps/assets.pb", "maps/assets/a/b.txt", "maps/dex/classes2.dex", "maps/lib/x86/a.so", "maps/manifest/AndroidManifest.xml", "maps/native.pb", "maps/res/a.xml", "maps/resources.pb", "maps/root/META-INF/a"]);
    }

    #[test]
    fn every_module_names_its_libraries() {
        let l = |name| Library { group: "g", name, version: "1", sha256: "", repository: None };
        let one = libraries(&[l("a")], &[], &[("base", vec![0])], &[]);
        let two = libraries(&[l("a")], &[], &[("base", vec![0]), ("maps", vec![0])], &[]);
        assert_eq!(two[..one.len()], one);
        assert_eq!(two[one.len()..], [0x1a, 9, 0x0a, 4, b'm', b'a', b'p', b's', 0x12, 1, 0]);
    }

    #[test]
    fn splits_that_are_turned_off() {
        let on = config(&Splits::default(), false, &[]);
        let off = config(&Splits { language: Some(false), ..Splits::default() }, false, &[]);
        assert_eq!(off.len(), on.len() + 6);
        assert!(off.windows(6).any(|w| w == [0x0a, 4, 8, 3, 16, 1]));
    }
}
