"""A warm Gradle that travels: on the main branch a Gradle process is warmed up and saved to disk; elsewhere it is brought back instead of starting Gradle cold.
Needs a JDK with CRaC (Azul Zulu, `java-package: jdk+crac` with actions/setup-java) on Linux. Whenever something does not fit, the caller starts Gradle the normal way."""
import ctypes, fcntl, hashlib, hmac, json, mmap, os, re, shlex, shutil, struct, subprocess, sys, tempfile, threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from .core import HOME

PARTS = 4
QUIET = ("org.jetbrains.kotlin.", "com.android.", "org.gradle.")  # what these do when a build ends stays on this machine
JVM_ENV = ("JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS")


def java_home():
    h = os.environ.get("JAVA_HOME")
    return Path(h) if h and (Path(h) / "lib/libwarp.so").exists() and sys.platform == "linux" else None


def _java_print(home):
    return hashlib.sha256((home / "release").read_bytes()).hexdigest()


def _props(env):
    """System properties that the environment hands to Gradle's own start-up. A process that is brought back does not look at these variables again."""
    last = {w[2:].split("=")[0] for w in _words(env, "_JAVA_OPTIONS") if w.startswith("-D")}  # Java lets this variable win
    return "\n".join(w[2:] if "=" in w else w[2:] + "=" for w in _words(env, "JAVA_OPTS", "GRADLE_OPTS") if w.startswith("-D") and w[2:].split("=")[0] not in last)


def _words(env, *names):
    out = []
    for v in names:
        try:
            out += shlex.split(env.get(v, ""))
        except ValueError:  # a quote without its partner
            out += env[v].split()
    return out


def _once(env):
    """Of the options in the environment, those that Java or Gradle reads only while it starts. The three variables of Java itself are read by the process that is saved, so all of them has to be the same."""
    return [env.get(v, "") for v in JVM_ENV] + [w for w in _words(env, "JAVA_OPTS", "GRADLE_OPTS") if not w.startswith("-D") or w[2:].startswith(("file.", "sun.", "java.", "javax.", "jdk.", "user.", "org.gradle.java", "org.gradle.jvmargs", "org.gradle.native"))]


# What every x86-64-v3 server has (AVX2, AES, BMI, FMA). Machines of one CI service differ, and a process can only come back where all it uses is there.
COMMON = (0x21021801fcfbd7, 0xdcc0000000000000)


# The C library chooses its string functions when a process starts, by the processor it finds, and a process that is brought back keeps them. So it must not choose what other processors lack.
GLIBC = "glibc.cpu.hwcaps=-AVX512F,-AVX512VL,-AVX512BW,-AVX512CD,-AVX512DQ,-RTM,-Prefer_No_VZEROUPPER"


def _portable(img):
    """The image holds the registers of every thread as the kernel wrote them down, laid out for this processor. Another one would refuse them, or drop half of an AVX register without a word. Write them the way every processor with AVX reads them. -> why not"""
    first, last = struct.pack("<I", 0x46505853), struct.pack("<I", 0x46505845)  # the kernel's own marks: FP_XSTATE_MAGIC1 and 2
    with open(img, "r+b") as f, mmap.mmap(f.fileno(), 0) as m:
        at = -1; n = 0
        while (at := m.find(first, at + 1)) >= 0:
            top = at - 464
            if top < 0 or top % 64 or at + 20 > len(m):
                continue
            _, _, have, size = struct.unpack_from("<IIQI", m, at)
            if not 832 <= size <= 16384 or m[top + size:top + size + 4] != last:
                continue
            used, packed = struct.unpack_from("<QQ", m, top + 512)
            if used & 0xe0 or packed:
                return "something in this Gradle uses AVX-512, which other machines may not have"
            struct.pack_into("<IIQI", m, at, 0x46505853, 836, have & 7, 832); struct.pack_into("<Q", m, top + 512, used & 7); m[top + 832:top + 836] = last; n += 1
    return None if n else "its registers were not found"


