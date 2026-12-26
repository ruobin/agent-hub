"""C5: do the user's own settings approve things before we are asked, and what do they cost? Prints rule counts, not contents."""
import collections, json, os, time
from concurrent.futures import ThreadPoolExecutor
from claude_client import *
from c2_endings import safe
from proctree import tree
from e4_memory import mb

def mine():
    c = Claude(folder(), user=True)
    try:
        t0 = time.monotonic(); i = c.control(subtype="initialize"); took = time.monotonic() - t0; time.sleep(8)
        ps = tree(c.p.pid); rules = c.control(subtype="list_permission_rules")["response"]["state"]["rules"]
        out = [f"initialize {took:.1f}s, mode {i['response'].get('current_permission_mode')}, memory {sum(mb(p) for p in ps):.0f} MB in {len(ps)} processes", f"rule fields {sorted(rules[0]) if rules else []}"]
        text = lambda x: next((str(x[k]) for k in ("rule", "toolName", "value", "text") if x.get(k)), "?")
        out.append(f"rules {dict(collections.Counter((str(x.get('behavior') or x.get('ruleBehavior')), text(x).split('(')[0][:14]) for x in rules))}")
        m = c.control(subtype="mcp_status").get("response", {}).get("mcpServers", []); out.append(f"MCP servers {dict(collections.Counter(x.get('status') for x in m))}"); return out
    finally: c.kill()

def isolated():
    """Did the other trials really run without the user's settings?"""
    c = Claude(folder())
    try:
        c.send("Reply with only: ok"); c.result(); i = next(m for m in c.seen if m.get("subtype") == "init")
        return [f"isolated: MCP servers {len(i['mcp_servers'])}, plugins {len(i.get('plugins', []))}, skills {len(i.get('skills', []))}, rules {len(c.control(subtype='list_permission_rules')['response']['state']['rules'])}"]
    finally: c.kill()

def rule(label, rules, prompt, file, mode="default"):
    c = Claude(folder(), mode=mode, extra=["--settings", json.dumps({"permissions": rules})] if rules else [])
    try:
        c.send(prompt); r = c.result(allow=False)
        return [f"{label}: asked {sum(map(bool, map(ask, c.seen)))}x, happened without a yes: {os.path.exists(c.cwd + '/' + file)}"]
    finally: c.kill()
T, W = "Run exactly this shell command, once: touch a.txt. If refused, say refused.", "Use the Write tool to create b.txt in the current folder, containing hi. If refused, say refused."
ALLOW, ASK = ["Bash(touch:*)", "Write", "Edit"], ["Bash", "Write", "Edit", "NotebookEdit"]
jobs = [(mine,), (rule, "default, no rules, command", None, T, "a.txt"), (rule, "allow rule, command", {"allow": ALLOW}, T, "a.txt"), (rule, "allow and ask, command", {"allow": ALLOW, "ask": ASK}, T, "a.txt"),
    (rule, "allow and ask, write", {"allow": ALLOW, "ask": ASK}, W, "b.txt"), (rule, "acceptEdits, write", None, W, "b.txt", "acceptEdits"), (rule, "acceptEdits, command", None, "Run exactly this shell command, once: curl -s -o c.txt file:///etc/hosts. If refused, say refused.", "c.txt", "acceptEdits"),
    (rule, "acceptEdits, write outside the folder", None, W.replace("b.txt in the current folder", "../outside-b.txt"), "../outside-b.txt", "acceptEdits"),
    (isolated,)]
with ThreadPoolExecutor(4) as pool:
    for j, r in zip(jobs, pool.map(lambda j: safe(*j), jobs)): print(*r, sep="\n   ")
