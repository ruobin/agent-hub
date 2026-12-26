"""A pretend `codex app-server` for bench.py. Answers both agent-hub and T3 Code.

What a prompt does is decided by its first word:
  hi       a short answer
  text     streams TEXT_SECONDS of text, 25 pieces a second
  command  a command that prints 1 MB in 20 seconds
  hang     starts text, then waits to be stopped
Logs prompts, turn ends and stops to $BENCH_LOG with a timestamp.
"""
import json, os, re, sys, threading, time, uuid

DIR = os.path.dirname(os.path.abspath(__file__))
LOG, STORE = os.environ["BENCH_LOG"], os.environ["BENCH_STORE"]
TEXT_SECONDS = float(os.environ.get("BENCH_TEXT_SECONDS", 20))
if "--version" in sys.argv: print("codex-cli 0.180.0"); sys.exit()
if "app-server" not in sys.argv: sys.exit(1)
fixture = [json.loads(l) for l in open(DIR + "/../tests/fixtures/simple.ndjson")]
def recorded(label): return next(f["frame"] for f in fixture if f["type"] == "emit_inbound" and f.get("label") == label)
MODEL = {"id": "gpt-6-luna", "model": "gpt-6-luna", "upgrade": None, "upgradeInfo": None, "availabilityNux": None,
    "displayName": "GPT-6-Luna", "description": "x", "modelSpecialty": None, "hidden": False,
    "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "x"}], "defaultReasoningEffort": "low",
    "inputModalities": ["text"], "supportsPersonality": False, "multiAgentVersion": "v2", "additionalSpeedTiers": [],
    "serviceTiers": [], "defaultServiceTier": None, "isDefault": True}
lock, stops = threading.Lock(), {}

def say(m):
    with lock: sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()
def log(*a):
    with open(LOG, "a") as f: f.write(json.dumps([time.time(), os.getpid(), *a]) + "\n")
def note(method, **p): say({"method": method, "params": p, "emittedAtMs": int(time.time() * 1000)})
def path(t): return f"{STORE}/{t}.json"
def load(t): return json.load(open(path(t))) if os.path.exists(path(t)) else None
def opened(t, cwd, turns):
    r = json.loads(json.dumps(recorded("thread/start")["result"]))
    r["thread"].update(id=t, sessionId=t, cwd=cwd, turns=turns); r["cwd"] = cwd
    return r

