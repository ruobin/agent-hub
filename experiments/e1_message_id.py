"""E1: does thread/read return our clientId from a new process?"""
import tempfile, uuid
from codex_client import Codex

def user_ids(r):
    return [(t["status"], i.get("clientId")) for t in r["result"]["thread"]["turns"]
            for i in t["items"] if i["type"] == "userMessage"]

cwd, mid = tempfile.mkdtemp(), str(uuid.uuid4())
a = Codex()
tid = a.start_thread(cwd, "gpt-6-luna")
a.call("turn/start", {"threadId": tid, "clientUserMessageId": mid, "effort": "low",
                      "input": [{"type": "text", "text": "Reply with only: ok"}]})
a.wait(lambda m: m.get("method") == "turn/completed", 90)
print("same process:", user_ids(a.call("thread/read", {"threadId": tid, "includeTurns": True})))
a.kill()
b = Codex()
r = b.call("thread/read", {"threadId": tid, "includeTurns": True})
print("new process: ", user_ids(r) if "result" in r else r)
print("sent id:     ", mid)
print("item types:  ", [i["type"] for t in r["result"]["thread"]["turns"] for i in t["items"]])
b.kill()
