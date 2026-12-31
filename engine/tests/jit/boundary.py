"""Single-runner Kotlin checkpoint smoke test. No Android project, CI environment or uploads."""
from pathlib import Path
import hashlib
import mmap
import os
import shutil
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
train = base / 'train'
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

def message(file):
    out = file.parent / 'classes'
    shutil.rmtree(out, ignore_errors=True)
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
    if request.startswith('step\tping'):
        print('live', [s.strip() for s in answer if s.split('\t')[0] in ('matching-cwd','chains','loaders')])
    return [a for a in answer if a.startswith('log\t')]

def run(args, cwd):
    return sp.Popen([java, *args], env=env, cwd=cwd, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL, text=True)

def compile_test(p):
    logs = ask(p, message(test))
    root = test.parent / 'classes'
    files = {str(f.relative_to(root)): f.read_bytes() for f in root.rglob('*') if f.is_file()}
    assert any(f.endswith('.class') for f in files) and any(f.endswith('.kotlin_module') for f in files)
    p.communicate('step\texit\n\n', timeout=20)
    assert p.returncode == 0
    return files, logs

cold = compile_test(run([*options,*cmd], target))
print('cold compile passed')
p = run([*options,'-XX:CRaCCheckpointTo=' + str(image), *cmd], train)
for _ in range(3):
    ask(p, message(training))
p.stdin.write('step\tcheckpoint\n\n')
p.stdin.flush()
p.wait(timeout=90)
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
trusted = (digest(packed),digest(image/'engine'))
def check(moved):
    with tempfile.TemporaryDirectory(dir='/dev/shm') as folder:
        dest = Path(folder)
        start = time.monotonic()
        assert (digest(packed),digest(image/'engine')) == trusted
        verified = time.monotonic()
        sp.run(['zstd','-q','-d','-T0',packed,'-o',dest/'core.img'],check=True)
        shutil.copy(image/'engine',dest)
        unpack = time.monotonic()
        p = run(['-XX:CRaCRestoreFrom=' + folder], target)
        try:
            ask(p,f'step\tping\ntarget\t{target}\n\n')
            ready = time.monotonic()
            print('restore',moved,'verify/unpack/first ping (s)',*(round(t,3) for t in (verified-start,unpack-verified,ready-unpack)))
            print('parity',moved,compile_test(p)==cold)
        except (RuntimeError, BrokenPipeError):
            print('restore or compile failed',moved)
        finally:
            if p.poll() is None:
                p.kill()
                p.wait(timeout=10)

check('working-directory')
train.rename(base / 'moved')
check('training-directory-removed')
jars = jars.rename(base / 'relocated-jars')
check('tool-path-removed')
