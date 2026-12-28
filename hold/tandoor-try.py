#!/usr/bin/env python3
"""Times your own Gradle project with and without Tandoor, a prototype that keeps one Gradle build open between edits.

  python3 tandoor-try.py PROJECT TASK [FILE FILE] [--rounds N] [--check] [--out FOLDER] [-- extra gradle arguments]

  PROJECT   folder that holds gradlew
  TASK      full task path, such as :app:assembleDebug
  FILE      up to two .kt or .java files to edit. Left out, it picks the two most often committed ones, in different modules
  --rounds  timed edits of each kind for each method (default 3, or 1 if that would take more than 45 minutes)
  --check   only find out whether Tandoor can hold this project; no timing, no edits

It adds one small function to each file, changes it for every timed build, and puts the files back at the end.
Results go to a folder in tandoor-results in your home folder, unless you name another with --out.
Everything stays on this computer. See README.md.
"""
import argparse, glob, hashlib, json, os, platform, re, shutil, signal, statistics, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
OLDEST, NEWEST = (8, 5), (9, 9)                       # Gradle versions the prototype has been tried on
SKIP = {'.git', '.gradle', '.kotlin', '.idea', 'node_modules'}
METHODS = [('plain', './gradlew'), ('watch', './gradlew -t'), ('quick', 'Tandoor, affected tasks only'), ('full', 'Tandoor, every task checked')]
MARK = b'tandoorTry'                                     # in the name of every function this script adds


def say(text=''): print(text, flush=True)
def alive(process): return process is not None and process.poll() is None


class Stop(Exception): """Something went wrong that the person should read about."""


class Edits:
    """The files that get edited. A copy is kept on disk, so even a killed run can be undone."""
    def __init__(self, files, out):
        self.files, self.out, self.keep, self.count, self.seed = files, out, os.path.join(out, 'originals'), 0, int(time.time()) % 1000000 * 1000
        self.bytes = {f: open(f, 'rb').read() for f in files}
        for f, b in self.bytes.items():
            if MARK in b: raise Stop(f'{f} still holds an edit from an earlier or running Tandoor test. Put it back first, with git or with:\n  python3 tandoor-try.py --undo RESULTS-FOLDER')
        self.plans = {f: self.plan(f) for f in files}; self.suffix = dict.fromkeys(files, '')
        if files:
            os.makedirs(self.keep)
            for i, f in enumerate(files): shutil.copy2(f, os.path.join(self.keep, str(i)))
            with open(os.path.join(self.keep, 'files.json'), 'w') as o: json.dump(files, o)

    def plan(self, f):
        try: text = self.bytes[f].decode('utf-8')
        except UnicodeDecodeError: raise Stop(f'{f} is not UTF-8 text. Name another file.')
        name = 'tandoorTry' + hashlib.sha1(f.encode()).hexdigest()[:8]; end = '\r\n' if '\r\n' in text else '\n'
        if f.endswith('.kt'): return text, f'{end}{end}public fun {name}%s(): Int {{{end}    return %d{end}}}{end}', ''
        at = text.rstrip().rfind('}')
        if at < 0: raise Stop(f'{f} has no closing brace to add a method before. Name another file.')
        return text[:at], f'{end}    public static int {name}%s() {{ return %d; }}{end}', text[at:]

    def edit(self, case):
        """Changes what the added function returns. A signature edit gives it a new name too; any other edit keeps the name it has."""
        f, signature = case; self.count += 1; head, body, tail = self.plans[f]; n = self.seed + self.count
        if signature: self.suffix[f] = f'_{n}'
        with open(f, 'w', encoding='utf-8', newline='') as o: o.write(head + body % (self.suffix[f], n) + tail)

    def restore(self):
        failed = []
        for f, b in self.bytes.items():
            try:
                if os.path.exists(f) and open(f, 'rb').read() == b: continue
                with open(f, 'wb') as o: o.write(b)
            except OSError as e: failed.append(f'{f}: {e}')
        if failed: raise Stop('Could not put these files back:\n  ' + '\n  '.join(failed) + f'\nThe originals are safe. Fix the cause, then run:\n  python3 tandoor-try.py --undo {self.out}')
        shutil.rmtree(self.keep, ignore_errors=True)