def _cpu(jh, env):
    """The processor features the saved process may use."""
    say = lambda *a: subprocess.run([str(jh / "bin/java"), *a, "-version"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=clean(env)).stdout
    m = re.search(r"CPUFeatures=0x([0-9a-f]+),0x([0-9a-f]+)", say("-XX:+ShowCPUFeatures"))
    if m:
        use = ",".join(hex(int(h, 16) & c) for h, c in zip(m.groups(), COMMON)); names = next((ln for ln in say("-XX:CPUFeatures=" + use, "-Xlog:os+cpu").splitlines() if "CPU: total" in ln), "")  # the numbers can mean something else in another JDK, so ask for the names
        if re.search(r"\bavx2\b", names) and not re.search(r"\bavx512|\bsha\b|\brtm\b", names):
            return use
    return "generic"


def clean(env):
    """The environment without what every Java process would act on. The build gets these variables back under their own names."""
    return {("TANDOOR_ENV_" if k in JVM_ENV else "") + k: v for k, v in env.items()}


def start_print(root, home, env):
    """All that decides which Gradle is started, and how. A process that is brought back has these from the main branch."""
    key = _keys()[1]; mac = lambda *v: hmac.new(key, "\0".join(["start", *map(str, v)]).encode(errors="surrogateescape"), "sha256").hexdigest()  # with the key, because passwords can be among it
    tandoor = Path(__file__).resolve().parent.parent; files = []
    for f in (Path(root) / "gradle/wrapper/gradle-wrapper.properties", Path(root) / "gradle.properties", Path(root) / "gradle/gradle-daemon-jvm.properties", Path(home) / "gradle.properties"):
        files.append(hashlib.sha256(f.read_bytes() if f.exists() else b"-").hexdigest())
    path = [p for p in env.get("PATH", "").split(os.pathsep) if not p or Path(os.path.realpath(p)) != tandoor]  # Java looks programs up in the PATH it had first. Where Tandoor is in it depends on the order of the CI steps, and does not matter
    return {"the Gradle version, or gradle.properties": mac(*files), "the language, the time zone or HOME": mac(*(f"{k}={env.get(k)}" for k in ("TZ", "LANG", "LC_ALL", "LC_CTYPE", "HOME"))), "PATH (it has other folders, or in another order; run the same CI steps, such as setup-java and setup-node, in the same order on both)": mac(*path), "the Java options": mac(*_once(env))}


def _write(folder, args, env):
    folder.mkdir(parents=True, exist_ok=True); folder.chmod(0o700); (folder / "up").unlink(missing_ok=True); (folder / "env").write_text("\0".join(env))
    (folder / "args").write_text("\n".join([*args, "--no-watch-fs"])); (folder / "props").write_text(_props(env))


def drop(out):
    """-> were there any?"""
    old = list(Path(out).glob("warm.*"))
    for f in old:
        f.unlink()
    return bool(old)


def erase(folder):
    """The command line and the properties can hold passwords."""
    for n in ("args", "props", "env", "up"):
        (folder / n).unlink(missing_ok=True)


def _name(n):
    return hmac.new(_keys()[1], n.encode(errors="surrogateescape"), "sha256").hexdigest()[:16]


def fits(src, root, home, env):
    """Is there one already, started the same way, and without a variable that this run no longer has? It may have been taken away because it is secret."""
    try:
        meta = json.loads((src / "warm.json").read_text()); jh = java_home()
        return jh is not None and meta["format"] == 3 and (meta["java_home"], meta["java"], meta["start"]) == (str(jh), _java_print(jh), start_print(root, home, env)) and set(meta["names"]) <= {_name(n) for n in env}
    except (OSError, ValueError, KeyError):
        return False


def _keys():
    k = os.environ["GRADLE_ENCRYPTION_KEY"].encode()
    return hmac.new(k, b"tandoor warm: encrypt", "sha256").hexdigest(), hmac.new(k, b"tandoor warm: sign", "sha256").digest()


def _cipher(way, iv, **kw):
    key, _ = _keys()  # through the environment, which other users cannot read, unlike the command line
    return subprocess.Popen(["openssl", "enc", way, "-aes-256-ctr", "-pbkdf2", "-iter", "1", "-S", iv, "-pass", "env:TANDOOR_WARM_KEY"], env=dict(os.environ, TANDOOR_WARM_KEY=key), stderr=subprocess.DEVNULL, **kw)


def _sum(path, extra):
    h = hmac.new(_keys()[1], extra.encode(), "sha256")
    if path:
        with open(path, "rb") as f:
            while b := f.read(1 << 20):
                h.update(b)
    return h.hexdigest()


def save(root, jdir, out, graph, args, env, home):
    """-> None when saved, otherwise why not."""
    drop(out); why = "it was stopped"
    try:
        why = _save(root, jdir, out, graph, args, env, home)
    finally:
        erase(jdir / "warm")
        if why:
            drop(out)
    return why


def _save(root, jdir, out, graph, args, env, home):
    jh = java_home()
    if not jh:
        return "JAVA_HOME is not a JDK with CRaC (for example Azul Zulu, `java-package: jdk+crac`)"
    if not (shutil.which("zstd") and shutil.which("openssl")):
        return "it needs zstd and openssl"
    gradle, jvm = graph.get("home"), graph.get("jvm")
    if not gradle or jvm is None:
        return "Gradle did not say where it is"
    if os.path.realpath(graph.get("java") or "") != os.path.realpath(jh):
        return f"the project runs Gradle with another JDK ({graph.get('java')}) than JAVA_HOME"
    if graph.get("agents") or any(w.startswith(("@", "-javaagent", "-agent", "-Xrun", "-XX:Flags", "-XX:VMOptionsFile")) for w in _words(env, *JVM_ENV)):
        return "Java is started with an agent or a file of options"
    ends = [e for e in graph.get("ending", ["unknown"]) if not e.startswith(QUIET) and not (e.startswith("com.gradle.") and "--no-scan" in args)]
    if ends and os.environ.get("TANDOOR_WARM_REPEAT") != "true":
        return f"this build does something whenever it ends ({', '.join(ends)[:200]}), such as sending a report, and warming up would do it 16 times more. TANDOOR_WARM_REPEAT=true allows that"
    lib = Path(gradle) / "lib"; before = (jdir / "graph.json").stat().st_mtime_ns
    agent = next((lib / "agents").glob("gradle-instrumentation-agent-*.jar"), None)
    if not agent:
        return "this Gradle has no instrumentation agent"
    t, lock = _folder(os.environ.get("RUNNER_TEMP"))
    try:
        cp = ":".join(map(str, sorted(lib.glob("*.jar"))))
        r = subprocess.run([str(jh / "bin/javac"), "-nowarn", "-d", str(t / "classes"), "-cp", cp, *map(str, sorted((HOME / "warm").rglob("*.java")))], capture_output=True, text=True, env=clean(env))
        if r.returncode:
            return "it does not know this version of Gradle: " + next((ln for ln in r.stderr.splitlines() if "error:" in ln), r.stderr[:200])
        folder = jdir / "warm"; _write(folder, args, env); (jdir / "running").write_text("1")
        cmd = [str(jh / "bin/java"), *jvm, f"-javaagent:{agent}", f"-Djdk.crac.resource-policies={HOME / 'warm/policies.yaml'}", f"-XX:CRaCCheckpointTo={t / 'image'}", "-XX:CPUFeatures=" + (os.environ.get("TANDOOR_WARM_CPU") or _cpu(jh, env)), "-XX:UseAVX=2",
               "-cp", f"{t / 'classes'}:{cp}", "TandoorBoot", gradle, str(t / "classes"), str(folder), os.environ.get("TANDOOR_WARM_ROUNDS") or "16", str(home)]
        libc = ctypes.CDLL(None)
        with open(folder / "log", "w") as log:
            try:
                subprocess.run(cmd, cwd=root, env=dict(env, GLIBC_TUNABLES=":".join(filter(None, [env.get("GLIBC_TUNABLES"), GLIBC])), **({"TANDOOR_ENV_GLIBC_TUNABLES": env["GLIBC_TUNABLES"]} if "GLIBC_TUNABLES" in env else {})), stdin=subprocess.DEVNULL, stdout=log, stderr=log, timeout=300, start_new_session=True, preexec_fn=lambda: libc.prctl(1, 9))  # when Tandoor is killed, it goes as well
            except subprocess.TimeoutExpired:
                return "it took too long"
            finally:
                (jdir / "running").unlink(missing_ok=True)
        img = t / "image/core.img"
        if not img.exists():
            said = [ln.strip() for ln in (folder / "log").read_text(errors="replace").splitlines() if "xception" in ln or "rror" in ln]
            return "Gradle could not be saved while running: " + (said[-1][:300] if said else "see " + str(folder / "log"))
        if (jdir / "graph.json").stat().st_mtime_ns != before:
            return "Gradle did not reuse the setup while warming up"
        why = _portable(img)
        if why:
            return why
        size = img.stat().st_size; step = (size // PARTS // 4096 + 1) * 4096; ivs = [os.urandom(8).hex() for _ in range(PARTS)]; names = [f"warm.{i}.bin" for i in range(PARTS)]
        for n, iv, at in zip(names, ivs, range(0, PARTS * step, step)):  # in parts, so that every processor can help to unpack
            with open(img, "rb") as f, open(out / n, "wb") as o:
                z = subprocess.Popen(["zstd", "-q", "-8", "-T0", "-c"], stdin=subprocess.PIPE, stdout=subprocess.PIPE); c = _cipher("-e", iv, stdin=z.stdout, stdout=o); z.stdout.close(); f.seek(at); left = step
                while left and (b := f.read(min(left, 1 << 20))):
                    z.stdin.write(b); left -= len(b)
                z.stdin.close()
                if z.wait() or c.wait():
                    return "it could not be packed"
        meta = dict(format=3, start=start_print(root, home, env), names=sorted(map(_name, env)), ivs=ivs, step=step, java=_java_print(jh), java_home=str(jh), engine=(t / "image/engine").read_text(), size=size, sums=[_sum(out / n, iv) for n, iv in zip(names, ivs)])
        (out / "warm.json").write_text(json.dumps(dict(meta, sum=_sum(None, json.dumps(meta, sort_keys=True)))))
    finally:
        shutil.rmtree(t, ignore_errors=True); lock.close()
    return None


def _folder(base):
    """A folder for a process that is not encrypted. A job that was killed may have left one: those are removed."""
    for old in Path(base or tempfile.gettempdir()).glob("tandoor-warm-*"):
        try:
            with open(old / "lock") as f:
                fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); shutil.rmtree(old, ignore_errors=True)
        except OSError:
            pass
    d = Path(tempfile.mkdtemp(prefix="tandoor-warm-", dir=base)); lock = open(d / "lock", "w"); fcntl.flock(lock, fcntl.LOCK_EX); return d, lock


class Unpack:
    """Unpacks in the background while Tandoor looks at the change."""
    def __init__(self, src, root, home, env):
        self.given = root, home, env; self.why = None; self.dir = self.lock = self.jdir = None; self.src = Path(src); self.t = threading.Thread(target=self._go, daemon=True); self.t.start()

    def _go(self):
        try:
            self.why = self._unpack()
        except Exception as e:  # noqa: BLE001 - whatever is wrong with it, Gradle can start without it
            self.why = f"it cannot be read ({e})"

    def _unpack(self):
        meta = json.loads((self.src / "warm.json").read_text()); given = meta.pop("sum"); jh = java_home()
        if not jh or str(jh) != meta["java_home"] or _java_print(jh) != meta["java"]:
            return "it was made with another JDK"
        if meta["format"] != 3 or not hmac.compare_digest(given, _sum(None, json.dumps(meta, sort_keys=True))):
            return "its signature is wrong"
        now = start_print(*self.given); other = [k for k in now if meta["start"].get(k) != now[k]]
        if other:
            return "since it was saved, something has changed: " + "; ".join(other)
        base = os.environ.get("TANDOOR_WARM_DIR") or ("/dev/shm" if os.path.isdir("/dev/shm") and shutil.disk_usage("/dev/shm").free > 3 * meta["size"] else os.environ.get("RUNNER_TEMP"))
        self.dir, self.lock = _folder(base); (self.dir / "engine").write_text(meta["engine"]); img = self.dir / "core.img"; img.touch(0o600); os.truncate(img, meta["size"])

        def part(i, iv, was):
            f = self.src / f"warm.{i}.bin"
            with open(f, "rb") as a, open(img, "r+b") as o:
                o.seek(i * meta["step"]); c = _cipher("-d", iv, stdin=a, stdout=subprocess.PIPE); z = subprocess.Popen(["zstd", "-q", "-d", "--no-sparse", "-c"], stdin=c.stdout, stdout=o); c.stdout.close()
                same = hmac.compare_digest(was, _sum(f, iv)); return z.wait() == 0 == c.wait() and same
        with ThreadPoolExecutor(PARTS) as ex:
            ok = all(list(ex.map(part, range(PARTS), meta["ivs"], meta["sums"])))
        return None if ok and img.stat().st_size == meta["size"] else "it is damaged"

    def command(self, jdir, args, env):
        self.t.join()
        if self.why:
            return None
        try:
            self.jdir = jdir; _write(jdir / "warm", args, env)
        except Exception as e:  # noqa: BLE001
            self.why = f"it cannot be started ({e})"; return None
        return [str(java_home() / "bin/java"), f"-XX:CRaCRestoreFrom={self.dir}"]

    def up(self, jdir):
        return (jdir / "warm/up").exists()

    def wipe(self):
        """Once the process is back nothing opens the file again, and what is open stays readable."""
        if self.dir:
            shutil.rmtree(self.dir, ignore_errors=True); self.dir = None

    def close(self):
        self.t.join(); self.wipe()
        if self.lock:
            self.lock.close()
        if self.jdir:
            erase(self.jdir / "warm")
