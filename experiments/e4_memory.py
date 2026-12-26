"""E4: idle memory of codex app-server and its children (macOS footprint)."""
import re, subprocess, tempfile, time
from codex_client import Codex
from proctree import tree

def mb(pid):
    out = subprocess.run(["footprint", str(pid)], capture_output=True, text=True).stdout
    m = re.search(r"Footprint: ([\d.]+) (KB|MB|GB)", out)
    return float(m[1]) * {"KB": 1/1024, "MB": 1, "GB": 1024}[m[2]] if m else 0

def report(name, c):
    rows = [(v[3], mb(p)) for p, v in tree(c.p.pid).items()]
    print(f"{name}: total {sum(r[1] for r in rows):.0f} MB in {len(rows)} processes")
    for n, m in sorted(rows, key=lambda r: -r[1])[:8]: print(f"    {m:6.0f} MB  {n}")

if __name__ == "__main__":
    solo = [Codex() for _ in range(2)]
    for c in solo: c.start_thread(tempfile.mkdtemp(), "gpt-6-luna")
    shared = Codex()
    for _ in range(3): shared.start_thread(tempfile.mkdtemp(), "gpt-6-luna")
    time.sleep(20)
    for i, c in enumerate(solo): report(f"one thread, process {i + 1}", c)
    report("three threads in one process", shared)
    snaps = [p for c in solo + [shared] for p in tree(c.p.pid)]
    for c in solo + [shared]: c.p.stdin.close()
    time.sleep(5)
    for c in solo + [shared]: c.p.poll()  # reap, so exited processes are not counted
    print("after closing stdin, still running:", sum(subprocess.run(["kill", "-0", str(p)], capture_output=True).returncode == 0 for p in snaps), "of", len(snaps))
    for c in solo + [shared]: c.kill()
