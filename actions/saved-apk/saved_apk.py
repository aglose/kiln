"""The steps of the action `saved-apk` that are not actions/cache: which entry, and whether it is what it says.

An entry is a folder with the file and `entry.json`: the key, the size, the SHA-256, the commit it was built from and the hashes of
the parts of the key. The checksum finds damage. It is no proof of who made the file: that only the default branch saves is.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys

FORMAT = 1
# A build that nobody else can take part in. pull_request_target and workflow_run are not, although they run on the default branch.
TRUSTED = ("push", "schedule", "workflow_dispatch")
HEX = re.compile("[0-9a-f]{64}")


def env(name):
    return os.environ.get(name, "").strip()


def output(**values):
    """For the next steps. The text can come from file names, so it is one line."""
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
        for name, value in values.items():
            f.write(f"{name.replace('_', '-')}={one_line(value)}\n")


def one_line(text):
    return " ".join("".join(c if c.isprintable() else " " for c in str(text)).split())


def say(text):
    """In the log and on the page of the run. A line that starts with :: would be a command to the runner."""
    text = one_line(text).lstrip(":")
    print(text)
    if env("GITHUB_STEP_SUMMARY"):
        with open(env("GITHUB_STEP_SUMMARY"), "a", encoding="utf-8") as f:
            f.write(re.sub(r"([\\`*_\[\]<>|@#])", r"\\\1", text) + "\n\n")


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest() if sys.version_info >= (3, 11) else hashlib.sha256(f.read()).hexdigest()


def flag(name):
    value = env(name) or "false"
    if value not in ("true", "false"):
        sys.exit(f"{name.lower().replace('_', '-')} is true or false")
    return value == "true"


def ask():
    """What `tandoor key` says. The program can be one of the project's folder, so it is the job's to choose."""
    command = [env("TANDOOR") or "tandoor", "key", "--json"]
    for name, option in (("MODULE", "--module"), ("VARIANT", "--variant"), ("COMMIT", "--commit")):
        if env(name):
            command += [option, env(name)]
    command += [option for name, option in (("BUNDLE", "--bundle"), ("IGNORE_COMMIT", "--ignore-commit")) if flag(name)]
    r = subprocess.run(command, stdout=subprocess.PIPE, text=True)
    try:
        said = json.loads(r.stdout)
    except ValueError:
        sys.exit("tandoor key gave no answer. This action needs a Tandoor that has the command")
    if said.get("ok") and not (r.returncode == 0 and HEX.fullmatch(said["key"])):
        sys.exit("tandoor key gave an answer that makes no sense")
    return said


def places(said):
    """Where an entry lies here and in the cache. A file for each ABI, for example, has the same key, so the name counts."""
    wanted = [said["module"], said["variant"], said["artifact"], env("FILE"), "any commit" if said["ignored"] else ""]
    what = hashlib.sha256("\n".join(wanted).encode()).hexdigest()[:16]
    base = f"~/.cache/tandoor-saved-apk/{what}"
    prefix = f"tandoor-apk-{FORMAT}-parts-{what}-"
    return dict(path=f"{base}/{said['key']}", cache_key=f"tandoor-apk-{FORMAT}-{what}-{said['key']}",
                parts_path=f"{base}/parts", parts_prefix=prefix, parts_key=prefix + said["key"])


def hashes(said):
    return {p["name"]: p["hash"] for p in said["parts"]}


def no_key(said):
    return "Tandoor cannot tell what the file is made from: " + "; ".join(said["unknown"])


def ours(said):
    """APKs with somebody's own signature stay out of the cache, which every pull request can read."""
    return None if said["signed"] in ("debug", "unsigned") else "it is signed with a key of its own, and such a file is always built"


def fresh(path):
    path = Path(path).expanduser()
    shutil.rmtree(path, ignore_errors=True)
    path.mkdir(parents=True)
    return path


def restore():
    if env("KEY"):
        sys.exit("key is only for mode: save")
    said = ask()
    reason = no_key(said) if not said["ok"] else ours(said)
    if reason:
        return output(key="", reason=reason)
    where = places(said)
    # What an earlier job left on a machine that stays must not look like something that was brought back.
    for name in ("path", "parts_path"):
        shutil.rmtree(Path(where[name]).expanduser(), ignore_errors=True)
    parts = Path(env("RUNNER_TEMP")) / f"tandoor-key-{said['key'][:16]}.json"
    parts.write_text(json.dumps(hashes(said)))
    output(key=said["key"], reason="", said=parts, **where)


