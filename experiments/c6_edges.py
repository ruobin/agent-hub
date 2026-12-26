"""C6: edge cases the adapter relies on."""
import json, os, signal, time
from concurrent.futures import ThreadPoolExecutor
from claude_client import *
from c2_endings import safe

def life(c): return [(m["state"], "ours" if m["command_uuid"] == c.mid else "other") for m in c.seen if m["type"] == "command_lifecycle"]
def early(delay):
    """Stop right after sending."""
    c = Claude(folder(), mode="bypassPermissions")
    try:
        c.control(subtype="initialize"); c.mid = c.send("Run exactly this shell command: sleep 5"); time.sleep(delay); t0 = time.monotonic()
        r = c.control(subtype="interrupt", cancel_queued=True)["response"]
        try: e = c.result(8); end = f"{e['subtype']} {e.get('terminal_reason')} after {time.monotonic() - t0:.2f}s"
        except Exception as x: end = f"no result: {type(x).__name__}"
        replay = any(m["type"] == "user" and m.get("uuid") == c.mid for m in c.seen)
        c.mid = c.send("Reply with only: ok"); n = c.result(); return [f"stop {delay}s after sending: {({k: len(v) for k, v in r.items() if isinstance(v, list)})}; {end}; echoed {replay}; next turn {n.get('result')!r} {life(c)}"]
    finally: c.kill()
def fields():
    c = Claude(folder(), mode="bypassPermissions")
    try:
        c.mid = c.send("Reply with only: ok"); r = c.result(); time.sleep(.3)
        while not c.inbox.empty(): c.seen.append(c.inbox.get()[1])
        out = [f"result keys {sorted(k for k in r if 'usage' not in k.lower())}", f"lifecycle {life(c)}; order {[m.get('subtype') or m['type'] for m in c.seen if m['type'] != 'stream_event']}"]
        os.kill(c.p.pid, signal.SIGTERM); t0 = time.monotonic(); c.p.wait(); t = transcript(c.session); a = [l for l in t if l["type"] == "assistant"]
        out.append(f"SIGTERM when idle: {time.monotonic() - t0:.2f}s, last answer saved {a[-1]['message']['content'][0].get('text')!r} {a[-1]['message']['stop_reason']}"); return out
    finally: c.kill()
def stub():
    """Killed before the prompt was saved: can the same session ID be used again?"""
    c = Claude(folder())
    try: c.control(subtype="initialize"); c.send("hi"); os.kill(c.p.pid, signal.SIGKILL); c.p.wait()
    finally: c.kill()
    t = transcript(c.session); out = [f"file after an early kill: {None if t is None else [l['type'] for l in t]}"]
    for k in ("session", "resume"):
        d = Claude(c.cwd, **{k: c.session})
        try: d.send("Reply with only: ok"); out.append(f"{k}: {d.result(20)['result']!r}")
        except Exception as e: out.append(f"{k}: {type(e).__name__} {str(e)[:160]}")
        finally: d.kill()
        if k == "session":
            d = Claude(c.cwd, session=c.session)
            try: d.send("Reply with only: ok"); out.append(f"session ID that is in use: {d.result(20)['result']!r}")
            except Exception as e: out.append(f"session ID that is in use: {type(e).__name__} {str(e)[:160]}")
            finally: d.kill()
    return out
def cancel():
    c = Claude(folder())
    try:
        c.send("Run exactly this shell command: touch x"); a = c.wait(ask, allow=None); n = len(c.seen); c.control(subtype="interrupt"); c.result()
        return [f"stop with an approval open: {[(m['type'], m.get('request_id') == a['request_id']) for m in c.seen[n:] if 'cancel' in m['type']]}, saved result {[b.get('content') for l in transcript(c.session) if l['type'] == 'user' and isinstance(l['message']['content'], list) for b in l['message']['content'] if b['type'] == 'tool_result']}, suggestions {json.dumps(a['request'].get('permission_suggestions'))}"]
    finally: c.kill()
def session_allow():
    c = Claude(folder())
    try:
        c.send("Run exactly these two shell commands in two separate Bash calls, one after the other: touch p1 ; then: touch p2"); a = c.wait(ask, allow=None); s = [{**x, "destination": "session"} for x in a["request"].get("permission_suggestions") or []]
        c.write({"type": "control_response", "response": {"subtype": "success", "request_id": a["request_id"], "response": {"behavior": "allow", "updatedInput": a["request"]["input"], "updatedPermissions": s}}}); c.result(allow=False)
        return [f"allow for the session: asked {sum(map(bool, map(ask, c.seen)))}x, made {sorted(os.listdir(c.cwd))}"]
    finally: c.kill()
def mcp_ask():
    c = Claude(folder(), extra=["--settings", json.dumps({"permissions": {"ask": ["Bash", "Edit", "Write", "NotebookEdit", "mcp__*"]}})])
    try:
        r = c.control(subtype="list_permission_rules")["response"]["state"]["rules"]; c.send("Run exactly this shell command: ls"); c.result(allow=False)
        return [f"strict rules loaded: {[json.dumps(x)[:110] for x in r]}; ls asked {any(map(ask, c.seen))}"]
    finally: c.kill()
def background():
    c = Claude(folder(), mode="bypassPermissions", env={"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1", "CLAUDE_CODE_DISABLE_CRON": "1"}, extra=["--disallowedTools", "AskUserQuestion"])
    try:
        c.send("Reply with only: ok"); c.result(); i = next(m for m in c.seen if m.get("subtype") == "init"); return [f"tools with background work off: {[t for t in i['tools'] if not t.startswith('mcp__')]}"]
    finally: c.kill()
if __name__ == "__main__":
    jobs = [(early, 0), (early, .05), (early, .3), (fields,), (stub,), (cancel,), (session_allow,), (mcp_ask,), (background,)]
    with ThreadPoolExecutor(4) as pool:
        for j, r in zip(jobs, pool.map(lambda j: safe(*j), jobs)): print(*r, sep="\n   ")
