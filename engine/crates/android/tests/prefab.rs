//! Prefab packages, made here. The expected files are what Google's `prefab` 2.1 writes for the same packages.

mod common;
use common::Dir;
use tandoor_android::prefab::{self, Package, Want};
use std::path::PathBuf;

const HEAD: &str = r#"{"schema_version":2,"name":"base","version":"1.2.3","dependencies":[]}"#;
const ARM: Want = Want { abi: "arm64-v8a", api: 24, stl: "c++_shared", ndk: 27 };

fn abi(abi: &str, api: i64, ndk: i64, stl: &str, fixed: bool) -> String {
    format!(r#"{{"abi":"{abi}","api":{api},"ndk":{ndk},"stl":"{stl}","static":{fixed}}}"#)
}

fn package(d: &Dir, name: &str, files: &[(&str, &str)]) -> Package {
    for (f, t) in files {
        d.file(&format!("{name}/prefab/{f}"), t);
    }
    prefab::load(&d.join(name)).unwrap().unwrap()
}

/// A shared library, a static one that brings headers of a third module, and one that needs another package.
fn two(d: &Dir) -> Vec<Package> {
    let base = package(
        d,
        "base",
        &[
            ("prefab.json", HEAD),
            ("modules/.DS_Store/x", ""),
            ("modules/shared/module.json", r#"{"export_libraries":["-llog","//base:head"],"android":{"library_name":"libother"}}"#),
            ("modules/shared/include/s.h", ""),
            ("modules/shared/libs/android.arm64-v8a/abi.json", &abi("arm64-v8a", 21, 25, "c++_shared", false)),
            ("modules/shared/libs/android.arm64-v8a/libother.so", ""),
            ("modules/shared/libs/android.x86/abi.json", &abi("x86", 21, 25, "c++_shared", false)),
            ("modules/shared/libs/android.x86/libother.so", ""),
            ("modules/fixed/module.json", r#"{"export_libraries":[":head"]}"#),
            ("modules/fixed/libs/android.arm64-v8a/abi.json", &abi("arm64-v8a", 21, 25, "c++_static", true)),
            ("modules/fixed/libs/android.arm64-v8a/libfixed.a", ""),
            ("modules/fixed/libs/android.arm64-v8a/include/own.h", ""),
            ("modules/head/include/h.h", ""),
        ],
    );
    let user = package(
        d,
        "user",
        &[
            ("prefab.json", r#"{"schema_version":1,"name":"user","dependencies":["base"]}"#),
            ("modules/uses/module.json", r#"{"export_libraries":["//base:shared","-lm"]}"#),
            ("modules/uses/libs/android.arm64-v8a/abi.json", r#"{"abi":"arm64-v8a","api":21,"ndk":25,"stl":"none"}"#),
            ("modules/uses/libs/android.arm64-v8a/libuses.a", ""),
        ],
    );
    vec![base, user]
}

#[test]
fn writes_what_cmake_finds() {
    let d = Dir::new();
    let made = prefab::cmake(&two(&d), &ARM).unwrap();
    let (base, user) = (d.join("base/prefab/modules"), d.join("user/prefab/modules"));
    let at = "lib/aarch64-linux-android/cmake";
    assert_eq!(made.files.keys().collect::<Vec<_>>(), [&format!("{at}/base/baseConfig.cmake"), &format!("{at}/base/baseConfigVersion.cmake"), &format!("{at}/user/userConfig.cmake")]);
    let (b, u) = (base.display(), user.display());
    assert_eq!(
        made.files[&format!("{at}/base/baseConfig.cmake")],
        format!(
            r#"if(NOT TARGET base::fixed)
add_library(base::fixed STATIC IMPORTED)
set_target_properties(base::fixed PROPERTIES
    IMPORTED_LOCATION "{b}/fixed/libs/android.arm64-v8a/libfixed.a"
    INTERFACE_INCLUDE_DIRECTORIES "{b}/fixed/libs/android.arm64-v8a/include"
    INTERFACE_LINK_LIBRARIES "base::head"
)
endif()

if(NOT TARGET base::head)
add_library(base::head INTERFACE IMPORTED)
set_target_properties(base::head PROPERTIES
    INTERFACE_INCLUDE_DIRECTORIES "{b}/head/include"
    INTERFACE_LINK_LIBRARIES ""
)
endif()

if(NOT TARGET base::shared)
add_library(base::shared SHARED IMPORTED)
set_target_properties(base::shared PROPERTIES
    IMPORTED_LOCATION "{b}/shared/libs/android.arm64-v8a/libother.so"
    INTERFACE_INCLUDE_DIRECTORIES "{b}/shared/include"
    INTERFACE_LINK_LIBRARIES "-llog;base::head"
)
endif()

"#
        )
    );
    // No include folder: CMake would stop at one that is not there.
    assert_eq!(
        made.files[&format!("{at}/user/userConfig.cmake")],
        format!(
            r#"find_package(base REQUIRED CONFIG)

if(NOT TARGET user::uses)
add_library(user::uses STATIC IMPORTED)
set_target_properties(user::uses PROPERTIES
    IMPORTED_LOCATION "{u}/uses/libs/android.arm64-v8a/libuses.a"
    INTERFACE_LINK_LIBRARIES "-lm;base::shared"
)
endif()

"#
        )
    );
    assert!(made.files[&format!("{at}/base/baseConfigVersion.cmake")].starts_with("set(PACKAGE_VERSION 1.2.3)\nif(\"${PACKAGE_VERSION}\" VERSION_LESS \"${PACKAGE_FIND_VERSION}\")\n"));
    assert_eq!((made.shared, made.skipped), (vec![base.join("shared/libs/android.arm64-v8a/libother.so")], vec![]));
    // The NDK before r19 does not tell CMake the processor.
    assert!(prefab::cmake(&two(&Dir::new()), &Want { ndk: 18, ..ARM }).unwrap().files.contains_key("baseConfig.cmake"));
}

#[test]
fn writes_what_ndk_build_imports() {
    let d = Dir::new();
    let made = prefab::ndk_build(&two(&d), &ARM).unwrap();
    let (b, u) = (d.join("base/prefab/modules"), d.join("user/prefab/modules"));
    let (b, u) = (b.display(), u.display());
    assert_eq!(
        made.files["base/Android.mk"],
        format!(
            r#"LOCAL_PATH := $(call my-dir)

ifeq ($(TARGET_ARCH_ABI),arm64-v8a)

include $(CLEAR_VARS)
LOCAL_MODULE := fixed
LOCAL_SRC_FILES := {b}/fixed/libs/android.arm64-v8a/libfixed.a
LOCAL_EXPORT_C_INCLUDES := {b}/fixed/libs/android.arm64-v8a/include
LOCAL_EXPORT_SHARED_LIBRARIES :=
LOCAL_EXPORT_STATIC_LIBRARIES := head
LOCAL_EXPORT_LDLIBS :=
include $(PREBUILT_STATIC_LIBRARY)

include $(CLEAR_VARS)
LOCAL_MODULE := head
LOCAL_EXPORT_C_INCLUDES := {b}/head/include
LOCAL_EXPORT_SHARED_LIBRARIES :=
LOCAL_EXPORT_STATIC_LIBRARIES :=
LOCAL_EXPORT_LDLIBS :=
include $(BUILD_STATIC_LIBRARY)

include $(CLEAR_VARS)
LOCAL_MODULE := shared
LOCAL_SRC_FILES := {b}/shared/libs/android.arm64-v8a/libother.so
LOCAL_EXPORT_C_INCLUDES := {b}/shared/include
LOCAL_EXPORT_SHARED_LIBRARIES :=
LOCAL_EXPORT_STATIC_LIBRARIES := head
LOCAL_EXPORT_LDLIBS := -llog
include $(PREBUILT_SHARED_LIBRARY)

endif  # arm64-v8a

"#
        )
    );
    assert_eq!(
        made.files["user/Android.mk"],
        format!(
            r#"LOCAL_PATH := $(call my-dir)

ifeq ($(TARGET_ARCH_ABI),arm64-v8a)

include $(CLEAR_VARS)
LOCAL_MODULE := uses
LOCAL_SRC_FILES := {u}/uses/libs/android.arm64-v8a/libuses.a
LOCAL_EXPORT_C_INCLUDES := {u}/uses/include
LOCAL_EXPORT_SHARED_LIBRARIES := shared
LOCAL_EXPORT_STATIC_LIBRARIES :=
LOCAL_EXPORT_LDLIBS := -lm
include $(PREBUILT_STATIC_LIBRARY)

endif  # arm64-v8a

$(call import-module,prefab/base)
"#
        )
    );
}

#[test]
fn leaves_out_what_does_not_fit_and_says_why() {
    let one = |library: &str, name: &str, want: Want| {
        let d = Dir::new();
        let p = package(&d, "p", &[("prefab.json", HEAD), ("modules/m/libs/android.a/abi.json", library), (&format!("modules/m/libs/android.a/{name}"), "")]);
        let (c, n) = (prefab::cmake(std::slice::from_ref(&p), &want).unwrap(), prefab::ndk_build(&[p], &want).unwrap());
        assert_eq!(c.skipped, n.skipped);
        assert_eq!(c.skipped.is_empty(), n.files["base/Android.mk"].contains("LOCAL_MODULE"));
        c.skipped.join("\n")
    };
    let with = |stl| Want { stl, ..ARM };
    assert!(one(&abi("x86", 21, 25, "none", false), "libm.so", ARM).contains("base::m fits arm64-v8a:\n  android.a: it is for x86"));
    assert!(one(&abi("arm64-v8a", 26, 25, "none", false), "libm.so", ARM).contains("needs minSdk 26, and this module has 24"));
    // 64 bit starts with Android 5, whatever a package or a module says.
    assert_eq!(one(&abi("arm64-v8a", 16, 25, "none", false), "libm.so", Want { api: 19, ..ARM }), "");
    for (theirs, fixed, ours, fits) in [
        ("none", false, "c++_static", true), ("system", false, "none", true), ("c++_shared", false, "c++_shared", true), ("c++_static", true, "c++_shared", true), ("c++_shared", true, "c++_static", true),
        ("c++_static", false, "c++_shared", false), ("c++_shared", false, "c++_static", false), ("c++_shared", false, "none", false), ("gnustl_shared", false, "c++_shared", false),
    ] {
        let why = one(&abi("arm64-v8a", 21, 25, theirs, fixed), if fixed { "libm.a" } else { "libm.so" }, with(ours));
        assert_eq!(why.is_empty(), fits, "{theirs} {fixed} for {ours}: {why}");
    }
    // What links it goes too, and not half of it.
    let d = Dir::new();
    let made = prefab::ndk_build(&two(&d), &with("c++_static")).unwrap();
    assert_eq!(made.skipped.len(), 2, "{:?}", made.skipped);
    assert!(!made.files["user/Android.mk"].contains("LOCAL_MODULE") && made.shared.is_empty());
}

#[test]
fn takes_the_best_of_several_libraries() {
    let d = Dir::new();
    let files: Vec<(String, String)> = [("old", 21, 27), ("ndk23", 24, 23), ("ndk25", 24, 25), ("new", 30, 25)].iter()
        .flat_map(|(n, api, ndk)| [(format!("modules/m/libs/android.{n}/abi.json"), abi("arm64-v8a", *api, *ndk, "none", false)), (format!("modules/m/libs/android.{n}/libm.so"), String::new())]).collect();
    let mut all: Vec<(&str, &str)> = files.iter().map(|(f, t)| (f.as_str(), t.as_str())).collect();
    all.push(("prefab.json", HEAD));
    let p = [package(&d, "p", &all)];
    for (api, ndk, best) in [(24, 27, "ndk25"), (24, 21, "ndk23"), (23, 21, "old"), (30, 21, "new")] {
        let made = prefab::cmake(&p, &Want { api, ndk, ..ARM }).unwrap();
        assert_eq!(made.shared, [d.join(format!("p/prefab/modules/m/libs/android.{best}/libm.so"))]);
    }
    let e = prefab::cmake(&p, &Want { ndk: 24, ..ARM }).unwrap_err().0;
    assert!(e.contains("cannot tell which") && e.contains("android.ndk23, android.ndk25"), "{e}");
}

#[test]
fn refuses_packages_that_are_wrong() {
    let bad = |files: &[(&str, &str)]| {
        let d = Dir::new();
        for (f, t) in files {
            d.file(&format!("p/prefab/{f}"), t);
        }
        prefab::load(&d.join("p")).unwrap_err().0
    };
    assert!(bad(&[("prefab.json", "{\n\n nonsense")]).contains("prefab.json:3: the JSON"));
    assert!(bad(&[("prefab.json", r#"{"schema_version":3,"name":"a"}"#)]).contains("1 or 2"));
    assert!(bad(&[("prefab.json", r#"{"schema_version":1,"name":"a","version":"1.0-rc1"}"#)]).contains("1.0-rc1"));
    for name in ["", "..", "a b", "a/../b", "$(shell x)", "a\\\")\\nexecute_process("] {
        assert!(bad(&[("prefab.json", &format!(r#"{{"schema_version":1,"name":"{name}"}}"#))]).contains("is not a name"), "{name}");
    }
    for flag in ["", "-l$(shell x)", "a\\\"b", "-l a", "-la;-lb"] {
        assert!(bad(&[("prefab.json", HEAD), ("modules/m/module.json", &format!(r#"{{"export_libraries":["{flag}"]}}"#))]).contains("not allowed"), "{flag}");
    }
    assert!(bad(&[("prefab.json", HEAD), ("modules/m/module.json", r#"{"export_libraries":["//a/b"]}"#)]).contains("names no module"));
    assert!(bad(&[("prefab.json", HEAD), ("modules/m/libs/linux.x86/abi.json", "{}")]).contains("only knows libraries for Android"));
    assert!(bad(&[("prefab.json", HEAD), ("modules/m/libs/android.x86/abi.json", r#"{"abi":"x86","api":21,"stl":"none"}"#)]).contains("ndk is missing"));
    let old = HEAD.replace('2', "1");
    assert!(bad(&[("prefab.json", &old), ("modules/m/libs/android.x86/abi.json", r#"{"abi":"x86","api":21,"ndk":21,"stl":"none"}"#)]).contains("neither libm.a nor libm.so"));

    let d = Dir::new();
    let mut p = two(&d);
    let user = p.pop().unwrap();
    assert!(prefab::cmake(&[user], &ARM).unwrap_err().0.contains("user needs base"));
    p.push(p[0].clone());
    assert!(prefab::cmake(&p, &ARM).unwrap_err().0.contains("two libraries bring a Prefab package base"));
    let other = package(&d, "other", &[("prefab.json", &HEAD.replace("base", "other")), ("modules/head/include/x.h", "")]);
    p[1] = other;
    assert!(prefab::cmake(&p, &ARM).is_ok() && prefab::ndk_build(&p, &ARM).unwrap_err().0.contains("both have a module head"));
}

#[test]
fn unpacks_only_its_own_part() {
    let d = Dir::new();
    let unpack = |name: &str, entries: &[(&str, &[u8])]| {
        let (file, to) = (d.zip(&format!("{name}.aar"), entries), d.join(name));
        std::fs::create_dir_all(&to).unwrap();
        prefab::unpack(&file, &to).map(|()| to)
    };
    let to: PathBuf = unpack("a", &[("classes.jar", b"c"), ("prefab/", b""), ("prefab/prefab.json", HEAD.as_bytes()), ("prefab/modules/m/include/m.h", b"h")]).unwrap();
    assert_eq!(std::fs::read(to.join("prefab/modules/m/include/m.h")).unwrap(), b"h");
    assert!(!to.join("classes.jar").exists());
    assert_eq!(prefab::load(&to).unwrap().unwrap().name, "base");
    assert!(prefab::load(&unpack("b", &[("classes.jar", b"c")]).unwrap()).unwrap().is_none());
    assert!(unpack("c", &[("prefab/../../evil", b"x")]).unwrap_err().0.contains("not allowed"));
}
