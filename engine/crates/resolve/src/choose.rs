//! Which variant of a library a module gets: Gradle's matching of attributes, step by step. The steps look as if a simple ranking would do, but for some libraries it gives another file.
use crate::model::*;
use std::{borrow::Cow, collections::{BTreeSet, HashMap}};

/// What a class path asks for.
#[derive(Debug, Clone, Default)]
pub struct Request { pub attributes: Vec<(Text, Text)>, /// For an attribute and its value: what else will do, the best first.
    pub instead: HashMap<(Text, Text), Vec<Text>> }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)] pub enum Use { Compile, Runtime }
impl Request {
    fn of(l: &[(&str, &str)]) -> Request { Request { attributes: l.iter().map(|(k, v)| (Text::from(*k), Text::from(*v))).collect(), instead: HashMap::new() } }
    /// Processors and tools ask for nothing.
    pub fn nothing() -> Request { Request::default() }
    pub fn android(what: Use, build_type: &str, flavors: &[(String, String)]) -> Request {
        let mut r = Request::of(&[(BUILD_TYPE, build_type)]); for (d, f) in flavors { r.attributes.push((format!("{FLAVOR}{d}").into(), f.as_str().into())); }
        r.attributes.extend(Request::of(&[(USAGE, usage(what)), (ENVIRONMENT, "android"), (CATEGORY, "library"), (PLATFORM, "androidJvm")]).attributes); r
    }
    pub fn native(what: Use, target: &str) -> Request {
        let usage = match what { Use::Compile => "kotlin-api", Use::Runtime => "kotlin-runtime" };
        Request::of(&[(CATEGORY, "library"), (USAGE, usage), (PLATFORM, "native"), (NATIVE_TARGET, target)])
    }
    pub fn jvm(what: Use, version: u32) -> Request { Request::of(&[(CATEGORY, "library"), (USAGE, usage(what)), (BUNDLING, "external"), (ENVIRONMENT, "standard-jvm"), (ELEMENTS, if what == Use::Compile { "classes" } else { "jar" }), (JVM, &version.to_string()), (PLATFORM, "jvm")]) }
}
fn usage(u: Use) -> &'static str { match u { Use::Compile => "java-api", Use::Runtime => "java-runtime" } }

const ORDER: [&str; 6] = [CATEGORY, USAGE, JVM, ELEMENTS, BUNDLING, ENVIRONMENT];
fn number(v: &str) -> i64 { v.parse().unwrap_or(0) }

