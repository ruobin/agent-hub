"""More about `agy acp`. Usage: a3_more.py readonly|mcp|shared|background|close|open"""
import json, os, signal, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from a2_turns import *
from proctree import tree
def drain(a, s):
    try: a.wait(lambda m: False, s)
    except Exception: pass
def asked(a): return [m["params"]["toolCall"].get("title") for _, m in a.seen if m.get("method") == "session/request_permission"]
def tools(a):
    got = {}
    for _, m in a.seen:
        u = (m.get("params") or {}).get("update") or {}
        if u.get("toolCallId"): got[u["toolCallId"]] = (u.get("name"), (u.get("title") or "")[:70], u.get("status"))
    return list(got.values())
def text(a): return "".join((m["params"]["update"].get("content") or {}).get("text", "") for _, m in a.seen if (m.get("params") or {}).get("update", {}).get("sessionUpdate") == "agent_message_chunk")[-300:]

def readonly():
    # `sleep` and `cat` are always allowed by this user's own rules; `touch` is not. The rules must not matter in a read-only thread.
    ask = "Run these shell commands one after another, each as its own command, even if one is refused: `sleep 1`, then `cat f.txt`, then `sleep 1 > made.txt`, then `touch other.txt`. Then edit f.txt with your editing tool to say bye. If refused, do not try another way. Then say done."
    def one(arg):
        name, mode, args = arg; d = folder(); open(d + "/f.txt", "w").write("hello\n"); a, s = opened(d, deny, mode, args); drain_id = prompt(a, s, ask); r = a.wait(ended(drain_id), 100); a.kill()
        return f"== {name}: asked {asked(a)}\n   tools {tools(a)}\n   files {sorted(os.listdir(d))} f={open(d + '/f.txt').read()!r}\n   says {text(a)!r}"
    with ThreadPoolExecutor(4) as pool:
        for r in pool.map(one, [("default", None, ()), ("plan", "plan", ()), ("default, sandbox", None, ("--sandbox",)), ("plan, sandbox", "plan", ("--sandbox",))]): print(r)

def mcp():
    here = os.path.dirname(os.path.abspath(__file__)); log = tempfile.mkdtemp(dir=live) + "/log"
    def server(n): return {"name": "agent-hub", "command": sys.executable, "args": [here + "/d1_mcp.py", "serve", n, log], "env": []}
    d = folder(); a = Acp(d, (), allow); a.start(); ids = {}
    for n in ("one", "two"):
        s = a.new(d, [server(n)])["result"]["sessionId"]; ids[n] = s; a.call("session/set_model", {"sessionId": s, "modelId": MODEL})
    a.seen.clear(); t = time.monotonic(); rids = [prompt(a, s, "Call the tool who_am_i, then the tool slow_job with seconds=75. Then reply with both results and nothing else.") for s in ids.values()]
    left = set(rids)
    while left: left.discard(a.wait(lambda m: m.get("id") in left and "method" not in m, 150).get("id"))
    print(f"two sessions in one process, {time.monotonic() - t:.0f}s, says {text(a)!r}, asked {asked(a)}"); print([json.dumps(m["params"]["toolCall"])[:500] for _, m in a.seen if m.get("method") == "session/request_permission"][:1])
    r = a.call("session/close", {"sessionId": ids["one"]}); time.sleep(3); log_ = [json.loads(l) for l in open(log)]
    print("close:", json.dumps(r)[:200], "| servers:", [(l["server"], l["pid"]) for l in log_ if "start" in l], "ended:", [l["server"] for l in log_ if "eof" in l]); a.kill()

def shared():
    d = folder(); a = Acp(d, (), allow); a.start(); mb = lambda: round(sum(int(x) for x in subprocess.run(["ps", "-o", "rss=", "-g", str(a.p.pid)], capture_output=True, text=True).stdout.split()) / 1024)
    out = [mb()]; ids = []
    for i in range(4): ids.append(a.new(folder())["result"]["sessionId"]); a.call("session/set_model", {"sessionId": ids[-1], "modelId": MODEL}); out.append(mb())
    a.seen.clear(); t = time.monotonic(); left = {prompt(a, s, "Run exactly this shell command: pwd. Then reply with only its output.") for s in ids}
    while left: left.discard(a.wait(lambda m: m.get("id") in left and "method" not in m, 90).get("id"))
    print("MB for one process with 0 to 4 sessions:", out, "after 4 turns at once:", mb(), f"{time.monotonic() - t:.0f}s; answers mixed up:", sum(m["params"]["sessionId"] not in ids for _, m in a.seen if "sessionId" in (m.get("params") or {}))); a.kill()

def background():
    d = folder(); a, s = opened(d, allow); r = a.wait(ended(prompt(a, s, "Start this shell command in the background, do not wait for it, and then say started: sleep 96")), 90)
    print("turn over:", r["result"]["stopReason"], "still running:", running("sleep 96"), text(a)); a.write({"method": "session/cancel", "params": {"sessionId": s}}); drain(a, 2); print("after a cancel:", running("sleep 96"))
    r = a.call("session/close", {"sessionId": s}); drain(a, 2); print("after closing the session:", running("sleep 96")); a.kill(); [os.kill(int(p), 9) for p in running("sleep 96")]
    # A command that takes longer than the tool waits for by itself.
    a, s = opened(d, allow); t = time.monotonic(); r = a.wait(ended(prompt(a, s, "Run exactly this shell command and wait until it is over, then reply with its output: sleep 25; echo finished-25")), 90); print(f"25 s command: over after {time.monotonic() - t:.0f}s, {text(a)!r}, {tools(a)}"); a.kill()

def close():
    def one(how):
        w = {"stdin closed": 93, "SIGTERM": 94, "SIGINT": 95}[how]; d = folder(); a, s = opened(d, allow); prompt(a, s, f"Run exactly this shell command in the foreground and wait for it: touch on; sleep {w}"); end = time.time() + 60
        while not os.path.exists(d + "/on") and time.time() < end: drain(a, .2)
        t = time.monotonic(); a.p.stdin.close() if how == "stdin closed" else a.p.send_signal(getattr(signal, how))
        try: a.p.wait(15); took = f"{time.monotonic() - t:.2f}s, code {a.p.returncode}"
        except subprocess.TimeoutExpired: took = "still there after 15 s"
        time.sleep(.5); left = running(f"sleep {w}"); a.kill(); [os.kill(int(p), 9) for p in left]; return how, took, "command left:", left
    with ThreadPoolExecutor(3) as pool:
        for r in pool.map(one, ["stdin closed", "SIGTERM", "SIGINT"]): print(*r)

def open_():
    d = folder(); a, s = opened(d, None); rid = prompt(a, s, "Run exactly this shell command: touch made"); a.wait(lambda m: m.get("method") == "session/request_permission", 60); print("options:", [(o["optionId"], o["kind"], o["name"]) for o in a.seen[-1][1]["params"]["options"]])
    a.write({"method": "session/cancel", "params": {"sessionId": s}}); r = a.wait(ended(rid), 20); print("cancel with an open question:", r["result"]["stopReason"], os.listdir(d))
    a.answer = allow; rid = prompt(a, s, "Say ok"); second = prompt(a, s, "Say blue instead"); left = {rid, second}
    while left: m = a.wait(lambda m: m.get("id") in left and "method" not in m, 60); left.discard(m["id"]); print("prompt during a turn:", m["id"] == second, json.dumps(m.get("result") or m)[:120])
    print(text(a)); a.kill()
if __name__ == "__main__": globals()[{"open": "open_"}.get(sys.argv[1], sys.argv[1])]()
