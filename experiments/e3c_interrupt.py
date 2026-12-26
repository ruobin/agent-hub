"""E3 follow-up: does turn/interrupt stop the command, and does backgroundTerminals/clean? Resume time."""
import os, signal, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex
from proctree import tree

def sleeps(c): return [p for p, v in tree(c.p.pid).items() if v[3] == "sleep"]

def trial(n):
    c = Codex(); cwd = os.path.realpath(tempfile.mkdtemp())
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    c.send("turn/start", {"threadId": tid, "effort": "low", "input": [
        {"type": "text", "text": "Run exactly this shell command in the foreground, nothing else: sleep 90"}]})
    m = c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution", 60)
    time.sleep(1); out = [f"trial {n}: before {len(sleeps(c))}"]
    t = time.monotonic()
    c.call("turn/interrupt", {"threadId": tid, "turnId": m["params"]["turnId"]})
    e = c.wait(lambda m: m.get("method") == "turn/completed", 15)
    out.append(f"{e['params']['turn']['status']} in {(time.monotonic() - t) * 1000:.0f} ms")
    time.sleep(10); out.append(f"10 s later {len(sleeps(c))}")
    r = c.call("thread/backgroundTerminals/clean", {"threadId": tid})
    time.sleep(2); out.append(f"clean -> {'error ' + r['error']['message'][:80] if 'error' in r else 'ok'}, left {len(sleeps(c))}")
    for p in sleeps(c): os.kill(p, signal.SIGKILL)
    c.p.stdin.close(); c.p.wait(10)
    t = time.monotonic(); d = Codex(); a = time.monotonic()
    d.call("thread/resume", {"threadId": tid}); b = time.monotonic()
    out.append(f"cold start {a - t:.2f}s + resume {b - a:.2f}s"); d.kill()
    return "; ".join(out)

with ThreadPoolExecutor(3) as pool:
    for l in pool.map(trial, [1, 2, 3]): print(l)
