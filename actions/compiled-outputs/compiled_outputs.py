"""The steps of the action `compiled-outputs` that are neither actions/cache nor check.py: which entry, its way into a store, and its end.

Only the folder actions/ of a Tandoor store crosses runs, because Tandoor checks each of its entries before it uses one. The checksums
find damage. They do not prove who made a result: that only the default branch saves is what makes an entry worth trusting.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys

NAME = "tandoor-outputs-v1-"
# A build that nobody else can take part in. pull_request_target and workflow_run are not, although they run on the default branch.
TRUSTED = ("push", "schedule", "workflow_dispatch")
# The checks of a change. Every other event can be how a project makes its releases.
CHECKS = ("pull_request", "merge_group")


def env(name):
    return os.environ.get(name, "").strip()


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
        for name, value in values.items():
            f.write(f"{name.replace('_', '-')}={value}\n")


def say(text):
    """In the log and on the page of the run."""
    print(text, flush=True)
    if env("GITHUB_STEP_SUMMARY"):
        with open(env("GITHUB_STEP_SUMMARY"), "a", encoding="utf-8") as f:
            f.write(text + "\n")


def may_save():
    """Why this run may neither save nor delete, or None."""
    event, ref, branch = env("EVENT"), env("REF"), env("DEFAULT_BRANCH")
    if event not in TRUSTED:
        return f"a run for {event or 'an unknown event'} never saves"
    if event != "schedule" and (not branch or ref != f"refs/heads/{branch}"):
        return f"{ref or 'this ref'} is not the default branch"
    return None


def sha256(*paths):
    total = hashlib.sha256()
    for path in paths:
        with open(path, "rb") as f:
            while block := f.read(1 << 20):
                total.update(block)
    return total.hexdigest()


def prefix(family, digest, java):
    """Tandoor puts its own program and these two files of the JDK in every key, so with others nothing could be found."""
    return f"{NAME}{family}-{platform.system()}-{platform.machine()}-{digest[:16]}-{sha256(java / 'release', java / 'lib/modules')[:16]}-"


def engine_action():
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "engine"))
    import engine
    return engine


def entry():
    mode, family = env("MODE"), env("FAMILY")
    if mode not in ("restore", "save", "delete"):
        sys.exit("mode is restore, save or delete")
    if mode == "delete":
        return
    if env("KEEP"):
        sys.exit("keep is only for mode: delete")
    if not re.fullmatch("[A-Za-z0-9]{1,40}", family):
        sys.exit("family is a name of letters and digits, such as debug")
    program = env("TANDOOR") or "tandoor"
    # Only the lookup can run ahead of verification. Save always hashes the installed program.
    pending = engine_action().pending_digest(program) if mode == "restore" and os.path.isabs(program) else None
    if not pending:
        program = shutil.which(program)
    if not program or not env("JAVA_HOME"):
        sys.exit("run this step after tandoor and the JDK are installed: both are part of the name of an entry")
    # The same text on every machine, because actions/cache finds an entry only under the path it was saved from.
    path = f"~/.cache/tandoor-outputs/{family}"
    shutil.rmtree(Path(path).expanduser(), ignore_errors=True)
    name = prefix(family, pending or sha256(program), Path(env("JAVA_HOME")))
    if pending:
        output(pending=pending)
    output(path=path, prefix=name, key=f"{name}{env('SHA')}-{env('GITHUB_RUN_ID')}-{env('GITHUB_RUN_ATTEMPT')}")


def entries(actions):
    """The files of an action cache, relative to it: ordinary ones at the place their name says, and nothing else."""
    for kind in ("ac", "cas"):
        for path in sorted((actions / kind).glob("??/*")):
            if (re.fullmatch("[0-9a-f]{64}", path.name) and path.parent.name == path.name[:2]
                    and not any(p.is_symlink() for p in (path, path.parent, actions / kind, actions))
                    and path.is_file() and path.stat().st_nlink == 1):
                yield path.relative_to(actions)


def size(actions):
    return sum((actions / name).stat().st_size for name in entries(actions))


def transfer(source, actions, *, move=False):
    """Adds the entries of one action cache to another, which keeps what it has. Returns how many files and bytes there were."""
    found = [(name, (source / name).stat().st_size) for name in entries(source)]
    for name, _ in found:
        target = actions / name
        if not os.path.lexists(target):
            target.parent.mkdir(parents=True, exist_ok=True)
            (shutil.move if move else shutil.copyfile)(source / name, target)
    return len(found), sum(n for _, n in found)


def store():
    return Path(env("STORE") or env("TANDOOR_STORE") or "~/.cache/tandoor").expanduser()


def place():
    if env("SHADOW") not in ("true", "false"):
        sys.exit("shadow is true or false")
    source = Path(env("ENTRY")).expanduser()
    if env("EVENT") not in CHECKS:
        shutil.rmtree(source, ignore_errors=True)
        say(f"Compiled outputs are only for the checks of a pull request. This run for {env('EVENT') or 'an unknown event'} compiles everything.")
        return output(restored="false")
    if not env("MATCHED") or not source.is_dir():
        say("The default branch has no outputs for this Tandoor and JDK yet: everything is compiled here.")
        return output(restored="false")
    if env("SHADOW") == "true":
        count, bytes_ = len(list(entries(source))), size(source)
        shutil.rmtree(source)
        say(f"Shadow: {env('MATCHED')} has {count} files, {bytes_ / 1e6:.0f} MB. They are not used: everything is compiled here.")
        return output(restored="false")
    if pending := env("PENDING"):
        program = env("TANDOOR")
        engine = engine_action()
        if (engine.pending_digest(program) != pending or not engine.installed(Path(program))
                or not shutil.which(program) or sha256(program) != pending):
            sys.exit("cannot use compiled outputs without the verified pinned engine")
    count, bytes_ = transfer(source, store() / "actions", move=True)
    shutil.rmtree(source)
    say(f"Starting from the outputs of the default branch: {env('MATCHED')}, {count} files, {bytes_ / 1e6:.0f} MB.")
    output(restored="true" if count else "false")


def api(*args):
    return subprocess.run(["gh", "api", *args], check=True, stdout=subprocess.PIPE, text=True, timeout=60).stdout


def surplus(caches, keep):
    """All but the newest of each family and platform. An entry with an old version of the name counts as well."""
    kinds = {}
    for cache in caches:
        if m := re.match(r"tandoor-outputs-v\d+-([A-Za-z0-9]+-[^-]+-[^-]+)-", cache["key"]):
            kinds.setdefault(m[1], []).append(cache)
    return [cache for found in kinds.values() for cache in sorted(found, key=lambda c: (c["created_at"], c["id"]), reverse=True)[keep:]]


def delete():
    if not re.fullmatch("[0-9]{1,3}", env("KEEP")):
        sys.exit("mode: delete needs keep, a number. 0 deletes every entry")
    if reason := may_save():
        return say(f"Nothing is deleted: {reason}.")
    keep, repo = int(env("KEEP")), env("GITHUB_REPOSITORY")
    # Everything is listed before anything is deleted: otherwise the pages would shift.
    listed = api("--paginate", "--method", "GET", f"repos/{repo}/actions/caches", "-f", f"ref={env('REF')}", "-f", "key=tandoor-outputs-v",
                 "-F", "per_page=100", "--jq", ".actions_caches[] | {id, key, created_at, size_in_bytes}")
    old = surplus([json.loads(line) for line in listed.splitlines()], keep)
    freed, failed = 0, []
    for cache in old:
        try:
            api("--method", "DELETE", f"repos/{repo}/actions/caches/{int(cache['id'])}")
            freed += cache["size_in_bytes"]
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            failed.append(cache["key"])
    say(f"Deleted {len(old) - len(failed)} entries of compiled outputs ({freed / 1e6:.0f} MB).")
    if failed:
        print("::warning::Some entries could not be deleted: " + ", ".join(failed))
        # Old ones go next time. Those that nobody trusts must not stay unnoticed.
        sys.exit(1 if keep == 0 else 0)


if __name__ == "__main__":
    {"entry": entry, "place": place, "delete": delete}[sys.argv[1]]()
