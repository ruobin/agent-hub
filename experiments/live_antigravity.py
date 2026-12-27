"""The hub with real Antigravity and the user's own settings. Works in target/live. Build first: cargo build --release"""
import os, sqlite3, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from live_claude import HUB, Hub
from e4_memory import mb
from proctree import tree
live = os.path.dirname(os.path.dirname(HUB)) + "/live"; os.makedirs(live, exist_ok=True); tempfile.tempdir = live
SETTINGS = os.path.expanduser("~/.gemini/antigravity-cli/settings.json"); LOW = ["--provider", "antigravity", "--model", "gemini-4-neon-low"]
def settings(): return open(SETTINGS).read()
def new(h, *a): return h.run("new", "--cwd", h.work, *LOW, *a)
def trial(f, idle="300"):
    def run():
        h = Hub(idle)
        try: return list(f(h))
        except Exception as e: return [(False, f"{f.__name__}: {type(e).__name__} {e} {open(h.home + '/log').read()[-400:]}")]
        finally: h.close()
    return run
def read_only(h):
    # The user's own rules always allow `sleep`.
    before = settings(); t = new(h, "--read-only"); h.run("send", t, "Run exactly this shell command: sleep 1. If refused, say refused.", "--detach"); d = h.answer("--deny"); h.over()
    yield d == "sleep 1" and h.sql("SELECT status FROM item WHERE kind = 'command'") == [("declined",)], f"read-only asks although the user's rules allow it, and no means no: {d!r}, {h.last()}"
    h.run("send", t, "Use your file writing tool to create a.txt in the current folder, containing hi.", "--detach"); d = h.answer(); h.over()
    yield d and h.has("a.txt") and h.last()[0] == "completed" and settings() == before, f"yes means yes: {d!r}"
def everyday(h):
    t = new(h); out = h.run("send", t, "First say 'starting'. Then use your file writing tool to create b.txt in the current folder containing hi. Then run exactly: cat nope. Then say 'finished'.")
    q = "SELECT native_id, kind, status, title, text, exit_code FROM item ORDER BY seq"; live_ = h.sql(q); short = [(i[1], i[2], i[5]) for i in live_ if i[1] != "reasoning"]
    yield h.last()[0] == "completed" and h.has("b.txt") and ("command", "failed", 1) in short and ("file_change", "completed", None) in short and "finished" in live_[-1][4], f"items {short}"
    yield "cat nope" in out and "exit code 1" in out, f"the terminal shows it: {out[-70:]!r}"
    yield True, f"memory: {sorted((v[3], round(mb(p))) for p, v in tree(h.d.pid).items())}"
    h.d.kill(); h.d.wait(); db = sqlite3.connect(h.home + "/hub.sqlite"); db.execute("UPDATE turn SET status = 'running'"); db.execute("DELETE FROM item"); db.commit(); db.close()
    h.start(); h.over(); saved = h.sql(q); yield saved == live_ and h.last()[0] == "interrupted", f"its history gives the same {len(live_)} items: {[(a, b) for a, b in zip(live_, saved) if a != b][:2]}"
    r = h.run("send", t, "Which file did you create? Reply with only its name."); yield "b.txt" in r, f"remembers after a crash: {r[-40:]!r}"
def stopping(h):
    t = new(h, "--full-access"); h.run("send", t, "Run exactly this shell command in the foreground: touch on; sleep 83", "--detach"); h.until(lambda: h.has("on")); time.sleep(1); t0 = time.monotonic(); h.run("stop", t); took = time.monotonic() - t0
    left = subprocess.run(["pgrep", "-f", "sleep 83"], capture_output=True, text=True).stdout.split(); item = h.sql("SELECT status FROM item WHERE kind = 'command'"); yield h.has("on") and not left and item == [("interrupted",)] and h.last()[0] == "interrupted", f"stop took {took:.2f}s, {item}, left {left}"
    h.run("send", t, "Run exactly: sleep 82", "--detach"); t0 = time.monotonic(); h.run("stop", t); yield h.last()[0] == "interrupted", f"stop right after sending: {h.last()}, {time.monotonic() - t0:.2f}s"
    r = h.run("send", t, "Reply with only: still here"); yield "still here" in r, f"the next prompt works: {r[-40:]!r}"
