//! Android libraries (AAR files): unpacked once into a store folder and used from there.

use crate::error::{At, Error, Result};
use crate::zip::{end_record, Archive, Entry, Head, DEFLATED, STORED};
use crate::temp_beside;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// An unpacked AAR. A part that the AAR does not have is `None`.
#[derive(Debug, Clone)]
pub struct Aar {
    pub dir: PathBuf,
    /// The package of its R class, from the manifest.
    pub package: String,
    pub manifest: PathBuf,
    /// classes.jar first, then libs/*.jar in name order.
    pub jars: Vec<PathBuf>,
    pub res: Option<PathBuf>,
    pub assets: Option<PathBuf>,
    /// Native libraries as `<abi>/<name>.so`.
    pub jni: Option<PathBuf>,
    pub r_txt: Option<PathBuf>,
    pub proguard: Option<PathBuf>,
    /// Which compileSdk and Android plugin the library asks for.
    pub metadata: Option<PathBuf>,
}

/// What Kiln uses. The rest (lint checks, annotations, sources) is left out; [`crate::prefab`] unpacks its own part.
fn wanted(name: &str) -> bool {
    matches!(name, "AndroidManifest.xml" | "classes.jar" | "R.txt" | "public.txt" | "proguard.txt" | "baseline-prof.txt")
        || name == "META-INF/com/android/build/gradle/aar-metadata.properties"
        || ["res/", "assets/", "jni/", "aidl/"].iter().any(|d| name.starts_with(d))
        || (name.starts_with("libs/") && name.ends_with(".jar"))
}

/// A path that stays below the folder it is unpacked into, on every system.
pub(crate) fn check_path(aar: &Path, e: &Entry) -> Result<()> {
    let name = e.name.strip_suffix('/').unwrap_or(&e.name);
    let bad = name.is_empty() || name.contains(['\\', '\0', ':']) || name.split('/').any(|p| matches!(p, "" | "." | ".."));
    if bad {
        return Err(Error::at(aar, format!("the entry \"{}\" has a path that is not allowed", e.name.escape_debug())));
    }
    if e.mode & 0o170000 == 0o120000 {
        return Err(Error::at(aar, format!("the entry {} is a link, which is not allowed", e.name)));
    }
    Ok(())
}

/// Unpacks `aar` into `dir` (for example `<store>/<checksum of the AAR>`) unless `dir` exists, and describes it.
/// The folder appears complete or not at all, also when several builds do this at the same time.
pub fn unpack(aar: &Path, dir: &Path) -> Result<Aar> {
    if !dir.is_dir() {
        let zip = Archive::open(aar)?;
        // Checked for all entries, also those that are not unpacked: a file that tries this is not to be used.
        for e in &zip.entries {
            check_path(aar, e)?;
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).at(parent)?;
        }
        let temp = temp_beside(dir);
        let made = write_all(&zip, &temp).and_then(|()| describe(&temp, aar).map(drop));
        let moved = made.and_then(|()| std::fs::rename(&temp, dir).at(dir));
        if let Err(e) = moved {
            let _ = std::fs::remove_dir_all(&temp);
            if !dir.is_dir() {
                return Err(e);
            } // else another build was faster
        }
    }
    describe(dir, aar)
}

fn write_all(zip: &Archive, to: &Path) -> Result<()> {
    std::fs::create_dir(to).at(to)?;
    let mut last = PathBuf::new();
    for e in zip.entries.iter().filter(|e| !e.is_dir() && wanted(&e.name)) {
        let path = to.join(&e.name);
        let parent = path.parent().unwrap();
        if parent != last {
            std::fs::create_dir_all(parent).at(parent)?;
            last = parent.into();
        }
        // create_new: on a file system that ignores case, two entries could be one file.
        let mut f = std::fs::File::create_new(&path).map_err(|err| Error::at(&zip.path, format!("cannot unpack {}: {err}", e.name)))?;
        std::io::Write::write_all(&mut f, &zip.read(e)?).at(&path)?;
    }
    Ok(())
}

/// Describes a folder that [`unpack`] made.
fn describe(dir: &Path, aar: &Path) -> Result<Aar> {
    let some = |name: &str| Some(dir.join(name)).filter(|p| p.exists());
    let manifest = some("AndroidManifest.xml").ok_or_else(|| Error::at(aar, "this is not an Android library: AndroidManifest.xml is missing"))?;
    let mut jars: Vec<PathBuf> = some("classes.jar").into_iter().collect();
    if let Some(libs) = some("libs") {
        jars.extend(crate::walk(&libs, &|_, _| false)?.into_iter().map(|f| f.1));
    }
    Ok(Aar {
        package: package_of(&manifest)?,
        manifest,
        jars,
        res: some("res"),
        assets: some("assets"),
        jni: some("jni"),
        r_txt: some("R.txt"),
        proguard: some("proguard.txt"),
        metadata: some("META-INF/com/android/build/gradle/aar-metadata.properties"),
        dir: dir.into(),
    })
}

