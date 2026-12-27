"""G2: can a busy session be copied into another folder, and does the copy work there while the first goes on?"""
import subprocess, tempfile, time, uuid, os
from concurrent.futures import ThreadPoolExecutor
from g1_send_now import TOOL
ASK = "Run exactly this shell command: pwd. Then reply with its output, and with the first five words of my very first message."
PLAIN = "The code word is BANANA. Reply with only: ok"
def folders():
    a = os.path.realpath(tempfile.mkdtemp()); subprocess.run("git init -q && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m x && git worktree add -q ../$(basename $PWD)-w", shell=True, cwd=a, check=True); return a, a + "-w"
def claude():
    from claude_client import Claude, transcript
    a, b = folders(); c = Claude(a, mode="bypassPermissions"); out = []
    try:
        c.send(PLAIN); c.result(); c.send(TOOL); c.wait(lambda m: m["type"] == "assistant" and any(x["type"] == "tool_use" for x in m["message"]["content"]))
        new = str(uuid.uuid4()); d = Claude(b, resume=c.session, mode="bypassPermissions", extra=["--fork-session", "--session-id", new])
        try: d.send(ASK); r = d.result(); out += [f"by ID from the other folder: {r['subtype']} {r.get('result', r.get('errors'))!r}", f"saved under the new ID: {transcript(new) is not None}"]
        except Exception as e: out.append(f"by ID from the other folder: {e}")
        finally: d.kill()
        out.append(f"first: {c.result()['result'][-30:]!r}, its transcript has the copy's prompt: {ASK in str(transcript(c.session))}")
        e = Claude(b, resume=new, mode="bypassPermissions")
        try: e.send("What is the code word? Only the word."); out.append(f"copy resumed: {e.result().get('result')!r}")
        except Exception as x: out.append(f"copy resumed: {x}")
        finally: e.kill()
        return out
    finally: c.kill()
def codex():
    from codex_client import Codex
    a, b = folders(); c = Codex(); out = []
    try:
        t = c.start_thread(a, "gpt-6-luna", "danger-full-access")
        go = lambda th, x: c.call("turn/start", {"threadId": th, "effort": "low", "input": [{"type": "text", "text": x}]})
        end = lambda th: c.wait(lambda m: m.get("method") == "turn/completed" and m["params"]["threadId"] == th, 90)
        go(t, PLAIN); end(t); go(t, TOOL); c.wait(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution")
        r = c.call("thread/fork", {"threadId": t, "cwd": b, "sandbox": "danger-full-access", "approvalPolicy": "never", "model": "gpt-6-luna"})
        f = r["result"]["thread"]["id"]; out.append(f"fork: cwd {r['result'].get('cwd') == b}, turns {[(x['status'], len(x['items'])) for x in r['result']['thread']['turns']]}")
        go(f, ASK); end(f); out.append("copy said: " + repr([m["params"]["item"]["text"] for m in c.seen if m.get("method") == "item/completed" and m["params"]["threadId"] == f and m["params"]["item"]["type"] == "agentMessage"][-1]))
        if not any(m.get("method") == "turn/completed" and m["params"]["threadId"] == t and m["params"]["turn"]["status"] == "completed" for m in c.seen[-1:]): pass
        time.sleep(8); r = c.call("thread/read", {"threadId": t, "includeTurns": True}); out.append(f"first: {[(x['status'], len(x['items'])) for x in r['result']['thread']['turns']]}")
        return out
    finally: c.kill()
def agy():
    from acp_client import Acp
    a, b = folders(); c = Acp(a, answer=lambda p: next(o["optionId"] for o in p["options"] if o["kind"].startswith("allow"))); out = []
    try:
        c.start(); s = c.new(a)["result"]["sessionId"]; done = {}
        say = lambda c, sid, t: c.send("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": t}]})
        i = say(c, s, PLAIN); c.wait(lambda m: m.get("id") == i and "method" not in m, 60)
        i = say(c, s, TOOL); c.wait(lambda m: m.get("params", {}).get("update", {}).get("sessionUpdate") == "tool_call", 60)
        # As the hub would: from a process of its own.
        d = Acp(b, answer=c.answer)
        try:
            d.start(); r = d.call("session/fork", {"sessionId": s, "cwd": b, "mcpServers": []}); f = r.get("result", {}).get("sessionId"); out.append(f"fork from another process: {f and 'made' or r.get('error')}")
            if f:
                j = say(d, f, ASK); r = d.wait(lambda m: m.get("id") == j and "method" not in m, 80); text = "".join(m["params"]["update"]["content"].get("text", "") for _, m in d.seen if m.get("params", {}).get("sessionId") == f and m["params"].get("update", {}).get("sessionUpdate") == "agent_message_chunk"); out.append(f"copy ({b[-14:]}) said {text[-200:]!r}")
        finally: d.kill()
        r = c.wait(lambda m: m.get("id") == i and "method" not in m, 60); out.append(f"first: {r.get('result', r.get('error'))}"[:120]); return out
    finally: c.kill()
def safe(f):
    try: return f()
    except Exception as e: return [f"FAILED {type(e).__name__}: {e}"]
if __name__ == "__main__":
    with ThreadPoolExecutor(3) as pool:
        for f, r in zip((claude, codex, agy), pool.map(safe, (claude, codex, agy))): print(f"== {f.__name__}", *r, sep="\n   ")
