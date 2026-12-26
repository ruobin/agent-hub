"""E2: kill Codex at set points after turn/start. Is the message saved before work begins?"""
import os, tempfile, time, uuid
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex

def is_item(m, method, kind):
    return m.get("method") == method and m["params"]["item"]["type"] == kind

POINTS = {
    "0 right after write": None,
    "1 50 ms after write": 0.05,
    "2 turn/start response": lambda m: "result" in m and "turn" in m["result"],
    "3 turn/started": lambda m: m.get("method") == "turn/started",
    "4 user item completed": lambda m: is_item(m, "item/completed", "userMessage"),
    "5 command started": lambda m: is_item(m, "item/started", "commandExecution"),
}

def trial(point):
    stop, cwd, mid = POINTS[point], os.path.realpath(tempfile.mkdtemp()), str(uuid.uuid4())
    c = Codex()
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    t0 = time.monotonic()
    c.send("turn/start", {"threadId": tid, "clientUserMessageId": mid, "effort": "low", "input": [
        {"type": "text", "text": "Run exactly this shell command, nothing else: touch marker && sleep 3"}]})
    note = ""
    try:
        if callable(stop): c.wait(stop, 60)
        elif stop: time.sleep(stop)
    except Exception as e:
        note = f" ({type(e).__name__}, point not reached)"
    ms = round((time.monotonic() - t0) * 1000)
    c.kill()
    return point + note, ms, tid, mid, cwd

with ThreadPoolExecutor(3) as pool:
    done = list(pool.map(trial, [p for p in POINTS for _ in range(3)]))
time.sleep(4)
r = Codex()
for point, ms, tid, mid, cwd in done:
    x = r.call("thread/read", {"threadId": tid, "includeTurns": True})
    if "error" in x:
        found = "ERROR " + x["error"]["message"][:90].replace(tid, "<id>")
    else:
        turns = x["result"]["thread"]["turns"]
        hit = [t["status"] for t in turns for i in t["items"] if i.get("clientId") == mid]
        found = f"found, turn {hit[0]}" if hit else f"absent ({len(turns)} turns)"
    print(f"{point:28} killed at {ms:6} ms  marker={os.path.exists(cwd + '/marker')!s:5}  {found}")
r.kill()
