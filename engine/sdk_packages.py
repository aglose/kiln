"""Install Android SDK packages on Linux as sdkmanager does, in a fraction of its time.

sdkmanager gets an archive over one connection, then unpacks it file by file. This asks for its parts side by side, unpacks files as
soon as their bytes are here, and puts a package in its place only after the size and checksum of the whole archive are those of
Google's list, which is what sdkmanager compares too. What this does not know goes to sdkmanager: other machines and lists,
licenses that nobody accepted, packages that need others.

    sdk_packages.py PACKAGE...            install them
    sdk_packages.py --start PACKAGE...    install them in a process of its own, and return at once
    sdk_packages.py --finish [--later PREFIX]   wait for that process, except for packages whose name starts with PREFIX

Between the last two, each package has a file in the folder $TANDOOR_SDK_ARRIVING. The process holds a lock on it until the package is
`installed` or it says why not. A build with Tandoor waits for the file of a package that it needs (engine/crates/tandoor/src/arriving.rs).
"""
from concurrent.futures import ThreadPoolExecutor
import contextlib
import fcntl
import hashlib
from http.client import HTTPException, HTTPSConnection
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from threading import Condition, Thread
import time
from xml.etree import ElementTree
import zlib

HOST, FOLDER = "dl.google.com", "/android/repository/"
LIST = "repository2-3.xml"
PART = 8 << 20
CONNECTIONS = 4
XSI = "{http://www.w3.org/2001/XMLSchema-instance}type"


class Unsupported(Exception):
    """For sdkmanager to do, or to explain."""


# ---- what to install

def accepted(text):
    """The name of a license in the folder licenses/: the checksum of its text with sdkmanager's idea of white space."""
    text = re.sub(r"(?<=\s)[ \t]*", "", text)
    text = re.sub(r"(?<!\n)\n(?!\n)", " ", text)
    return hashlib.sha1(re.sub(" +", " ", text).strip().encode()).hexdigest()


def revision(node):
    """A preview comes before the version it leads to."""
    found = node.find("revision")
    if found is None:
        raise Unsupported("a package without a revision")
    number = [int(found.findtext(k) or 0) for k in ("major", "minor", "micro")]
    return (*number, int(found.findtext("preview") or 1 << 30))


def here(folder, path):
    """The installed revision of a package, or None."""
    try:
        package = ElementTree.parse(folder / "package.xml").getroot().find("localPackage")
        return revision(package) if package is not None and package.get("path") == path else None
    except (OSError, ElementTree.ParseError, ValueError):
        return None


def choose(listed, path):
    """The newest stable version of a package, as sdkmanager takes it without --channel, and its archive for this machine."""
    channels = {c.get("id") for c in listed.iter("channel") if c.text == "stable"}
    found = [p for p in listed.iter("remotePackage") if p.get("path") == path and p.find("channelRef").get("ref") in channels]
    if not found:
        raise Unsupported(f"{path} is not in Google's list")
    package = max(found, key=revision)
    if package.find("dependencies") is not None:
        raise Unsupported(f"{path} needs other packages")
    archives = [a for a in package.iter("archive") if a.findtext("host-os") in (None, "linux") and a.findtext("host-arch") in (None, "x64")
                and a.findtext("host-bits") in (None, "64")]
    if len(archives) != 1:
        raise Unsupported(f"{path} has no archive for this machine")
    whole = archives[0].find("complete")
    size, sha1, url = int(whole.findtext("size")), whole.findtext("checksum"), whole.findtext("url")
    if whole.find("checksum").get("type", "sha1") != "sha1" or not re.fullmatch("[0-9a-f]{40}", sha1) or not re.fullmatch(r"[\w.-]+\.zip", url):
        raise Unsupported(f"{path} has another kind of archive")
    return package, size, sha1, url


def described(text, listed, package):
    """package.xml, from which sdkmanager and the Android plugin know what is installed."""
    spaces = re.search(r"<sdk:sdk-repository([^>]*)>", text)
    body = re.search(rf'<remotePackage path="{re.escape(package.get("path"))}"[^>]*>(.*?)</remotePackage>', text[package_at(text, package):], re.S)[1]
    parts = [re.search(rf"<{tag}\b(?:[^>]*/>|.*?</{tag}>)", body, re.S) for tag in ("type-details", "revision", "display-name", "uses-license")]
    license = re.search(rf'<license id="{re.escape(package.find("uses-license").get("ref"))}".*?</license>', text, re.S)[0]
    return ('<?xml version="1.0" encoding="UTF-8"?>\n'
            f"<common:repository{spaces[1]}>{license}<localPackage path=\"{package.get('path')}\" obsolete=\"false\">"
            + "".join(p[0] for p in parts) + "</localPackage></common:repository>\n")


