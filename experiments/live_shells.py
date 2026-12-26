"""Kill the real Codex while it runs shells of its own, and see whether they outlive it.

Usage: live_shells.py [path to hub]
"""
import os, signal, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from proctree import table, tree

HUB = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/target/release/hub"
def trial(age):
    home, work = tempfile.mkdtemp(), os.path.realpath(tempfile.mkdtemp()); env = dict(os.environ, AGENT_HUB_HOME=home)
    d = subprocess.Popen([HUB, "daemon"], env=env, stderr=open(home + "/log", "a"))
    try:
        while not os.path.exists(home + "/daemon.json"): time.sleep(0.05)
        run = lambda *a: subprocess.run([HUB, *a], env=env, capture_output=True, text=True, timeout=60).stdout.strip()
        t = run("new", "--cwd", work, "--model", "gpt-6-luna", "--effort", "low"); run("send", t, "Reply with only: ok", "--detach")
        end = time.monotonic() + 20; shells = {}
        while not shells and time.monotonic() < end: shells = {p: v for p, v in tree(d.pid).items() if v[3] in ("zsh", "bash", "sh")}
        time.sleep(age); before = tree(d.pid); shells = {p: v for p, v in before.items() if v[3] in ("zsh", "bash", "sh")}
        codex = next(p for p, v in before.items() if v[3] == "codex"); os.kill(codex, signal.SIGKILL)
        out = []
        for wait in (1.5, 4):
            time.sleep(wait); now = table(); out.append(sum(p in now and now[p][2] == v[2] for p, v in shells.items()))
        for p, v in shells.items():
            if p in now and now[p][2] == v[2]: os.kill(p, signal.SIGKILL)
        return age, len(shells), sum(v[1] == codex for v in shells.values()), *out
    finally: d.send_signal(signal.SIGTERM); d.wait(20)
if __name__ == "__main__":
    print("shell age | shells | in Codex's group | left after 1.5 s | after 5.5 s")
    with ThreadPoolExecutor(3) as pool:
        for r in pool.map(trial, [0, 0, 0.1, 0.1, 0.3, 0.3, 0.6, 0.6, 1, 1]): print("  ", *r, sep="\t")
