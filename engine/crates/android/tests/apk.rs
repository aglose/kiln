//! The APK: contents, alignment, reuse of the last APK, and the signature, checked here by the rules of
//! APK Signature Scheme v2 and not with the code that writes it.

mod common;
use common::Dir;
use tandoor_android::apk::{self, Entry, Options, Source};
use tandoor_android::sign::{debug_signer, Signer};
use tandoor_android::zip::{Archive, DEFLATED, STORED};
use rsa::pkcs8::DecodePublicKey;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

fn signer() -> Signer {
    Signer::load(Path::new("tests/fixtures/test.pkcs12"), "storepw", "mixed", "storepw").unwrap()
}

fn bytes(name: &str, data: impl Into<Vec<u8>>, stored: bool) -> Entry {
    Entry { name: name.into(), source: Source::Bytes(data.into()), stored }
}

/// Bytes that pack to about half.
fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.max(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x & 15) as u8
        })
        .collect()
}

fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

/// Splits what starts with its own length: (it, the rest).
fn part(b: &[u8]) -> (&[u8], &[u8]) {
    b[4..].split_at(u32_at(b, 0))
}

fn check_signature(apk: &Path) {
    let data = std::fs::read(apk).unwrap();
    let end = data.len() - 22;
    let (cd_len, cd) = (u32_at(&data, end + 12), u32_at(&data, end + 16));
    assert_eq!(cd + cd_len, end);
    assert_eq!(&data[cd - 16..cd], b"APK Sig Block 42");
    let size = u32_at(&data, cd - 24);
    let block = cd - size - 8;
    assert_eq!(u32_at(&data, block), size);
    assert_eq!(u32_at(&data, block + 16), 0x7109871a);
    let pair = u32_at(&data, block + 8);
    assert_eq!(pair + 8 + 24, size);
    let (signers, rest) = part(&data[block + 20..]);
    assert_eq!(rest.len(), data.len() - (block + 16 + pair));
    let (signer, none) = part(signers);
    assert!(none.is_empty());
    let (signed, rest) = part(signer);
    let (signatures, rest) = part(rest);
    let (key, _) = part(rest);
    let (signature, _) = part(signatures);
    assert_eq!(u32_at(signature, 0), 0x0103);
    let key = rsa::PublicKey::from_public_key_der(key).unwrap();
    key.verify(rsa::Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(signed), part(&signature[4..]).0).unwrap();

    let mut end_record = data[end..].to_vec();
    end_record[16..20].copy_from_slice(&(block as u32).to_le_bytes());
    let mut chunks = Vec::new();
    for section in [&data[..block], &data[cd..end], &end_record] {
        for c in section.chunks(1 << 20) {
            chunks.push(Sha256::new().chain_update([0xa5]).chain_update((c.len() as u32).to_le_bytes()).chain_update(c).finalize());
        }
    }
    let mut top = Sha256::new().chain_update([0x5a]).chain_update((chunks.len() as u32).to_le_bytes());
    chunks.iter().for_each(|c| top.update(c));
    let (digest, _) = part(part(signed).0);
    assert_eq!(part(&digest[4..]).0, &top.finalize()[..]);
}

/// Where the content of an entry starts, read from the file itself.
fn content_at(data: &[u8], name: &str) -> usize {
    let at = data.windows(name.len()).position(|w| w == name.as_bytes()).unwrap();
    at + name.len() + u16::from_le_bytes([data[at - 2], data[at - 1]]) as usize
}

#[test]
fn writes_packs_aligns_and_signs() {
    let d = Dir::new();
    let s = signer();
    let big = noise(3 << 20, 5); // several pieces and several digests
    let lib = d.file("liba.so", noise(70_000, 9));
    let jar = d.zip("x.jar", &[("text.txt", b"stored in the jar, packed in the apk, packed in the apk, packed in the apk"), ("tiny", b"ab")]);
    let jar = Arc::new(Archive::open(&jar).unwrap());
    let entries = vec![
        bytes("classes.dex", big.clone(), false),
        Entry { name: "lib/x86/liba.so".into(), source: Source::File(lib), stored: true },
        bytes("resources.arsc", *b"abc", true),
        Entry { name: "text.txt".into(), source: Source::Zip(jar.clone(), 0), stored: false },
        Entry { name: "tiny".into(), source: Source::Zip(jar, 1), stored: false },
        bytes("empty", *b"", false),
        bytes("assets/é.txt", *b"name outside ascii", true),
    ];
    let out = d.join("a.apk");
    for threads in [1, 3] {
        let r = apk::write(&out, entries.clone(), &Options { signer: Some(&s), min_sdk: 24, level: 3, threads, state: None }).unwrap();
        assert_eq!((r.entries, r.packed, r.reused), (7, 2, 0));
        check_signature(&out);
        let z = Archive::open(&out).unwrap();
        for e in &entries {
            assert_eq!(z.read(z.find(&e.name).unwrap()).unwrap(), e.source.read().unwrap(), "{}", e.name);
        }
        let method = |n: &str| z.find(n).unwrap().method;
        assert!(method("classes.dex") == DEFLATED && method("text.txt") == DEFLATED);
        assert!(method("tiny") == STORED && method("empty") == STORED && method("lib/x86/liba.so") == STORED);
        let data = std::fs::read(&out).unwrap();
        assert_eq!(content_at(&data, "lib/x86/liba.so") % 16384, 0);
        assert_eq!(content_at(&data, "resources.arsc") % 4, 0);
        assert_eq!(content_at(&data, "assets/é.txt") % 4, 0);
    }
    assert_eq!(std::fs::read_dir(&*d).unwrap().count(), 3, "temporary files are left");
}