def read(folder):
    """The file of an entry and what is said about it, or an error."""
    about = json.loads((folder / "entry.json").read_text(encoding="utf-8"))
    if about["format"] != FORMAT or about["key"] != env("KEY"):
        raise ValueError("it is about another key")
    file = folder / "file"
    if not stat.S_ISREG(file.lstat().st_mode) or file.stat().st_size != about["size"] or sha256(file) != about["sha256"]:
        raise ValueError("the file does not have its checksum")
    return file, about


def changed(before, now):
    names = sorted(n for n in before.keys() | now.keys() if before.get(n) != now.get(n))
    more = f" and {len(names) - 12} more" if len(names) > 12 else ""
    return ", ".join(names[:12]) + more


def check():
    """After actions/cache: a hit, or the reason why not."""
    key, reason = env("KEY"), env("REASON")
    if key and not reason:
        folder = Path(env("ENTRY")).expanduser()
        try:
            if folder.is_dir():
                file, about = read(folder)
                built = str(about["commit"] or "")
                say(f"The default branch has built this file already{', from commit ' + built[:12] if built else ''}. SHA-256 {about['sha256']}")
                return output(hit="true", file=file, sha256=about["sha256"], built_from=built, reason="")
            reason = since(Path(env("PARTS")).expanduser(), key)
        except (OSError, ValueError, KeyError, TypeError) as e:
            shutil.rmtree(folder, ignore_errors=True)
            reason = f"the saved file is damaged ({e})"
    say(f"No saved file, so build it: {reason}")
    output(hit="false", file="", sha256="", built_from="", reason=reason)


def since(folder, key):
    """Which parts are different from the newest file that was saved."""
    try:
        last = json.loads((folder / "parts.json").read_text(encoding="utf-8"))
        before = dict(last["parts"])
    except (OSError, ValueError, KeyError, TypeError):
        return "nothing has been saved yet, or it is gone from the cache"
    if last.get("key") == key:
        return "it was saved, but is gone from the cache"
    names = changed(before, json.loads(Path(env("SAID")).read_text()))
    at = f" of commit {str(last['commit'])[:12]}" if last.get("commit") else ""
    return f"since the newest saved one{at} these have changed: {names}"


def may_save():
    """Why this run may not save, or None."""
    event, ref, branch = env("EVENT"), env("REF"), env("DEFAULT_BRANCH")
    if event not in TRUSTED:
        return f"a run for {event or 'an unknown event'} never saves"
    if event != "schedule" and (not branch or ref != f"refs/heads/{branch}"):
        return f"{ref or 'this ref'} is not the default branch"
    return None


def head():
    r = subprocess.run(["git", "rev-parse", "--verify", "HEAD"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    return r.stdout.strip() if r.returncode == 0 else ""


def save():
    def refuse(reason):
        say(f"Nothing is saved: {reason}")
        output(ready="false", reason=reason)

    if env("COMMIT"):
        sys.exit("commit is only for mode: restore. What is saved was built from the files that are here")
    if reason := may_save():
        return refuse(reason)
    if not HEX.fullmatch(env("KEY")):
        return refuse("the restore step had no key")
    # A dispatched run on the default branch can still have checked out the code of a pull request.
    commit = head()
    if not commit or commit != env("SHA"):
        return refuse("the files are not a checkout of the commit that this run is for")
    said = ask()
    if not said["ok"]:
        return refuse(no_key(said))
    if reason := ours(said):
        return refuse(reason)
    if said["key"] != env("KEY"):
        return refuse("what the file is made from changed since the restore step, for example during the build")
    source = Path(env("FILE"))
    if not source.is_file():
        sys.exit("there is no such file to save. `file` is relative to `project`")
    where = places(said)
    folder = fresh(where["path"])
    shutil.copyfile(source, folder / "file")
    digest = sha256(folder / "file")
    about = dict(format=FORMAT, key=said["key"], module=said["module"], variant=said["variant"], commit=commit)
    (folder / "entry.json").write_text(json.dumps({**about, "size": (folder / "file").stat().st_size, "sha256": digest}, indent=1))
    (fresh(where["parts_path"]) / "parts.json").write_text(json.dumps({**about, "parts": hashes(said)}, indent=1))
    say(f"Saving the file for later runs. SHA-256 {digest}")
    output(ready="true", key=said["key"], reason="", sha256=digest, **where)


if __name__ == "__main__":
    modes = {"restore": restore, "check": check, "save": save}
    if len(sys.argv) != 2 or sys.argv[1] not in modes or env("MODE") not in ("", "restore", "save"):
        sys.exit("mode is restore or save")
    modes[sys.argv[1]]()
