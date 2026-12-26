"""Minimal `codex app-server` client for the experiments in docs/plan.md."""
import json, os, queue, signal, subprocess, threading, time


class Codex:
    def __init__(self):
        # Own process group, as the daemon will do.
        self.p = subprocess.Popen(["codex", "app-server"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  start_new_session=True)
        self.inbox, self.seen, self.next_id = queue.Queue(), [], 0
        threading.Thread(target=self._read, daemon=True).start()
        self.call("initialize", {"clientInfo": {"name": "agent-hub-experiment",
                                                "title": "agent-hub", "version": "0"},
                                 "capabilities": {"experimentalApi": True}})
        self.write({"method": "initialized"})

    def _read(self):
        for line in self.p.stdout:
            self.inbox.put(json.loads(line))
        self.inbox.put(None)

    def write(self, msg):
        self.p.stdin.write(json.dumps(msg).encode() + b"\n")
        self.p.stdin.flush()

    def send(self, method, params):
        self.next_id += 1
        self.write({"id": self.next_id, "method": method, "params": params})
        return self.next_id

    def wait(self, match, timeout=60):
        """Return the first message that matches; every message read is kept in `seen`."""
        end = time.monotonic() + timeout
        while True:
            msg = self.inbox.get(timeout=max(0.01, end - time.monotonic()))
            if msg is None:
                raise EOFError("codex exited")
            self.seen.append(msg)
            if "id" in msg and "method" in msg:
                self.write({"id": msg["id"], "error": {"code": -32601, "message": "not supported"}})
            if match(msg):
                return msg

    def call(self, method, params, timeout=60):
        rid = self.send(method, params)
        return self.wait(lambda m: m.get("id") == rid and "method" not in m, timeout)

    def start_thread(self, cwd, model, sandbox="read-only"):
        r = self.call("thread/start", {"cwd": cwd, "model": model, "sandbox": sandbox,
                                       "approvalPolicy": "never"})
        return r["result"]["thread"]["id"]

    def kill(self):
        try:
            os.killpg(self.p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        self.p.wait()
