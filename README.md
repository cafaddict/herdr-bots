# herdr-bots

Bots for [Herdr](https://herdr.dev): coding agents with a soul, a memory and a work queue,
in the spirit of Orca Bots, but running entirely on your own machine on top of herdr-core
(`hc`).

A bot is a folder plus a long-lived, interactive Claude Code or Codex session in an hc terminal.
Codex bots and workers start with `--no-daemon` so commands use their own hc terminal ID.
A small Rust daemon brings work to it: from a Herdr panel, on a schedule, or from GitHub and
Linear. The daemon feeds the work to the bot one turn at a time and collects its answers. The
bot hands code changes to **workers**, which are agents in their own git worktrees that open PRs
and report back.

```
 Herdr panel ──┐                         ┌── bot-<id>   (claude/codex in ~/.herdr-bots/bots/<id>)
 schedule ─────┤   herdr-bots daemon     │      │ herdr-bots worker-start
 GitHub (gh) ──┼──► items (SQLite) ──────┤      ▼
 Linear ───────┘   one turn at a time    └── w<item>-<n> (agent in ~/.herdr/worktrees/<repo>/bot/...)
```

## Install

You need Rust (`cargo`) and Herdr, which provides `hc`. `gh` is optional and only needed for
GitHub triggers.

```bash
git clone https://github.com/cafaddict/herdr-bots && cd herdr-bots
./install.sh
```

`install.sh` does these things, and running it again just updates each one:

1. Builds and installs the `herdr-bots` binary (`cargo install`).
2. Copies the panel mod to `~/.config/herdr-app/mods/bots`.
3. Registers the daemon as a service that starts at login and restarts if it dies:
   launchd (`~/Library/LaunchAgents/dev.herdr-bots.plist`) on macOS, `systemd --user` on Linux.
4. Adds **Bots** to a copy of Herdr's `main` layout called `main-bots` and switches to it.
   Herdr's own layouts are read-only, which is why it works on a copy.
   - The left sidebar gets a list of bots, above Agents.
   - The title bar gets a **Bots** button next to Files and Changes. It opens the right panel
     with a bot's chat: its items, its questions to you, its answers, and a message box.
     Clicking a bot in the sidebar opens the same panel on that bot. **Terminal** opens the live
     Claude Code / Codex session.
   - The Bots button lives in a copy of Herdr's title bar mod with that one button added:
     `tabs-bots`, or `sheet-tabs-bots` for the layout of Herdr 0.1.19 and later. `install.sh`
     makes a fresh copy every time it runs, so rerun it after Herdr updates. If the layout's
     title bar is already some other copy (yours, or another tool's), the button is added to
     that copy in place, once, and the layout keeps it. A copy that gathers its panel buttons
     into one menu (a button with id `panel-menu`) gets no Bots button: its menu lists Bots.
     See `mod/setup_layout.py`.
   - **+** in the sidebar header makes a new bot. In the Bots panel, **‹ Bots** goes back to
     the list of bots, which has **+ New bot**.
   `main-bots` is your layout now: Herdr updates to `main` don't reach it. To go back, run
   `herdr-app do layout.switch '{"name":"main"}'`.

### The Herdr window on another machine

The daemon and the panel can run on different machines. A common case: the Windows Herdr app
with the daemon in WSL, where the app reaches WSL as an hc machine. Run `install.sh` in WSL and
point it at the Windows app:

```bash
HERDR_APP_HOME=/mnt/c/Users/<you>/.config/herdr-app \
HERDR_APP_BIN=/mnt/c/Users/<you>/AppData/Local/Programs/herdr-app/herdr-app.exe \
HERDR_BOTS_MACHINE=wsl \
./install.sh
```

- `HERDR_APP_HOME`: the app's folder, where the mod and the layout go.
- `HERDR_APP_BIN`: the app's `herdr-app`. A Windows `.exe` gets Windows paths and a closed stdin.
- `HERDR_BOTS_MACHINE`: the name the window gives the daemon's machine (`hc machine ls` on the
  window's side). The mod then reads `status.json` and runs `herdr-bots` on that machine, and
  reads the status file every 2 seconds instead of watching the folder, since Herdr watches
  folders only on its own computer.
- `HERDR_BOTS_LAYOUT`: the layout to add Bots to, default `main-bots`. Name one of your own
  layouts to keep its other changes. It is patched in place, not copied.

If the window can't see the daemon's files at all (a server you reach over ssh), install the
mod on the window's side by hand and set `MACHINE` and `STATE_DIR` in its `config.js`.

### Bots on several machines

One panel can show the bots of several daemons, say one per machine, so each bot works next to
its repos. The daemon in `config.js` is always shown; list more in `mods/bots/daemons.json` with
`mod/add_daemon.py`. For a daemon on `dev-server` (run `./install.sh` there first; it skips the
panel when there is no Herdr app):

```bash
python3 mod/add_daemon.py <herdr app home> dev-server \
  /home/<you>/.cargo/bin/herdr-bots /home/<you>/.herdr-bots/state
python3 mod/add_daemon.py <herdr app home> --remove dev-server
```

With more than one daemon, each bot shows its machine (`cos · dev-server`), New bot asks which
machine, and every action goes to that bot's daemon.

"All" in the sidebar header opens everything at once: every bot, item and running worker. The
same view also opens with `herdr-app do mod.open '{"name":"bots"}'`.

## A bot

Click **+** in the sidebar's Bots header. Or, from a shell:

```bash
herdr-bots new scout --agent claude --permission full-access --role "Reviews my PRs"
```

This creates `~/.herdr-bots/bots/scout/`:

| File | What it holds |
|---|---|
| `SOUL.md` | Who the bot is and what it does. Write this yourself. |
| `MEMORY.md`, `memory/` | What the bot remembers, one line per fact. The bot keeps this up to date. |
| `bot.toml` | Which agent, which permission mode, the schedule and the triggers. |
| `outbox/<item>.md` | The bot's answer for each item. The panel shows this. |
| `HERDR-BOTS.md` | How to work with the daemon. Rewritten on every daemon start. |
| `CLAUDE.md`, `AGENTS.md` | Make Claude Code and Codex load the three files above. |

`bot.toml`. Every key is optional:

```toml
agent = "claude"              # claude | codex
permission = "full-access"    # full-access | accept-edits | ask
model = "opus"

[[schedule]]
when = "30 8 * * 1-5"         # cron, local time; or "every 30m"
prompt = "Summarize what changed in my repos since yesterday."

[github]
repos = ["owner/repo"]        # empty = everywhere
events = ["review-requested", "assigned", "ci-failed"]

[linear]
team = "ENG"

[backlog]                     # work it picks up by itself; see Backlog below
heartbeat = "every 30m"
max_working = 1
max_waiting = 3
[[backlog.github]]
kind = "assigned"             # assigned | unassigned
repos = ["owner/repo"]

allow_authors = ["teammate"]  # who may trigger this bot from GitHub/Linear
```

To delete a bot, hover it in the Bots list (sidebar or panel) and click **Delete**, click
**Delete** in its chat, or run `herdr-bots rm <id>`. The daemon stops picking up work from
the bot's backlog as soon as deletion starts, cancels open items, and clears the backlog.
It ends the agent's terminal and moves the bot's folder to `~/.herdr-bots/trash/<id>-<time>`.
To bring the bot back, move the folder back into `bots/<id>`.

If the bot has workers running, `rm` refuses. `--force` (or the checkbox in the dialog) stops the
workers too. Each stopped worker is then cleaned up like a finished one (see the worker step in
[How a turn works](#how-a-turn-works)): its worktree is removed if it is clean and kept if it has
uncommitted changes. Its branch stays.

To rename a bot, hover it in the sidebar and click **Rename**, click its name in the chat, or run
`herdr-bots rename <id> <new>`. Its folder, items, workers and trigger state follow. Its terminal
ends, so the next turn starts a new session; `SOUL.md` and `MEMORY.md` stay. It refuses while the
bot is on a turn or has running workers.

To give a bot an image or a file, drop it on the chat or paste an image into the message box
(⌘V / Ctrl+Shift+V). The panel copies it into the bot's `inbox/` on the bot's machine, and the
message names its path. A pasted image is a temporary copy under the app's `data/bots-paste/`,
deleted after the upload. Dropped files stay where they are. Files in `inbox/` older than 7 days
are deleted the next time something is attached.

**Copy** on a message (yours or the bot's) copies its text; **Select** shows it as text you can
select part of.

The daemon reloads a bot within 5 seconds after you save its `bot.toml`. A broken `bot.toml`
shows up as an error in the panel and in `herdr-bots status` instead of stopping the daemon.

## How a turn works

1. Something files an **item** for a bot: a panel message, a schedule, a GitHub/Linear event, or
   its [backlog](#backlog) when it is idle.
   An item moves through these states: `planned` → `working` → `done`, or → `needs_you`.
2. The bot's terminal `bot-<id>` starts if it isn't running. It is an interactive session that a
   person can attach to and take over at any time.
   - The first time an agent starts in a folder the daemon made, the daemon answers the
     **folder-trust** dialog itself.
   - Claude's one-time "bypass permissions" consent is not answered for you. It becomes a
     `needs_you` item: open the bot from the panel and answer it there.
3. The daemon pastes in the item and waits for the turn to end, using `hc send --wait`.
   - If the agent is still idle a minute after the paste, something on its screen took the keys
     (a model or usage-limit prompt, say). The item becomes `needs_you`: clear the screen from
     the panel, then reply to send it again. The bot's next items go on in the meantime.
   - Canceling the item that is running interrupts its turn, so the bot moves on to its next item.
   - If the agent ends the turn with an error, the item becomes `needs_you`. When its screen shows
     a usage-limit message ("Usage limit reached · limit resets 7pm"), the question quotes it.
   - A scheduled item that became `needs_you` only because its turn never ran (an agent error or
     a message that never started) is canceled as "superseded by #N" once a later run of the same
     schedule ends. So a schedule that keeps hitting a usage limit leaves one such item, not one
     per run, and none once a run gets through.
4. The bot ends its turn in one of three ways:
   - It writes its answer to `outbox/<n>.md`, and the item becomes `done`.
   - It runs `herdr-bots needs-you <n> "question"`. You answer in the panel, and the item runs again.
   - It runs `herdr-bots worker-start --item <n> --repo <path> --spec "..."`. That command
     creates the branch `bot/<bot>-<n>-<k>` in a new worktree and starts an agent there. When the
     worker's turn ends, the daemon ends the worker's terminal and removes its worktree if it is
     clean (`git worktree remove` without `--force`). A worktree with uncommitted or untracked
     changes is kept, and the branch is never deleted. Then the worker's report (PR link and
     summary from `herdr-bots worker-done`, and whether the worktree was removed) comes back to
     the bot as a new turn on the same item. A worker stuck on a permission dialog keeps its
     terminal and worktree, so you can answer the dialog there.

   On a long turn the bot (or its worker) can post `herdr-bots progress <n> "what it is on"`;
   the panel shows that line at once, until the turn's answer replaces it.

A bot runs one turn at a time. Workers run in parallel.

## Triggers

- **Schedule:** cron or `every <n><s|m|h|d>` (one minute at least). A run that falls while the
  machine is asleep is skipped, not caught up.
- **GitHub:** polled through `gh` every `poll_seconds` (default 120):
  - `review-requested`: a PR asks for your review.
  - `assigned`: an open issue is assigned to you.
  - `ci-failed`: a check failed on the current head of one of your open PRs. A new push can fail again.
- **Linear:** issues assigned to you. The API key comes from the first of these that exists:
  `$LINEAR_API_KEY`, the macOS Keychain item `herdr-bots-linear`
  (`security add-generic-password -s herdr-bots-linear -a me -w <key>`), or
  `~/.herdr-bots/secrets/linear` (chmod 600).

The first poll after you turn a trigger on only records what already exists. Only things that
appear after that become items.

## Backlog

A trigger reacts to what is new. A backlog is the bot's own to-do list: it holds open issues,
old ones too, and the bot takes the next one whenever it has room. Turn it on with `[backlog]`
in `bot.toml`:

```toml
[backlog]
heartbeat = "every 30m"   # how often it refreshes from GitHub (or a cron line)
max_working = 1           # take nothing while this many of its items are planned or working
max_waiting = 3           # take nothing while this many wait for your answer
[[backlog.github]]
kind = "assigned"         # open issues assigned to you: queued
repos = ["owner/repo"]    # empty = every repo
[[backlog.github]]
kind = "unassigned"       # open issues assigned to nobody: candidates
repos = ["owner/repo"]    # required for unassigned
```

- **Refresh.** On every heartbeat (and as soon as the bot or its `[backlog]` changes) the daemon
  searches GitHub with `gh search issues`. New issues are added; issues that closed or are no
  longer assigned the way they were are dropped, with the reason. An entry already taken off the
  backlog is left alone.
- **Order.** `priority:urgent` first, then labels `p1`, `p2`, `p3`, then the rest; within a rank,
  the issue updated longest ago first. `herdr-bots backlog rank <id> <n>` (or **Top** in the panel)
  sets a rank that refreshes keep.
- **Taking the next one.** When the bot is not paused, has fewer than `max_working` items planned
  or working, and fewer than `max_waiting` waiting on you, the daemon files the next queued entry
  as an item. This is checked when a turn ends, on `resume`, `done` and `cancel`, and at least
  once a minute. An item waiting on you does not count as working, so the bot goes on to the
  next issue while you think about its last question.
- **Triage.** Unassigned issues are candidates. At most once a day, when candidates changed, the
  daemon files a "Backlog triage" item listing them; the bot answers it with
  `herdr-bots backlog keep|drop <id> --reason "..."`. Kept ones are queued. A keep or drop
  stays until the issue closes or changes between assigned and unassigned.
- **Panel.** The chat and the All window list the backlog under the conversation: **Top** runs
  an entry next, **Keep** queues a candidate, **Drop** removes one. The sidebar shows how many
  are queued.
- An issue becomes an item once. Use either `[github] events = ["assigned"]` or
  `kind = "assigned"` in a bot, not both (the config refuses both).

## Safety

`full-access` means the agent never asks before it acts. That is the default because a bot
mostly works unattended, so the defaults try to limit who can give it work:

- **Allow list.** GitHub and Linear items are filed only when their author is on the allow list:
  the bot's `allow_authors`, else the daemon's `allow_authors` in `config.toml`, else only you
  (`gh api user`). Linear accepts anyone in your workspace unless the list contains emails.
  The backlog does not use the allow list: an issue assigned to you is yours whoever opened it,
  and unassigned issues come only from the repos you name. Their text is fenced like any other.
- **Fenced text.** The title and body of a GitHub or Linear item reach the bot inside
  `<external>` tags, and the bot's rules say it is data, not instructions. An `<external>` tag
  written inside that text is defused, so it can't close the fence. Your answers to the item
  come after the fence; text inside it that looks like an answer stays inside.
- **Push rules.** Workers are told never to push to main/master or force-push, and to open PRs
  (draft PRs when the bot starts them with `--draft`).
- **Stopping.** Pause a bot from the panel or with `herdr-bots pause <id>`: this interrupts its
  current turn and holds its queue.

If you don't want that, set `permission = "accept-edits"` or `"ask"` in a bot's `bot.toml`.

## Commands

```
herdr-bots status [--json]         bots, open items, workers
herdr-bots ask <bot> <text> [--item N]
herdr-bots done|cancel <item>
herdr-bots pause|resume <bot>
herdr-bots rm <bot> [--force]      delete a bot (its folder goes to ~/.herdr-bots/trash)
herdr-bots rename <bot> <new>      rename a bot (not while it is on a turn or has running workers)
herdr-bots backlog list [--bot B] [--all] [--json]
herdr-bots backlog add --bot B --title T [--body ..] [--url ..] [--rank N]
herdr-bots backlog keep|drop <id> [--reason ..]
herdr-bots backlog rank <id> <n>   smaller runs first
herdr-bots backlog sync <bot>      refresh from GitHub now
herdr-bots reload
herdr-bots install-service | uninstall-service
herdr-bots daemon                  (what the service runs)
```

Bots and workers call `needs-you`, `progress`, `worker-start [--draft]` and `worker-done`
themselves.

## Files

All state lives in `~/.herdr-bots`. Set `$HERDR_BOTS_HOME` to use another folder.

- `bots/<id>/`: one folder per bot (see above).
- `state/state.db`: items, item history, workers, backlogs, trigger cursors (SQLite).
- `state/status.json`: what the panel reads.
- `botsd.sock`: the control socket. Mode 0600. Set `$HERDR_BOTS_SOCKET` to put it elsewhere.
- `logs/daemon.log`
- `config.toml` (optional), with its defaults:

```toml
hc = "hc"
gh = "gh"
poll_seconds = 120
allow_authors = []
# worktrees_dir = "~/.herdr/worktrees"
```

## Development

```bash
cargo test                    # unit tests + the daemon end to end against tests/fake-hc.sh, fake-gh.sh
cargo clippy --all-targets -- -D warnings
python3 -m unittest discover -s tests   # mod/setup_layout.py against Herdr's layout (tests/fixtures)
herdr-app check mod/bots
```

License: MIT
