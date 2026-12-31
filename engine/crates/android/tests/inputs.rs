//! AARs, java resources, native libraries and assets, on small files made here.

mod common;
use common::Dir;
use tandoor_android::apk::{Entry, Source};
use tandoor_android::javares::{self, Input, Scope};
use tandoor_android::packaging::{Rules, APK_EXCLUDES, DEFAULT_MERGES};
use tandoor_android::{aar, assets, native};
use std::path::PathBuf;

const MANIFEST: &[u8] = b"<manifest package=\"a.lib\" xmlns:android=\"http://schemas.android.com/apk/res/android\"/>";

#[test]
fn unpacks_an_aar_once() {
    let d = Dir::new();
    let file = d.zip(
        "x.aar",
        &[
            ("AndroidManifest.xml", MANIFEST),
            ("res/", b""),
            ("res/values/values.xml", b"<resources/>"),
            ("classes.jar", b"c"),
            ("libs/b.jar", b"b"),
            ("libs/a.jar", b"a"),
            ("jni/x86_64/liba.so", b"so"),
            ("lint.jar", b"not used"),
        ],
    );
    let to = d.join("store/key");
    let a = aar::unpack(&file, &to).unwrap();
    assert_eq!(a.package, "a.lib");
    assert_eq!(a.jars, [to.join("classes.jar"), to.join("libs/a.jar"), to.join("libs/b.jar")]);
    assert!(a.res.is_some() && a.jni.is_some() && a.assets.is_none() && a.r_txt.is_none() && a.proguard.is_none());
    assert!(!to.join("lint.jar").exists());
    // The second time the AAR is not even read, and nothing temporary is left.
    std::fs::remove_file(&file).unwrap();
    aar::unpack(&file, &to).unwrap();
    assert_eq!(std::fs::read_dir(d.join("store")).unwrap().count(), 1);
}

#[test]
fn many_builds_unpack_the_same_aar() {
    let d = Dir::new();
    let file = d.zip("x.aar", &[("AndroidManifest.xml", MANIFEST), ("classes.jar", &[7; 100_000])]);
    std::thread::scope(|s| {
        let all: Vec<_> = (0..8).map(|_| s.spawn(|| aar::unpack(&file, &d.join("store/key")).unwrap())).collect();
        for t in all {
            assert_eq!(std::fs::metadata(&t.join().unwrap().jars[0]).unwrap().len(), 100_000);
        }
    });
    assert_eq!(std::fs::read_dir(d.join("store")).unwrap().count(), 1);
}

#[test]
fn refuses_paths_that_leave_the_folder() {
    let d = Dir::new();
    for bad in ["../evil", "res/../../evil", "/etc/evil", "res\\..\\evil", "C:evil", "res//x", "a/./b"] {
        let file = d.zip("x.aar", &[("AndroidManifest.xml", MANIFEST), (bad, b"x")]);
        let e = aar::unpack(&file, &d.join("store/key")).unwrap_err().0;
        assert!(e.contains("x.aar") && e.contains("not allowed"), "{bad}: {e}");
    }
    // A symbolic link: the unix mode is in the upper half of the attributes, 38 bytes into the directory record.
    let file = d.zip("x.aar", &[("AndroidManifest.xml", MANIFEST), ("res/link", b"/etc")]);
    let mut data = std::fs::read(&file).unwrap();
    let at = data.windows(8).rposition(|w| w == b"res/link").unwrap() - 46;
    data[at + 40..at + 42].copy_from_slice(&0o120777u16.to_le_bytes());
    std::fs::write(&file, data).unwrap();
    assert!(aar::unpack(&file, &d.join("store/key")).unwrap_err().0.contains("res/link is a link"));
    assert!(!d.join("store/key").exists() && !d.join("evil").exists());
}

