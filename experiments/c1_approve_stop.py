"""C1: approvals, our message IDs, stopping, and resuming, with real Claude."""
import collections, os, subprocess, time
from concurrent.futures import ThreadPoolExecutor
from claude_client import *

def running(tag): return subprocess.run(["pgrep", "-f", tag], capture_output=True).returncode == 0

def approvals():
    c, out = Claude(folder()), []
    try:
        t0 = time.monotonic(); init = c.control(subtype="initialize"); out.append(f"initialize {init['subtype']} {time.monotonic() - t0:.1f}s keys {sorted(init.get('response', {}))}")
        mid = c.send("Run exactly this shell command: touch yes.txt. Then say done.")
        a = c.wait(ask, allow=None); out.append(f"asked {a['request']['tool_name']} {a['request']['input']} other keys {sorted(set(a['request']) - {'input', 'tool_name', 'subtype'})}; made before answer: {os.path.exists(c.cwd + '/yes.txt')}")
        c.answer(a, True); r = c.result(); out.append(f"allowed -> {r['subtype']} made {os.path.exists(c.cwd + '/yes.txt')} cost ${r['total_cost_usd']:.4f}")
        c.send("Run exactly this shell command: touch no.txt. If refused, just say refused."); r = c.result(allow=False)
        out.append(f"denied -> {r['subtype']} made {os.path.exists(c.cwd + '/no.txt')} says {r.get('result', '')[:60]!r}")
        out.append("message types: " + str(dict(collections.Counter((m["type"], m.get("subtype") or m.get("event", {}).get("type")) for m in c.seen))))
        out.append(f"our ID echoed {any(m['type'] == 'user' and m.get('uuid') == mid for m in c.seen)}, in saved transcript {any(l.get('uuid') == mid for l in transcript(c.session) or [])}")
        c.close(); s = c.session; d = Claude(c.cwd, resume=s)
        try:
            t0 = time.monotonic(); d.send("Which file name did I ask for first? Reply with only the name."); r = d.result(); out.append(f"resumed in a new process: {r['result']!r} in {time.monotonic() - t0:.1f}s, same session {r['session_id'] == s}")
        finally: d.kill()
    finally: c.kill()
    return out

def stop():
    c, out, tag = Claude(folder(), mode="bypassPermissions"), [], "sleep 97"
    try:
        c.send(f"Run exactly this shell command in the foreground: {tag}")
        c.wait(lambda m: m["type"] == "assistant" and any(b["type"] == "tool_use" for b in m["message"]["content"])); time.sleep(1.5)
        before, t0 = running(tag), time.monotonic(); r = c.control(subtype="interrupt"); t1 = time.monotonic()
        e = c.result(20); out.append(f"command running {before}; interrupt {r['subtype']} {r.get('response')} {t1 - t0:.2f}s; result {e['subtype']} is_error={e['is_error']} reason={e.get('terminal_reason')} {time.monotonic() - t0:.2f}s; command left {running(tag)}")
        time.sleep(1); out.append(f"1 s later command left {running(tag)}")
        c.send("Reply with only: still here"); out.append(f"next turn in the same process: {c.result()['result']!r}")
        c.wait
    finally: c.kill()
    return out

def background():
    """A command left running on purpose, after its turn."""
    c, out, tag = Claude(folder(), mode="bypassPermissions"), [], "sleep 96"
    try:
        c.send(f"Use the Bash tool with run_in_background true to run exactly: {tag}. Then say started, and do not wait for it."); c.result()
        time.sleep(1); out.append(f"after the turn it runs: {running(tag)}")
        c.p.stdin.close()
        try: t0 = time.monotonic(); c.p.wait(20); out.append(f"stdin closed: exit {c.p.returncode} in {time.monotonic() - t0:.1f}s, command left {running(tag)}")
        except subprocess.TimeoutExpired: out.append(f"stdin closed: still open after 20 s, command left {running(tag)}")
    finally: c.kill(); subprocess.run(["pkill", "-f", tag])
    return out

def safe(f):
    try: return f()
    except Exception as e: return [f"{type(e).__name__}: {e}"]
fs = (approvals, stop, background)
with ThreadPoolExecutor(3) as pool:
    for f, r in zip(fs, pool.map(safe, fs)): print(f.__name__, *r, sep="\n   ")
