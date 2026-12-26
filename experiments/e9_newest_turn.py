"""E9: does `thread/turns/list` (newest turn only) agree with a full `thread/read`, after a normal end and after a crash?

On copies of old threads in a home without Codex's index, it answered with no turns and no error. So an
empty or different answer must never be taken as proof that a prompt is absent.
"""
import os, signal, tempfile, uuid
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex

def shape(t, mid):
    ours = any(i["type"] == "userMessage" and i.get("clientId") == mid for i in t["items"])
    return ours, t["status"], [(i["type"], i["id"], i.get("text"), i.get("status"), i.get("aggregatedOutput")) for i in t["items"]]

def trial(ending):
    cwd, mid, c = os.path.realpath(tempfile.mkdtemp()), str(uuid.uuid4()), Codex()
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    def send(text, m): c.send("turn/start", {"threadId": tid, "clientUserMessageId": m, "effort": "low", "input": [{"type": "text", "text": text}]})
    done = lambda m: m.get("method") == "turn/completed"
    send("Reply with just: ok", str(uuid.uuid4())); c.wait(done)
    send(f"First say 'starting'. Then run exactly this shell command: sleep {1 if ending == 'completed' else 40}. Then say 'finished'.", mid)
    if ending == "completed": c.wait(done)
    else: c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution")
    if ending == "killed": os.kill(c.p.pid, signal.SIGKILL)
    else: c.p.stdin.close()
    c.p.wait(15); d = Codex()
    try:
        l = d.call("thread/turns/list", {"threadId": tid, "limit": 1, "sortDirection": "desc", "itemsView": "full"})
        r = d.call("thread/read", {"threadId": tid, "includeTurns": True})
        if "error" in l or "error" in r: return ending, l.get("error"), r.get("error")
        a, b = l["result"]["data"], r["result"]["thread"]["turns"]
        a, b = [shape(t, mid) for t in a], [shape(t, mid) for t in b]
        return ending, "same newest turn:", a == b[-1:], "| ours:", [x[0] for x in a], [x[1] for x in a], "items", [len(x[2]) for x in a], "| full read has", len(b), "turns"
    finally: d.kill()

with ThreadPoolExecutor(3) as pool:
    for r in pool.map(trial, ("completed", "cut off", "killed")): print(*r)