/// The `package` attribute of a manifest.
pub fn package_of(manifest: &Path) -> Result<String> {
    let text = std::fs::read_to_string(manifest).at(manifest)?;
    package_of_xml(manifest, &text)
}

fn package_of_xml(origin: &Path, text: &str) -> Result<String> {
    let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| Error::line(origin, e.pos().row, format!("the XML is not valid: {e}")))?;
    let package = doc.root_element().attribute("package").filter(|p| !p.is_empty());
    package.map(String::from).ok_or_else(|| Error::at(origin, "<manifest> has no package"))
}

/// Standard deterministic JAR manifest written when a library does not supply one.
pub const DEFAULT_MANIFEST: &[u8] = b"Manifest-Version: 1.0\r\n\r\n";

/// Writes a deterministic ZIP archive (JAR or AAR) with sorted entries and fixed timestamps.
pub fn write_deterministic_zip(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    if entries.len() > 65534 {
        return Err(Error::new(format!("an archive with {} entries needs zip64, which is not supported", entries.len())));
    }
    let mut compressor = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(6).unwrap());
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let bad = name.is_empty()
            || name.len() > 60000
            || name.ends_with('/')
            || name.contains(['\\', '\0', ':'])
            || name.split('/').any(|p| matches!(p, "" | "." | ".."));
        if bad {
            return Err(Error::new(format!("the archive entry \"{}\" has a path that is not allowed", name.escape_debug())));
        }
        if data.len() > u32::MAX as usize {
            return Err(Error::new(format!("the archive entry {name} is larger than 4 GB, which needs zip64")));
        }
        let crc = crc32fast::hash(data);
        let (method, payload): (u16, Vec<u8>) = if data.is_empty() {
            (STORED, Vec::new())
        } else {
            let max = compressor.deflate_compress_bound(data.len());
            let mut buf = vec![0u8; max];
            match compressor.deflate_compress(data, &mut buf) {
                Ok(n) if n < data.len() => {
                    buf.truncate(n);
                    (DEFLATED, buf)
                }
                _ => (STORED, data.clone()),
            }
        };
        let offset = u32::try_from(out.len()).map_err(|_| Error::new("archive exceeds 4 GB, which needs zip64"))?;
        let head = Head { name, method, crc, packed: payload.len() as u32, size: data.len() as u32 };
        head.central(offset, &mut cd);
        out.extend(head.local(&[]));
        out.extend(&payload);
    }
    let cd_offset = u32::try_from(out.len()).map_err(|_| Error::new("archive exceeds 4 GB, which needs zip64"))?;
    let cd_len = u32::try_from(cd.len()).map_err(|_| Error::new("archive directory exceeds 4 GB, which needs zip64"))?;
    if u64::from(cd_offset) + u64::from(cd_len) + 22 > u64::from(u32::MAX) {
        return Err(Error::new("archive exceeds 4 GB, which needs zip64"));
    }
    out.extend(&cd);
    out.extend(end_record(entries.len() as u16, cd_len, cd_offset));
    Ok(out)
}

/// Packages a deterministic JAR from entry names and contents, ensuring `META-INF/MANIFEST.MF` exists.
pub fn pack_jar(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let mut all = entries.clone();
    all.entry("META-INF/MANIFEST.MF".into()).or_insert_with(|| DEFAULT_MANIFEST.to_vec());
    write_deterministic_zip(&all)
}

/// Inputs for packaging a deterministic Android library archive (`.aar`).
#[derive(Debug, Default)]
pub struct AarSpec {
    pub manifest: Vec<u8>,
    pub classes_jar: Vec<u8>,
    pub r_txt: Option<Vec<u8>>,
    pub res: BTreeMap<String, Vec<u8>>,
    pub assets: BTreeMap<String, Vec<u8>>,
    pub jni: BTreeMap<String, Vec<u8>>,
    pub proguard: Option<Vec<u8>>,
    pub aidl: BTreeMap<String, Vec<u8>>,
    pub baseline_prof: Option<Vec<u8>>,
    pub metadata: Option<Vec<u8>>,
    pub libs: BTreeMap<String, Vec<u8>>,
    /// What a library with data binding tells those who use it, for the annotation processor.
    pub data_binding: BTreeMap<String, Vec<u8>>,
    /// Its layouts that have a class.
    pub data_binding_log: BTreeMap<String, Vec<u8>>,
}

