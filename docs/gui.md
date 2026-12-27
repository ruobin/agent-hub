# Desktop app

**Status:** a proposal, not built. The [mockup](https://claude.ai/artifact/HtwWthAWjnsTf54ZzWs9sD) is private to
the owner. Its threads are invented.

A native Mac window for the daemon, in Rust with GPUI Kit, like `gpui-trading-desk`. The command line stays.

## What it shows

- **Thread list,** in three groups: Needs you, Working, Finished. A delegated thread sits under the one that
  asked for it.
- **Conversation,** live. Commands and file changes are one line each, and open on a click.
- **Approvals,** all in one place, and also above the prompt box of the thread they belong to. A parent thread
  shows its children's too. There is no "allow all" button.
- **New thread,** with agent, model, folder, access, worktree and delegation. Full access carries a warning.
- **Turns with an unknown end** say so, and offer to send the prompt again. The app never does that by itself.

"Allow for this session" is missing for Antigravity, which only offers "once".

## How it works

- **The app is only a client.** It uses the same WebSocket and token as `hub`, and keeps no data except window
  settings.
- **Closing the window does not stop any agent.** The app starts the daemon if none is running, as a process of
  its own, and leaves it running.
- After a lost connection it reads everything again. It never sends a prompt twice: the turn's ID is made
  before sending, as the command line does.
- A Mac notification tells when a thread needs an approval or ends while the app is in the background.
- It is a second crate in this repository, `app/`, so the daemon builds without GPUI.

## What the daemon still needs

| Missing today | Addition |
|---|---|
| A client can only watch threads one by one, and is not told about new ones | `hub.watch`: the list, then each change to any thread's state and approvals |
| The list has the number of approvals, not what they ask | Open approvals in `hub.watch` |
| Threads have no title, and times are stored but not sent | The first line of the first prompt as the title, and both times |
| The whole thread comes in one message | The latest turns first, and older ones on request |
| Command output is a file that wraps when long | A request that returns its end, in order |
| Finished threads stay in the list forever | `thread.archive`, which hides and deletes nothing |

## Order

1. The daemon additions, with tests.
2. A window that only reads: list and conversation.
3. Approvals, prompts, stop, retry and new threads.
4. Notifications, starting the daemon, and an installed app.

**Measured before calling it done:** memory with 10 threads, smooth scrolling in a 5,000-item thread, and no
lost or doubled text when the daemon is killed while text arrives.

## Not in the first version

Editing files, a terminal, Git commits and merges, settings for the agents themselves, and use from another
computer.
