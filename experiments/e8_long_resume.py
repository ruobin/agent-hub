"""E8: how long does real Codex take to resume a long thread, and what does it cost?

Copies the largest saved threads into a temporary CODEX_HOME without a login, so the originals are never
opened by Codex and no model is called. Prints sizes and times only, never content.
"""
import glob, json, os, re, shutil, sys, tempfile, time
import codex_client
from codex_client import Codex
from e4_memory import mb
from proctree import tree

real = os.path.expanduser("~/.codex/sessions")
files = sorted((f for f in glob.glob(real + "/**/*.jsonl*", recursive=True)), key=os.path.getsize, reverse=True)
picks = [files[len(files) // 2]] + [f for f in files if f.endswith(".zst")][:5][::-1]  # smallest first
home = tempfile.mkdtemp(prefix="codex-home-"); os.environ["CODEX_HOME"] = home
LIMIT = 2500  # MB; the Mac is short on memory
try:
    for f in picks:
        to = home + "/sessions/" + os.path.relpath(f, real); os.makedirs(os.path.dirname(to), exist_ok=True); shutil.copy(f, to)
    for f in picks:
        tid = re.search(r"([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl(?:\.zst)?$", f)[1]
        for name, method, extra in (("resume", "thread/resume", {}), ("resume, no turns", "thread/resume", {"excludeTurns": True}), ("read history", "thread/read", {"includeTurns": True})):
            c = Codex()
            try:
                m0, t0 = sum(mb(p) for p in tree(c.p.pid)), time.monotonic()
                r = c.call(method, {"threadId": tid, **extra, **({"cwd": home} if "resume" in method else {})}, 120)
                took = time.monotonic() - t0; size = len(json.dumps(r)) / 1e6; time.sleep(1); now = sum(mb(p) for p in tree(c.p.pid))
                print(f"{os.path.getsize(f) / 1e6:6.1f} MB  {name:17} {took:6.2f}s  answer {size:6.2f} MB  Codex {m0:.0f} -> {now:.0f} MB  {r.get('error', {}).get('message', '')[:120]}", flush=True)
                if now > LIMIT: sys.exit("stopped: too much memory")
            finally: c.kill()
finally: shutil.rmtree(home)
