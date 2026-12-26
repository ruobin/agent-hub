"""Process table helpers."""
import os, subprocess

def table():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,pgid=,lstart=,comm="], capture_output=True, text=True).stdout
    rows = {}
    for l in out.splitlines():
        f = l.split(None, 8)
        rows[int(f[0])] = (int(f[1]), int(f[2]), " ".join(f[3:8]), os.path.basename(f[8]))
    return rows

def tree(root):
    t, found = table(), [root]
    for p in found:
        found += [c for c, v in t.items() if v[0] == p and c not in found]
    return {p: t[p] for p in found if p in t}
