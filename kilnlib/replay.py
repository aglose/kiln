"""How often would Kiln have helped? Replays past changes of the main branch against today's task graph. Reads git only."""
import collections, os, re
from .core import decide, git, is_setup


def replay(root, graph, conf, count=300, ref="HEAD"):
    top = git(root, "rev-parse", "--show-toplevel").strip()
    prefix = os.path.relpath(root, top)
    log = git(root, "log", "--first-parent", "-m", "--no-renames", "--name-only", f"-{count}", "--format=%x01%H %P", ref, "--")
    res = collections.Counter(); causes = collections.Counter(); shares = []; acts = sum(graph.acts)
    for block in log.split("\x01")[1:]:
        head = block.split("\n")[0].split(); files = [f for f in block.split("\n")[1:] if f]
        files = [os.path.relpath(f, prefix) if prefix != "." else f for f in files]
        d = decide(graph, files, conf, root, head[1] if len(head) > 1 else None, head[0])
        setup = any(is_setup(f, graph) for f in files)
        kind = "nothing" if not d["all"] and not d["run"] else "everything" if d["all"] else "part"
        res["changes"] += 1; res[kind] += 1
        if kind != "nothing":
            res["setup reused" if not setup else "setup again"] += 1
        for f, w in {(re.sub(r"[^/]+$", "*", f) if "/" in f else f, w) for f, w in d["why"]}:
            causes[f"{f} ({w})"] += 1
        shares.append(0.0 if kind == "nothing" else 1.0 if kind == "everything" else sum(graph.acts[i] for i in d["run"]) / max(acts, 1))
    shares.sort()
    n = max(res["changes"], 1)
    return dict(changes=res["changes"], nothing=res["nothing"], part=res["part"], everything=res["everything"], setup_reused=res["setup reused"], setup_again=res["setup again"],
                median_share_of_tasks=round(shares[len(shares) // 2], 3) if shares else None, mean_share_of_tasks=round(sum(shares) / n, 3), why_everything=causes.most_common(12))