def package_at(text, package):
    """Where this version of a package stands: the list can have two of the same path."""
    url = next(package.iter("url")).text
    return text.rindex("<remotePackage ", 0, text.index(f"<url>{url}</url>"))


# ---- download

def ask(connection, path, first=None, last=None):
    connection.request("GET", path, headers={} if first is None else {"Range": f"bytes={first}-{last}"})
    answer = connection.getresponse()
    if answer.status != (200 if first is None else 206):
        answer.read()
        raise OSError(f"the server says {answer.status}")
    return answer


def small(name):
    for delay in (1, 5, None):
        try:
            connection = HTTPSConnection(HOST, timeout=30)
            try:
                return ask(connection, FOLDER + name).read()
            finally:
                connection.close()
        except (OSError, HTTPException):
            if delay is None:
                raise
            time.sleep(delay)


class Reconnecting:
    """One connection that serves many requests, and a new one after an error."""
    now = None

    def open(self):
        self.now = self.now or HTTPSConnection(HOST, timeout=30)
        return self.now

    def close(self):
        if self.now:
            self.now.close()
        self.now = None


class Archive:
    """A file that several connections fill. Readers wait for the bytes they need."""

    def __init__(self, name, size, sha1, folder):
        self.name, self.size, self.sha1 = name, size, sha1
        self.file = os.open(folder / "archive.zip", os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)
        self.done, self.failed, self.change = set(), None, Condition()
        count = -(-size // PART)
        # The end has the list of files, without which nothing can be unpacked.
        self.todo = [i for i in range(count) if i != count - 1][::-1] + [count - 1]

    def download(self):
        """The work of one connection."""
        with contextlib.closing(Reconnecting()) as connection:
            self.parts(connection)

    def parts(self, connection):
        tries = 0
        while True:
            with self.change:
                if self.failed or not self.todo:
                    return
                part = self.todo.pop()
            first = part * PART
            last = min(first + PART, self.size) - 1
            while True:
                try:
                    answer, at = ask(connection.open(), FOLDER + self.name, first, last), first
                    while block := answer.read(1 << 20):
                        at += os.pwrite(self.file, block, at)
                    if at != last + 1:
                        raise OSError("an incomplete answer")
                    break
                except (OSError, HTTPException) as error:
                    connection.close()
                    tries += 1
                    if tries > 4:
                        return self.fail(error)
                    time.sleep(tries)
            with self.change:
                self.done.add(part)
                self.change.notify_all()

    def fail(self, error):
        with self.change:
            self.failed = self.failed or error
            self.change.notify_all()

    def read(self, first, count):
        parts = range(first // PART, (first + count - 1) // PART + 1) if count else ()
        with self.change:
            self.change.wait_for(lambda: self.failed or all(p in self.done for p in parts))
            if self.failed:
                raise OSError(f"{self.name}: {self.failed}")
        data = os.pread(self.file, count, first)
        if len(data) != count:
            raise OSError(f"{self.name} is too short")
        return data

    def check(self):
        total = hashlib.sha1()
        for at in range(0, self.size, PART):
            total.update(self.read(at, min(PART, self.size - at)))
        if total.hexdigest() != self.sha1:
            raise ValueError(f"{self.name} has another checksum than Google's list")


# ---- unpack

def members(archive):
    """Name, mode, method, packed size, size, CRC and place of every file."""
    tail = min(archive.size, 65557)
    end = archive.read(archive.size - tail, tail)
    at = end.rfind(b"PK\5\6")
    if at < 0:
        raise Unsupported("another kind of archive")
    count, length, start = struct.unpack("<HII", end[at + 10:at + 20])
    if count == 0xFFFF or start == 0xFFFFFFFF:
        raise Unsupported("a ZIP64 archive")
    data, at, found = archive.read(start, length), 0, []
    for _ in range(count):
        magic, made, flags, method, crc, packed, size, name, extra, comment, _, _, mode, place = struct.unpack("<IHxxHHxxxxIIIHHHHHII", data[at:at + 46])
        if magic != 0x02014B50 or flags & 1 or method not in (0, 8):
            raise Unsupported("another kind of ZIP archive")
        found.append((data[at + 46:at + 46 + name].decode(), mode >> 16 if made >> 8 == 3 else 0, method, packed, size, crc, place))
        at += 46 + name + extra + comment
    return found


def unpack(archive, to, member):
    name, mode, method, packed, size, crc, place = member
    # A guess at the length of the header saves a second look for almost every file.
    data = archive.read(place, min(30 + len(name) + 64 + packed, archive.size - place))
    start = 30 + sum(struct.unpack("<HH", data[26:30]))
    data = data[start:start + packed] if start + packed <= len(data) else archive.read(place + start, packed)
    if method == 8:
        data = zlib.decompress(data, -15, size or 1)
    if len(data) != size or zlib.crc32(data) != crc:
        raise ValueError(f"{name} is damaged")
    if stat.S_ISLNK(mode):
        return to, data.decode()
    with open(to, "xb") as out:
        out.write(data)
    os.chmod(to, 0o755 if mode & 0o111 else 0o644)
    return None


def inside(name):
    """The path below the one folder that every archive has. It must stay there."""
    parts = name.rstrip("/").split("/")
    if name.startswith("/") or any(p in ("", ".", "..") for p in parts):
        raise ValueError("a file outside of its archive")
    return "/".join(parts[1:])


def extract(archive, to, workers):
    files = [(inside(m[0]), m) for m in members(archive)]
    if len({m[0].split("/")[0] for _, m in files}) != 1:
        raise Unsupported("an archive with several folders")
    folders = {to / name for name, m in files if m[0].endswith("/")} | {(to / name).parent for name, m in files if name}
    for folder in sorted(folders):
        folder.mkdir(parents=True, exist_ok=True)
    rest = sorted((f for f in files if f[0] and not f[1][0].endswith("/")), key=lambda f: f[1][6])
    # Links come last, so that no file can be written through one.
    for link in [r for r in workers.map(lambda f: unpack(archive, to / f[0], f[1]), rest) if r]:
        path, target = link
        if target.startswith("/") or not Path(os.path.normpath(path.parent / target)).is_relative_to(to):
            raise ValueError("a link that leads out of its archive")
        os.symlink(target, path)


def fetch(root, path, text, listed, chosen):
    package, size, sha1, url = chosen
    target = root.joinpath(*path.split(";"))
    target.parent.mkdir(parents=True, exist_ok=True)
    # On the same disk, so that the package appears at once and complete.
    with tempfile.TemporaryDirectory(prefix=".tandoor-", dir=root) as folder:
        folder = Path(folder)
        archive, made = Archive(url, size, sha1, folder), folder / "package"
        made.mkdir()
        try:
            with ThreadPoolExecutor(CONNECTIONS) as connections, ThreadPoolExecutor(1) as one, ThreadPoolExecutor(os.cpu_count() or 4) as workers:
                for _ in range(CONNECTIONS):
                    connections.submit(archive.download)
                checked = one.submit(archive.check)
                try:
                    extract(archive, made, workers)
                except Exception as error:
                    archive.fail(error)
                    raise
                checked.result()
        finally:
            os.close(archive.file)
        (made / "package.xml").write_text(described(text, listed, package), encoding="utf-8")
        os.chmod(made, 0o755)
        if target.exists():
            os.rename(target, folder / "old")
        os.rename(made, target)


# ---- both ways

def sdkmanager(root, packages):
    manager = root / "cmdline-tools/latest/bin/sdkmanager"
    # It checks installed packages on each invocation and verifies each new archive.
    for delay in (0, 5, 15):
        if delay:
            print(f"Retrying Android SDK installation in {delay} seconds", flush=True)
            time.sleep(delay)
        result = subprocess.run([manager, *packages])
        if result.returncode == 0:
            return
    result.check_returncode()


def missing(root, text, listed, path):
    """What to fetch for a package, or None if this version of it is here."""
    chosen = choose(listed, path)
    now = here(root.joinpath(*path.split(";")), path)
    if now is not None and now >= revision(chosen[0]):
        return None
    license = chosen[0].find("uses-license").get("ref")
    known = root / "licenses" / license
    words = next(l.text for l in listed.iter("license") if l.get("id") == license)
    if not known.is_file() or accepted(words) not in known.read_text().split():
        raise Unsupported(f"nobody accepted {license} here")
    return chosen


def install(packages, root=None, ready=lambda path: None):
    """`ready` hears of each package that is there."""
    root = Path(root or os.environ["ANDROID_HOME"]).resolve()
    packages, rest, start = list(dict.fromkeys(packages)), [], time.monotonic()
    try:
        if (platform.system(), platform.machine()) != ("Linux", "x86_64"):
            raise Unsupported("this is not Linux on x86-64")
        text = small(LIST).decode()
        listed = ElementTree.fromstring(text)
    except (Unsupported, OSError, HTTPException, ElementTree.ParseError, UnicodeDecodeError) as error:
        print(f"sdkmanager installs the packages: {type(error).__name__} {error}", flush=True)
        packages, rest = [], packages
    for path in packages:
        before = time.monotonic()
        try:
            chosen = missing(root, text, listed, path)
            if chosen:
                fetch(root, path, text, listed, chosen)
            print(f"{path}: {chosen[1] / 1e6:.0f} MB in {time.monotonic() - before:.1f} s" if chosen else f"{path} is here", flush=True)
            ready(path)
        except (Unsupported, OSError, HTTPException, struct.error, zlib.error) as error:
            # Not after a wrong checksum, which is a ValueError: that is not to be tried again until it fits.
            print(f"{path} is left to sdkmanager: {error}", flush=True)
            rest.append(path)
    if rest:
        sdkmanager(root, rest)
        for path in rest:
            ready(path)
    print(f"Android SDK packages are ready after {time.monotonic() - start:.1f} s", flush=True)


# ---- beside other steps

def arriving():
    return Path(os.environ["TANDOOR_SDK_ARRIVING"])


def begin(packages):
    folder = arriving()
    folder.mkdir(parents=True)
    # The NDK is the largest and needed last.
    packages = sorted(dict.fromkeys(packages), key=lambda p: p.startswith("ndk;"))
    files = {}
    for path in packages:
        if "/" in path or path.startswith("."):
            sys.exit(f"{path} is no package of the Android SDK")
        files[path] = os.open(folder / path, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o644)
        fcntl.flock(files[path], fcntl.LOCK_EX)
    # The locks belong to the open files, which the new process takes over. They end with it.
    with open(folder.with_name(folder.name + ".log"), "wb") as log:
        subprocess.Popen([sys.executable, "-I", "-B", __file__, "--work", *(f"{fd}={path}" for path, fd in files.items())], pass_fds=[*files.values()],
                         stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)


def warm(java):
    """Reads the parts of the JDK that every start of Java needs, so that the build finds them in memory. The disk of a new machine is slow."""
    for name in ("lib/modules", "lib/server/libjvm.so", "lib/server/classes.jsa"):
        with contextlib.suppress(OSError), open(Path(java) / name, "rb", buffering=0) as f:
            while f.read(1 << 20):
                pass


def work(files):
    """That process. Compilers go before it, if there are any."""
    os.nice(10)
    files = {path: int(fd) for fd, _, path in (f.partition("=") for f in files)}

    def say(path, words):
        fd = files.pop(path)
        os.write(fd, words.encode())
        os.close(fd)
    if os.environ.get("JAVA_HOME"):
        Thread(target=warm, args=[os.environ["JAVA_HOME"]], daemon=True).start()
    try:
        install([*files], ready=lambda path: say(path, "installed"))
    except BaseException as error:
        for path in [*files]:
            say(path, f"{type(error).__name__}: {error}")
        raise


def finish(later=None):
    folder, bad = arriving(), []
    for file in sorted(folder.iterdir()):
        if later and file.name.startswith(later):
            continue
        with file.open() as f:
            fcntl.flock(f, fcntl.LOCK_SH)
            if (said := f.read()) != "installed":
                bad.append(f"{file.name}: {said or 'its installation was stopped'}")
    print(folder.with_name(folder.name + ".log").read_text(errors="replace"), end="", flush=True)
    if bad:
        sys.exit("\n".join(bad))


def main(args):
    if not args:
        sys.exit("Pass one or more SDK package names")
    if args[0] == "--start":
        begin(args[1:])
    elif args[0] == "--work":
        work(args[1:])
    elif args[0] == "--finish" and (len(args) == 1 or len(args) == 3 and args[1] == "--later"):
        finish(*args[2:])
    elif args[0].startswith("-"):
        sys.exit(__doc__)
    else:
        install(args)


if __name__ == "__main__":
    main(sys.argv[1:])
