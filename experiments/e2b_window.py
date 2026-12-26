"""E2 follow-up: kills across the unsafe window, on first and second turns, and a closed stdin."""
import os, sys, tempfile, time, uuid
from concurrent.futures import ThreadPoolExecutor
from codex_client import Codex

def trial(a):
    turn, how, delay = a
    cwd, mid = os.path.realpath(tempfile.mkdtemp()), str(uuid.uuid4())
    c = Codex()
    tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
    if turn == 2:
        c.call("turn/start", {"threadId": tid, "effort": "low", "input": [{"type": "text", "text": "Reply with only: ok"}]})
        c.wait(lambda m: m.get("method") == "turn/completed", 90)
    c.send("turn/start", {"threadId": tid, "clientUserMessageId": mid, "effort": "low", "input": [
        {"type": "text", "text": "Run exactly this shell command, nothing else: touch marker && sleep 3"}]})
    time.sleep(delay)
    exit_s = None
    if how == "eof":
        t = time.monotonic(); c.p.stdin.close()
        try: c.p.wait(30); exit_s = round(time.monotonic() - t, 1)
        except Exception: exit_s = ">30"
    c.kill()
    return turn, how, delay, exit_s, tid, mid, cwd

kills = [(t, "kill", d) for t in (1, 2) for d in (0.7, 1.0, 1.3, 1.6, 2.0, 2.5, 3.0)]
eofs = [(t, "eof", d) for t in (1, 2) for d in (0, 0.05, 1.0)]
with ThreadPoolExecutor(4) as pool: done = list(pool.map(trial, kills + eofs))
time.sleep(4)
r = Codex()
for turn, how, delay, exit_s, tid, mid, cwd in done:
    x = r.call("thread/read", {"threadId": tid, "includeTurns": True})
    if "error" in x: found = "ERROR " + x["error"]["message"].replace(tid, "<id>")[:60]
    else:
        hit = [t["status"] for t in x["result"]["thread"]["turns"] for i in t["items"] if i.get("clientId") == mid]
        found = f"found, {hit[0]}" if hit else "absent"
    m = os.path.exists(cwd + "/marker")
    print(f"turn {turn} {how:4} at {delay:4}s exit={exit_s}  marker={m!s:5} {found}{'   <-- UNSAFE' if m and 'found' not in found else ''}")
r.kill()
