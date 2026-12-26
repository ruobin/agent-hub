"""C4: item IDs live and saved, dying with an approval open, and stopping background commands."""
import os, signal, subprocess, time
from concurrent.futures import ThreadPoolExecutor
from claude_client import *
from c2_endings import alive, shape, safe
from proctree import tree
from e4_memory import mb

def blocks(ms): return [(m["message"]["id"], b["type"], b.get("id"), (b.get("text") or "")[:20]) for m in ms if m["type"] == "assistant" for b in m["message"]["content"]]
def ids():
    c = Claude(folder(), mode="bypassPermissions")
    try:
        c.send("First say 'starting'. Then run exactly this shell command: echo hi. Then say 'finished'."); c.result(); c.close()
        live, saved = blocks(c.seen), blocks(transcript(c.session)); us = [m["uuid"] for m in c.seen if m["type"] == "assistant"]
        return [f"same blocks and IDs: {live == saved} ({len(live)} live, {len(saved)} saved)", f"same line IDs: {us == [l['uuid'] for l in transcript(c.session) if l['type'] == 'assistant']}"]
    finally: c.kill()
def approval(how):
    c = Claude(folder())
    try:
        mid = c.send("Run exactly this shell command: touch made"); c.wait(ask, allow=None); t0 = time.monotonic()
        c.p.stdin.close() if how == "stdin closed" else os.kill(c.p.pid, signal.SIGKILL)
        try: c.p.wait(15); e = f"exit {c.p.returncode} after {time.monotonic() - t0:.1f}s"
        except subprocess.TimeoutExpired: e = "still open after 15 s"
        out = [e + f"; command ran {os.path.exists(c.cwd + '/made')}", f"saved: {shape(c.session, mid)}"]
        c.kill(); d = Claude(c.cwd, resume=c.session)
        try: d.send("Reply with only: ok"); out.append(f"resumed: {d.result(allow=False)['result'][:40]!r}, asked again {any(ask(m) for m in d.seen)}, command ran {os.path.exists(c.cwd + '/made')}")
        finally: d.kill()
        return out
    finally: c.kill()
def background(how):
    c = Claude(folder(), mode="bypassPermissions")
    try:
        c.send("Use the Bash tool with run_in_background true to run exactly: sleep 40. Then say started, and do not wait for it."); c.result(); time.sleep(1)
        ps = {p: v for p, v in tree(c.p.pid).items() if p != c.p.pid}; tasks = [m for m in c.seen if m.get("subtype") == "task_started"]
        out = [f"running {alive(ps)}; task_started told us {[{k: m.get(k) for k in ('task_id', 'task_type')} for m in tasks]}"]
        if how == "stop_task":
            for m in tasks: out.append(f"stop_task {c.control(subtype='stop_task', task_id=m['task_id'])['subtype']}")
        elif how == "interrupt": c.control(subtype="interrupt")
        else: os.killpg(c.p.pid, signal.SIGTERM)
        time.sleep(1.5); out.append(f"after {how}: left {alive(ps)}, claude open {c.p.poll() is None}"); return out
    finally: c.kill(); [os.kill(p, 9) for p in locals().get("ps", {}) if alive({p: ps[p]})]
def memory():
    c = Claude(folder())
    try:
        c.control(subtype="initialize"); time.sleep(2); a = mb(c.p.pid)
        for i in range(3): c.send(f"Write a 150 word story number {i}."); c.result()
        time.sleep(5); return [f"idle at start {a:.0f} MB, after 3 turns {sum(mb(p) for p in tree(c.p.pid)):.0f} MB in {len(tree(c.p.pid))} process(es)"]
    finally: c.kill()
if __name__ == "__main__":
    jobs = [(ids,), (approval, "stdin closed"), (approval, "SIGKILL"), (background, "SIGTERM"), (background, "interrupt"), (background, "stop_task"), (memory,)]
    with ThreadPoolExecutor(4) as pool:
        for j, r in zip(jobs, pool.map(lambda j: safe(*j), jobs)): print(j[0].__name__, *j[1:], *r, sep="\n   ")