#[test]
fn a_damaged_or_wrong_aar_leaves_nothing() {
    let d = Dir::new();
    let file = d.zip("x.aar", &[("AndroidManifest.xml", MANIFEST), ("classes.jar", b"hello")]);
    let mut data = std::fs::read(&file).unwrap();
    let at = data.windows(5).position(|w| w == b"hello").unwrap();
    data[at] ^= 1;
    std::fs::write(&file, data).unwrap();
    assert!(aar::unpack(&file, &d.join("store/key")).unwrap_err().0.contains("the content of the entry classes.jar is damaged"));
    let file = d.zip("y.aar", &[("classes.jar", b"hello")]);
    assert!(aar::unpack(&file, &d.join("store/key")).unwrap_err().0.contains("AndroidManifest.xml is missing"));
    let file = d.file("z.aar", b"this is not a zip file at all, not even nearly");
    assert!(aar::unpack(&file, &d.join("store/key")).unwrap_err().0.contains("no end record"));
    assert_eq!(std::fs::read_dir(d.join("store")).unwrap().count(), 0);
}

fn rules() -> Rules {
    Rules::new(&["/first.txt"], DEFAULT_MERGES, &["/META-INF/LICENSE"]).unwrap().exclude(APK_EXCLUDES).unwrap()
}

fn input(path: &std::path::Path, scope: Scope) -> Input {
    Input { path: path.into(), scope }
}

fn texts(entries: &[Entry]) -> Vec<(String, String)> {
    entries.iter().map(|e| (e.name.clone(), String::from_utf8(e.source.read().unwrap()).unwrap())).collect()
}

