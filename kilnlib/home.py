"""Gradle's downloads (~/.gradle), brought back faster than actions/cache does it: many connections, unpacked while they arrive.
Used by restore/action.yml, through scripts/restore.js. It unpacks into a folder of its own, and what is complete is moved into place, so a broken download leaves nothing behind."""
import fcntl, http.client, os, shutil, signal, subprocess, sys, threading, time, urllib.parse
from pathlib import Path

CONNECTIONS, BLOCK, AHEAD = 32, 4 << 20, 64  # at most AHEAD blocks (256 MB) wait in memory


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

    def to(self, sink):
        c = self._connect(); _, self.size = self._get(c, 0, 0)  # no second try here: when the address does not work at all, the caller has another way
        for k in range(self.n):
            threading.Thread(target=self._work, args=(None if k else c,), daemon=True).start()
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


def unpack(url, tree, workspace):
    """An archive made by actions/cache. Its names are relative to the workspace, with ../ in front, so `tree` gets the workspace's path first."""
    at = Path(tree) / str(workspace).lstrip("/"); at.mkdir(parents=True); (r1, w1), (r2, w2) = _pipe(), _pipe()
    z = subprocess.Popen(["zstd", "-q", "-d", "-c"], stdin=r1, stdout=w2); t = subprocess.Popen(["tar", "-b", "2048", "-x", "-P", "-C", str(at), "-f", "-"], stdin=r2)
    for fd in (r1, r2, w2):
        os.close(fd)
    try:
        with os.fdopen(w1, "wb", buffering=0) as f:
            n = Pull(url).to(_All(f))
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


def put(src, dst):
    """Move the tree `src` over `dst`. Folders that are on both sides are merged, and files are replaced, as actions/cache does."""
    for e in os.scandir(src):
        to = os.path.join(dst, e.name)
        if e.is_dir(follow_symlinks=False) and os.path.isdir(to):
            put(e.path, to)
        else:
            if os.path.lexists(to) and not e.is_dir(follow_symlinks=False) and not os.path.isdir(to):
                os.unlink(to)
            shutil.move(e.path, to)


def fetch(stage, workspace, later):
    """Runs in the CI step. `later`: only fetch; kilnw moves it into place, so a Gradle that does not know about it sees either nothing or all of it."""
    stage = Path(stage); url = sys.stdin.readline().strip(); t = time.time()
    with open(stage / "lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX); (stage / "pid").write_text(str(os.getpid())); (stage / "started").touch()
        n = unpack(url, stage / "tree", workspace); print(f"Fetched {n / 1e6:.0f} MB in {time.time() - t:.1f} s", flush=True)
        if later:
            (stage / "done").touch()
        else:
            put(stage / "tree", "/")


def arrive(say, home, limit=120):
    """What a background step fetched is moved into place by the first kilnw. Never fails: without it, Gradle downloads by itself."""
    stage = os.environ.pop("KILN_HOME", None)  # Gradle does not get to see it: it is another one on every machine
    if not stage or not os.path.isdir(stage):
        return
    stage = Path(stage); t = time.time()
    try:
        end = (stage / "started").stat().st_mtime + limit
        with open(stage / "lock") as lock:
            while True:
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB); break
                except BlockingIOError:
                    if time.time() > end:
                        os.kill(int((stage / "pid").read_text()), signal.SIGKILL); say(f"Gradle's downloads have not arrived after {limit} s; Gradle fetches them itself"); return
                    time.sleep(0.01)
            waited = f"waited {time.time() - t:.1f} s for " if time.time() - t > 0.1 else ""
            if not (stage / "tree").exists():
                return  # another kilnw was first
            if not (stage / "done").exists():
                say(f"Gradle's downloads could not be fetched ({((stage / 'log').read_text().strip().splitlines() or ['no reason given'])[-1][:200]}); Gradle fetches them itself")
            elif (Path(home) / "caches/modules-2").exists():
                say("Gradle's downloads were fetched, but not used: another Gradle has run here since. Use kilnw for every command after the restore step, or set background: false there")
            else:
                put(stage / "tree", "/")
                if waited:
                    say(waited + "Gradle's downloads")
            shutil.rmtree(stage, ignore_errors=True)
    except (OSError, ValueError) as e:
        say(f"Gradle's downloads could not be put in place ({e})")


if __name__ == "__main__":
    try:
        fetch(sys.argv[1], sys.argv[2], sys.argv[3] == "later")
    except Exception as e:  # noqa: BLE001 - one line, without the address, which is a secret
        print(f"{type(e).__name__}: {e}", flush=True); sys.exit(1)