/// Packages a deterministic Android library `.aar` archive that round-trips cleanly through [`unpack`].
pub fn pack_aar(spec: &AarSpec) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(&spec.manifest)
        .map_err(|_| Error::new("AndroidManifest.xml is not valid UTF-8"))?;
    package_of_xml(Path::new("AndroidManifest.xml"), text)?;

    let mut entries = BTreeMap::new();
    entries.insert("AndroidManifest.xml".into(), spec.manifest.clone());
    entries.insert("classes.jar".into(), spec.classes_jar.clone());
    if let Some(r) = &spec.r_txt {
        entries.insert("R.txt".into(), r.clone());
    }
    if let Some(p) = &spec.proguard {
        entries.insert("proguard.txt".into(), p.clone());
    }
    if let Some(bp) = &spec.baseline_prof {
        entries.insert("baseline-prof.txt".into(), bp.clone());
    }
    if let Some(m) = &spec.metadata {
        entries.insert("META-INF/com/android/build/gradle/aar-metadata.properties".into(), m.clone());
    }
    for (prefix, map) in [
        ("res/", &spec.res),
        ("assets/", &spec.assets),
        ("jni/", &spec.jni),
        ("aidl/", &spec.aidl),
        ("libs/", &spec.libs),
        ("data-binding/", &spec.data_binding),
        ("data-binding-base-class-log/", &spec.data_binding_log),
    ] {
        for (rel, data) in map {
            entries.insert(format!("{prefix}{rel}"), data.clone());
        }
    }
    write_deterministic_zip(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_jar_and_aar_are_deterministic_and_round_trip() {
        let mut classes = BTreeMap::new();
        classes.insert("com/example/Lib.class".into(), b"fake-class-bytes-repeated-repeated-repeated".to_vec());
        classes.insert("META-INF/lib.kotlin_module".into(), b"meta".to_vec());
        let jar1 = pack_jar(&classes).unwrap();
        let jar2 = pack_jar(&classes).unwrap();
        assert_eq!(jar1, jar2);

        let mut spec = AarSpec {
            manifest: b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"com.example.lib\"/>\n".to_vec(),
            classes_jar: jar1.clone(),
            r_txt: Some(b"int string greeting 0x0\n".to_vec()),
            proguard: Some(b"-keep class com.example.Lib { *; }\n".to_vec()),
            metadata: Some(b"aarFormatVersion=1.0\naarMetadataVersion=1.0\nminCompileSdk=36\n".to_vec()),
            ..Default::default()
        };
        spec.res.insert("values/strings.xml".into(), b"<resources><string name=\"greeting\">Hi</string></resources>\n".to_vec());
        spec.assets.insert("data.txt".into(), b"hello".to_vec());
        spec.jni.insert("arm64-v8a/libnative.so".into(), b"ELF".to_vec());
        spec.aidl.insert("com/example/ISvc.aidl".into(), b"interface ISvc {}".to_vec());

        spec.data_binding.insert("com.example.lib-br.bin".into(), b"numbers".to_vec());
        spec.data_binding_log.insert("com.example.lib-binding_classes.json".into(), b"classes".to_vec());

        let aar1 = pack_aar(&spec).unwrap();
        let aar2 = pack_aar(&spec).unwrap();
        assert_eq!(aar1, aar2);

        let dir = std::env::temp_dir().join(format!("kiln-aar-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let aar_path = dir.join("lib-1.0.0.aar");
        std::fs::write(&aar_path, &aar1).unwrap();
        let zip = Archive::open(&aar_path).unwrap();
        assert_eq!(zip.read_name("data-binding/com.example.lib-br.bin").unwrap().unwrap(), b"numbers");
        assert_eq!(zip.read_name("data-binding-base-class-log/com.example.lib-binding_classes.json").unwrap().unwrap(), b"classes");
        let unpacked = unpack(&aar_path, &dir.join("unpacked")).unwrap();
        assert_eq!(unpacked.package, "com.example.lib");
        assert_eq!(unpacked.jars.len(), 1);
        assert_eq!(std::fs::read(&unpacked.jars[0]).unwrap(), jar1);
        assert_eq!(std::fs::read(unpacked.r_txt.unwrap()).unwrap(), b"int string greeting 0x0\n");
        assert_eq!(std::fs::read(unpacked.proguard.unwrap()).unwrap(), b"-keep class com.example.Lib { *; }\n");
        assert!(unpacked.res.unwrap().join("values/strings.xml").is_file());
        assert!(unpacked.assets.unwrap().join("data.txt").is_file());
        assert!(unpacked.jni.unwrap().join("arm64-v8a/libnative.so").is_file());
        assert!(unpacked.dir.join("aidl/com/example/ISvc.aidl").is_file());
        assert!(unpacked.metadata.unwrap().is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pack_aar_requires_package_attribute_and_safe_paths() {
        let bad = AarSpec {
            manifest: b"<manifest/>".to_vec(),
            classes_jar: pack_jar(&BTreeMap::new()).unwrap(),
            ..Default::default()
        };
        assert!(pack_aar(&bad).unwrap_err().to_string().contains("no package"));

        let mut bad_entries = BTreeMap::new();
        bad_entries.insert("../escape.txt".into(), b"x".to_vec());
        assert!(write_deterministic_zip(&bad_entries).is_err());
    }
}
