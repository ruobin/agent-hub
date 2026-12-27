"""Minimal Agent Client Protocol client (JSON-RPC lines over stdio) for the experiments with `agy acp`."""
import json, os, queue, signal, subprocess, threading, time


class Acp:
    def __init__(self, cwd, args=(), answer=None):
        # `answer(params)` picks the option for a permission request; None leaves it open.
        self.p = subprocess.Popen(["agy", "acp", *args], cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, start_new_session=True)
        self.inbox, self.seen, self.err, self.next_id = queue.Queue(), [], [], 0
        self.answer, self.lock, self.t0 = answer, threading.Lock(), time.monotonic()
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=lambda: [self.err.append(l.decode(errors="replace")) for l in self.p.stderr], daemon=True).start()

    def _read(self):
        for line in self.p.stdout:
            try: self.inbox.put(json.loads(line))
            except ValueError: self.err.append("not JSON: " + line.decode(errors="replace"))
        self.inbox.put(None)

    def write(self, msg):
        with self.lock:
            self.p.stdin.write(json.dumps({"jsonrpc": "2.0", **msg}).encode() + b"\n"); self.p.stdin.flush()

    def send(self, method, params):
        self.next_id += 1
        self.write({"id": self.next_id, "method": method, "params": params}); return self.next_id

    def wait(self, match, timeout=60):
        """The first message that matches. Every message read is kept in `seen`, with its time."""
        end = time.monotonic() + timeout
        while True:
            msg = self.inbox.get(timeout=max(0.01, end - time.monotonic()))
            if msg is None: raise EOFError("agy exited: " + "".join(self.err)[-500:])
            self.seen.append((round(time.monotonic() - self.t0, 2), msg))
            if "id" in msg and "method" in msg:
                if msg["method"] == "session/request_permission":
                    pick = self.answer and self.answer(msg["params"])
                    if pick: self.write({"id": msg["id"], "result": {"outcome": {"outcome": "selected", "optionId": pick}}})
                else: self.write({"id": msg["id"], "error": {"code": -32601, "message": "not supported"}})
            if match(msg): return msg

    def call(self, method, params, timeout=60):
        rid = self.send(method, params)
        return self.wait(lambda m: m.get("id") == rid and "method" not in m, timeout)

    def start(self):
        return self.call("initialize", {"protocolVersion": 1, "clientInfo": {"name": "agent-hub", "title": "agent-hub", "version": "0"},
                                        "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False}})

    def new(self, cwd, mcp=()): return self.call("session/new", {"cwd": cwd, "mcpServers": list(mcp)})

    def kill(self, sig=signal.SIGKILL):
        try: os.killpg(self.p.pid, sig)
        except (ProcessLookupError, PermissionError): pass
        self.p.wait(10)
