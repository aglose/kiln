//! Exercise the ZIP64 boundaries without multi-gigabyte files.
mod common;
use common::Dir;
use tandoor_android::apk::{self, Entry, Options, Source};
use tandoor_android::sign::Signer;
use tandoor_android::zip::{stored, Archive};
use tandoor_android::{aar, bundle};
use sha2::{Digest, Sha256};
use std::path::Path;

#[test]
fn classic_archive_bytes_stay_fixed() {
    let entries = [("a".to_string(), b"abc".to_vec()), ("é".to_string(), vec![])];
    let bytes = stored(&entries).unwrap();
    let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hash, "e46851c8ea3aa497f124de62fff28b72c0747ebf6312e236e881e0ec580c0821");
    assert_eq!(aar::write_deterministic_zip(&entries.into_iter().collect()).unwrap(), bytes);
    assert!(stored(&[("x".repeat(65536), vec![])]).is_err());
}

#[test]
fn more_than_65535_entries_round_trip_in_order() {
    let d = Dir::new();
    let entries = (0..65536).map(|i| (format!("{i:05}"), vec![])).collect();
    let bytes = aar::write_deterministic_zip(&entries).unwrap();
    let path = d.file("many.jar", &bytes);
    let other = stored(&entries.into_iter().collect::<Vec<_>>()).unwrap();
    assert!(bytes == other);
    drop(other);
    let footer = &bytes[bytes.len() - 98..];
    assert_eq!(&footer[32..40], &65536u64.to_le_bytes());
    assert_eq!(&footer[84..88], &[255; 4]);
    let z = Archive::open(&path).unwrap();
    assert_eq!(z.entries.len(), 65536);
    assert_eq!(z.entries[65535].name, "65535");
    assert_eq!(z.read_name("65535").unwrap(), Some(vec![]));
}

// A one-byte file with every 64-bit field forced on, an unrelated extra
// before the ZIP64 values, a disk number and an archive comment.
fn forced_zip64() -> Vec<u8> {
    let mut b = stored(&[("x".into(), b"z".to_vec())]).unwrap();
    b.truncate(32 + 47);
    b[36..40].copy_from_slice(&[45, 0, 45, 0]);
    b[52..60].fill(255);
    b[62] = 36;
    b[66..68].fill(255);
    b[74..78].fill(255);
    b.extend([0xfe, 0xca, 0, 0, 1, 0, 28, 0]);
    for value in [1u64, 1, 0] {
        b.extend(value.to_le_bytes());
    }
    b.extend([0; 4]);
    let end = b.len() as u64;
    b.extend(b"PK\x06\x06");
    b.extend(44u64.to_le_bytes());
    b.extend([45, 0, 45, 0]);
    b.extend([0; 8]);
    for value in [1, 1, end - 32, 32] {
        b.extend(value.to_le_bytes());
    }
    b.extend(b"PK\x06\x07");
    b.extend([0; 4]);
    b.extend(end.to_le_bytes());
    b.extend(1u32.to_le_bytes());
    b.extend(b"PK\x05\x06");
    b.extend([0; 4]);
    b.extend([255; 12]);
    b.extend(b"\x03\0abc");
    b
}

#[test]
fn forced_zip64_and_malformed_metadata() {
    let d = Dir::new();
    let b = forced_zip64();
    let path = d.file("forced.zip", &b);
    assert_eq!(Archive::open(&path).unwrap().read_name("x").unwrap().unwrap(), b"z");
    let end = b.len() - 101;
    // Missing/truncated extra, impossible size/offset, split disks,
    // broken record, locator, inconsistent bounds and count.
    for i in [83, 85, 95, 104, 111, end, end + 4, end + 16, end + 24, end + 40, end + 48,
              end + 56, end + 60, end + 64, end + 72, end + 86] {
        let mut bad = b.clone();
        bad[i] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(Archive::open(&path).is_err(), "altered byte {i}");
    }
    for range in [95..103, 103..111, end + 24..end + 40, end + 40..end + 48, end + 64..end + 72] {
        let mut bad = b.clone();
        bad[range].fill(255);
        std::fs::write(&path, bad).unwrap();
        assert!(Archive::open(&path).is_err());
    }
}

#[test]
fn apk_signing_rejects_zip64_before_loading_large_content() {
    let d = Dir::new();
    let mut b = forced_zip64();
    b[42] = 8; // deflated, so the declared size may exceed the packed length
    b[87..95].copy_from_slice(&(1u64 << 32).to_le_bytes());
    let jar = d.file("huge.jar", b);
    let archive = Archive::open(&jar).unwrap();
    assert_eq!(archive.entries[0].size, 1 << 32);
    assert!(archive.read_name("x").is_err());
    let out = d.file("app.apk", b"previous");
    let signer = Signer::load(Path::new("tests/fixtures/test.pkcs12"), "storepw", "mixed", "storepw").unwrap();
    for signer in [Some(&signer), None] {
        let options = Options { signer, min_sdk: 24, level: 3, threads: 1, state: None };
        let entries = apk::linked_resources(&jar).unwrap();
        let error = apk::write(&out, entries, &options).unwrap_err();
        assert!(error.0.contains("APK signing does not support ZIP64"), "{error}");
        assert_eq!(std::fs::read(&out).unwrap(), b"previous");
    }
}

#[test]
fn jar_signed_bundle_counts_signature_entries_but_apk_refuses_zip64() {
    let d = Dir::new();
    let entry = |i| Entry { name: format!("base/assets/{i}"), source: Source::Bytes(vec![]), stored: false };
    let options = Options { signer: None, min_sdk: 24, level: 3, threads: 1, state: None };
    let error = apk::write(&d.join("big.apk"), (0..65535).map(entry).collect(), &options).unwrap_err();
    assert!(error.0.contains("APK signing does not support ZIP64"), "{error}");

    let out = d.join("big.aab");
    let signer = Signer::load(Path::new("tests/fixtures/test.pkcs12"), "storepw", "mixed", "storepw").unwrap();
    let sign = |bytes: &[u8]| signer.pkcs7(bytes);
    bundle::write(&out, (0..65532).map(entry).collect(), Some((&sign, "debug")), 1).unwrap();
    let z = Archive::open(&out).unwrap();
    assert_eq!(z.entries.len(), 65535);
    assert!(!z.read_name("META-INF/DEBUG.RSA").unwrap().unwrap().is_empty());
    assert!(z.find("base/assets/65531").is_some());
    // A different ZIP reader must see all the signed entries, including
    // the one that pushes the total to the classic entry-count sentinel.
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        let result = std::process::Command::new(Path::new(&home).join("bin/jarsigner"))
            .args(["-J-Duser.language=en", "-verify"]).arg(&out).output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("jar verified."), "{result:?}");
    }
}
