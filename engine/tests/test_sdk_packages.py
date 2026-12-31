"""sdk_packages.py against a server on this machine that has Google's list and archives made here."""
import contextlib
import fcntl
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from unittest.mock import patch
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo

SCRIPT = Path(__file__).resolve().parents[1] / "sdk_packages.py"
sys.path.insert(0, str(SCRIPT.parent))
import sdk_packages as sdk

LICENSE = "Terms\n\n  1. One   line\n and the next \n"
NDK = "ndk;28.2.1"
BIG = os.urandom(300_000) + b"0" * 300_000


def archive(entries):
    out = io.BytesIO()
    with ZipFile(out, "w") as z:
        for name, data, mode in entries:
            info = ZipInfo(name)
            info.create_system, info.external_attr = 3, mode << 16
            info.compress_type = ZIP_STORED if name.endswith("stored") else ZIP_DEFLATED
            z.writestr(info, data)
    return out.getvalue()


GOOD = [("ndk-r1/", b"", 0o40755), ("ndk-r1/empty/", b"", 0o40755), ("ndk-r1/bin/tool", BIG, 0o100755), ("ndk-r1/bin/link", b"tool", 0o120777),
        ("ndk-r1/stored", BIG[:5000], 0o100644), ("ndk-r1/none", b"", 0o100640)]


def package(path, data, *, sha1=None, size=None, version=(28, 2, 1), more="", host="<host-os>linux</host-os>", channel="channel-0", url=None):
    major, minor, micro = version
    return (f'<remotePackage path="{path}"><type-details xsi:type="generic:genericDetailsType"/><revision><major>{major}</major><minor>{minor}</minor>'
            f'<micro>{micro}</micro></revision><display-name>N</display-name><uses-license ref="android-sdk-license"/>{more}<channelRef ref="{channel}"/>'
            f'<archives><archive><complete><size>{size or len(data)}</size><checksum type="sha1">{sha1 or hashlib.sha1(data).hexdigest()}</checksum>'
            f'<url>{url or path.replace(";", "-") + ".zip"}</url></complete>{host}</archive></archives></remotePackage>')


