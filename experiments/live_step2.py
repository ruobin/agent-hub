"""Step 2 against the real agent: kill -9 the daemon, or the agent, at various moments.

Usage: live_step2.py [codex|claude|antigravity]

Each prompt appends one line to a file, so running it twice would show. Uses temporary data folders and
a few small prompts. Build first: cargo build --release
"""
import json, os, signal, sqlite3, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from proctree import tree

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HUB = root + "/target/release/hub"

AGENT = sys.argv[1] if len(sys.argv) > 1 else "codex"
MODEL = {"codex": ["--model", "gpt-6-luna", "--effort", "low"], "claude": ["--provider", "claude", "--model", "haiku", "--full-access"],
         "antigravity": ["--provider", "antigravity", "--model", "gemini-4-neon-low", "--full-access"]}[AGENT]
PROGRAM = {"antigravity": "agy"}.get(AGENT, AGENT)

def trial(a):
    victim, delay = a
    home, work = tempfile.mkdtemp(), os.path.realpath(tempfile.mkdtemp())
    env = dict(os.environ, AGENT_HUB_HOME=home)
    def daemon():
        if os.path.exists(home + "/daemon.json"): os.remove(home + "/daemon.json")
        d = subprocess.Popen([HUB, "daemon"], env=env, stderr=open(home + "/log", "a"))
        while not os.path.exists(home + "/daemon.json"): time.sleep(0.05)
        return d
    def hub(*a): return subprocess.run([HUB, *a], env=env, capture_output=True, text=True, timeout=90).stdout.strip()
    def turn():
        with sqlite3.connect(f"file:{home}/hub.sqlite?mode=ro", uri=True) as db:
            return db.execute("SELECT status, attempts, coalesce(error, '') FROM turn").fetchone()
    d = daemon()
    try:
        t = hub("new", "--cwd", work, *MODEL)
        hub("send", t, "Run exactly this shell command once, in the foreground, nothing else: echo ran >> marker; sleep 4", "--detach")
        end = time.monotonic() + 30
        while turn()[0] == "queued" and time.monotonic() < end: time.sleep(0.01)
        if delay == "command":  # wait for the command, and for the daemon to note it
            while not os.path.exists(work + "/marker") and time.monotonic() < end: time.sleep(0.05)
            time.sleep(1)
        else:
            time.sleep(delay)
        at, before = turn()[0], tree(d.pid)
        if victim == "daemon":
            d.kill(); d.wait(); d = daemon()
        else:
            os.kill(next(p for p, v in before.items() if v[3] == PROGRAM), signal.SIGKILL)
        t0, end = time.monotonic(), time.monotonic() + 60
        while turn()[0] in ("queued", "starting", "running") and time.monotonic() < end: time.sleep(0.05)
        took = time.monotonic() - t0
        now = tree(d.pid)
        ran = len(open(work + "/marker").readlines()) if os.path.exists(work + "/marker") else 0
        alive = subprocess.run(["ps", "-axo", "pid=,lstart="], capture_output=True, text=True).stdout.splitlines()
        alive = {(int(l.split()[0]), " ".join(l.split()[1:])) for l in alive}
        left = [v[3] for p, v in before.items() if p not in now and (p, " ".join(v[2].split())) in alive]
        status, sent, error = turn()
        ok = ran <= 1 and not left and status in ("completed", "interrupted") and (status != "completed" or ran == 1)
        return f"{'PASS' if ok else 'FAIL'}  kill {victim:6} at {delay!s:7} ({at:8}) -> {status:12} sent {sent}x, command ran {ran}x, settled in {took:4.1f}s, left running: {left or 'none'}  {error[:90] if not ok else ''}"
    finally:
        d.send_signal(signal.SIGTERM); d.wait(20)

trials = [("daemon", x) for x in (0, 0.05, 0.3, 0.8, 1.5, 2.5, "command")] + [(AGENT, x) for x in (0, 0.5, 1.5, "command")]
with ThreadPoolExecutor(3) as pool:
    lines = list(pool.map(trial, trials))
print("\n".join(lines)); print(sum(l.startswith("PASS") for l in lines), "of", len(lines), "passed")
