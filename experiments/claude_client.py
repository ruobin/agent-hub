"""Minimal client for `claude` over stdin and stdout, for the experiments in docs/plan.md."""
import glob, json, os, queue, signal, subprocess, tempfile, threading, time, uuid

ENV = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "ANTHROPIC"))}

class Claude:
    def __init__(self, cwd, session=None, resume=None, mode="default", extra=(), env=(), user=False):
        """`user` loads the user's own settings, plugins and MCP servers."""
        self.cwd, self.session = cwd, resume or session or str(uuid.uuid4())
        self.p = subprocess.Popen(["claude", "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--include-partial-messages", "--replay-user-messages", "--permission-prompt-tool", "stdio", "--permission-mode", mode,
            "--model", "haiku", *([] if user else ["--setting-sources", "", "--strict-mcp-config"]), *(["--resume", resume] if resume else ["--session-id", self.session]), *extra],
            cwd=cwd, env={**ENV, **dict(env)}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        self.inbox, self.seen, self.err = queue.Queue(), [], []
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=lambda: self.err.extend(self.p.stderr), daemon=True).start()
    def _read(self):
        for l in self.p.stdout: self.inbox.put((time.monotonic(), json.loads(l)))
        self.inbox.put((time.monotonic(), None))
    def write(self, m): self.p.stdin.write(json.dumps(m).encode() + b"\n"); self.p.stdin.flush()
    def send(self, text, mid=None):
        mid = mid or str(uuid.uuid4())
        self.write({"type": "user", "uuid": mid, "session_id": self.session, "parent_tool_use_id": None, "message": {"role": "user", "content": [{"type": "text", "text": text}]}}); return mid
    def control(self, **req):
        rid = str(uuid.uuid4()); self.write({"type": "control_request", "request_id": rid, "request": req})
        return self.wait(lambda m: m["type"] == "control_response" and m["response"]["request_id"] == rid, 30)["response"]
    def answer(self, m, allow):
        r = {"behavior": "allow", "updatedInput": m["request"]["input"]} if allow else {"behavior": "deny", "message": "The user said no."}
        self.write({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": r}})
    def wait(self, match, timeout=60, allow=True):
        """Returns the first match. Answers approvals on the way, unless `allow` is None."""
        end = time.monotonic() + timeout
        while True:
            self.at, m = self.inbox.get(timeout=max(0.01, end - time.monotonic()))
            if m is None: raise EOFError("claude exited: " + b"".join(self.err).decode()[-400:])
            self.seen.append(m)
            if match(m): return m
            if ask(m) and allow is not None: self.answer(m, allow)
    def result(self, timeout=60, **k): return self.wait(lambda m: m["type"] == "result", timeout, **k)
    def close(self, s=15): self.p.stdin.close(); self.p.wait(s)
    def kill(self):
        try: os.killpg(self.p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError): pass
        self.p.wait()

def ask(m): return m["type"] == "control_request" and m["request"]["subtype"] == "can_use_tool"
def folder(): return os.path.realpath(tempfile.mkdtemp())
def transcript(session):
    f = glob.glob(os.path.expanduser(f"~/.claude/projects/*/{session}.jsonl"))
    return [json.loads(l) for l in open(f[0]) if l.strip().endswith("}")] if f else None
