"""Self-contained Android evaluation. Also embedded in the standalone Rust executable."""
import argparse
import ctypes
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
import zipfile


class Blocked(Exception):
    pass


def require(condition, message):
    if not condition:
        raise Blocked(message)


def snapshot():
    """Host CPU ticks and available/free bytes. Never attribute host usage to a process."""
    try:
        if sys.platform == "linux":
            ticks = list(map(int, Path("/proc/stat").read_text().splitlines()[0].split()[1:9]))
            kb = re.search(r"MemAvailable:\s+(\d+)", Path("/proc/meminfo").read_text())
            return sum(ticks), ticks[3] + ticks[4], int(kb[1]) * 1024
        if sys.platform == "darwin":
            lib = ctypes.CDLL(None)
            host = lib.mach_host_self()
            def stats(kind):
                buf = (ctypes.c_uint * 64)()
                count = ctypes.c_uint(len(buf))
                if lib.host_statistics(host, kind, buf, ctypes.byref(count)):
                    raise OSError("host_statistics")
                return buf
            cpu = stats(3)
            return sum(cpu[:4]), cpu[2], stats(2)[0] * os.sysconf("SC_PAGE_SIZE")
    except (OSError, AttributeError, ValueError, TypeError, IndexError):
        pass


def execute(cmd, cwd, env, label):
    before = snapshot()
    start = time.monotonic()
    p = subprocess.run(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                       text=True, errors="replace")
    sample = {"seconds": time.monotonic() - start}
    after = snapshot()
    if before and after and after[0] > before[0]:
        sample["hostCpuPct"] = 100 * (1 - (after[1]-before[1]) / (after[0]-before[0]))
        sample["hostMemoryDeltaMiB"] = (before[2]-after[2]) / 1048576
    if p.returncode:
        # Never persist raw build output, environment or credentials in a report.
        detail = p.stderr or p.stdout
        try:
            detail = "\n".join(e["message"] for e in json.loads(p.stdout)["errors"])
        except (ValueError, KeyError, TypeError):
            pass
        secret = env.get("GRADLE_ENCRYPTION_KEY")
        if secret:
            detail = detail.replace(secret, "[redacted]")
        print(detail[-1800:], file=sys.stderr)
        raise Blocked(f"{label} exited {p.returncode}. See terminal diagnostics.")
    return p.stdout, sample


def clone(project, dest, env):
    def git(*args):
        return execute(["git", "-C", project, *args], project, env, "Git")[0].strip()
    top = Path(git("rev-parse", "--show-toplevel")).resolve()
    rev = git("rev-parse", "HEAD")
    # Borrow immutable Git objects for the lifetime of the disposable copy.
    git("clone", "-q", "--shared", "--no-checkout", str(top), str(dest))
    execute(["git", "checkout", "-q", "--detach", rev], dest, env, "Checkout")
    root = dest / project.relative_to(top)
    require(root.resolve().is_relative_to(dest.resolve()), "Project outside checkout")
    require(not (dest / ".gitmodules").exists(), "This benchmark does not populate Git submodules.")
    for path in dest.rglob("*"):
        if path.is_symlink():
            require(path.resolve().is_relative_to(dest.resolve()), "External symlink in checkout")
    if (project / "local.properties").is_file():
        shutil.copy2(project / "local.properties", root / "local.properties")
    require((root / "gradlew").is_file() and os.access(root / "gradlew", os.X_OK), "Commit an executable gradlew at the project root before benchmarking.")
    return root, rev


def select_app(model, module):
    apps = [m for m in model["modules"] if m["kind"] == "androidApplication"]
    choices = [m["path"] for m in apps]
    if module:
        apps = [m for m in apps if m["path"] == module]
    elif ":app" in choices:
        apps = [m for m in apps if m["path"] == ":app"]
    require(len(apps) == 1, "Select one Android application with --module. Found " +
            (", ".join(choices) or "none"))
    return apps[0]


