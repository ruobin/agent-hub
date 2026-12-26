// Stops a T3 Code run over its WebSocket, as its app does. Usage: node bench_t3_stop.mjs ORIGIN TOKEN THREAD RUN
const [origin, token, threadId, runId] = process.argv.slice(2);
const res = await fetch(`${origin}/api/auth/websocket-ticket`, { method: "POST", headers: { authorization: `Bearer ${token}` } });
const { ticket } = await res.json();
const ws = new WebSocket(`${origin.replace("http", "ws")}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`);
await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = no; });
const payload = { type: "run.interrupt", commandId: crypto.randomUUID(), threadId, runId };
const answer = new Promise((ok) => { ws.onmessage = (m) => { for (const x of [JSON.parse(m.data)].flat()) if (x._tag === "Exit") ok(x); }; });
const sentAt = Date.now() / 1000;
ws.send(JSON.stringify({ _tag: "Request", id: "1", tag: "orchestration.dispatchCommand", payload, headers: [] }));
console.log(JSON.stringify({ sentAt, exit: (await answer).exit }));
process.exit();