#[test]
fn release_deflates_tiny_java_resources_and_obeys_no_compress() {
    let d = Dir::new();
    let jar = d.zip("classes.jar", &[("META-INF/example.version", b"1"), ("x.dat", b"2"), ("assets/tiny", b"3")]);
    let out = d.join("a.apk");
    let mut entries = apk::linked_resources(&jar).unwrap();
    for e in &mut entries { e.stored = e.name.ends_with(".dat"); }
    apk::write(&out, entries, &Options { signer: None, min_sdk: 28, level: apk::RELEASE_LEVEL, threads: 2, state: None }).unwrap();
    let apk = Archive::open(&out).unwrap();
    let version = apk.find("META-INF/example.version").unwrap();
    assert_eq!(version.method, DEFLATED);
    assert_eq!(apk.read(version).unwrap(), b"1");
    assert_eq!(apk.find("x.dat").unwrap().method, STORED);
    assert_eq!(apk.find("assets/tiny").unwrap().method, STORED);
}

#[test]
fn reuses_the_last_apk() {
    let d = Dir::new();
    let s = signer();
    let (out, state, fresh) = (d.join("a.apk"), d.join("a.state"), d.join("b.apk"));
    let options = |state| Options { signer: Some(&s), min_sdk: 24, level: 1, threads: 2, state };
    let base = |dex2: u32| {
        vec![
            bytes("res/a.xml", noise(5000, 1), false),
            bytes("lib/x86/liba.so", noise(2_500_000, 2), true),
            bytes("classes.dex", noise(900_000, 3), false),
            bytes("classes2.dex", noise(600_000, dex2), false),
            bytes("classes3.dex", noise(100_000, 8), false),
        ]
    };
    let write = |e: Vec<Entry>| {
        let r = apk::write(&out, e.clone(), &options(Some(&state))).unwrap();
        apk::write(&fresh, e, &options(None)).unwrap();
        assert!(std::fs::read(&out).unwrap() == std::fs::read(&fresh).unwrap(), "reuse gives another file");
        check_signature(&out);
        (r.reused, r.unmoved, r.packed)
    };
    assert_eq!(write(base(4)), (0, 0, 4));
    assert_eq!(write(base(4)), (5, 5, 0));
    assert_eq!(write(base(7)), (4, 3, 1));
    let mut less = base(7);
    less.remove(0);
    assert_eq!(write(less), (4, 1, 0));
    // An APK that somebody else touched is not trusted.
    let mut data = std::fs::read(&out).unwrap();
    data[2_000_000] ^= 1;
    std::fs::write(&out, data).unwrap();
    assert_eq!(write(base(7)).0, 0);
    // A state that is not readable is as good as none.
    std::fs::write(&state, "{").unwrap();
    assert_eq!(write(base(7)).0, 0);
}

#[test]
fn reuses_runs_between_edits_and_rehashes_moved_bytes() {
    let d = Dir::new();
    let signer = signer();
    let out = d.join("incremental.apk");
    let fresh = d.join("fresh.apk");
    let state = d.join("state");
    let options = Options { signer: Some(&signer), min_sdk: 24, level: 3, threads: 2, state: Some(&state) };
    // More than two full signing chunks on each side of the middle edit.
    let large = d.file("input", noise(2_180_000, 7));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let dex = |name: &str| Entry { name: name.into(), source: Source::File(large.clone()), stored: true };
    let build = |size: usize, change: u8, remove: bool| {
        let mut entries = vec![
            bytes("lib/x86/a.so", vec![change; size], true),
            bytes("lib/x86/b.so", b"unaltered".to_vec(), true),
            bytes("AndroidManifest.xml", vec![change; size], true),
            dex("classes.dex"),
            bytes("classes2.dex", vec![b'X'; 9000], false),
            bytes("classes3.dex", vec![change; 1200], true),
            dex("classes4.dex"),
            bytes("classes5.dex", b"tail".to_vec(), true),
        ];
        if remove { entries.remove(4); }
        let report = apk::write(&out, entries.clone(), &options).unwrap();
        apk::write(&fresh, entries, &Options { state: None, ..options }).unwrap();
        assert!(std::fs::read(&out).unwrap() == std::fs::read(&fresh).unwrap());
        check_signature(&out);
        report.reused
    };
    assert_eq!(build(103, 1, false), 0);
    assert_eq!(build(103, 2, false), 5);
    assert_eq!(build(104, 3, false), 5);
    assert_eq!(build(112, 4, true), 4);
    assert_eq!(build(103, 1, false), 4);
    // A syntactically valid edit to one remembered signing digest is a miss.
    let mut data = std::fs::read(&state).unwrap();
    let name = br#""chunks":[""#;
    let pos = data.windows(name.len()).position(|b| b == name).unwrap() + name.len();
    data[pos] = if data[pos] == b'0' { b'1' } else { b'0' };
    std::fs::write(&state, data).unwrap();
    assert_eq!(build(103, 2, false), 0);
}

