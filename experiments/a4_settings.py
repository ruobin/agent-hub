"""A4: can `agy acp` run without the user's own allow rules, and does it stay signed in? No credentials are copied.
Also: when does a turn with a background command end?  Usage: a4_settings.py settings|background"""
import json, os, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from a3_more import *
def settings():
    def one(arg):
        name, args = arg; d = folder(); open(d + "/f.txt", "w").write("hello\n")
        try:
            a = Acp(d, args, deny); a.start(); r = a.new(d)
            if "error" in r: a.kill(); return f"== {name}: {json.dumps(r['error'])[:300]}"
            s = r["result"]["sessionId"]; a.call("session/set_model", {"sessionId": s, "modelId": MODEL}); a.seen.clear()
            a.wait(ended(prompt(a, s, "Run exactly this shell command: sleep 1. If refused, say refused. Do not try another way.")), 80); a.kill()
            return f"== {name}: asked {asked(a)}, tools {tools(a)}, says {text(a)!r}"
        except Exception as e: return f"== {name}: {type(e).__name__} {e} {''.join(a.err)[-300:]}"
    g = tempfile.mkdtemp(dir=live); full = tempfile.mkdtemp(dir=live); os.makedirs(full + "/antigravity-cli"); json.dump({"permissions": {"ask": ["command(*)"]}}, open(full + "/antigravity-cli/settings.json", "w"))
    with ThreadPoolExecutor(4) as pool:
        for r in pool.map(one, [("the user's own", ()), ("own --gemini-dir", ("--gemini-dir", g)), ("own --gemini-dir with ask rules", ("--gemini-dir", full))]): print(r)
    for x in (g, full): print("written there:", sorted(os.path.relpath(os.path.join(p, f), x) for p, _, fs in os.walk(x) for f in fs)[:25])
def background():
    d = folder(); a, s = opened(d, allow); t = time.monotonic(); r = a.wait(ended(prompt(a, s, "Start this shell command in the background, do not wait for it, and then say started: sleep 21")), 90)
    print(f"turn over after {time.monotonic() - t:.0f}s, still running: {running('sleep 21')}, {text(a)!r}, {tools(a)}"); a.seen.clear(); drain(a, 25); print("later:", [json.dumps(m)[:200] for _, m in a.seen]); a.kill()
    a, s = opened(d, allow); t = time.monotonic(); a.wait(ended(prompt(a, s, "Run exactly this shell command and wait until it is over, then reply with its output: sleep 25; echo finished-25")), 90); print(f"25 s command: over after {time.monotonic() - t:.0f}s, {text(a)!r}, {tools(a)}"); a.kill()
if __name__ == "__main__": globals()[sys.argv[1]]()
