"""G1: what becomes of a message sent while the agent works on another? And can a busy session be forked?"""
import sys, tempfile, time, uuid
from concurrent.futures import ThreadPoolExecutor

TOOL = "Run exactly this shell command: sleep 6. When it is done, run exactly: echo two. Then say 'finished'."
TEXT = "Without any tools, write a story of 250 words about a lighthouse."
LATE = "One more thing: end your final answer with the word PINEAPPLE."
NEXT = "Remember nothing special. What was my first message? Quote its first five words only."

def claude(case):
    from claude_client import Claude, folder, transcript
    c = Claude(folder(), mode="bypassPermissions", env={"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1"}); out = []; t0 = time.monotonic()
    def line(m):
        t, at = m["type"], round(c.at - t0, 1)
        if t == "user": out.append(f"{at} {'REPLAY ' + names.get(m.get('uuid'), '?') if m.get('isReplay') else 'tool result'}")
        elif t == "assistant": out.extend(f"{at} {b['type']}: {str(b.get('text') or b.get('input') or '')[-70:]!r}" for b in m["message"]["content"])
        elif t == "result": out.append(f"{at} RESULT {m['subtype']} {m.get('terminal_reason')} {m['result'][-40:]!r}" if "result" in m else f"{at} RESULT {m['subtype']} {m.get('terminal_reason')}")
        elif t == "system" and m["subtype"] not in ("init", "status", "thinking_tokens"): out.append(f"{at} system {m['subtype']}")
    see = lambda f: (lambda m: (line(m), f(m))[1])
    names = {}
    try:
        names[c.send(TEXT if case == "text" else TOOL)] = "first"
        c.wait(see(lambda m: m["type"] == "stream_event" and m["event"].get("delta", {}).get("type") == "text_delta") if case == "text" else see(lambda m: m["type"] == "assistant" and any(b["type"] == "tool_use" for b in m["message"]["content"])))
        time.sleep(1); late = c.send(LATE); names[late] = "late"; out.append(f"{time.monotonic()-t0:.1f} -- late sent")
        if case == "fork":
            new = str(uuid.uuid4()); d = Claude(c.cwd, resume=c.session, extra=["--fork-session", "--session-id", new])
            try: d.send(NEXT); r = d.result(); out.append(f"fork while busy: session {r['session_id'] == new and 'as asked'}: {r['result'][:80]!r}")
            finally: d.kill()
        if case == "stop":
            time.sleep(1); rid = "i"; c.write({"type": "control_request", "request_id": rid, "request": {"subtype": "interrupt", "cancel_queued": True}})
            m = c.wait(see(lambda m: m["type"] == "control_response")); out.append(f"stop: {m['response'].get('response')}, late is {late[:8]}")
        end = time.monotonic() + 45
        n = 0
        while time.monotonic() < end:
            try: c.wait(see(lambda m: m["type"] == "result"), 45 if not n else 6); n += 1
            except Exception as e: break
        out.append(f"{n} results; saved lines: " + str([(l["type"], l.get("operation") or (l.get("attachment") or {}).get("type") or "", "first" if names.get(l.get("uuid")) == "first" else "LATE" if late in str(l) else "") for l in transcript(c.session) if l["type"] in ("user", "queue-operation", "attachment")]))
        return out
    finally: c.kill()

