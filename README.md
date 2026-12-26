# agent-hub

A small local daemon, written in Rust, that runs coding agents from different
providers side by side and survives crashes. Codex comes first, then Claude, then
agents that speak ACP (Agent Client Protocol).

It borrows ideas from [T3 Code](https://github.com/pingdotgg/t3code) but is a new
program, not a port. It is not affiliated with T3 Tools.

**Status: steps 1 and 2 work.** You can run several Codex threads from the command line, with approvals,
stop and resume. If the daemon or Codex crashes, each turn is settled by checking Codex's own history.
Next is the go/no-go test in [docs/plan.md](docs/plan.md#gono-go).

## Use it

Needs macOS, Rust, and a signed-in `codex`.

```bash
cargo build --release
alias hub="$PWD/target/release/hub"

hub daemon                              # leave running in its own terminal

hub new --cwd ~/some/project            # prints a thread ID
hub send 3f2a "Explain this project"    # the first few characters of an ID are enough
hub watch 3f2a                          # recent turns, then live
hub approve 91bc                        # or --deny, or --session
hub stop 3f2a                           # also drops waiting prompts
hub retry 3f2a                          # send the last prompt again, if it did not complete
hub list
```

By default an agent can write only in its folder and asks before going further. `hub new` also takes
`--read-only`, `--full-access`, `--model` and `--effort`.

| Setting | Default |
|---|---|
| `AGENT_HUB_HOME` | `~/.agent-hub` |
| `AGENT_HUB_IDLE_SECONDS` | `300` |
| `AGENT_HUB_CODEX` | `codex` |
| `AGENT_HUB_LOG` | `info` |

`cargo test` uses recorded sessions and no Codex account. `experiments/live_step1.py` and
`live_step2.py` check the release build against real Codex with a few small prompts.

## Docs

| Read | For |
|---|---|
| [docs/design.md](docs/design.md) | Scope, architecture, storage, and the reasons behind them |
| [docs/recovery.md](docs/recovery.md) | What happens to a turn when something crashes |
| [docs/codex.md](docs/codex.md) | How the Codex adapter talks to `codex app-server` |
| [docs/plan.md](docs/plan.md) | Build order, experiment results, and the go/no-go test |
| `experiments/` | The scripts behind those results |
