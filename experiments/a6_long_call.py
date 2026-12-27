"""A6: may one MCP call take 6 minutes?"""
from a3_more import *
here = os.path.dirname(os.path.abspath(__file__)); d = folder()
a, s = opened(d, allow, mcp=[{"name": "agent-hub", "command": sys.executable, "args": [here + "/d1_mcp.py", "serve", "long", d + "/log"], "env": []}])
t = time.monotonic(); r = a.wait(ended(prompt(a, s, "Call the tool slow_job once with seconds=360. Then reply with only its result.")), 500); print(f"{time.monotonic() - t:.0f}s", text(a), tools(a)); a.kill()