def pick_files(project):
    """The two most often committed main source files, from different modules."""
    r = subprocess.run(['git', '-C', project, 'log', '-n', '600', '--no-merges', '--relative', '--name-only', '--format=', '--', '*.kt', '*.java'], capture_output=True, text=True)
    count = {}
    for line in r.stdout.splitlines():
        if re.search(r'(^|/)src/(main|commonMain|androidMain|jvmMain)/', line): count[line] = count.get(line, 0) + 1
    chosen, modules = [], set()
    for line in sorted(count, key=lambda x: (-count[x], x)):
        module = line.split('/src/')[0]; path = os.path.join(project, line)
        if module in modules or module.split('/')[0] in ('buildSrc', 'build-logic') or not os.path.isfile(path): continue
        chosen.append(path); modules.add(module)
        if len(chosen) == 2: return chosen
    raise Stop('Could not pick two files from the git history. Name two source files after the task.')


class Try:
    def __init__(self, a):
        self.a, self.project = a, os.path.realpath(a.project); self.rows, self.children, self.held, self.notes = [], [], None, []; self.quiet = False
        self.out = os.path.realpath(a.out or os.path.join(os.path.expanduser('~'), 'tandoor-results', time.strftime('%Y%m%d-%H%M%S')))
        self.dir = os.path.join(self.out, 'hold'); self.requests = 0; self.edits = None; self.seen = {}

    # ---- plain Gradle
    def gradle(self, *more): return [*([] if os.access(os.path.join(self.project, 'gradlew'), os.X_OK) else ['/bin/sh']), './gradlew', '--console=plain', '--no-build-cache', '--no-scan', *more, *self.a.extra]

    def log(self, name): return os.path.join(self.out, name + '.log')

    HELD = ('--no-configuration-cache', '-Dorg.gradle.unsafe.isolated-projects=false')   # what the held build needs

    def plain(self, name='plain', *flags):
        path = self.log(name); t = time.time()
        with open(path, 'w') as o:
            p = subprocess.Popen(self.gradle(*flags, self.a.task), cwd=self.project, stdout=o, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True); self.children.append(p); p.wait(); self.children.remove(p)
        took = time.time() - t; text = open(path, errors='replace').read()
        if p.returncode: raise Stop(f'./gradlew {self.a.task} failed. The end of its output:\n\n' + '\n'.join(text.rstrip().splitlines()[-25:]) + f'\n\nAll of it: {path}')
        if name == 'first': self.quiet = '> Task' not in text
        elif 'Starting a Gradle Daemon' in text: self.fresh(name)
        return took, set(re.findall(r'^> Task (\S+)$', text, re.M))

    def fresh(self, name): self.notes.append(f'Gradle started a new background process during the {name} builds, so some plain Gradle times may be too slow. Close other programs and run again.') if not any('new background' in n for n in self.notes) else None

    def note(self, phase, method, case, took, **more):
        self.rows.append(dict(phase=phase, method=method, case=self.cases.index(case) if case else None, seconds=round(took, 3), **more))
        extra = ''.join(f'  checked every task, because {v}' for k, v in more.items() if k == 'why' and v)
        say(f'    {self.names[self.cases.index(case)] if case else "no change":14} {took:7.1f} s{"  (warming up)" if phase == "warm" else ""}{extra}')

    # ---- the held build
    def hold(self):
        os.makedirs(self.dir); o = open(self.log('hold'), 'w')
        cmd = self.gradle(*self.HELD, '-I', os.path.join(HERE, 'tandoor.init.gradle'), '-Dhold.dir=' + self.dir, '-Dhold.jar=' + os.path.join(HERE, 'tandoor-walk.jar'), '-Dhold.after=' + self.a.task, f'-Dhold.owner={os.getpid()}', self.a.task, ':tandoorHold')
        t = time.time(); self.held = subprocess.Popen(cmd, cwd=self.project, stdout=o, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True); self.children.append(self.held)
        while not os.path.exists(os.path.join(self.dir, 'ready')):
            time.sleep(0.05)
            if not alive(self.held):
                text = open(self.log('hold'), errors='replace').read(); cause = re.search(r'\* What went wrong:\n(.*?)\n\* Try', text, re.S)
                raise Stop('Tandoor could not hold this project. Gradle said:\n\n' + (cause[1].strip()[:1500] if cause else '\n'.join(text.rstrip().splitlines()[-15:])) + f'\n\nAll of it: {self.log("hold")}')
        self.info = json.load(open(os.path.join(self.dir, 'ready'))); self.groups = set(open(os.path.join(self.dir, 'groups')).read().split('\n'))
        self.skip = set(self.info['buildDirs']) | {self.out}; self.seen = self.scan()
        if self.info['indexErrors']: self.notes.append(f"Tandoor could not list the files of {self.info['indexErrors']} task(s), so it checked those every time.")
        return time.time() - t

    def scan(self):
        """Size, time and identity of every file in every repository of the build, leaving out build output."""
        found, todo = {}, list(self.info['repos'])
        while todo:
            try: entries = list(os.scandir(todo.pop()))
            except OSError: continue
            for e in entries:
                try:
                    if e.is_dir(follow_symlinks=False):
                        if e.name not in SKIP and e.path not in self.skip: todo.append(e.path)
                    else: s = e.stat(); found[e.path] = (s.st_mtime_ns, s.st_size, s.st_ino)
                except OSError: found[e.path] = None
        return found

    def ask(self, everything):
        """One request, as a real tool would do it: look at the disk, work out what changed, then build."""
        t = time.time(); now = self.scan(); changed = [f for f in now.keys() | self.seen.keys() if now.get(f) != self.seen.get(f)]; self.seen = now; looked = time.time() - t
        self.requests += 1; n = self.requests; lines = ['ALL' if everything else 'AUTO'] + ['FILE ' + f for f in changed]
        part = os.path.join(self.dir, 'part'); open(part, 'w').write('\n'.join(lines) + '\n'); os.rename(part, os.path.join(self.dir, f'req-{n}')); answer = os.path.join(self.dir, f'res-{n}')
        while not os.path.exists(answer):
            time.sleep(0.002)
            if not alive(self.held): raise Stop(f'The held build ended by itself. See {self.log("hold")}')
        took = time.time() - t; r = json.load(open(answer))
        hb = r.get('handback') or []
        if hb and hb[0][0] in self.edits.files: raise Stop(f'{hb[0][0]} is not compiled by {self.a.task}, or it belongs to a build plugin, so Tandoor would have to start again. Name a file that this task compiles.')
        if hb: raise Stop('Tandoor says the project setup changed, so the held build is out of date:\n  ' + '\n  '.join(f'{f}: {w}' for f, w in r['handback'][:5]) + '\nThis can happen if something rewrites a build file on every build.')
        bad = [x for x in r['run'] if x.get('error')]
        if bad: raise Stop('A task failed inside the held build:\n  ' + '\n  '.join(f"{x.get('path')}: {x['error'][:600]}" for x in bad[:3]))
        why = r.get('checkedAll') or []; worked = [x['path'] for x in r['run'] if x.get('didWork') and not x['path'].startswith('transform ') and 'ompile' in x['path']]
        return took, dict(looking=round(looked, 3), changed=len(changed), checked=len(r['run']), compiled=len(worked), why='' if not why or everything else f'{os.path.basename(why[0][0])} is {why[0][1]}' if why[0][0].startswith('/') else f'{why[0][0]}: {why[0][1]}')

    def release(self):
        if alive(self.held) and not os.path.exists(os.path.join(self.dir, 'ready')): self.end(self.held)      # still starting: same as Ctrl-C on ./gradlew
        if alive(self.held):
            open(os.path.join(self.dir, 'stop'), 'w').close()
            try: self.held.wait(300)
            except subprocess.TimeoutExpired: self.end(self.held)
        if self.held in self.children: self.children.remove(self.held)

    # ---- ./gradlew -t
    def watch(self, plan, patience):
        path = self.log('watch'); o = open(path, 'w'); r, w = os.pipe()     # Gradle stops watching when its input closes, so keep it open
        p = subprocess.Popen(self.gradle('-t', self.a.task), cwd=self.project, stdin=r, stdout=o, stderr=subprocess.STDOUT, start_new_session=True); self.children.append(p); os.close(r)
        def waits(n, limit):
            t = time.time()
            while open(path, errors='replace').read().count('Waiting for changes') < n:
                time.sleep(0.02)
                if not alive(p) or time.time() - t > limit: return False
            return True
        try:
            if not waits(1, 1800): self.notes.append('./gradlew -t did not start watching, so it was not timed.'); return
            time.sleep(3); n = 1
            for phase, f in plan:
                before = os.path.getsize(path); self.edits.edit(f); t = time.time(); n += 1; ok = waits(n, patience); took = time.time() - t
                if not ok or 'BUILD SUCCESSFUL' not in open(path, errors='replace').read()[before:]: self.notes.append('./gradlew -t stopped rebuilding, so its times are incomplete.'); return
                self.note(phase, 'watch', f, took); time.sleep(1.5)
        finally:
            if 'Starting a Gradle Daemon' in open(path, errors='replace').read(): self.fresh('watch')
            os.close(w); self.end(p); self.children.remove(p)

    def end(self, p):
        """Ends a Gradle client that this script started, and nothing else."""
        for s in (signal.SIGINT, signal.SIGTERM, signal.SIGKILL):
            if not alive(p): return
            try: os.killpg(p.pid, s); p.wait(15)
            except (subprocess.TimeoutExpired, ProcessLookupError): pass

    # ---- the whole test
    def run(self):
        a = self.a
        if os.name == 'nt': raise Stop('This prototype runs on macOS and Linux only. On Windows, use WSL.')
        if not os.path.exists(os.path.join(self.project, 'gradlew')): raise Stop(f'There is no gradlew in {self.project}.')
        if not re.fullmatch(r'(:[^:\s]+)+', a.task): raise Stop('Give the full task path, starting with a colon, such as :app:assembleDebug.')
        props = os.path.join(self.project, 'gradle/wrapper/gradle-wrapper.properties'); m = re.search(r'gradle-(\d+)\.(\d+)[^/]*\.zip', open(props).read()) if os.path.exists(props) else None; v = (int(m[1]), int(m[2])) if m else None
        if v and v < OLDEST: raise Stop(f'This project uses Gradle {v[0]}.{v[1]}. The prototype needs {OLDEST[0]}.{OLDEST[1]} or newer.')
        if v and v > NEWEST: say(f'Note: Gradle {v[0]}.{v[1]} is newer than the versions this was tried on, so it may not start.')
        files = [os.path.realpath(f) for f in a.files] or ([] if a.check else pick_files(self.project))
        for f in files:
            if not os.path.isfile(f) or not f.endswith(('.kt', '.java')): raise Stop(f'{f} is not a .kt or .java file.')
        if len(files) > 2 or len(set(files)) != len(files): raise Stop('Name one or two different files.')
        up = self.out
        while True:
            if os.path.exists(up) and os.path.samefile(up, self.project): raise Stop('Choose a results folder outside the project, so the logs cannot affect the build or end up in git.')
            if up == os.path.dirname(up): break
            up = os.path.dirname(up)
        os.makedirs(self.out); self.edits = Edits([] if a.check else files, self.out)
        say(f'Project  {self.project}\nTask     {a.task}'); [say(f'File {"AB"[i]}   {f}') for i, f in enumerate(self.edits.files)]; say(f'Results  {self.out}\n')

        say('First build with ./gradlew'); took, _ = self.plain('first'); say(f'    {took:.1f} s')
        if a.check:
            say('Starting the held build'); took = self.hold(); say(f'    ready after {took:.0f} s: {self.info["tasks"]} tasks, {len(self.info["repos"])} repositories, Gradle {self.info["gradle"]}')
            took, r = self.ask(False); self.release(); say(f'    asked again with nothing changed: {took:.1f} s\n\nTandoor can hold this project. Run again without --check to time it.'); return
        F = self.edits.files; self.cases = [(f, False) for f in F] + [(F[-1], True)]; self.names = [f'file {"AB"[i]}' for i in range(len(F))] + [f'{"AB"[len(F) - 1]}, signature']
        warm = [('warm', c) for c in self.cases]
        def plain_edit(phase, c, check=False):
            self.edits.edit(c); took, ran = self.plain(); self.note(phase, 'plain', c, took)
            if check and not self.quiet and not any('ompile' in t for t in ran): raise Stop(f'{a.task} does not compile {c[0]}, so timing it would mean nothing. Name a file that this task compiles.')
            return took
        say('Warming up'); s = time.time(); times = [plain_edit('warm', c, True) for _ in range(2) for c in self.cases]; one = (time.time() - s) / len(times); worst = max(times)
        minutes = lambda rounds: max(1, round((one * len(F + [0]) * (1 + rounds) * 4 + took * 2) * 1.2 / 60))
        slow = not a.rounds and minutes(3) > 45; a.rounds = a.rounds or (1 if slow else 3); plan = warm + [('timed', c) for _ in range(a.rounds) for c in self.cases]
        if slow: say('    This project builds slowly, so each kind of edit is timed once. Use --rounds 3 for steadier numbers.'); self.notes.append('Each kind of edit was timed only once, so small differences mean little.')
        say(f'    Expect up to {minutes(a.rounds)} more minutes, plus the time your setup takes.')
        say('Starting the held build'); took = self.hold(); self.start = took; say(f'    ready after {took:.0f} s: {self.info["tasks"]} tasks, {len(self.info["repos"])} repositories')
        lost = [f for f in F if f not in self.seen]
        if lost: raise Stop(f'Tandoor cannot see {lost[0]}. It is outside the folders of the build and its modules, behind a linked folder, or in a build folder. Name another file.')
        for method, everything in (('full', True), ('quick', False)):        # affected-only goes last, so the check below is about it
            say(dict(METHODS)[method])
            for phase, c in (warm if everything and not slow else []) + plan:
                self.edits.edit(c); took, r = self.ask(everything)
                if not r['compiled']: raise Stop(f'Tandoor did not recompile {c[0]}, but ./gradlew does, so its times would be wrong. This is a fault in Tandoor. The details are in {self.dir}/res-{self.requests}.')
                self.note(phase, method, c, took, **r)
            took, r = self.ask(everything); self.note('idle', method, None, took, **r)
        self.release()
        say('Asking ./gradlew whether anything was missed'); _, first = self.plain('check-1', *self.HELD); _, second = self.plain('check-2', *self.HELD); self.missed = sorted(first - second - self.groups)
        say(f'    {len(self.missed)} task(s) redone' + (': ' + ', '.join(self.missed[:6]) if self.missed else '')); self.plain('settle')
        say('./gradlew'); later = [plain_edit(*x) for x in warm + plan]; self.note('idle', 'plain', None, self.plain()[0]); k = len(self.cases)
        before, after = statistics.median(times[k:]), statistics.median(later[k:2 * k])
        if after > before * 1.25: self.notes.append(f'./gradlew was {100 * (after / before - 1):.0f}% slower after the Tandoor builds than before them. The computer may have been hot or busy, which flatters Tandoor. Run again to be sure.')
        say('./gradlew -t'); self.watch(warm + plan, 120 + 10 * worst); self.report()

    def report(self):
        C = range(len(self.cases)); mid = {(m, i): statistics.median(v) for m, _ in METHODS for i in C for v in [[r['seconds'] for r in self.rows if r['method'] == m and r['case'] == i and r['phase'] == 'timed']] if v}
        idle = {r['method']: r['seconds'] for r in self.rows if r['phase'] == 'idle'}; w = max(len(n) for _, n in METHODS) + 2
        lines = ['Middle time from saving a file to a finished build, in seconds', '', ' ' * w + ''.join(f'{n:>14}' for n in self.names) + f'{"no change":>14}']
        for m, name in METHODS: lines.append(f'{name:{w}}' + ''.join(f'{mid[m, i]:14.1f}' if (m, i) in mid else f'{"-":>14}' for i in C) + (f'{idle[m]:14.1f}' if m in idle else f'{"-":>14}'))
        lines += ['', '"Signature" edits rename a public function each time, so Gradle also looks at every module that uses that one.', 'The other edits only change what a function returns.', '', 'Against the better of the two Gradle commands:']
        for m in ('quick', 'full'):
            saved = [100 * (1 - mid[m, i] / min(mid[x, i] for x in ('plain', 'watch') if (x, i) in mid)) for i in C]
            lines.append(f'  {dict(METHODS)[m]}: ' + '; '.join(f'{self.names[i]} {abs(v):.0f}% {"less" if v >= 0 else "more"} waiting' for i, v in enumerate(saved)))
        quick = [r for r in self.rows if r['method'] == 'quick' and r['phase'] == 'timed']; back = [r['why'] for r in quick if r['why']]
        if back: lines += ['', f'{len(back)} of {len(quick)} "affected tasks only" builds checked every task instead. The usual reason: {statistics.mode(back)}']
        looking = statistics.median(r['looking'] for r in self.rows if 'looking' in r)
        lines += ['', f'Tandoor times include finding the changed files itself ({looking:.2f} s of each).', f'Getting the held build ready took {self.start:.0f} s. A change to a build file means doing that again.',
                  f'After the last affected-only edits, ./gradlew redid {len(self.missed)} task(s) that it does not normally repeat' + (': ' + ', '.join(self.missed[:10]) + '. Tandoor may have missed that work.' if self.missed else ', so nothing Gradle can see was missed.'), *self.notes]
        text = '\n'.join(lines); say('\n' + text)
        with open(os.path.join(self.out, 'report.txt'), 'w') as o: o.write(text + '\n')
        kinds = [re.sub(r'.*:', '', t) for t in self.missed]
        share = dict(gradle=re.match(r'[\d.]*', self.info['gradle'])[0], system=platform.system(), machine=platform.machine(), cores=os.cpu_count(), tasks=self.info['tasks'], transforms=self.info['transforms'], builds=self.info['builds'], repositories=len(self.info['repos']), files=len(self.seen), rounds=self.a.rounds, ready_seconds=round(self.start, 1), redone=len(kinds), redone_compiles=sum('ompile' in k for k in kinds), warnings=len(self.notes),
                     cases=self.names, rows=[{k: v for k, v in r.items() if k != 'why'} | {'fell_back': bool(r.get('why'))} for r in self.rows])
        with open(os.path.join(self.out, 'share.json'), 'w') as o: json.dump(share, o, indent=1)
        say(f'\nSaved in {self.out}\nshare.json holds only numbers and versions. Everything else in that folder contains names and paths from your project.')

    def clean_up(self):
        try:
            if self.edits: self.edits.restore()
        finally:
            if alive(self.held): say('Files are back. Ending the held build.' if self.edits and self.edits.files else 'Ending the held build.'); self.release()
            for p in list(self.children): self.end(p)


