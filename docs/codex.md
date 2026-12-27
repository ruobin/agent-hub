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
| Prompt while a turn runs | `turn/steer` with the turn's ID | The `userMessage` item with our ID |
| Copy a thread | `thread/fork` | Response with the new thread ID |
| Stop | `turn/interrupt` | `turn/completed` |
| Stop its commands | `thread/backgroundTerminals/clean` | Response |
| Recovery | `thread/read` with `includeTurns` | Response |
| List sessions to import | `thread/list` | Response, 100 at a time |
| Plan usage | `account/rateLimits/read` | Response |
| Models | `model/list` | Response |
| Another model | `model` and `effort` in `turn/start` | Codex keeps them for later turns. An unknown one fails the turn |
| Import one | `thread/read` without turns, then `thread/turns/list` | Response, 20 turns at a time |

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

## Importing sessions

Listing 571 sessions took about 3 seconds, and reading a short one about half a second. Reading does not load or change it.

- Nearly all sessions say they came from `vscode`, so we cannot hide those that a program started.
- **A session goes on with the model it had.** If your account no longer has that model, the next turn fails. Import
  it again with `--model`, or fill in the model in the window. Checked with a real session.
- A turn that Codex started by itself has no prompt. What it did joins the turn before.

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

## Who answers approvals

**We always send `approvalsReviewer: "user"`.** If a client says nothing, Codex may let another model
(`auto_review`) answer requests to leave the sandbox, and the client never hears of them. Before we set this, on
2026-12-27, Codex wrote outside its folder without asking in 5 of 5 trials. With it, Codex asked in 5 of 5
(`experiments/live_reviewer.py`). `tests/schema.rs` checks that we send it.

The user's own Codex rules still apply, so a rule that allows `git commit` means no question.

## What Codex writes to the user's settings

When we open a writable thread in a Git repository, Codex itself adds that repository to `~/.codex/config.toml`
as `trusted`. We found no way to prevent this (`experiments/d2_codex_defaults.py`). Read-only threads and plain
folders do not do it.