def codex(case):
    from codex_client import Codex
    c = Codex(); out = []; t0 = time.monotonic()
    def line(m):
        k, p = m.get("method", ""), m.get("params", {}); at = round(time.monotonic() - t0, 1)
        if k in ("item/completed", "item/started") and p["item"]["type"] != "reasoning": out.append(f"{at} {k} {p['item']['type']} {str(p['item'].get('clientId') or p['item'].get('text') or p['item'].get('command') or '')[-60:]!r}")
        elif k in ("turn/started", "turn/completed"): out.append(f"{at} {k} {p['turn']['id'][-6:]} {p['turn']['status']}")
        elif "id" in m and not k: out.append(f"{at} reply {m['id']} {str(m.get('error') or m['result'])[:150]}")
    see = lambda f: (lambda m: (line(m), f(m))[1])
    try:
        cwd = tempfile.mkdtemp(); tid = c.start_thread(cwd, "gpt-6-luna", "workspace-write")
        r = c.call("turn/start", {"threadId": tid, "clientUserMessageId": "first", "effort": "low", "input": [{"type": "text", "text": TEXT if case == "text" else TOOL}]}); turn = r["result"]["turn"]["id"]
        c.wait(see(lambda m: m.get("method") == "item/agentMessage/delta") if case == "text" else see(lambda m: m.get("method") == "item/started" and m["params"]["item"]["type"] == "commandExecution"))
        time.sleep(.5); c.send("turn/steer", {"threadId": tid, "expectedTurnId": turn, "clientUserMessageId": "LATE", "input": [{"type": "text", "text": LATE}]}); out.append(f"{time.monotonic()-t0:.1f} -- late sent")
        if case == "fork":
            r = c.call("thread/fork", {"threadId": tid, "cwd": cwd}); out.append("fork: " + str(r.get("error") or {"id": r["result"]["thread"]["id"], "turns": [(t["status"], len(t["items"])) for t in r["result"]["thread"]["turns"]]}))
            if "result" in r:
                f = r["result"]["thread"]["id"]; c.call("turn/start", {"threadId": f, "effort": "low", "input": [{"type": "text", "text": NEXT}]})
                c.wait(lambda m: (line(m) if m.get("params", {}).get("threadId") == f else None, m.get("method") == "turn/completed" and m["params"]["threadId"] == f)[1], 60)
        if case == "stop": time.sleep(1); c.send("turn/interrupt", {"threadId": tid, "turnId": turn})
        if not any(m.get("method") == "turn/completed" and m["params"]["threadId"] == tid for m in c.seen): c.wait(see(lambda m: m.get("method") == "turn/completed" and m["params"]["threadId"] == tid), 60)
        c.send("turn/steer", {"threadId": tid, "expectedTurnId": turn, "clientUserMessageId": "too late", "input": [{"type": "text", "text": LATE}]}); 
        try: c.wait(see(lambda m: False), 3)
        except Exception: pass
        r = c.call("thread/read", {"threadId": tid, "includeTurns": True}); out.append("saved: " + str([(t["status"], [i["type"] + ":" + str(i.get("clientId")) for i in t["items"]]) for t in r["result"]["thread"]["turns"]]))
        return out
    finally: c.kill()

def agy(case):
    from acp_client import Acp
    cwd = tempfile.mkdtemp(); c = Acp(cwd, answer=lambda p: next(o["optionId"] for o in p["options"] if o["kind"].startswith("allow"))); out = []
    def line(m):
        at = round(time.monotonic() - c.t0, 1); u = m.get("params", {}).get("update", {}); k = u.get("sessionUpdate")
        if k in ("agent_message_chunk", "user_message_chunk"):
            if out and out[-1].split(" ")[1:2] == [k]: out[-1] += u["content"].get("text", "").replace("\n", " ")
            else: out.append(f"{at} {k} {u['content'].get('text')}")
        elif k in ("tool_call", "tool_call_update"): out.append(f"{at} {k} {u.get('title')} {u.get('status')}")
        elif "id" in m and "method" not in m: out.append(f"{at} REPLY {m['id']} {str(m.get('error') or m['result'])[:200]}")
    see = lambda f: (lambda m: (line(m), f(m))[1])
    try:
        i = c.start(); out.append("can: " + str(i["result"]["agentCapabilities"])[:500]); sid = c.new(cwd)["result"]["sessionId"]
        c.call("session/set_mode", {"sessionId": sid, "modeId": "accept-edits"})
        say = lambda t: c.send("session/prompt", {"sessionId": sid, "messageId": str(uuid.uuid4()), "prompt": [{"type": "text", "text": t}]})
        a = say(TEXT if case == "text" else TOOL)
        c.wait(see(lambda m: m.get("params", {}).get("update", {}).get("sessionUpdate") == ("agent_message_chunk" if case == "text" else "tool_call")), 60)
        time.sleep(1); b = say(LATE); out.append(f"{time.monotonic()-c.t0:.1f} -- late sent as {b}, first was {a}")
        if case == "fork": f = c.call("session/fork", {"sessionId": sid, "cwd": cwd, "mcpServers": []}); out.append("fork: " + str(f.get("error") or f.get("result"))[:300])
        if case == "stop": time.sleep(1); c.write({"method": "session/cancel", "params": {"sessionId": sid}})
        done = set()
        try:
            while len(done) < 2: done.add(c.wait(see(lambda m: m.get("id") in (a, b) and "method" not in m), 45)["id"])
        except Exception as e: out.append(f"no more ({type(e).__name__}), answered {done}")
        return [o[:330] + (" … " + o[-60:] if len(o) > 390 else "") for o in out]
    finally: c.kill()

if __name__ == "__main__":
    # Arguments such as "claude" or "agy:text" pick some.
    jobs = [(f, k) for f in (claude, codex, agy) for k in ("tool", "text", "stop", "fork") if not sys.argv[1:] or {f.__name__, f"{f.__name__}:{k}"} & set(sys.argv[1:])]
    def safe(j):
        try: return j[0](j[1])
        except Exception as e: return [f"FAILED {type(e).__name__}: {e}"]
    with ThreadPoolExecutor(6) as pool:
        for j, r in zip(jobs, pool.map(safe, jobs)): print(f"== {j[0].__name__} {j[1]}", *r, sep="\n   ")
