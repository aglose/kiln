"""Verify CMake stale-timestamp edits rebuild cleanly and match a clean APK byte for byte."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def tandoor(root, *args, env=None, ok=True):
    result = subprocess.run(
        ["tandoor", *args, "--json"],
        cwd=root,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    )
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, report, result.stderr)
    return report


def pick_sdk_tools(sdk):
    ndks = sorted(p.name for p in (sdk / "ndk").iterdir() if p.is_dir()) if (sdk / "ndk").is_dir() else []
    cmakes = sorted(p.name for p in (sdk / "cmake").iterdir() if p.is_dir()) if (sdk / "cmake").is_dir() else []
    assert ndks, f"No NDK found under {sdk / 'ndk'}"
    assert cmakes, f"No CMake found under {sdk / 'cmake'}"
    return ndks[-1], cmakes[-1]


def write_native_sources(cpp_dir, cpp_marker, hdr_marker):
    cpp_dir.mkdir(parents=True, exist_ok=True)
    cmake = cpp_dir / "CMakeLists.txt"
    if not cmake.exists():
        cmake.write_text(
            """cmake_minimum_required(VERSION 3.18.1)
project(demo LANGUAGES CXX)
add_library(demo SHARED native.cpp)
""",
            encoding="utf-8",
        )
    hdr = cpp_dir / "value.h"
    hdr.write_text(
        f'#pragma once\ninline const char* hdr_marker() {{ return "{hdr_marker}"; }}\n',
        encoding="utf-8",
    )
    cpp = cpp_dir / "native.cpp"
    cpp.write_text(
        f"""#include "value.h"
extern "C" const char* demo_cpp_marker() {{ return "{cpp_marker}"; }}
extern "C" const char* demo_hdr_marker() {{ return hdr_marker(); }}
""",
        encoding="utf-8",
    )
    return cpp, hdr


def so_bytes(apk):
    with ZipFile(apk) as archive:
        return archive.read("lib/arm64-v8a/libdemo.so")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check(sdk):
    ndk, cmake_ver = pick_sdk_tools(sdk)
    env = dict(os.environ, ANDROID_HOME=str(sdk))
    with TemporaryDirectory() as directory:
        root = Path(directory) / "example"
        shutil.copytree(
            Path(__file__).resolve().parents[1] / "example",
            root,
            ignore=shutil.ignore_patterns(".tandoor"),
        )
        app = root / "app"
        cpp_dir = app / "src/main/cpp"
        cpp, hdr = write_native_sources(cpp_dir, "TANDOOR_CPP_ALPHA_01", "TANDOOR_HDR_ALPHA_01")

        xdl = app / "tandoor.xdl"
        original_xdl = xdl.read_text(encoding="utf-8")
        xdl.write_text(
            original_xdl.rstrip()[:-1]
            + f"""
  nativeCode {{
    cmake "src/main/cpp/CMakeLists.txt"
    ndk "{ndk}"
    cmakeVersion "{cmake_ver}"
    abis ["arm64-v8a"]
  }}
}}
""",
            encoding="utf-8",
        )

        # 1. Cold build.
        cold = tandoor(root, "build", "--once", "--locked", env=env)
        apk = root / cold["apk"]
        assert any(s["step"] == ":app native" for s in cold["steps"]), cold["steps"]
        lib = so_bytes(apk)
        assert b"TANDOOR_CPP_ALPHA_01" in lib and b"TANDOOR_HDR_ALPHA_01" in lib
        baseline_sha = sha256(apk)

        # Unchanged warm build does zero work.
        warm = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        assert not warm["steps"], warm["steps"]
        assert sha256(apk) == baseline_sha

        # 2. Replace C++ source with different same-length content AND an OLDER mtime (t - 60s).
        now = time.time()
        cpp.write_text(
            """#include "value.h"
