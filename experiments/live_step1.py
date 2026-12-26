"""Step 1 against the real Codex: two threads, approval, stop, idle close, resume, clean shutdown.

Uses a temporary data folder and a few small prompts. Build first: cargo build --release
"""
import os, re, signal, subprocess, tempfile, threading, time
from proctree import tree
from e4_memory import mb

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HUB = root + "/target/release/hub"
home, work = tempfile.mkdtemp(), os.path.realpath(tempfile.mkdtemp())
env = dict(os.environ, AGENT_HUB_HOME=home, AGENT_HUB_IDLE_SECONDS="8")
daemon = subprocess.Popen([HUB, "daemon"], env=env, stderr=open(home + "/log", "w"))
passed = []

def hub(*a, timeout=90):
    r = subprocess.run([HUB, *a], env=env, capture_output=True, text=True, timeout=timeout)
    return r.returncode, (r.stdout + r.stderr).strip()

def new(*a): return hub("new", "--cwd", work, "--model", "gpt-6-luna", "--effort", "low", *a)[1]
def names(): return [v[3] for v in tree(daemon.pid).values()][1:]
def check(name, ok, note=""):
    passed.append(ok); print(f"{'PASS' if ok else 'FAIL'}  {name}  {note}", flush=True)
def wait(f, s=40):
    end = time.monotonic() + s
    while time.monotonic() < end:
        if x := f(): return x
        time.sleep(0.2)

try:
    wait(lambda: os.path.exists(home + "/daemon.json"), 5)
    print("daemon at start:", mb(daemon.pid), "MB")
    a, b, out = new(), new(), {}
    ts = [threading.Thread(target=lambda t=t, w=w: out.update({w: hub("send", t, f"Remember the code word {w}. Reply with only that word.")}))
          for t, w in ((a, "maple"), (b, "cobalt"))]
    [t.start() for t in ts]
    both = wait(lambda: names().count("codex") == 1 and hub("list")[1].count("running") == 2)
    [t.join() for t in ts]
    check("two threads at once in one process", bool(both) and all(out[w] == (0, w) for w in out), out)
    print("daemon with two agents:", mb(daemon.pid), "MB")

    r = new("--read-only")
    t = threading.Thread(target=lambda: out.update(r=hub("send", r, "Create the file hello.txt containing hi, using a shell command. If it is blocked, ask for permission.")))
    t.start()
    def pending():
        p = subprocess.Popen([HUB, "watch", r], env=env, stdout=subprocess.PIPE, text=True)
        time.sleep(0.5); p.kill(); m = re.search(r"hub approve (\w+)", p.communicate()[0]); return m and m[1]
    asked = wait(pending)
    before = os.path.exists(work + "/hello.txt")
    if asked: hub("approve", asked)
    t.join()
    check("approval", bool(asked) and not before and os.path.exists(work + "/hello.txt"), out["r"][1][-160:].replace("\n", " | "))

    hub("send", b, "Run exactly this shell command in the foreground, nothing else: sleep 90", "--detach")
    ran = wait(lambda: "sleep" in names())
    t0 = time.monotonic(); hub("stop", b); took = time.monotonic() - t0
    check("stop", bool(ran) and "sleep" not in names(), f"{took:.2f}s, command gone: {'sleep' not in names()}")

    gone = wait(lambda: "codex" not in names(), 25)
    check("idle agents close", bool(gone), names())
    t0 = time.monotonic(); r = hub("send", a, "What was the code word? Reply with only that word.")
    check("resume remembers", r == (0, "maple"), f"{r} in {time.monotonic() - t0:.1f}s")
    print("daemon after all that:", mb(daemon.pid), "MB")
    snap = tree(daemon.pid)
    daemon.send_signal(signal.SIGTERM); daemon.wait(20); time.sleep(1)
    left = [v[3] for p, v in snap.items() if subprocess.run(["ps", "-o", "lstart=", "-p", str(p)], capture_output=True, text=True).stdout.split() == v[2].split()]
    check("clean shutdown", not left, left)
finally:
    if daemon.poll() is None: daemon.send_signal(signal.SIGTERM); daemon.wait(20)
    print("log:", open(home + "/log").read()[-1200:])
print(f"{sum(passed)} of {len(passed)} passed; data in {home}")
