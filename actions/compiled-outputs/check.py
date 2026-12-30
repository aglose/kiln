"""Compile a project from nothing, and check that starting from saved outputs gives the same files. Part of the action `compiled-outputs`.

Each build has a clone, a home folder and a store of its own, empty as on a new machine, so downloads count in the times. An
error here leaves the output `saving` unset, so nothing is saved, and the job fails, which is what deletes the older entries.
"""
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory, mkdtemp
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compiled_outputs as outputs
from compiled_outputs import env, say

RESTORED = "restored from the action cache"
# R8's log of why it kept each resource. When several references keep one, its threads decide which is named, so two clean builds
# differ. No step reads it, and it is in no APK or bundle. Only its content is left out: it must still be there.
VARIES = ("shrink", "r8/resources.txt")
ADDED = {".kt": "\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n", ".java": "\nfinal class TandoorOutputsCheck {}\n"}
# Not for the code of the project: ways to act as this job, and another source of results than the one that is checked.
HIDDEN = ("GH_TOKEN", "GITHUB_TOKEN", "GITHUB_OUTPUT", "GITHUB_ENV", "GITHUB_PATH", "GITHUB_STATE", "GITHUB_STEP_SUMMARY", "TANDOOR_OUT")


class Mismatch(Exception):
    """Saved outputs are not what a clean build makes."""


def git(root, *args):
    return subprocess.run(["git", "-c", "user.name=ci", "-c", "user.email=ci@example.org", "-c", "commit.gpgsign=false", *args], cwd=root,
                          check=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True).stdout.strip()


def clone(source, commit, folder):
    git(source, "clone", "--quiet", "--shared", "--no-checkout", "--", str(source), str(folder))
    git(folder, "checkout", "--quiet", "--detach", commit)


def problems(report):
    """What a failed build says, one line for each problem."""
    found = [*(report.get("errors") or []), *(report.get("broken") or [])]
    for step in report.get("failed") or []:
        found += [f"{step.get('step')} failed", *(step.get("errors") or [])]
    if report.get("error"):
        found.append(report["error"])
    return "\n".join("  " + (p if isinstance(p, str) else json.dumps(p)) for p in found)


class Built:
    def __init__(self, seconds, steps, apk):
        self.seconds, self.steps, self.apk = seconds, steps, apk

    @property
    def restored(self):
        return sum(step["why"] == RESTORED for step in self.steps)

    @property
    def compiled(self):
        return {step["step"] for step in self.steps if step["step"].endswith((" kotlin", " javac")) and step["why"] != RESTORED}


