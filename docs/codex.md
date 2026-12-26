# Codex adapter

Checked against `codex-cli 0.180.0` on 2026-12-27. The app server's schema generator is
marked experimental, so expect the protocol to change.

## Connection

We start `codex app-server` and exchange one JSON object per line over stdin and stdout.
Messages look like JSON-RPC but have no `jsonrpc` field.

`thread/backgroundTerminals/clean` is experimental, so we set `experimentalApi` in `initialize`.
If a later version drops it, Stop falls back to ending the process.

## Messages we use

| Step | We send | We wait for |
|---|---|---|
| Handshake | `initialize`, then `initialized` | The `initialize` response |
| New thread | `thread/start` | Response with the thread ID |
| Existing thread | `thread/resume` | Response |
| Prompt | `turn/start` with `clientUserMessageId` | `turn/started` |
| Stop | `turn/interrupt` | `turn/completed` |
| Stop its commands | `thread/backgroundTerminals/clean` | Response |
| Recovery | `thread/read` with `includeTurns` | Response |

While a turn runs, we handle:

- `item/started`, `item/agentMessage/delta`, `item/completed`
- `item/reasoning/summaryPartAdded`, `item/reasoning/summaryTextDelta`
- `item/commandExecution/outputDelta`
- `thread/tokenUsage/updated`
- `turn/completed`, whose status is `completed`, `interrupted`, `failed` or `inProgress`

**`turn/completed` ends a turn.** The response to `turn/start` only means it was accepted.

## Requests from Codex

Codex also sends requests, and it waits until they are answered.

| Request | First version |
|---|---|
| `item/commandExecution/requestApproval` | Ask the user |
| `item/fileChange/requestApproval` | Ask the user |
| Anything else | Reply with "method not found" |

Replying to unknown requests is essential. Ignoring one would leave the turn hanging.
Unknown notifications are different: we count and skip them.

## Types

The schema for 0.180 has 210 methods; T3's 26 recorded Codex sessions use 40 of them, and we
need fewer still. So we read the few fields we use by hand, ignore the rest, and test what we send
against the schema in `tests/schema/`.

To see what changed after a Codex update:

```bash
tests/schema/update.sh && cargo test --test schema && git diff tests/schema
```

The `codex-app-server-protocol` crate is at 0.63.0 on crates.io, too far behind to use.

## Tests

T3 Code has recorded Codex sessions under `apps/server/testkit/fixtures/`. We copy the ones we
need and keep T3's MIT license notice beside them.

| Recording | Covers |
|---|---|
| `simple` | One prompt, one answer |
| `multi_turn` | Several prompts in a thread |
| `turn_interrupt`, `turn_interrupt_mid_tool` | Stop |
| `provider_thread_resume` | Resume in a new process |
| `tool_call_read_only_on_request` | Approvals |
| `command_output_streaming` | Command output |

Two limits:

- **They include requests we don't send,** such as `config/read` and `thread/name/set`. The
  replay tool skips those with their responses, and maps request IDs.
- **They come from Codex 0.156.1 and 0.157.0,** and `simple` was made without a message ID. They
  cannot prove recovery works. That needs a fake agent and a few live runs.
