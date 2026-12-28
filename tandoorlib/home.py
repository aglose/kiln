"""Gradle's downloads (~/.gradle), brought back faster than actions/cache does it: many connections, unpacked while they arrive.
Used by restore/action.yml, through scripts/restore.js. It unpacks into a folder of its own, and what is complete is moved into place, so a broken download leaves nothing behind."""
import fcntl, http.client, os, shutil, signal, stat, subprocess, sys, threading, time, urllib.parse
from pathlib import Path

CONNECTIONS, BLOCK, AHEAD = 32, 4 << 20, 64  # at most AHEAD blocks (256 MB) wait in memory
UP, LEVELS = ".tandoor-up", 16


class Pull:
    """One big file, in blocks, written in the right order to `sink`."""
    def __init__(self, url, connections=CONNECTIONS, block=BLOCK):
        self.u = urllib.parse.urlsplit(url); self.n, self.block = connections, block; self.cv = threading.Condition()
        self.got, self.next, self.out, self.size, self.bad = {}, 0, 0, None, None

    def _get(self, c, a, b):
        c.request("GET", f"{self.u.path}?{self.u.query}", headers={"Range": f"bytes={a}-{b}"}); r = c.getresponse(); d = r.read()
        if r.status != 206 or len(d) != b - a + 1:
            raise OSError(f"HTTP {r.status}, {len(d)} of {b - a + 1} bytes")
        return d, int(r.headers["Content-Range"].rsplit("/", 1)[1])

    def _connect(self):
        return (http.client.HTTPSConnection if self.u.scheme == "https" else http.client.HTTPConnection)(self.u.netloc, timeout=15)

    def _work(self, c):
        while True:
            with self.cv:
                while self.next - self.out >= AHEAD and not self.bad:
                    self.cv.wait()
                i = self.next; self.next += 1
            a = i * self.block
            if self.bad or a >= self.size:
                return
            for turn in range(5):
                try:
                    c = c or self._connect(); d, _ = self._get(c, a, min(a + self.block, self.size) - 1); break
                except Exception as e:  # noqa: BLE001 - a thread that ends without a word would leave the others waiting
                    if c:
                        c.close()
                    c = None; d = None; last = e; time.sleep(0.2 * 2 ** turn if turn < 4 else 0)
            with self.cv:
                if d is None:
                    self.bad = self.bad or last
                self.got[i] = d; self.cv.notify_all()

    def open(self):
        """The first request. No second try: when this does not work, actions/cache does it."""
        self.first = self._connect(); _, self.size = self._get(self.first, 0, 0); return self

    def to(self, sink):
        for k in range(self.n):
            threading.Thread(target=self._work, args=(None if k else self.first,), daemon=True).start()
        while self.out * self.block < self.size:
            with self.cv:
                while self.out not in self.got and not self.bad:
                    self.cv.wait()
                if self.bad:
                    raise OSError(f"the download broke off: {self.bad}")
                d = self.got.pop(self.out); self.out += 1; self.cv.notify_all()
            sink.write(d)
        return self.size


def _pipe():
    r, w = os.pipe()
    if sys.platform == "linux":
        try:
            fcntl.fcntl(w, 1031, 1 << 20)  # F_SETPIPE_SZ. With the usual 64 KB, unpacking takes half as long again
        except OSError:
            pass
    return r, w


def unpack(pull, tree, workspace):
    """An archive made by actions/cache. Its names are relative to the workspace, with ../ in front, so `tree` gets the workspace's path first.
    An entry saved in a deeper workspace has more ../ than fit. At / they stop; here they end up in one of the LEVELS above, and `place` puts all of these at /."""
    at = Path(tree, *[UP] * LEVELS, str(workspace).lstrip("/")); at.mkdir(parents=True); (r1, w1), (r2, w2) = _pipe(), _pipe()
    z = subprocess.Popen(["zstd", "-q", "-d", "-c"], stdin=r1, stdout=w2); t = subprocess.Popen(["tar", "-b", "2048", "-x", "-P", "-C", str(at), "-f", "-"], stdin=r2)
    for fd in (r1, r2, w2):
        os.close(fd)
    try:
        with os.fdopen(w1, "wb", buffering=0) as f:
            n = pull.to(_All(f))
        if z.wait() or t.wait():
            raise OSError("the archive cannot be unpacked")
    finally:
        for p in (z, t):
            if p.poll() is None:
                p.kill()
            p.wait()
    return n


class _All:
    """A pipe takes only a part of a large block at a time."""
    def __init__(self, f):
        self.f = f

    def write(self, d):
        d = memoryview(d)
        while d:
            d = d[self.f.write(d):]


def _move(src, to, is_dir):
    """Rename on the same disk. A read-only directory needs write access during the move."""
    mode = stat.S_IMODE(os.lstat(src).st_mode) if is_dir else None
    if mode is None or (mode & 0o700) == 0o700:
        os.rename(src, to)
        return
    os.chmod(src, mode | 0o700)
    try:
        os.rename(src, to)
    except OSError:
        os.chmod(src, mode)
        raise
    os.chmod(to, mode)