def test_results(files):
    results = []
    for path in files:
        if path.is_dir():
            results.extend(test_results(list(path.glob("*.xml"))))
            continue
        for test in ET.parse(path).iter("testcase"):
            state = next((k for k in ("failure", "error", "skipped") if test.find(k) is not None), "pass")
            results.append((test.get("classname"), test.get("name"), state))
    require(results, "No unit tests executed")
    require(any(r[2] == "pass" for r in results), "No passing tests")
    return sorted(results)


def lint_results(files):
    require(files, "Missing XML lint report")
    findings = []
    for file in files:
        root = ET.parse(file).getroot()
        require(root.tag == "issues", "Unexpected lint XML format")
        for issue in root.iter("issue"):
            loc = issue.find("location")
            where = (Path(loc.get("file","")).name, loc.get("line","")) if loc is not None else ("","")
            findings.append((issue.get("id"), issue.get("severity"), *where))
    return sorted(findings)


def apk_identity(badging):
    line = next((s for s in badging.splitlines() if s.startswith("package: ")), "")
    fields = dict(re.findall(r" (name|versionCode|versionName)='([^']*)'", line))
    require(fields.get("name"), "Missing APK application ID")
    return fields


def inspect_package(path, marker, bundle):
    with zipfile.ZipFile(path) as z:
        manifest = "base/manifest/AndroidManifest.xml" if bundle else "AndroidManifest.xml"
        require(z.read(manifest), "Missing manifest")
        dex = [n for n in z.namelist() if re.fullmatch(r"(?:base/dex/)?classes\d*\.dex", n)]
        require(dex, "No DEX output")
        if marker:
            require(any(marker.encode() in z.read(n) for n in dex), "Edit marker missing in DEX")
    sha = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024*1024), b""):
            sha.update(block)
    return sha.hexdigest()


def probe_text(value, extra=False):
    text = 'package tandoor.benchmark\nclass TandoorEditProbe {\n    fun value(): String = "' + value + '"\n'
    if extra:
        text += '    fun added(): String = "' + value + '_added"\n'
    return text + '}\n'


