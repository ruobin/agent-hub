"""D2: who answers Codex's approvals by default, and what does opening a thread write to the user's settings?

Uses temporary Codex homes, and sends no prompts.
"""
import os, subprocess, tempfile
def run(label, repo, **extra):
    home = os.path.realpath(tempfile.mkdtemp()); os.environ["CODEX_HOME"] = home
    from codex_client import Codex
    cwd = os.path.realpath(tempfile.mkdtemp())
    if repo: subprocess.run(["git", "init", "-q", cwd])
    c = Codex()
    try: r = c.call("thread/start", {"cwd": cwd, "sandbox": "workspace-write", "approvalPolicy": "on-request", **extra}); r = r.get("result") or r
    finally: c.kill()
    p = home + "/config.toml"; text = open(p).read().replace(cwd, "<folder>").strip() if os.path.exists(p) else ""
    print(f"{label}: reviewer {r.get('approvalsReviewer', str(r)[:200])}; wrote {text!r}")
run("repository", True); run("plain folder", False); run("read-only", True, sandbox="read-only")
run("reviewer user", True, approvalsReviewer="user")
run("trust given as an override", True, config={"projects": {}})
run("full access", True, sandbox="danger-full-access", approvalPolicy="never")
