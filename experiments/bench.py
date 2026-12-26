"""Go/no-go: the same work through agent-hub and T3 Code, against the same pretend Codex.

Usage: bench.py hub|t3 [T3_CHECKOUT]
10 threads each answer a short prompt and stay open. Then 2 of them stream text, 2 run a command that
prints 1 MB each, 2 are stopped mid-answer, and finally the server is killed with 2 turns running.
No client is attached. T3 gets a private home folder, its production bundle, and only Codex enabled.
"""
import ctypes, json, os, re, signal, socket, sqlite3, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from proctree import table, tree

which, HERE = sys.argv[1], os.path.dirname(os.path.abspath(__file__))
T3 = os.path.abspath(sys.argv[2] if len(sys.argv) > 2 else HERE + "/../../t3code") + "/apps/server"
HUB = HERE + "/../target/release/hub"
D = tempfile.mkdtemp(prefix=f"bench-{which}-")
for d in ("store", "bin", "home", "base/userdata", "project"): os.makedirs(f"{D}/{d}")
P = os.path.realpath(D + "/project")
open(P + "/README.md", "w").write("# bench\n")
for a in (["init", "-q", "-b", "main"], ["add", "."], ["-c", "user.email=b@example.com", "-c", "user.name=b", "commit", "-qm", "init"]): subprocess.run(["git", *a], cwd=P, check=True)
codex = D + "/bin/codex"
open(codex, "w").write(f'#!/bin/sh\nexec "{sys.executable}" "{HERE}/bench_codex.py" "$@"\n'); os.chmod(codex, 0o755)
NODE = subprocess.run(["which", "node"], capture_output=True, text=True).stdout.strip()
env = {"HOME": D + "/home", "PATH": f"{D}/bin:/usr/bin:/bin:/usr/sbin:/sbin", "BENCH_LOG": D + "/log", "BENCH_STORE": D + "/store",
       "AGENT_HUB_HOME": D + "/base", "AGENT_HUB_CODEX": codex, "OTEL_SDK_DISABLED": "true", "T3CODE_DEV_SEED": "0", "TMPDIR": os.environ.get("TMPDIR", "/tmp")}
open(D + "/log", "w").close()

class Usage(ctypes.Structure):  # rusage_info_v4
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in """user system pkg_idle intr pageins wired resident footprint start exit
        cuser csystem cpkg cintr cpageins celapsed read written qdef qmaint qbg qutil qleg qinit quint billed serviced logical_writes lifetime_max
        instructions cycles benergy senergy imax runnable""".split()]
libc = ctypes.CDLL(None)
class Timebase(ctypes.Structure): _fields_ = [("n", ctypes.c_uint32), ("d", ctypes.c_uint32)]
tb = Timebase(); libc.mach_timebase_info(ctypes.byref(tb))
def usage(pid):
    u = Usage()
    assert libc.proc_pid_rusage(pid, 4, ctypes.byref(u)) == 0
    return {"mb": u.footprint / 2**20, "peak": u.lifetime_max / 2**20, "wrote": u.logical_writes, "disk": u.written, "cpu": (u.user + u.system) * tb.n / tb.d / 1e9}

def log(kind=None): return [l for l in map(json.loads, open(D + "/log")) if kind is None or l[2] == kind]
def until(what, f, limit=60):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        r = f()
        if r: return r
        time.sleep(0.02)
    raise SystemExit(f"timed out: {what}\n{open(D + '/err').read()[-3000:]}\n{log()[-10:]}\ndata in {D}")
def ended(name): return next((l for l in log("end") if l[3] == name), None)

def db(q, *a):
    f = D + ("/base/hub.sqlite" if which == "hub" else "/base/userdata/statev2.sqlite")
    with sqlite3.connect(f"file:{f}?mode=ro", uri=True, timeout=10) as c: return c.execute(q, a).fetchall()
def db_size(): return sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(D + "/base") for f in fs if "sqlite" in f)

def start():
    t0 = time.monotonic()
    err = open(D + "/err", "a")
    if which == "hub":
        if os.path.exists(D + "/base/daemon.json"): os.remove(D + "/base/daemon.json")
        p = subprocess.Popen([HUB, "daemon"], env=env, stderr=err, start_new_session=True)
        until("start", lambda: os.path.exists(D + "/base/daemon.json"))
    else:
        global PORT
        with socket.socket() as s: s.bind(("127.0.0.1", 0)); PORT = s.getsockname()[1]
        rt = D + "/base/userdata/server-runtime.json"
        if os.path.exists(rt): os.remove(rt)
        p = subprocess.Popen([NODE, "dist/bin.mjs", "serve", "--base-dir", D + "/base", "--port", str(PORT), "--host", "127.0.0.1", P],
                             cwd=T3, env=env, stdin=subprocess.DEVNULL, stdout=err, stderr=err, start_new_session=True)
        until("start", lambda: os.path.exists(rt) or p.poll() is not None)
        assert p.poll() is None, open(D + "/err").read()[-3000:]
    return p, time.monotonic() - t0
def cli(*a):
    c = [HUB, *a] if which == "hub" else [NODE, T3 + "/dist/bin.mjs", *a, "--base-dir", D + "/base"]
    r = subprocess.run(c, env=env, cwd=P, capture_output=True, text=True, timeout=90)
    if r.returncode: raise SystemExit(f"{a}: {r.stdout[-1500:]} {r.stderr[-1500:]}\n{log()[-10:]}\ndata in {D}")
    return r.stdout.strip()
