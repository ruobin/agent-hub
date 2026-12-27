"""D1: can each thread have an MCP server of its own, may its calls take minutes, and what needs approval?"""
import json, os, signal, sys, tempfile, time
LOG = os.environ.get("D1_LOG")
if len(sys.argv) > 1 and sys.argv[1] == "serve":  # the stub server: serve <name> <log>
    name, log = sys.argv[2:4]; note = lambda **k: open(log, "a").write(json.dumps({"server": name, "pid": os.getpid(), "at": time.time(), **k}) + "\n")
    note(start=True)
    for line in sys.stdin:
        m = json.loads(line); r = None
        if m["method"] == "initialize": r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "stub", "version": "0"}}; note(client=m["params"].get("clientInfo"), version=m["params"]["protocolVersion"])
        elif m["method"] == "tools/list": r = {"tools": [{"name": "who_am_i", "description": "Returns your thread's name", "inputSchema": {"type": "object", "properties": {}}}, {"name": "slow_job", "description": "Does a slow job and returns its code", "inputSchema": {"type": "object", "properties": {"seconds": {"type": "number"}}, "required": ["seconds"]}}]}
        elif m["method"] == "tools/call":
            p = m["params"]; note(call=p["name"], meta=p.get("_meta")); time.sleep(p["arguments"].get("seconds", 0)); r = {"content": [{"type": "text", "text": name if p["name"] == "who_am_i" else f"code-{name}-77"}]}; note(done=p["name"])
        elif "id" not in m: note(notice=m["method"])
        if "id" in m: print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r or {}}), flush=True)
    note(eof=True); sys.exit()

from concurrent.futures import ThreadPoolExecutor
from claude_client import Claude, ask, folder
from codex_client import Codex
SLOW = float(sys.argv[1]) if len(sys.argv) > 1 else 75
WHICH = sys.argv[2:] or ["codex", "claude"]
log = tempfile.mkdtemp() + "/log"
def server(name): return {"command": sys.executable, "args": [os.path.abspath(__file__), "serve", name, log]}
def calls(name): return [json.loads(l) for l in open(log) if json.loads(l)["server"] == name]
PROMPT = f"Call the tool who_am_i, then the tool slow_job with seconds={SLOW:g}. Then reply with both results and nothing else."

def codex():
    c, out, asked = Codex(), [], []
    try:
        ids = {}
        for n in ("cx1", "cx2"):
            r = c.call("thread/start", {"cwd": folder(), "model": "gpt-6-luna", "sandbox": "workspace-write", "approvalPolicy": "on-request",
                "config": {"mcp_servers": {"agent-hub": {**server(n), "tool_timeout_sec": 3600, **({"default_tools_approval_mode": "approve"} if n == "cx2" else {})}}}})
            ids[n] = r["result"]["thread"]["id"]
        for n, t in ids.items(): c.send("turn/start", {"threadId": t, "effort": "low", "input": [{"type": "text", "text": PROMPT}]})
        left, t0 = set(ids.values()), time.monotonic()
        while left:
            m = c.inbox.get(timeout=SLOW + 60); c.seen.append(m)
            if "id" in m and "method" in m:
                asked.append((next((n for n, t in ids.items() if t == m["params"].get("threadId")), "?"), m["method"], str(m["params"])[:260]))
                c.write({"id": m["id"], "result": {"action": "accept", "content": {}} if "elicitation" in m["method"] else {"decision": "accept"}})
            if m.get("method") == "turn/completed": left.discard(m["params"]["threadId"]); out.append(f"turn over after {time.monotonic() - t0:.0f}s")
        for n, t in ids.items():
            items = [m["params"]["item"] for m in c.seen if m.get("method") == "item/completed" and m["params"]["threadId"] == t]
            out.append(f"{n}: {[(i['type'], i.get('tool'), i.get('status'), (i.get('text') or str(i.get('error') or ''))[:70]) for i in items if i['type'] in ('mcpToolCall', 'agentMessage')]}")
        out.append(f"asked: {asked or 'nothing'}")
        r = c.call("thread/unsubscribe", {"threadId": ids["cx1"]}); took = until(lambda: not alive(calls("cx1")[0]["pid"])); a, b = calls("cx1"), calls("cx2")
        out.append(f"after unloading cx1: its server ended after {took and round(took, 1)} s, cx2's ended {any('eof' in x for x in b) or not alive(b[0]['pid'])}; servers started {sum('start' in x for x in a)} and {sum('start' in x for x in b)}")
    finally: c.kill()
    return out
def until(f, s=40):
    t0 = time.monotonic()
    while not f() and time.monotonic() - t0 < s: time.sleep(0.1)
    return time.monotonic() - t0 if f() else None
def alive(pid):
    try: os.kill(pid, 0); return True
    except ProcessLookupError: return False
def claude(mode="acceptEdits", extra=()):
    n = "cl-" + mode; c, out = Claude(folder(), mode=mode, extra=["--mcp-config", json.dumps({"mcpServers": {"agent-hub": {**server(n), "timeout": 3600000}}}), *extra], env={"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1"}), []
    try:
        t0 = time.monotonic(); c.send(PROMPT); r = c.result(SLOW + 60)
        out.append(f"{r['subtype']} after {time.monotonic() - t0:.0f}s: {r.get('result')!r}; asked {[m['request']['tool_name'] for m in c.seen if ask(m)]}; tools {[b['name'] for m in c.seen if m['type'] == 'assistant' for b in m['message']['content'] if b['type'] == 'tool_use']}; {calls(n)[1]}")
        # Stopping during a call
        c.send("Call the tool slow_job with seconds=30."); until(lambda: sum(x.get("call") == "slow_job" for x in calls(n)) == 2); t0 = time.monotonic(); c.control(subtype="interrupt"); r = c.result(20); time.sleep(1)
        out.append(f"stop during a call: {r.get('terminal_reason')} after {time.monotonic() - t0 - 1:.1f}s; the server was told {[x.get('notice') for x in calls(n) if x.get('notice')]}")
    finally: c.kill()
    return out
def safe(f):
    try: return f()
    except Exception as e: return [f"{type(e).__name__}: {e}"]
if __name__ == "__main__":
    with ThreadPoolExecutor(2) as pool:
        for n, r in zip(WHICH, pool.map(safe, [globals()[n] for n in WHICH])): print(n, *r, sep="\n   ")
