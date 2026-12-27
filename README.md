# agent-hub

A small local daemon, written in Rust, that runs coding agents from different
providers side by side and survives crashes. It runs Codex, Claude and Antigravity.
A Mac window shows what they do.

It borrows ideas from [T3 Code](https://github.com/pingdotgg/t3code) but is a new
program, not a port. It is not affiliated with T3 Tools.

- **Many agents at once,** each in its own thread, with approvals, stop and resume.
- **Talk to an agent while it works:** bring a prompt into the running work, queue it, or give it to a copy of the
  agent that works alongside.
- **Any model that your plan offers,** and another one in the middle of a conversation.
- **Crash recovery:** if the daemon or an agent dies, each turn is settled by checking the agent's own history.
  No prompt is lost or repeated silently.
- **Delegation:** an agent can give work to another, also from another provider.
- **A map** of which agents started which, live.
- **Plan usage:** how much of each agent's 5-hour and weekly limits is used.
- **Import** of sessions that you had with an agent elsewhere.

**Status:** version 0.1, made and tested on one Mac. The agents' protocols can change with any update.

## Use it

Needs macOS, Rust (1.100 or later for the window), and a signed-in `codex`, `claude` or `agy`.

```bash
git clone https://github.com/ruobin/agent-hub && cd agent-hub
cargo build --release
alias hub="$PWD/target/release/hub"

hub daemon                              # leave running in its own terminal

hub new --cwd ~/some/project            # prints a thread ID; --provider claude or antigravity for those
hub new --cwd ~/some/project --worktree # the same, in a folder and branch of its own
hub new --cwd ~/some/project --delegate # its agent may give work to other agents
hub send 3f2a "Explain this project"    # the first few characters of an ID are enough
hub watch 3f2a                          # recent turns, then live
hub approve 91bc                        # or --deny, or --session
hub send 3f2a --now "Skip the tests"    # reaches the agent while it works
hub fork 3f2a "Try it with SQLite"      # a copy of the conversation, in a new worktree
hub model --provider claude              # the models that an agent offers
hub model 3f2a opus --effort high       # from the next prompt on
hub stop 3f2a                           # also drops waiting prompts
hub retry 3f2a                          # send the last prompt again, if it did not complete
hub list                                # --archived for the hidden ones
hub sessions --provider claude words    # what you did with an agent elsewhere
hub import <session> --provider claude  # make a thread of it, or add what is new
hub map <thread>                        # which agents started which
hub usage                               # how much of each plan is used
hub archive 3f2a                        # hide a finished thread; --undo shows it again
```

`hub quit` stops the daemon and its agents.

**The window** is a separate program. It shows threads, answers approvals, sends and stops prompts, starts new
threads and copies, imports old sessions, draws the map, and shows how much of your plans is used. It starts the daemon if none is running, and notifies you when a thread needs you or ends.

```bash
app/install.command                     # puts "Agent Hub" in Applications; the first build takes several minutes
```

To try it without installing: `cargo build --release && cd app && cargo run --release`.

By default Codex can write only in the thread's folder, and asks before going further. **Claude and
Antigravity have no such sandbox:** they can edit in the folder, and ask about the rest unless your own
settings for them allow it.
`hub new` also takes `--read-only`, `--full-access`, `--model` and `--effort`.

| Setting | Default |
|---|---|
| `AGENT_HUB_HOME` | `~/.agent-hub` |
| `AGENT_HUB_IDLE_SECONDS` | `300` |
| `AGENT_HUB_CODEX` | `codex` |
| `AGENT_HUB_CLAUDE` | `claude` |
| `AGENT_HUB_ANTIGRAVITY` | `agy` |
| `AGENT_HUB_MAX_DELEGATED` | `4` |
| `AGENT_HUB_LOG` | `info` |

`cargo test` uses recorded sessions and pretend agents, and needs no account. `live_step1.py`,
`live_step2.py`, `live_claude.py` and `live_antigravity.py` in `experiments/` check the release build against the real agents with
a few small prompts.

## Docs

| Read | For |
|---|---|
| [docs/learn.md](docs/learn.md) | **New to the code? Start here.** A guided tour, with exercises |
| [docs/design.md](docs/design.md) | Scope, architecture, storage, and the reasons behind them |
| [docs/recovery.md](docs/recovery.md) | What happens to a turn when something crashes |
| [docs/codex.md](docs/codex.md) | How the Codex adapter talks to `codex app-server` |
| [docs/claude.md](docs/claude.md) | How the Claude adapter drives `claude`, and what your settings change |
| [docs/antigravity.md](docs/antigravity.md) | How the ACP adapter drives `agy`, and what your settings change |
| [docs/worktrees.md](docs/worktrees.md) | Giving each thread its own copy of a repository |
| [docs/delegation.md](docs/delegation.md) | Letting an agent give work to another |
| [docs/gui.md](docs/gui.md) | The desktop app, and what the daemon offers it |
| [docs/plan.md](docs/plan.md) | Build order, experiment results, and the go/no-go test |
| `experiments/` | The scripts behind those results |

## License

MIT, see [LICENSE](LICENSE). The recordings in `tests/fixtures` have [their own](tests/fixtures/LICENSE), and so do the logos in
`app/icons` ([Lobe Icons](app/icons/LICENSE)). The logos are trademarks of their owners.