fn pairs(l: &[(&str, &str)]) -> Vec<(String, String)> {
    l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn merges_java_resources() {
    let d = Dir::new();
    let one = d.zip(
        "one.jar",
        &[
            ("a/A.class", b"x"),
            ("META-INF/LICENSE", b"x"),
            ("META-INF/one.kotlin_module", b"x"),
            ("META-INF/services/S", b"one.Impl"),
            ("first.txt", b"1"),
            ("own.txt", b"lib"),
        ],
    );
    let two = d.zip("two.jar", &[("META-INF/services/S", b"two.Impl\n"), ("first.txt", b"2"), ("own.txt", b"lib2"), ("lib/x86/a.so", b"x")]);
    d.file("app/own.txt", "app");
    d.file("app/.git/config", "x");
    // The app is given last, but its files still win; the same jar twice is one input.
    let inputs = [input(&one, Scope::Library), input(&two, Scope::Library), input(&one, Scope::Library), input(&d.join("app"), Scope::App)];
    let m = javares::merge(&inputs, &rules(), &[], 2).unwrap();
    assert_eq!(texts(&m.entries), pairs(&[("META-INF/services/S", "one.Impl\ntwo.Impl\n"), ("first.txt", "1"), ("own.txt", "app")]));
    assert!(m.warnings.len() == 1 && m.warnings[0].starts_with("own.txt: the app's own file"), "{:?}", m.warnings);
    // Without the app's file the two libraries are in conflict, and the message names both.
    let e = javares::merge(&inputs[..2], &rules(), &[], 2).err().unwrap().0;
    assert!(e.contains("2 files want to be own.txt") && e.contains("one.jar!/own.txt") && e.contains("two.jar!/own.txt") && e.contains("pickFirsts"), "{e}");
    let missing = javares::merge(&[input(&d.join("no.jar"), Scope::Library)], &rules(), &[], 1).err().unwrap().0;
    assert!(missing.contains("no.jar"));
}

#[test]
fn merges_native_libraries() {
    let d = Dir::new();
    d.file("one/x86/liba.so", "a");
    d.file("one/x86/libc.so", "same");
    d.file("one/arm64-v8a/liba.so", "arm");
    d.file("one/x86/readme.txt", "x");
    let jar = d.zip("two.jar", &[("lib/x86/libc.so", b"same"), ("lib/x86/libj.so", b"j"), ("other/x86/libz.so", b"z")]);
    let inputs = [input(&d.join("one"), Scope::Library), input(&jar, Scope::Library)];
    let none = Rules::new::<&str>(&[], &[], &[]).unwrap();
    let abis = ["x86".to_string()];
    let o = native::Options { abis: &abis, compressed: false, threads: 2 };
    let m = native::merge(&inputs, &none, &o).unwrap();
    assert_eq!(texts(&m.entries), pairs(&[("lib/x86/liba.so", "a"), ("lib/x86/libc.so", "same"), ("lib/x86/libj.so", "j")]));
    assert!(m.entries.iter().all(|e| e.stored) && m.warnings.is_empty());
    let all = native::merge(&inputs, &none, &native::Options { abis: &[], compressed: true, threads: 1 }).unwrap();
    assert!(all.entries.len() == 4 && all.entries.iter().all(|e| !e.stored));

    d.file("three/x86/liba.so", "other");
    let clash = [input(&d.join("one"), Scope::Library), input(&d.join("three"), Scope::Library)];
    assert!(native::merge(&clash, &none, &o).err().unwrap().0.contains("2 different files want to be lib/x86/liba.so"));
    let first = Rules::new(&["**/liba.so"], &[], &[]).unwrap();
    assert_eq!(texts(&native::merge(&clash, &first, &o).unwrap().entries)[0].1, "a");
    let own = [clash[0].clone(), input(&d.join("three"), Scope::App)];
    let m = native::merge(&own, &none, &o).unwrap();
    assert!(texts(&m.entries)[0].1 == "other" && m.warnings.len() == 1);
}

#[test]
fn one_scan_keeps_java_and_native_precedence_and_apk_bytes() {
    use tandoor_android::apk;
    let d = Dir::new();
    let a = d.zip("a.jar", &[
        ("lib/x86/first.so", b"a"), ("lib/arm64-v8a/skip.so", b"arm"),
        ("first.txt", b"a"), ("META-INF/services/S", b"A"), ("Model.CLASS", b"class"),
    ]);
    let b = d.zip("b.jar", &[
        ("lib/x86/first.so", b"b"), ("lib/x86/b.SO", b"native"),
        ("first.txt", b"b"), ("META-INF/services/S", b"B"), ("own.txt", b"jar"),
    ]);
    d.file("resources/own.txt", "app");
    d.file("jni/x86/only.so", "project");
    d.file("jni/ignored.txt", "not a Java resource");
    let libs = [input(&a, Scope::Library), input(&b, Scope::Library), input(&d.join("jni"), Scope::Module)];
    let java = [input(&b, Scope::Library), input(&a, Scope::Library), input(&a, Scope::App),
                input(&d.join("resources"), Scope::App)];
    let nr = Rules::new(&["**/first.so"], &[], &[]).unwrap();
    let abis = ["x86".to_string()];
    let stored = [".txt".to_string()];
    let signer = tandoor_android::sign::Signer::load(
        std::path::Path::new("tests/fixtures/test.pkcs12"), "storepw", "mixed", "storepw",
    ).unwrap();
    let pack = |file: &str, mut n: Vec<Entry>, j: Vec<Entry>| {
        n.extend(j);
        let out = d.join(file);
        apk::write(&out, n, &apk::Options { signer: Some(&signer), min_sdk: 28, level: apk::DEBUG_LEVEL, threads: 2, state: None }).unwrap();
        std::fs::read(out).unwrap()
    };
    let cache = Default::default();
    for (threads, dirs) in [(1, None), (3, Some(&cache)), (1, Some(&cache))] {
        let opts = native::Options { abis: &abis, compressed: false, threads };
        let (n, j) = if dirs.is_some() {
            native::merge_with_directories(&libs, &nr, &opts, &java, &rules(), &stored, dirs)
        } else {
            native::merge_with_java(&libs, &nr, &opts, &java, &rules(), &stored)
        }.unwrap();
        assert_eq!(texts(&n.entries), pairs(&[("lib/x86/b.SO", "native"), ("lib/x86/first.so", "a"), ("lib/x86/only.so", "project")]));
        assert_eq!(texts(&j.entries), pairs(&[("META-INF/services/S", "B\nA"), ("first.txt", "b"), ("own.txt", "app")]));
        assert!(matches!((&n.entries[0].source, &j.entries[1].source),
                         (Source::Zip(x, _), Source::Zip(y, _)) if std::sync::Arc::ptr_eq(x, y)));
        let old_n = native::merge(&libs, &nr, &opts).unwrap();
        let old_j = javares::merge(&java, &rules(), &stored, threads).unwrap();
        assert_eq!(n.warnings, old_n.warnings);
        assert_eq!(j.warnings, old_j.warnings);
        assert_eq!(pack("shared.apk", n.entries, j.entries), pack("separate.apk", old_n.entries, old_j.entries));
    }
}

#[test]
fn cached_directories_still_validate_the_current_jar() {
    let d = Dir::new();
    let path = d.zip("lib.jar", &[("Test.class", b"c"), ("lib/x86/lib.so", b"x"), ("name", b"one")]);
    let original = std::fs::read(&path).unwrap();
    let inputs = [input(&path, Scope::Library)];
    let cache = Default::default();
    let read = |abis: &[String]| {
        let opts = native::Options { abis, compressed: false, threads: 2 };
        native::merge_with_directories(&inputs, &rules(), &opts, &inputs, &rules(), &[], Some(&cache))
    };
    let (n, j) = read(&["arm64-v8a".into()]).unwrap();
    assert!(n.entries.is_empty());
    assert_eq!(texts(&j.entries), pairs(&[("name", "one")]));
    let (n, j) = read(&[]).unwrap();
    assert_eq!(texts(&n.entries), pairs(&[("lib/x86/lib.so", "x")]));
    assert_eq!(texts(&j.entries), pairs(&[("name", "one")]));

    // Same name and length, different bytes. Replacing the file must not
    // affect existing readers or silently supply the old data to new ones.
    let other = d.zip("new.jar", &[("Test.class", b"c"), ("lib/x86/lib.so", b"x"), ("name", b"two")]);
    std::fs::rename(other, &path).unwrap();
    assert_eq!(texts(&read(&[]).unwrap().1.entries), pairs(&[("name", "two")]));
    assert_eq!(texts(&j.entries), pairs(&[("name", "one")]));

    // A directory hit still reads and verifies the current local data.
    let mut damaged = original.clone();
    let pos = damaged.windows(3).position(|b| b == b"one").unwrap();
    damaged[pos] ^= 1;
    std::fs::write(&path, damaged).unwrap();
    assert!(read(&[]).unwrap().1.entries[0].source.read().unwrap_err().0.contains("damaged"));

    // A changed end record with the very same directory must be checked.
    let mut wrong_count = original.clone();
    let end = wrong_count.len() - 22;
    wrong_count[end + 8..end + 12].copy_from_slice(&[2, 0, 2, 0]);
    std::fs::write(&path, wrong_count).unwrap();
    assert!(read(&[]).err().unwrap().0.contains("directory length"));
    // Do not prune even a discarded class before validating its ZIP flags.
    let mut encrypted = original;
    let central = encrypted.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
    encrypted[central + 8] |= 1;
    std::fs::write(&path, encrypted).unwrap();
    assert!(read(&[]).err().unwrap().0.contains("Test.class is encrypted"));
    std::fs::remove_file(&path).unwrap();
    assert!(read(&[]).err().unwrap().0.contains("lib.jar"));
}

#[test]
fn layers_assets() {
    use std::io::Write;
    let d = Dir::new();
    d.file("lib/a.json", "lib");
    d.file("lib/fonts/b.ttf", "font");
    d.file("lib/_hidden/c", "x");
    d.file("app/a.json", "app");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(b"unpacked").unwrap();
    d.file("app/data.bin.gz", gz.finish().unwrap());
    let layers: Vec<PathBuf> = ["lib", "none", "app"].iter().map(|l| d.join(l)).collect();
    let e = assets::merge(&layers, &[]).unwrap();
    assert_eq!(texts(&e), pairs(&[("assets/a.json", "app"), ("assets/data.bin", "unpacked"), ("assets/fonts/b.ttf", "font")]));
    assert!(matches!(&e[0].source, Source::File(p) if p.ends_with("app/a.json")));
    d.file("app/data.bin", "clash");
    assert!(assets::merge(&layers, &[]).unwrap_err().0.contains("have the same name in the app"));
}

#[test]
fn deterministic_generated_asset_copy_and_staging() {
    let d = Dir::new();
    d.file("patches/second.json", "{\"value\":2}\n");
    d.file("patches/first.json", "{\"value\":1}\n");
    d.file("tree/keep/a.json", "a");
    d.file("tree/skip/b.json", "b");
    d.file("tree/keep/notes.txt", "txt");
    d.file("dup/second.json", "dup");

    let spec = assets::CopySpec {
        sources: vec![d.join("patches/second.json"), d.join("patches/first.json")],
        into: "cfg".into(),
        include: vec![],
        exclude: vec![],
        flatten: false,
    };
    let planned = assets::plan_copy(&spec).unwrap();
    let keys: Vec<_> = planned.keys().map(String::as_str).collect();
    assert_eq!(keys, ["cfg/first.json", "cfg/second.json"]);

    let staged = d.join("out");
    d.file("out/stale/old.json", "stale");
    assets::stage_copy(&staged, &planned).unwrap();
    assert!(!d.join("out/stale").exists());
    let merged = assets::merge(&[staged.clone()], &[]).unwrap();
    assert_eq!(texts(&merged), pairs(&[("assets/cfg/first.json", "{\"value\":1}\n"), ("assets/cfg/second.json", "{\"value\":2}\n")]));

    // Updating a file and staging again matches a clean staging directory byte for byte.
    d.file("patches/second.json", "{\"value\":42}\n");
    assets::stage_copy(&staged, &planned).unwrap();
    let clean = d.join("clean");
    assets::stage_copy(&clean, &planned).unwrap();
    assert_eq!(texts(&assets::merge(&[staged.clone()], &[]).unwrap()), texts(&assets::merge(&[clean], &[]).unwrap()));

    // Directory filtering + flatten (including Ant single-star, trailing-slash, and ** patterns).
    d.file("tree/root.json", "r");
    d.file("tree/root.tmp", "tmp");
    d.file("tree/keep/deep/nested.json", "n");
    let tree_spec = assets::CopySpec {
        sources: vec![d.join("tree")],
        into: String::new(),
        include: vec!["**/*.json".into()],
        exclude: vec!["skip/".into(), "keep/**/nested.json".into()],
        flatten: true,
    };
    let tree_plan = assets::plan_copy(&tree_spec).unwrap();
    assert_eq!(tree_plan.keys().map(String::as_str).collect::<Vec<_>>(), ["a.json", "root.json"]);

    // Single-star root-only include and exclude patterns match Gradle CopySpec Ant semantics.
    let root_only = assets::CopySpec {
        sources: vec![d.join("tree")],
        into: String::new(),
        include: vec!["*.json".into(), "*.tmp".into()],
        exclude: vec!["*.tmp".into()],
        flatten: false,
    };
    let root_plan = assets::plan_copy(&root_only).unwrap();
    assert_eq!(root_plan.keys().map(String::as_str).collect::<Vec<_>>(), ["root.json"]);

    // Single file with single-star include pattern also matches.
    let single_file = assets::CopySpec {
        sources: vec![d.join("patches/first.json")],
        into: String::new(),
        include: vec!["*.json".into()],
        exclude: vec!["*.tmp".into()],
        flatten: false,
    };
    assert_eq!(assets::plan_copy(&single_file).unwrap().keys().map(String::as_str).collect::<Vec<_>>(), ["first.json"]);

    // Empty plan cleans the destination folder completely.
    assets::stage_copy(&staged, &std::collections::BTreeMap::new()).unwrap();
    assert!(!staged.exists());

    // Duplicate outputs, missing inputs, and path traversal are refused loudly.
    let dup = assets::CopySpec { sources: vec![d.join("patches/second.json"), d.join("dup/second.json")], ..Default::default() };
    assert!(assets::plan_copy(&dup).unwrap_err().0.contains("duplicate generated asset"));
    let missing = assets::CopySpec { sources: vec![d.join("does-not-exist.json")], ..Default::default() };
    assert!(assets::plan_copy(&missing).unwrap_err().0.contains("missing generated asset input"));
    let bad_into = assets::CopySpec { sources: vec![d.join("patches/first.json")], into: "../escape".into(), ..Default::default() };
    assert!(assets::plan_copy(&bad_into).unwrap_err().0.contains("invalid generated asset destination"));
}