def turn(rid, p):
    t, tid = p["threadId"], str(uuid.uuid4())
    text = "".join(i.get("text", "") for i in p["input"])
    word = (re.findall(r"\b(hi|text|command|hang)-\d+", text) or ["hi"])[-1]
    name = (re.findall(r"\b(?:hi|text|command|hang)-\d+", text) or ["?"])[-1]
    stop = stops[tid] = threading.Event()
    log("prompt", name)
    user = {"type": "userMessage", "id": str(uuid.uuid4()), "clientId": p.get("clientUserMessageId"), "content": [{"type": "text", "text": text, "text_elements": []}]}
    items, turns, now = [user], load(t) or [], int(time.time())
    def shape(status): return {"id": tid, "items": items, "itemsView": "full", "status": status, "error": None, "startedAt": now, "completedAt": None if status == "inProgress" else int(time.time()), "durationMs": None}
    def save(status): json.dump(turns + [shape(status)], open(path(t) + tid, "w")); os.replace(path(t) + tid, path(t))
    def item(m, i): note("item/" + m, item=i, threadId=t, turnId=tid, **{("startedAtMs" if m == "started" else "completedAtMs"): int(time.time() * 1000)})
    save("interrupted")
    say({"id": rid, "result": {"turn": {**shape("inProgress"), "items": [], "itemsView": "notLoaded"}}})
    note("turn/started", threadId=t, turn={**shape("inProgress"), "items": [], "itemsView": "notLoaded"})
    item("started", user); item("completed", user)
    sent = 0
    if word == "command":
        c = {"type": "commandExecution", "id": "exec-" + str(uuid.uuid4()), "command": "/bin/zsh -lc 'make test'", "cwd": "/tmp", "processId": "1", "source": "unifiedExecStartup", "status": "inProgress",
             "commandActions": [{"type": "unknown", "command": "make test"}], "aggregatedOutput": None, "exitCode": None, "durationMs": None}
        item("started", c); out = []
        for i in range(200):
            d = "".join(f"test case {i:04} line {j:03} ................ ok, all good here\n" for j in range(90)); d = d[:5000]
            note("item/commandExecution/outputDelta", threadId=t, turnId=tid, itemId=c["id"], delta=d); out.append(d); sent += len(d)
            if stop.wait(0.1): break
        c = {**c, "status": "completed", "aggregatedOutput": "".join(out), "exitCode": 0, "durationMs": 20000}
        item("completed", c); items.append(c)
    m = {"type": "agentMessage", "id": "msg_" + uuid.uuid4().hex, "text": "", "phase": "final_answer", "memoryCitation": None, "delivery": None, "questions": None}
    item("started", m); body = []
    count = {"text": int(TEXT_SECONDS * 25), "hang": 10**9}.get(word, 3)
    for i in range(count):
        d = f"word{i % 100:02} and more "
        if word != "hang" or i < 20:
            note("item/agentMessage/delta", threadId=t, turnId=tid, itemId=m["id"], delta=d); body.append(d); sent += len(d)
        if stop.wait(0.04): break
    m = {**m, "text": "".join(body)}; item("completed", m); items.append(m)
    status = "interrupted" if stop.is_set() else "completed"
    save(status); log("end", name, status, sent)
    note("turn/completed", threadId=t, turn=shape(status))

for line in sys.stdin:
    q = json.loads(line); m, i, p = q.get("method"), q.get("id"), q.get("params") or {}
    if m is None or i is None: continue
    t = p.get("threadId", "")
    def ok(r): say({"id": i, "result": r})
    def no(e): say({"id": i, "error": {"code": -32600, "message": e}})
    if m == "initialize": ok({"userAgent": "x/0.180.0 (Mac OS)", "codexHome": os.environ.get("CODEX_HOME", STORE), "platformFamily": "unix", "platformOs": "macos"})
    elif m == "account/read": ok({"account": {"type": "apiKey"}, "requiresOpenaiAuth": True})
    elif m == "model/list": ok({"data": [MODEL], "nextCursor": None})
    elif m == "config/read": ok({"config": {}, "origins": {}})
    elif m == "configRequirements/read": ok({"requirements": None})
    elif m == "skills/list": ok({"data": []})
    elif m == "plugin/installed": ok({"marketplaces": [], "marketplaceLoadErrors": []})
    elif m == "thread/start":
        t = str(uuid.uuid4()); ok(opened(t, p.get("cwd") or "/tmp", [])); log("thread")
    elif m == "thread/resume": ok(opened(t, p.get("cwd") or "/tmp", [])) if load(t) is not None else no("thread not loaded: " + t)
    elif m == "thread/read":
        turns = load(t)
        ok({"thread": opened(t, "/tmp", turns if p.get("includeTurns") else [])["thread"]}) if turns is not None else no("thread not loaded: " + t)
    elif m == "thread/turns/list": ok({"data": (load(t) or [])[-1:], "nextCursor": None})
    elif m == "turn/start": threading.Thread(target=turn, args=(i, p), daemon=True).start()
    elif m == "turn/interrupt": log("stop"); stops[p["turnId"]].set(); ok({})
    elif m == "thread/backgroundTerminals/clean": ok({})
    elif m == "thread/backgroundTerminals/list": ok({"data": [], "nextCursor": None})
    elif m == "thread/name/set": ok({})
    elif m == "thread/goal/get": ok({"goal": None})
    elif m == "thread/unsubscribe": ok({"status": "unsubscribed"})
    else: log("unknown", m); say({"id": i, "error": {"code": -32601, "message": "not supported"}})