def put(src, dst, keep=False, skip=None):
    """Move what is in `src` to `dst`. Folders that are on both sides are merged. Files are replaced, as actions/cache does, or left alone with `keep`.
    A folder that was there keeps its own permissions."""
    sm = stat.S_IMODE(os.stat(src).st_mode)
    if (sm & 0o700) != 0o700:
        os.chmod(src, sm | 0o700)
    was = os.stat(dst)
    shut = was.st_uid == os.getuid() and not os.access(dst, os.W_OK)  # a folder that nobody is meant to write to, from an earlier restore
    if shut:
        os.chmod(dst, stat.S_IMODE(was.st_mode) | 0o700)
    try:
        with os.scandir(src) as it:
            entries = sorted((e.name, e.path, e.is_dir(follow_symlinks=False)) for e in it if e.name != skip)
        for name, a, a_dir in entries:
            b = os.path.join(dst, name)
            try:
                b_st = os.lstat(b)
            except FileNotFoundError:
                b_st = None
            if b_st is None:
                _move(a, b, a_dir)
            elif a_dir and (stat.S_ISDIR(b_st.st_mode) or (stat.S_ISLNK(b_st.st_mode) and os.path.isdir(b))):
                put(a, b, keep)
            elif not keep:
                os.rmdir(b) if stat.S_ISDIR(b_st.st_mode) else os.unlink(b)
                _move(a, b, a_dir)
    finally:
        if shut:
            os.chmod(dst, stat.S_IMODE(was.st_mode))


def place(tree, keep=False):
    tree = Path(tree)
    while tree.is_dir():
        put(tree, "/", keep, UP); tree = tree / UP


def clear(stage):
    for d, ds, _ in os.walk(stage):
        for x in ds:
            p = os.path.join(d, x)
            if not os.path.islink(p):
                os.chmod(p, 0o700)
    shutil.rmtree(stage, ignore_errors=True)


def _sweep(stage):
    """Folders of jobs that ended before anyone took what was fetched. On GitHub's own machines there are none."""
    for p in stage.parent.glob(".tandoor-home-*"):
        try:
            if p != stage and time.time() - p.stat().st_mtime > 86400:
                clear(p)
        except OSError:
            pass


def fetch(stage, workspace, later):
    """Runs in the CI step. `later`: only fetch; tandoorw moves it into place, so a Gradle that does not know about it sees either nothing or all of it."""
    stage = Path(stage); t = time.time(); pull = Pull(sys.stdin.readline().strip())
    with open(stage / "lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX); pull.open()  # before the step says that it works
        (stage / "pid").write_text(str(os.getpid())); (stage / "started").touch(); _sweep(stage)
        n = unpack(pull, stage / "tree", workspace); print(f"Fetched {n / 1e6:.0f} MB in {time.time() - t:.1f} s", flush=True)
        if later:
            (stage / "done").touch()
        else:
            place(stage / "tree")


def _stop(stage):
    """The process that fetches, with its zstd and tar. It leads a group of its own."""
    try:
        pid = int((stage / "pid").read_text())
        if b"home.py" in Path(f"/proc/{pid}/cmdline").read_bytes():
            os.killpg(pid, signal.SIGKILL)
    except (OSError, ValueError):
        pass


def _take(stage, limit):
    """Wait until the fetch is over, and any other tandoorw that is just putting it in place. -> the lock, and why there is nothing to use."""
    lock = open(stage / "lock"); end = (stage / "started").stat().st_mtime + limit; last = time.time() + 600; why = None
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB); return lock, why
        except BlockingIOError:
            if time.time() > last:
                raise
            if time.time() > end and not why and not (stage / "done").exists():
                why = f"not there after {limit} s"; _stop(stage)
            time.sleep(0.01)


def arrive(say, home, limit=120):
    """What background steps fetched is moved into place by the first tandoorw. Never fails: without it, Gradle downloads by itself."""
    stages = [Path(p) for p in os.environ.pop("TANDOOR_HOME", "").split(":") if p]  # Gradle does not get to see it: it is another one on every machine
    t = time.time(); held = []
    try:
        for s in stages:
            try:
                held.append((s, *_take(s, limit)))
            except FileNotFoundError:
                pass  # another tandoorw was first
        held = [h for h in held if (h[0] / "tree").is_dir()]; waited = time.time() - t; ran = (Path(home) / "caches/modules-2").exists()
        for s, _, why in held:
            if not (s / "done").exists():
                say(f"Gradle's downloads could not be fetched ({why or ((s / 'log').read_text().strip().splitlines() or ['no reason given'])[-1][:200]}); Gradle fetches them itself")
            elif ran:
                say("Gradle's downloads were fetched, but not used: another Gradle has run here since. Use tandoorw for every command after the restore step, or set background: false there")
            else:
                place(s / "tree", keep=True)  # what a step has written since, such as gradle.properties, is newer
        if held and waited > 0.1:
            say(f"waited {waited:.1f} s for Gradle's downloads")
    except (OSError, ValueError) as e:
        say(f"Gradle's downloads could not be put in place ({e})")
    finally:
        for s, *_ in held:
            clear(s)


if __name__ == "__main__":
    try:
        fetch(sys.argv[1], sys.argv[2], sys.argv[3] == "later")
    except Exception as e:  # noqa: BLE001 - one line, without the address, which is a secret
        print(f"{type(e).__name__}: {e}", flush=True); sys.exit(1)
    finally:
        if sys.argv[3] != "later":
            clear(sys.argv[1])
