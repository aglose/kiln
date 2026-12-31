"""Single-runner Kotlin checkpoint smoke test. No Android project, CI environment or uploads."""
from pathlib import Path
import hashlib
import mmap
import os
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from tandoorlib import warm

base = Path('/home/runner/probe')
zulu = base / 'zulu'
java = zulu / 'bin/java'
jars = base / 'jars'
worker = base / 'worker'
train = base / ('training-' + os.urandom(12).hex())
target = base / 'target-project'
env = dict(PATH='/usr/bin:/bin', HOME=str(base), LANG='C.UTF-8', GLIBC_TUNABLES=warm.GLIBC)
os.chdir(base)
train.mkdir()
target.mkdir()
image = base / 'checkpoint'
packed = base / 'core.img.zst'
cp = [worker, *sorted(jars.glob('kotlin-build-tools-api-*.jar')), *jars.glob('kotlin-stdlib-2.5.0.jar')]
assert len(cp) >= 3
options = ['-Xmx6g', '-XX:+UseParallelGC', '-XX:ReservedCodeCacheSize=512m', '-Xss8m', '-XX:+ExitOnOutOfMemoryError',
           '-Djava.awt.headless=true', '--add-opens=java.base/java.lang=ALL-UNNAMED', '--enable-native-access=ALL-UNNAMED',
           '-XX:+UseTransparentHugePages', '-XX:FreqInlineSize=40', '-XX:Tier4InvocationThreshold=20000',
           '-XX:Tier4MinInvocationThreshold=2400', '-XX:Tier4CompileThreshold=60000', '-XX:Tier4BackEdgeThreshold=160000',
           '-XX:CPUFeatures=' + warm._cpu(zulu, env), '-XX:UseAVX=2', '-Duser.home=' + str(base),
           '-Djdk.crac.resource-policies=' + str(ROOT / 'warm/policies.yaml')]
cmd = ['-cp', ':'.join(map(str, cp)), 'tandoor.Worker']
nonce = os.urandom(12).hex()
marker = 'PublicTrainingSymbol' + nonce
literal = 'OnlyInSourceBody' + os.urandom(12).hex()
filename = 'OnlyInRequest' + os.urandom(12).hex() + '.kt'
training = train / filename
training.write_text('package training\nclass ' + marker + ' { val text = "' + literal + '" }\n' +
                    ''.join(f'data class Item{i}(val i: Int, val a: String = "x")\n' for i in range(80)))
test = target / 'Unrelated.kt'
test.write_text('package example\ndata class Greeting(val text: String = "hello")\n')

def message(file, relative=False):
    out = file.parent / 'classes'
    if relative:
        file, out = file.name, Path("relative-out")
    fields = [('step','kotlin'), ('source',file), ('out',out), ('arg','-no-stdlib'), ('arg','-no-reflect'),
              ('lib',jars/'kotlin-stdlib-2.5.0.jar'), *(('compiler',j) for j in sorted(jars.glob('*.jar')))]
    return ''.join(f'{k}\t{v}\n' for k,v in fields) + '\n'

def ask(p, request):
    p.stdin.write(request)
    p.stdin.flush()
    answer = []
    while (line := p.stdout.readline()) not in ('', '\n'):
        answer.append(line)
    if 'ok\ttrue\n' not in answer:
        # Only fixed diagnostic categories, never raw messages.
        print('worker failed', [w for w in ('NoClassDefFoundError','ClassNotFoundException','IllegalArgumentException','LinkageError','Compilation','ExceptionInInitializerError') if w in ''.join(answer)])
        raise RuntimeError('worker failed')
    return [a for a in answer if a.startswith('log\t')]

def run(args, cwd):
    return sp.Popen([java, *args], env=env, cwd=cwd, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL, text=True)

def compile_test(p, cwd):
    root = cwd / 'relative-out'
    shutil.rmtree(root, ignore_errors=True)
    logs = ask(p, message(cwd / 'Unrelated.kt', relative=True))
    files = {str(f.relative_to(root)): f.read_bytes() for f in root.rglob('*') if f.is_file()}
    assert any(f.endswith('.class') for f in files) and any(f.endswith('.kotlin_module') for f in files)
    p.communicate('step\texit\n\n', timeout=20)
    assert p.returncode == 0
    return files, logs

