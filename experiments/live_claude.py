"""The hub with the real Claude and the user's own settings. Uses temporary folders and small prompts.

Build first: cargo build --release
"""
import json, os, signal, sqlite3, subprocess, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from e4_memory import mb
from proctree import tree

HUB = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/target/release/hub"
SETTINGS = [os.path.expanduser(p) for p in ("~/.claude/settings.json", "~/.claude/settings.local.json")]
def settings(): return [open(p).read() if os.path.exists(p) else None for p in SETTINGS]

class Hub:
    def __init__(self, idle="300"):
        self.home, self.work = tempfile.mkdtemp(), os.path.realpath(tempfile.mkdtemp())
        self.env = dict(os.environ, AGENT_HUB_HOME=self.home, AGENT_HUB_IDLE_SECONDS=idle); self.start()
    def start(self):
        if os.path.exists(self.home + "/daemon.json"): os.remove(self.home + "/daemon.json")
        self.d = subprocess.Popen([HUB, "daemon"], env=self.env, stderr=open(self.home + "/log", "a"))
        while not os.path.exists(self.home + "/daemon.json"): time.sleep(0.05)
    def run(self, *a): return subprocess.run([HUB, *a], env=self.env, capture_output=True, text=True, timeout=120).stdout.strip()
    def new(self, *a): return self.run("new", "--cwd", self.work, "--provider", "claude", "--model", "haiku", *a)
    def sql(self, q):
        with sqlite3.connect(f"file:{self.home}/hub.sqlite?mode=ro", uri=True) as db: return db.execute(q).fetchall()
    def until(self, f, s=60):
        end = time.monotonic() + s
        while not (r := f()) and time.monotonic() < end: time.sleep(0.05)
        return r
    def over(self): return self.until(lambda: not self.sql("SELECT 1 FROM turn WHERE status IN ('queued', 'starting', 'running')"))
    def last(self): return self.sql("SELECT status, coalesce(error, '') FROM turn ORDER BY seq DESC LIMIT 1")[0]
    def has(self, f): return os.path.exists(f"{self.work}/{f}")
    def answer(self, *how):
        a = self.until(lambda: self.sql("SELECT id, detail FROM approval WHERE status = 'open'"))
        if a: self.run("approve", a[0][0], *how)
        return a[0][1] if a else None
    def close(self): self.d.send_signal(signal.SIGTERM); self.d.wait(25)

def with_hub(f):
    def run():
        h = Hub(*((f.idle,) if hasattr(f, "idle") else ()))
        try: return list(f(h))
        except Exception as e: return [(False, f"{f.__name__}: {type(e).__name__} {e}; {open(h.home + '/log').read()[-400:]}")]
        finally: h.close()
    return run

@with_hub
def read_only(h):
    before = settings(); t = h.new("--read-only")
    h.run("send", t, "Run exactly this shell command: ls. If refused, say refused.", "--detach"); d = h.answer("--deny"); h.over()
    yield d is not None and h.sql("SELECT status FROM item WHERE kind = 'command'") == [("declined",)], f"read-only asks although the user's settings allow it, and no means no: {d!r}, {h.last()}"
    h.run("send", t, "Use the Write tool to create a.txt in the current folder, containing hi.", "--detach"); d = h.answer(); made = h.has("a.txt"); h.over()
    yield d is not None and h.has("a.txt") and h.last()[0] == "completed", f"yes means yes: {d!r}, made {h.has('a.txt')}"
    h.run("send", t, "Run exactly these two shell commands in two separate Bash calls, one after the other: touch p1 ; then: touch p2", "--detach"); h.answer("--session")
    while not h.sql("SELECT 1 FROM turn WHERE status IN ('completed', 'failed', 'interrupted') AND seq = 3"): h.answer() if h.sql("SELECT 1 FROM approval WHERE status = 'open'") else time.sleep(0.1)
    yield h.has("p1") and h.has("p2") and settings() == before, "yes for the session works and leaves the user's settings alone"

