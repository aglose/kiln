//! R classes. That the bytes are those of Android's build was checked against a real app (see
//! examples/gradle_compare.rs); here a small reader makes sure that fields, values and arrays stay right.

mod common;
use common::Dir;
use tandoor_android::zip::Archive;
use tandoor_android::rclass::{app_jar, compile_jar, package_classes};
use tandoor_android::symbols::{Table, Type};

fn table() -> Table {
    let mut t = Table::default();
    t.values.entry(Type::String).or_default().extend([("app_name".into(), 0x7f0a0001), ("b".into(), 0x7f0a0002)]);
    t.values.entry(Type::Attr).or_default().insert("size".into(), 0x7f020000);
    t.styleables.insert("View".into(), vec![("android:text".into(), 0), ("size".into(), 0x7f020000)]);
    t.styleables.insert("Zero".into(), vec![]);
    t
}

/// Field name to constant value, from a class file.
fn fields(class: &[u8], access: usize) -> Vec<(String, Option<u32>)> {
    let u16_at = |i: usize| u16::from_be_bytes([class[i], class[i + 1]]) as usize;
    let mut at = 10;
    let mut constants = vec![0];
    for _ in 1..u16_at(8) {
        constants.push(at);
        at += match class[at] {
            1 => 3 + u16_at(at + 1),
            7 => 3,
            3 | 9 | 10 | 12 => 5,
            t => panic!("constant {t}"),
        };
    }
    let text = |i: usize| String::from_utf8(class[constants[i] + 3..constants[i] + 3 + u16_at(constants[i] + 1)].to_vec()).unwrap();
    at += 8; // access, this, super, interfaces
    let count = u16_at(at);
    at += 2;
    let mut out = Vec::new();
    for _ in 0..count {
        assert_eq!(u16_at(at), access);
        let name = text(u16_at(at + 2));
        let has_value = match text(u16_at(at + 4)).as_str() {
            "I" => true,
            "[I" => false,
            other => panic!("unexpected descriptor {other}"),
        };
        assert_eq!(u16_at(at + 6), usize::from(has_value));
        let value = has_value.then(|| {
            assert_eq!(text(u16_at(at + 8)), "ConstantValue");
            let c = constants[u16_at(at + 14)];
            u32::from_be_bytes(class[c + 1..c + 5].try_into().unwrap())
        });
        out.push((name, value));
        at += if has_value { 16 } else { 8 };
    }
    out
}

#[test]
fn fields_and_order() {
    let mut out = Vec::new();
    package_classes("a.b", &table(), false, &mut out).unwrap();
    let names: Vec<&str> = out.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(names, ["a/b/R$attr.class", "a/b/R$string.class", "a/b/R$styleable.class", "a/b/R.class"]);
    assert_eq!(fields(&out[1].1, 0x0009), [("app_name".into(), Some(0x7f0a0001)), ("b".into(), Some(0x7f0a0002))]);
    let want = [("View".into(), None), ("View_android_text".into(), Some(0)), ("View_size".into(), Some(1)), ("Zero".into(), None)];
    assert_eq!(fields(&out[2].1, 0x0009), want);
    assert!(fields(&out[3].1, 0x0009).is_empty());
    // The platform attribute without an id is read from the platform.
    assert!(out[2].1.windows(14).any(|w| w == b"android/R$attr"));
}

#[test]
fn an_empty_r_class_byte_for_byte() {
    let mut out = Vec::new();
    package_classes("a", &Table::default(), false, &mut out).unwrap();
    let mut want: Vec<u8> = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52, 0, 10];
    want.extend(b"\x01\0\x03a/R\x07\0\x01\x01\0\x10java/lang/Object\x07\0\x03\x01\0\x06<init>\x01\0\x03()V\x0c\0\x05\0\x06\x0a\0\x04\0\x07\x01\0\x04Code");
    want.extend(b"\0\x31\0\x02\0\x04\0\0\0\0\0\x01\0\x02\0\x05\0\x06\0\x01\0\x09\0\0\0\x11\0\x01\0\x01\0\0\0\x05\x2a\xb7\0\x08\xb1\0\0\0\0\0\0");
    assert_eq!(out, [("a/R.class".to_string(), want)]);
}

#[test]
fn linked_field_flags_apply_to_every_package_but_not_compile_stubs() {
    let mut app = table();
    app.styleables.get_mut("View").unwrap()[0].1 = 0x0101014f;
    let mut stub = Table::default();
    stub.values.entry(Type::Attr).or_default().insert("size".into(), 0);
    stub.styleables.insert("View".into(), vec![("android:text".into(), 0), ("size".into(), 0)]);
    let dir = Dir::new();
    let packages = [("app", &stub), ("lib", &stub), ("aar", &stub)];
    let indices = [("View".into(), None), ("View_android_text".into(), Some(0)), ("View_size".into(), Some(1))];
    for (is_final, access) in [(false, 0x0009), (true, 0x0019)] {
        let bytes = app_jar(&packages, &app, is_final).unwrap();
        let jar = Archive::open(&dir.file("R-all.jar", bytes)).unwrap();
        for (package, _) in packages {
            let read = |kind: &str| jar.read_name(&format!("{package}/R${kind}.class")).unwrap().unwrap();
            assert_eq!(fields(&read("attr"), access), [("size".into(), Some(0x7f020000))]);
            let styleable = read("styleable");
            assert_eq!(fields(&styleable, access), indices);
            assert!(styleable.windows(8).any(|w| w == b"<clinit>"));
            assert!(!styleable.windows(14).any(|w| w == b"android/R$attr"));
        }
    }
    let jar = Archive::open(&dir.file("R.jar", compile_jar("lib", &stub, false).unwrap())).unwrap();
    let read = |name| jar.read_name(name).unwrap().unwrap();
    assert_eq!(fields(&read("lib/R$attr.class"), 0x0009), [("size".into(), Some(0))]);
    assert_eq!(fields(&read("lib/R$styleable.class"), 0x0009), indices);
}

#[test]
fn the_app_gives_the_ids() {
    let app = table();
    let mut lib = Table::default();
    lib.values.entry(Type::String).or_default().extend([("b".into(), 0), ("gone".into(), 0)]);
    let mut more = Table::default();
    more.values.entry(Type::String).or_default().insert("app_name".into(), 0);
    let jar = app_jar(&[("lib", &lib), ("empty", &Table::default()), ("lib", &more)], &app, false).unwrap();
    let dir = Dir::new();
    let zip = Archive::open(&dir.file("R-all.jar", jar)).unwrap();
    let names: Vec<&str> = zip.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["lib/R$string.class", "lib/R.class", "empty/R.class"]);
    assert_eq!(fields(&zip.read(&zip.entries[0]).unwrap(), 0x0009), [("app_name".into(), Some(0x7f0a0001)), ("b".into(), Some(0x7f0a0002))]);
    for bad in ["", "a..b", "a/b", ".a"] {
        assert!(compile_jar(bad, &app, false).unwrap_err().0.contains("not a valid package name"));
    }
}