def new(prompt):
    if which == "hub":
        t = cli("new", "--cwd", P, "--model", "gpt-6-luna"); cli("send", t, prompt, "--detach"); return t
    return json.loads(cli("thread", "start", "--provider", "codex", "--model", "gpt-6-luna", "--local", "--json", P, prompt)).get("threadId")
def send(t, prompt): cli("send", t, prompt, "--detach") if which == "hub" else cli("thread", "send", t, prompt)
def open_turns():
    q = "SELECT count(*) FROM turn WHERE status IN ('queued','starting','running')" if which == "hub" else \
        "SELECT count(*) FROM orchestration_v2_projection_runs WHERE completed_at IS NULL"
    return db(q)[0][0]
def quiet(): until("all turns saved", lambda: open_turns() == 0); time.sleep(2)

if which == "t3":
    json.dump({"providerInstances": {"codex": {"driver": "codex", "enabled": True, "config": {"binaryPath": codex}}, **{k: {"driver": k, "enabled": False, "config": {}} for k in ("claudeAgent", "cursor", "opencode")}}}, open(D + "/base/userdata/settings.json", "w"))
R = {"which": which}
p, R["start_s"] = start()
try:
    if which == "t3": cli("project", "add", P)
    time.sleep(3); R["mb_empty"] = usage(p.pid)["mb"]
    with ThreadPoolExecutor(3) as pool: threads = list(pool.map(lambda i: new(f"hi-{i}"), range(10)))
    until("10 answers", lambda: len(log("end")) == 10); quiet()
    time.sleep(5); R["mb_10_idle"] = usage(p.pid)["mb"]
    R["agents_open"] = sum(1 for q, v in tree(p.pid).items() if q != p.pid)

    def phase(name, word):
        a, d0, t0, peak = usage(p.pid), db_size(), time.monotonic(), 0
        with ThreadPoolExecutor(2) as pool: list(pool.map(lambda i: send(threads[i], f"{word}-{i}"), (0, 1)))
        while not (ended(f"{word}-0") and ended(f"{word}-1")):
            assert time.monotonic() - t0 < 120, (log()[-6:], D)
            peak = max(peak, usage(p.pid)["mb"]); time.sleep(0.25)
        quiet(); b, took = usage(p.pid), time.monotonic() - t0
        text = ended(f"{word}-0")[5] + ended(f"{word}-1")[5]
        R[name] = {"text_kb": text / 1024, "wrote_kb": (b["wrote"] - a["wrote"]) / 1024, "ratio": (b["wrote"] - a["wrote"]) / text,
                   "disk_kb": (b["disk"] - a["disk"]) / 1024, "peak_mb": peak, "cpu_pct": 100 * (b["cpu"] - a["cpu"]) / took, "db_grew_kb": (db_size() - d0) / 1024}
    phase("text", "text"); phase("command", "command")

    R["stop_s"] = []
    token = cli("auth", "session", "issue", "--token-only") if which == "t3" else None
    for i in range(5):
        t = threads[2 + i % 2]; send(t, f"hang-{i}")
        until("hang", lambda: any(l[3] == f"hang-{i}" for l in log("prompt"))); time.sleep(1)
        if which == "hub":
            t0 = time.time(); cli("stop", t); R["stop_s"].append(time.time() - t0)
        else:
            run = db("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id = ? ORDER BY ordinal DESC LIMIT 1", t)[0][0]
            o = json.loads(subprocess.run([NODE, HERE + "/bench_t3_stop.mjs", f"http://127.0.0.1:{PORT}", token, t, run], capture_output=True, text=True, timeout=30).stdout)
            assert o["exit"]["_tag"] == "Success", o
            until("stopped", lambda: open_turns() == 0); R["stop_s"].append(time.time() - o["sentAt"])
    R["mb_after_work"] = usage(p.pid)["mb"]; R["mb_lifetime_peak"] = usage(p.pid)["peak"]

    with ThreadPoolExecutor(2) as pool: list(pool.map(lambda i: send(threads[4 + i], f"text-9{i}"), (0, 1)))
    until("two running", lambda: sum(l[3].startswith("text-9") for l in log("prompt")) == 2); time.sleep(4)
    before = tree(p.pid); p.kill(); p.wait(); time.sleep(0.2); t0 = time.monotonic(); p, R["restart_s"] = start()
    until("settled", lambda: open_turns() == 0, 90); R["settled_s"] = time.monotonic() - t0; time.sleep(3)
    q = "SELECT prompt, status FROM turn WHERE prompt LIKE 'text-9%'" if which == "hub" else \
        "SELECT ordinal, status FROM orchestration_v2_projection_runs WHERE thread_id IN (?, ?) AND ordinal > 1"
    R["after_kill"] = {"turns": db(q, *(() if which == "hub" else threads[4:6])), "prompt_sent": [sum(l[3] == f"text-9{i}" for l in log("prompt")) for i in (0, 1)]}
    now = table(); R["after_kill"]["old_agents_left"] = sum(1 for q, v in before.items() if q in now and now[q][2] == v[2])
    names = [l[3] for l in log("prompt")]
    R["prompts_lost_or_repeated"] = sorted(n for n in {*(f"hi-{i}" for i in range(10)), "text-0", "text-1", "command-0", "command-1", *(f"hang-{i}" for i in range(5))} if names.count(n) != 1)
    R["prompts_unrecognised"] = names.count("?"); R["unknown_calls"] = sorted({l[3] for l in log("unknown")})
finally:
    p.send_signal(signal.SIGTERM)
    try: p.wait(15)
    except subprocess.TimeoutExpired: p.kill()
R["data"] = D
print(json.dumps(R, indent=1, default=lambda x: x))