extern "C" const char* demo_cpp_marker() { return "TANDOOR_CPP_BRAVO_02"; }
extern "C" const char* demo_hdr_marker() { return hdr_marker(); }
""",
            encoding="utf-8",
        )
        older_cpp = int(now) - 60
        os.utime(cpp, (older_cpp, older_cpp))
        before_cpp_mtime = cpp.stat().st_mtime_ns

        rebuilt_cpp = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        assert any(s["step"] == ":app native" for s in rebuilt_cpp["steps"]), rebuilt_cpp["steps"]
        # User source file mtime must never be mutated by Tandoor.
        assert cpp.stat().st_mtime_ns == before_cpp_mtime, (cpp.stat().st_mtime_ns, before_cpp_mtime)
        lib = so_bytes(apk)
        assert b"TANDOOR_CPP_BRAVO_02" in lib and b"TANDOOR_CPP_ALPHA_01" not in lib
        rebuilt_cpp_sha = sha256(apk)
        assert rebuilt_cpp_sha != baseline_sha

        # Compare rebuilt APK byte-for-byte with a clean build at the same output path.
        shutil.rmtree(root / ".tandoor")
        clean_cpp = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        clean_cpp_sha = sha256(root / clean_cpp["apk"])
        assert rebuilt_cpp_sha == clean_cpp_sha, (rebuilt_cpp_sha, clean_cpp_sha)

        # 3. Replace header file with different content AND an OLDER mtime (t - 120s).
        hdr.write_text(
            '#pragma once\ninline const char* hdr_marker() { return "TANDOOR_HDR_CHARLIE3"; }\n',
            encoding="utf-8",
        )
        older_hdr = int(now) - 120
        os.utime(hdr, (older_hdr, older_hdr))
        before_hdr_mtime = hdr.stat().st_mtime_ns

        rebuilt_hdr = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        assert any(s["step"] == ":app native" for s in rebuilt_hdr["steps"]), rebuilt_hdr["steps"]
        assert hdr.stat().st_mtime_ns == before_hdr_mtime, (hdr.stat().st_mtime_ns, before_hdr_mtime)
        lib = so_bytes(apk)
        assert b"TANDOOR_HDR_CHARLIE3" in lib and b"TANDOOR_HDR_ALPHA_01" not in lib
        rebuilt_hdr_sha = sha256(apk)
        assert rebuilt_hdr_sha != rebuilt_cpp_sha

        shutil.rmtree(root / ".tandoor")
        clean_hdr = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        clean_hdr_sha = sha256(root / clean_hdr["apk"])
        assert rebuilt_hdr_sha == clean_hdr_sha, (rebuilt_hdr_sha, clean_hdr_sha)

        # 4. Normal forward-mtime edit runs Ninja incrementally (keeps build.ninja) and still matches clean build.
        build_ninja = root / ".tandoor/debug/app/native/arm64-v8a/build.ninja"
        ninja_ino_before = build_ninja.stat().st_ino
        time.sleep(0.05)
        cpp.write_text(
            """#include "value.h"
extern "C" const char* demo_cpp_marker() { return "TANDOOR_CPP_DELTA_04"; }
extern "C" const char* demo_hdr_marker() { return hdr_marker(); }
""",
            encoding="utf-8",
        )
        inc = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        assert any(s["step"] == ":app native" for s in inc["steps"]), inc["steps"]
        assert build_ninja.stat().st_ino == ninja_ino_before, "expected incremental Ninja reuse on forward-mtime edit"
        lib = so_bytes(apk)
        assert b"TANDOOR_CPP_DELTA_04" in lib and b"TANDOOR_CPP_BRAVO_02" not in lib
        inc_sha = sha256(apk)

        shutil.rmtree(root / ".tandoor")
        clean_inc = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
        clean_inc_sha = sha256(root / clean_inc["apk"])
        assert inc_sha == clean_inc_sha, (inc_sha, clean_inc_sha)

    print(f"cmake stale-timestamp parity verified (ndk={ndk}, cmake={cmake_ver})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--sdk",
        type=Path,
        default=Path(os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT") or Path.home() / "Library/Android/sdk"),
    )
    args = parser.parse_args()
    check(args.sdk.resolve())
