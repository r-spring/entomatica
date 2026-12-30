# Entomatica command reference

A board of interactive agent sessions that needs no editor. The Rust command keeps a shared task queue, starts each task's agent where you can watch it and type, and lets you close and reopen the board while the sessions go on. It needs neither an editor nor a Node installation. An editor is one optional place to show the board, and one optional place to run a task.

Website: https://entomati.ca · Contributing: [CONTRIBUTING.md](../CONTRIBUTING.md) · License: GPL-3.0-only

## Live board

Run `entomatica watch` in an initialized project or choose **Entomatica: Open Live Terminal Board** in VS Code. The Rust view opens beside your work. It shows tasks asking for input first, then running, review, queued and done. A wide terminal shows the selected task alongside the list. A narrow terminal uses Enter to switch panes.

- Use the arrow keys to change tasks and lanes. Press **/** to search titles, prompts, IDs, providers and models. Enter applies the search, Esc clears it.
- Press **n** to compose a queued task. Tab changes agent, F2 switches between the project and a worktree. Esc keeps the draft until the board closes. Enter queues without starting.
- Press **Enter** to inspect a task. Scroll with arrows or Page Up/Down. **v** shows the full record, **d** shows changes, **s** starts and **a** attaches to a held session. Start and attach ask first and use the foreground terminal.
- Press **q** or Ctrl+C to leave the board. Sessions keep running. For a static snapshot use `entomatica list`.

The VS Code board has fourteen layouts. In a wide editor, the status counters in the standard toolbar jump through matching tasks without clearing your filters.

## Build and install

Download prebuilt binaries (`entomatica`, `entomatica-claude`, `entomatica-codex`, `entomatica-grok` for Windows x64, Linux x64, and Linux arm64) and `entomatica.vsix` from GitHub Releases when a version is tagged, or build and install locally from source. Building locally requires Rust 1.89 or newer, the Visual Studio C++ build tools on Windows, and a C compiler (`gcc` / `build-essential` on Debian/Ubuntu) on Linux. From this folder:

```sh
cargo install --path . --locked
```

This compiles a release build and copies four programs into Cargo's own folder, `~/.cargo/bin`, which a normal Rust installation has already put on the PATH: `entomatica`, the command; `entomatica-claude`, which only Claude Code's editor panel runs; `entomatica-codex`, which only the Codex extension runs once connected; and `entomatica-grok`, which only the Grok panel relay runs once connected (see "In an editor's panel"). No board exists until you run `init`.

- Update: run the same command again after pulling or changing the source. Close any terminal that is running `entomatica` first, and end held sessions, because Windows will not replace a program in use.
- Check: `entomatica --version`.
- Remove: `cargo uninstall entomatica`.

## In VS Code

`clients/vscode` is an optional board for the command, in VS Code or VSCodium's sidebar or an editor tab. It shows the board in fourteen layouts with themes, adds and edits tasks, starts each one where the task says it opens, and shows held sessions in ordinary terminals. Install the command first, then from `clients/vscode`:

```sh
npm run install-local
```

Or package `entomatica.vsix` with `npm run package` and install it directly into VS Code or VSCodium:

```sh
code --install-extension entomatica.vsix --force
# or on VSCodium:
codium --install-extension entomatica.vsix --force
```

Click the Entomatica button (two stacked diamonds) in the activity bar. The [extension guide](vscode.md) covers the rest.

## Clients

A client keeps one `entomatica follow` running instead of asking for `list --json` over and over. It prints one JSON line per change, each starting with its `type`: `hello` first, then `board` (the same snapshot as `list --json`, and whether the board is trusted), `events` (the latest 400 first, or `--events N`), `prefs`, `look`, `accounts`, `limits` (the rows of `account limits --json`), `usage` (the rows of `account usage --json`), and `screen` for the held sessions the client names with `{"type":"watch","ids":[3,4],"lines":40}` on its input. `{"type":"refresh"}` asks for the board again. `{"type":"detail","ids":[3]}` names the tasks a client has open, and a `detail` line then comes for each, and again when it changes: its newest prompts with the start of each answer, what its sessions used and wrote, its own to-do list, its checks with their results, and how its last Finish went. `show ID --json` gives the same in full. An `agents` line gives the agents a task's session started, by task (`id`): all of them the first time (`reset`), then those that changed and the ids of those `gone`. `{"type":"agent_open","open":[{"id":3,"agent":"a1b2"}]}` names the agents whose records a client shows, and `agent_log` lines then give each one's last page (`how` is `start`) and what is added to it (`more`). `agent_before` with `o`, the `from` of the page before, asks for an earlier page, and `agent_entry` with an entry's `o` and `i` for all of one that came cut. A commit reaches the client within about 150 ms, and the feed only reads. It ends when its input closes. `look` keeps one JSON object in `~/.entomatica/look.json`, the colours and layout every board and client shares: `look --set-file F` replaces it and `look --reset` removes it. `look parts` lists every part of the board that can be shown, hidden or set (each button, mark, section, color and size) with how it is set now, and `--json` gives the same to a program. `look set card.age off open.work collapsed` sets some, `look get ID` reads one and `look unset ID` puts one back. A value that does not fit is refused. The list is `clients/vscode/media/board/parts.json`, which the board's Settings page draws from as well, so each has a row there. A session may set all but `open.subtasks`, which decides whether you see the agents and subtasks at work. `pref` keeps a client's small settings for one board in that board, under names that start with `ui.`: `pref ui.pins --value "[1,2]"`, `pref ui.pins`, `pref ui.pins --clear`, and `pref` alone for all of them.

## Where to start

In an **external** terminal, change to a test folder. The first example opens a plain interactive shell so you can try it without an agent account.

```sh
entomatica init 2
entomatica add "Check the first terminal"
entomatica add "Check the second terminal"
entomatica watch
```

Open two more terminals in the same folder. Run this once in each (using `pwsh -NoProfile` in place of `bash` on Windows):

```sh
entomatica run next -- bash
```

Each shell gets its own task. Press **Ctrl+C** in the watch window and reopen it with **watch**. The shells keep running. Type **exit** in one shell. Its task should move to Review. Verify its work and use `done ID` to mark it complete.

## A task that starts its own agent

A task can name a provider. Then `start` needs no program: the command starts that provider's own program with the task's prompt, model, effort, account and permission.

```sh
entomatica add --worktree --provider claude --place held --prompt "Review the navigation" "Navigation"
entomatica start next
```

- `--provider` is `claude`, `codex`, `grok` or `antigravity`. The program is found by its full path on the PATH, then in the provider's usual install folder. It keeps its own sign-in, permissions and costs.
- `--model` is the provider's own id for a model, or a short name such as `opus` or `sol`. See "Which models a provider has" below.
- `--permission` is `ask`, `edits`, `auto`, `bypass` or `plan`, turned into each provider's own words. Left out, the provider's own setting applies. For Codex, `edits` is its Ask for approval, which brings every approval to you, and `auto` is its Approve for me, where Codex's own reviewer answers the approvals it judges safe. A session cannot give a task `bypass` unless the user gave it to that session. A Claude task set to `bypass` never runs with less: in a Claude panel that does not allow the mode it does not start, and its timeline says why. In a terminal, a Claude task in another mode can be put in Bypass permissions later with Shift+Tab, once its sign-in has accepted Claude Code's own warning about that mode. Claude Code then no longer holds back edits and commands in Plan in that session, so a task that starts in Plan is not offered it.
- `--ultracode on` has a Claude task's sessions run dynamic workflows, many agents in parallel, which use far more of the account's limits. With `off` they run none by themselves, whatever your own Claude settings say. Left out, those settings apply, and `edit ID --ultracode ''` goes back to them. It is Claude Code's own setting, passed to that one session, and it leaves the effort as it is (Claude Code 2.1.284 or later). It works on models that take the effort `xhigh`. Only you can set it, and a task moved to another provider loses it.
- `--goal` starts a Codex or Antigravity task in Goal mode: the agent keeps working until what the prompt asks for is done. A Codex task needs `--place panel`. Its prompt becomes the conversation's goal in Codex; for one over 4,000 characters the goal is to complete the task in the first message. An Antigravity task's prompt is sent with `/goal` in front.
- `--swarm` is for Antigravity alone. The prompt is sent with `/swarm` in front, so that it coordinates named workers and a verifier. It goes together with `--goal`. Only a new conversation starts in either. `edit ID --no-goal` and `edit ID --no-swarm` take them off, and a task moved to a provider without them loses them.
- `--agy-planner`, `--agy-planner-effort`, `--agy-executor` and `--agy-executor-effort` set the model and the effort of the Planner and the Executor of Antigravity's Orchestrator, on its models (`gemini-pro-orchestrator` and the ids that start with it), where `--effort` is not used. What you leave out on `add` stays Antigravity's own choice. `edit` changes only the ones you give, an empty value clears one, and `--no-agy-orchestrator` clears them all.
- `--account NAME` runs the task on one of your other sign-ins with that provider. See "Sign-ins" below. A task with an account does not use an API key that happens to be in the environment.
- `--prompt` or `--prompt-file` is sent once, when the conversation starts. Starting the task again resumes the same conversation without sending it twice. `requeue ID --fresh` makes the next start a new conversation. A Claude conversation that closed before its first prompt was never saved, so the next start opens a new one by itself.

### Where a session opens

`--place` decides, and `edit ID --place ...` changes it between sessions.

| Place | What happens | Ends when |
|---|---|---|
| `terminal` (the default) | The agent runs in the terminal that ran `start` or `run`. | That terminal closes. |
| `held` | A separate copy of the command holds the session's terminal. `start` shows it. **Ctrl+]** leaves it running. `attach ID` shows it again from any terminal, with what is on the screen. | The agent exits, or you run `stop ID`. Closing the terminal or the editor does not end it. |
| `panel` | The task waits, for up to two minutes, for an editor to open it in the provider's own panel: Claude Code's, Codex's, Antigravity's or Grok's. | The panel conversation closes. |

`type ID --text ... --enter` types into a held session from anywhere, and sends a conversation in Claude's panel its next message once its turn is over. `screen ID` reads a held session's terminal as text (its last 60 lines, or `--lines N`), and `stop ID` ends it. A held session is one visible process per task: `list` shows it, and nothing runs that the board does not show. There is no network port. A holder listens on a local pipe with a name and key that only the board file holds.

### In an editor's panel

Claude Code's extension can start its panel conversations through a program you name in its `claudeCode.claudeProcessWrapper` setting. Set it to the full path of `entomatica-claude` and a `panel` task is adopted by the next Claude panel conversation opened in that project: it runs in the task's folder, on the task's account, with the task's prompt, and reports to the board. Every other panel conversation passes straight through. The sidebar's **Connect Claude's Panel** command, or the switch **Claude's panel** in its Settings, writes the setting after asking, and keeps an earlier wrapper running behind it. It names a copy, kept with a copy of the command in `~/.entomatica/bin`, which the sidebar brings up to date after an update. **Disconnect Claude's Panel** puts the setting back.

A panel start needs a one-time key that the command keeps in your own folder, outside the project. A board file that arrives with a repository cannot make a panel conversation run anything.

In the VS Code client, Codex's panel (since 0.15.0, through `entomatica-codex`), Antigravity's panel (since 0.13.0, through the editor window) and Grok's panel (since 0.22.0, gated behind the command version) are also wired up; see below for how each behaves. None has been run against the real provider panels yet. The Grok extension shows only the conversations it opened itself, so a Grok task that has no conversation yet is not started in its panel: open it in a terminal instead. Codex's extension keeps one setting for its program (`chatgpt.cliExecutable`), shared by every VS Code profile. The original Entomatical app and this one can share it since the command after 0.28.0: whichever wrote the setting last, both relays run.

### What the board hears from a session

Claude Code and Codex are given hooks for the one session, on the command line. Nothing is written into either provider's own folders. Through them the board shows whether a session is working, has asked you something, or has ended its turn, with one line of what it last said. Only a prompt the session cannot go on without counts as asking you: a question with choices to pick from, a plan to approve, a permission. Its task is under Needs you. A turn that has ended is in Review, also when its last words are a question, such as whether to merge the work. `wait --ids 3,4` returns when a task needs attention or ends. Codex asks you to trust its hook the first time. That question is yours to answer. Grok reports nothing, so its tasks show Running until they exit.

Antigravity has no hooks that can be given for one session, so its task is followed another way since 0.11.0. The process that owns the session reads the record Antigravity itself keeps of that conversation, a `transcript.jsonl` under `~/.gemini/antigravity-cli`, every half second while the session lasts, and tells the board what it says: each prompt, each tool, the reply that ended a turn, an error. It only reads: no hook is registered, no database is opened, nothing is written there. A new conversation is known by its first prompt, which must be the one the board sent, recorded within two minutes of the start, with no other record and no other task that could be meant. Then it is followed, and when that still holds at the end of the two minutes or of the session it becomes the task's own conversation, which the next start resumes. When the record cannot be told, the task's timeline says so once and the board shows Running, as before. What this does not give: the files a tool wrote, and a question asked in Antigravity's own interface. Its sub-agents are read apart, as below.

The same reports are kept with the task, and `show ID` prints them: each prompt with the answer that ended its turn, how often each tool was used and how many calls failed, the files the session wrote, its sub-agents, and its own to-do list. `events ID` prints the record itself. There the report of a tool call says what the call was about (`about`, up to 80 characters with secrets masked), and that of a shell command what it was for (`did`: `read`, `edit`, `test`, `git` or `run`), which the timelines in the sidebar draw. `search WORDS` finds tasks by what was asked and answered, and the project's handoff docs that hold the words. All of this comes from the hooks. The conversation file of a task is read as well, never written, for its title, how full its context is, its sub-agents and whether its last turn was interrupted.

Since 0.5.0 `show ID` also prints a timeline: what the session did, one line a step, in plain words (`Prompt: …`, `Checking git status`, `running tests (pass)`, `Finished turn: …`). Steps of one kind that follow each other are one line with a count, `Edit ×5`. A sub-agent's steps are left out, the last 80 lines are kept, and anything that looks like a credential is masked before a line is stored. A task whose session ended its turn with some of its own to-do list still open says so, and the snapshot carries the number as `open_todos`: such a session may have stopped early.

Since 0.7.0 a task remembers whether somebody typed its title. `add` with no title takes the first line of the prompt that has words, and `add --untitled "Title"` says that the title given was not typed. A Claude task nobody named starts without a name and takes the title Claude Code gives its conversation: the one you give it there, or else the one Claude Code makes after the first reply. The board reads it from the conversation's own file, the one the session's hook names, when a prompt is given and when a turn ends. It writes nothing there. A title somebody typed, with `add` or `edit --title`, never changes this way. `list --json` and `show ID --json` say `named`.

The board also says what it notices, on `list` and to clients as a task's `flag`, and does nothing more than say it:

| Flag | What it means |
|---|---|
| `quiet` | The session has reported nothing for ten minutes while at work, or for a minute since it started. One that never reported may be waiting at a question of its own, such as whether to trust the folder. Look at its terminal. |
| `limited` | The turn stopped at a usage limit. The task's line says which, and when the provider says it resets. Nothing moves the task by itself: `continue ID --next` carries it on with another sign-in when you ask. The stop is also kept for the sign-in: see below. |
| `billing` | The turn stopped because the account cannot be billed: a subscription past due, a payment that failed, credit used up. Waiting does not mend it, so it is not called a limit. Only a turn that stops this way is read; a program that fails to start for the same reason is not. |

A session is told at its start which board commands it may use: `list`, `show`, `screen`, `add --parent self`, `send`, `receive`, `wait`, `handoffs`, `reference`, and, where it may open subtasks, `consult`. Typing into a session, attaching to one, stopping one and `trust` are the user's alone. `send` types a message into a held session that is at its prompt. A session that is busy or asking you something gets the message left for it instead, so that no stray Enter answers a question meant for you. When a task reads a message another session left it, that session is told so, with the message's first line.

### The agents a session starts

`agents ID` prints every agent the task's session started, the agents those started, and so on, with the task's subtasks and their agents: one tree. `agents ID AGENT` prints all that one agent was told, said, thought, ran and got back. Both work the same for Claude, Codex, Grok and Antigravity, whatever the model. `--json` gives either as data.

It is all read from the records each provider's own program writes as its agents work: Claude Code's `subagents` folder beside the conversation, workflows included; the rollout of each Codex thread, which names its parent; Grok's `subagents` folders and the sessions they name; and Antigravity's transcripts. Those files are only read. No hook, message or request reaches a session or an agent for this, and no provider's database is opened.

An agent is `running`, `completed`, `failed`, `interrupted`, or `quiet`: at work by its record, which has had nothing new for 15 minutes, with no agent of its own at work. One whose record was already long when first read has no count of steps. Two things are not there to read: Codex encrypts the messages its agents send each other, and Claude Code may keep a thought without its words. 

A provider's program that a session, or one of its agents, runs as a plain command is in the tree too, marked `cli` in `--json`: `codex exec`, `claude -p`, `grok -p`, `agy --print`, `gemini -p`, `copilot -p`, `opencode run` and `cursor-agent -p`. It is known by the command line in the session's record, so nothing is hooked or started for it. Its model is the one the command named, and its state is that of the whole command. `agents ID AGENT` prints what it was asked, the command, and the end of its output. One that a script started, which the session's record does not name, is taken from the processes below. Codex may name a command only once it has ended. Of a record that was already long when first read, the last 256 MB of a session's own are looked through (32 MB for `follow`), and of an agent's the last 8 MB while its task runs and 1 MB after.

### The processes a session starts

`processes ID` prints every process that the newest session of a task started, and those they started, as a tree: what each does in a few words, its program, number, time and exit code. It shows what runs now; `--all` adds what has ended. `--json` gives one object: `watched` (false when there is no record), `shared`, and `processes`, each with `id`, `parent`, `pid`, `program`, `kind`, `doing`, `command`, `state` (`running`, `ended`, or `unknown` when it ended after its recorder did), `started` and `ended` in milliseconds, `exit` and `shared`. A `kind` is `asks` (a question to a provider's model), `provider`, `test`, `build`, `server`, `git`, `install`, `mcp`, `browser`, `search`, `script`, `shell`, `session` (another task's session, whose processes are that task's) or `other`.

The program that lives beside each session records them, in a terminal, held, and in all four panels, with no board open. It asks no provider, starts nothing and never stops a process.

- **Cost.** On Windows the system tells it of each start and end, so an idle session costs no processor time and even a very short process is seen. On Linux it looks at the session's own processes every quarter of a second while they change and every two seconds when they do not, so a very short one can be missed, and exit codes are not known there.
- **The record** is `.entomatica/processes/TASK-ATTEMPT.jsonl`, one line for each start (`"e":"start"`) and end (`"e":"end"`), which another program can follow as it grows. A second start line with the same `id` replaces the first, and `"e":"drop"` takes one back. Past 4 MB it starts anew with what still runs, and the part before is kept beside it as `.old.jsonl`. Command lines are cut at 2,000 characters, and values that look like secrets are hidden before they are written.
- **Panels of Codex, Grok and Antigravity** run several conversations in one server. A process there is a task's own when it runs a command that the task's conversation asked for, and so is all that it starts. What the server had started before is marked `shared`. A command that ends within a few hundredths of a second, or that the server runs under another command line, is not seen.
- **Left out:** the board's own hooks, and Windows' console helpers. On Windows a program that asks to leave its parent's job is not seen.

`follow` sends them as `processes` lines, only for the tasks a client names in `{"type":"processes","ids":[…]}`, and only what changed.

### Asking a model of another provider

`consult --provider P --prompt-file FILE [TITLE]`, from a task's session, opens a subtask on that provider, starts it held, waits for its answer and prints it. The user sees it as a card, and can open or stop it like any other. `--model`, `--effort`, `--account` and `--permission` are as for `add`; with no permission named it has its parent's, or, where that provider has no such permission, the widest one that is no wider. It works in the project folder, not in its parent's worktree. Once it has answered, its session is ended and the task is marked done; `--keep` leaves it open.

It waits 540 seconds, or `--timeout S`. It exits with 0 and the answer, 1 when the task ended with no answer the board could read, 2 when it is still at work, and 3 when it waits for something only the user can answer. After 2 or 3, or when the command was cut off, `consult --again ID` goes on waiting for the same task and sends nothing.

### Sign-ins

A provider's program keeps a sign-in in a folder: `~/.claude`, `~/.codex` or `~/.grok` by default. A task with no account runs on that one. Antigravity has one sign-in for the whole computer.

More sign-ins are more folders, and `account list` shows every one a task can run on:

- Each folder inside `~/.claude-accounts`, `~/.codex-accounts` and `~/.grok-accounts` is found by looking and goes by its folder's name. So is each folder inside `~/.entomatica/sign-ins/claude`, `.../codex` and `.../grok`, which comes first when two have one name. Only the folders' names are read. A name that ends in `.lock` or starts with a dot is not a sign-in, and neither is one with characters an account's name cannot have.
- `entomatica account add NAME --provider P --dir FOLDER` names a sign-in kept anywhere else, or gives a found one another name. `account remove` forgets a name you gave. A found folder is listed for as long as it is there.

The command points the program at the folder and never writes inside it. It reads there only the file of a conversation that belongs to a task, Grok's list of models, and the address of the account in Grok's sign-in file and Antigravity's newest logs. Keys are never kept, shown or sent.

Adding, signing in and out, ordering and removing are yours alone, as `account sync` is. A session that asks is refused:

- `account new NAME --provider P` makes an empty folder in `~/.entomatica/sign-ins/P/`, listed from then on as NAME. A name already in use is refused.
- `account login --provider P [--account NAME]` and `account logout` run the provider's own sign-in or sign-out in the terminal you are in (`claude auth login`, `codex login`, `grok login`, `agy login`, and the same with `logout`), for that sign-in or else the provider's own. Claude is given the address when the folder is named for one. The program is then asked who is signed in, and that is shown. `--pause` waits for Enter at the end, for a client that opens a terminal just for this.
- `account move --provider P (--account NAME | --own) (--up | --down)` puts a sign-in earlier or later among its provider's. The order is kept by folder in `~/.entomatica/sign-in-order.json`, and both lists follow it.
- `account remove NAME --provider P` on a folder `account new` made moves it whole to `~/.entomatica/removed/`, with its conversations, and says where. It is refused while the last reading says somebody is signed in there: sign it out first. A folder found anywhere else is never moved.

`entomatica account sync` asks each sign-in's own program who is signed in and how much of each allowance is used, and keeps the answers in `~/.entomatica/usage/`. Only you can run it, and the command has no timer of its own: a client may run it for you. No prompt is sent and no model is called:

| Provider | Who is signed in | How much is used |
|---|---|---|
| Claude Code | `claude auth status` | the `get_usage` control request its own panel uses: five hours, the week, and the week of a model that has its own |
| Codex | `account/read` from its app-server | `account/rateLimits/read` |
| Grok | not asked: only that it answered | `_x.ai/billing` over its agent protocol: the week |
| Antigravity | not asked: only that it answered | `agy usage --json`: each group of models and its windows |

`--provider P` asks one provider's sign-ins, `--account NAME` one sign-in, and `--fresh SECONDS` leaves alone any that was asked less than that long ago. `account list` then shows each sign-in with its address and plan and, for each allowance, how much is used and when it starts again. `account usage --json` gives a client each sign-in's `provider`, `dir`, `accounts` (the names it goes by), `default` (whether a task with no account would run on it from here), `signed_in`, `email`, `plan`, `windows` (each with `minutes`, `used` from 0 to 100, `resets` in seconds since 1970, and `of` when it counts one model or group), `at` (when the allowances were read), `asked`, `error` and `missing` (its program is not installed).

A sign-in where nobody is signed in stays on the list and says so. Nothing is refused because of a reading, unless you turned on strict limits for the board with `entomatica pref ui.limits.strict --value true`. `start ID --anyway` then still starts one.

### A sign-in that was seen at a usage limit

When a turn stops at a usage limit, the stop is also kept for the sign-in it happened on, in `~/.entomatica/limits/`, so that every board on this computer sees it. It is pointed out where that sign-in is picked: `add`, `edit --account`, `continue` and `show ID` of a task that could be started say `the sign-in #3 uses was seen at a limit 2 h ago: Claude stopped at the weekly limit: resets Dec 3, 8pm`, and `account list` says it under the account. The task is added, changed or started all the same. Nothing is refused, unless strict limits are on, and nothing moves to another sign-in.

`account limits` lists the notes, and `account limits --json` gives a client each one's `provider`, `accounts` (the names that sign-in goes by), `default` (whether a task with no account would run on it from here), `text`, `at`, `task` and `project`. `account list --json` gives each account its `limit` when it has one. A note goes when a turn on that sign-in next ends as usual, at the reset it names (after a day when it names none), or when you run `account limits forget --provider P [--account NAME]`.

**Moving a task on.** `entomatica continue ID --next` queues a task whose session has ended to carry on in a new conversation on the next sign-in that can take it: the first of its provider's, in your order (`account move`), that is not the one it ran on, not the same login in another folder, has no noted stop, is not signed out, has no allowance 95% used or more that has still to start again, and is not one this task itself stopped at a limit on in the last five hours. An allowance for one model counts only when the task names that model. A sign-in nobody has asked about yet is tried. `continue ID --next --check` says as JSON where it would go (`next`) and why each other was passed over (`passed`), and changes nothing, so a session may ask it. Sending the task is yours alone, and nothing is started: that is still `start ID`. The command never moves a task by itself. The conversation is not copied: the new one starts from the handoff doc or the last answer, as any `continue` does.

It is something a session reported, apart from what `account sync` reads. The reset time is the provider's own words and is not worked out, so a note can outlive the limit until that sign-in is used again. A sign-in is told apart by the folder its provider's program keeps it in. A default folder named outright in `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or `GROK_HOME` counts apart from the same folder unnamed.

### Which models a provider has

`entomatica models sync` asks each provider's own program which models it has and keeps the answers in `~/.entomatica/models.json`. Only you can run it. The VS Code sidebar runs it for you when a form shows a provider whose list is missing or a day old, and says so on the form. No prompt is sent and no model is called: Grok and Antigravity print a list (`grok models`, `agy models`; Grok's names and efforts are read from the list its program keeps in its own folder), Codex answers `model/list` from its app-server, and Claude Code answers the control request its own panel uses. A provider that is not installed or does not answer keeps the list it had. `--provider P` asks one, and `--account A` asks as a sign-in you named.

`entomatica models` prints what is kept. `models --json` gives a client its menus: for each provider `at` (when it was asked), `account`, `models` as listed, and `choices`, each with `value` (what to store as the task's model), `id` (what it runs), `label` ("Opus 5.5"), `efforts`, `default_effort`, `ultracode` (whether a session on it can run with Ultracode), `default` and `hidden`. It also gives each provider's own settings, asked or not: `efforts` (all that its models take), `effort_names`, `permissions` (each with `value`, the word to store, `label`, the provider's name for it, and `about`, what it does), `panel_takes_permission`, false where its panel uses the mode picked there, and `ultracode`, whether any of its models can run with it. Antigravity's row also has `orchestrator`: the `planners` and `executors` its Orchestrator offers, each with `id`, `label` and `efforts`, the default planner of each Orchestrator model (`defaultPlannerFor`) and the `defaultExecutor`. Claude's choices start with its short names, each with the newest id listed under it. Antigravity lists an id for each effort, so it gets one choice a model with the efforts it takes. A name a provider decides the meaning of itself (`default`, `grok-4-latest`) is kept as listed and never offered.

Once a provider's list is kept, a task's short name starts on the newest listed id of that name, and `show ID` says which id it started as. A name the provider did not list is passed on as you typed it, with a note on the task. It is not refused, because a kept list can be old, and a provider may run a name it does not list. With no list kept, every name goes to the provider as typed.

### A task's work reaches the project folder while it goes on

Since 0.9.0 a task with its own worktree can have its work brought into the project's branch every few turns, without being finished. It is off until you turn it on. `deliver --every 3` sets it for the tasks you add from then on, and `deliver --every 0` turns it off again. A task that was already on the board is left alone, and so is a subtask, unless you opt it in with `edit ID --deliver N`. `edit ID --deliver 0` opts one out.

A delivery is the first three steps of `finish` and nothing after them. What is loose in the task's folder is committed on its branch, and a new file that looks like it holds a secret is left out and named. The project's branch is merged into the task's branch in its folder. The project folder is moved up to the task's branch by a fast-forward, which never replaces an ignored file. No checks run, nothing is pushed, the task's folder and branch stay, and its state does not change. A conflict, or uncommitted changes in the project folder to files the task changed, is a refusal that names the files and changes nothing.

`deliver ID --due` delivers only if one is due, and is what an editor runs when a turn ends. One is due when the task's turns since the last one have reached its number and nothing is writing (no turn under way, no sub-agent at work, and since 0.18.0 nothing a turn left running), or when its session has ended since. The board decides that and claims the delivery in one step, so two windows deliver once. `deliver ID` delivers now, and refuses while something is writing unless you add `--anyway`. Only you can run these: a session never delivers, and its hook only counts turns. Grok and Antigravity report no turns, so their tasks are delivered when their session ends. `list --json` says `deliver`, `delivery_due` and `delivery`, the last one's outcome, for a task, and since 0.10.0 `delivery_waits`: why one that its turns make due is held back.

### Background work after a turn ends

Since 0.18.0 a Claude turn that ends while work it started still runs is not called ended. When its last word asks you nothing and Claude Code lists background commands still running, or sub-agents of the session are still at work, the task stays in Running, and its line says what it waits on: `Waiting on 2 background commands and 1 sub-agent`. A watcher (Claude Code's `monitor`) keeps nothing, and a question is shown at once as before. The task goes to Review once, when that work is over: a command counts until nothing was written to its output for 30 minutes, and for 60 minutes after the turn ended at most; a sub-agent until it stops, until a turn ends with none in Claude Code's own list of what still runs, or until none has been heard from for 15 minutes. `show ID` gives the reason in its timeline (`Review: its background command wrote nothing for 30 minutes`). Until then `wait` does not return for it, nothing is delivered from it, and a task that opened it under a grant is not yet told it settled. Of a command the board keeps its id and type, and it reads the time its output file was last written; never the command itself or what it printed. `list --json` gives the figures as `background`. Only Claude reports this, and no real Claude Code session has been kept this way yet.

### Subtasks and delegation

Every task's session can open and run subtasks of its own automatically: auto-delegation defaults to **100 open at once**, **100 in all**, **8 levels deep**, and up to the board's running limit (`pref ui.auto_delegate --value 0` turns auto-delegation off for a board, and `pref ui.auto_delegate_limits` overrides its defaults). Since 0.17.0 `delegate ID` grants or overrides limits for one task (even when auto-delegation is off), with manual defaults of **4 open at once**, **100 in all**, **4 levels deep**, and up to the board's running limit (`--open`, `--total`, `--depth`, `--running`). Under either grant, a session may start, stop, edit and close the tasks it opens and those they open, never wider than its parent's or opener's own permission, running held or in its provider's panel where you can watch it, with every action recorded on both tasks in `show ID`. `close ID` closes a worktree task whose work is in the project's branch already: its folder and branch are removed, and nothing is committed, merged or pushed. With the command 0.32.3 or later, a session may also `delete ID` a task it opened, only while that task is queued, has never run, and has no task below it or waiting for it; the title stays on the record of the task that deleted it. Every other delete is yours alone. The task that opened another is left a message when that one ends its turn, asks a question or ends. `delegate ID --off` removes what `delegate ID` set. Only you can change limits or the default, and no session can give a task a wider permission than its own task has. A task that a session opens has that session's sign-in written on it, unless `--account` names another, so it is resumed on the sign-in that has its conversation. One that runs held goes on when the session that started it ends, also when that task is finished; the sidebar's Stop still stops both.

### Usage history and scheduled starts

Since 0.16.0 the command keeps every usage reading it takes, in its own home, and works three things out from them. `show ID` says how far a task's sign-in moved while its sessions ran ("Account usage moved +4 pts 5-hour · +1 pt weekly"), from the readings taken within 15 minutes of each session's start and end; other sessions on the same sign-in count too, and a run with no such reading says it is unknown. `usage daily` gives the same by day, sign-in and task. `account list` says when a window runs out at the present rate, when the readings support it. And `schedule ID --after-reset` (or `--at TIME`) has a queued task start later: nothing is started by the command, which has no timer, so an editor window with the board open takes the start once its time has come (`schedule ID --take`, answered yes for exactly one caller) and starts the task as Start would. A board opened by 0.16.0 is brought to format 4, with a copy of the file from before kept in `.entomatica/backup`; an older command cannot open it afterwards.

### Codex's panel

Since 0.15.0 a Codex task can open in Codex's own panel in an editor (`--place panel`), through a third program, `entomatica-codex`. The Codex extension runs whatever its `chatgpt.cliExecutable` setting names in place of `codex`. When that is `entomatica-codex`, it starts the real `codex`, named on the first line of `~/.entomatica/codex-program`, passes every line both ways unchanged (the lookup the extension titles a new board conversation's tab with is passed on once the first message is in, since Codex lists no conversation before that), and lets the owner of a board task (`entomatica panel ID --window PID`, which the editor window runs) add four requests of its own to the same server: start a thread, name it, start a turn, interrupt a turn. It never answers an approval or a question, and a prompt is sent only once the panel has the conversation open. The setting is one for every VS Code profile, and the command never sets it: a client does. The VS Code sidebar does so once by itself with a command later than 0.28.0, says so, and has a setting that turns it off. From that command on, `entomatica-codex` also serves a window when the original app's relay runs it in between, and a `codex-program` that names a Codex extension's own program follows that extension's updates. The real Codex server has been run behind it only offline, against a stand-in model; none of this has been tried in a live Codex panel yet.

### Stopping sessions

Since 0.14.0 `stop ID` ends a session wherever it runs: a held one through its holder, one in the foreground of a terminal or in Claude Code's panel through a request its owner finds in the board within a second, and a task in Antigravity's panel through its editor window. Closing a task's terminal ends its program and moves the task to Review instead of leaving it interrupted. `edit ID --title` works while a session runs, and `done ID` also takes a queued or a failed task.

### Antigravity's panel

Since 0.13.0 an Antigravity task can open in Antigravity's own panel in an editor (`--place panel`). Only code inside the editor window can reach that panel's local server, so the window runs the conversation and the command owns the task: after `start ID`, the window runs `panel ID`, which holds the task's lock, prepares its folder, says what to start, records which conversation is the task's before any prompt is sent, follows Antigravity's own record of it, and passes on `stop ID`. It starts no program and speaks JSON lines, which `entomatica --help` lists. The panel takes no permission mode, and a conversation there does not carry the task's environment, so the board cannot tell its commands from the user's own.

### Refining a draft

Since 0.12.0 `refine --draft-file F` asks a model to make a rough draft clearer, under the same rules as `title ID`, described next. It sends the draft with the opening of the project's own instructions and README and a summary of its files, to Claude's `fable` at `max` or, with `--provider codex`, to the newest Astra model Codex listed at its highest effort. What comes back is a proposal and never changes the draft: a clearer draft, word that it is already clear, or up to three questions with a suggested answer each, which `--answers-file` answers in a second round. A handoff doc given as the draft comes back as a task prompt. `--result-file R` writes the proposal as JSON for an editor to show; the exit code says whether there is one.

### Asking a model for a title

Since 0.8.0 `title ID` asks a model to name a task. It is the one place where this command calls a model that is not a task's session. So it is yours alone to run, it runs in the terminal you ran it in, and it shows the whole call: who is asked, the program and its full command line, what is sent, and what comes back. It sends the task's prompt and its last answer. The program gets no tools, is asked nothing it could approve, saves no conversation, and runs in an empty folder of its own outside any project, so that no project's instructions go with it. What no flag can keep out is printed with the call: for Codex, its own `AGENTS.md`.

By default it asks the task's own provider when that is Claude or Codex, on the task's sign-in, and otherwise Claude on its own sign-in; `haiku` for Claude, or the newest Luna model Codex listed; at low effort. `--provider`, `--account`, `--model` and `--effort` choose otherwise. The answer becomes the task's title, and the task counts as named, unless the title changed while the call ran. A title is one line of 1 to 80 characters: any other answer changes nothing. A call may take 90 seconds. Each call leaves a receipt in `.entomatica/helpers`, written before the program starts, and a line in the task's timeline. `--pause` waits for Enter at the end. Grok and Antigravity cannot be asked yet.

### The project's own folder is fast-forward only

A Claude session in a task's own worktree is asked about each shell command before it runs, through a hook passed for that one session. A git command that would change the project's own folder any other way than `git merge --ff-only` is refused, with the reason: `commit`, `stash`, `reset`, `checkout`, `switch`, `restore`, `clean`, `rebase`, `cherry-pick`, `revert`, `add`, `rm`, `mv`, `pull`, `apply`, `am`, the commands beneath them that write the index or `HEAD` (such as `read-tree` and `update-ref`), and a `merge` without `--ff-only`. Reading there (`stash list` and `clean -n` too), the task's own worktree, and everything that is not git are let through. The session is told the rule when it starts, and what was refused is on the task's record (`events ID`).

The guard reads a command line as Bash or PowerShell does, and follows it: a `cd` or `pushd` before the command, brackets and `$( )`, `if` and loops, a variable that was given the folder, `-C`, `--work-tree`, `--git-dir`, `GIT_DIR`, an alias given with `-c`, programs that run another such as `timeout` and `xargs`, and what is handed to `bash -c`, `pwsh -Command`, `cmd /c` or `eval`. What a comment, a heredoc or a commit message says is not taken for a command. It is there against a slip, not a trick: it does not see a command inside a script file, git started by another program, an alias from your git settings, or a folder that another command works out. `tests/main_folder.rs` lists the commands it is held to, and can run each in a throwaway repository to show what it does. A task that works in the project's own folder has no guard, and neither have Codex, Grok or Antigravity sessions, which are not asked this way.

## Working with a project

- Put `--project DIR` before the command to use a different folder. Without it, the command uses the board in the current folder or the nearest one above it. Initialize each project once. This creates a private board in `.entomatica` there, separate from the original app's data.
- Use `add --worktree "Title"` at a Git project root for a coding task. The first start creates branch `entomatica/ID` at HEAD and a worktree under `.entomatica/worktrees/ID`. A retry verifies and reuses that checkout. If an earlier Finish could not delete the whole folder because a program had a file open there, Finish, Discard and the next start delete the rest once the task's branch holds every file in it that Git does not ignore; otherwise they name the files and leave them. A session that works on a pull request may leave the folder on that branch: the next start goes on there, and Finish and Discard accept it once all of it is committed, keep that branch, merge only `entomatica/ID`, and say how many commits are on no remote. The default `add` runs in the project directory. Two such tasks can edit the same files.
- `finish ID` brings a worktree task's work in and tidies up, in one step that only you can run: it commits what is loose in the task's folder, merges the project's branch into the task's branch there, runs the task's checks, moves the project's branch up to the result, removes the folder and branch and marks the task done. A new file that looks like it holds a secret, a conflict and a failed check each stop it before the project folder changes, and it says which step it stopped in and what was already done. So does a new folder that is a Git project of its own, of which Git would commit only a pointer. A file saved in the task's folder after the commit keeps the folder, and the next `finish` brings it in. A junction in the folder is taken down, and what it leads to stays. A file Git ignores in the project folder is never replaced by one of the task's. A conflict is left for you or the task's own session to settle in the task's folder: no model is started to do it. It pushes only with `--push`, to the branch the project's branch follows. Then it first fetches that branch and merges it into the task's branch as well, so the project folder also receives what others pushed, it lists the commits that are about to go out, and a push that is refused because someone pushed first is tried again, up to three times. Every merge is made in the task's folder; the project folder only ever moves forward. `--message T` words the commit, and `changes ID` lists what the task changed. A second `finish` on a task that is done, with no folder or branch left, is refused and leaves the record of the first as it was. `--pause`, on `finish` and on `check`, waits for Enter at the end, for a client that runs either in a terminal that would otherwise close with it.
- The two halves are still there on their own. When a worktree task's work is committed, `merge ID` brings its branch into the branch the project is on, and `discard ID` removes its folder and branch. Neither pushes. Both refuse to lose work that is not committed, and `discard` refuses to lose a branch that is not merged, unless you add `--force`.
- A check is a command that must succeed for a task's work to be acceptable: `add --check "cargo test" ...`, repeated for more, and `edit ID --no-checks` to clear them. `check ID` runs them where the task's work is, in your terminal, and `finish` runs them before the project changes. Each run records the commit it tested and whether the folder held work not yet committed, and `show ID` says so (`checks passed on 4c76514`). Only you set and run checks, since they run in your name with no question asked. Nothing runs them unasked. In the snapshot a task's `has_checks` says whether it has any, and `checks` how they last went.
- `add --after 3,4 "Title"` makes a task wait until others are done. `start next` passes it over and `start ID` refuses it until then.
- A task's number is given out once. A deleted task's number, branch and folder are never handed to a new task.
- `errors` lists what went wrong when a task was started, finished, merged, discarded or checked, after the terminal that showed it has closed.
- `doctor` says what this computer and this board need before a task can run (git, each provider's program, the panel wrapper, trust) and what earlier work left behind: a session that lost its owner, a folder or a branch no task owns. It only reads. Nothing is stopped, removed or repaired.
- `add` says so when the new task looks like one that is still open: the same name for a piece of work, the same file, or most of the same words in the title. A name is `F205`, one of `BUG-12`, `FR-9`, `GAP-3`, `M-2` and `ISSUE-7` in any case, any other capitals with a number such as `PROJ-12`, or a hyphened name between backticks. The name of a standard or a model (`UTF-8`, `SHA-256`, `GPT-6`) is not one. It is a note on the error stream, and the task is added all the same.
- `run ID -- PROGRAM` and `start ID -- PROGRAM` run a program you name, whatever the task stores. Use Git projects and programs you trust. A worktree separates changes. It is not a sandbox.
- `list --json` is the snapshot for a client, `events` the record of what happened, and `limit N` the capacity. Reducing capacity leaves existing work running. `done` never merges, deletes or publishes anything.
- A session whose owner went without a word (a crash, or an editor or a PC that was shut down) moves to Review by itself once its program has gone as well. It shows as interrupted, and keeps its slot, only when the board cannot tell: its program still runs, or the owner went before it recorded one, or the conversation runs in another app's own server (Antigravity, and Codex's and Grok's panels). Check there before using `resolve ID` to confirm it has stopped. This moves the task to Review. `requeue ID` allows another explicit start.
- A board you did not create on this computer (one that came with a repository, or from the first release) lists and shows its tasks, and starts nothing from what it stores until you run `entomatica trust` there.

## Handoffs, and carrying a task on

A handoff doc is the first prompt of a session that has none of another's context. The board works with the ones directly in the project's `docs/handoffs` folder. It never writes one itself and calls no model for any of this.

- `handoffs` lists them, newest first by the date a name starts with or else the day the file was written, each with its frontmatter status/schema (when present), the task that started from it and the task whose session wrote it. `README.md` there is the folder's guide and is not listed.
- `add --handoff NAME` starts a task from one. Under the v2 guide (`docs/handoff-guide.md`), a handoff begins with YAML frontmatter and a required, execution-first `## Handoff prompt` section (mission & acceptance gate, workspace/baseline, preflight re-check, hard boundaries, ordered plan, and up to 5 read-first pointers), followed by on-demand supporting sections (`State`, `Locked Decisions & Dead Ends`, `Reference Pointers`, `Open Questions`). Only `## Handoff prompt` becomes the launch prompt, followed by `Full handoff: <absolute path>` and any unmentioned file paths (relative, Unix, or Windows forward-slash, with optional `:line` ranges) from the rest of the doc; a session in its own worktree does not have the project's untracked files, so the path is absolute. Without the section the whole doc is the prompt. The task takes the doc's `# H1` title unless you give one. `handoffs --show NAME` prints exactly what a task would be given.
- `handoff ID` asks a task's session to write one: where to save it, which guide to follow, to include YAML frontmatter and a self-contained `## Handoff prompt`, to check each State claim against a tool result from this session (putting unconfirmed claims under Unverified and listing dirty/in-flight files explicitly), and not to start the work. It reaches the session the way `send` does. The guide is the project's own `docs/handoffs/README.md`, or else the one this command keeps in `~/.entomatica/HANDOFF-GUIDE.md`. A doc the session then writes in that folder is remembered as that task's.
- `continue ID` queues a task whose session has ended to carry on in a new conversation, on the same sign-in or, with `--account` or `--provider`, another. Its first prompt is built from what the board recorded: what you asked last, the task as first given, the files its sessions wrote, how its checks stand, and the handoff doc its session wrote (`--handoff NAME` for another, `--no-handoff` for none), or else its last answer. Recent instructions come before the bulk, credentials are masked, and the whole is at most 20,000 characters; when a handoff doc exceeds the remaining budget and contains `## Handoff prompt`, `continue` uses that distilled section plus `Full handoff:` instead of middle-truncating the document. A prompt nobody typed (a background task reporting back, a message from another session, a reminder) is never taken for what you asked. Only you can run it, and it starts nothing: `start ID` does. `requeue ID --fresh` is the same new conversation with only the task's own prompt.
- `handoffs archive NAME` moves a doc to `docs/handoffs/archive` with one dated line under its title, so that it is no longer offered. `done` and `finish` remind you when a finished task started from a doc that is still listed. Only you can run it, and it commits nothing.
- `reference ID` prints the board's record of a done task (what it was asked, how it ended, the commit, the files its sessions wrote, its last answer) with a command, `entomatica reference ID STAMP`, for another task's prompt to carry. Run with the stamp, it answers only while the record is still the one that was picked. Nothing is read from a transcript.
- `report` counts how tasks ended by where their prompts came from: typed by you, added by a session, or a handoff doc. A done task has failed when its work was discarded or its checks failed, passed when its checks passed, and is unverified otherwise. These are signs, not a judgement of a prompt.

## Plans

A plan is one JSON file that lists steps, each a task of its own. Plans are kept in the project: `.entomatica/plans/shared/` for the project's, `.entomatica/plans/private/` for your own. Git ignores the whole `.entomatica` folder, so a shared plan goes with the repository only after `git add -f`.

```json
{ "v": 1, "name": "Tidy the parser", "review": "model", "provider": "claude",
  "vars": { "files": "lexer.rs ast.rs" },
  "steps": [
    { "id": "tests", "title": "Cover it", "goal": "Add the tests that are missing." },
    { "id": "split", "title": "Split {{file}}", "goal": "Split {{file}}.", "each": "files", "after": ["tests"] }
  ] }
```

- `provider` (`claude`, `codex`, `grok` or `antigravity`), `account`, `model`, `effort` and `permission` can be given for the whole plan and for one step. `after` names the steps a step waits for. `checks` names commands from `.entomatica/checks.json`; with `"review": "checks"` every step needs one. `each` makes one task for each item of a variable.
- `plans list` shows them, and says what is wrong with one that cannot be read. `plans preview FILE [--var NAME=VALUE]` prints every task it would add, with its prompt. Neither changes anything.
- `plans approve FILE` keeps what you approved in `.entomatica/plans/snapshots/` and prints that folder. `plans run FOLDER` adds the tasks, those that others wait for first, each in a worktree of its own. It starts none of them. What was run already is run again only with `--again`. A plan or a check that changed since you approved it is refused. Both are yours alone: a session that asks is refused.
- `--setup-file FILE`, for `preview` and `approve`, is what you choose for one run. The plan's file stays as it is:

```json
{ "values": { "files": "lexer.rs" },
  "defaults": { "provider": "codex", "account": "work", "effort": "high", "permission": "edits" },
  "steps": { "tests": { "provider": "claude", "model": "opus" } },
  "order": ["tests", "split"],
  "after": { "split": [] } }
```

`steps` wins over what the plan gives that step, which wins over `defaults`, which win over what the plan gives every step. An empty text is the agent's own default. An account, a model or an effort meant for another agent than the step's is passed over. `order` names every step once.

- Each task is checked as `add` checks one, and its account must be on `account list`. When one cannot be added, or has no agent, none is.
- A version 2 plan with `"reusable": false` moves to `.entomatica/plans/archive/` when the last of its tasks is done. Every other plan stays on the list for another run.
- A `max_running` or `resources` that an older plan has does nothing: how many tasks run at once is the board's own number of slots, and `after` keeps one step from running beside another.

## Saved prompts

A saved prompt is one you use often, kept in `~/.entomatica/prompts.json` for every board and client. `{{subject}}` in its text is where what you are asking about goes. None is built in.

- `prompts save --name N --prompt T` saves one, or with `--id` changes one. `--context` says what the board adds when the prompt is built: `none`, `tasks` or `workspace`.
- `prompts build ID --subject T` prints the prompt with the subject in it and starts nothing. With `tasks` it adds the task the subject names by number (`#7`) and up to three done tasks or handoff docs that share its words, each with the command that prints its record. With `workspace` it also adds the backlog row and the recorded decisions that share its words, from `docs/FEATURE-REQUESTS.md`, `BACKLOG.md`, `TODO.md`, `CLAUDE.md` and `AGENTS.md`. Every part was found by matching words and says so: no model reads any of it. `--json` gives the parts apart, for a client to show.
- `prompts delete ID` removes one. Saving and deleting are yours alone.

## Integrations, profiles, conflicts and vaults

- **Pull requests and issues (`pr`, `issues`):** `entomatica pr` lists, inspects, creates and tracks pull requests / merge requests across GitHub (`gh`), GitLab (`glab`), Azure DevOps (`az`), and Bitbucket (REST v2.0 via `curl`, with credentials passed on stdin rather than argv). `entomatica issues` lists repository issues and links or unlinks an issue on a task (`issues link ID N`, `issues unlink ID`) so its summary is injected into the first prompt.
- **Conflict radar and sync (`conflicts`, `prepare-resolve`, `sync-main`):** `entomatica conflicts [--json]` checks active worktrees against the project's branch and against each other using `git merge-tree --write-tree` inside Git's object database, without modifying any worktree or index, and reports a clean finish order. `prepare-resolve ID` prepares a task's worktree for conflict resolution, and `sync-main ID` merges the project's branch into a worktree at a turn boundary.
- **Context stores (`context obsidian`, `context asana`):** `entomatica context obsidian scan|link|create|unlink` scans local Markdown vaults (with depth, file-size, and symlink guards) and attaches notes to a task. `entomatica context asana workspaces|projects|tasks|link|unlink` queries Asana via `ASANA_TOKEN` (sent to `curl` on stdin) and links Asana tasks. Completion write-back is opt-in per link.
- **Capability profiles (`profiles`):** `entomatica profiles list|show|save|delete|verify|templates|apply|check` manages per-provider MCP, skill, and plugin allow/deny policies across personal (`~/.entomatica/profiles/`) and board (`.entomatica/profiles.json`) scopes, built-in templates (`strict-readonly`, `standard-dev`, `research-only`, `orchestrator-delegable`), and strict-mode verification attestations.
- **Encrypted vault (`vault`):** For repositories with no Git remote, `entomatica vault show|set|clear|upload ID|verify ID [--json]` configures and runs a local upload/verify helper configured in board prefs (`vault.command`, `vault.target`, `vault.args`, `vault.verify_args`, `vault.timeout_seconds`). The board must be trusted (`entomatica trust`) before any helper is executed.
- **Long Horizon (`horizon`):** Experimental native integration with the separate LongHoriZen store under `~/.longhorizen/` (off unless `horizon.auto` is enabled or a task carries `horizon_meta`). `entomatica horizon` provides zero-LLM lifecycle telemetry, anonymized outcome ingestion, control/advisory snapshots (`status`, `preview`, `queue`, `local`, `attach`, `backfill`, `checks`), and optional `--pass`/`--miss` verdicts on `finish`, `merge`, `done`, and `discard`. `entomatica horizon grade ID pass|miss [--evidence TEXT]` grades a task that is already done, or changes its grade; only the user can. No raw prompts, titles, file paths, or emails are written.

## What is stored, and where

- `.entomatica/board.sqlite3` in the project: task titles, prompts, provider settings, state, attempt, last PID while occupied, exit code, the provider's name for the conversation, one line of its last reply, the event record and messages between tasks. Since 0.4.0 also what each session reported: its prompts and the answers that ended their turns (the first 6,000 characters of each), counts of the tools it used, the paths of the files it wrote, and each task's checks with how they last went. Since 0.5.0 also a task's timeline (at most 80 short lines), who added it, and the prompt written to carry it on. An older board is upgraded in place the first time this command opens it. The upgrade only adds, and the first release's sidebar still reads the result. An older command cannot open a board once a newer one has, so `.entomatica/backup/` keeps a copy from before.
- `.entomatica/processes/`: the processes each session started, with their command lines (see “The processes a session starts”).
- `.entomatica/sessions/` holds the hook settings passed to each Claude session, `.entomatica/holders.log` what a holder had to say, and `.entomatica/errors.jsonl` the record `errors` prints.
- `~/.entomatica/` (or `ENTOMATICA_HOME`): which boards you have trusted, one-time panel keys, relay keys, the names of your provider accounts, the look clients share, your saved prompts, capability profiles and attestations, the model lists the providers' programs gave, a note for each sign-in last seen at a usage limit, what each sign-in's program last said of who is signed in and how much is used (`usage/`: the address, the plan and the percentages), and `HANDOFF-GUIDE.md`, the guide a session is pointed to when a project has none of its own. No provider password, API key or sign-in token is stored anywhere by this command; only random local IPC, panel adoption, and relay keys are kept in `.entomatica/` and `~/.entomatica/`.
- Nothing under `~/.entomatical`, the original app's folder, is read or written.

## Not checked

- Grok's editor panel and held Codex/Antigravity terminals. Automated tests use stand-in programs; daily Windows use covers Claude (terminal, held, panel), Codex (terminal, panel), Antigravity (terminal, panel), and Grok (terminal, held). Resuming a conversation in Grok's real editor panel, and reliable session adoption for Codex or Antigravity in held terminals, have not been verified in live runs. First-run prompts in a new folder (such as trusting a workspace or hook) may still sit in front of a pasted prompt.
- `finish --push` against a remote that prompts interactively for a sign-in. Pushing to a real GitHub remote with cached credentials is in daily use, and push-retry races were tested against a local bare repository.
- `handoff ID` asking a live session to write a handoff doc on demand. Starting tasks from handoff docs and `continue` (including `--next` account switches) have been used with real sessions, while the `handoff ID` request path itself has only been checked against stand-ins.
- The fast-forward-only main-folder guard on a real Claude session. The PreToolUse `fence` hook itself has stopped real Claude sessions and returned its refusal reason (for bypass guardrails), while the main-folder git-write refusal rules themselves have only been triggered by tests.
- Saved prompts in a client, and how good the parts found by matching words are on a real project.
- Usage-limit notes for non-Claude sign-ins. Real Claude usage limits have been recorded and handled with `continue --next`; limit detection for Codex, Grok and Antigravity has only been tested against synthetic hook/stop messages.
- An interactive Linux desktop with real provider sessions. The integration test suite (under `tests/`) and headless VSCodium smoke checks (`tools/cloud/editor.js`) run on Linux with stand-in programs, not a live desktop terminal emulator or real provider accounts.

## What to carry forward

- Keep Control Desk as the default, alongside Lanes, Inbox, Focus and Table.
- Use Orbit for task relationships, Tracks, Rundown, Rails and Timesheet for what each session did over time, Edition for careful reading and Deck for monitoring several sessions.
- Keep explicit controls for accounts, worktrees, approvals, drafts and session input. Preserve the theme and keyboard extension points.

All fourteen layouts, the board themes and the theme editor are in the VS Code client, drawn from the Rust command's feed.

## Source record

The Rust engine and VS Code client adapt behavior and UI assets from `r-spring/entomatical` (`development/entomatica` at `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL version 3). Paths in the table below are relative to `r-spring/entomatical`.

The board page in `clients/vscode/media/board` is carried over from `media/board` in `r-spring/entomatical`: every stylesheet, the four layouts in `looks/` and the four workspaces with their Customize dialog in `workspaces/` are copies, and `ui.js`, `shell.js`, `bar.js`, `theme.js` and `appearance.css` are adapted from the files of the same purpose. Each file's first comment names its source file and says what was changed. `design.js`, `design.css` and the theme editor in `clients/vscode/media/theme-editor` are new to this project. A copy of the GNU General Public License, version 3, sits beside them as `clients/vscode/media/board/LICENSE` (and at the repository root as `LICENSE`). `core.js`, `card.js` and `media/board.js` are written again for the Rust command. They keep the helpers, markup and names their first comments list, so that the copies run unchanged.

The Rust files below follow behaviour worked out in `r-spring/entomatical` (GNU GPL version 3). In each case the Rust code is new and only the behaviour is carried over. Each file's first comment says the same.

| File here | Follows | What is carried over, and what differs |
|---|---|---|
| `src/program.rs` | `src/program.ts` | Finding a program by full path on the PATH, and refusing a batch file with unsafe arguments. |
| `src/provider.rs` | `src/board.ts`, `src/codex.ts`, `src/acp.ts` | Each provider's permission words, sign-in folders and cleared keys. Flags were read from each program's own `--help` on 2026-12-19. |
| `src/hooks.rs` | `src/board.ts` (event table), `hook/hook.js` (question test, `hash`, the to-do limits), `src/limits.ts` (`parseLimitMessage`) | Which hook events mean working, asked or turn ended; when two calls count as the same; which stop messages are a usage limit and which are not. Writes to the board, where the original wrote a file per card. The limit test reads the words without a pattern library and keeps the provider's reset text as text. |
| `src/finish.rs` | `src/finish.ts` (`SECRET`, `scriptedCommitMessage`, `updateLocal`), `src/board.ts` (`completeSteps`), `src/checks.ts` | The order of Finish's steps, the names that mark a file as a secret, the commit message, and how a check is run and what is kept of it. Unlike the original it starts no model to resolve a conflict, stops no session, runs nothing out of sight, opens no pull request and pushes only when told. |
| `src/faults.rs` | `src/error-log.ts` | What a line of the error record holds, its size cap and leaving out words that look like keys. One file, with its older half dropped when full. |
| `src/alike.rs` | `tools/board.js` (`duplicateSignals`, `findDuplicateCards`) | What two tasks must share to be pointed out, and the scoring. An identifier is any letters-hyphen-number and a path any name with a folder and an ending, where the original listed its own prefixes and folders. |
| `src/doctor.rs` | `src/env-doctor.ts`, `src/park-sweep.ts` (detection only) | The checks for git, long paths and each provider's program, and looking for what a task left behind. It parks nothing and sweeps nothing, and has no checks for Node, WSL or speech. |
| `src/wrap.rs` | `wrapper/entomatical-claude.js` | Adopting a waiting task by one-time key and handing over the first prompt. The original was a Node script that also rewrote the session's output. |
| `src/handoff.rs` | `src/handoffs.ts`, `src/handoff-continue.ts`, `src/run-record.ts` (credential patterns) | Which docs are listed and in what order, how the `Handoff prompt` section is found, the request to write one, the line an archived doc gets, and the parts of a continuation. Nothing commits, a doc is archived only when asked, and a continuation is built from the board's own record, not a provider's transcript. |
| `src/recall.rs` | `tools/board.js` (`reference`, `cardRow`), `src/efficiency.ts` (`outcomeOf`), `tools/prompt-outcomes.js` | What a done task's record holds, its stamp, the rule for an outcome and the report's columns. Built from the board when asked, with no index file. |
| `src/prompts.rs` | `src/prompt-buttons.ts` | What a saved prompt holds, `{{subject}}`, the three kinds of context and the words around each part. Kept in the command's folder, and what is added is found by matching words, with no model check. |
| `src/models.rs` | `src/models.ts`, `src/model-sync.ts`, `src/claude-models.ts`, `src/usage.ts` (`claudeControlSession`), `src/acp.ts`, `src/codex.ts` | How each program is asked and its answer read, how a name splits into family and version, which id a short name runs. Asked only when the user says, and a model not listed is passed on with a note. |
| `src/fence.rs` | `hook/agent-fence.js` (`mainCheckoutViolation` and what it calls) | Which git verbs are refused in the project's own folder, and how a command line is followed to the folder it works on. Given to a task with its own worktree; the original fence's other rules are not here. |
| `src/limits.rs` | `src/limits.ts` | One record of a usage limit per sign-in, and nothing of its code. It is pointed out and never refused. |
| `src/refine.rs` | `src/text-actions.ts` (`REFINE_INSTRUCTION`, `HANDOFF_REFINE_INSTRUCTION`, `REFINE_SCHEMA`, `refinePrompt`, `handoffRefinePrompt`, `validRefinement`, `validHandoffRefinement`), `src/refine-context.ts`, `projectContext` in `src/jobs.ts`, `detectHandoff` in `src/handoffs.ts`, `src/limits.ts`, `src/action-picks.ts`, `media/board/helpers.js` | The instructions, the schema, the packets and the checks of an answer are the original's, word for word. Changed: it runs in a terminal from a draft in a file and shows the whole call; no RECEIVING SESSION is sent; an answer that cannot be used ends the call, with no second call for a correction; open task titles, Done when and the lint are left out. |
| `src/panel.rs` | `src/board.ts` (`startInProviderPanelNow`, `pollProviderPanels`) | The launch brief put in front of the prompt, the conversation recorded before the turn goes on, a waiting conversation needing the person, and a cancelled, failed or unlisted one ending as interrupted. The code is new: the editor window asks Antigravity's server and tells the owner, one JSON line at a time; a stop is asked of the window through the board; no database is opened. |
| `src/relay.rs` | `wrapper/entomatical-codex.js`, `wrapper/relay-core.js` | The real program named in a file of the user's own folder or found on PATH, the pass-through for every other start, lines passed whole, an endpoint named by the window and guarded by a secret in a per-user file, and the answers to the board's own requests kept from the extension. The code is new; the files are in Entomatica's own folder; an owner may only ask four things and never answer. |
| `src/codex_panel.rs` | `src/board.ts` (`startNow`, `codexPanelActivity`, `openInCodex`), `tools/codex-panel-bridge.cjs`, `src/codexRelay.ts` | `thread/start` with the task's folder, model, approval policy, sandbox and environment; the thread opened in Codex's conversation editor; the prompt only once the extension's own traffic names the thread; state from the server's notices; a stop as an interrupt. It runs as a process of the board, not inside the editor, and the window opens the conversation when it asks. |
| `src/agy.rs`, `src/heard.rs` | `src/agyStore.ts` (`extractAgyTranscriptEvents`, `agyConversationEvents`, `parseAgyToolCallInfo`) | Where Antigravity keeps a conversation's steps, the kinds of step and the names a tool call's fields go by. The original read the store from the editor, opened its databases and learned the conversation from a hook in Antigravity's own settings; here the session's owner reads the one file, opens no database and registers no hook. |
| `src/delegation.rs`, and `close` in `src/finish.rs` | `src/orchestrator.ts` (`DEFAULT_CAPS`, the refusals of `add` and `finish`), `src/board.ts` (`childPermission`, `finishLanded`) | The limits and their defaults (4 open, 100 in all, 4 levels deep, 8 at most), a permission that is never wider than its maker's, the message a parent is left when a task below it settles, and the conditions on closing a task whose work is in already. The code is new. The grant is the user's alone, given on one task with a verb, and can be changed and taken back; there is no plan to approve, no run and no coordinator; only the task that holds the grant acts on others; a fourth limit counts how many run at once; closing needs the work in the project's branch only; nothing is typed into another session. |
| `src/history.rs` | `src/usage-history.ts` (`recordUsage`, `appendBoundedJsonl`, `startReading`, `taskCost`, `dailyUsageRollup`, `burnRateEta`) | When a reading is added to the history and how the file is bounded; a window that had reset at a start counts from 0, one that reset during a run gives no number, a run with no reading at either end is unknown; the straight line through the present cycle's readings and its thresholds. No reading is taken when a session starts or ends: a run's readings are chosen from the history, within 15 minutes of each end. One file for each sign-in in Entomatica's own home, written under a lock. |
| `src/schedule.rs` | `src/board.ts` (`scheduleAfterReset`, `cancelScheduledStart`, `checkResets`), `src/usage-history.ts` (`resetHeadroomAdvice`) | Which reset a start waits for, and the words that say so. The command has no timer and starts nothing: an editor window takes a start whose time has come, and exactly one caller is answered yes. A time can also be given. |
| `src/usage.rs`, and finding sign-ins in `src/home.rs` | `src/sessions.ts` (`listAccountFolders`, `freshAuthStatus`), `src/usage.ts` (`parseUsage`, `queryUsage`), `src/codex.ts` (`codexHomes`, `parseCodexUsage`), `src/acp.ts` (`grokWeeklyQuota`, `parseAntigravityUsage`) | Which folders hold more sign-ins and that a `.lock` folder is not one, what each program is asked, and which fields of its answer are read. Nothing is read from inside a provider's folder, so Grok and Antigravity are not asked who is signed in. No status line or session output is read, there is no timer and no history, and a sign-in that cannot be used stays on the list with the reason. |
