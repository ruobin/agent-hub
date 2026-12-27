"""A1: what does `agy acp` offer, and which processes does it use? Sends no prompt."""
import json, os, subprocess, tempfile, time
from acp_client import Acp
def agys(): return set(subprocess.run(["pgrep", "-x", "agy"], capture_output=True, text=True).stdout.split())
live = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/target/live"; os.makedirs(live, exist_ok=True)
d = tempfile.mkdtemp(dir=live); before = agys(); a = Acp(d)
try:
    t = time.monotonic(); print("initialize", json.dumps(a.start(), indent=1), f"{time.monotonic() - t:.1f}s")
    t = time.monotonic(); r = a.new(d); print("session/new", json.dumps(r, indent=1)[:6000], f"{time.monotonic() - t:.1f}s")
    time.sleep(2); print("agy processes added:", len(agys() - before), "own pid", a.p.pid)
    print(subprocess.run(["ps", "-axo", "pid,ppid,pgid,rss,command"], capture_output=True, text=True).stdout.count("agy"))
    for p in agys() - before: print(subprocess.run(["ps", "-o", "pid,ppid,pgid,rss,command", "-p", p], capture_output=True, text=True).stdout.splitlines()[-1][:200])
finally:
    a.kill(); time.sleep(1); print("left after a kill:", agys() - before); print("stderr:", "".join(a.err)[-800:])
