"""Hosted-only analyzer screen. Retain no source, recordings, class names or raw output."""
from hashlib import sha256
import os
from pathlib import Path
import subprocess
import sys
from threading import Event, Thread
from time import time
import clean_race as race
import lint_tune as tune

HERE = Path(__file__).resolve().parent
JAVA = Path(os.environ["JAVA_HOME"]) / "bin"
PROFILE = race.RACE / 'analysis.jfr'
JFR = [f"-XX:StartFlightRecording=name=analysis,settings={HERE}/lint_profile.jfc", "-XX:FlightRecorderOptions=stackdepth=512", "-Xlog:jfr+startup=off"]


def analyze():
    if PROFILE.is_file():
        subprocess.run([JAVA/'java', '-Xmx2g', HERE/'AnalyzerSamples.java', PROFILE], check=True)
        PROFILE.unlink()
    else:
        print('No profile available')


def periodic_dump(done):
    # The worker exits without running shutdown hooks. Save samples while it is alive.
    while not done.wait(15):
        for pid in race.ours():
            try:
                if b'tandoor.Worker' in Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0'):
                    tmp = PROFILE.with_suffix('.next.jfr')
                    p = subprocess.run([JAVA/'jcmd', str(pid), 'JFR.dump', 'name=analysis', f'filename={tmp}'],
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
                    if not p.returncode and tmp.is_file():
                        tmp.replace(PROFILE)
            except (OSError, subprocess.TimeoutExpired):
                pass


def control(case):
    race.wipe(race.RACE, race.gradle_home())
    race.prepare()
    for tool in race.TOOLS:
        race.fresh(tool)
        print('Preparing', tool)
        if tool == 'tandoor' and case == 'stability':
            done = Event()
            t = Thread(target=periodic_dump, args=(done,), daemon=True)
            t.start()
            try:
                env = dict(race.environment(tool), TANDOOR_JAVA_OPTIONS=' '.join(JFR))
                race.run(race.APP, env, race.command(tool, False), 'stability profile')
            finally:
                done.set()
                t.join()
            analyze()
        else:
            race.build(tool, False)
        race.stop_all()
    for tool in race.TOOLS:
        output, stats = race.clean(tool)
        end = time()
        race.stop_all()
        result = race.keep(tool, output)
        if case == 'lint' and tool == 'tandoor':
            stats['lint_and_finish'] = round(end - next(race.APP.glob('.tandoor/*/LintJobs.java')).stat().st_mtime, 3)
        print(case, tool, stats, result)
    differences = race.check(race.environment('tandoor'))
    print('Control comparison passed, other differences:', len(differences))


def replay(resolution=False):
    if resolution:
        race.prepare()
        race.fresh('tandoor')
        race.build('tandoor', False)
        race.stop_all()
        output, stats = race.clean('tandoor')
        race.stop_all()
        print(stats, race.keep('tandoor', output))
    env = race.environment('tandoor')
    home = Path(env['ANDROID_HOME']) / 'cmdline-tools' / env['TANDOOR_CMDLINE_TOOLS']
    launcher, = race.APP.glob('.tandoor/*/LintJobs.java')
    jobs = sorted(race.APP.glob('.tandoor/*/*/lint/arguments'), key=tune.size, reverse=True)
    assert len(jobs) == 17 and all(f.with_suffix('.code').exists() and f.with_suffix('.text').exists() for f in jobs)
    def outputs():
        return tune.reports(jobs) | {str(p): sha256(p.read_bytes()).hexdigest() for p in race.APP.rglob('*baseline*.xml')}
    expected = outputs()
    settings = {
        "current": [],
        "huge pages": ["-XX:+UseTransparentHugePages"],
        "shallower C2": ["-XX:MaxInlineLevel=6"],
        "later C1": ["-XX:Tier3InvocationThreshold=400", "-XX:Tier3MinInvocationThreshold=200",
                     "-XX:Tier3CompileThreshold=4000", "-XX:Tier3BackEdgeThreshold=120000"],
        "inline hash reads": ["-XX:CompileCommand=quiet", "-XX:CompileCommand=inline,java.util.HashMap::getNode",
                              "-XX:CompileCommand=inline,java.util.concurrent.ConcurrentHashMap::get"],
    }
    order = [*settings, *reversed(settings), "profile"]
    if resolution:
        code = launcher.read_text()
        marker = 'application.registerService(service, new LintMemo(lint));'
        assert code.count(marker) == 1 and code.count('System.exit(0);') == 1
        candidate = code.replace(marker, marker + ' CallResolution.install(application);')
        candidate = candidate.replace('System.exit(0);', 'CallResolution.done(); System.exit(0);')
        candidate += (HERE/'CallResolution.java').read_text()
        counts = race.RACE/'resolution.stats'
        settings = {'current': [], 'verify': ['-Dverify.calls=true', f'-Dcall.stats={counts}'], 'memo': []}
        order = ['verify', 'current', 'memo', 'memo', 'current']
    for name in order:
        if resolution:
            launcher.write_text(code if name == 'current' else candidate)
        for job in jobs:
            for f in (*job.parent.glob("results.*"), job.with_suffix(".text"), job.with_suffix(".code")):
                f.unlink(missing_ok=True)
        flags = settings.get(name, [JFR[0] + f',filename={PROFILE},dumponexit=true', *JFR[1:]])
        cmd = [JAVA/'java', '-Xmx4096m', '-XX:+ExitOnOutOfMemoryError', '-XX:ReservedCodeCacheSize=512m', *tune.TIER4,
               *tune.SWEEP, '-XX:FreqInlineSize=70', *tune.PARALLEL, f'-Dcom.android.tools.lint.bindir={home}', *flags,
               '-cp', home/'lib/lint-classpath.jar', launcher, '3', *jobs]
        race.settle()
        before, busy, start = race.available(), race.cpu(), time()
        low = before
        p = subprocess.Popen(cmd, cwd=race.APP, env=env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while p.poll() is None:
            low = min(low, race.available())
            try:
                p.wait(timeout=.25)
            except subprocess.TimeoutExpired:
                if time()-start > 360:
                    p.kill()
                    p.wait()
                    raise race.Failed("replay timed out")
        seconds = time()-start
        p.stdin.close()
        assert not p.returncode
        assert outputs() == expected, "reports, messages, exit codes or baselines changed"
        print(name, 'seconds', round(seconds, 2), 'CPU', round(race.cpu()-busy, 1), 'MiB', before-low, 'identical files', len(expected))
        if name == 'verify':
            requests, hits, changes = map(int, counts.read_text().split())
            print('requests', requests, 'repeated', hits, 'identity changed', changes)
            if changes or not hits:
                raise race.Failed("Repeated lookup unsuitable")
    if not resolution:
        analyze()


if __name__ == '__main__':
    if os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise SystemExit('Requires a hosted runner')
    try:
        if sys.argv[1] == 'control':
            control(os.environ['CASE'])
        else:
            replay(sys.argv[1] == "resolution")
    except Exception as error:
        frame = error.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        detail = str(error) if isinstance(error, race.Failed) else ''
        sys.exit(f'Failed: {type(error).__name__} {detail} ({Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno})')
