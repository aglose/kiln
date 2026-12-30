//! The parts that need neither an SDK nor libraries. `tests/build_key.py` does the rest with real builds.
use super::*;
use std::os::unix::fs::symlink;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        let p = std::env::temp_dir().canonicalize().unwrap().join(format!("tandoor-key-test-{}", files::unique()));
        fs::create_dir_all(&p).unwrap();
        Temp(p)
    }
    fn write(&self, name: &str, text: &str) -> PathBuf { let p = self.0.join(name); files::write(&p, text.as_bytes()).unwrap(); p }
    fn git(&self, args: &[&str]) -> String {
        let o = Command::new("git").current_dir(&self.0).args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"]).args(args).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().into()
    }
}
impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn inputs<'a>(root: &'a Path, submodules: &'a [PathBuf]) -> Inputs<'a> {
    Inputs { root, submodules, parts: BTreeMap::new(), said: BTreeMap::new(), also: BTreeSet::new(), unknown: BTreeSet::new() }
}
fn args(l: &[&str]) -> Vec<String> { l.iter().map(|x| x.to_string()).collect() }
fn of(i: &Inputs, part: &str) -> Vec<String> { i.parts.get(part).into_iter().flatten().map(|p| i.name(p)).collect() }

#[test]
fn options_name_one_module_and_refuse_what_they_do_not_know() {
    let o = options(&args(&[":app", "--variant", "release", "--commit", "HEAD~1", "--bundle", "--unsigned", "--json", "--ignore-commit", "--files", "--locked", "--offline"])).unwrap();
    assert_eq!((o.module.as_deref(), o.variant.as_deref(), o.commit.as_deref()), (Some(":app"), Some("release"), Some("HEAD~1")));
    assert!(o.bundle && o.unsigned && o.json && o.ignore_commit && o.files);
    for bad in [&[":app", ":other"][..], &[":app", "--module", ":other"], &["--variant"], &["--commit", "--json"], &["--commit", ""], &["--variant", "a", "--variant", "b"], &["--define", "x=1"]] {
        assert!(options(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn parts_of_a_hash_cannot_run_into_each_other() {
    assert_ne!(hash(["ab", "c"]), hash(["a", "bc"]));
    assert_ne!(hash(["a", ""]), hash(["a"]));
    assert_eq!(hash(["a", "b"]), hash(vec!["a".to_string(), "b".to_string()]));
}

#[test]
fn messages_do_not_name_folders_of_this_machine() {
    let places = [(Some("/w/project".into()), "the project"), (Some("/opt/sdk".into()), "the Android SDK"), (None, "~"), (Some("/".into()), "nothing")];
    assert_eq!(without("/w/project/app/x is bad, /opt/sdk/platforms has none, /w/project too", &places), "app/x is bad, the Android SDK/platforms has none, the project too");
}

#[test]
fn links_count_inside_the_project_and_refuse_a_key_outside() {
    let (t, other) = (Temp::new(), Temp::new());
    t.write("a/one", "1");
    t.write("shared/two", "2");
    symlink("../shared", t.0.join("a/more")).unwrap();
    symlink("one", t.0.join("a/alias")).unwrap();
    let mut i = inputs(&t.0, &[]);
    i.add("p", &t.0.join("a"), None);
    i.add("p", &t.0.join("not/there"), None);
    assert_eq!(of(&i, "p"), ["a/alias", "a/more/two", "a/one"]);
    // The target has to be there, too, in a copy with only these files.
    assert_eq!(i.also, BTreeSet::from([t.0.join("a/one")]));
    assert!(i.unknown.is_empty(), "{:?}", i.unknown);

    other.write("secret", "3");
    for (name, to, why) in [("out", other.0.clone(), "leads out of the project"), ("file", other.0.join("secret"), "leads out of the project"), ("gone", "nowhere".into(), "leads nowhere"), ("up", "..".into(), "leads back")] {
        let link = t.0.join("a").join(name);
        symlink(&to, &link).unwrap();
        let mut i = inputs(&t.0, &[]);
        i.add("p", &t.0.join("a"), None);
        fs::remove_file(&link).unwrap();
        assert!(i.unknown.iter().any(|w| w.contains(why)), "{name}: {:?}", i.unknown);
        assert!(!i.unknown.iter().any(|w| w.contains(&s(&other.0))), "{:?}", i.unknown);
    }
    // A path through a link among the folders above the file.
    symlink(&other.0, t.0.join("behind")).unwrap();
    let mut i = inputs(&t.0, &[]);
    i.add("p", &t.0.join("behind/secret"), None);
    assert!(i.unknown.iter().any(|w| w.contains("leads out of the project")) && i.parts.is_empty());
}

#[test]
fn files_outside_missing_ones_and_submodules_refuse_a_key() {
    let t = Temp::new();
    t.write("lib/sub/file", "1");
    let subs = [t.0.join("lib/sub")];
    for (p, must, why) in [("../x", None, "outside the project"), ("", None, "the whole project"), ("lib", None, "submodule"), ("lib/sub/file", None, "submodule"), ("gone", Some("the tool"), "the tool gone is not there")] {
        let mut i = inputs(&t.0, &subs);
        i.add("p", &t.0.join(p), must);
        assert!(i.unknown.iter().any(|w| w.contains(why)), "{p}: {:?}", i.unknown);
    }
    let r = Command::new("mkfifo").arg(t.0.join("pipe")).status().unwrap();
    assert!(r.success());
    let mut i = inputs(&t.0, &[]);
    i.add("p", &t.0.join("pipe"), None);
    assert!(i.unknown.iter().any(|w| w.contains("neither a file nor a folder")));
}

#[test]
fn options_that_name_files_bring_them_along() {
    let t = Temp::new();
    t.write("m/config/a.conf", "1");
    t.write("top.conf", "1");
    let mut i = inputs(&t.0, &[]);
    for o in ["plugin:x:path=config/a.conf", "-Xfile=top.conf", "-Xjvm-default=all", "a.b.C", "-opt-in=kotlin.Experimental"] { i.named("p", &t.0.join("m"), o); }
    assert_eq!(of(&i, "p"), ["m/config/a.conf", "top.conf"]);
    assert!(i.unknown.is_empty());
}

#[test]
fn keep_rules_with_other_files_refuse_a_key() {
    let t = Temp::new();
    for (text, good) in [("-keep class a.** { *; }\n", true), ("-printmapping out/m.txt\n-dontobfuscate\n", true), ("-include more.pro\n", false), ("@more.pro\n", false), ("-applymapping m.txt\n", false), ("-obfuscationdictionary words\n", false)] {
        let f = t.write("r.pro", text);
        let mut i = inputs(&t.0, &[]);
        rules(&f, &mut i);
        assert_eq!(i.unknown.is_empty(), good, "{text}");
    }
}

#[test]
fn a_commit_is_what_a_new_checkout_has() {
    let t = Temp::new();
    t.git(&["init", "-q", "-b", "main"]);
    t.write(".gitattributes", "*.txt text eol=crlf\n");
    t.write("tandoor.xdl", "project {}\n");
    t.write("a.txt", "one\n");
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", "one"]);
    let sha = t.git(&["rev-parse", "HEAD"]);
    t.write("a.txt", "changed\n");
    t.write("new", "not added\n");
    t.write("local.properties", "x=1\n");
    let index = fs::read(t.0.join(".git/index")).unwrap();
    let temp = {
        let c = Checkout::of(&t.0, "main").unwrap();
        assert_eq!(fs::read_to_string(c.root.join("a.txt")).unwrap(), "one\r\n");
        assert!(!c.root.join("new").exists() && c.root.join("local.properties").is_file() && c.submodules.is_empty());
        assert_eq!(fs::read_to_string(c.root.join(".git/HEAD")).unwrap().trim(), sha);
        c.temp.clone()
    };
    assert!(!temp.exists());
    assert_eq!((fs::read_to_string(t.0.join("a.txt")).unwrap(), fs::read(t.0.join(".git/index")).unwrap()), ("changed\n".into(), index));
    for bad in ["nope", "--help", "HEAD^{tree}"] { assert!(Checkout::of(&t.0, bad).is_err(), "{bad}"); }

    // A submodule has no files in such a checkout, so whoever needs them gets no key.
    let other = Temp::new();
    other.git(&["init", "-q"]);
    other.write("f", "1");
    other.git(&["add", "-A"]);
    other.git(&["commit", "-qm", "one"]);
    t.git(&["submodule", "--quiet", "add", &s(&other.0), "lib/sub"]);
    t.git(&["commit", "-qam", "two"]);
    let c = Checkout::of(&t.0, "HEAD").unwrap();
    assert_eq!(c.submodules, [c.root.join("lib/sub")]);
}
