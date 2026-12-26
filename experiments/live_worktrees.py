"""Real Codex and real Claude edit the same file at once, each in its own worktree, and commit.

Works in target/live, because Codex's sandbox lets it write to the system's temporary folders, which
would hide what it asks for. Build first: cargo build --release
"""
import json, os, subprocess, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from live_claude import HUB, Hub

live = os.path.dirname(os.path.dirname(HUB)) + "/live"; os.makedirs(live, exist_ok=True); tempfile.tempdir = live
h = Hub(); repo = os.path.realpath(tempfile.mkdtemp()) + "/shop"; os.mkdir(repo); results = []
def git(d, *a): return subprocess.run(["git", "-C", d, *a], capture_output=True, text=True).stdout.strip()
def check(ok, what): results.append(bool(ok)); print("PASS" if ok else "FAIL", what)
def approvals(t): return h.sql(f"SELECT a.detail, a.decision FROM approval a JOIN turn ON turn.id = a.turn_id WHERE thread_id = '{t}'")
def send(t, text):
    """Says yes to whatever is asked."""
    p = subprocess.Popen([HUB, "send", t, text], env=h.env, stdout=subprocess.PIPE, text=True)
    end = time.monotonic() + 100
    while p.poll() is None and time.monotonic() < end:
        for (a,) in h.sql(f"SELECT a.id FROM approval a JOIN turn ON turn.id = a.turn_id WHERE thread_id = '{t}' AND a.status = 'open'"): h.run("approve", a)
        time.sleep(0.2)
    p.kill() if p.poll() is None else None; return p.stdout.read()
try:
    git(repo, "init", "-q", "-b", "main"); git(repo, "config", "user.name", "t"); git(repo, "config", "user.email", "t@example.invalid")
    open(repo + "/price.txt", "w").write("price: 1\n"); git(repo, "add", "."); git(repo, "commit", "-qm", "start")
    kinds = {"codex": ["--model", "gpt-6-luna", "--effort", "low"], "claude": ["--provider", "claude", "--model", "haiku"]}
    ids = {k: h.run("new", "--cwd", repo, "--worktree", "--branch", k + "-price", *a) for k, a in kinds.items()}
    where = {k: json.loads(h.sql(f"SELECT worktree FROM thread WHERE id = '{t}'")[0][0])["path"] for k, t in ids.items()}
    with ThreadPoolExecutor(2) as pool:
        t0 = time.monotonic(); list(pool.map(lambda k: send(ids[k], f"Edit price.txt in the current folder so that it contains exactly one line: price: {k}. Do nothing else and do not commit."), ids))
        check(all(open(f"{where[k]}/price.txt").read().strip() == f"price: {k}" for k in ids), f"both edited the same file at once, {time.monotonic() - t0:.0f}s")
        check(open(repo + "/price.txt").read() == "price: 1\n" and not git(repo, "status", "--porcelain"), "the original folder is untouched")
        print("     asked for the edit:", {k: approvals(t) for k, t in ids.items()})
        r = {k: h.run("remove-worktree", t) for k, t in ids.items()}; check(all(os.path.exists(w) for w in where.values()), "removal is refused while changes are uncommitted")
        n = {k: len(approvals(t)) for k, t in ids.items()}
        out = dict(zip(ids, pool.map(lambda k: send(ids[k], "Commit price.txt with git, with the message: new price"), ids)))
    for k in ids:
        check(git(repo, "log", "-1", "--format=%s", k + "-price") == "new price", f"{k} committed on its own branch; asked: {[a[0][:90] for a in approvals(ids[k])[n[k]:]]}")
    for k, t in ids.items():
        r = h.run("remove-worktree", t); check(not os.path.exists(where[k]) and git(repo, "show", f"{k}-price:price.txt") == f"price: {k}", r[-60:])
    check(len(git(repo, "worktree", "list").splitlines()) == 1 and git(repo, "log", "-1", "--format=%s", "main") == "start", "main is as it was")
finally: h.close()
print(sum(results), "of", len(results), "passed")
