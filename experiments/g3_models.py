"""G3: which models does each agent offer, and can a conversation change to another one?"""
import subprocess,json,sys,os,threading,time,uuid
env={k:v for k,v in os.environ.items() if not k.startswith("CLAUDE")}
W=os.getcwd()
class P:
    def __init__(s,*a): s.p=subprocess.Popen(a,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True,env=env,cwd=W)
    def send(s,m): s.p.stdin.write(json.dumps(m)+"\n"); s.p.stdin.flush()
    def until(s,f):
        for l in s.p.stdout:
            try: m=json.loads(l)
            except ValueError: continue
            if f(m): return m
def claude():
    p=P("claude","-p","--input-format","stream-json","--output-format","stream-json","--verbose","--permission-prompt-tool","stdio","--model","haiku")
    def ctl(**r): i=str(uuid.uuid4()); p.send({"type":"control_request","request_id":i,"request":r}); return p.until(lambda m:m.get("type")=="control_response" and m["response"]["request_id"]==i)["response"]
    r=ctl(subtype="initialize"); out=["CLAUDE models "+json.dumps(r["response"].get("models"),indent=0)[:5000]]
    def turn(t):
        p.send({"type":"user","message":{"role":"user","content":t}}); u=[]
        def f(m):
            if m.get("type")=="assistant": u.append(m["message"]["model"])
            return m.get("type")=="result"
        m=p.until(f); return u,m.get("result","")[:80],m.get("is_error")
    out.append(str(turn("Say hi")))
    for r in (dict(subtype="set_model",model="sonnet"),dict(subtype="apply_flag_settings",settings={"effortLevel":"low"}),dict(subtype="get_settings"),dict(subtype="set_model",model="no-such-model")):
        x=ctl(**r); out.append(str(r)+" -> "+(json.dumps(x.get("response",{}).get("applied")) if r["subtype"]=="get_settings" else json.dumps(x)[:300]))
        if r.get("model"): out.append(str(turn("Say hi again")))
    p.p.terminate(); return "\n".join(out)
def codex():
    p=P("codex","app-server"); n=[0]
    def call(m,q): n[0]+=1; i=n[0]; p.send({"id":i,"method":m,"params":q}); return p.until(lambda m:m.get("id")==i and "method" not in m)
    call("initialize",{"clientInfo":{"name":"agent_hub","version":"0"}}); p.send({"method":"initialized"})
    r=call("model/list",{}); out=["CODEX "+json.dumps(r)[:5000]]; ms=[m["model"] for m in r["result"]["data"]]
    t=call("thread/start",{"cwd":W,"model":ms[-1],"sandbox":"read-only","approvalPolicy":"never"})["result"]; out.append("thread model "+str(t.get("model"))+str(t.get("reasoningEffort")))
    for m,e in ((ms[0],"low"),("no-such-model","low")):
        r=call("turn/start",{"threadId":t["thread"]["id"],"model":m,"effort":e,"input":[{"type":"text","text":"Say hi"}]}); seen=[]
        x=p.until(lambda q:(seen.append((q.get("method"),json.dumps(q.get("params"))[:200])) if q.get("method") in("thread/settings/updated","model/rerouted","error","warning") else None) or q.get("method")=="turn/completed"); out.append(f"{m}: {json.dumps(r)[:150]} {x['params']['turn']['status']} {str(x['params']['turn'].get('error'))[:300]} {seen}")
    p.p.terminate(); return "\n".join(out)
def agy():
    p=P("agy","acp"); n=[0]
    def call(m,q): n[0]+=1; i=n[0]; p.send({"jsonrpc":"2.0","id":i,"method":m,"params":q}); return p.until(lambda m:m.get("id")==i and "method" not in m)
    call("initialize",{"protocolVersion":1,"clientCapabilities":{}}); r=call("session/new",{"cwd":W,"mcpServers":[]})["result"]; out=["AGY "+json.dumps(r)[:4500]]
    s=r["sessionId"]
    for t in("","gemini-4-neon-low","no-such"):
        if t: out.append(t+" "+json.dumps(call("session/set_model",{"sessionId":s,"modelId":t}))[:300])
        if t!="no-such": out.append(json.dumps(call("session/prompt",{"sessionId":s,"prompt":[{"type":"text","text":"Say hi"}]}))[:300])
    p.p.terminate(); return "\n".join(out)
def run(f):
    try: r=f()
    except Exception as e: r=f"{f.__name__} {e!r}"
    print("=====\n"+r,flush=True)
ts=[threading.Thread(target=run,args=(f,),daemon=True) for f in(claude,codex,agy)]; [t.start() for t in ts]; e=time.time()+90; [t.join(max(0,e-time.time())) for t in ts]