class Check:
    def __init__(self, scratch):
        self.scratch = scratch
        self.tandoor = shutil.which(env("TANDOOR") or "tandoor")
        self.project = Path(env("PROJECT") or ".").resolve(strict=True)
        self.source = Path(git(self.project, "rev-parse", "--show-toplevel")).resolve()
        self.folder = self.project.relative_to(self.source)
        self.commit = git(self.project, "rev-parse", "HEAD")

    def run(self, project, variables, *args):
        r = subprocess.run([self.tandoor, *args], cwd=project, env=variables, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
        try:
            report = json.loads(r.stdout)
        except ValueError:
            report = {}
        if r.returncode or isinstance(report, dict) and report.get("ok") is False:
            raise ValueError(f"tandoor {args[0]} failed\n" + (problems(report) if isinstance(report, dict) and report else r.stdout[-3000:]))
        return report

    def build(self, name, source, commit, start=None, keep=None, also=False):
        """One build as a new machine would do it, from the entries in `start`. Its own go to `keep`, its APK to where `apk` says."""
        with TemporaryDirectory(dir=self.scratch, ignore_cleanup_errors=True) as work:
            work = Path(work)
            clone(source, commit, work / "source")
            project = work / "source" / self.folder
            variables = {k: v for k, v in os.environ.items() if k not in HIDDEN and not k.startswith(("ACTIONS_", "TANDOOR_REMOTE_CACHE_", "XDG_"))}
            for key in ("HOME", "TMPDIR", "GRADLE_USER_HOME"):
                (work / key.lower()).mkdir()
                variables[key] = str(work / key.lower())
            # Without a keystore of the project, each home folder would get a debug key of its own, and each APK another signature.
            variables.update(TANDOOR_STORE=str(work / "store"), TANDOOR_CACHE="on", ANDROID_USER_HOME=str(self.scratch / "android"))
            if env("PREPARE"):
                subprocess.run(["bash", "-euo", "pipefail", "-c", os.environ["PREPARE"]], cwd=project, check=True, stdin=subprocess.DEVNULL,
                               env=dict(variables, TANDOOR_SOURCE=str(self.project)))
            if start is not None:
                outputs.transfer(start, work / "store/actions")
            options = [env("MODULE")] * bool(env("MODULE")) + ["--variant", env("VARIANT")] * bool(env("VARIANT"))
            started = time.monotonic()
            report = self.run(project, variables, "build", *options, "--locked", "--once", "--json")
            seconds = time.monotonic() - started
            if not report.get("apk"):
                raise ValueError("the build made no APK. module names an Android application")
            apk = project / report["apk"]
            built = Built(seconds, report["steps"], outputs.sha256(apk))
            if also:
                for line in env("ALSO").splitlines():
                    if line.strip():
                        self.run(project, variables, *shlex.split(line))
            if keep is not None:
                bytes_ = outputs.size(work / "store/actions")
                if bytes_ > float(env("MAX_MB")) * 1e6:
                    raise ValueError(f"{bytes_ / 1e6:.0f} MB of outputs is more than max-mb allows. Every entry of this size takes from the room of the other caches")
                outputs.transfer(work / "store/actions", keep, move=True)
                shutil.copyfile(apk, self.scratch / apk.name)
                self.apk = self.scratch / apk.name
        say(f"| {name} | {built.seconds:.0f} | {built.restored} of {len(built.steps)} |")
        return built

    def edited(self, folder):
        """A commit that adds one private declaration to the file that the caller names."""
        clone(self.source, self.commit, folder)
        file = folder / self.folder / env("EDIT")
        with file.open("a", encoding="utf-8") as out:
            out.write(ADDED[file.suffix])
        git(folder, "commit", "--quiet", "--all", "--message", "edit")
        return git(folder, "rev-parse", "HEAD")

    def edited_module(self):
        """The module of that file, as steps name it: the nearest folder with a build file."""
        file = Path(env("EDIT"))
        tracked = git(self.project, "ls-files", "--", env("EDIT")) if env("EDIT") else ""
        if file.suffix not in ADDED or tracked != file.as_posix():
            raise ValueError("edit names a tracked Kotlin or Java file, relative to project")
        module = next((p for p in file.parents if (self.project / p / "tandoor.xdl").is_file()), Path())
        return "".join(":" + part for part in module.parts) or ":"


def same(clean, reused, what):
    if clean.apk != reused.apk:
        raise Mismatch(f"{what}: the APK that was built from saved outputs is not the one of a clean build")
    if not reused.restored:
        raise ValueError(f"{what}: nothing was restored, so nothing was compared")


def results(actions):
    """What each key stands for: its kind, its blob, and the path, size and SHA-256 of every file."""
    found = {}
    for name in outputs.entries(actions):
        if name.parts[0] == "ac":
            # A checksum, then "kind blob size", then the manifest (engine/CACHE.md). The order of warnings may differ.
            _, head, body = (actions / name).read_bytes().split(b"\n", 2)
            manifest = json.loads(body)
            kind, blob, _ = head.decode().split(" ")
            found[name.name] = kind, blob, manifest["files"], manifest.get("dirs", [])
    return found


def facts(result):
    kind, _, files, folders = result
    return kind, [[file[0]] if (kind, file[0]) == VARIES else file for file in files], folders


def contents(actions, result):
    """The bytes of every file of a result: its blob holds them one after another."""
    blob, start, found = (actions / "cas" / result[1][:2] / result[1]).read_bytes(), 0, {}
    for path, length, _ in result[2]:
        found[path] = blob[start:start + length]
        start += length
    return found


def describe(mine, saved):
    """One line for each file that differs, so that the log says what to look at."""
    for path in sorted(mine.keys() | saved.keys()):
        if path not in mine or path not in saved:
            yield f"{path}: only in {'this build' if path in mine else 'the saved outputs'}"
        elif mine[path] != saved[path]:
            text = f"{path}: {len(mine[path])} bytes here, {len(saved[path])} saved"
            if b"\0" not in mine[path] + saved[path]:
                here, there = (Counter(files[path].splitlines()) for files in (mine, saved))
                text += ", the same lines in another order" if here == there else \
                    f", {(here - there).total()} lines only here and {(there - here).total()} only saved"
                for side, lines in (("here", here - there), ("saved", there - here)):
                    text += "".join(f"\n    {side}: {line[:160].decode(errors='replace')}" for line in sorted(lines)[:3])
            yield text


def compare(mine, saved):
    """Every key that both have must stand for the same files. Returns how many those are, and how many this build has."""
    one, two = results(mine), results(saved)
    both = one.keys() & two.keys()
    wrong = sorted(key for key in both if facts(one[key]) != facts(two[key]))
    if wrong:
        kinds = Counter(one[key][0] for key in wrong)
        lines = ["saved outputs differ from those of a clean build: " + ", ".join(f"{n} {k}" for k, n in sorted(kinds.items()))]
        for key in wrong[:5]:
            try:
                lines += [f"  {one[key][0]} {line}" for line in describe(contents(mine, one[key]), contents(saved, two[key]))]
            except OSError:
                lines.append(f"  {one[key][0]}: its files are missing")
        raise Mismatch("\n".join(lines))
    return len(both), len(one)


def packed(folder):
    """About the size that actions/cache stores, or None without zstd."""
    if not shutil.which("zstd"):
        return None
    tar = subprocess.Popen(["tar", "-cf", "-", "-C", str(folder), "."], stdout=subprocess.PIPE)
    zstd = subprocess.Popen(["zstd", "-T0", "-c"], stdin=tar.stdout, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    tar.stdout.close()
    size = sum(len(block) for block in iter(lambda: zstd.stdout.read(1 << 20), b""))
    return None if tar.wait() or zstd.wait() else size


def refusal(commit):
    """Why this run may not save, or None. A dispatched run on the default branch can still have checked out other code."""
    return outputs.may_save() or (None if commit == env("SHA") else "the project is not a checkout of the commit that this run is for")


def main():
    if env("FULL") not in ("auto", "true", "false"):
        sys.exit("full is auto, true or false")
    full = env("FULL") == "true" or env("FULL") == "auto" and env("EVENT") != "push"
    scratch = Path(mkdtemp(prefix="tandoor-outputs-", dir=env("RUNNER_TEMP"))).resolve()
    (scratch / "android").mkdir()
    check = Check(scratch)
    module = check.edited_module()
    entry, earlier = Path(env("ENTRY")).expanduser(), scratch / "earlier"
    if entry.is_dir():
        shutil.move(entry, earlier)
    saved = any(outputs.entries(earlier))

    say(f"### Compiled outputs, {env('FAMILY')}\n\n| Build of the app | Seconds | Steps restored |\n|---|---:|---:|")
    clean = check.build("Clean", check.source, check.commit, keep=entry, also=True)
    count = len(list(outputs.entries(entry)))
    if not count:
        raise ValueError("the clean build left no outputs")
    notes = []
    if saved:
        both, mine = compare(entry, earlier)
        notes.append(f"{both} of {mine} results were saved before, with identical files.")
    if full:
        start = earlier if saved else entry
        reused = check.build("From the entry before" if saved else "From the outputs of the clean build", check.source, check.commit, start=start)
        same(clean, reused, "nothing changed")
        slowest = sorted((s for s in reused.steps if s["why"] != RESTORED), key=lambda s: -s["seconds"])[:8]
        notes.append("Slowest steps that still ran: " + ", ".join(f"{s['step']} {s['seconds']:.0f} s" for s in slowest) + ".")
        commit = check.edited(scratch / "edited")
        edited = check.build(f"An edit in {module}, clean", scratch / "edited", commit)
        reused = check.build("The same edit, from those outputs", scratch / "edited", commit, start=start)
        same(edited, reused, "after the edit")
        # R8 may remove the declaration, so equal APKs do not prove that the edit was compiled.
        if not reused.compiled & {f"{module} kotlin", f"{module} javac"}:
            raise ValueError(f"the edit was not compiled in {module}, so nothing was compared")
        notes.append("Both APKs that were built from saved outputs are identical to the clean ones.")
    bytes_, small = outputs.size(entry), packed(entry)
    notes.append(f"{count} files, {bytes_ / 1e6:.0f} MB" + (f", about {small / 1e6:.0f} MB in the cache." if small else "."))
    reason = refusal(check.commit)
    notes.append(f"Nothing is saved: {reason}." if reason else "Saved for the checks of pull requests.")
    say("\n" + "\n".join(notes) + "\n")
    outputs.output(saving="false" if reason else "true", apk=check.apk)


if __name__ == "__main__":
    try:
        main()
    except (Mismatch, ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"::error::Compiled outputs, {env('FAMILY')}: {str(error).splitlines()[0]}", flush=True)
        say("\n" + str(error))
        sys.exit(1)
