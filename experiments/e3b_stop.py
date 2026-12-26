"""E3/E4 follow-up: which ways of stopping Codex also stop its command? Memory after a turn."""
import os, signal, subprocess, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex
from proctree import table, tree
from e4_memory import mb

def running(how):
    c = Codex(); cwd = os.path.realpath(tempfile.mkdtemp())
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    c.send("turn/start", {"threadId": tid, "effort": "low", "input": [
        {"type": "text", "text": "Run exactly this shell command in the foreground, nothing else: sleep 100"}]})
    m = c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution", 60)
    time.sleep(1); snap = tree(c.p.pid); extra = ""
    if how == "turn/interrupt":
        c.call("turn/interrupt", {"threadId": tid, "turnId": m["params"]["turnId"]})
        c.wait(lambda m: m.get("method") == "turn/completed", 15); time.sleep(2)
        extra = "; idle after turn: " + ", ".join(f"{v[3]} {mb(p):.0f} MB" for p, v in tree(c.p.pid).items())
    elif how == "SIGTERM group": os.killpg(c.p.pid, signal.SIGTERM)
    elif how == "close stdin": c.p.stdin.close()
    time.sleep(4); c.p.poll(); now = table()
    left = {p: v[3] for p, v in snap.items() if p in now and now[p][2] == v[2]}
    c.kill()
    for p, n in left.items():
        if n == "sleep": os.kill(p, signal.SIGKILL)
    return f"{how:15} had command: {'sleep' in [v[3] for v in snap.values()]}  left after: {sorted(left.values()) or 'none'}{extra}"

with ThreadPoolExecutor(3) as pool:
    for l in pool.map(running, ["turn/interrupt", "SIGTERM group", "close stdin"]): print(l)
