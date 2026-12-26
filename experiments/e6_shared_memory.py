"""E6: real Codex memory after one short turn per thread: 3 processes of 1 thread, against 1 process of 10."""
import tempfile, time
from codex_client import Codex
from e4_memory import mb
from proctree import tree

def turns(c, n):
    for t in [c.start_thread(tempfile.mkdtemp(), "gpt-6-luna") for _ in range(n)]:
        c.send("turn/start", {"threadId": t, "effort": "low", "input": [{"type": "text", "text": "Reply with just: ok"}]})
def total(c): return sum(mb(p) for p in tree(c.p.pid))
solo, shared = [Codex() for _ in range(3)], Codex()
try:
    for c in solo: turns(c, 1)
    turns(shared, 10)
    for c, n in [*((c, 1) for c in solo), (shared, 10)]:
        done = sum(m.get("method") == "turn/completed" for m in c.seen)
        while done < n: c.wait(lambda m: m.get("method") == "turn/completed", 90); done += 1
        print(n, "turns:", [m["params"]["turn"]["status"] for m in c.seen if m.get("method") == "turn/completed"])
    time.sleep(8)
    print("one thread each:", [round(total(c)) for c in solo], "MB;  ten threads in one:", round(total(shared)), "MB")
finally:
    for c in solo + [shared]: c.p.stdin.close()
    time.sleep(2)
    for c in solo + [shared]: c.kill()