#[test]
fn a_file_changed_just_now_is_read_again() {
    let d = Dir::new();
    let s = signer();
    let (out, state) = (d.join("a.apk"), d.join("a.state"));
    let options = Options { signer: Some(&s), min_sdk: 24, level: 1, threads: 1, state: Some(&state) };
    let entry = |p: &Path| vec![Entry { name: "a".into(), source: Source::File(p.into()), stored: true }];
    for i in 0..20u8 {
        let p = d.file("in", [i; 100]); // the same length and, on a coarse clock, the same time
        apk::write(&out, entry(&p), &options).unwrap();
        let z = Archive::open(&out).unwrap();
        assert_eq!(z.read(&z.entries[0]).unwrap(), [i; 100]);
    }
    std::thread::sleep(std::time::Duration::from_millis(120));
    apk::write(&out, entry(&d.join("in")), &options).unwrap();
    assert_eq!(apk::write(&out, entry(&d.join("in")), &options).unwrap().reused, 1);
}

#[test]
fn errors_say_what_and_where() {
    let d = Dir::new();
    let s = signer();
    let options = |min_sdk| Options { signer: Some(&s), min_sdk, level: 1, threads: 2, state: None };
    let out = d.join("a.apk");
    let e = |entries: Vec<Entry>, min| apk::write(&out, entries, &options(min)).unwrap_err().0;
    assert!(e(vec![], 23).contains("minSdk 23 needs the APK signature v1"));
    let file = d.file("one", "x");
    let twice = vec![bytes("a", *b"x", true), Entry { name: "a".into(), source: Source::File(file.clone()), stored: true }];
    assert!(e(twice, 24).contains("a comes from two places: a generated file and"));
    assert!(e(vec![bytes("../a", *b"", true)], 24).contains("not a valid name"));
    let gone = Entry { name: "a".into(), source: Source::File(d.join("gone")), stored: false };
    assert!(e(vec![gone], 24).contains("gone"));
    assert_eq!(std::fs::read_dir(&*d).unwrap().count(), 1, "temporary files are left");
}

#[test]
fn numbers_dex_files_anew() {
    let d = Dir::new();
    for f in ["a/classes.dex", "a/classes10.dex", "a/classes2.dex", "b/classes.dex"] {
        d.file(f, f);
    }
    let names: Vec<_> = apk::dex_files(&[d.join("a"), d.join("b")], false).unwrap().into_iter().map(|e| (e.name, String::from_utf8(e.source.read().unwrap()).unwrap())).collect();
    let want = [("classes.dex", "a/classes.dex"), ("classes2.dex", "a/classes2.dex"), ("classes3.dex", "a/classes10.dex"), ("classes4.dex", "b/classes.dex")];
    assert!(names.iter().map(|(a, b)| (a.as_str(), b.as_str())).eq(want), "{names:?}");
    d.file("b/other.txt", "x");
    assert!(apk::dex_files(&[d.join("b")], false).is_err());
}

#[test]
fn opens_keystores() {
    let load = |f: &str, store: &str, alias: &str, key: &str| Signer::load(&Path::new("tests/fixtures").join(f), store, alias, key).map(|s| s.fingerprint()).map_err(|e| e.0);
    let jks = load("test.jks", "storepw", "MIXED", "keypass1").unwrap();
    assert_eq!(jks.len(), 95);
    assert_ne!(jks, load("test.pkcs12", "storepw", "Mixed", "storepw").unwrap());
    assert!(load("test.jks", "wrong", "mixed", "keypass1").unwrap_err().contains("the password of the keystore is wrong"));
    assert!(load("test.jks", "storepw", "mixed", "wrong").unwrap_err().contains("the password of the key mixed is wrong"));
    assert!(load("test.jks", "storepw", "other", "x").unwrap_err().ends_with("there is no key with the alias other; the keystore has mixed"));
    assert!(load("test.pkcs12", "wrong", "mixed", "wrong").unwrap_err().contains("the password may be wrong"));
    assert!(load("test.pkcs12", "storepw", "other", "x").unwrap_err().contains("the keystore has mixed"));
}

#[test]
fn makes_the_debug_keystore_once() {
    let d = Dir::new();
    let path = d.join("home/.android/debug.keystore");
    // Several builds start at the same time; all must end up with the same key.
    let prints: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..3).map(|_| s.spawn(|| debug_signer(&path).unwrap().fingerprint())).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(prints.iter().all(|p| *p == prints[0]), "{prints:?}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}
