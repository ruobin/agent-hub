"""A5: does something we attach to a prompt come back in `session/load`? And the full shape of finished tool calls."""
import json, os, sys, time
from concurrent.futures import ThreadPoolExecutor
from a3_more import *
ID = "0198aaaa-1111-7000-8000-0000000000"
def users(b): return [m["params"]["update"] for _, m in b.seen if (m.get("params") or {}).get("update", {}).get("sessionUpdate") == "user_message_chunk"]
def marker():
    d = folder(); a, s = opened(d, allow); T = lambda t: {"type": "text", "text": t}
    kinds = {"plain with _meta": ([T("Say one")], {"_meta": {"agentHubTurn": ID + "01"}}),
             "block _meta": ([{**T("Say two"), "_meta": {"agentHubTurn": ID + "02"}}], {}),
             "resource_link": ([T("Say three"), {"type": "resource_link", "uri": f"agent-hub:turn/{ID}03", "name": "turn"}], {}),
             "same text again": ([T("Say one")], {}),
             "slash": ([T("/nonexistent hello")], {})}
    for k, (blocks, extra) in kinds.items(): r = a.wait(ended(a.send("session/prompt", {"sessionId": s, "prompt": blocks, **extra})), 60); print(k, "->", json.dumps(r.get("result", r))[:90], "| live user echo:", users(a)); 
    print("said:", text(a)); a.kill(); b = Acp(d); b.start(); b.seen.clear(); b.call("session/load", {"sessionId": s, "cwd": d, "mcpServers": []}); print("replayed before the answer:"); [print("  ", json.dumps(u)[:400]) for u in users(b)]
    for p in ({"configId": "model", "value": "gemini-4-carbon"}, {"configId": "thought_level", "value": "medium"}, {"configId": "model", "value": "nope"}): r = b.call("session/set_config_option", {"sessionId": s, **p}); print(p, json.dumps(r.get("error") or [(o["id"], o["currentValue"]) for o in r["result"].get("configOptions", [])])[:300])
    print("bad model:", json.dumps(b.call("session/set_model", {"sessionId": s, "modelId": "nope"}))[:300]); r = b.call("session/resume", {"sessionId": "00000000-0000-4000-8000-000000000000", "cwd": d, "mcpServers": []}); print("unknown session:", json.dumps(r)[:300]); b.kill()
def shapes():
    d = folder(); open(d + "/f.txt", "w").write("hello\nworld\n"); a, s = opened(d, lambda p: deny(p) if "touch no" in json.dumps(p) else allow(p))
    a.wait(ended(prompt(a, s, "Do these one after another: 1. with your file editing tool change hello to bye in f.txt. 2. run the shell command: ls nope. 3. run the shell command: echo hi there. 4. run the shell command: touch no. It may be refused; then stop and say done.")), 100)
    for _, m in a.seen:
        u = (m.get("params") or {}).get("update") or {}
        if u.get("toolCallId") and u.get("status") in ("completed", "failed"): print("LIVE", json.dumps(u)[:1700])
    live_ = [(u["toolCallId"], u["status"]) for _, m in a.seen if (u := (m.get("params") or {}).get("update") or {}).get("status") in ("completed", "failed")]; a.kill()
    b = Acp(d); b.start(); b.seen.clear(); b.call("session/load", {"sessionId": s, "cwd": d, "mcpServers": []}); re = [u for _, m in b.seen if (u := (m.get("params") or {}).get("update") or {}).get("toolCallId")]; b.kill()
    print("same tool ids and results after a reload:", [(u["toolCallId"], u["status"]) for u in re] == live_); [print("LOADED", json.dumps(u)[:900]) for u in re]
if __name__ == "__main__": globals()[sys.argv[1]]()
