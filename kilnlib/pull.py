"""Downloads one big file over many connections and unpacks it while it arrives.
python3 pull.py URL-FILE FOLDER    the first line of URL-FILE is a (signed, secret) address of a .tar.zst"""
import http.client, os, subprocess, sys, threading, time, urllib.parse

BLOCK = 8 << 20


class Pull:
    def __init__(self, url, conns=16, block=BLOCK):
        self.u = urllib.parse.urlsplit(url); self.path = self.u.path + "?" + self.u.query; self.conns, self.block = conns, block; self.cv = threading.Condition(); self.got = {}; self.next = self.out = 0; self.bad = None; self.size = None; self.retries = 0

    def _conn(self):
        return (http.client.HTTPSConnection if self.u.scheme == "https" else http.client.HTTPConnection)(self.u.netloc, timeout=20)

    def _get(self, c, a, b):
        c.request("GET", self.path, headers={"Range": f"bytes={a}-{b}", "x-ms-version": "2023-11-03"}); r = c.getresponse(); d = r.read()
        if r.status != 206:
            raise OSError(f"HTTP {r.status}")
        return d, int(r.headers["Content-Range"].rsplit("/", 1)[1])

    def _work(self, c):
        while True:
            with self.cv:
                while self.next - self.out > 3 * self.conns and not self.bad:  # not further ahead than memory allows
                    self.cv.wait()
                i = self.next; self.next += 1
                if self.bad or i * self.block >= self.size:
                    return
            a = i * self.block; b = min(a + self.block, self.size) - 1
            for k in range(5):
                try:
                    c = c or self._conn(); d, _ = self._get(c, a, b)
                    if len(d) != b - a + 1:
                        raise OSError("cut off")
                    break
                except (OSError, http.client.HTTPException) as e:
                    c and c.close(); c = None; self.retries += 1
                    if k == 4:
                        with self.cv:
                            self.bad = e; self.cv.notify_all()
                        return
                    time.sleep(0.2 * 2 ** k)
            with self.cv:
                self.got[i] = d; self.cv.notify_all()

    def to(self, sink):
        c = self._conn(); first, self.size = self._get(c, 0, 0); ts = [threading.Thread(target=self._work, args=(c if n == 0 else None,), daemon=True) for n in range(self.conns)]; [t.start() for t in ts]
        while self.out * self.block < self.size:
            with self.cv:
                while self.out not in self.got and not self.bad:
                    self.cv.wait()
                if self.bad:
                    raise OSError(f"the download failed: {self.bad}")
                d = self.got.pop(self.out); self.out += 1; self.cv.notify_all()
            sink.write(d)
        return self.size


def unpack(url, folder, conns=16):
    """An archive made by actions/cache: tar -P, names relative to `folder`, zstd."""
    z = subprocess.Popen(["zstd", "-q", "-d", "--long=30", "-c"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0); t = subprocess.Popen(["tar", "-x", "-P", "-C", str(folder), "-f", "-"], stdin=z.stdout); z.stdout.close()
    p = Pull(url, conns)
    try:
        n = p.to(z.stdin); z.stdin.close()
    except BaseException:
        z.kill(); t.kill(); raise
    if z.wait() or t.wait():
        raise OSError("the archive is damaged")
    return n


if __name__ == "__main__":
    url = open(sys.argv[1]).readline().strip(); n = int(os.environ.get("CONNS", 16)); t = time.time()
    if sys.argv[2] == "-":
        p = Pull(url, n); s = p.to(open(os.devnull, "wb"))
    else:
        s = unpack(url, sys.argv[2], n)
    print(f"PULL conns {n} to {'nothing' if sys.argv[2] == '-' else 'folder'} {time.time() - t:.2f} s {s / 1e6 / (time.time() - t):.0f} MB/s")
