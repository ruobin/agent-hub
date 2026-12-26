"""Ten threads on one real Codex: memory, stopping one of two commands, and killing Codex under two turns."""
import json, os, signal, sqlite3, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from e4_memory import mb
from proctree import tree, table

HUB = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/target/release/hub"
home = tempfile.mkdtemp(); env = dict(os.environ, AGENT_HUB_HOME=home)
d = subprocess.Popen([HUB, "daemon"], env=env, stderr=open(home + "/log", "a"))
while not os.path.exists(home + "/daemon.json"): time.sleep(0.05)
def hub(*a):
    r = subprocess.run([HUB, *a], env=env, capture_output=True, text=True, timeout=120); return r.stdout.strip() or r.stderr
def last(t):
    with sqlite3.connect(f"file:{home}/hub.sqlite?mode=ro", uri=True) as db: return db.execute("SELECT status FROM turn WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1", (t,)).fetchone()[0]
def wait(f, s=60):
    end = time.monotonic() + s
    while not f() and time.monotonic() < end: time.sleep(0.05)
    return f()
def check(name, ok, info=""): print("PASS" if ok else "FAIL", name, info)
def codexes(): return [p for p, v in tree(d.pid).items() if v[3] == "codex" and v[0] == d.pid]
try:
    dirs = [os.path.realpath(tempfile.mkdtemp()) for _ in range(10)]
    threads = [hub("new", "--cwd", x, "--model", "gpt-6-luna", "--effort", "low") for x in dirs]
    with ThreadPoolExecutor(5) as pool: list(pool.map(lambda t: hub("send", t, "Reply with just: ok"), threads))
    check("ten threads answered in one process", all(last(t) == "completed" for t in threads) and len(codexes()) == 1, f"{len(codexes())} codex")
    time.sleep(8); print(f"daemon {mb(d.pid):.1f} MB, Codex {sum(mb(p) for p in tree(d.pid) if p != d.pid):.0f} MB")
    def command(i, n):
        m = f"{dirs[i]}/m{n}"; hub("send", threads[i], f"Run exactly this shell command in the foreground, nothing else: touch m{n}; sleep 12; touch m{n}-done", "--detach")
        return wait(lambda: os.path.exists(m))
    with ThreadPoolExecutor(2) as pool: ran = list(pool.map(lambda i: command(i, 1), (0, 1)))
    t0 = time.monotonic(); hub("stop", threads[0]); took = time.monotonic() - t0
    wait(lambda: last(threads[1]) not in ("queued", "starting", "running"))
    check("stop ends one command and not the other", all(ran) and not os.path.exists(dirs[0] + "/m1-done") and os.path.exists(dirs[1] + "/m1-done") and last(threads[1]) == "completed", f"stop took {took:.2f}s")
    with ThreadPoolExecutor(2) as pool: ran = list(pool.map(lambda i: command(i, 2), (2, 3)))
    time.sleep(1); before = tree(d.pid); os.kill(codexes()[0], signal.SIGKILL)
    wait(lambda: last(threads[2]) != "running" and last(threads[3]) != "running")
    now = table(); left = [v[3] for p, v in before.items() if p != d.pid and p in now and now[p][2] == v[2]]
    check("both turns settled after Codex was killed", all(ran) and [last(threads[i]) for i in (2, 3)] == ["interrupted"] * 2 and not left, f"left running: {left or 'none'}")
    check("the thread remembers and goes on", "maple" in hub("send", threads[2], "Reply with just the word maple").lower())
finally:
    d.send_signal(signal.SIGTERM); d.wait(20)
