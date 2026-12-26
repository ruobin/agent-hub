"""C2: how a turn ends when we stop it, when the daemon dies, and when Claude dies. C3: when is a prompt on disk?"""
import os, signal, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from claude_client import *
from proctree import tree, table
from e4_memory import mb

def alive(ps):
    now = table(); return [v[3] for p, v in ps.items() if p in now and now[p][2] == v[2]]
def until(f, s=40):
    end = time.monotonic() + s
    while not f() and time.monotonic() < end: time.sleep(0.05)
    return bool(f())
def shape(session, mid):
    t = transcript(session) or []; i = next((n for n, l in enumerate(t) if l.get("uuid") == mid), None)
    if i is None: return "prompt absent"
    def one(l):
        m = l.get("message") or {}; c = m.get("content"); kinds = [b.get("type") for b in c] if isinstance(c, list) else [str(c)[:40]]
        return f"{l['type']}{kinds}{m.get('stop_reason') or ''}"
    return [one(l) for l in t[i:] if l["type"] in ("user", "assistant", "result", "system")]

def ending(how, n):
    c, out = Claude(folder(), mode="bypassPermissions"), []
    try:
        mid = c.send(f"Run exactly this shell command in the foreground with the Bash tool, once: touch started; sleep {n}; touch finished"); mark = c.cwd + "/started"
        started = until(lambda: os.path.exists(mark)); time.sleep(0.5); ps = tree(c.p.pid); kids = {p: v for p, v in ps.items() if p != c.p.pid}
        out.append(f"started {started}; children {[(v[3], 'own group' if v[1] == p else 'group of ' + ('claude' if v[1] == c.p.pid else 'other')) for p, v in kids.items()]}; memory {sum(mb(p) for p in ps):.0f} MB")
        t0 = time.monotonic()
        if how == "interrupt": c.control(subtype="interrupt"); r = c.result(20); out.append(f"result {r['subtype']} {r.get('terminal_reason')}")
        elif how == "stdin closed": c.p.stdin.close()
        elif how == "SIGTERM": os.killpg(c.p.pid, signal.SIGTERM)
        else: os.kill(c.p.pid, signal.SIGKILL)
        took = time.monotonic() - t0
        if how != "interrupt":
            try: c.p.wait(n + 12); out.append(f"exit {c.p.returncode} after {time.monotonic() - t0:.1f}s")
            except subprocess.TimeoutExpired: out.append(f"still open after {n + 12} s")
        else: out.append(f"took {took:.2f}s")
        time.sleep(0.5); out.append(f"command finished {os.path.exists(c.cwd + '/finished')}; still running {alive(kids)}")
        out.append(f"saved: {shape(c.session, mid)}")
        if how == "SIGKILL":
            for p in kids:
                try: os.kill(p, signal.SIGKILL)
                except ProcessLookupError: pass
            d = Claude(c.cwd, resume=c.session, mode="bypassPermissions")
            try:
                os.remove(mark); time.sleep(6); out.append(f"after resume, before any prompt: ran again {os.path.exists(mark)}, said {[m['type'] for m in d.seen]}, transcript {len(transcript(c.session))} lines")
                d.send("Reply with only: ok"); out.append(f"next turn {d.result()['result']!r}, command ran again {os.path.exists(mark)}")
            finally: d.kill()
    finally: c.kill()
    return out

def window(delay):
    """SIGKILL this long after the prompt is sent. Is it on disk, and did the command run?"""
    c = Claude(folder(), mode="bypassPermissions")
    try:
        c.control(subtype="initialize")
        mid = c.send("Run exactly this shell command: touch ran"); time.sleep(delay); os.kill(c.p.pid, signal.SIGKILL); c.p.wait(); time.sleep(1)
        t = transcript(c.session)
        return delay, any(l.get("uuid") == mid for l in t or []), os.path.exists(c.cwd + "/ran")
    finally: c.kill()

def safe(f, *a):
    try: return f(*a)
    except Exception as e: return [f"{type(e).__name__}: {e}"]
if __name__ == "__main__":
    with ThreadPoolExecutor(4) as pool:
        jobs = [(h, pool.submit(safe, ending, h, n)) for h, n in (("interrupt", 25), ("stdin closed", 8), ("SIGTERM", 25), ("SIGKILL", 25))]
        for h, j in jobs: print(h, *j.result(), sep="\n   ")
        print("killed after | saved | command ran")
        for r in pool.map(lambda d: safe(window, d), [d for d in (0, 0.02, 0.05, 0.1, 0.2, 0.4, 0.8, 1.2, 1.6, 2.2, 3) for _ in range(2)]): print("  ", *r)