struct Match<'a> { want: &'a [(Text, Text)], instead: &'a HashMap<(Text, Text), Vec<Text>> }
impl Match<'_> {
    fn ok(&self, a: &Text, want: &Text, have: &Text) -> bool {
        want == have || match &**a {
            USAGE => matches!((&**want, &**have), ("java-api", "java-runtime") | ("kotlin-runtime", "kotlin-api") | ("kotlin-api", "kotlin-runtime")), ELEMENTS => matches!(&**want, "classes" | "resources" | "classes+resources") && &**have == "jar", JVM => number(have) <= number(want), ENVIRONMENT => true,
            BUNDLING => matches!((&**want, &**have), ("external", "embedded" | "shadowed") | ("embedded", "shadowed")), PLATFORM => (&**want, &**have) == ("androidJvm", "jvm"),
            _ => self.instead.get(&(a.clone(), want.clone())).is_some_and(|l| l.contains(have)),
        }
    }
    fn prefer<'v>(&self, a: &Text, want: Option<&Text>, have: &BTreeSet<&'v Text>) -> Option<&'v Text> {
        let is = |v: &str| have.iter().copied().find(|x| ***x == *v); if let Some(w) = want.and_then(|w| is(w)) { return Some(w).filter(|_| &**a != JVM).or_else(|| have.iter().copied().max_by_key(|v| number(v))); }
        match (&**a, want.map(|w| &**w)) {
            (CATEGORY, None) => is("library").or_else(|| is("platform")), (USAGE, None | Some("java-api")) => is("java-runtime"), (ELEMENTS, None) => is("jar"), (JVM, _) => have.iter().copied().max_by_key(|v| number(v)), (ENVIRONMENT, _) => is("standard-jvm"),
            (BUNDLING, None) => is("external").or_else(|| is("embedded")), (BUNDLING, Some("external")) => is("embedded"), (PLATFORM, None) if is("androidJvm").is_some() => is("jvm"), (_, None) => None,
            (_, Some(w)) => self.instead.get(&(a.clone(), w.into())).and_then(|l| l.iter().find_map(|v| is(v))),
        }
    }
    fn run(&self, all: &[&Variant], of: &[usize]) -> Vec<usize> {
        let fits = |v: &Variant| { let mut n = 0; for (a, w) in self.want { if let Some(h) = v.get(a) { if !self.ok(a, w, h) { return None; } n += 1; } } Some(n) };
        let found: Vec<(usize, i32)> = of.iter().filter_map(|&i| fits(all[i]).map(|n| (i, n))).collect(); let fit: Vec<usize> = found.iter().map(|x| x.0).collect(); if fit.len() < 2 { return fit; }
        // One that says more than each of the others, and about the same things, wins at once.
        let mut top = found[0]; for &f in &found { if f.1 > top.1 { top = f; } }
        if found.iter().all(|f| f.0 == top.0 || (f.1 != top.1 && self.want.iter().all(|(a, _)| all[f.0].get(a).is_none() || all[top.0].get(a).is_some()))) { return vec![top.0]; }
        let sorted = |l: Vec<&Text>| -> (Vec<Text>, Vec<Text>) { (ORDER.iter().filter_map(|o| l.iter().find(|a| ****a == **o)).map(|a| (*a).clone()).collect(), l.iter().filter(|a| !ORDER.contains(&&****a)).map(|a| (*a).clone()).collect()) };
        let mut rest = fit.clone(); let values = |a: &Text, l: &[usize]| -> BTreeSet<Text> { l.iter().filter_map(|&i| all[i].get(a)).cloned().collect() };
        let narrow = |rest: &mut Vec<usize>, a: &Text, from: &[usize], want: Option<&Text>| { let v = values(a, from); if v.is_empty() || (want.is_some() && v.len() < 2) { return; } if let Some(p) = self.prefer(a, want, &v.iter().collect()) { rest.retain(|&i| all[i].get(a) == Some(p)); } };
        let (first, then) = sorted(self.want.iter().map(|x| &x.0).collect()); let wanted = |a: &Text| self.want.iter().find(|x| x.0 == *a).map(|x| &x.1);
        for a in &first { narrow(&mut rest, a, &fit, wanted(a)); match rest.len() { 0 => return fit, 1 => return rest, _ => {} } }
        for a in &then { narrow(&mut rest, a, &fit, wanted(a)); if rest.is_empty() { return fit; } } if rest.len() == 1 { return rest; }
        let mut more: Vec<&Text> = vec![]; for &i in of { for (a, _) in &all[i].attributes { if wanted(a).is_none() && !more.contains(&a) { more.push(a); } } }
        let (first, then) = sorted(more.clone()); for a in &first { let from = rest.clone(); narrow(&mut rest, a, &from, None); match rest.len() { 0 => return fit, 1 => return rest, _ => {} } }
        let from = rest.clone(); for a in &then { narrow(&mut rest, a, &from, None); if rest.is_empty() { return fit; } }
        if rest.len() > 1 && !self.want.is_empty() { for a in more { if of.iter().any(|&i| all[i].get(a).is_none()) { rest.retain(|&i| all[i].get(a).is_none()); if rest.is_empty() { break; } } } }
        if rest.is_empty() { fit } else { rest }
    }
}