class Race:
    def __init__(self, args, td, temp, report, env):
        self.args, self.td, self.temp, self.report = args, td, temp, report
        self.env = env.copy()
        for k in ("TANDOOR_OUT", "TANDOOR_MODEL", "TANDOOR_CACHE", "TANDOOR_VERIFY"):
            self.env.pop(k, None)
        self.env.update(TANDOOR_STORE=str(temp / "store"), TANDOOR_STRICT_IMPORT="1")
        self.variant = args.variant

        self.roots = {}
        self.tools = ["Gradle", "Tandoor"]
        if not args.project_gradle_only:
            self.tools.append("Gradle tuned")

    def prepare(self):
        project = self.args.project.resolve()
        for tool in self.tools:
            root, rev = clone(project, self.temp / tool, self.env)
            require(self.report.setdefault("commit", rev) == rev, "HEAD changed during checkout")
            self.roots[tool] = root
        root = self.roots["Tandoor"]
        sdk = self.env.get("ANDROID_HOME") or self.env.get("ANDROID_SDK_ROOT")
        if not sdk and (root / "local.properties").is_file():
            match = re.search(r"^sdk\.dir\s*=\s*(.+)$", (root / "local.properties").read_text(), re.M)
            if match:
                sdk = match[1].strip()
        self.env["ANDROID_HOME"] = sdk or str(Path.home() / ("Library/Android/sdk" if sys.platform == "darwin" else "Android/Sdk"))
        print("Importing", rev[:10], self.variant or "default variant", flush=True)
        variant = ["--variant", self.variant] if self.variant else []
        raw, cost = execute([self.td, "import", *variant, "--json"], root, self.env, "Gradle import")
        self.report["import"] = cost
        data = json.loads(raw)
        require(data["ok"] and not data.get("gaps"), "Import reported compatibility gaps")
        model = json.loads((root / ".tandoor/gradle.json").read_text())
        app = select_app(model, self.args.module)
        self.variant = app["variant"]
        require(not self.args.variant or self.variant == self.args.variant, "Gradle resolved a different variant")
        self.report["variant"] = self.variant
        self.cap = self.variant[0].upper() + self.variant[1:]
        self.module = app["path"]
        tools = Path(self.env["ANDROID_HOME"]) / "build-tools"
        self.aapt = tools / str(app["android"].get("buildTools")) / "aapt2"
        if not self.aapt.exists():
            self.aapt = max(tools.glob("*/aapt2"), default=self.aapt)
        self.directory = Path(app["dir"])
        for r in self.roots.values():
            require((r / self.directory).resolve().is_relative_to(r.resolve()), "External application directory")
        self.report.update(module=self.module, gradle=model.get("gradle"),
                           applications=[m["path"] for m in model["modules"] if m["kind"] == "androidApplication"],
                           buildTypes=[b["name"] for b in app["android"].get("buildTypes", [])])
        self.lock = (root / "tandoor.lock").read_bytes()
        self.probes = []
        for src in app.get("variantSources", {}).get("kotlin", []):
            folder = Path(src).resolve()
            if folder.is_relative_to(root) and folder.is_dir() and "main" in folder.relative_to(root).parts:
                self.probes = [r / folder.relative_to(root) / "TandoorEditProbe.kt" for r in self.roots.values()]
                break
        save(self.args.out, self.report)
        print("Selected", self.module, self.variant, "· Gradle", model.get("gradle"), flush=True)

    def gradle_command(self, task):
        return ["./gradlew", self.module.rstrip(":") + ":" + task, *self.args.gradle_arg]

    def run(self, tool, job, marker=None, verify=False):
        root = self.roots[tool]
        env = self.env.copy()
        app = root / self.directory
        bundle = job == "Bundle"
        clean = job in ("Clean APK", "Bundle", "Unit tests", "Lint")
        task = {"Bundle":"bundle"+self.cap, "Unit tests":"test"+self.cap+"UnitTest",
                "Lint":"lint"+self.cap}.get(job, "assemble"+self.cap)
        if tool != "Tandoor":
            if clean:
                execute(["./gradlew", "clean"], root, env, "Gradle clean")
            cmd = self.gradle_command(task)
            if tool == "Gradle tuned":
                cmd += ["--configuration-cache", "--parallel"]
                if not clean:
                    cmd.append("--build-cache")
            if clean:
                cmd += ["--no-build-cache"]
        else:
            command = {"Unit tests":"test", "Lint":"lint"}.get(job, "build")
            cmd = [self.td, command, self.module, "--variant", self.variant, "--locked", "--json"]
            if bundle:
                cmd += ["--bundle"]
            if clean or verify:
                env.update(TANDOOR_OUT=str(self.temp / "fresh"), TANDOOR_CACHE="off")
                fresh = self.temp / "fresh"
                if fresh.exists():
                    shutil.rmtree(fresh)
                if command != "lint":
                    cmd.append("--once")
        raw, sample = execute(cmd, root, env, tool + " " + job)
        if tool == "Tandoor":
            report = json.loads(raw)
            require(report["ok"] and (root / "tandoor.lock").read_bytes() == self.lock, "Lock or build changed")
        if job == "Unit tests":
            paths = list((app / "build/test-results" / task).glob("TEST-*.xml")) if tool != "Tandoor" else [
                root / m["xml"] for m in report["modules"] if m.get("xml")]
            result = test_results(paths)
            sample["tests"] = len(result)
        elif job == "Lint":
            paths = list((app / "build/reports").glob("lint-results-"+self.variant+".xml")) if tool != "Tandoor" else [
                root / f for m in report["reports"] for f in m["files"] if f.endswith(".xml")]
            result = lint_results(paths)
            sample["findings"] = len(result)
        else:
            key = "bundle" if bundle else "apk"
            if tool != "Tandoor":
                paths = list((app / "build/outputs" / key).rglob("*.aab" if bundle else "*.apk"))
                require(len(paths) == 1, "Expected one Gradle package, found " + str(len(paths)))
                path = paths[0]
            else:
                path = root / report[key]
            result = inspect_package(path, marker, bundle)
            sample.update(sha256=result, bytes=path.stat().st_size)
            if not bundle:
                badging, _ = execute([self.aapt, "dump", "badging", path], root, env, "APK identity")
                identity = apk_identity(badging)
                sample["identity"] = identity
        return sample, result

    def pair(self, row, index, marker=None):
        pair = {}
        results = {}
        order = self.tools[index % len(self.tools):] + self.tools[:index % len(self.tools)]
        for tool in order:
            if tool == "Gradle tuned" and "tuningIssue" in row:
                continue
            try:
                pair[tool], results[tool] = self.run(tool, row["job"], marker)
            except ERRORS as exc:
                if tool != "Gradle tuned":
                    raise
                row["tuningIssue"] = str(exc)
        if "identity" in pair["Tandoor"]:
            require(all(s["identity"] == pair["Tandoor"]["identity"] for s in pair.values()),
                    "Application ID or version differs from Gradle")
        if row["job"] in ("Unit tests", "Lint"):
            for tool, observed in results.items():
                if observed != results["Tandoor"]:
                    row["unscored"] = pair
                    difference = sorted(set(observed) ^ set(results["Tandoor"]))
                    labels = ", ".join(sorted({str(entry[0]) for entry in difference})[:8])
                    raise Blocked(f"{tool} and Tandoor reports differ ({len(observed)} vs {len(results['Tandoor'])}). {labels}")
        elif row["job"] in ("Unchanged", "Undo"):
            require(results["Tandoor"] == self.initial, "APK differs from the original Tandoor build")
        elif marker:
            _, reference = self.run("Tandoor", row["job"], marker, verify=True)
            require(reference == results["Tandoor"], "Incremental APK differs from a clean Tandoor build")
        row["pairs"].append(pair)
        print(f'{row["job"]} {index+1}/{self.args.rounds} · ' +
              " · ".join(f"{k} {v['seconds']:.3f}s" for k,v in pair.items()), flush=True)
        save(self.args.out, self.report)

    def record(self, job):
        row = {"job": job, "pairs": [], "status": "running"}
        self.report["jobs"].append(row)
        return row

    def independent(self, job):
        row = self.record(job)
        try:
            for i in range(self.args.rounds):
                self.pair(row, i)
            row["status"] = "checked"
        except ERRORS as exc:
            row.update(status="blocked", reason=str(exc))
            print(job, exc, file=sys.stderr)
        save(self.args.out, self.report)

    def warm(self):
        for tool in self.tools[:]:
            try:
                _, result = self.run(tool, "Warm-up")
            except ERRORS as exc:
                if tool != "Gradle tuned":
                    raise
                self.report["tuningIssue"] = str(exc)
                self.tools.remove(tool)
                continue
            if tool == "Tandoor":
                self.initial = result
        self.independent("Unchanged")
        rows = [self.record(name) for name in ("Body edit", "Add function", "Undo")]
        owned = set()
        try:
            require(self.probes and all(not f.exists() and f.parent.is_dir() for f in self.probes),
                    "No suitable main Kotlin source directory for the edit fixture")
            for i in range(self.args.rounds):
                for f in self.probes:
                    with f.open("x") as seed:
                        owned.add(f)
                        seed.write(probe_text("td_probe_seed"))
                for tool in self.tools[:]:
                    try:
                        self.run(tool, "Seed", "td_probe_seed")
                    except ERRORS as exc:
                        if tool != "Gradle tuned":
                            raise
                        self.tools.remove(tool)
                        for row in rows:
                            row["tuningIssue"] = str(exc)
                value = f"td_probe_body_{i}"
                for f in self.probes:
                    f.write_text(probe_text(value))
                self.pair(rows[0], i, value)
                for f in self.probes:
                    f.write_text(probe_text(value, True))
                self.pair(rows[1], i, value + "_added")
                for f in self.probes:
                    f.unlink()
                self.pair(rows[2], i)
            for row in rows:
                row["status"] = "checked"
        except ERRORS as exc:
            for row in rows:
                if len(row["pairs"]) == self.args.rounds:
                    row["status"] = "checked"
                else:
                    row.update(status="blocked", reason=str(exc))
            print("Edit sequence:", exc, file=sys.stderr)
        finally:
            for f in owned:
                f.unlink(missing_ok=True)
            save(self.args.out, self.report)

    def benchmark(self):
        self.prepare()
        self.independent("Clean APK")
        try:
            self.warm()
        except ERRORS as exc:
            self.record("Warm builds").update(status="blocked", reason=str(exc))
        if not self.args.quick:
            for job in ("Unit tests", "Lint", "Bundle"):
                self.independent(job)


