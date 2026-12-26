"""E7: in a shared Codex, what happens when a thread is unsubscribed, read, and resumed? How do subagents name their parent?"""
import json, os, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex
from e4_memory import mb
from proctree import tree

def ask(c, t, text, limit=60):
    c.send("turn/start", {"threadId": t, "effort": "low", "input": [{"type": "text", "text": text}]})
    return c.wait(lambda m: m.get("method") == "turn/completed" and m["params"]["threadId"] == t, limit)["params"]["turn"]["status"]
def brief(r): return json.dumps(r.get("error") or {k: (v if k == "status" else "...") for k, v in r["result"].items() if k in ("status", "thread")})
def total(c): return round(sum(mb(p) for p in tree(c.p.pid)))

def unload():
    c, out = Codex(), []
    try:
        ts = [c.start_thread(tempfile.mkdtemp(), "gpt-6-luna") for _ in range(5)]
        for t in ts: ask(c, t, "Reply with just: ok")
        time.sleep(3); out.append(f"5 threads: {total(c)} MB")
        t0 = time.monotonic()
        for t in ts[1:]: c.call("thread/unsubscribe", {"threadId": t})
        out.append("unsubscribe: " + brief(c.call("thread/unsubscribe", {"threadId": ts[0]})))
        for i in range(40):
            r = c.call("thread/resume", {"threadId": ts[0]})
            if i == 0 or "result" in r: out.append(f"resume after {time.monotonic() - t0:.2f}s: {brief(r)}")
            if "result" in r: break
            time.sleep(0.25)
        out.append("turn after resume: " + ask(c, ts[0], "Reply with just: again"))
        out.append("read of an unloaded thread: " + brief(c.call("thread/read", {"threadId": ts[1], "includeTurns": True})))
        time.sleep(8); out.append(f"after unloading 4: {total(c)} MB")
        out.append("closed: %d" % sum(m.get("method") == "thread/closed" for m in c.seen))
    finally: c.kill()
    return out

def cleaning():
    """Does cleaning thread A leave thread B's command alone?"""
    c, out = Codex(), []
    try:
        d = [os.path.realpath(tempfile.mkdtemp()) for _ in range(2)]
        a, b = (c.start_thread(x, "gpt-6-luna", "workspace-write") for x in d)
        for t in (a, b): c.send("turn/start", {"threadId": t, "effort": "low", "input": [{"type": "text", "text": "Run exactly this shell command in the foreground, nothing else: sleep 25; echo done > marker"}]})
        for t in (a, b): 
            if not any(m.get("method") == "item/started" and m["params"]["threadId"] == t and m["params"]["item"]["type"] == "commandExecution" for m in c.seen):
                c.wait(lambda m: m.get("method") == "item/started" and m["params"]["threadId"] == t and m["params"]["item"]["type"] == "commandExecution")
        time.sleep(1)
        turn = next(m["params"]["turn"]["id"] for m in c.seen if m.get("method") == "turn/started" and m["params"]["threadId"] == a)
        c.call("turn/interrupt", {"threadId": a, "turnId": turn}); c.call("thread/backgroundTerminals/clean", {"threadId": a})
        c.wait(lambda m: m.get("method") == "turn/completed" and m["params"]["threadId"] == b, 60)
        out.append(f"stopped thread's command finished: {os.path.exists(d[0] + '/marker')}; other thread's: {os.path.exists(d[1] + '/marker')}")
    finally: c.kill()
    return out

def subagent():
    c, out = Codex(), []
    try:
        t = c.start_thread(os.path.realpath(tempfile.mkdtemp()), "gpt-6-luna")
        out.append("turn: " + ask(c, t, "Use your subagent tool to spawn exactly one subagent whose task is: reply with the word pear. Wait for it, then tell me what it said.", 75))
        for m in c.seen:
            if m.get("method") == "thread/started":
                th = m["params"]["thread"]; out.append(f"started: ours={th['id'] == t} parent_is_ours={th.get('parentThreadId') == t}")
        out.append(f"threads seen: {len({m['params']['threadId'] for m in c.seen if 'threadId' in (m.get('params') or {})})}")
    finally: c.kill()
    return out

def safe(f):
    try: return f()
    except Exception as e: return [f"{type(e).__name__}: {e}"]
with ThreadPoolExecutor(3) as pool:
    for f, r in zip((unload, cleaning, subagent), pool.map(safe, (unload, cleaning, subagent))): print(f.__name__, *r, sep="\n   ")
