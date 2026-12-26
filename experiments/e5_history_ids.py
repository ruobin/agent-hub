"""E5: does thread/read return the same items, with the same IDs, as the live stream?"""
import os, tempfile, uuid
from codex_client import Codex

cwd, mid = os.path.realpath(tempfile.mkdtemp()), str(uuid.uuid4())
def show(items): return [(i["type"], i["id"], (i.get("text") or i.get("command") or "")[:30], i.get("status")) for i in items]
def read(c, tid):
    r = c.call("thread/read", {"threadId": tid, "includeTurns": True})
    return r["result"]["thread"]["turns"] if "result" in r else r["error"]

for ending in ("completed", "cut off"):
    c = Codex(); tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    first = "sleep 2 && echo done" if ending == "completed" else "sleep 60"
    c.send("turn/start", {"threadId": tid, "clientUserMessageId": mid, "effort": "low", "input": [
        {"type": "text", "text": f"First say 'starting' in a message. Then run exactly this shell command: {first}. Then say 'finished'."}]})
    if ending == "completed":
        c.wait(lambda m: m.get("method") == "turn/completed", 60)
    else:
        c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution", 60)
    live = [m["params"]["item"] for m in c.seen if m.get("method") == ("item/completed" if ending == "completed" else "item/started")]
    c.p.stdin.close(); c.p.wait(15)
    d = Codex(); turns = read(d, tid)
    print(f"== {ending}\nlive:"); [print("  ", x) for x in show(live)]
    print("history:")
    for t in turns: print("  turn", t["status"], t.get("itemsView")); [print("    ", x) for x in show(t["items"])]
    if ending == "completed": print("unknown thread:", read(d, str(uuid.uuid4())))
    d.kill()
