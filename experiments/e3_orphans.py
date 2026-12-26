"""E3: when the daemon dies, does Codex exit? Do its commands?"""
import os, signal, subprocess, sys, tempfile, time
from codex_client import Codex
from proctree import table, tree

if sys.argv[1:] == ["daemon"]:
    c = Codex()
    cwd = os.path.realpath(tempfile.mkdtemp())
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    c.send("turn/start", {"threadId": tid, "effort": "low", "input": [
        {"type": "text", "text": "Run exactly this shell command in the foreground, nothing else: sleep 120"}]})
    c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution", 60)
    time.sleep(1)
    print(c.p.pid, flush=True)
    time.sleep(300)

def alive(snap):
    now = table()
    return {p: v for p, v in snap.items() if p in now and now[p][2] == v[2]}

for how in ("kill daemon only", "kill daemon and Codex's group"):
    d = subprocess.Popen([sys.executable, __file__, "daemon"], stdout=subprocess.PIPE, text=True)
    line = d.stdout.readline()
    if not line.strip(): print(how, "FAILED to start"); continue
    codex = int(line); snap = tree(codex)
    print(f"\n{how}: codex pid {codex}")
    for p, v in snap.items(): print(f"   {p} pgid={v[1]}{' (own group)' if v[1] != codex else ''} {v[3]}")
    d.kill(); d.wait()
    if "group" in how: os.killpg(codex, signal.SIGKILL)
    for s in (1, 4, 10):
        time.sleep(s)
        print(f"   +{s}s still alive:", [v[3] for v in alive(snap).values()] or "none")
    for p in alive(snap):
        try: os.kill(p, signal.SIGKILL)
        except ProcessLookupError: pass