def google(*packages):
    return ('<?xml version="1.0"?>\n<sdk:sdk-repository xmlns:sdk="s" xmlns:common="c" xmlns:generic="g" '
            'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">'
            f'<license id="android-sdk-license" type="text">{LICENSE}</license><channel id="channel-0">stable</channel><channel id="channel-3">canary</channel>'
            + "".join(packages) + "</sdk:sdk-repository>").encode()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        name = self.path.rsplit("/", 1)[1]
        data, wanted = self.server.files.get(name), self.headers.get("Range")
        self.server.asked.append((name, wanted))
        if data is None or self.server.broken and wanted:
            self.server.broken -= bool(self.server.broken)
            self.send_response(503)
            self.send_header("Content-Length", "0")
            return self.end_headers()
        if wanted:
            first, last = map(int, wanted.removeprefix("bytes=").split("-"))
            data = data[first:last + 1]
        self.send_response(206 if wanted else 200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Packages(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve() / "sdk"
        (self.root / "licenses").mkdir(parents=True)
        (self.root / "licenses/android-sdk-license").write_text("\n" + sdk.accepted(LICENSE))
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.files, self.server.asked, self.server.broken = {}, [], 0
        Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.manager = []
        for name, value in [("HTTPSConnection", lambda host, timeout: HTTPConnection("127.0.0.1", self.server.server_port, timeout=timeout)),
                            ("PART", 50_000), ("sdkmanager", lambda root, packages: self.manager.extend(packages)),
                            ("platform.system", lambda: "Linux"), ("platform.machine", lambda: "x86_64"), ("time.sleep", lambda s: None)]:
            p = patch("sdk_packages." + name, value)
            p.start()
            self.addCleanup(p.stop)

    def offer(self, data, path=NDK, **more):
        self.server.files = {sdk.LIST: google(package(path, data, **more)), path.replace(";", "-") + ".zip": data}

    def install(self, *packages, ready=lambda path: None):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            sdk.install(packages, self.root, ready)
        return out.getvalue()

    def nothing(self):
        self.assertFalse((self.root / "ndk/28.2.1").exists())
        self.assertEqual([p.name for p in self.root.iterdir() if p.name.startswith(".")], [])

    def test_a_package_is_complete(self):
        self.offer(archive(GOOD))
        self.server.broken = 2
        ready = []
        self.install(NDK, NDK, ready=ready.append)
        at = self.root / "ndk/28.2.1"
        self.assertEqual((at / "bin/tool").read_bytes(), BIG)
        self.assertEqual((at / "stored").read_bytes(), BIG[:5000])
        self.assertEqual(os.readlink(at / "bin/link"), "tool")
        self.assertTrue((at / "empty").is_dir() and (at / "none").is_file())
        self.assertTrue(os.access(at / "bin/tool", os.X_OK) and not os.access(at / "stored", os.X_OK))
        self.assertEqual((ready, self.manager), ([NDK], []))
        self.assertEqual([p.name for p in self.root.iterdir() if p.name.startswith(".")], [])
        # The next job on this machine asks for the list only.
        self.server.asked.clear()
        self.assertIn("is here", self.install(NDK))
        self.assertEqual(self.server.asked, [(sdk.LIST, None)])

    def test_a_newer_revision_takes_the_place_of_an_older_one(self):
        self.offer(archive(GOOD))
        self.install(NDK)
        new = archive([("ndk-r2/new", b"2", 0o100644)])
        self.offer(new, version=(28, 2, 2))
        self.install(NDK)
        self.assertEqual({p.name for p in (self.root / "ndk/28.2.1").iterdir()}, {"new", "package.xml"})

    def test_a_wrong_checksum_leaves_nothing_and_is_not_tried_with_sdkmanager(self):
        self.offer(archive(GOOD), sha1="0" * 40)
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.install(NDK)
        self.nothing()
        self.assertEqual(self.manager, [])

    def test_files_stay_in_their_package(self):
        for entry in [("ndk-r1/../../evil", b"", 0o100644), ("/ndk-r1/evil", b"", 0o100644), ("ndk-r1/evil", b"../../../x", 0o120777), ("ndk-r1/evil", b"/etc", 0o120777)]:
            with self.subTest(entry=entry[:2]):
                self.offer(archive([*GOOD, entry]))
                with self.assertRaises(ValueError):
                    self.install(NDK)
                self.nothing()

    def test_what_it_does_not_know_is_for_sdkmanager(self):
        good = archive(GOOD)
        cases = {"dependencies": dict(more='<dependencies><dependency path="emulator"/></dependencies>'), "another system": dict(host="<host-os>windows</host-os>"),
                 "not stable": dict(channel="channel-3"), "a strange name": dict(url="../x.zip"), "another list": dict(path="system-images;android-36")}
        for name, case in cases.items():
            with self.subTest(name):
                self.manager.clear()
                self.offer(good, **case)
                ready = []
                self.install(NDK, ready=ready.append)
                self.assertEqual((self.manager, ready), ([NDK], [NDK]))
                self.nothing()
        with self.subTest("a license that nobody accepted"):
            self.manager.clear()
            self.offer(good)
            (self.root / "licenses/android-sdk-license").write_text("0" * 40)
            self.install(NDK)
            self.assertEqual(self.manager, [NDK])
            self.nothing()
        for name, change in {"no list": lambda: self.server.files.clear(), "another machine": lambda: patch("sdk_packages.platform.machine", lambda: "arm64").start()}.items():
            with self.subTest(name):
                self.manager.clear()
                change()
                self.install("a;1", "b;2")
                self.assertEqual(self.manager, ["a;1", "b;2"])

    def test_a_server_that_fails_is_for_sdkmanager(self):
        self.offer(archive(GOOD))
        self.server.broken = 10_000
        self.install(NDK)
        self.assertEqual(self.manager, [NDK])
        self.nothing()

    def test_a_jdk_without_some_files_is_no_error(self):
        (self.root / "lib").mkdir()
        (self.root / "lib/modules").write_bytes(b"1")
        sdk.warm(self.root)

    def test_the_known_license(self):
        self.assertEqual(sdk.accepted("a\n b  c\n\nd "), hashlib.sha1(b"a b c\n\nd").hexdigest())


class Beside(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name) / "packages"
        self.sdk = Path(folder.name) / "sdk"
        manager = self.sdk / "cmdline-tools/latest/bin/sdkmanager"
        manager.parent.mkdir(parents=True)
        # Without a server, and here without sdkmanager's own tries, the script asks this program.
        manager.write_text('#!/bin/sh\nwhile [ ! -e "$ANDROID_HOME/go" ]; do sleep 0.05; done\nmkdir -p "$ANDROID_HOME/got"\n')
        manager.chmod(0o755)
        self.env = dict(os.environ, ANDROID_HOME=str(self.sdk), TANDOOR_SDK_ARRIVING=str(self.folder), https_proxy="")
        self.script = Path(folder.name) / "script.py"
        self.script.write_text(SCRIPT.read_text().replace('HOST, FOLDER = "dl.google.com"', 'HOST, FOLDER = "127.0.0.1:1"').replace("(1, 5, None)", "(None,)"))

    def run_script(self, *args):
        return subprocess.run([sys.executable, self.script, *args], env=self.env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=30)

    def held(self, name):
        with (self.folder / name).open() as f:
            try:
                fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
                return False
            except BlockingIOError:
                return True

    def test_the_lock_ends_with_the_package(self):
        self.assertEqual(self.run_script("--start", NDK, "platforms;android-1").returncode, 0)
        self.assertTrue(self.held(NDK) and self.held("platforms;android-1"))
        (self.sdk / "go").touch()
        r = self.run_script("--finish")
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("packages are ready", r.stdout)
        self.assertEqual((self.folder / NDK).read_text(), "installed")

    def test_the_ndk_can_come_later(self):
        self.folder.mkdir()
        (self.folder / "platforms;android-1").write_text("installed")
        self.folder.with_name("packages.log").touch()
        with (self.folder / NDK).open("w") as f:
            fcntl.flock(f, fcntl.LOCK_EX)
            self.assertEqual(self.run_script("--finish", "--later", "ndk;").returncode, 0)
        r = self.run_script("--finish")
        self.assertEqual(r.returncode, 1)
        self.assertIn("was stopped", r.stdout)

    def test_a_failure_says_why(self):
        self.script.write_text(self.script.read_text().replace("(0, 5, 15)", "(0,)"))
        (self.sdk / "cmdline-tools/latest/bin/sdkmanager").write_text("#!/bin/sh\nexit 3\n")
        self.assertEqual(self.run_script("--start", NDK).returncode, 0)
        r = self.run_script("--finish")
        self.assertEqual(r.returncode, 1)
        self.assertIn("CalledProcessError", (self.folder / NDK).read_text())


if __name__ == "__main__":
    unittest.main()
