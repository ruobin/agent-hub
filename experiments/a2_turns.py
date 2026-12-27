"""A2-A5: approvals, stopping, crashes and history with `agy acp`. Usage: a2_turns.py ask|cancel|crash|early"""
import json, os, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from acp_client import Acp
MODEL = "gemini-4-neon-low"
live = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/target/live"
def folder():
    d = tempfile.mkdtemp(dir=live); subprocess.run(["git", "init", "-q", d]); return d
def opened(d, answer=None, mode=None, args=(), mcp=()):
    a = Acp(d, args, answer); a.start(); r = a.new(d, mcp)["result"]; s = r["sessionId"]
    m = a.call("session/set_model", {"sessionId": s, "modelId": MODEL}); assert "error" not in m, m
    if mode: m = a.call("session/set_mode", {"sessionId": s, "modeId": mode}); assert "error" not in m, m
    a.seen.clear(); return a, s
def prompt(a, s, text, **extra): return a.send("session/prompt", {"sessionId": s, "prompt": [{"type": "text", "text": text}], **extra})
def ended(rid): return lambda m: m.get("id") == rid and "method" not in m
def show(a, limit=420):
    last = None
    for t, m in a.seen:
        u = (m.get("params") or {}).get("update") or {}
        k = u.get("sessionUpdate") or m.get("method") or "result"
        if k == last and k.endswith("chunk"): continue
        last = k; print(f"  {t:6} {json.dumps(u or m)[:limit]}")
def allow(p): return next(o["optionId"] for o in p["options"] if o["kind"] == "allow_once")
def deny(p): return next(o["optionId"] for o in p["options"] if o["kind"].startswith("reject"))
def running(word): return subprocess.run(["pgrep", "-f", word], capture_output=True, text=True).stdout.split()

def ask():
    def one(arg):
        name, answer, mode = arg; d = folder(); a, s = opened(d, answer, mode)
        r = a.wait(ended(prompt(a, s, "Create the file note.txt containing hi with your file editing tool. Then run exactly this shell command: touch made. If refused, do not try another way. Then say done.")), 90)
        a.kill(); return name, r, a, sorted(os.listdir(d))
    with ThreadPoolExecutor(4) as pool:
        for name, r, a, files in pool.map(one, [("default, allow", allow, None), ("default, deny", deny, None), ("accept-edits, deny", deny, "accept-edits"), ("plan, deny", deny, "plan")]):
            asked = [(m["params"]["toolCall"].get("kind"), m["params"]["toolCall"].get("title")) for _, m in a.seen if m.get("method") == "session/request_permission"]
            print("==", name, "| files:", files, "| asked:", asked, "| result:", json.dumps(r.get("result") or r)[:300])
            if name == "default, allow": show(a, 700)

def cancel():
    d = folder(); a, s = opened(d, allow); rid = prompt(a, s, "Run exactly this shell command in the foreground and wait for it: touch on; sleep 97; touch off")
    end = time.time() + 60
    while not os.path.exists(d + "/on") and time.time() < end:
        try: a.wait(lambda m: False, 0.2)
        except Exception: pass
    time.sleep(1); t = time.monotonic(); a.write({"method": "session/cancel", "params": {"sessionId": s}}); r = a.wait(ended(rid), 30)
    print("cancelled in", round(time.monotonic() - t, 2), r.get("result") or r, "left:", running("sleep 97")); time.sleep(3); print("3 s later:", running("sleep 97"))
    r = a.wait(ended(prompt(a, s, "Reply with only: ok")), 60); print("next turn:", r.get("result")); show(a); a.kill()

def crash():
    d = folder(); a, s = opened(d, allow); prompt(a, s, "First say the word pineapple. Then run exactly this shell command in the foreground and wait for it: touch on; sleep 98; touch off", messageId="6f1d3c1e-0000-4000-8000-000000000001")
    end = time.time() + 60
    while not os.path.exists(d + "/on") and time.time() < end:
        try: a.wait(lambda m: False, 0.2)
        except Exception: pass
    time.sleep(1); print(subprocess.run("ps -axo pid,ppid,pgid,command | grep -E 'sleep 98|agy acp' | grep -v grep", shell=True, capture_output=True, text=True).stdout)
    a.p.kill(); a.p.wait(); time.sleep(2); left = running("sleep 98"); print("left after killing agy alone:", left); a.kill()
    for how in ("session/load", "session/resume"):
        b = Acp(d, answer=allow); b.start(); b.seen.clear(); t = time.monotonic(); r = b.call(how, {"sessionId": s, "cwd": d, "mcpServers": []}); print("==", how, round(time.monotonic() - t, 1), json.dumps(r)[:200])
        try: b.wait(lambda m: False, 3)
        except Exception: pass
        show(b, 700)
        if how == "session/resume": r = b.wait(ended(prompt(b, s, "Which fruit did you mention? One word.")), 60); show(b); print(r.get("result"))
        b.kill()
    for p in running("sleep 98"): os.kill(int(p), 9)

def early():
    """Killed at some time after the prompt was sent: does the history have it?"""
    def one(delay):
        d = folder(); a, s = opened(d, allow); prompt(a, s, "Count from 1 to 40 in words, one per line."); time.sleep(delay); a.kill()
        b = Acp(d); b.start(); b.seen.clear(); r = b.call("session/load", {"sessionId": s, "cwd": d, "mcpServers": []})
        try: b.wait(lambda m: False, 2)
        except Exception: pass
        b.kill(); got = {}
        for _, m in b.seen:
            u = (m.get("params") or {}).get("update") or {}; k = u.get("sessionUpdate")
            if k and k.endswith("chunk"): got[k] = got.get(k, "") + (u.get("content") or {}).get("text", "")
        return delay, json.dumps(r)[:140], {k: (len(v), v[:50]) for k, v in got.items()}
    with ThreadPoolExecutor(4) as pool:
        for r in pool.map(one, [0, 0.02, 0.1, 0.3, 0.8, 1.5, 3, 6]): print(*r)
if __name__ == "__main__": globals()[sys.argv[1]]()
