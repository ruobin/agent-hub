"""Real Codex and real Claude give each other work. Works in target/live. Build first: cargo build --release"""
import json, os, subprocess, tempfile, threading, time
from concurrent.futures import ThreadPoolExecutor
from live_claude import HUB, Hub
from e4_memory import mb
from proctree import tree

live = os.path.dirname(os.path.dirname(HUB)) + "/live"; os.makedirs(live, exist_ok=True); tempfile.tempdir = live
def git(d, *a): return subprocess.run(["git", "-C", d, *a], capture_output=True, text=True).stdout.strip()
def repo():
    r = os.path.realpath(tempfile.mkdtemp()) + "/shop"; os.mkdir(r); git(r, "init", "-q", "-b", "main"); git(r, "config", "user.name", "t"); git(r, "config", "user.email", "t@example.invalid")
    open(r + "/price.py", "w").write("def total(price, count):\n    return price * count\n"); git(r, "add", "."); git(r, "commit", "-qm", "start"); return r
KIND = {"codex": ["--model", "gpt-6-luna", "--effort", "low"], "claude": ["--provider", "claude", "--model", "haiku"]}
MODEL = {"codex": "gpt-6-luna", "claude": "haiku"}
def trial(f, idle="300"):
    def run():
        h = Hub(idle)
        try: return list(f(h))
        except Exception as e: return [(False, f"{f.__name__}: {type(e).__name__} {e} {open(h.home + '/log').read()[-300:]}")]
        finally: h.close()
    return run
def send(h, t, text):
    """Says yes to whatever is asked, as a user who watches only this thread would."""
    done = threading.Event()
    def yes():
        while not done.wait(0.3):
            for (a,) in h.sql("SELECT id FROM approval WHERE status = 'open'"): h.run("approve", a)
    w = threading.Thread(target=yes); w.start()
    try: return h.run("send", t, text)
    finally: done.set(); w.join()
def new(h, kind, r, *a): return h.run("new", "--cwd", r, "--delegate", *KIND[kind], *a)
def kids(h): return h.sql("SELECT thread.id, provider, access, thread.worktree, turn.status, (SELECT text FROM item WHERE turn_id = turn.id AND kind = 'message' ORDER BY seq DESC LIMIT 1) FROM thread JOIN turn ON turn.thread_id = thread.id WHERE parent_turn IS NOT NULL")
def asked(h): return h.sql("SELECT detail FROM approval")

def writes(parent, child):
    def f(h):
        r = repo(); t = new(h, parent, r); t0 = time.monotonic()
        out = send(h, t, f"Delegate this to {child} (model {MODEL[child]}), do not do it yourself: add a function discount(price, percent) to price.py that returns the reduced price, and commit it. Wait for it. Then tell me only the name of its branch.")
        k = kids(h); b = json.loads(k[0][3])["branch"] if k and k[0][3] else "?"
        yield len(k) == 1 and k[0][1] == child and k[0][4] == "completed" and "discount" in git(r, "show", f"{b}:price.py") and not git(r, "status", "--porcelain") and git(r, "branch", "--show-current") == "main" and git(r, "log", "-1", "--format=%s") == "start", f"{parent} had {child} write code on branch {b}, {time.monotonic() - t0:.0f}s; approvals asked: {len(asked(h))}, all shown to whoever watches {parent}: {out.count('[approval needed]') == len(asked(h))}"
        yield b in out and "[delegated to" in out, f"{parent} got the answer: {out[-90:]!r}"
    f.__name__ = f"writes {parent}"; return f

def reviews(h):
    r = repo(); open(r + "/price.py", "w").write("def total(price, count):\n    return price + count\n"); t = new(h, "claude", r, "--read-only"); t0 = time.monotonic()
    out = send(h, t, f"Ask codex (model {MODEL['codex']}) and claude (model {MODEL['claude']}), at the same time and with read-only access, whether total() in price.py is right. Use delegate_task for both, not agents of your own. Do not look at it yourself. Wait for both, then report in one sentence what each said.")
    k = kids(h); yield sorted(x[1] for x in k) == ["claude", "codex"] and all(x[2] == "read_only" and x[4] == "completed" and not x[3] for x in k), f"read-only Claude had both review its uncommitted change, {time.monotonic() - t0:.0f}s; approvals asked: {len(asked(h))}, all shown: {out.count('[approval needed]') == len(asked(h))}"
    yield all(any(w in (x[5] or "").lower() for w in ("multipl", "*", "wrong", "incorrect", "adds")) for x in k), f"both found the bug: {[(x[5] or '')[:70] for x in k]}"

def stops(h):
    r = repo(); t = new(h, "codex", r, "--full-access"); h.run("send", t, f"Delegate this to claude (model haiku) with share_folder true, then wait for it: run exactly this shell command in the foreground: touch on; sleep 94", "--detach")
    ok = h.until(lambda: os.path.exists(r + "/on"), 60); time.sleep(1); t0 = time.monotonic(); h.run("stop", t); took = time.monotonic() - t0
    left = subprocess.run(["pgrep", "-f", "sleep 94"], capture_output=True, text=True).stdout.split(); st = h.sql("SELECT status FROM turn")
    yield ok and not left and all(s == ("interrupted",) for s in st) and len(st) == 2, f"one stop ended both and the command, {took:.2f}s: {st}, left {left}"

def piles_up(h):
    r = repo(); t = new(h, "codex", r); other = h.run("new", "--cwd", r, *KIND["codex"]); servers = lambda: [p for p, v in tree(h.d.pid).items() if v[3] == "hub" and p != h.d.pid]
    busy = subprocess.Popen([HUB, "send", other, "Run exactly this shell command in the foreground: sleep 45"], env=h.env, stdout=subprocess.DEVNULL); counts = []
    for i in range(3): h.run("send", t, "Reply with only: ok"); time.sleep(3.5); counts.append(len(servers()))
    use = [round(mb(p), 1) for p in servers()]; busy.kill(); yield max(counts) <= 1, f"MCP servers after each of 3 idle closes, while Codex stays open: {counts}, {use} MB each"

if __name__ == "__main__":
    fs = [trial(writes("codex", "claude")), trial(writes("claude", "codex")), trial(reviews), trial(stops), trial(piles_up, "1")]
    with ThreadPoolExecutor(3) as pool: results = [r for rs in pool.map(lambda f: f(), fs) for r in rs]
    for ok, what in results: print("PASS" if ok else "FAIL", what)
    print(sum(bool(ok) for ok, _ in results), "of", len(results), "passed")