@with_hub
def everyday(h):
    t = h.new(); out = h.run("send", t, "First say 'starting'. Then use the Write tool to create b.txt in the current folder containing hi. Then run exactly: ls nope. Then say 'finished'.")
    items = h.sql("SELECT kind, status, exit_code FROM item WHERE kind <> 'reasoning' ORDER BY seq"); kinds = [i[0] for i in items]
    yield h.last()[0] == "completed" and h.has("b.txt") and ("command", "failed", 1) in items and "file_change" in kinds and kinds[-1] == "message", f"items {items}"
    yield "starting" in out and "ls nope" in out and "exit code 1" in out, f"the terminal shows it all: {out[-60:]!r}"
    # What recovery would import must match what we saw live.
    live = h.sql("SELECT native_id, kind, status, title, text, exit_code FROM item ORDER BY seq"); ps = tree(h.d.pid)
    yield True, f"memory with the user's MCP servers {sum(mb(p) for p in ps):.0f} MB: {sorted((v[3], round(mb(p))) for p, v in ps.items())}"
    turn = h.sql("SELECT id FROM turn")[0][0]; h.d.kill(); h.d.wait()
    db = sqlite3.connect(h.home + "/hub.sqlite"); db.execute("UPDATE turn SET status = 'running'"); db.execute("DELETE FROM item"); db.commit(); db.close()
    h.start(); h.over(); saved = h.sql("SELECT native_id, kind, status, title, text, exit_code FROM item ORDER BY seq")
    yield h.last()[0] == "completed" and saved == live, f"the transcript gives the same {len(live)} items: {[(a, b) for a, b in zip(live, saved) if a != b][:2]}"
    r = h.run("send", t, "Which file did you create? Reply with only its name.")
    yield "b.txt" in r, f"remembers after a crash: {r!r}"

@with_hub
def stopping(h):
    t = h.new("--full-access"); h.run("send", t, "Run exactly this shell command in the foreground: touch on; sleep 47", "--detach"); h.until(lambda: h.has("on")); time.sleep(0.5)
    before = {p for p, v in tree(h.d.pid).items() if v[3] == "sleep"}; t0 = time.monotonic(); h.run("stop", t); took = time.monotonic() - t0
    item = h.sql("SELECT status FROM item WHERE kind = 'command'"); left = [p for p in before if p in tree(h.d.pid)]
    yield before and not left and h.last()[0] == "interrupted" and item == [("interrupted",)], f"stop took {took:.2f}s, item {item}, left {left}, {h.last()}"
    h.run("send", t, "Run exactly: sleep 30", "--detach"); h.run("stop", t); yield h.last()[0] == "interrupted", f"stop right after sending: {h.last()}"
    r = h.run("send", t, "Reply with only: still here"); yield "still here" in r, f"the next prompt works: {r!r}"
    r = h.run("send", t, "Use the Bash tool with run_in_background true to run exactly: sleep 3; touch late. If that is unavailable, run it normally. Then say done."); done = h.has("late")
    yield done and h.last()[0] == "completed", f"nothing outlives its turn: finished by the end {done}"

def idle(h):
    t = h.new(); h.run("send", t, "Remember the word pelican. Reply with only: ok"); claude = [p for p, v in tree(h.d.pid).items() if p != h.d.pid]
    t0 = time.monotonic(); gone = h.until(lambda: len(tree(h.d.pid)) == 1, 20); left = [p for p in claude if subprocess.run(["ps", "-p", str(p)], capture_output=True).returncode == 0]
    yield gone and not left, f"an idle thread closes, with its {len(claude)} processes: left {left}"
    t0 = time.monotonic(); r = h.run("send", t, "Which word? Reply with only the word."); yield "pelican" in r.lower(), f"and comes back in {time.monotonic() - t0:.1f}s: {r!r}"
idle.idle = "2"; idle = with_hub(idle)

if __name__ == "__main__":
    with ThreadPoolExecutor(2) as pool: results = [r for rs in pool.map(lambda f: f(), (read_only, everyday, stopping, idle)) for r in rs]
    for ok, what in results: print("PASS" if ok else "FAIL", what)
    print(sum(ok for ok, _ in results), "of", len(results), "passed")