/// The place of the variant in the list. `extra` is what the dependency itself asks for.
pub fn choose(id: &Id, variants: &[Variant], request: &Request, extra: &[(Text, Text)], capabilities: &[Id], classifier: Option<&str>) -> Result<usize, String> {
    let mut want = Cow::Borrowed(&request.attributes); for (k, v) in extra { let w = want.to_mut(); match w.iter_mut().find(|x| x.0 == *k) { Some(x) => x.1 = v.clone(), None => w.push((k.clone(), v.clone())) } }
    let able = |v: &Variant, strict: bool| if capabilities.is_empty() { v.capabilities.is_empty() || (v.capabilities.contains(id) && (!strict || v.capabilities.len() == 1)) }
        else { let own = std::slice::from_ref(id); let c = if v.capabilities.is_empty() { own } else { &v.capabilities[..] }; capabilities.iter().all(|w| c.contains(w)) && (!strict || c.len() == capabilities.len()) };
    let all: Vec<&Variant> = variants.iter().collect(); // Unattributed tools and processors must keep the JVM candidate set.
    let native = want.iter().any(|(a,v)| &**a == PLATFORM && &**v == "native");
    let first: Vec<usize> = (0..all.len()).filter(|&i| able(all[i], false)
        && (native || all[i].get(PLATFORM).map(AsRef::as_ref) != Some("native"))).collect();
    let m = Match { want: &want, instead: &request.instead }; let mut l = m.run(&all, &first);
    if l.len() > 1 { l.retain(|&i| able(all[i], true)); } if l.len() > 1 { l = m.run(&all, &l); }
    if let (true, Some(c)) = (l.len() > 1, classifier) { let end = format!("-{c}."); l.retain(|&i| matches!(&all[i].files, Files::Listed(f) if f.len() == 1 && f[0].1.contains(&end))); }
    let say = |l: &mut dyn Iterator<Item = usize>| l.map(|i| format!("{} ({})", all[i].name, all[i].attributes.iter().filter(|a| want.iter().any(|w| w.0 == a.0)).map(|a| format!("{} {}", short(&a.0), a.1)).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join("; ");
    match l[..] { [i] => Ok(i), [] => Err(format!("nothing in it fits: this module needs {}, it offers {}", want.iter().map(|w| format!("{} {}", short(&w.0), w.1)).collect::<Vec<_>>().join(", "), if all.is_empty() { "nothing for Android or the JVM".into() } else { say(&mut (0..all.len())) })), _ => Err(format!("several things in it fit equally well: {}", say(&mut l.iter().copied()))) }
}
fn short(a: &str) -> &str { a.rsplit(['.', ':']).next().unwrap_or(a) }

#[cfg(test)]
mod tests {
    use super::*;
    fn v(name: &str, a: &[(&str, &str)]) -> Variant { Variant { name: name.into(), attributes: Request::of(a).attributes, capabilities: vec![], deps: vec![], files: Files::None, elsewhere: false, exclude: vec![] } }
    fn pick(l: &[Variant], r: &Request) -> String { match choose(&("g".into(), "n".into()), l, r, &[], &[], None) { Ok(i) => l[i].name.to_string(), Err(e) => e } }
    #[test] fn native_redirects_follow_the_target_and_keep_tools_on_the_jvm() {
        let c = crate::module::parse(br#"{"variants":[
          {"name":"ios","attributes":{"org.jetbrains.kotlin.platform.type":"native","org.jetbrains.kotlin.native.target":"ios_arm64","org.gradle.usage":"kotlin-api"},"available-at":{"group":"g","module":"n-iosarm64","version":"1"}},
          {"name":"mac","attributes":{"org.jetbrains.kotlin.platform.type":"native","org.jetbrains.kotlin.native.target":"macos_arm64","org.gradle.usage":"kotlin-api"}},
          {"name":"runtime","attributes":{"org.jetbrains.kotlin.platform.type":"native","org.jetbrains.kotlin.native.target":"macos_arm64","org.gradle.usage":"kotlin-runtime"}},
          {"name":"tools","attributes":{"org.gradle.usage":"java-runtime"}}]}"#, 0).unwrap();
        assert_eq!(pick(&c.variants, &Request::native(Use::Compile,"ios_arm64")), "ios");
        assert_eq!(&*c.variants[0].deps[0].name, "n-iosarm64");
        assert_eq!(pick(&c.variants, &Request::native(Use::Compile,"macos_arm64")), "mac");
        assert_eq!(pick(&c.variants, &Request::native(Use::Runtime,"macos_arm64")), "runtime");
        assert_eq!(pick(&c.variants, &Request::nothing()), "tools");
        assert!(pick(&c.variants, &Request::native(Use::Compile,"linux_x64")).starts_with("nothing"));
    }
    #[test] fn as_gradle_chooses() {
        let (compile, run) = (Request::android(Use::Compile, "debug", &[]), Request::android(Use::Runtime, "debug", &[])); let (jc, jr) = (Request::jvm(Use::Compile, 17), Request::jvm(Use::Runtime, 17)); let none = Request::nothing();
        // The kind of build that is only there for some.
        let l = [v("debug", &[(CATEGORY, "library"), (USAGE, "java-api"), (PLATFORM, "androidJvm"), (BUILD_TYPE, "debug"), (ELEMENTS, "aar")]), v("release", &[(CATEGORY, "library"), (USAGE, "java-api"), (PLATFORM, "androidJvm"), (ELEMENTS, "aar")]), v("releaseRuntime", &[(CATEGORY, "library"), (USAGE, "java-runtime"), (PLATFORM, "androidJvm"), (ELEMENTS, "aar")])];
        assert_eq!(pick(&l, &compile), "debug"); assert_eq!(pick(&l, &Request::android(Use::Compile, "staging", &[])), "release"); assert!(pick(&l, &jc).starts_with("nothing in it fits"));
        // Android and the JVM in one library, told apart by the environment.
        let l = [v("androidApi", &[(USAGE, "java-api"), (ENVIRONMENT, "android"), (PLATFORM, "jvm"), (ELEMENTS, "aar")]), v("androidRuntime", &[(USAGE, "java-runtime"), (ENVIRONMENT, "android"), (PLATFORM, "jvm"), (ELEMENTS, "aar")]), v("desktopApi", &[(USAGE, "java-api"), (ENVIRONMENT, "standard-jvm"), (PLATFORM, "jvm"), (ELEMENTS, "jar")]), v("desktopRuntime", &[(USAGE, "java-runtime"), (ENVIRONMENT, "standard-jvm"), (PLATFORM, "jvm"), (ELEMENTS, "jar")])];
        assert_eq!([&compile, &run, &jc, &jr, &none].map(|r| pick(&l, r)), ["androidApi", "androidRuntime", "desktopApi", "desktopRuntime", "desktopRuntime"]);
        // The one that says more wins before the environment is looked at.
        let l = [v("jvm", &[(CATEGORY, "library"), (USAGE, "java-runtime"), (ENVIRONMENT, "standard-jvm"), (PLATFORM, "jvm")]), v("android", &[(CATEGORY, "library"), (USAGE, "java-runtime"), (ENVIRONMENT, "android"), (PLATFORM, "jvm"), (ELEMENTS, "jar")])]; assert_eq!(pick(&l, &jr), "android"); assert_eq!(pick(&l, &none), "android"); assert_eq!(pick(&l, &run), "android");
        let mut l = vec![v("api", &[(USAGE, "java-api")]), v("runtime", &[(USAGE, "java-runtime")]), v("fixtures", &[(USAGE, "java-api")])]; l[2].capabilities.push(("g".into(), "n-test-fixtures".into())); assert_eq!(pick(&l, &compile), "api"); assert_eq!(choose(&("g".into(), "n".into()), &l, &compile, &[], &[("g".into(), "n-test-fixtures".into())], None), Ok(2));
    }
}