ERRORS = (Blocked, OSError, ValueError, KeyError, TypeError, zipfile.BadZipFile, ET.ParseError)


def render(report):
    # Local file, no external scripts, fonts, telemetry or fetch requests.
    data = json.dumps(report).replace("<", "\\u003c")
    return r"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Tandoor · Android benchmark</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#f7f7f3;color:#182827;font:15px/1.5 system-ui,sans-serif;font-variant-numeric:tabular-nums}
main{margin:auto;width:min(1060px,92%);padding:24px 0 64px}header,nav,.line,.stats{display:flex;align-items:center;gap:14px;flex-wrap:wrap}
header{border-bottom:1px solid #ccd3cf;padding-bottom:20px}header b{font-size:20px;letter-spacing:-1px}
svg{width:30px;height:30px}a{color:inherit;text-underline-offset:4px;margin-left:auto}
h1{font-size:clamp(30px,5vw,56px);letter-spacing:-.055em;line-height:1.1;margin:38px 0 10px;overflow-wrap:anywhere}
p,small,footer{color:#526261}p{margin:5px 0 20px}.stats{background:#133432;color:#fff;padding:26px 4%;border-radius:12px;gap:24px;margin:28px 0}
.stats div{flex:1;min-width:110px;color:#c2d9d5}.stats strong{display:block;font-size:32px;color:#fff;letter-spacing:-1px}
nav{margin:28px 0 12px}select,button{font:inherit;padding:8px 12px;background:white;border:1px solid #cdd4cf;border-radius:7px;color:inherit;cursor:pointer}
button[aria-pressed=true]{background:#183a38;color:white}select{margin-left:auto}
details{border-top:1px solid #ced5d0;padding:18px 0}summary{display:grid;grid-template-columns:23% 1fr 19%;gap:14px;align-items:center;cursor:pointer}
summary::-webkit-details-marker{display:none}summary strong:before{content:"＋ ";color:#59716b}details[open] summary strong:before{content:"− "}
summary small{display:block;font-size:12px}.delta{text-align:right;font-weight:650;font-size:18px;color:#08755b}.loss{color:#b73818}
.line{display:grid;grid-template-columns:96px 1fr 74px;gap:8px;font-size:13px;margin:4px 0}.line span:last-child{text-align:right}
.track{background:#e6eae6;height:11px;border-radius:3px;position:relative}.track i{display:block;background:#8598aa;height:100%;border-radius:3px}
.track.td i{background:#00806c}.track.tuned i{background:#435975}.tick{height:17px;position:absolute;top:-3px;border-left:2px dashed #e89037}
.warning{color:#963719;overflow-wrap:anywhere}table{margin:14px 0;width:100%;font-size:13px;text-align:right;border-collapse:collapse}td,th{padding:5px;border-bottom:1px solid #dde2de}td:first-child,th:first-child{text-align:left}pre{overflow:auto;background:#fff;padding:16px;font-size:13px}footer{padding:20px 0;border-top:1px solid #ced5d0;font-size:13px}
@media(max-width:680px){summary{grid-template-columns:1fr auto;gap:5px}summary>div:nth-child(2){grid-column:1/-1;grid-row:2}.stats{gap:12px}.stats div{min-width:90px;font-size:12px}.stats strong{font-size:24px}select{margin:0}nav{gap:6px;font-size:13px}}
</style>
<main><header><svg viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" rx="9" fill="#133432"/><path d="M6 9h20M11 16h10M14 23h4" stroke="#ffae55" stroke-width="4"/></svg><b>Tandoor</b> Android benchmark<a href="results.json">Raw JSON ↗</a></header>
<h1 id="project"></h1><p id="info"></p><div id="note" class="warning"></div><section class="stats" id="stats"></section>
<nav><button data-filter="all" aria-pressed="true">All jobs</button><button data-filter="loss">Slower</button><button data-filter="miss">Below target</button>
<select id="sort" aria-label="Sort results"><option value="worst">Largest losses first</option><option value="best">Largest wins first</option><option value="time">Longest first</option></select></nav>
<p><small>Median wall time per job · Dashed mark = 25% of the fastest Gradle median · Open a job for samples</small></p>
<div id="rows"></div>
<footer>Each job uses its own scale. Clean jobs exclude cleanup and disable build caches. Tuned Gradle enables parallel execution and configuration caching, plus the build cache for warm jobs. Warm edits use a synthetic Kotlin class. APK checks cover the manifest, DEX and edit markers. Tandoor edits must match its own clean APK. This does not prove runtime equivalence with Gradle. CPU is host-wide busy time. Memory is the change in host free or available MiB, which can be negative. Neither is per-process peak usage.</footer></main>
<script>
const report=/*REPORT*/, $=id=>document.getElementById(id);
const median=vs=>{vs.sort((a,b)=>a-b);return (vs[Math.floor(vs.length/2)]+vs[Math.floor((vs.length-1)/2)])/2};
const fmt=v=>v<1?(v*1000).toFixed(1)+' ms':v.toFixed(2)+' s';
const tools=['Gradle','Gradle tuned','Tandoor'];
const jobs=report.jobs.map(row=>{
 const times={};
 for(const tool of tools)if(row.pairs.length&&row.pairs.every(p=>p[tool]))times[tool]=median(row.pairs.map(p=>p[tool].seconds));
 const base=Math.min(times.Gradle,times['Gradle tuned']??Infinity);
 const delta=row.status==='checked'?100*(1-times.Tandoor/base):null;
 return {...row,times,base,delta};
});
$('project').textContent=report.project;
$('info').textContent=[report.module,report.variant,report.commit?.slice(0,10),report.date,report.gradle&&'Gradle '+report.gradle,report.elapsedSeconds&&fmt(report.elapsedSeconds)+' total',report.rounds+' round(s)',report.status].filter(Boolean).join('  ·  ');
$('note').textContent=[report.reason,report.tuningIssue,report.rounds<3?'Preliminary sample. Run at least three rounds for a comparison.':''].filter(Boolean).join(' ');
const valid=jobs.filter(j=>j.delta!==null);
for(const [label,value] of [['Faster jobs',valid.filter(j=>j.delta>0).length+' / '+valid.length],['At 75% target',valid.filter(j=>j.delta>=75).length],['Blocked',jobs.filter(j=>j.status==='blocked').length],['One-time import',report.import?fmt(report.import.seconds):'—']]){
 const d=document.createElement('div'),v=document.createElement('strong');v.textContent=value;d.append(v,label);$('stats').append(d)
}
let filter='all';
function draw(){
 const rows=$('rows');rows.replaceChildren();
 const visible=jobs.filter(j=>filter==='all'||j.delta!==null&&j.delta<(filter==='loss'?0:75));
 visible.sort((a,b)=>a.delta===null?b.delta===null?0:1:b.delta===null?-1:$('sort').value==='time'?b.times.Tandoor-a.times.Tandoor:($('sort').value==='best'?-1:1)*(a.delta-b.delta));
 if(!visible.length)rows.textContent=jobs.length?'No matching jobs.':'No measurements yet. Check the status above.';
 for(const j of visible){
  const d=document.createElement('details'),summary=document.createElement('summary');
  const name=document.createElement('strong'),bars=document.createElement('div'),badge=document.createElement('div');
  name.textContent=j.job;badge.className='delta'+(j.delta<0?' loss':'');
  badge.textContent=j.delta===null?j.status:j.delta===0?'Even':Math.abs(j.delta).toFixed(1)+'% '+(j.delta>0?'less':'more');
  const max=Math.max(...Object.values(j.times));
  for(const [tool,value] of Object.entries(j.times)){
   const line=document.createElement('div');line.className='line';
   const td=tool==='Tandoor';
   line.innerHTML='<span>'+tool+'</span><div class="track '+(td?'td':tool==='Gradle'?'':'tuned')+'"><i style="width:'+100*value/max+'%"></i>'+(td?'<span class="tick" style="left:'+25*j.base/max+'%"></span>':'')+'</div><span>'+fmt(value)+'</span>';
   bars.append(line)
  }
  if(j.delta!==null){const small=document.createElement('small');small.textContent=j.delta>=75?'Target met':fmt(j.times.Tandoor-j.base/4)+' above target';badge.append(small)}
  summary.append(name,bars,badge);d.append(summary);
  const pairs=j.unscored?[...j.pairs,j.unscored]:j.pairs;
  if(pairs.length){
   const table=document.createElement('table');
   table.innerHTML='<tr><th>Host metrics</th><th>Busy CPU</th><th>Memory change</th></tr>';
   for(const tool of tools){
    const samples=pairs.map(p=>p[tool]).filter(Boolean);
    if(!samples.length)continue;
    const stat=(key,unit)=>samples.every(s=>Number.isFinite(s[key]))?median(samples.map(s=>s[key])).toFixed(1)+unit:'—';
    const tr=table.insertRow();
    for(const v of [tool,stat('hostCpuPct','%'),stat('hostMemoryDeltaMiB',' MiB')])tr.insertCell().textContent=v
   }
   d.append(table)
  }
  const raw=document.createElement('pre');raw.textContent=JSON.stringify(j.unscored?{checked:j.pairs,unscored:j.unscored}:j.pairs,null,2);d.append(raw);rows.append(d);
  if(j.reason||j.tuningIssue){const msg=document.createElement('p');msg.className='warning';msg.textContent=j.reason||'Tuned Gradle unavailable. '+j.tuningIssue;rows.append(msg)}
 }
}
for(const b of document.querySelectorAll('button'))b.onclick=()=>{filter=b.dataset.filter;for(const el of document.querySelectorAll('button'))el.setAttribute('aria-pressed',el===b);draw()};
$('sort').onchange=draw;draw();
</script></html>""".replace("/*REPORT*/", data)



def save(out, report):
    for row in report["jobs"]:
        if row["status"] != "checked":
            continue
        medians = {tool: statistics.median(p[tool]["seconds"] for p in row["pairs"])
                   for tool in row["pairs"][0] if all(tool in p for p in row["pairs"])}
        best = min(t for name, t in medians.items() if name != "Tandoor")
        row.update(medians=medians, reductionPct=100*(1-medians["Tandoor"]/best))
    tmp = out / "results.tmp"
    tmp.write_text(json.dumps(report, indent=2))
    tmp.replace(out / "results.json")
    page = out / "index.tmp"
    page.write_text(render(report))
    page.replace(out / "index.html")


def main(argv, embedded=None):
    p = argparse.ArgumentParser(prog="tandoor benchmark", description="Compare Gradle and Tandoor on disposable copies of trusted Android Git HEAD.")
    p.add_argument("-p", "--project", type=Path, default=Path.cwd())
    p.add_argument("--module", help="application path, e.g. :app")
    p.add_argument("--variant", help="Gradle variant (default from import)")
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--project-gradle-only", action="store_true", help="skip the additional parallel configuration-cache Gradle arm")
    p.add_argument("--quick", action="store_true", help="omit clean unit tests, lint and bundle")
    p.add_argument("--out", type=Path, help="new private report directory outside the repository")
    p.add_argument("--gradle-arg", action="append", default=[], help="repeatable Gradle flag, e.g. --gradle-arg=--configuration-cache")
    p.add_argument("--engine", default=embedded, help="existing Tandoor engine executable")
    args = p.parse_args(argv)
    if args.rounds < 1 or (args.variant and not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]*", args.variant)):
        p.error("use a positive round count and a simple variant name")
    if sys.version_info < (3,9):
        p.error("Python 3.9+ required")
    if any(not arg.startswith("-") for arg in args.gradle_arg):
        p.error("--gradle-arg accepts flags only")
    if args.out is None:
        args.out = Path.home() / "tandoor-results" / datetime.datetime.now().strftime("benchmark-%Y%m%d-%H%M%S-%f")
    args.out = args.out.expanduser().resolve()
    project = args.project.resolve()
    git_root = next((p for p in (project, *project.parents) if (p / ".git").exists()), project)
    if args.out.is_relative_to(git_root):
        p.error("place --out outside the project")
    try:
        args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    except OSError as exc:
        p.error(str(exc))
    started = time.monotonic()
    report = dict(project=args.project.resolve().name, variant=args.variant, rounds=args.rounds,
                  date=datetime.date.today().isoformat(), jobs=[], status="running")
    env = os.environ.copy()
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        env.pop(key, None)
    save(args.out, report)
    print("Report:", args.out / "index.html", flush=True)
    try:
        require((args.project / "gradlew").is_file(), "Run at an Android project root containing gradlew or use -p PATH.")
        if args.engine:
            td = Path(args.engine).expanduser().resolve()
        else:
            engine = Path(__file__).resolve().parents[1] / "engine"
            print("Preparing release engine…", flush=True)
            execute(["cargo", "build", "--release", "--locked", "-p", "tandoor", "--target-dir",
                     str(engine / "target")], engine, env, "Cargo")
            td = engine / "target/release/tandoor"
        require(td.is_file(), "Engine not found. Supply --engine PATH.")
        report["engineSha256"] = hashlib.sha256(td.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory(prefix="td-race-") as d:
            race = Race(args, str(td), Path(d).resolve(), report, env)
            try:
                race.benchmark()
            finally:
                if "Tandoor" in race.roots:
                    subprocess.run([td, "stop"], cwd=race.roots["Tandoor"], env=race.env, capture_output=True)
        partial = any(r["status"] != "checked" or "tuningIssue" in r for r in report["jobs"])
        report["status"] = "partial" if partial or "tuningIssue" in report else "complete"
    except ERRORS as exc:
        report.update(status="blocked", reason=str(exc))
        print(exc, file=sys.stderr)
    except KeyboardInterrupt:
        report.update(status="interrupted")
    finally:
        report["elapsedSeconds"] = time.monotonic() - started
        save(args.out, report)
    for row in report["jobs"]:
        if "reductionPct" in row:
            delta = row["reductionPct"]
            print(f"{row['job']:<18}{abs(delta):6.1f}% {'less' if delta >= 0 else 'more'} time vs fastest Gradle")
    print(report["status"], "·", args.out / "index.html")
    return 0 if report["status"] == "complete" else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[2:], sys.argv[1]))