cold = compile_test(run([*options,*cmd], target),target)
shutil.copy(test,train/test.name)
print('cold compile passed')
(train / 'request').write_text(message(training))
start = time.monotonic()
p = run([*options,'-XX:CRaCCheckpointTo=' + str(image), *cmd[:-1], 'tandoor.CheckpointTraining'], train)
p.wait(timeout=120)
print('compile + checkpoint (s)', round(time.monotonic()-start,3))
core = image / 'core.img'
assert core.is_file()
with open(core,'rb') as stream, mmap.mmap(stream.fileno(),0,access=mmap.ACCESS_READ) as data:
    for name, item in [('source_file',filename),('source_symbol',marker),('source_literal',literal),('training_cwd',str(train))]:
        print('retained',name,any(data.find(item.encode(codec))>=0 for codec in ('utf-8','utf-16-le')))
assert warm._portable(core) is None
sp.run(['zstd','-q','-10','-T0',core,'-o',packed],check=True)
print('bytes',core.stat().st_size,packed.stat().st_size)
def digest(file):
    with open(file,'rb') as f:
        return hashlib.file_digest(f, 'sha256').digest()
# Only valid for this job. No image or manifest can be loaded from elsewhere.
trusted = (digest(packed),digest(image/'engine'))
def tools():
    return [(j, digest(j)) for j in sorted(jars.glob('*.jar'))]
locked = tools()

class Declined(Exception):
    pass

def timeout(*args):
    raise Declined("timeout")

signal.signal(signal.SIGALRM, timeout)

def guarded(cwd, dest, negative):
    start = time.monotonic()
    if tools() != locked:
        raise Declined("tool-path")
    actual = (digest(packed),digest(image/'engine'))
    if actual != (None if negative == "digest" else trusted):
        raise Declined("digest")
    verified = time.monotonic()
    sp.run(['zstd','-q','-d','-T0',packed,'-o',dest/'core.img'],check=True)
    shutil.copy(image/'engine',dest)
    (base / 'expected').write_text(f'{cwd}\n{train}\n')
    unpack = time.monotonic()
    p = run(['-XX:CRaCRestoreFrom=' + str(dest / 'missing' if negative == "failed-start" else dest)], cwd)
    try:
        signal.alarm(15)
        state = p.stdout.readline().split()
        if len(state)!=10 or state[0]!='state':
            raise Declined("failed-start")
        print('live buffer, prior user.dir, target user.dir, absolute input, absolute output, same input, OS cwd, chains, loaders', *state[1:])
        if state[1] != "false":
            raise AssertionError("request reader retained")
        if state[3:8] != ["true"] * 5:
            raise Declined("stale-cwd")
        ask(p,'step\tping\n\n')
        ready = time.monotonic()
        print('verify/unpack/first ping (s)',*(round(t,3) for t in (verified-start,unpack-verified,ready-unpack)))
        return p
    except (RuntimeError, BrokenPipeError):
        p.kill()
        p.wait(timeout=10)
        raise Declined("ping")
    except BaseException:
        if p.poll() is None:
            p.kill()
        p.wait(timeout=10)
        raise
    finally:
        signal.alarm(0)

def check(cwd, expected):
    with tempfile.TemporaryDirectory(dir='/dev/shm') as folder:
        try:
            p = guarded(cwd,Path(folder),expected)
            route = "restored"
        except (Declined, OSError, sp.CalledProcessError) as exc:
            route = str(exc) if isinstance(exc,Declined) else "startup-error"
            fresh_cp = [worker, *sorted(jars.glob('kotlin-build-tools-api-*.jar')), *jars.glob('kotlin-stdlib-2.5.0.jar')]
            p = run([*options,'-cp', ':'.join(map(str,fresh_cp)), 'tandoor.Worker'],cwd)
        print("expected",expected,"route",route)
        # No retry after dispatch. Neither type of compiler may read the
        # previous directory's fixture or put an output in that directory.
        parity = compile_test(p,cwd) == cold
        print("relative input and output parity",parity)
        assert parity and route == expected

check(train,'restored')
shutil.rmtree(train/'relative-out')
(train/test.name).write_text('package wrong\nclass StaleInput\n')
check(target,'stale-cwd')
assert not (train/'relative-out').exists()
check(target,'digest')
check(target,'failed-start')
train.rename(base / 'moved')
check(target,'stale-cwd')
jars = jars.rename(base / 'relocated-jars')
check(target,'tool-path')