def idle(h):
    t = new(h); h.run("send", t, "Remember the word pelican. Reply with only: ok"); yield h.until(lambda: len(tree(h.d.pid)) == 1, 20), "an idle thread closes"
    t0 = time.monotonic(); r = h.run("send", t, "Which word? Reply with only the word."); yield "pelican" in r.lower(), f"and comes back in {time.monotonic() - t0:.1f}s: {r[-30:]!r}"
def wrong_model(h):
    t = h.run("new", "--cwd", h.work, "--provider", "antigravity", "--model", "nonsense"); h.run("send", t, "hi"); yield h.last()[0] == "failed" and "agy models" in h.last()[1], f"a wrong model: {h.last()}"
    t = h.run("new", "--cwd", h.work, "--provider", "antigravity", "--model", "gemini-4-neon", "--effort", "low"); r = h.run("send", t, "Reply with only: ok"); yield h.last()[0] == "completed", f"model and effort apart: {h.last()}"
def delegates(h):
    subprocess.run(["git", "init", "-q", h.work]); open(h.work + "/price.py", "w").write("def total(price, count):\n    return price + count\n"); t = new(h, "--delegate")
    r = h.run("send", t, "Use delegate_task to ask codex (model gpt-6-luna, read_only) whether total() in price.py is right. Wait for it with thread_wait, then tell me its verdict in one sentence."); k = h.sql("SELECT provider, turn.status FROM thread JOIN turn ON turn.thread_id = thread.id WHERE parent_turn IS NOT NULL"); asked = h.sql("SELECT detail FROM approval")
    yield k == [("codex", "completed")] and not asked, f"Antigravity had Codex review: {k}, asked {asked}, {r[-160:]!r}"
def delegated(h):
    subprocess.run(["git", "init", "-q", h.work]); open(h.work + "/price.py", "w").write("def total(price, count):\n    return price * count\n"); subprocess.run(["git", "-C", h.work, "add", "."]); subprocess.run(["git", "-C", h.work, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "start"])
    t = h.run("new", "--cwd", h.work, "--provider", "claude", "--model", "haiku", "--delegate"); h.run("send", t, "Use delegate_task to have antigravity (model gemini-4-neon-low) add a function discount(price, percent) to price.py and commit it. Wait for it, then name its branch.", "--detach"); end = time.time() + 100
    while h.sql("SELECT 1 FROM turn WHERE status IN ('queued','starting','running')") and time.time() < end:
        for (a,) in h.sql("SELECT id FROM approval WHERE status = 'open'"): h.run("approve", a)
        time.sleep(.3)
    k = h.sql("SELECT provider, turn.status, json_extract(thread.worktree, '$.branch') FROM thread JOIN turn ON turn.thread_id = thread.id WHERE parent_turn IS NOT NULL"); code = subprocess.run(["git", "-C", h.work, "show", f"{k[0][2]}:price.py"], capture_output=True, text=True).stdout if k else ""
    yield bool(k) and k[0][:2] == ("antigravity", "completed") and "discount" in code, f"Claude had Antigravity write code: {k}, asked {h.sql('SELECT substr(detail, 1, 60) FROM approval')}"
if __name__ == "__main__":
    fs = [trial(read_only), trial(everyday), trial(stopping), trial(idle, "2"), trial(wrong_model), trial(delegates), trial(delegated)]
    with ThreadPoolExecutor(4) as pool: results = [r for rs in pool.map(lambda f: f(), fs) for r in rs]
    for ok, what in results: print("PASS" if ok else "FAIL", what)
    print(sum(bool(ok) for ok, _ in results), "of", len(results), "passed")