def undo(folder):
    """Puts back files from a run that was killed before it could do so itself. Leaves a file alone if it holds no Tandoor edit."""
    keep = os.path.join(folder, 'originals'); listing = os.path.join(keep, 'files.json')
    if not os.path.exists(listing): raise Stop(f'Nothing to put back in {folder}.')
    spare = os.path.join(folder, 'before-undo')
    for i, f in enumerate(json.load(open(listing))):
        copy = os.path.join(keep, str(i)); original = open(copy, 'rb').read(); now = open(f, 'rb').read() if os.path.exists(f) else b''
        if now == original: say(f'Already as it was: {f}')
        elif MARK in now or original.startswith(now):
            os.makedirs(spare, exist_ok=True)
            with open(os.path.join(spare, str(i)), 'wb') as o: o.write(now)
            with open(f, 'wb') as o: o.write(original)
            say(f'Put back: {f}')
        else: say(f'Left alone, because it has no Tandoor edit: {f}')
    shutil.rmtree(keep)


def main():
    argv, extra = sys.argv[1:], []
    if '--' in argv: argv, extra = argv[:argv.index('--')], argv[argv.index('--') + 1:]
    if argv[:1] == ['--undo'] and len(argv) == 2: return undo(argv[1])
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, usage=argparse.SUPPRESS)
    p.add_argument('project', help=argparse.SUPPRESS); p.add_argument('task', help=argparse.SUPPRESS); p.add_argument('files', nargs='*', help=argparse.SUPPRESS); p.add_argument('--rounds', type=int, default=0, help=argparse.SUPPRESS); p.add_argument('--check', action='store_true', help=argparse.SUPPRESS); p.add_argument('--out', help=argparse.SUPPRESS)
    a = p.parse_args(argv); a.extra = extra; t = Try(a)
    def quit(*_): raise KeyboardInterrupt
    for g in (signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT): signal.signal(g, quit)
    try: t.run()
    except KeyboardInterrupt: raise Stop('Stopped.')
    finally:
        for g in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT): signal.signal(g, signal.SIG_IGN)   # nothing may interrupt putting files back
        t.clean_up()


if __name__ == '__main__':
    try: main()
    except Stop as e: sys.exit(f'\n{e}')
