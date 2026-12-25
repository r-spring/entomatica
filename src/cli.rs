use crate::board::{Board, Fields};
use crate::provider::{Shown, PERMISSIONS, PROVIDERS};
use crate::session::Program;
use crate::{
    attach, deliver, faults, fence, finish, follow, handoff, helper, hold, home, hooks, limits, models, program,
    prompts, provider, recall, refine, session, usage, view,
};
use anyhow::{bail, ensure, Context, Result};
use std::env;
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

// The activity strip `show` gives a task (F172): twelve slots of five minutes.
const STRIP_WIDTH: i64 = 300;
const STRIP_BUCKETS: usize = 12;

const HELP: &str = "\
Entomatica   |   a board of interactive agent sessions that needs no editor

  entomatica [--project DIR] COMMAND

Board
  init [LIMIT]                 Create a board here, with four slots by default
  list [--json]                Show a snapshot for people or another client
  watch                        Live task board. / searches, Enter inspects, q closes the view
  limit N                      Set the concurrency limit
  deliver --every N            Have each worktree task added from now on bring its work into the
                               project's branch every N turns, and when its session ends. 0, the
                               default, is never. Tasks already on the board and subtasks are
                               not changed. See deliver ID
  show ID [--json]             One task: its prompts and answers, what its sessions used and
                               changed, its checks, and its latest events
  agents ID [--json]           Every agent the task's session started, at every depth, with the
                               subtasks under it and their agents: one tree, for every provider
  agents ID AGENT [--json]     All one agent was told, said, ran and got back. AGENT is its id in
                               the tree, or the start of it
  search WORDS [--n N] [--json [--docs]]
                               Tasks whose title, prompt, prompts or answers hold every word, and
                               the handoff docs that do. As JSON the docs come only with --docs
  errors [--json | --clear]    What went wrong when tasks were started, finished or checked
  doctor [--json]              What this computer and board need, and what was left behind
  events [ID] [--from N]       The record of what happened, oldest first, as JSON lines
  wait [--ids A,B] [--after N] [--timeout S]
                               Return when a task needs attention or ends
  trust                        Say that a board which came from elsewhere is yours to start from
  reference ID [STAMP]         The board's record of a done task: what it was asked, how it ended,
                               the files it wrote and its last answer. Without a stamp it comes
                               with the command that names this version, for a prompt to carry.
                               With one it comes only if the record is still that version
  report [--json]              How tasks ended, counted by where their prompts came from: typed
                               by the user, added by a session, or a handoff doc
  prompts [--json]             The prompts you saved, for every board and client
  prompts save --name N (--prompt T | --prompt-file F) [--description D]
               [--context none|tasks|workspace] [--id ID] [--on | --off]
                               Save a prompt, or with --id change one. {{subject}} in its text
                               is where what you are asking about goes
  prompts build ID [--subject T | --subject-file F] [--json]
                               The saved prompt with the subject in it and, by its context, what
                               the board finds that bears on it: the task the subject names (#7),
                               related done tasks and handoff docs, and with workspace a backlog
                               row and recorded decisions. Found by matching words, and said so.
                               It prints the prompt and starts nothing
  prompts delete ID
  handoffs [--json]            The handoff docs in docs/handoffs, newest first, each with the task
                               that started from it and the task that wrote it
  handoffs --show NAME [--json]
                               The prompt a task started from that doc is given
  handoffs archive NAME        Move a doc to docs/handoffs/archive with one dated line, so that it
                               is no longer offered. Nothing is committed

Tasks
  add [OPTIONS] [TITLE]        Queue a task. A title you give stays, and names a Claude task's
                               conversation. Without one, the first line of the prompt that has
                               words is the title, and a Claude task then takes the title Claude
                               Code gives its conversation, each time that changes
  edit ID [--title T] [OPTIONS]
                               A title given here stays from then on. While a session runs only
                               the title can change; a conversation already named keeps its name
      --untitled               The title given is a stand-in nobody typed. It is kept until
                               Claude Code titles the conversation (add only)
      --worktree               Give the task its own branch and folder (add only)
      --start                  Start it at once, where it opens (add only)
      --prompt T | --prompt-file F
      --handoff NAME           Start from a handoff doc: its Handoff prompt section, or all of it,
                               is the prompt, and its title is the title when none is given, until
                               Claude Code titles the conversation (add only)
      --provider claude|codex|grok|antigravity
      --model M  --effort E  --account A
      --permission ask|edits|auto|bypass|plan
      --place terminal|held|panel      Where the session opens. See Sessions
      --parent ID
      --after A,B              Wait until these tasks are done before it may start. '' clears
      --check COMMAND          A command that must succeed in the task's folder for its work to
                               be acceptable. Repeat for more. edit --no-checks clears them.
                               Only the user sets these: they run in the user's name
      --check-preset NAME      Add a check command from .entomatica/checks.json by name. Repeat
                               for more. Only the user sets these
      --allow-unlisted         Allow this task's model even when ui.strict_models is enabled.
                               Only the user sets this
      --deliver N              Bring this worktree task's work into the project's branch every N
                               turns and when its session ends, or with 0 not by itself (edit
                               only, and only the user). Works on a task in a session too
  deliver ID [--due | --anyway]
                               Bring a worktree task's work into the project's branch now, while
                               the task goes on: commit what is loose in its folder (a new file
                               that looks like a secret is left out and named), merge the
                               project's branch into the task's there, and move the project
                               folder up to it by a fast-forward that never replaces an ignored
                               file. Nothing is pushed, checked, removed or marked done. Refused
                               while its session is writing (a turn under way, a sub-agent
                               open), unless --anyway; refused, by name, for uncommitted changes
                               in the project folder to files the task changed, and for a
                               conflict, which is left for the task's folder. --due delivers only
                               if one is due by itself, and says so when not. Only the user
  done ID                      Mark a task complete, from Review, Queued or Failed. Not while a
                               session runs, starts or was lost and not resolved. A worktree
                               task's folder and branch are left as they are
  requeue ID [--fresh]         Return a reviewed, failed or finished task to Queued. Its next
                               start resumes the same conversation, or a new one with --fresh
  resolve ID                   Confirm a lost session has stopped and move it to Review
  handoff ID                   Ask a task's session to write a handoff doc in docs/handoffs
  continue ID [--handoff NAME | --no-handoff] [--next | --account A] [--provider P] [--model M] [--effort E]
                               Queue a task whose session has ended to carry on in a new
                               conversation, on this account or another. Its first prompt is built
                               from what was asked last, the task, the files written, how the
                               checks stand, and the handoff doc its session wrote or else its
                               last answer. Nothing is started: that is  start ID.
                               --next picks the sign-in: the first of the provider's, in your
                               order, that is not at a limit, signed out, or one this task stopped
                               at a limit on in the last five hours
  continue ID --next --check   Say as JSON where --next would send the task, and why each other
                               sign-in was passed over. Nothing is changed
  check ID [--timeout N] [--pause] | check --catalogue [--json]
                               Run the task's checks where its work is, in this terminal, and
                               record how they went. --timeout N sets a per-check limit in
                               seconds (1..=86400). --catalogue lists presets from
                               .entomatica/checks.json. --pause, here and on finish, waits for
                               Enter at the end, for a client's terminal that closes with it
  changes ID [--json]          The files a task changed: on its branch, and not yet committed
  finish ID [--push] [--pr-on-reject] [--stop] [--kill-helpers] [--keep-worktree] [--verbose] [--check-timeout N] [--message T] [--skip-checks] [--pause]
                               A worktree task in one step: commit what is loose in its folder,
                               merge the project's branch into the task's there, run its checks,
                               bring the result into the project's branch, end leftover helpers,
                               remove the folder and branch, prune stale worktrees, and mark it
                               done. --keep-worktree (or pref ui.prune-worktree-on-finish=false)
                               keeps the folder and branch after finishing. A conflict or failed
                               check stops it before the project folder is touched. --stop asks a
                               running task to stop cleanly first; --pr-on-reject pushes the task
                               branch and opens a PR if pushing the project branch is rejected.
                               Pushes only with --push
  merge ID                     Bring a worktree task's branch into the project's current branch.
                               Refuses while the task has uncommitted changes. Never pushes
  discard ID [--force]         Remove a worktree task's folder and branch. Git refuses to lose
                               uncommitted or unmerged work without --force
  close ID                     Close a worktree task whose work is in the project's branch
                               already: in Review with its session ended, every task below it
                               done, its folder clean (files git does not track count), and every
                               commit of its branch in the branch the project is on. Its folder
                               and branch are removed and it is marked done. Nothing is committed,
                               merged or pushed, and the project folder is not touched. A session
                               may close a task opened under its task's delegation
  delegate ID [--open N] [--total N] [--depth N] [--running N]
                               Every task's session may run subtasks of its own by default;
                               pref ui.auto_delegate --value 0  turns that off for the board.
                               This sets one task's limits. Let a task's session start, stop, edit and close the tasks it opens
                               and those they open, within limits: open at once (4), opened in all
                               (100), levels below it (4, at most 8), running at once (the board's
                               limit, and never more). A task it opens starts with a permission no
                               wider than its parent's, and it is left a message when one ends its
                               turn, asks a question or ends. Each thing it does is on both tasks'
                               records, in show ID. Again with limits changes them; with none, says
                               them. Only the user
  delegate ID --off            Remove what  delegate ID  set. The tasks opened stay as they are
  delete ID                    Remove a task that is not in a session
  schedule ID --after-reset | --at TIME | --cancel
                               Have a queued task start by itself later: after the next reset of
                               its sign-in (the one its own stop at a limit named, else that of its
                               most-used window, else its next reset of any window), or at TIME
                               (08:00, 2026-12-21 08:00, a time with its zone, or seconds since
                               1970). Nothing is started now, and Start still starts it at once.
                               next passes it over until its time. Changing its sign-in cancels a
                               schedule made after a reset. Only the user
  schedule ID --take           Run by an editor window, not typed: take a start whose time has
                               come, then start the task where it opens, as Start would. Exactly
                               one caller is answered 0 (taken: the schedule is gone). Otherwise
                               nothing changes: 2 its time has not come, 3 no free slot, 4 it waits
                               for other tasks, 5 it has no scheduled start (taken, cancelled or
                               started already)

Sessions
  start ID|next [--detach] [-- PROGRAM ...]
                               Start a task where it says it opens:
                                 terminal  in this terminal, which then owns the session.
                                           Closing it ends the program and moves the task
                                           to Review, as a stop does
                                 held      in a terminal the command holds, shown here. It keeps
                                           running when this terminal or the editor closes
                                 panel     in the provider's panel, once an editor opens it
                               With no program, the task's provider is started with its prompt,
                               model, effort, account and permission. With one, it is held.
  run ID|next [-- PROGRAM ...] Start a task in this terminal, whatever it says
  attach ID                    Watch a held session and type into it. Ctrl+] leaves it running
  attach ID --frames [--history N]
                               The same for a program that draws the session itself, not a
                               person: framed size, screen, keys and exit over standard input and
                               output, with up to N lines that scrolled off. Closing input leaves it
  type ID [--text T | --text-file F] [--key K]... [--enter]
                               Type into a held session from anywhere
  screen ID [--lines N]        Read a held session's terminal as text: its last 60 lines, or N
  stop ID                      End a session. A held one is ended by its holder. One in the
                               foreground of a terminal, or in Claude Code's panel, is ended by
                               the command that runs it, which finds the request within a second,
                               ends the program and what it started, and moves the task to
                               Review. For a task in Antigravity's panel, the editor window that
                               has its conversation is asked to cancel it. For one in Codex's
                               panel, its owner interrupts the running turn. A session whose
                               owner has gone is refused: resolve it
  panel ID                     Run by an editor window, not typed: own an Antigravity task that
                               start ID set aside for the panel, while the window runs its
                               conversation in Antigravity's panel. It starts no program and
                               speaks JSON lines. Out first: {\"ready\": {task, attempt, title,
                               folder, project, worktree, prompt, model, effort, conversation,
                               permission, permission_note}}. In: {\"conversation\": ID, \"model\":
                               M}, answered {\"recorded\": ID} before the first message is sent;
                               {\"state\": \"running\"|\"waiting\"|\"idle\"}; {\"end\": \"stopped\"|
                               \"failed\"|\"gone\"|\"closed\", \"why\": T}. Out {\"ask\": \"stop\"} when
                               stop ID is run, answered by {\"end\": \"stopped\"} within 15 seconds.
                               Last out: {\"ended\": {state, how, why}}. Input that closes with no
                               end ends the attempt as interrupted
  panel ID --window PID        For a Codex task: run by the editor window whose extension host is
                               PID and whose Codex runs through entomatica-codex. The owner talks
                               to that window's Codex server itself. Out first: the ready line as
                               above, with window. Then {\"open\": {uri, editor, thread}}: open the
                               thread in Codex's panel. Its prompt goes once the extension names
                               the thread, within 30 seconds, or the attempt fails. In: {\"send\":
                               T}, a new turn when none runs and nothing waits for an answer,
                               answered {\"sent\": {turn}} or {\"error\": T}; {\"end\": ...} as
                               above. A stop interrupts the turn. Last out: {\"ended\": ...}
  send ID --text T | --text-file F
                               Leave a message for a task. A held session gets it typed
  receive [ID]                 Print and clear the messages left for a task

Models
  models [--provider P] [--json]
                               What each provider's own program listed when it was last asked:
                               each choice a menu offers, the id it runs, and its efforts. With
                               --json also its permissions, in its own names
  models sync [--provider P] [--account A]
                               Ask the providers' own programs now and keep what they list. No
                               prompt is sent and no model is called. A task's short model name
                               (opus, sol) then starts on the newest listed id of that name

Helpers
  title ID [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]
                               Ask a model for a task's title, in this terminal, which shows who
                               is asked, the whole command line, what is sent and the answer. It
                               is sent the task's prompt and last answer, and gets no tools and
                               no saved conversation. The answer becomes the title unless the
                               title changed meanwhile, and a receipt of the call is kept in
                               .entomatica/helpers. By default: the task's provider if it is
                               claude or codex, else claude; the task's sign-in for its own
                               provider, else the provider's own; haiku, or for Codex the newest
                               Luna model it listed (models sync); low effort. Grok and
                               Antigravity cannot be asked yet. --pause waits for Enter at the
                               end, as on check and finish
  refine --draft-file F [--answers-file A] [--result-file R] [--provider claude|codex]
         [--account A] [--model M] [--effort E] [--pause]
                               Ask a model to make a draft prompt clearer before it becomes a
                               task, in this terminal, which shows who is asked, the whole
                               command line, what is sent, and what the model writes as it comes.
                               It is sent the draft, the answers of an earlier round, and the
                               opening of the project's AGENTS.md (else CLAUDE.md) and README.md
                               with a summary of its files, and gets no tools and no saved
                               conversation. A handoff doc, by the line Load handoff writes first
                               or by its path in docs/handoffs, becomes a task prompt for a new
                               session. What comes back is a revised draft, a note that it is
                               already clear, or up to three questions with suggested answers. A
                               second round with --answers-file, a JSON list of question and
                               answer pairs, {\"question\": ..., \"answer\": ...}, where an
                               empty answer is left unanswered, must give a draft. The draft file
                               is never changed. The result is kept in the call's receipt in
                               .entomatica/helpers and, with --result-file, written whole to R,
                               only when it can be used. By default: claude on the provider's own
                               sign-in, at Fable and max effort; for Codex the newest Astra model
                               it listed (models sync) at the highest effort listed for it. At
                               most ten minutes. Exits 1 when nothing usable came back

Accounts
  account list                 The provider sign-ins tasks can run on: each provider's own, the
                               ones you named, and each folder found in ~/.claude-accounts,
                               ~/.codex-accounts and ~/.grok-accounts, which goes by its folder's
                               name. With each, who is signed in and how much is used, as its
                               program last said
  account usage --json         Every sign-in with what its program last said, for a client
  account sync [--provider P [--account NAME]] [--fresh SECONDS] [--json]
                               Ask the providers' own programs now who is signed in and how much
                               of each allowance is used, and keep the answers, each also in the
                               sign-in's history. No prompt is sent and no model is called. With
                               --fresh, a sign-in asked less than that long ago is left alone.
                               What a task's sessions moved is worked out from readings taken
                               within 15 minutes before a run started and after it ended, and when
                               a window runs out at the present rate from the readings of the
                               last 2 hours (12 for a window of a day or more)
  account new NAME --provider P
                               Make an empty folder for another sign-in, listed from then on as
                               NAME (claude, codex and grok). Sign in to it with account login
  account login --provider P [--account NAME] [--pause]
  account logout --provider P [--account NAME] [--pause]
                               Run the provider's own sign-in or sign-out in this terminal, for
                               that sign-in or else the provider's own, then ask its program who
                               is signed in now
  account move --provider P (--account NAME | --own) (--up | --down)
                               Put a sign-in earlier or later among its provider's. They are
                               listed in that order
  account add NAME --provider P [--dir FOLDER]
                               Name a sign-in. FOLDER is where the provider's own program keeps
                               it. Without one, the provider's default folder is meant
  account remove NAME --provider P
                               Forget a name you gave: the folder and its sign-in are left alone.
                               A folder account new made is moved out of the way whole, once
                               nobody is signed in there, and you are told where it went. A
                               folder found anywhere else is never moved
  usage daily [--days N] [--json]
                               For each of the last N days (14), each sign-in a task ran on and
                               each task under it: the points each window moved while the tasks
                               ran, measured from the readings kept, with runs that crossed a
                               reset, unknown runs, runs at the same time as another task's on the
                               sign-in, and runs that crossed midnight. A run counts on the day it
                               ended. Sessions at the same time on a sign-in share its windows
  account limits [--json]      The sign-ins a session was last seen to stop at a usage limit on.
                               One is pointed out where it is picked, and nothing is refused. The
                               note goes when a turn on that sign-in next ends as usual
  account limits forget --provider P [--account NAME]
                               Forget such a note now

Clients
  follow [--events N]          Stay connected and print one JSON line for each change: the board,
                               new events (the last N first, 400 by default), preferences, the look,
                               accounts, what each sign-in's program last said (usage), and the
                               screens a client asks for on its input
  look [--set-file F | --reset]
                               The look every board and client shares, one JSON object. The command
                               keeps it and never reads inside it
  pref [KEY [--value V | --value-file F | --clear]]
                               A client's small settings for this board. Names start with ui.

Wave 3 (Parity)
  chat post|read ...           Append-only chat board; priority notes target parent cards only
  claim|claim-tree|transfer|request-takeover|approve|deny ...
                               Take over abandoned cards; approve/deny need the user (--user or --token)
  subagent brief|gate|hooks|roles
                               Scoped sub-agent briefs, receipt gates and card hook config
  profiles list|show|save|delete|verify|templates|apply|check ...
                               Capability profiles, strict attestations and delegable subset checks
  plans list|preview|approve|run|archive|resolve-path|plan-first|dag ...
                               Versioned plans (v1/v2), worktree path resolver and DAG scheduler
  runs create|approve|show|report|pause|resume|stop|archive|recover|watcher|lease|assign|submit|readiness|export ...
                               Governed runs, leases, readiness gate and SHA-256 evidence manifests
  council members|save|package|judge|reconcile|override|specs ...
                               Milestone council packages, stale-digest checks and reconciliation
  helpers list|show|replay|regression ...
                               List, read and replay helper receipts offline; run fixture regression

Example
  entomatica init 3
  entomatica add --worktree --provider claude --place held --prompt \"Review the navigation\" \"Navigation\"
  entomatica start next

Only run a program you trust. A worktree separates changes, it is not a sandbox.";

fn number(s: &str) -> Result<u32> {
    s.parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .context("Expected a positive integer")
}

fn own_checked() -> Result<Option<u32>> {
    match env::var("ENTOMATICA_TASK") {
        Ok(v) => {
            let id = v
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .with_context(|| format!("ENTOMATICA_TASK must be a positive integer, got {v:?}"))?;
            Ok(Some(id))
        }
        Err(env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e).context("Reading ENTOMATICA_TASK"),
    }
}

// Visibility and control of a running session stay with the user. A session asks for these by
// leaving a message, and the user decides.
fn user_only(what: &str) -> Result<()> {
    ensure!(
        own_checked()?.is_none(),
        "Only the user {what}. From a session, leave a message with  entomatica send ID --text ..."
    );
    Ok(())
}

/// A task named by number, or `self` for the task whose session is asking.
fn target(s: &str) -> Result<u32> {
    if s == "self" {
        return own_checked()?.context("self works only inside a session this command started");
    }
    number(s)
}

fn parse_id_list(raw: Option<String>, flag: &str) -> Result<Vec<i64>> {
    let Some(text) = raw else {
        return Ok(Vec::new());
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in text.split(',') {
        let item = part.trim();
        ensure!(!item.is_empty(), "{flag}: empty task id in {text:?}");
        let id = item
            .parse::<i64>()
            .with_context(|| format!("{flag}: invalid task id {item:?}"))?;
        ensure!(id > 0, "{flag}: task id must be positive, got {id}");
        out.push(id);
    }
    Ok(out)
}

fn task_entries(db: &Board, tasks: Vec<crate::board::Task>) -> Result<Vec<crate::setup::TaskEntry>> {
    use std::collections::HashSet;
    let mut adopted = HashSet::new();
    if let Ok(mut stmt) = db.conn().prepare(
        "SELECT DISTINCT k.task FROM tickets k JOIN tasks t ON t.id = k.task AND t.attempt = k.attempt WHERE k.claimed IS NOT NULL",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, u32>(0)) {
            for id in rows.flatten() {
                adopted.insert(id);
            }
        }
    }
    let mut completing = HashSet::new();
    let mut cancelled = HashSet::new();
    if let Ok(mut stmt) = db.conn().prepare(
        "SELECT task, key, value FROM facts WHERE key IN ('completing', 'vault', 'cancelled')",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (task_id, key, val) in rows.flatten() {
                let trimmed = val.trim();
                let truthy = !trimmed.is_empty()
                    && !trimmed.eq_ignore_ascii_case("false")
                    && trimmed != "0";
                match key.as_str() {
                    "completing" if truthy => {
                        completing.insert(task_id);
                    }
                    "vault" => {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            if v.get("state").and_then(|s| s.as_str()) == Some("uploading") {
                                completing.insert(task_id);
                            }
                        }
                    }
                    "cancelled" if truthy => {
                        cancelled.insert(task_id);
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(tasks
        .into_iter()
        .map(|t| {
            let is_adopted = adopted.contains(&t.id);
            let is_completing = t.state == "completing" || completing.contains(&t.id);
            let is_cancelled = t.state == "cancelled" || cancelled.contains(&t.id);
            crate::setup::TaskEntry {
                id: t.id,
                title: t.title,
                state: t.state,
                group: t.group.to_owned(),
                place: t.place,
                isolated: t.isolated,
                pid: t.pid,
                held: t.held,
                session: t.session,
                worktree: t.isolated.then(|| crate::session::folder(&db.project, t.id)),
                branch: t.isolated.then(|| format!("entomatica/{}", t.id)),
                updated_at: t.updated,
                adopted: is_adopted,
                completing: is_completing,
                cancelled: is_cancelled,
            }
        })
        .collect())
}

fn subagent_git_dir(proj: &Path, stdin: &str) -> PathBuf {
    let Ok(event) = serde_json::from_str::<serde_json::Value>(stdin) else {
        return proj.to_path_buf();
    };
    let Some(cwd_str) = event.get("cwd").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
        return proj.to_path_buf();
    };
    let cwd = Path::new(cwd_str);
    if !cwd.is_dir() {
        return proj.to_path_buf();
    }
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/');
        if cfg!(windows) { s.to_ascii_lowercase() } else { s.to_owned() }
    };
    let (Ok(proj_real), Ok(cwd_real)) = (std::fs::canonicalize(proj), std::fs::canonicalize(cwd)) else {
        return proj.to_path_buf();
    };
    let pn = norm(&proj_real);
    let cn = norm(&cwd_real);
    if cn == pn || cn.starts_with(&format!("{pn}/")) {
        return cwd_real;
    }
    if let (Ok(pc), Ok(cc)) = (
        crate::session::read_git(&proj_real, &["rev-parse", "--git-common-dir"]),
        crate::session::read_git(&cwd_real, &["rev-parse", "--git-common-dir"]),
    ) {
        let resolve = |base: &Path, raw: &str| {
            let p = Path::new(raw.trim());
            let joined = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
            std::fs::canonicalize(&joined).ok().map(|c| norm(&c))
        };
        if let (Some(a), Some(b)) = (resolve(&proj_real, &pc), resolve(&cwd_real, &cc)) {
            if a == b {
                return cwd_real;
            }
        }
    }
    proj.to_path_buf()
}

struct Opts {
    values: Vec<(String, String)>,
    switches: Vec<String>,
    rest: Vec<String>,
    /// Everything after `--`, untouched: a program and its arguments.
    tail: Option<Vec<OsString>>,
}

impl Opts {
    fn parse(args: &[OsString], valued: &[&str], switches: &[&str]) -> Result<Self> {
        let mut out = Self {
            values: Vec::new(),
            switches: Vec::new(),
            rest: Vec::new(),
            tail: None,
        };
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--" {
                out.tail = Some(args[i + 1..].to_vec());
                break;
            }
            let arg = args[i].to_str().context("Arguments must be text")?;
            if let Some(name) = arg.strip_prefix("--") {
                if switches.contains(&name) {
                    out.switches.push(name.to_owned());
                } else if valued.contains(&name) {
                    i += 1;
                    let value = args
                        .get(i)
                        .with_context(|| format!("--{name} needs a value"))?
                        .to_str()
                        .context("Arguments must be text")?;
                    out.values.push((name.to_owned(), value.to_owned()));
                } else {
                    bail!("Unknown option --{name}. Run entomatica --help");
                }
            } else {
                out.rest.push(arg.to_owned());
            }
            i += 1;
        }
        Ok(out)
    }

    fn get(&self, name: &str) -> Option<String> {
        self.values
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    fn all(&self, name: &str) -> Vec<String> {
        self.values
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }

    /// Text given directly or in a file, for prompts and messages too long for a command line.
    fn text(&self, name: &str) -> Result<Option<String>> {
        let file = format!("{name}-file");
        match (self.get(name), self.get(&file)) {
            (Some(_), Some(_)) => bail!("Use --{name} or --{file}, not both"),
            (Some(text), None) => Ok(Some(text)),
            (None, Some(path)) => Ok(Some(
                std::fs::read_to_string(&path).with_context(|| format!("Cannot read {path}"))?,
            )),
            (None, None) => Ok(None),
        }
    }

    fn one(&self, usage: &str) -> Result<&str> {
        ensure!(self.rest.len() == 1, "Use {usage}");
        Ok(&self.rest[0])
    }

    fn fields(&self, db: &mut Board) -> Result<Fields> {
        let fields = Fields {
            prompt: self.text("prompt")?,
            provider: self.get("provider"),
            model: self.get("model"),
            effort: self.get("effort"),
            account: self.get("account"),
            permission: self.get("permission"),
            place: self.get("place"),
            parent: self.get("parent").map(|p| target(&p)).transpose()?,
            after: self
                .get("after")
                .map(|list| {
                    list.split(',')
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(target)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?,
            checks: match (self.all("check"), self.has("no-checks")) {
                (given, true) if !given.is_empty() => bail!("Use --check or --no-checks, not both"),
                (_, true) => Some(Vec::new()),
                (given, false) if given.is_empty() => None,
                (given, false) => Some(given),
            },
            source: None,
            opener: None,
        };
        // A check is a command run in the user's name, with no question asked when it runs.
        ensure!(
            fields.checks.is_none() || own_checked()?.is_none(),
            "Only the user sets a task's checks. Say in the task's prompt what its work must pass"
        );
        if let Some(p) = fields.provider.as_deref().filter(|p| !p.is_empty()) {
            ensure!(
                PROVIDERS.contains(&p),
                "Unknown provider {p}. Use one of: {}",
                PROVIDERS.join(", ")
            );
        }
        if let Some(p) = fields.permission.as_deref().filter(|p| !p.is_empty()) {
            ensure!(
                PERMISSIONS.contains(&p),
                "Unknown permission {p}. Use one of: {}",
                PERMISSIONS.join(", ")
            );
        }
        // A session may not hand a task more freedom than the user gave the session itself: no
        // permission wider than its own task's, as the original's `childPermission` holds a card
        // that another card makes to its maker's own (src/board.ts).
        if let (Some(me), Some(p)) = (own_checked()?, fields.permission.as_deref()) {
            let mine = db.task(me).map(|task| task.permission).unwrap_or_default();
            ensure!(
                p != "bypass" || mine == "bypass",
                "Only the user can let a task skip permission checks"
            );
            ensure!(
                crate::board::delegation::width(p) <= crate::board::delegation::width(&mine),
                "Only the user can give a task a wider permission than this session's own task has, which is {}",
                if mine.is_empty() { "the provider's own default" } else { mine.as_str() }
            );
        }
        Ok(fields)
    }
}

// Whether an edit sets anything of how the task starts.
fn changes(f: &Fields) -> bool {
    f.prompt.is_some()
        || f.provider.is_some()
        || f.model.is_some()
        || f.effort.is_some()
        || f.account.is_some()
        || f.permission.is_some()
        || f.place.is_some()
        || f.parent.is_some()
        || f.after.is_some()
        || f.checks.is_some()
}

const FIELDS: [&str; 11] = [
    "prompt",
    "prompt-file",
    "provider",
    "model",
    "effort",
    "account",
    "permission",
    "place",
    "parent",
    "after",
    "check",
];

// The project a command is about: the one named, the one a session was started for, or the
// nearest folder above this one that holds a board. A session in a task's own worktree is
// several folders below its board.
fn project(named: Option<PathBuf>, creating: bool) -> Result<PathBuf> {
    let here = env::current_dir()?;
    let root = match named {
        Some(dir) => dir,
        None if creating => here,
        None => match env::var_os("ENTOMATICA_PROJECT").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => here
                .ancestors()
                .find(|dir| dir.join(".entomatica").join("board.sqlite3").is_file())
                .map(Path::to_path_buf)
                .unwrap_or(here),
        },
    };
    let project = root
        .canonicalize()
        .context("Cannot open project directory")?;
    ensure!(project.is_dir(), "Choose a project directory");
    Ok(project)
}

fn given(tail: Vec<OsString>, id: u32) -> Result<hold::Spec> {
    let (name, args) = tail.split_first().context("Name the program after --")?;
    let args = args
        .iter()
        .map(|a| a.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .context("Arguments for a held session must be text")?;
    let program = program::find(name)?;
    Ok(hold::Spec {
        id: Some(id),
        program: program
            .to_str()
            .context("The program's path must be text")?
            .to_owned(),
        args,
        ..hold::Spec::default()
    })
}

// What to hold for a task that starts its own provider. Nothing a board stores is started until
// the user has said the board is theirs.
fn planned_task(db: &mut Board, mut task: crate::board::Task, shown: Shown) -> Result<(provider::Plan, u32)> {
    home::require(db)?;
    let id = task.id;
    ensure!(
        task.state == "queued",
        "Task #{id} is {}. Only a queued task can start",
        task.state
    );
    if crate::session::forget_unbegun(db, &task)? {
        task.session.clear();
    }
    task.attempt += 1;
    // An attempt that carries the task on starts with the prompt written for that.
    task.prompt = db.opening(id, task.attempt, &task.prompt)?;
    // On a task's first attempt, inject linked Obsidian (F85) or Asana (F64) context if present.
    if task.attempt == 1 {
        if let Some(raw) = db.fact(id, "context")? {
            if let Ok(link) = serde_json::from_str::<crate::context_store::ContextLink>(&raw) {
                match link {
                    crate::context_store::ContextLink::Obsidian { folder, note, .. } => {
                        let obs = crate::context_store::ObsidianLink { folder, note };
                        match crate::context_store::obsidian_prompt_context(&obs, None) {
                            Ok(ctx) => task.prompt = crate::context_store::inject_context(&task.prompt, &ctx.block),
                            Err(err) => eprintln!("Obsidian context warning for #{id}: {err:#}"),
                        }
                    }
                    crate::context_store::ContextLink::Asana { task_gid, .. } => {
                        let sources = [
                            crate::context_store::TokenSource::default_env(),
                            crate::context_store::TokenSource::secret_get("ASANA_TOKEN"),
                        ];
                        match crate::context_store::resolve_asana_token(&sources)
                            .and_then(crate::context_store::AsanaClient::new)
                            .and_then(|client| client.task_context(&task_gid, None))
                        {
                            Ok(ctx) => task.prompt = crate::context_store::inject_context(&task.prompt, &ctx.block),
                            Err(err) => eprintln!("Asana context warning for #{id}: {err:#}"),
                        }
                    }
                }
            }
        }
        // F176: inject linked GitHub issue context on attempt 1.
        if let Some(n) = db
            .fact(id, "issue")?
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|n| *n > 0)
        {
            match crate::pr::issue_prompt_context(&db.project, n) {
                Ok(block) => task.prompt = crate::context_store::inject_context(&task.prompt, &block),
                Err(err) => eprintln!("GitHub issue context warning for #{id}: {err:#}"),
            }
        }
    }
    // A short name runs the newest id its provider listed when it was last asked.
    let allow_unlisted = db.fact(task.id, "allow_unlisted")?.as_deref() == Some("1");
    let (runs, note) = models::started_checked(db, &task, allow_unlisted)?;
    if let Some(note) = note {
        eprintln!("{note}");
    }
    task.model = runs;
    Ok((provider::plan(db, &task, shown)?, task.attempt))
}

fn provided_task(db: &mut Board, task: crate::board::Task) -> Result<hold::Spec> {
    let id = task.id;
    let (plan, attempt) = planned_task(db, task, Shown::Held)?;
    Ok(hold::Spec {
        id: Some(id),
        attempt: Some(attempt),
        program: plan
            .program
            .to_str()
            .context("The program's path must be text")?
            .to_owned(),
        args: plan.args,
        env: plan.env,
        unset: plan.unset,
        session: plan.session,
        ..hold::Spec::default()
    })
}

// Start a task where it says it opens.
fn begin_task(db: &mut Board, task: &crate::board::Task, detach: bool, tail: Option<Vec<OsString>>) -> Result<u8> {
    let id = task.id;
    crate::horizon::observe_started_warn(db, id);
    match (tail, task.place.as_str()) {
        (Some(_), "panel") => bail!(
            "Task #{id} opens in its provider's panel, which starts the provider itself. Leave out the program, or change where it opens with  entomatica edit {id} --place held"
        ),
        (Some(tail), _) => session::start(db, given(tail, id)?, detach),
        (None, "panel") => {
            home::require(db)?;
            session::ticket(db, id)
        }
        (None, "terminal") if !detach => {
            let (plan, attempt) = planned_task(db, task.clone(), Shown::Terminal)?;
            session::run(db, Some(id), Program::Planned(plan, attempt))
        }
        (None, _) => {
            let spec = provided_task(db, task.clone())?;
            session::start(db, spec, detach)
        }
    }
}

fn check_launch_guards(db: &mut Board, task: &crate::board::Task, anyway: bool) -> Result<()> {
    // F175: opt-in strict limit refusal (default stays warning-only).
    let strict = crate::limits::rules::switched_on(
        db.pref(crate::limits::rules::STRICT_PREF)?.as_deref(),
    );
    if let Some(why) = crate::limits::refusal(
        task.id,
        &task.provider,
        &task.account,
        strict,
        anyway,
    ) {
        bail!("{why}");
    }
    // F110: enforce pinned capability profile strict verification before starting (fail closed).
    let board_profiles = crate::profiles::load_board_profiles(&db.project)?;
    if let Some(assigned) = board_profiles.task_profiles.get(&task.id) {
        crate::profiles::check_start(
            &home::dir()?,
            &assigned.snapshot,
            &task.provider,
            crate::vault::sha256_hex,
        )?;
    }
    Ok(())
}

// The task whose session asks this of task `id`, when it asks by delegation.
fn delegator(db: &mut Board, id: u32) -> Result<Option<u32>> {
    match own_checked()? {
        Some(me) if db.delegator(me, id)? => Ok(Some(me)),
        _ => Ok(None),
    }
}

// A start asked for by the session of a task that holds a grant of delegation, of a task opened
// under it. It starts where it opens, and never in the asking session's own terminal, which nobody
// watches: a task that opens in a terminal is held instead, where the user can watch it, type into
// it and stop it with  attach ID.
fn delegated_start_task(db: &mut Board, me: u32, task: &crate::board::Task) -> Result<u8> {
    let id = task.id;
    db.acting(me, id, "starts a task")?;
    ensure!(
        task.state == "queued",
        "Task #{id} is {}. Only a queued task can start",
        task.state
    );
    let holder = db.under_grant(me)?.unwrap_or(me);
    db.may_run(holder)?;
    let outcome = begin_task(db, task, true, None);
    let outcome = started(db, Some(id), outcome);
    if outcome.is_ok() {
        let at = if task.place == "panel" { "for its provider's panel" } else { "held" };
        db.acted(
            me,
            id,
            &format!("Started #{id}, {at}"),
            &format!("Started by #{me} under its delegation, {at}"),
        )?;
    }
    outcome
}

// A task opened under a grant counts against that grant's limit on running tasks whichever
// session starts it: the grant's holder by its own route above, any other session here. What the
// user starts counts against nothing.
fn counted_for(db: &mut Board, task: &crate::board::Task) -> Result<()> {
    if own_checked()?.is_none() {
        return Ok(());
    }
    if let Some(holder) = task.delegated_under.filter(|_| task.state == "queued") {
        if db.grant(holder)?.is_some() {
            db.may_run(holder)?;
        }
    }
    Ok(())
}

// A grant's limits, with how much of each is used, in words.
fn limits_said(grant: &serde_json::Value) -> String {
    let n = |key: &str| grant[key].as_u64().unwrap_or(0);
    let used = |key: &str| grant["used"][key].as_u64().unwrap_or(0);
    format!(
        "{} open at once ({} open now), {} in all ({} opened), {} level{} deep, {} running at once ({} running now)",
        n("open"),
        used("open"),
        n("total"),
        used("total"),
        n("depth"),
        if n("depth") == 1 { "" } else { "s" },
        n("running"),
        used("running"),
    )
}

// A start that fails is kept in the record of errors, with the task it was for.
fn started(db: &mut Board, id: Option<u32>, outcome: Result<u8>) -> Result<u8> {
    if let Err(error) = &outcome {
        faults::note(db, "start", id, "", &format!("{error:#}"));
    }
    outcome
}

// Leave a message for a task. A held session at its prompt reads it at once. It is never typed
// into a session that is asking the user something, where Enter would be an answer. Another
// session's message is typed only when the program has said its turn is over, and not after a reply
// that ends in a question, whose answer is the user's to give.
fn leave(db: &mut Board, id: u32, text: &str) -> Result<()> {
    let caller = own_checked()?;
    let note = db.note(id, caller, text)?;
    db.record(id, "note", &note.to_string())?;
    let task = db.task(id)?;
    let at_prompt = match caller {
        None => task.attention != "asked",
        Some(_) => {
            // A long reply is kept without its end, so whether that asks something is not known.
            let asked = db
                .turns(id, 1)?
                .last()
                .is_some_and(|turn| hooks::asks(&turn.reply) || turn.reply.chars().count() > crate::board::TURN_TEXT);
            task.attention == "idle" && !asked
        }
    };
    if task.held && at_prompt && attach::type_in(db, id, text.trim_end(), &[], true).is_ok() {
        // Typed in front of the session, so there is nothing left for it to fetch.
        db.receive(id, false)?;
        println!("Typed into #{id}");
    } else if task.attention == "asked" {
        println!("Left for #{id}, which is waiting for an answer from you. It reads the message with  entomatica receive");
    } else {
        println!("Left for #{id}. Its session reads it with  entomatica receive");
    }
    Ok(())
}

// Said when a task that started from a handoff doc is done and the doc is still offered.
fn handoff_left(db: &mut Board, id: u32) {
    let Ok(task) = db.task(id) else {
        return;
    };
    let named = handoff::of_prompt(&task.prompt).and_then(|said| handoff::named(&db.project, &said).ok());
    if let Some(doc) = named {
        println!(
            "It started from docs/handoffs/{}. Move that out of the list with  entomatica handoffs archive {}",
            doc.name, doc.name
        );
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub(crate) fn ago(at: u64) -> String {
    match now().saturating_sub(at) {
        s if s < 90 => format!("{s} s ago"),
        s if s < 5400 => format!("{} min ago", s / 60),
        s if s < 172_800 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

// Said where a sign-in is picked for a task that could be started: a session on it was last seen
// to stop at a usage limit. It is something seen and not a state, since no reset time is worked
// out, so the task is neither refused nor moved.
fn point_out(db: &mut Board, id: u32) -> Result<()> {
    let task = db.task(id)?;
    if matches!(task.state.as_str(), "starting" | "running" | "done") {
        return Ok(());
    }
    if let Some(stop) = limits::standing(&task.provider, &task.account) {
        eprintln!(
            "Note: the sign-in #{id} uses was seen at a limit {}: {}. #{id} is not refused or moved. See  entomatica account limits",
            ago(stop.at),
            view::clean(&stop.text)
        );
    }
    Ok(())
}

fn chosen(db: &mut Board, word: &str) -> Result<u32> {
    if word != "next" {
        return target(word);
    }
    db.snapshot()?
        .tasks
        .iter()
        .find(|t| t.state == "queued" && t.ready && t.schedule.as_ref().is_none_or(|s| s["due"] == true))
        .map(|t| t.id)
        .context("No queued task is ready to start. Nothing was started")
}

fn wait(db: &mut Board, ids: &[u32], after: Option<i64>, timeout: u64) -> Result<u8> {
    let mut cursor = match after {
        Some(n) => n,
        None => db.last_event()?,
    };
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut out = io::stdout().lock();
    loop {
        // A turn held for its background work settles when its hold ends, which may be by time.
        db.release_holds()?;
        let mut found = false;
        for event in db.events(None, cursor, 500)? {
            cursor = event.id;
            let watched = ids.is_empty() || ids.contains(&event.task);
            let settles = match event.kind.as_str() {
                "state" => matches!(event.data.as_str(), "review" | "failed" | "done"),
                "exit" => true,
                "attention" => matches!(event.data.as_str(), "asked" | "idle"),
                _ => false,
            };
            if watched && settles {
                writeln!(out, "{}", serde_json::to_string(&event)?)?;
                found = true;
            }
        }
        if found {
            writeln!(out, "{{\"through\":{cursor}}}")?;
            return Ok(0);
        }
        if Instant::now() >= deadline {
            writeln!(out, "{{\"through\":{cursor}}}")?;
            return Ok(2);
        }
        thread::sleep(Duration::from_millis(500));
    }
}

// How long until a time that is still to come.
fn until(at: u64) -> String {
    match at.saturating_sub(now()) {
        0 => "now".to_owned(),
        s if s < 90 => format!("in {s} s"),
        s if s < 5400 => format!("in {} min", s / 60),
        s if s < 172_800 => format!("in {} h", s / 3600),
        s => format!("in {} days", s / 86_400),
    }
}

// One sign-in as people read it: who is signed in, how much is used, and what was seen of it.
fn print_sign_in(row: &serde_json::Value, accounts: &[home::Account]) {
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    let provider = text("provider");
    let names: Vec<&str> = row["accounts"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
    let own = row["default"] == true;
    let name = match (own, names.is_empty()) {
        (true, true) => "its own sign-in".to_owned(),
        (true, false) => format!("its own sign-in, and {}", names.join(", ")),
        (false, _) => names.join(", "),
    };
    let asked = row["asked"].as_u64().unwrap_or(0);
    let who = match (row["signed_in"].as_bool(), text("email"), text("plan")) {
        _ if row["missing"] == true => "its program is not on this computer".to_owned(),
        _ if asked == 0 => "not asked yet".to_owned(),
        (Some(false), ..) => "nobody is signed in".to_owned(),
        (_, "", "") => if row["signed_in"] == true { "signed in".to_owned() } else { "not known".to_owned() },
        (_, "", plan) => format!("signed in, {plan}"),
        (_, email, "") => email.to_owned(),
        (_, email, plan) => format!("{email}, {plan}"),
    };
    println!("{provider:<12} {name:<28} {}", view::clean(&who));
    let under = |line: String| println!("{:<41} {line}", "");
    for account in accounts.iter().filter(|a| a.provider == provider && names.contains(&a.name.as_str())) {
        let folder = if account.dir.is_empty() { "the provider's default folder" } else { &account.dir };
        under(format!("{}: {folder}{}", account.name, if account.found { "  (found there)" } else { "" }));
    }
    let windows: Vec<String> = row["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|shown| Some((serde_json::from_value::<usage::Window>(shown.clone()).ok()?, shown["runs_out"].as_u64())))
        .map(|(w, out)| {
            let resets = w.resets.filter(|at| *at > now()).map(|at| format!(", starts again {}", until(at))).unwrap_or_default();
            let out = out.map(|at| format!(", runs out ~{}", crate::history::when(at, now()))).unwrap_or_default();
            format!("{} {}%{resets}{out}", view::clean(&usage::label(&w)), w.used.round())
        })
        .collect();
    if !windows.is_empty() {
        under(format!("{}   (read {})", windows.join("   "), ago(row["at"].as_u64().unwrap_or(0))));
    }
    if !text("error").is_empty() {
        under(format!("asked {}: {}", ago(asked), view::clean(text("error"))));
    }
    if let Some(stop) = limits::standing(provider, names.first().copied().filter(|_| !own).unwrap_or_default()) {
        under(format!("seen at a limit {}: {}", ago(stop.at), view::clean(&stop.text)));
    }
}

// One provider's sign-ins as people call them, in the order they stand in.
fn sign_in_names(provider: &str) -> Vec<String> {
    usage::rows()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["provider"] == provider)
        .map(|row| {
            let names: Vec<&str> = row["accounts"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
            match names.first() {
                Some(name) => (*name).to_owned(),
                None => "its own sign-in".to_owned(),
            }
        })
        .collect()
}

// Run a provider's own sign-in or sign-out in this terminal, as the sign-in named, then ask its
// program who is signed in now. What is typed and shown in between is the provider's own.
fn sign(provider: &str, account: &str, out: bool) -> Result<u8> {
    let dir = limits::of(provider, account)?;
    let found = provider::located(provider)?;
    let (shown, args) = program::line(&found, &provider::signing(provider, out, &dir))?;
    let mut command = std::process::Command::new(shown);
    command.args(args).current_dir(home::user()?);
    provider::as_sign_in(&mut command, provider, account)?;
    let who = if account.is_empty() { format!("{provider}'s own sign-in") } else { format!("{account} ({provider})") };
    println!("{} {who} with {}", if out { "Signing out" } else { "Signing in to" }, found.display());
    io::stdout().flush()?;
    let ended = command.status().with_context(|| format!("Could not start {}", found.display()))?;
    if !ended.success() {
        println!("Its program ended with an error.");
    }
    // What it says now, whichever way that went.
    let accounts = home::accounts()?;
    usage::sync(Some(provider), Some(account), 0)?;
    for row in usage::rows().as_array().into_iter().flatten() {
        if row["provider"] == provider && row["dir"] == dir.as_str() {
            print_sign_in(row, &accounts);
        }
    }
    Ok(u8::from(!ended.success()))
}

fn account(args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["provider", "dir", "account", "fresh"], &["json", "own", "up", "down", "pause"])?;
    let provider = || -> Result<String> {
        let p = o.get("provider").context("Name the provider with --provider")?;
        ensure!(
            PROVIDERS.contains(&p.as_str()),
            "Unknown provider {p}. Use one of: {}",
            PROVIDERS.join(", ")
        );
        Ok(p)
    };
    match o.rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["list"] | [] | ["usage"] => {
            if o.has("json") {
                if o.rest.first().is_some_and(|word| word == "usage") {
                    // Every sign-in, with what its program last said.
                    println!("{}", usage::rows());
                } else {
                    // The accounts, each with the stop its sign-in was last seen at, if any.
                    println!("{}", limits::accounts());
                }
                return Ok(0);
            }
            let accounts = home::accounts()?;
            let rows = usage::rows();
            let rows = rows.as_array().cloned().unwrap_or_default();
            for row in &rows {
                print_sign_in(row, &accounts);
            }
            if rows.iter().any(|row| row["asked"].as_u64().unwrap_or(0) == 0) {
                println!("Ask who is signed in and how much is used with  entomatica account sync");
            }
        }
        ["sync"] => {
            user_only("asks the providers' programs who is signed in and how much is used")?;
            let only = match o.get("provider") {
                Some(_) => Some(provider()?),
                None => None,
            };
            let fresh = match o.get("fresh") {
                Some(seconds) => seconds.parse().ok().context("--fresh takes a number of seconds")?,
                None => 0,
            };
            let went = usage::sync(only.as_deref(), o.get("account").as_deref(), fresh)?;
            if o.has("json") {
                println!("{}", usage::rows());
            } else {
                let accounts = home::accounts()?;
                let rows = usage::rows();
                for row in rows.as_array().into_iter().flatten() {
                    let asked = went.iter().any(|(sign_in, _, asked)| *asked && row["provider"] == sign_in.provider.as_str() && row["dir"] == sign_in.dir.as_str());
                    if asked {
                        print_sign_in(row, &accounts);
                    }
                }
                let left = went.iter().filter(|(_, _, asked)| !asked).count();
                if left > 0 {
                    println!("{left} asked less than {fresh} seconds ago were left alone.");
                }
            }
            // Nothing read at all is a failure. One program that is not installed is not.
            let asked: Vec<_> = went.iter().filter(|(_, _, asked)| *asked).collect();
            if !asked.is_empty() && asked.iter().all(|(_, reading, _)| reading.signed_in.is_none() && reading.windows.is_empty()) {
                return Ok(1);
            }
        }
        ["limits"] => {
            let rows = limits::rows();
            let rows = rows.as_array().cloned().unwrap_or_default();
            if o.has("json") {
                println!("{}", serde_json::Value::Array(rows));
            } else if rows.is_empty() {
                println!("No sign-in is noted at a usage limit.");
            } else {
                for row in &rows {
                    let text = |key: &str| row[key].as_str().unwrap_or_default();
                    let mut who: Vec<String> =
                        row["accounts"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_owned).collect();
                    if row["default"] == true {
                        who.push("its own sign-in here".to_owned());
                    }
                    if who.is_empty() {
                        who.push(text("dir").to_owned());
                    }
                    println!(
                        "{:<12} {:<24} {}: {} (task #{} of {})",
                        text("provider"),
                        who.join(", "),
                        ago(row["at"].as_u64().unwrap_or(0)),
                        view::clean(text("text")),
                        row["task"].as_u64().unwrap_or(0),
                        view::clean(text("project"))
                    );
                }
                println!("A note goes when a turn on that sign-in next ends as usual, or with  entomatica account limits forget --provider P [--account NAME]");
            }
        }
        ["limits", "forget"] => {
            user_only("forgets a noted usage limit")?;
            let p = provider()?;
            let account = o.get("account").unwrap_or_default();
            let who = if account.is_empty() { format!("{p}'s own sign-in here") } else { format!("{account} ({p})") };
            if limits::forget(&p, &account)? {
                println!("Forgot the stop noted for {who}.");
            } else {
                println!("No stop was noted for {who}.");
            }
        }
        ["new", name] => {
            user_only("makes a folder for a new sign-in")?;
            let p = provider()?;
            let made = home::sign_in_new(name, &p)?;
            println!(
                "Made {} for a new {p} sign-in, listed as {name}. Nobody is signed in there yet: sign in with  entomatica account login --provider {p} --account {name}",
                made.display()
            );
        }
        ["login" | "logout"] => {
            let out = o.rest[0] == "logout";
            user_only(if out { "signs a provider out" } else { "signs in to a provider" })?;
            let outcome = provider().and_then(|p| sign(&p, &o.get("account").unwrap_or_default(), out));
            return paused(o.has("pause"), outcome);
        }
        ["move"] => {
            user_only("puts the sign-ins in order")?;
            let p = provider()?;
            ensure!(o.has("up") != o.has("down"), "Say which way with --up or --down");
            let account = o.get("account");
            ensure!(o.has("own") != account.is_some(), "Say which sign-in with --account NAME or --own");
            let dir = limits::of(&p, &account.unwrap_or_default())?;
            let mut dirs: Vec<String> = usage::sign_ins().into_iter().filter(|s| s.provider == p).map(|s| s.dir).collect();
            ensure!(dirs.len() > 1, "{p} has one sign-in here, so there is no order to change");
            let at = dirs.iter().position(|placed| *placed == dir).context("That sign-in is not listed")?;
            let to = if o.has("up") { at.checked_sub(1) } else { Some(at + 1).filter(|to| *to < dirs.len()) };
            match to {
                Some(to) => {
                    dirs.swap(at, to);
                    home::set_order(&p, &dirs)?;
                }
                None => println!("It is already {}.", if o.has("up") { "first" } else { "last" }),
            }
            println!("{p}'s sign-ins, in order: {}", sign_in_names(&p).join(", "));
        }
        ["add", name] => {
            user_only("names a sign-in")?;
            home::account_add(home::Account {
                name: name.to_owned(),
                provider: provider()?,
                dir: o.get("dir").unwrap_or_default(),
                found: false,
            })?;
            println!("Named {name}. Sign in with the provider's own program if this folder is new.");
        }
        ["remove", name] => {
            user_only("removes a sign-in")?;
            let p = provider()?;
            if home::account_forget(name, &p)? {
                println!("Forgot {name}. Its folder and sign-in were left alone.");
                return Ok(0);
            }
            // Not a name: a folder that was found. Only one this command made is moved, and only
            // once nobody is signed in there, so that no sign-in is left where nobody looks.
            let folder = home::sign_in_made(name, &p)?;
            ensure!(
                usage::signed_in(&p, &home::spelled(&folder.to_string_lossy())) != Some(true),
                "Somebody is signed in on {name}. Sign it out first with  entomatica account logout --provider {p} --account {name}"
            );
            let (from, to) = home::sign_in_away(name, &p, now())?;
            println!(
                "Moved {name}'s folder, with its conversations, to {}. It is no longer listed. To bring it back, move it to {}",
                to.display(),
                from.display()
            );
        }
        _ => bail!("Use account list, account usage [--json], account sync [--provider P [--account NAME]] [--fresh SECONDS], account new NAME --provider P, account login --provider P [--account NAME], account logout --provider P [--account NAME], account move --provider P (--account NAME | --own) (--up | --down), account add NAME --provider P [--dir FOLDER], account remove NAME --provider P, account limits [--json] or account limits forget --provider P [--account NAME]"),
    }
    Ok(0)
}

// What the providers' own programs say they have. A list is the user's, not a board's.
fn listed(args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["provider", "account"], &["json"])?;
    let only = o.get("provider");
    if let Some(p) = &only {
        ensure!(
            PROVIDERS.contains(&p.as_str()),
            "Unknown provider {p}. Use one of: {}",
            PROVIDERS.join(", ")
        );
    }
    match o.rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            ensure!(o.get("account").is_none(), "--account goes with  models sync");
            let report = models::report(only.as_deref())?;
            if o.has("json") {
                println!("{report}");
                return Ok(0);
            }
            for row in report["providers"].as_array().into_iter().flatten() {
                let provider = row["provider"].as_str().unwrap_or_default();
                let choices = row["choices"].as_array().cloned().unwrap_or_default();
                if choices.is_empty() {
                    println!("{provider}: not asked yet. Ask with  entomatica models sync --provider {provider}");
                    continue;
                }
                let who = match row["account"].as_str().unwrap_or_default() {
                    "" => String::new(),
                    account => format!(", as {account}"),
                };
                println!("{provider}: asked {}{who}", ago(row["at"].as_u64().unwrap_or(0)));
                for choice in choices {
                    let text = |key: &str| choice[key].as_str().unwrap_or_default().to_owned();
                    let efforts: Vec<&str> = choice["efforts"].as_array().into_iter().flatten().filter_map(|e| e.as_str()).collect();
                    let runs = if text("value") == text("id") { String::new() } else { format!("  runs {}", text("id")) };
                    println!(
                        "  {:<28} {}{runs}{}{}{}",
                        text("value"),
                        text("label"),
                        if efforts.is_empty() { String::new() } else { format!("  effort: {}", efforts.join(", ")) },
                        if choice["default"] == true { "  (the provider's default)" } else { "" },
                        if choice["hidden"] == true { "  (hidden by the provider)" } else { "" },
                    );
                }
            }
        }
        ["sync"] => {
            user_only("asks a provider's program for its models")?;
            let account = o.get("account").unwrap_or_default();
            ensure!(
                account.is_empty() || only.is_some(),
                "Name the provider the account is for with --provider"
            );
            let asked: Vec<&str> = match &only {
                Some(p) => vec![p.as_str()],
                None => PROVIDERS.to_vec(),
            };
            let mut failed = 0;
            for (provider, went) in models::sync(&asked, &account, now() as i64)? {
                match went {
                    Ok(count) => println!("{provider}: {count} models listed"),
                    Err(why) => {
                        failed += 1;
                        println!("{provider}: not asked: {why}. The list kept from before is unchanged");
                    }
                }
            }
            // Nothing new at all is a failure. One provider that is not installed is not.
            return Ok(u8::from(failed == asked.len()));
        }
        _ => bail!("Use models [--provider P] [--json] or models sync [--provider P] [--account A]"),
    }
    Ok(0)
}

fn look(args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["set-file"], &["reset"])?;
    ensure!(o.rest.is_empty(), "Use look [--set-file F | --reset]");
    match (o.get("set-file"), o.has("reset")) {
        (Some(_), true) => bail!("Use --set-file or --reset, not both"),
        (Some(file), false) => {
            home::look_set(Path::new(&file))?;
            println!("Saved the look. Every board and client shares it.");
        }
        (None, true) => {
            if home::look_reset()? {
                println!("Removed the look. Clients go back to their own defaults.");
            } else {
                println!("No look was stored.");
            }
        }
        (None, false) => println!("{}", home::look()?),
    }
    Ok(0)
}

// A client's settings share the board's preferences table under names of their own, so that a
// client can never read or change the board's identity or anything else the command keeps there.
fn pref_name(key: &str) -> Result<&str> {
    ensure!(
        key.starts_with("ui.")
            && (4..=64).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)),
        "A preference's name starts with ui. and has 4 to 64 of a-z 0-9 . _ -"
    );
    Ok(key)
}

const POLICY_PREFS: [&str; 6] = [
    "ui.auto_delegate",
    "ui.auto_delegate_limits",
    "ui.strict_models",
    "ui.check_timeout_secs",
    "ui.repeat_stop_after",
    "ui.bypass_guard",
];

fn parse_check_timeout(raw: Option<String>) -> Result<Option<u64>> {
    match raw {
        None => Ok(None),
        Some(s) => Ok(Some(
            s.trim()
                .parse::<u64>()
                .ok()
                .filter(|&n| (1..=86_400).contains(&n))
                .context("Use a timeout in seconds from 1 to 86400")?,
        )),
    }
}

fn preset_commands(project: &Path, names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let presets = finish::load_catalogue(project)?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let preset = presets
            .iter()
            .find(|p| p.name == *name)
            .with_context(|| format!("No check preset named {name} in .entomatica/checks.json"))?;
        out.push(preset.command.clone());
    }
    Ok(out)
}

fn pref(db: &Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &["value", "value-file"], &["clear"])?;
    ensure!(
        o.rest.len() <= 1,
        "Use pref [KEY [--value V | --value-file F | --clear]]"
    );
    let value = o.text("value")?;
    let Some(key) = o.rest.first() else {
        ensure!(
            value.is_none() && !o.has("clear"),
            "Name the preference, as in  pref ui.pins --value [1]"
        );
        let all = db
            .prefs("ui.")?
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect();
        println!("{}", serde_json::Value::Object(all));
        return Ok(());
    };
    let key = pref_name(key)?;
    match (value, o.has("clear")) {
        (Some(_), true) => bail!("Use --value or --clear, not both"),
        (Some(value), false) => {
            if POLICY_PREFS.contains(&key) {
                user_only("changes a board policy preference")?;
            }
            ensure!(value.len() <= 64 << 10, "A preference can be at most 64 KiB");
            db.set_pref(key, &value)?;
            println!("Saved {key}");
        }
        (None, true) => {
            if POLICY_PREFS.contains(&key) {
                user_only("changes a board policy preference")?;
            }
            db.clear_pref(key)?;
            println!("Cleared {key}");
        }
        (None, false) => println!("{}", db.pref(key)?.context("No such preference")?),
    }
    Ok(())
}

// A client that opens a terminal just for one step asks for this, so that what the step said can
// be read before that terminal closes with it.
fn paused(pause: bool, outcome: Result<u8>) -> Result<u8> {
    if !pause {
        return outcome;
    }
    let code = match outcome {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Entomatica: {error:#}");
            1
        }
    };
    println!("\nPress Enter to close.");
    let _ = io::stdout().flush();
    let _ = io::stdin().lock().read_line(&mut String::new());
    Ok(code)
}

fn command() -> Result<u8> {
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut named = None;
    if args.first().is_some_and(|s| s == "--project") {
        ensure!(args.len() >= 2, "Missing project directory");
        named = Some(PathBuf::from(&args[1]));
        args.drain(..2);
    }
    let Some((command, args)) = args.split_first() else {
        println!("{HELP}");
        return Ok(0);
    };
    let cmd = command.to_str().context("Invalid command name")?;
    if matches!(cmd, "help" | "-h" | "--help") {
        println!("{HELP}");
        return Ok(0);
    }
    if cmd == "--version" {
        println!("entomatica {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if cmd == "account" {
        return account(args);
    }
    if cmd == "look" {
        return look(args);
    }
    if cmd == "setup" {
        user_only("initializes a repository and board")?;
        let o = Opts::parse(args, &["remote"], &["no-board", "json"])?;
        let dir = o
            .rest
            .first()
            .map(PathBuf::from)
            .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let remote = o.get("remote");
        let report = crate::setup::setup_workspace(&dir, remote.as_deref(), !o.has("no-board"))?;
        if o.has("json") {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!("Workspace ready at {}", report.dir.display());
        }
        return Ok(0);
    }
    if cmd == "models" {
        return listed(args);
    }
    if cmd == "fence" {
        // A provider asks this before a worktree task's (or guarded bypass task's) session runs a
        // shell command, and reads what it prints. Unparseable input is let through in silence.
        let answer = || -> Result<()> {
            let o = Opts::parse(args, &["task"], &["no-worktree"])?;
            let project = project(named.clone(), false)?;
            let mut text = String::new();
            io::stdin().lock().take(1 << 20).read_to_string(&mut text)?;
            let event: serde_json::Value = serde_json::from_str(&text)?;
            let guard = env::var(fence::GUARD_ENV).ok().as_deref() == Some("1");
            let main = if o.has("no-worktree") { None } else { Some(project.as_path()) };
            if let Some(refusal) = fence::answer_with(&event, main, guard) {
                println!("{refusal}");
                let why = refusal["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
                let task = o.get("task").and_then(|n| n.parse::<u32>().ok()).or_else(|| own_checked().ok().flatten());
                // What was refused is on the task's record, for the user to see.
                if let (Some(task), Ok(db)) = (task, Board::open(&project)) {
                    let command = event["tool_input"]["command"].as_str().unwrap_or_default();
                    let said = serde_json::json!({ "refused": handoff::redact(command), "why": why });
                    let _ = db.record(task, "fence", &said.to_string());
                }
            }
            Ok(())
        };
        let _ = answer();
        return Ok(0);
    }
    if cmd == "hook" {
        // F96: scoped sub-agent hooks (`subagent-brief`, `receipt-gate`) fail open and never
        // touch global provider config folders.
        if let Some(sub) = args.first().and_then(|s| s.to_str()) {
            if matches!(sub, "subagent-brief" | "receipt-gate") {
                let run_sub = || -> Result<String> {
                    let proj = project(named.clone(), false)?;
                    let roles = crate::subagent_hooks::load_roles(&proj)?;
                    let mut stdin = String::new();
                    io::stdin().lock().take(4 << 20).read_to_string(&mut stdin)?;
                    let git_dir = subagent_git_dir(&proj, &stdin);
                    let mut facts = Vec::new();
                    if let Ok(branch) = crate::session::read_git(&git_dir, &["symbolic-ref", "--short", "HEAD"]) {
                        let b = branch.trim();
                        if !b.is_empty() {
                            facts.push(("branch".to_owned(), b.to_owned()));
                        }
                    }
                    if let Ok(head) = crate::session::read_git(&git_dir, &["rev-parse", "--short", "HEAD"]) {
                        let h = head.trim();
                        if !h.is_empty() {
                            facts.push(("head".to_owned(), h.to_owned()));
                        }
                    }
                    Ok(crate::subagent_hooks::run_hook(sub, &stdin, &roles, &facts))
                };
                if let Ok(out) = run_sub() {
                    if !out.is_empty() {
                        println!("{out}");
                    }
                }
                return Ok(0);
            }
        }
        // A provider is waiting on this and reads what it prints, so it says nothing of its own
        // and never fails the session it reports on.
        let report = || -> Result<()> {
            let o = Opts::parse(args, &["task", "attempt"], &[])?;
            let mut db = Board::open(&project(named.clone(), false)?)?;
            hooks::run(
                &mut db,
                o.one("hook PROVIDER")?,
                o.get("task").and_then(|n| n.parse().ok()),
                o.get("attempt").and_then(|n| n.parse().ok()),
            )
        };
        let _ = report();
        return Ok(0);
    }

    let project = project(named, matches!(cmd, "init" | "import-entomatical"))?;
    if cmd == "import-entomatical" {
        ensure!(
            own_checked()?.is_none(),
            "Only the user can import tasks from Entomatical"
        );
        let o = Opts::parse(
            args,
            &["limit"],
            &["dry-run", "open-only", "no-worktrees", "json"],
        )?;
        ensure!(
            o.rest.is_empty(),
            "Use import-entomatical [--dry-run] [--open-only] [--no-worktrees] [--limit N] [--json]"
        );
        let opts = crate::import_entomatical::Options {
            dry_run: o.has("dry-run"),
            open_only: o.has("open-only"),
            adopt_worktrees: !o.has("no-worktrees"),
            limit: o.get("limit").map(|n| number(&n)).transpose()?.unwrap_or(4),
        };
        let report = crate::import_entomatical::run(&project, opts)?;
        if o.has("json") {
            println!("{}", serde_json::to_string(&report)?);
        } else {
            let verb = if report.dry_run { "Would import" } else { "Imported" };
            println!(
                "{verb} {} of {} Entomatical cards ({} open, {} done; {} already imported, {} running skipped).",
                report.imported,
                report.total,
                report.imported_open,
                report.imported_done,
                report.skipped_existing,
                report.skipped_running
            );
            if !report.dry_run && (report.turns_imported > 0 || report.worktrees_adopted > 0) {
                println!(
                    "Preserved {} turn(s), adopted {} branch(es), copied {} uncommitted file(s).",
                    report.turns_imported, report.worktrees_adopted, report.dirty_files_copied
                );
            }
            for w in &report.warnings {
                eprintln!("Warning: {w}");
            }
        }
        return Ok(0);
    }
    if cmd == "doctor" {
        // It has something to say where there is no board yet, too.
        let o = Opts::parse(args, &[], &["json"])?;
        ensure!(o.rest.is_empty(), "Use doctor [--json]");
        let mut db = Board::open(&project).ok();
        let report = crate::doctor::report(db.as_mut(), &project)?;
        if o.has("json") {
            println!("{report}");
        } else {
            crate::doctor::print(&report);
        }
        return Ok(0);
    }
    if cmd == "init" {
        let o = Opts::parse(args, &[], &[])?;
        ensure!(o.rest.len() <= 1, "Use init [LIMIT]");
        let limit = o.rest.first().map(|s| number(s)).transpose()?.unwrap_or(4);
        Board::init(&project, limit)?;
        // Creating a board here is the user saying it is theirs.
        home::trust(&Board::open(&project)?)?;
        println!("Created a board with {limit} slots. Queue a task with entomatica add \"Title\".");
        return Ok(0);
    }

    let mut db = Board::open(&project)?;
    match cmd {
        "trust" => {
            ensure!(
                own_checked()?.is_none(),
                "Only the user can say a board is theirs"
            );
            home::trust(&db)?;
            println!("This board's tasks can now start their providers from this computer.");
        }
        "add" => {
            let mut valued = FIELDS.to_vec();
            valued.extend(["handoff", "check-preset"]);
            let o = Opts::parse(
                args,
                &valued,
                &["worktree", "start", "no-checks", "untitled", "plan-first", "allow-unlisted"],
            )?;
            let preset_names = o.all("check-preset");
            ensure!(
                preset_names.is_empty() || !o.has("no-checks"),
                "Use --check-preset or --no-checks, not both"
            );
            if !preset_names.is_empty() {
                ensure!(
                    own_checked()?.is_none(),
                    "Only the user sets a task's checks. Say in the task's prompt what its work must pass"
                );
            }
            if o.has("allow-unlisted") {
                user_only("allows an unlisted model on a task")?;
            }
            let mut fields = o.fields(&mut db)?;
            if !preset_names.is_empty() {
                let extra = preset_commands(&db.project, &preset_names)?;
                fields.checks.get_or_insert_with(Vec::new).extend(extra);
            }
            let caller = own_checked()?;
            fields.source = Some(match caller {
                Some(session) => format!("session #{session}"),
                None => "user".to_owned(),
            });
            // A session whose task falls under a grant of delegation opens its tasks under its
            // own, where the grant's limits count them, unless it names another parent.
            fields.opener = caller;
            if let Some(me) = caller {
                let _ = db.maybe_auto_delegate(me)?;
                if fields.parent.is_none() && db.under_grant(me)?.is_some() {
                    fields.parent = Some(me);
                }
            }
            // A task started from a handoff doc has the doc's prompt, and its title unless one
            // is given.
            let from = match o.get("handoff") {
                Some(name) => {
                    ensure!(fields.prompt.is_none(), "Use --prompt or --handoff, not both");
                    let doc = handoff::named(&db.project, &name)?;
                    let text = std::fs::read_to_string(&doc.file)
                        .with_context(|| format!("Cannot read {}", doc.file.display()))?;
                    fields.prompt = Some(handoff::prompt_of(&doc.file, &text).0);
                    Some(doc.title)
                }
                None => None,
            };
            ensure!(o.rest.len() <= 1, "Use add [OPTIONS] [TITLE]");
            // Only a title someone typed is the task's name. With none, the board titles the
            // task for its prompt; --untitled says the title given was made the same way.
            let named = !o.rest.is_empty() && !o.has("untitled");
            let given = o.rest.first().cloned().or(from);
            // A task with neither a title nor a prompt says nothing of what it is for.
            ensure!(
                given.is_some() || fields.prompt.as_deref().is_some_and(|prompt| !prompt.trim().is_empty()),
                "Use add [OPTIONS] [TITLE], with a title or a prompt"
            );
            let title = given
                .clone()
                .unwrap_or_else(|| crate::board::prompt_title(fields.prompt.as_deref().unwrap_or_default()));
            // F78: --plan-first guides the session to write a plan file instead of implementing.
            if o.has("plan-first") {
                let guide = crate::plans::plan_first_instructions(&title, &crate::plans::plans_dir(&db.project));
                fields.prompt = Some(match fields.prompt.take() {
                    Some(p) if !p.trim().is_empty() => format!("{guide}\n\n{p}"),
                    _ => guide,
                });
                if fields.permission.is_none() {
                    fields.permission = Some("plan".to_owned());
                }
            }
            // Looked for before the task is there to be compared with itself.
            let alike = crate::alike::overlap(
                &title,
                fields.prompt.as_deref().unwrap_or_default(),
                &db.snapshot()?.tasks,
                fields.parent,
            );
            let id = db.add(given.as_deref(), named, o.has("worktree"), &fields)?;
            if o.has("allow-unlisted") {
                db.set_fact(id, "allow_unlisted", "1")?;
            }
            crate::horizon::observe_queued_warn(&db, id);
            if o.has("worktree") {
                println!("Queued #{id} in an isolated worktree");
            } else {
                println!("Queued #{id}");
            }
            let added = db.task(id)?;
            if let Some(holder) = added.delegated_under {
                if let Some(grant) = db.grant(holder)? {
                    println!(
                        "#{id} is below #{} and counts against #{holder}'s delegation: {} of {} open, {} of {} opened in all. Its permission is {}",
                        added.parent.unwrap_or(holder),
                        grant["used"]["open"],
                        grant["open"],
                        grant["used"]["total"],
                        grant["total"],
                        if added.permission.is_empty() { "the provider's own default" } else { added.permission.as_str() }
                    );
                }
            }
            // Said, and nothing more: two tasks may well be meant.
            for hit in alike {
                eprintln!(
                    "Note: #{id} looks like #{} \"{}\" ({}): both name {}.",
                    hit.id,
                    hit.title,
                    hit.state,
                    hit.reasons.join("; ")
                );
            }
            point_out(&mut db, id)?;
            // Started at once, the task stays queued if it cannot start: no free slot, no
            // terminal here for one that opens in this terminal.
            if o.has("start") {
                let task = db.task(id)?;
                check_launch_guards(&mut db, &task, false)?;
                if let Some(me) = delegator(&mut db, id)? {
                    return delegated_start_task(&mut db, me, &task);
                }
                counted_for(&mut db, &task)?;
                let here = task.place == "terminal";
                let outcome = begin_task(&mut db, &task, !here, None);
                return started(&mut db, Some(id), outcome);
            }
        }
        "edit" => {
            let mut valued = FIELDS.to_vec();
            valued.extend(["title", "deliver", "check-preset"]);
            let o = Opts::parse(args, &valued, &["no-checks", "allow-unlisted"])?;
            let id = target(o.one("edit ID [OPTIONS]")?)?;
            let preset_names = o.all("check-preset");
            // A session whose task holds a grant changes only a task opened under it that has not
            // started, and only its prompt, model, effort and a permission no wider than its
            // parent's. Never its sign-in.
            if let Some(me) = delegator(&mut db, id)? {
                db.acting(me, id, "changes a task")?;
                let only = "Under delegation a session changes only a task's prompt, model, effort and permission. Nothing was changed";
                ensure!(
                    o.get("title").is_none()
                        && o.get("deliver").is_none()
                        && !o.has("no-checks")
                        && preset_names.is_empty()
                        && !o.has("allow-unlisted"),
                    "{only}"
                );
                let f = o.fields(&mut db)?;
                ensure!(
                    f.provider.is_none() && f.account.is_none() && f.place.is_none() && f.parent.is_none() && f.after.is_none() && f.checks.is_none(),
                    "{only}"
                );
                let task = db.task(id)?;
                ensure!(
                    task.state == "queued" && task.attempt == 0,
                    "Task #{id} has started. Under delegation only a task that has not started is changed. Nothing was changed"
                );
                if let (Some(asked), Some(parent)) = (&f.permission, task.parent) {
                    let theirs = db.task(parent)?.permission;
                    ensure!(
                        crate::board::delegation::width(asked) <= crate::board::delegation::width(&theirs),
                        "A task under delegation keeps a permission no wider than its parent's, and #{parent} has {}. Nothing was changed",
                        if theirs.is_empty() { "the provider's own default" } else { theirs.as_str() }
                    );
                }
                let what: Vec<&str> = [
                    (f.prompt.is_some(), "prompt"),
                    (f.model.is_some(), "model"),
                    (f.effort.is_some(), "effort"),
                    (f.permission.is_some(), "permission"),
                ]
                .iter()
                .filter(|(given, _)| *given)
                .map(|(_, name)| *name)
                .collect();
                ensure!(!what.is_empty(), "Name what to change: --prompt, --prompt-file, --model, --effort or --permission");
                db.edit(id, None, &f)?;
                println!("#{id} changed");
                db.acted(
                    me,
                    id,
                    &format!("Changed #{id}'s {}", what.join(", ")),
                    &format!("Its {} changed by #{me} under its delegation", what.join(", ")),
                )?;
                return Ok(0);
            }
            // Bringing work into the project's branch is done in the user's name.
            let deliver = match o.get("deliver") {
                Some(turns) => {
                    user_only("sets when a task's work is brought into the project's branch")?;
                    Some(
                        turns
                            .trim()
                            .parse::<u32>()
                            .ok()
                            .context("Use --deliver N, a number of turns, or 0 for never")?,
                    )
                }
                None => None,
            };
            ensure!(
                preset_names.is_empty() || !o.has("no-checks"),
                "Use --check-preset or --no-checks, not both"
            );
            if !preset_names.is_empty() {
                ensure!(
                    own_checked()?.is_none(),
                    "Only the user sets a task's checks. Say in the task's prompt what its work must pass"
                );
            }
            if o.has("allow-unlisted") {
                user_only("allows an unlisted model on a task")?;
            }
            let mut fields = o.fields(&mut db)?;
            if !preset_names.is_empty() {
                let extra = preset_commands(&db.project, &preset_names)?;
                let base = match fields.checks.take() {
                    Some(list) => list,
                    None => finish::commands(&db, id)?,
                };
                let mut merged = base;
                merged.extend(extra);
                fields.checks = Some(merged);
            }
            // A task in a session can be opted in or out. What it starts with waits for it to end.
            let mut cancelled = false;
            if o.get("title").is_some() || changes(&fields) || (deliver.is_none() && !o.has("allow-unlisted")) {
                cancelled = db.edit(id, o.get("title").as_deref(), &fields)?;
            }
            if let Some(turns) = deliver {
                db.set_deliver(id, turns)?;
            }
            if o.has("allow-unlisted") {
                db.set_fact(id, "allow_unlisted", "1")?;
            }
            println!("#{id} changed");
            if cancelled {
                println!("Its start scheduled after a reset was cancelled: that reset was its old sign-in's. Schedule it again with  entomatica schedule {id} --after-reset");
            }
            if fields.account.is_some() || fields.provider.is_some() {
                point_out(&mut db, id)?;
            }
        }
        "title" => {
            user_only("asks a model for a task's title")?;
            let o = Opts::parse(args, &["provider", "account", "model", "effort"], &["pause"])?;
            let id = target(o.one("title ID [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]")?)?;
            let ask = helper::Ask {
                provider: o.get("provider"),
                account: o.get("account"),
                model: o.get("model"),
                effort: o.get("effort"),
            };
            let outcome = helper::title(&mut db, id, &ask);
            return paused(o.has("pause"), outcome);
        }
        "refine" => {
            user_only("asks a model to refine a draft")?;
            let o = Opts::parse(
                args,
                &["draft-file", "answers-file", "result-file", "provider", "account", "model", "effort"],
                &["pause"],
            )?;
            let usage = "Use refine --draft-file F [--answers-file A] [--result-file R] [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]";
            ensure!(o.rest.is_empty(), "{usage}");
            let given = refine::Given {
                draft: PathBuf::from(o.get("draft-file").context(usage)?),
                answers: o.get("answers-file").map(PathBuf::from),
                result: o.get("result-file").map(PathBuf::from),
                ask: helper::Ask {
                    provider: o.get("provider"),
                    account: o.get("account"),
                    model: o.get("model"),
                    effort: o.get("effort"),
                },
            };
            let outcome = refine::refine(&db, &given);
            return paused(o.has("pause"), outcome);
        }
        "deliver" => {
            let o = Opts::parse(args, &["every"], &["due", "anyway"])?;
            if let Some(every) = o.get("every") {
                user_only("sets how often tasks bring their work into the project's branch")?;
                ensure!(
                    o.rest.is_empty() && !o.has("due") && !o.has("anyway"),
                    "Use deliver --every N"
                );
                let turns = every
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .context("Use deliver --every N, a number of turns, or 0 for never")?;
                db.set_every(turns)?;
                if turns == 0 {
                    println!("Worktree tasks added from now on are not delivered by themselves. Tasks already on the board keep their own setting.");
                } else {
                    println!("A worktree task added from now on brings its work into the project's branch every {turns} turns, and when its session ends. Tasks already on the board are not changed: opt one in with  entomatica edit ID --deliver {turns}");
                }
                return Ok(0);
            }
            // Bringing work into the project's branch is done in the user's name. A session asks
            // the user, and the editor runs it for the user when a turn ends.
            user_only("brings a task's work into the project's branch")?;
            let id = target(o.one("deliver ID [--due | --anyway]")?)?;
            let asked = match (o.has("due"), o.has("anyway")) {
                (true, true) => bail!("Use --due or --anyway, not both"),
                (true, false) => crate::board::Asked::Due,
                (false, true) => crate::board::Asked::Anyway,
                (false, false) => crate::board::Asked::Now,
            };
            return deliver::deliver(&mut db, id, asked);
        }
        "limit" => {
            user_only("changes the concurrency limit")?;
            let o = Opts::parse(args, &[], &[])?;
            let n = number(o.one("limit N")?)?;
            db.set_limit(n)?;
            println!("Concurrency limit set to {n}. Existing sessions keep running.");
        }
        "list" => {
            let o = Opts::parse(args, &[], &["json"])?;
            ensure!(o.rest.is_empty(), "Use list [--json]");
            if o.has("json") {
                let mut snapshot = db.snapshot()?;
                crate::history::fill(&db, &mut snapshot.tasks)?;
                println!("{}", serde_json::to_string(&snapshot)?);
            } else {
                view::show(&db.snapshot()?)?;
            }
        }
        "watch" => view::watch(&mut db)?,
        "follow" => {
            let o = Opts::parse(args, &["events"], &[])?;
            ensure!(o.rest.is_empty(), "Use follow [--events N]");
            let backlog = o
                .get("events")
                .map(|n| n.parse::<u32>().context("Use follow [--events N]"))
                .transpose()?
                .unwrap_or(400);
            return follow::follow(&mut db, backlog);
        }
        "pref" => pref(&db, args)?,
        "show" => {
            let o = Opts::parse(args, &[], &["json"])?;
            let id = target(o.one("show ID [--json]")?)?;
            let mut task = db.task(id)?;
            crate::history::fill(&db, std::slice::from_mut(&mut task))?;
            let recent = db.recent_events(id, 15)?;
            let recent = recent.as_slice();
            let mut more = db.detail(id, true)?;
            // Who did what under a grant of delegation, kept apart from the timeline, which keeps
            // only its newest lines.
            more["delegation_log"] = db.delegation_log(id)?;
            if task.provider == "antigravity" && task.place == "panel" {
                more["panel_mode"] = serde_json::json!(crate::panel::MODE);
            }
            if task.provider == "codex" && task.place == "panel" {
                more["runs_in"] = serde_json::json!(crate::codex_panel::RUNS_IN);
                more["panel_mode"] = serde_json::json!(crate::codex_panel::mode(&task.permission));
            }
            if task.provider == "grok" && task.place == "panel" {
                more["runs_in"] = serde_json::json!(crate::grok_panel::RUNS_IN);
                more["panel_mode"] = serde_json::json!(crate::grok_panel::MODE);
            }
            if let Ok(Some(goal_raw)) = db.fact(id, "codex.goal") {
                if let Ok(goal_val) = serde_json::from_str::<serde_json::Value>(&goal_raw) {
                    more["goal"] = goal_val;
                }
            }
            if db.state_dir().join(crate::runs::RUNS_FILE).exists() {
                let rconn = crate::runs::open(db.state_dir())?;
                if let Some(run_id) = crate::runs::run_for_card_checked(&rconn, i64::from(id))? {
                    more["run_id"] = serde_json::json!(run_id);
                }
            }
            // F172: time-sliced activity strip and direct child lanes. Only the strip's window of
            // events is read, and only the task's own children.
            let (window, older) = db.activity_window(id, STRIP_WIDTH, STRIP_BUCKETS as i64)?;
            let points: Vec<crate::activity::EventPoint> = window
                .iter()
                .map(|&(at, error)| crate::activity::EventPoint { at, error })
                .collect();
            let mut strip = crate::activity::activity_strip(&points, STRIP_WIDTH, STRIP_BUCKETS);
            // Older events than the window still widen the strip to its full count of slots, as
            // they did when every event was read: the slots before the window's first are empty.
            while older && !strip.is_empty() && strip.len() < STRIP_BUCKETS {
                let end = strip[0].start;
                strip.insert(0, crate::activity::ActivityBucket { start: end - STRIP_WIDTH, end, count: 0, errors: 0, intensity: 0 });
            }
            if !strip.is_empty() {
                more["activity_strip"] = serde_json::to_value(&strip)?;
            }
            let children = db.children(id)?;
            let kids: Vec<crate::activity::ChildTask<'_>> = children
                .iter()
                .map(|t| crate::activity::ChildTask {
                    id: t.id,
                    parent: t.parent,
                    title: &t.title,
                    state: &t.state,
                    group: t.group,
                    line: &t.line,
                })
                .collect();
            let lanes = crate::activity::child_lanes(&kids, id);
            if !lanes.is_empty() {
                more["child_lanes"] = serde_json::to_value(&lanes)?;
            }
            // F13, F204, F211, F42: what the session's own transcript says of its sub-agents,
            // how full its context is and whether its latest turn was interrupted. The reader's
            // place is kept, so the next look reads only what was appended. `context` stays the
            // linked Obsidian or Asana context.
            if let Some((kind, path)) = session::transcript(&db, id) {
                let saved = db.fact(id, session::TRANSCRIPT_READER)?;
                if let Ok((cursor, moved)) = crate::transcripts::TranscriptCursor::resume(saved.as_deref(), &path, kind) {
                    if moved {
                        let _ = db.set_fact(id, session::TRANSCRIPT_READER, &serde_json::to_string(&cursor)?);
                    }
                    cursor.fill_card(&mut more);
                    // Every agent at every depth, where the reader above sees the first only.
                    more["subagents"] = serde_json::Value::Array(crate::agents::list(&db, id, matches!(task.state.as_str(), "starting" | "running" | "interrupted")));
                }
            }
            // F12: partial reply tail when a transcript path is recorded on the task.
            if task.state == "running" {
                if let Ok(Some(tp)) = db.fact(id, "transcript.path") {
                    if let Some(partial) = crate::activity::partial_reply(Path::new(tp.trim()), 400) {
                        more["partial_reply"] = serde_json::json!(partial);
                    }
                }
            }
            // Said of a task that could be started: what its sign-in was last seen to do.
            if !matches!(task.state.as_str(), "starting" | "running" | "done") {
                if let Some(stop) = limits::standing(&task.provider, &task.account) {
                    more["sign_in_limit"] = serde_json::json!({
                        "text": stop.text, "at": stop.at, "task": stop.task, "project": stop.project,
                    });
                }
            }
            if o.has("json") {
                println!(
                    "{}",
                    serde_json::json!({ "task": task, "events": recent, "detail": more })
                );
            } else {
                view::detail(&task, recent, &more)?;
            }
        }
        "search" => {
            let o = Opts::parse(args, &["n", "files"], &["json", "docs", "done", "no-deleted"])?;
            ensure!(!o.rest.is_empty(), "Use search WORDS [--n N] [--done] [--files A,B] [--no-deleted] [--json [--docs]]");
            let most = o.get("n").map(|n| number(&n)).transpose()?.unwrap_or(20).min(200);
            if o.has("done") {
                let backend = crate::search_index::ensure_schema(db.conn())?;
                if let Err(err) = crate::search_index::sync_from_board_tables(db.conn(), now() as i64, backend) {
                    eprintln!("Search index sync warning: {err:#}");
                }
                let files = o
                    .get("files")
                    .map(|s| s.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect())
                    .unwrap_or_default();
                let opts = crate::search_index::SearchOptions {
                    limit: most as usize,
                    files,
                    include_deleted: !o.has("no-deleted"),
                    ..crate::search_index::SearchOptions::default()
                };
                let hits = crate::search_index::search(db.conn(), &o.rest.join(" "), &opts, backend)?;
                if o.has("json") {
                    println!("{}", serde_json::to_string_pretty(&hits)?);
                } else {
                    println!("{}", crate::search_index::format_hits_text(&hits));
                }
                return Ok(0);
            }
            let mut found = db.search(&o.rest, most)?;
            let docs = handoff::search(&db.project, &o.rest);
            if o.has("json") {
                // A client written for tasks alone is not handed anything else unasked.
                if o.has("docs") {
                    found.extend(docs);
                }
                println!("{}", serde_json::Value::Array(found));
            } else if found.is_empty() && docs.is_empty() {
                println!("No task holds all of those words.");
            } else {
                for doc in &docs {
                    let word = |key: &str| doc[key].as_str().unwrap_or_default().to_owned();
                    println!("{:>6}   {:<8} {}", "doc", word("day"), word("handoff"));
                    if !word("match").is_empty() {
                        println!("{:>9}{}", "", word("match"));
                    }
                }
                for task in found {
                    let word = |key: &str| task[key].as_str().unwrap_or_default().to_owned();
                    println!("{:>6}   {:<8} {}", task["id"], word("state"), word("title"));
                    if !word("match").is_empty() && word("match") != word("title") {
                        println!("{:>9}{}", "", word("match"));
                    }
                }
            }
        }
        "errors" => {
            let o = Opts::parse(args, &["n"], &["json", "clear"])?;
            ensure!(o.rest.is_empty(), "Use errors [--n N] [--json | --clear]");
            if o.has("clear") {
                user_only("clears the record of errors")?;
                if faults::clear(&db)? {
                    println!("Cleared the record of errors.");
                } else {
                    println!("There was no record of errors.");
                }
                return Ok(0);
            }
            let most = o.get("n").map(|n| number(&n)).transpose()?.unwrap_or(50) as usize;
            let all = faults::read(&db, most)?;
            if o.has("json") {
                println!("{}", serde_json::Value::Array(all));
            } else if all.is_empty() {
                println!("Nothing has gone wrong that was recorded.");
            } else {
                for line in all {
                    let word = |key: &str| line[key].as_str().unwrap_or_default().to_owned();
                    let task = line["task"].as_u64().map(|id| format!("#{id} ")).unwrap_or_default();
                    println!(
                        "{:<11} {:<8} {task}{}",
                        ago(line["at"].as_u64().unwrap_or(0)),
                        word("action"),
                        word("title")
                    );
                    for text in word("message").lines() {
                        println!("    {text}");
                    }
                }
            }
        }
        "events" => {
            let o = Opts::parse(args, &["from"], &[])?;
            ensure!(o.rest.len() <= 1, "Use events [ID] [--from N]");
            let id = o.rest.first().map(|s| target(s)).transpose()?;
            let from = o.get("from").map(|n| n.parse::<i64>()).transpose()?.unwrap_or(0);
            let mut out = io::stdout().lock();
            for event in db.events(id, from, 100_000)? {
                writeln!(out, "{}", serde_json::to_string(&event)?)?;
            }
        }
        "wait" => {
            let o = Opts::parse(args, &["ids", "after", "timeout"], &[])?;
            ensure!(o.rest.is_empty(), "Use wait [--ids A,B] [--after N] [--timeout S]");
            let ids = o
                .get("ids")
                .map(|list| list.split(',').map(|s| target(s.trim())).collect::<Result<Vec<_>>>())
                .transpose()?
                .unwrap_or_default();
            let after = o.get("after").map(|n| n.parse::<i64>()).transpose()?;
            let timeout = o.get("timeout").map(|n| n.parse::<u64>()).transpose()?.unwrap_or(600);
            return wait(&mut db, &ids, after, timeout);
        }
        "run" => {
            let o = Opts::parse(args, &[], &["anyway"])?;
            let word = o.one("run ID|next [--anyway] [-- PROGRAM ...]")?;
            let anyway = o.has("anyway");
            let caller = own_checked()?;
            let holds = caller.filter(|me| db.grant(*me).ok().flatten().is_some());
            return match &o.tail {
                Some(tail) => {
                    ensure!(
                        holds.is_none(),
                        "A task started under delegation runs its own provider. Leave out the program"
                    );
                    let id = if word == "next" { None } else { Some(number(word)?) };
                    if let Some(task_id) = id {
                        let task = db.task(task_id)?;
                        check_launch_guards(&mut db, &task, anyway)?;
                        counted_for(&mut db, &task)?;
                    }
                    let (program, rest) =
                        tail.split_first().context("Name the program after --")?;
                    let outcome = session::run(&mut db, id, Program::Given(program, rest));
                    started(&mut db, id, outcome)
                }
                None => {
                    let id = chosen(&mut db, word)?;
                    let task = db.task(id)?;
                    check_launch_guards(&mut db, &task, anyway)?;
                    if let Some(me) = delegator(&mut db, id)? {
                        return delegated_start_task(&mut db, me, &task);
                    }
                    counted_for(&mut db, &task)?;
                    let outcome = planned_task(&mut db, task, Shown::Terminal).and_then(|(plan, attempt)| {
                        session::run(&mut db, Some(id), Program::Planned(plan, attempt))
                    });
                    started(&mut db, Some(id), outcome)
                }
            };
        }
        "start" => {
            let o = Opts::parse(args, &[], &["detach", "anyway"])?;
            let id = chosen(&mut db, o.one("start ID|next [--detach] [--anyway] [-- PROGRAM ...]")?)?;
            let task = db.task(id)?;
            check_launch_guards(&mut db, &task, o.has("anyway"))?;
            // A session whose task holds a grant starts only the tasks opened under it, each with
            // its own provider.
            if let Some(me) = delegator(&mut db, id)? {
                ensure!(
                    o.tail.is_none(),
                    "A task started under delegation runs its own provider. Leave out the program"
                );
                return delegated_start_task(&mut db, me, &task);
            }
            counted_for(&mut db, &task)?;
            let detach = o.has("detach");
            let outcome = begin_task(&mut db, &task, detach, o.tail);
            return started(&mut db, Some(id), outcome);
        }
        "__hold" => {
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            let spec: hold::Spec = serde_json::from_str(&line).context("Invalid start request")?;
            let mut told = false;
            return hold::hold(&mut db, spec, &mut |ready| {
                if !told {
                    told = true;
                    if let Ok(text) = serde_json::to_string(&ready) {
                        println!("{text}");
                        let _ = io::stdout().flush();
                    }
                }
            });
        }
        // What starting a task would hand its provider, printed and never run: the program and
        // its arguments, or for Claude the settings file its session is given. The names of the
        // variables it is given, not their values.
        "__plan" => {
            let o = Opts::parse(args, &[], &[])?;
            let id = target(o.one("__plan ID")?)?;
            let task = db.task(id)?;
            let shown = if task.provider == "claude" {
                let file = provider::claude_settings(&db, &task, false)?;
                serde_json::json!({ "settings": serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(file)?)? })
            } else {
                let plan = provider::plan(&db, &task, Shown::Held)?;
                let names: Vec<&str> = plan.env.iter().map(|(name, _)| name.as_str()).collect();
                serde_json::json!({ "program": plan.program, "args": plan.args, "env": names })
            };
            println!("{shown}");
        }
        // A start that a client ran itself (a panel's wrapper, an editor) and that failed: what
        // the program printed comes on standard input. An account that cannot be billed is kept
        // on the task as that (F217), never as a usage limit.
        "__start-failed" => {
            let o = Opts::parse(args, &["exit"], &[])?;
            let id = target(o.one("__start-failed ID [--exit N]")?)?;
            let exit = o.get("exit").map(|n| n.trim().parse::<i32>()).transpose().context("Use --exit N")?;
            let mut output = Vec::new();
            io::stdin().lock().take(1 << 20).read_to_end(&mut output)?;
            if let Some(line) = session::start_failed(&db, id, &output, exit)? {
                println!("{line}");
            }
        }
        "attach" => {
            user_only("watches and types into a session")?;
            let o = Opts::parse(args, &["history"], &["frames"])?;
            let id = target(o.one("attach ID [--frames [--history N]]")?)?;
            let history = o.get("history").map(|n| n.parse::<u32>()).transpose()?;
            if o.has("frames") {
                return attach::frames(&db, id, history.unwrap_or(0));
            }
            ensure!(history.is_none(), "--history goes with --frames");
            return attach::attach(&db, id);
        }
        "type" => {
            // A typed Enter can answer another session's permission question, and that answer is
            // the user's to give. A session leaves a message with send.
            user_only("types into a session")?;
            let o = Opts::parse(args, &["text", "text-file", "key"], &["enter"])?;
            let id = target(o.one("type ID [--text T] [--key K] [--enter]")?)?;
            let text = o.text("text")?.unwrap_or_default();
            attach::type_in(&db, id, &text, &o.all("key"), o.has("enter"))?;
        }
        "agents" => {
            let o = Opts::parse(args, &[], &["json"])?;
            let what = "agents ID [AGENT] [--json]";
            let (id, agent) = match o.rest.as_slice() {
                [id] => (target(id)?, None),
                [id, agent] => (target(id)?, Some(agent.as_str())),
                _ => bail!("Use {what}"),
            };
            print!("{}", crate::agents::told(&mut db, id, agent, o.has("json"))?);
        }
        "screen" => {
            let o = Opts::parse(args, &["lines"], &[])?;
            let id = target(o.one("screen ID [--lines N]")?)?;
            // Asked for by number, so that a session held by an earlier version answers the same.
            let lines = o.get("lines").map(|n| n.parse::<u16>()).transpose()?.unwrap_or(60);
            println!("{}", attach::screen(&db, id, lines)?);
        }
        "stop" => {
            let o = Opts::parse(args, &[], &[])?;
            let id = target(o.one("stop ID")?)?;
            // A session stops only a task opened under its own task's grant of delegation.
            let caller = own_checked()?;
            if let Some(me) = caller {
                db.delegator(me, id)?;
                db.acting(me, id, "stops a session")?;
            }
            let task = db.task(id)?;
            if task.held {
                attach::stop(&db, id)?;
                println!("#{id} is stopping");
            } else {
                // An owner with no pipe finds the request in the board.
                match db.ask_stop(id)? {
                    "antigravity" => println!("#{id} is stopping: the editor window that has its conversation was asked to cancel it"),
                    "codex" => println!("#{id} is stopping: the process that runs its conversation in Codex's panel interrupts its turn, and the task moves to Review"),
                    "claude" => println!("#{id} is stopping: the process that runs its conversation in Claude Code's panel ends it within a few seconds, and the panel shows the conversation as ended"),
                    _ => println!("#{id} is stopping: the command that runs it in its terminal ends its program within a few seconds"),
                }
            }
            crate::horizon::observe_control_warn(&db, id, "task_stopped");
            if let Some(me) = caller {
                db.acted(me, id, &format!("Stopped #{id}"), &format!("Stopped by #{me} under its delegation"))?;
            }
        }
        "close" => {
            let o = Opts::parse(args, &[], &[])?;
            let id = target(o.one("close ID")?)?;
            // A session closes only a task opened under its own task's grant of delegation.
            let caller = own_checked()?;
            if let Some(me) = caller {
                db.delegator(me, id)?;
                db.acting(me, id, "closes a task")?;
            }
            let said = finish::close(&mut db, id)?;
            println!("{said}");
            if let Some(me) = caller {
                db.acted(
                    me,
                    id,
                    &format!("Closed #{id}: its work was in already"),
                    &format!("Closed by #{me} under its delegation: its work was in already"),
                )?;
            }
        }
        "delegate" => {
            // A grant is the user's: given, changed and taken back only by the user.
            user_only("lets a task delegate")?;
            let o = Opts::parse(args, &["open", "total", "depth", "running"], &["off"])?;
            let usage = "delegate ID [--open N] [--total N] [--depth N] [--running N] | delegate ID --off";
            let id = target(o.one(&usage)?)?;
            let given = crate::board::delegation::Limits {
                open: o.get("open").map(|n| number(&n)).transpose()?,
                total: o.get("total").map(|n| number(&n)).transpose()?,
                depth: o.get("depth").map(|n| number(&n)).transpose()?,
                running: o.get("running").map(|n| number(&n)).transpose()?,
            };
            let asked = given.open.is_some() || given.total.is_some() || given.depth.is_some() || given.running.is_some();
            if o.has("off") {
                ensure!(!asked, "Use {usage}");
                db.undelegate(id)?;
                if crate::board::delegation::auto_delegate_enabled(&db) {
                    println!("#{id}'s own limits are gone. Its session may still run subtasks, as every task's may by default. To turn that off for this board:  entomatica pref ui.auto_delegate --value 0");
                    return Ok(0);
                }
                let note = db.note(id, None, &format!("The user took back task #{id}'s delegation. Stopping and closing other tasks are the user's again, and the tasks you add no longer count against a grant."))?;
                db.record(id, "note", &note.to_string())?;
                println!("#{id} may no longer delegate. The tasks opened under it stay as they are. Its session is refused its next stop or close, and starts and edits as any session without a grant does");
                return Ok(0);
            }
            if !asked {
                if let Some(grant) = db.grant(id)? {
                    println!("#{id} may delegate: {}", limits_said(&grant));
                    return Ok(0);
                }
            }
            let (new, _) = db.delegate(id, &given)?;
            let grant = db.grant(id)?.context("The grant was not kept")?;
            if new {
                println!(
                    "#{id} may now start, stop, edit and close the tasks its session opens, and those they open: {}. Each thing it does is on both tasks' records. Take it back with  entomatica delegate {id} --off",
                    limits_said(&grant)
                );
                // A session that runs now was told what it may do when it started, so the news is
                // left for it as a message. Nothing is typed into it.
                if let Some(text) = hooks::delegation_brief(&db, id) {
                    let note = db.note(id, None, &text)?;
                    db.record(id, "note", &note.to_string())?;
                    println!("Left for #{id}, whose session reads it with  entomatica receive. A session that starts from now on is told it at its start");
                }
            } else {
                println!("#{id}'s delegation now allows {}", limits_said(&grant));
            }
        }
        "panel" => {
            // Run by an editor window for the user. A session never owns another task.
            user_only("opens a task in a provider's panel")?;
            let o = Opts::parse(args, &["window"], &[])?;
            let id = target(o.one("panel ID [--window PID]")?)?;
            if db.task(id)?.provider == "codex" {
                let window = o
                    .get("window")
                    .map(|pid| pid.parse::<u32>().context("Use panel ID --window PID, the process id of the editor window's extension host"))
                    .transpose()?;
                return crate::codex_panel::run(&mut db, id, window);
            }
            if db.task(id)?.provider == "grok" {
                let window = o
                    .get("window")
                    .map(|pid| pid.parse::<u32>().context("Use panel ID --window PID, the process id of the editor window's extension host"))
                    .transpose()?
                    .context("Use panel ID --window PID for a Grok panel task")?;
                return crate::grok_panel::run(&mut db, id, window);
            }
            return crate::panel::run(&mut db, id);
        }
        "send" => {
            let o = Opts::parse(args, &["text", "text-file"], &[])?;
            let id = target(o.one("send ID --text T")?)?;
            let text = o.text("text")?.context("Use --text or --text-file")?;
            leave(&mut db, id, &text)?;
        }
        "reference" => {
            let o = Opts::parse(args, &[], &[])?;
            ensure!(
                matches!(o.rest.len(), 1 | 2),
                "Use reference ID [STAMP]"
            );
            let id = target(&o.rest[0])?;
            let found = recall::reference(&mut db, id, o.rest.get(1).map(String::as_str))?;
            println!("{}", serde_json::to_string_pretty(&found)?);
        }
        "report" => {
            let o = Opts::parse(args, &[], &["json"])?;
            ensure!(o.rest.is_empty(), "Use report [--json]");
            let mut report = recall::report(&mut db)?;
            // F106: enrich with review verdicts and deleted-task outcome tombstones.
            let tombstones = crate::activity::load_tombstones(db.state_dir()).unwrap_or_default();
            if let Ok(snap) = db.snapshot() {
                use std::collections::{HashMap, HashSet};
                let mut discarded_ids = HashSet::new();
                if let Ok(mut stmt) = db.conn().prepare("SELECT DISTINCT task FROM events WHERE kind = 'discard'") {
                    if let Ok(rows) = stmt.query_map([], |r| r.get::<_, u32>(0)) {
                        for id in rows.flatten() {
                            discarded_ids.insert(id);
                        }
                    }
                }
                let mut reviewed_set = HashSet::new();
                if let Ok(mut stmt) = db.conn().prepare("SELECT task, value FROM facts WHERE key = ?1") {
                    if let Ok(rows) = stmt.query_map([crate::review::FACT], |r| {
                        Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
                    }) {
                        for (id, val) in rows.flatten() {
                            if val.contains("\"reviewed_at\"") || val.contains("\"head\"") {
                                reviewed_set.insert(id);
                            }
                        }
                    }
                }
                let mut sources = HashMap::new();
                if let Ok(mut stmt) = db.conn().prepare("SELECT task, value FROM facts WHERE key = 'source'") {
                    if let Ok(rows) = stmt.query_map([], |r| {
                        Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
                    }) {
                        for (id, val) in rows.flatten() {
                            sources.insert(id, val);
                        }
                    }
                }
                let mut reviewed_ids = Vec::with_capacity(reviewed_set.len());
                let mut rows = Vec::with_capacity(snap.tasks.len());
                for t in &snap.tasks {
                    if reviewed_set.contains(&t.id) {
                        reviewed_ids.push(t.id);
                    }
                    let discarded = discarded_ids.contains(&t.id);
                    let src = sources.remove(&t.id).unwrap_or_else(|| "unknown".to_owned());
                    rows.push(crate::activity::ReportTask {
                        id: t.id,
                        source: src,
                        state: t.state.clone(),
                        checks: t.checks.clone(),
                        discarded,
                        follow_ups: t.attempt.saturating_sub(1),
                    });
                }
                report["enhanced"] = crate::activity::enhanced_report(&rows, &tombstones, &reviewed_ids);
            }
            if o.has("json") {
                println!("{report}");
            } else {
                println!("{}", recall::table(&report));
            }
        }
        "prompts" => {
            let o = Opts::parse(
                args,
                &["id", "name", "description", "prompt", "prompt-file", "context", "subject", "subject-file"],
                &["json", "on", "off"],
            )?;
            let words: Vec<&str> = o.rest.iter().map(String::as_str).collect();
            match &words[..] {
                [] => {
                    let all = prompts::list()?;
                    if o.has("json") {
                        println!("{}", serde_json::to_string(&all)?);
                    } else if all.is_empty() {
                        println!("No saved prompts. Save one with  entomatica prompts save --name N --prompt T");
                    } else {
                        for one in all {
                            println!(
                                "{:<24} {}{}{}",
                                one.id,
                                one.name,
                                if one.context == "none" { String::new() } else { format!("  (context: {})", one.context) },
                                if one.enabled { "" } else { "  (off)" }
                            );
                            if !one.description.is_empty() {
                                println!("{:<24} {}", "", one.description);
                            }
                        }
                    }
                }
                ["save"] => {
                    user_only("saves a prompt")?;
                    ensure!(!(o.has("on") && o.has("off")), "Use --on or --off, not both");
                    let id = prompts::save(prompts::Change {
                        id: o.get("id"),
                        name: o.get("name"),
                        description: o.get("description"),
                        prompt: o.text("prompt")?,
                        context: o.get("context"),
                        enabled: match (o.has("on"), o.has("off")) {
                            (true, _) => Some(true),
                            (_, true) => Some(false),
                            _ => None,
                        },
                    })?;
                    println!("Saved prompt {id}");
                }
                ["delete", id] => {
                    user_only("deletes a saved prompt")?;
                    prompts::delete(id)?;
                    println!("Deleted the saved prompt {id}");
                }
                ["build", id] => {
                    let subject = o.text("subject")?.unwrap_or_default();
                    let built = prompts::build(&mut db, id, &subject)?;
                    if o.has("json") {
                        println!("{built}");
                    } else {
                        println!("{}", built["text"].as_str().unwrap_or_default());
                    }
                }
                _ => bail!("Use prompts [--json], prompts save ..., prompts build ID [--subject T] or prompts delete ID"),
            }
        }
        "handoffs" => {
            let o = Opts::parse(args, &["show"], &["json"])?;
            let words: Vec<&str> = o.rest.iter().map(String::as_str).collect();
            match (&words[..], o.get("show")) {
                ([], None) => {
                    let rows = handoff::rows(&mut db)?;
                    if o.has("json") {
                        println!("{}", serde_json::Value::Array(rows));
                    } else if rows.is_empty() {
                        println!(
                            "No handoff docs in {}.",
                            handoff::dir(&db.project).display()
                        );
                    } else {
                        for row in rows {
                            let word = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
                            let mut said = Vec::new();
                            if let Some(task) = row["task"].as_u64() {
                                said.push(format!("started as #{task} ({})", word("state")));
                            }
                            if let Some(task) = row["by"].as_u64() {
                                said.push(format!("written by #{task}"));
                            }
                            println!("{}  {}", word("day"), word("name"));
                            println!("            {}", word("title"));
                            if !said.is_empty() {
                                println!("            {}", said.join(", "));
                            }
                        }
                    }
                }
                ([], Some(name)) => {
                    let doc = handoff::named(&db.project, &name)?;
                    let text = std::fs::read_to_string(&doc.file)
                        .with_context(|| format!("Cannot read {}", doc.file.display()))?;
                    let (prompt, section) = handoff::prompt_of(&doc.file, &text);
                    if o.has("json") {
                        println!(
                            "{}",
                            serde_json::json!({ "name": doc.name, "title": doc.title, "section": section, "prompt": prompt })
                        );
                    } else {
                        println!("{prompt}");
                    }
                }
                (["archive", name], None) => {
                    user_only("moves a handoff doc out of the list")?;
                    let (from, to) = handoff::archive(&mut db, name)?;
                    println!("Moved {from} to {to}. Nothing was committed.");
                }
                _ => bail!("Use handoffs [--json], handoffs --show NAME [--json] or handoffs archive NAME"),
            }
        }
        "handoff" => {
            let o = Opts::parse(args, &[], &[])?;
            let id = target(o.one("handoff ID")?)?;
            ensure!(
                db.task(id)?.attempt > 0,
                "Task #{id} has never run, so it has nothing to hand over"
            );
            let text = handoff::request(&db)?;
            leave(&mut db, id, &text)?;
        }
        "continue" => {
            let o = Opts::parse(
                args,
                &["handoff", "account", "provider", "model", "effort", "permission", "place", "prompt", "prompt-file"],
                &["no-handoff", "next", "check", "fallback-model"],
            )?;
            // Asking where a task would go changes nothing. Sending it there is the user's.
            if !o.has("check") {
                user_only("continues a task in a new conversation")?;
            }
            let id = target(o.one(
                "continue ID [--handoff NAME | --no-handoff] [--next [--check] | --account A] [--provider P] [--model M] [--effort E] [--permission PERM] [--place PLACE] [--prompt T | --prompt-file F]",
            )?)?;
            let task = db.task(id)?;
            ensure!(
                task.attempt > 0,
                "Task #{id} has never run. Start it with  entomatica start {id}"
            );
            ensure!(!o.has("check") || o.has("next"), "--check goes with --next");
            ensure!(
                !(o.has("next") && (o.get("account").is_some() || o.get("provider").is_some())),
                "Use --next, or name the sign-in or the provider, not both"
            );
            // What the last session ran on. An earlier request to carry this same attempt on
            // may already have changed the task's own, so it is kept from that one.
            let before = db
                .fact(id, "continue")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|c| c["attempt"].as_u64() == Some(u64::from(task.attempt) + 1))
                .map(|c| {
                    let word = |key: &str| c["from"][key].as_str().unwrap_or_default().to_owned();
                    (word("provider"), word("account"))
                })
                .unwrap_or_else(|| (task.provider.clone(), task.account.clone()));
            // Where this task itself stopped at a limit lately. Without it two sign-ins at a
            // limit would hand the task to each other without end, since another task's turn
            // can take a sign-in's own note away.
            let mut limited: Vec<(String, u64)> = db
                .fact(id, "limited_on")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|kept| kept.as_object().cloned())
                .map(|kept| kept.into_iter().filter_map(|(dir, at)| Some((dir, at.as_u64()?))).collect())
                .unwrap_or_default();
            limited.retain(|(_, at)| now().saturating_sub(*at) < usage::PASSED_OVER);
            let task_limit_text = db
                .fact(id, "limit")?
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|v| v["kind"] != "billing")
                .and_then(|v| v["text"].as_str().map(str::to_owned));
            let moved = if o.has("next") {
                // A sign-in that is no longer listed is no folder at all, so nothing is taken for it.
                let from = limits::of(&before.0, &before.1).unwrap_or_else(|_| "\u{0}".to_owned());
                let (found, passed) = usage::next(&before.0, &from, &task.model, &limited);
                if o.has("check") {
                    let fb = usage::fallback(&before.0, &before.1, &task.model, task_limit_text.as_deref())
                        .map(|f| serde_json::json!({ "model": f.model, "from": f.from, "why": f.why }));
                    println!(
                        "{}",
                        serde_json::json!({
                            "task": id,
                            "provider": before.0,
                            "from": before.1,
                            "next": found.as_ref().map(|sign_in| serde_json::json!({ "account": sign_in.account, "called": usage::called(sign_in) })),
                            "passed": passed.iter().map(|(name, why)| serde_json::json!({ "called": name, "why": why })).collect::<Vec<_>>(),
                            "fallback": fb,
                        })
                    );
                    return Ok(0);
                }
                let Some(found) = found else {
                    let why: Vec<String> = passed.iter().map(|(name, why)| format!("{name}: {why}")).collect();
                    bail!(
                        "No other {} sign-in can take #{id} now.{} See  entomatica account list",
                        before.0,
                        if why.is_empty() { String::new() } else { format!(" {}.", why.join("; ")) }
                    );
                };
                Some((found, from))
            } else {
                None
            };
            ensure!(
                matches!(task.state.as_str(), "review" | "failed" | "queued"),
                "Task #{id} is {}. A task is continued once its session has ended and before it is done",
                task.state
            );
            ensure!(
                !(o.has("no-handoff") && o.get("handoff").is_some()),
                "Use --handoff or --no-handoff, not both"
            );
            if let Some(p) = o.get("provider") {
                ensure!(
                    PROVIDERS.contains(&p.as_str()),
                    "Unknown provider {p}. Use one of: {}",
                    PROVIDERS.join(", ")
                );
            }
            // The doc named, or else the one this task's own session was seen to write.
            let doc = match (o.get("handoff"), o.has("no-handoff")) {
                (Some(name), _) => Some(handoff::named(&db.project, &name)?),
                (None, true) => None,
                (None, false) => db
                    .fact(id, "handoff")?
                    .and_then(|path| handoff::named(&db.project, &path).ok()),
            };
            let provider = o.get("provider").filter(|p| *p != task.provider);
            // A sign-in belongs to one provider, so another provider starts on its own default.
            let account = match (&moved, o.get("account"), &provider) {
                (Some((sign_in, _)), ..) => Some(sign_in.account.clone()),
                (None, Some(account), _) => Some(account),
                (None, None, Some(_)) if !task.account.is_empty() => Some(String::new()),
                _ => None,
            }
            .filter(|a| *a != task.account);
            // A task that stopped at a limit and moves on is not sent back there for a while.
            if let Some((_, from)) = &moved {
                let stopped = db
                    .fact(id, "limit")?
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .is_some_and(|limit| limit["kind"] != "billing");
                if stopped && !limited.iter().any(|(dir, _)| dir == from) {
                    limited.push((from.clone(), now()));
                }
                let kept: serde_json::Map<String, serde_json::Value> = limited.iter().map(|(dir, at)| (dir.clone(), serde_json::json!(at))).collect();
                db.set_fact(id, "limited_on", &serde_json::Value::Object(kept).to_string())?;
            }
            let next = (
                provider.clone().unwrap_or_else(|| task.provider.clone()),
                account.clone().unwrap_or_else(|| task.account.clone()),
            );
            let switched = next != before;
            if let Some(p) = o.get("permission").filter(|p| !p.is_empty()) {
                ensure!(
                    PERMISSIONS.contains(&p.as_str()),
                    "Unknown permission {p}. Use one of: {}",
                    PERMISSIONS.join(", ")
                );
            }
            if let Some(pl) = o.get("place") {
                ensure!(
                    crate::board::PLACES.contains(&pl.as_str()),
                    "Unknown place {pl}. Use one of: {}",
                    crate::board::PLACES.join(", ")
                );
            }
            let custom_prompt = o.text("prompt")?;
            let prompt = match custom_prompt {
                Some(text) => {
                    ensure!(!text.trim().is_empty(), "The continuation prompt cannot be empty");
                    text
                }
                None => handoff::continuation(&mut db, id, doc.as_ref(), switched)?,
            };
            let chosen_model = if o.has("fallback-model") {
                ensure!(
                    !(o.has("next") || o.get("account").is_some() || o.get("provider").is_some() || o.get("model").is_some()),
                    "--fallback-model cannot be combined with --next, --account, --provider or --model"
                );
                let fb = usage::fallback(&before.0, &before.1, &task.model, task_limit_text.as_deref())
                    .context("No smaller Claude model family has headroom on this sign-in")?;
                println!("{}", fb.why);
                Some(fb.model.to_owned())
            } else {
                o.get("model")
            };
            db.edit(
                id,
                None,
                &Fields {
                    provider,
                    account: account.clone(),
                    model: chosen_model,
                    effort: o.get("effort"),
                    permission: o.get("permission"),
                    place: o.get("place"),
                    ..Fields::default()
                },
            )?;
            if task.state != "queued" {
                db.change(id, "requeue")?;
            }
            db.set_session(id, "")?;
            let mode = if switched { "switch" } else { "fresh" };
            let from = doc.as_ref().map(|d| d.file.to_string_lossy().replace('\\', "/"));
            db.set_fact(
                id,
                "continue",
                &serde_json::json!({
                    "attempt": task.attempt + 1, "prompt": prompt, "mode": mode, "handoff": from, "at": now(),
                    "from": { "provider": before.0, "account": before.1 },
                })
                .to_string(),
            )?;
            db.record(
                id,
                "continue",
                &serde_json::json!({
                    "mode": mode, "handoff": doc.as_ref().map(|d| d.name.clone()),
                    "from": before.1, "to": next.1, "next": moved.is_some(),
                })
                .to_string(),
            )?;
            crate::horizon::observe_control_warn(&db, id, if switched { "task_switched" } else { "task_continued" });
            println!(
                "#{id} is queued to carry on in a new conversation{}, from {}. Start it with  entomatica start {id}",
                match (switched, next.1.as_str()) {
                    (false, _) => String::new(),
                    (true, "") => format!(" on {}'s own sign-in", next.0),
                    (true, name) => format!(" on {name}"),
                },
                match &doc {
                    Some(doc) => format!("docs/handoffs/{}", doc.name),
                    None => "its last answer".to_owned(),
                }
            );
            // Carried on elsewhere, it starts when the user says so again.
            if db.unschedule(id, "cancelled: the task is carried on in a new conversation")? {
                println!("Its scheduled start was cancelled. Schedule it again with  entomatica schedule {id} --after-reset");
            }
            point_out(&mut db, id)?;
        }
        "receive" => {
            let o = Opts::parse(args, &[], &[])?;
            ensure!(o.rest.len() <= 1, "Use receive [ID]");
            let caller = own_checked()?;
            let id = match o.rest.first() {
                Some(s) => target(s)?,
                None => caller.context("Name a task, or run this inside a session")?,
            };
            // Read by the task itself, a message is acknowledged to the session that left it.
            let notes: Vec<_> = db
                .receive(id, caller == Some(id))?
                .into_iter()
                .map(|(id, sender, at, body)| {
                    serde_json::json!({ "id": id, "from": sender, "at": at, "text": body })
                })
                .collect();
            println!("{}", serde_json::Value::Array(notes));
        }
        "done" | "requeue" | "resolve" => {
            if cmd == "resolve" {
                user_only("confirms a lost session has stopped")?;
            }
            let (valued, switches): (&[&str], &[&str]) = match cmd {
                "requeue" => (&[], &["fresh"]),
                "done" => (&["evidence"], &["pass", "miss"]),
                _ => (&[], &[]),
            };
            let o = Opts::parse(args, valued, switches)?;
            let id = target(o.one(&format!("{cmd} ID"))?)?;
            let verdict = if cmd == "done" {
                crate::horizon::parse_verdict_flags(o.has("pass"), o.has("miss"))?
            } else {
                None
            };
            let evidence = if cmd == "done" { o.get("evidence") } else { None };
            let pre_worktree = if cmd == "done" {
                db.task(id)
                    .ok()
                    .filter(|t| t.isolated)
                    .map(|_| session::folder(&db.project, id))
            } else {
                None
            };
            let status = db.change(id, cmd)?;
            if o.has("fresh") {
                db.set_session(id, "")?;
                println!("#{id} moved to {status}. Its next start is a new conversation");
            } else {
                println!("#{id} moved to {status}");
            }
            if cmd == "requeue" {
                crate::horizon::observe_control_warn(&db, id, "task_requeued");
            }
            if cmd == "done" {
                crate::horizon::capture_outcome_warn(
                    &db,
                    id,
                    "done",
                    verdict,
                    evidence.as_deref(),
                    pre_worktree.as_deref(),
                );
                finish::context_write_back(&mut db, id);
                handoff_left(&mut db, id);
            }
        }
        "merge" => {
            user_only("merges a task's work into the project")?;
            let o = Opts::parse(args, &["evidence"], &["pass", "miss"])?;
            let id = target(o.one("merge ID [--pass|--miss] [--evidence TEXT]")?)?;
            let verdict = crate::horizon::parse_verdict_flags(o.has("pass"), o.has("miss"))?;
            let evidence = o.get("evidence");
            if let Err(error) = session::merge_with_review(&mut db, id, verdict, evidence.as_deref()) {
                faults::note(&mut db, "merge", Some(id), "", &format!("{error:#}"));
                return Err(error);
            }
        }
        "discard" => {
            user_only("removes a task's folder and branch")?;
            let o = Opts::parse(args, &["evidence"], &["force", "pass", "miss"])?;
            let id = target(o.one("discard ID [--force] [--pass|--miss] [--evidence TEXT]")?)?;
            let verdict = crate::horizon::parse_verdict_flags(o.has("pass"), o.has("miss"))?;
            let evidence = o.get("evidence");
            if let Err(error) = session::discard_with_review(&mut db, id, o.has("force"), verdict, evidence.as_deref()) {
                faults::note(&mut db, "discard", Some(id), "", &format!("{error:#}"));
                return Err(error);
            }
        }
        "finish" => {
            user_only("finishes a task: it commits, merges and removes a folder in the user's name")?;
            let o = Opts::parse(
                args,
                &["message", "check-timeout", "evidence"],
                &["push", "skip-checks", "pause", "stop", "pr-on-reject", "verbose", "kill-helpers", "keep-worktree", "pass", "miss"],
            )?;
            let id = target(o.one(
                "finish ID [--push] [--pr-on-reject] [--stop] [--kill-helpers] [--keep-worktree] [--verbose] [--check-timeout N] [--message T] [--skip-checks] [--pass|--miss] [--evidence TEXT]",
            )?)?;
            let verdict = crate::horizon::parse_verdict_flags(o.has("pass"), o.has("miss"))?;
            let timeout_secs = parse_check_timeout(o.get("check-timeout"))?
                .or_else(|| finish::check_timeout_secs(&db));
            let outcome = finish::finish(
                &mut db,
                id,
                &finish::Options {
                    push: o.has("push"),
                    message: o.get("message"),
                    skip_checks: o.has("skip-checks"),
                    timeout_secs,
                    stop_running: o.has("stop"),
                    pr_on_reject: o.has("pr-on-reject"),
                    verbose: o.has("verbose"),
                    kill_helpers: o.has("kill-helpers"),
                    keep_worktree: o.has("keep-worktree"),
                    verdict: verdict.map(str::to_owned),
                    evidence: o.get("evidence"),
                },
            );
            if outcome.is_ok() {
                handoff_left(&mut db, id);
            }
            return paused(o.has("pause"), outcome.map(|()| 0));
        }
        "check" => {
            user_only("runs a task's checks: they are commands run in the user's name")?;
            let o = Opts::parse(args, &["timeout"], &["pause", "catalogue", "json"])?;
            if o.has("catalogue") {
                ensure!(o.rest.is_empty(), "Use check --catalogue [--json]");
                let presets = finish::load_catalogue(&db.project)?;
                if o.has("json") {
                    println!("{}", serde_json::to_string_pretty(&presets)?);
                } else if presets.is_empty() {
                    println!("No check presets in .entomatica/checks.json");
                } else {
                    for p in presets {
                        if p.description.is_empty() {
                            println!("{}  {}", p.name, p.command);
                        } else {
                            println!("{}  {}  — {}", p.name, p.command, p.description);
                        }
                    }
                }
                return paused(o.has("pause"), Ok(0));
            }
            let id = target(o.one("check ID [--timeout N] | check --catalogue [--json]")?)?;
            let timeout = parse_check_timeout(o.get("timeout"))?;
            let outcome = (if timeout.is_some() {
                let task = db.task(id)?;
                let folder = if task.isolated {
                    let wt = session::folder(&db.project, id);
                    ensure!(
                        wt.try_exists()?,
                        "Task #{id} has no folder. It has not been started, or its folder was removed"
                    );
                    session::attached(&db.project, id, &format!("entomatica/{id}"))?
                } else {
                    db.project.clone()
                };
                finish::run_checks_with_timeout(&mut db, id, &folder, timeout)
            } else {
                finish::check(&mut db, id)
            })
            .map(|passed| u8::from(!passed));
            if let Err(error) = &outcome {
                faults::note(&mut db, "check", Some(id), "", &format!("{error:#}"));
            }
            return paused(o.has("pause"), outcome);
        }
        "changes" => {
            let o = Opts::parse(args, &[], &["json"])?;
            let id = target(o.one("changes ID [--json]")?)?;
            let found = finish::changes(&mut db, id)?;
            if o.has("json") {
                println!("{found}");
            } else {
                view::changes(&found)?;
            }
        }
        "delete" => {
            user_only("deletes a task")?;
            let o = Opts::parse(args, &[], &[])?;
            let id = target(o.one("delete ID")?)?;
            // F106: prepare the outcome tombstone, and write it only after db.delete succeeds.
            let tombstone = db.task(id).ok().map(|t| {
                let source = db.fact(id, "source").ok().flatten().unwrap_or_else(|| "unknown".to_owned());
                let reviewed = db.fact(id, crate::review::FACT).ok().flatten().is_some_and(|s| s.contains("\"head\""));
                let discarded = db
                    .conn()
                    .query_row("SELECT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind='discard')", [id], |r| r.get::<_, bool>(0))
                    .unwrap_or(false);
                let outcome = if discarded {
                    "discarded"
                } else if t.checks == "passed" || (t.state == "done" && reviewed) {
                    "passed"
                } else if t.checks == "failed" {
                    "failed"
                } else {
                    "unverified"
                };
                crate::activity::OutcomeTombstone {
                    id,
                    source,
                    outcome: outcome.to_owned(),
                    checks: t.checks,
                    reviewed,
                    at: now() as i64,
                }
            });
            crate::horizon::observe_deleted_warn(&db, id);
            db.delete(id)?;
            if let Some(tomb) = tombstone {
                let _ = crate::activity::append_tombstone(db.state_dir(), &tomb);
            }
            println!("#{id} deleted. Its branch and folder, if any, were left alone.");
        }
        "schedule" => {
            // Starting a task later is the user's decision, made ahead of time. An editor window
            // takes it for the user when the time comes.
            user_only("schedules a task's start")?;
            let o = Opts::parse(args, &["at"], &["after-reset", "cancel", "take"])?;
            let id = target(o.one("schedule ID --after-reset | --at TIME | --cancel | --take")?)?;
            let given = [o.has("after-reset"), o.get("at").is_some(), o.has("cancel"), o.has("take")];
            ensure!(
                given.iter().filter(|g| **g).count() == 1,
                "Use schedule ID with one of --after-reset, --at TIME, --cancel or --take"
            );
            let at = now();
            if o.has("take") {
                return Ok(match db.take_schedule(id)? {
                    crate::board::Taken::Yes => {
                        println!("#{id}'s time has come and a slot is free: it is yours to start now, where it opens, as Start would. Its schedule is gone");
                        0
                    }
                    crate::board::Taken::Early(when) => {
                        println!("#{id} starts after {}. Nothing was changed", crate::history::when(when, at));
                        2
                    }
                    crate::board::Taken::NoSlot => {
                        println!("No free slot for #{id}. Nothing was changed: ask again when a slot is free");
                        3
                    }
                    crate::board::Taken::Waits(why) => {
                        println!("{why}. Its schedule is kept");
                        4
                    }
                    crate::board::Taken::Nothing => {
                        println!("#{id} has no scheduled start: it was taken, cancelled or started already");
                        5
                    }
                });
            }
            if o.has("cancel") {
                if db.unschedule(id, "cancelled by you")? {
                    println!("#{id}'s scheduled start was cancelled. It stays queued");
                } else {
                    println!("#{id} had no scheduled start");
                }
                return Ok(0);
            }
            let task = db.task(id)?;
            ensure!(
                task.state == "queued",
                "Only a queued task that has not started can be scheduled. #{id} is {}",
                task.state
            );
            let kept = match o.get("at") {
                Some(written) => crate::schedule::at_time(&task, crate::schedule::at(&written, at)?, at)?,
                None => crate::schedule::after_reset(&db, &task, at)?,
            };
            db.schedule(id, &kept)?;
            let when = crate::history::when(kept["at"].as_u64().unwrap_or(0), at);
            let why = match kept["how"].as_str() {
                Some("after-reset") => format!(
                    ", {} of {}",
                    kept["why"].as_str().unwrap_or_default(),
                    kept["called"].as_str().unwrap_or_default()
                ),
                _ => String::new(),
            };
            println!(
                "#{id} starts after {when}{why}. Nothing was started: an editor window with this board open starts it once that time has come and a slot is free. Start it now with  entomatica start {id}, or cancel with  entomatica schedule {id} --cancel"
            );
        }
        "prune" => {
            user_only("removes done tasks from the board")?;
            let o = Opts::parse(args, &["days"], &["dry-run", "json"])?;
            let Some(days) = crate::prune::days(
                o.get("days").as_deref(),
                db.pref(crate::prune::PREF)?.as_deref(),
            )?
            else {
                println!(
                    "Done tasks are kept: give --days N or set  entomatica pref {} --value N",
                    crate::prune::PREF
                );
                return Ok(0);
            };
            let report = crate::prune::run(&mut db, days, o.has("dry-run"), now() as i64)?;
            println!("{}", if o.has("json") { report.json().to_string() } else { report.text() });
        }
        "vault" => {
            user_only("configures or runs the encrypted vault destination")?;
            let sub = args.first().and_then(|s| s.to_str()).unwrap_or("show");
            let rest = if args.is_empty() { args } else { &args[1..] };
            match sub {
                "show" => {
                    match crate::vault::load_config(&db)? {
                        Some(dest) => println!("{}", serde_json::to_string_pretty(&dest)?),
                        None => println!("No vault configured. Use  entomatica vault set --command CMD --target TARGET"),
                    }
                }
                "set" => {
                    let o = Opts::parse(rest, &["command", "target", "name", "args", "verify-args", "timeout"], &[])?;
                    let cmd = o.get("command").context("Give --command CMD")?;
                    let target_dest = o.get("target").context("Give --target TARGET")?;
                    db.set_pref(crate::vault::PREF_COMMAND, &cmd)?;
                    db.set_pref(crate::vault::PREF_TARGET, &target_dest)?;
                    if let Some(name) = o.get("name") {
                        db.set_pref(crate::vault::PREF_NAME, &name)?;
                    }
                    if let Some(extra) = o.get("args") {
                        db.set_pref(crate::vault::PREF_ARGS, &extra)?;
                    }
                    if let Some(vargs) = o.get("verify-args") {
                        db.set_pref(crate::vault::PREF_VERIFY_ARGS, &vargs)?;
                    }
                    if let Some(secs) = o.get("timeout") {
                        db.set_pref(crate::vault::PREF_TIMEOUT_SECONDS, &secs)?;
                    }
                    println!("Vault configured for {}.", db.project.display());
                }
                "clear" => {
                    for key in [
                        crate::vault::PREF_COMMAND,
                        crate::vault::PREF_TARGET,
                        crate::vault::PREF_NAME,
                        crate::vault::PREF_ARGS,
                        crate::vault::PREF_VERIFY_ARGS,
                        crate::vault::PREF_TIMEOUT_SECONDS,
                    ] {
                        let _ = db.clear_pref(key);
                    }
                    println!("Vault configuration cleared.");
                }
                "upload" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = target(o.one("vault upload ID")?)?;
                    let dest = crate::vault::load_config(&db)?.context("No vault configured")?;
                    let branch = crate::session::read_git(&db.project, &["symbolic-ref", "--short", "HEAD"])
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default();
                    let head = crate::session::read_git(&db.project, &["rev-parse", "HEAD"])
                        .map(|s| s.trim().to_owned())
                        .context("Reading git HEAD for vault upload")?;
                    ensure!(!head.is_empty(), "Cannot determine git HEAD commit for vault upload");
                    let prior = db
                        .fact(id, "vault")?
                        .and_then(|s| serde_json::from_str::<crate::vault::VaultRecord>(&s).ok());
                    if let Some(prev) = prior.as_ref() {
                        let contains_merged = if prev.sha.is_empty() {
                            false
                        } else {
                            crate::session::git(&db.project)
                                .args(["merge-base", "--is-ancestor", &prev.sha, &head])
                                .status()
                                .is_ok_and(|s| s.success())
                        };
                        if let Some(question) = crate::vault::check_before_retry(prev, &dest, &head, contains_merged) {
                            let why = match question {
                                crate::vault::VaultQuestion::DestinationChanged { .. } => "vault destination changed since the last run",
                                crate::vault::VaultQuestion::BranchMoved { .. } => "branch moved since the last recorded upload",
                                crate::vault::VaultQuestion::UncertainLastRun { .. } => "last vault upload outcome is uncertain; run vault verify first",
                            };
                            bail!("Refusing blind retry: {why}");
                        }
                    }
                    let mut rec = prior.unwrap_or_else(|| {
                        crate::vault::VaultRecord::pending(&dest, &branch, &head, &crate::context_store::utc_now_iso())
                    });
                    crate::vault::execute_upload_with(
                        &db,
                        &dest,
                        &mut rec,
                        crate::vault::RunMode::Visible,
                        &crate::context_store::utc_now_iso(),
                        |in_flight| db.set_fact(id, "vault", &serde_json::to_string(in_flight)?),
                    )?;
                    db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?;
                    println!("{}", if o.has("json") { serde_json::to_string_pretty(&rec)? } else { crate::vault::format_status(&rec) });
                }
                "verify" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = target(o.one("vault verify ID")?)?;
                    let dest = crate::vault::load_config(&db)?.context("No vault configured")?;
                    let mut rec: crate::vault::VaultRecord = db
                        .fact(id, "vault")?
                        .context("No vault upload recorded for this task")
                        .and_then(|s| serde_json::from_str(&s).context("Invalid vault record"))?;
                    crate::vault::execute_verify(&db, &dest, &mut rec, crate::vault::RunMode::Visible, &crate::context_store::utc_now_iso())?;
                    db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?;
                    println!("{}", if o.has("json") { serde_json::to_string_pretty(&rec)? } else { crate::vault::format_status(&rec) });
                }
                other => bail!("Unknown vault subcommand {other}. Use show, set, clear, upload or verify"),
            }
        }
        "context" => {
            let group = args.first().and_then(|s| s.to_str()).unwrap_or("");
            let sub = args.get(1).and_then(|s| s.to_str()).unwrap_or("");
            let rest = if args.len() > 2 { &args[2..] } else { &[] };
            match (group, sub) {
                ("obsidian", "scan") => {
                    let o = Opts::parse(rest, &["folder"], &["json"])?;
                    let folder = PathBuf::from(o.get("folder").context("Give --folder DIR")?);
                    let scan = crate::context_store::scan_vault(&folder, &crate::context_store::ScanOptions::default())?;
                    println!("{}", if o.has("json") { serde_json::to_string_pretty(&scan)? } else { format!("{} notes found{}", scan.notes.len(), if scan.truncated { " (truncated)" } else { "" }) });
                }
                ("obsidian", "link") => {
                    let o = Opts::parse(rest, &["folder", "note"], &["write-back"])?;
                    let id = target(o.one("context obsidian link ID --folder DIR --note PATH [--write-back]")?)?;
                    let link = crate::context_store::ContextLink::Obsidian {
                        folder: PathBuf::from(o.get("folder").context("Give --folder DIR")?),
                        note: o.get("note").context("Give --note PATH")?,
                        write_back: o.has("write-back"),
                    };
                    db.set_fact(id, "context", &serde_json::to_string(&link)?)?;
                    println!("Linked Obsidian note to task #{id}.");
                }
                ("obsidian", "create") => {
                    let o = Opts::parse(rest, &["folder", "title", "prompt", "prompt-file"], &["write-back"])?;
                    let id = target(o.one("context obsidian create ID --folder DIR --title T")?)?;
                    let folder = PathBuf::from(o.get("folder").context("Give --folder DIR")?);
                    let title = o.get("title").context("Give --title T")?;
                    let prompt = o.text("prompt")?.unwrap_or_default();
                    let obs = crate::context_store::create_obsidian_note(&folder, &title, &prompt)?;
                    let link = crate::context_store::ContextLink::Obsidian {
                        folder: obs.folder,
                        note: obs.note.clone(),
                        write_back: o.has("write-back"),
                    };
                    db.set_fact(id, "context", &serde_json::to_string(&link)?)?;
                    println!("Created and linked Obsidian note {} to task #{id}.", obs.note);
                }
                ("asana", "workspaces") => {
                    let sources = [crate::context_store::TokenSource::default_env(), crate::context_store::TokenSource::secret_get("ASANA_TOKEN")];
                    let client = crate::context_store::AsanaClient::new(crate::context_store::resolve_asana_token(&sources)?)?;
                    println!("{}", serde_json::to_string_pretty(&client.workspaces()?)?);
                }
                ("asana", "projects") => {
                    let o = Opts::parse(rest, &["workspace"], &[])?;
                    let ws = o.get("workspace").context("Give --workspace GID")?;
                    let sources = [crate::context_store::TokenSource::default_env(), crate::context_store::TokenSource::secret_get("ASANA_TOKEN")];
                    let client = crate::context_store::AsanaClient::new(crate::context_store::resolve_asana_token(&sources)?)?;
                    println!("{}", serde_json::to_string_pretty(&client.projects(&ws)?)?);
                }
                ("asana", "tasks") => {
                    let o = Opts::parse(rest, &["project"], &[])?;
                    let pg = o.get("project").context("Give --project GID")?;
                    let sources = [crate::context_store::TokenSource::default_env(), crate::context_store::TokenSource::secret_get("ASANA_TOKEN")];
                    let client = crate::context_store::AsanaClient::new(crate::context_store::resolve_asana_token(&sources)?)?;
                    println!("{}", serde_json::to_string_pretty(&client.open_tasks(&pg)?)?);
                }
                ("asana", "link") => {
                    let o = Opts::parse(rest, &["task", "project", "name", "url"], &["write-back"])?;
                    let id = target(o.one("context asana link ID --task GID [--write-back]")?)?;
                    let link = crate::context_store::ContextLink::Asana {
                        task_gid: o.get("task").context("Give --task GID")?,
                        project_gid: o.get("project"),
                        name: o.get("name"),
                        url: o.get("url"),
                        write_back: o.has("write-back"),
                    };
                    db.set_fact(id, "context", &serde_json::to_string(&link)?)?;
                    println!("Linked Asana task to task #{id}.");
                }
                ("obsidian" | "asana", "unlink") => {
                    let o = Opts::parse(rest, &[], &[])?;
                    let id = target(o.one("context obsidian|asana unlink ID")?)?;
                    db.set_fact(id, "context", "")?;
                    println!("Removed context link from task #{id}.");
                }
                _ => bail!("Use context obsidian scan|link|create|unlink or context asana workspaces|projects|tasks|link|unlink"),
            }
        }
        "discover" => {
            let o = Opts::parse(args, &[], &["json"])?;
            let tombstones = db
                .pref("dismissed")?
                .map(|raw| crate::discover::Tombstones::parse_json_str(&raw))
                .transpose()?
                .unwrap_or_default();
            let snapshot = db.snapshot()?;
            let tracked: std::collections::HashSet<String> = snapshot
                .tasks
                .into_iter()
                .filter(|t| !t.session.is_empty())
                .map(|t| t.session)
                .collect();
            let cfg = crate::discover::DiscoverConfig::default();
            let report = crate::discover::discover_sessions(&db.project, &cfg, &tracked, &tombstones);
            if o.has("json") {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.sessions.is_empty() {
                println!("No untracked provider sessions found in this folder.");
            } else {
                for s in &report.sessions {
                    println!(
                        "{:?}  {}  {}",
                        s.provider,
                        s.session_id,
                        s.title.as_deref().unwrap_or("")
                    );
                }
            }
        }
        "dismiss" => {
            let o = Opts::parse(args, &[], &[])?;
            let sid = o.one("dismiss SESSION_ID")?;
            let mut tombstones = db
                .pref("dismissed")?
                .map(|raw| crate::discover::Tombstones::parse_json_str(&raw))
                .transpose()?
                .unwrap_or_default();
            tombstones.dismiss(&sid);
            db.set_pref("dismissed", &tombstones.to_json_string()?)?;
            println!("Dismissed session {sid}.");
        }
        "pr" => {
            if args.first().and_then(|s| s.to_str()) == Some("create") {
                user_only("opens a pull request on the remote in the user's name")?;
            }
            return crate::pr::run_pr(&db.project, args);
        }
        "issues" => match args.first().and_then(|s| s.to_str()) {
            Some("link") => {
                let id_s = args.get(1).and_then(|s| s.to_str()).context("Usage: entomatica issues link ID N")?;
                let id = target(id_s)?;
                let n: u64 = args
                    .get(2)
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim_start_matches('#'))
                    .and_then(|s| s.parse().ok())
                    .filter(|n| *n > 0)
                    .context("Usage: entomatica issues link ID N")?;
                db.set_fact(id, "issue", &n.to_string())?;
                println!("Linked GitHub issue #{n} to task #{id}.");
            }
            Some("unlink") => {
                let id_s = args.get(1).and_then(|s| s.to_str()).context("Usage: entomatica issues unlink ID")?;
                let id = target(id_s)?;
                db.set_fact(id, "issue", "")?;
                println!("Removed the GitHub issue link from task #{id}.");
            }
            _ => return crate::pr::run_issues(&db.project, args),
        },
        "review" => {
            use crate::review::{self, ReviewChoice, ReviewState, Side};
            ensure!(!args.is_empty(), "Use review diff|mark|note|notes|clear|task|evidence ID");
            let verb = args[0].to_string_lossy().into_owned();
            let o = Opts::parse(
                &args[1..],
                &["file", "line", "side", "text", "text-file", "remove", "rev", "provider", "model", "account", "effort", "pr-file"],
                &["json", "message", "send"],
            )?;
            let id = target(o.one("review VERB ID")?)?;
            let task = db.task(id)?;
            let project = db.project.clone();
            let mut state = ReviewState::from_fact(db.fact(id, review::FACT)?.as_deref())?;
            let diff = |state: &ReviewState| -> Result<review::ReviewDiffSummary> {
                ensure!(task.isolated, "Task #{id} works in the project folder; it has no branch diff to review");
                let onto = crate::session::read_git(&project, &["symbolic-ref", "--short", "HEAD"])?;
                let folder = crate::session::folder(&project, id);
                let folder = folder.try_exists()?.then_some(folder);
                review::review_since_last(&project, folder.as_deref(), onto.trim(), &format!("entomatica/{id}"), state)
            };
            let save = |db: &Board, state: &ReviewState| db.set_fact(id, review::FACT, &state.to_fact()?);
            match verb.as_str() {
                "diff" => {
                    let s = diff(&state)?;
                    let mut v = serde_json::to_value(&s)?;
                    v["notes"] = serde_json::to_value(&state.notes)?;
                    if o.has("json") { println!("{v}"); } else { println!("{}\n{}\n{}", s.label, s.patch, s.local_patch); }
                }
                "mark" => {
                    user_only("marks a review")?;
                    let s = diff(&state)?;
                    if let Some(rev) = o.get("rev") {
                        ensure!(rev == s.head, "The task moved on since this review was opened. Reopen it");
                    }
                    review::mark_reviewed(&mut state, &s, review::now())?;
                    save(&db, &state)?;
                    println!("Marked {} reviewed for #{id}.", &s.head[..10.min(s.head.len())]);
                }
                "note" => {
                    if let Some(n) = o.get("remove") {
                        ensure!(state.remove_note(n.parse()?), "No note {n}");
                    } else {
                        let line: u32 = o.get("line").context("Use --line N")?.parse()?;
                        let side = Side::parse(&o.get("side").unwrap_or_else(|| "new".into()))?;
                        let text = o.text("text")?.context("Use --text or --text-file")?;
                        state.add_note(&o.get("file").context("Use --file F")?, line, side, &text, review::now())?;
                    }
                    save(&db, &state)?;
                    if o.has("json") { println!("{}", state.to_fact()?); }
                }
                "notes" => {
                    if o.has("message") || o.has("send") {
                        let s = diff(&state)?;
                        let text = review::format_notes_for_send(&state.notes, Some(&s))?;
                        if o.has("send") {
                            leave(&mut db, id, &text)?;
                            state.clear_notes();
                            save(&db, &state)?;
                            println!("Sent review notes to #{id}.");
                        } else {
                            println!("{text}");
                        }
                    } else {
                        println!("{}", serde_json::to_string_pretty(&state.notes)?);
                    }
                }
                "clear" => {
                    user_only("clears a review")?;
                    state.clear();
                    save(&db, &state)?;
                }
                "task" => {
                    let s = diff(&state)?;
                    let choice = ReviewChoice { provider: o.get("provider"), model: o.get("model"), account: o.get("account"), effort: o.get("effort") };
                    let spec = review::review_task_spec(id, &task.title, &format!("entomatica/{id}"), &s, &choice)?;
                    let mut fields = crate::board::Fields::default();
                    fields.prompt = Some(spec.prompt.clone());
                    fields.provider = spec.provider.clone();
                    fields.model = spec.model.clone();
                    fields.account = spec.account.clone();
                    fields.effort = spec.effort.clone();
                    fields.permission = Some(spec.permission.clone());
                    let caller = own_checked()?;
                    fields.source = Some(match caller { Some(s) => format!("session #{s}"), None => "user".to_owned() });
                    fields.opener = caller;
                    let added = db.add(Some(&spec.title), true, spec.isolated, &fields)?;
                    if o.has("json") {
                        println!("{}", serde_json::json!({ "id": added, "reviews": id, "started": false }));
                    } else {
                        println!("Added #{added}, a read-only review of #{id}. It has not started: entomatica start {added}");
                    }
                }
                "evidence" => {
                    let changes = crate::finish::changes(&mut db, id)?;
                    let checks = crate::finish::commands(&db, id)?.len();
                    let results = db.fact(id, "checks.results")?.and_then(|t| serde_json::from_str(&t).ok());
                    let pr = match o.get("pr-file") {
                        Some(f) => Some(serde_json::from_str(&std::fs::read_to_string(f)?)?),
                        None => None,
                    };
                    let ev = review::review_evidence(&changes, db.fact(id, "checks.state")?.as_deref(), checks, results.as_ref(), pr.as_ref(), &state);
                    println!("{ev}");
                }
                other => bail!("Unknown review verb {other:?}. Use diff, mark, note, notes, clear, task or evidence"),
            }
        }
        "park" => {
            user_only("stops running sessions")?;
            let o = Opts::parse(args, &["confirm"], &["json"])?;
            let snap = db.snapshot()?;
            let entries = task_entries(&db, snap.tasks)?;
            let plan = crate::setup::park_plan(&entries, &crate::setup::ParkOptions::default());
            if let Some(tok) = o.get("confirm") {
                let confirm = crate::setup::ConfirmAction::yes(tok);
                let out = crate::setup::execute_park_plan(&plan, &confirm, |entry| {
                    if entry.place == "held" {
                        attach::stop(&db, entry.id)
                    } else {
                        db.ask_stop(entry.id).map(|_| ())
                    }
                })?;
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if o.has("json") {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                println!("{}", plan.summary_text());
            }
        }
        "sweep" => {
            user_only("removes orphan worktrees and branches")?;
            let o = Opts::parse(args, &["confirm"], &["json", "allow-unmerged"])?;
            let snap = db.snapshot()?;
            let entries = task_entries(&db, snap.tasks)?;
            let plan = crate::setup::sweep_plan(
                &db.project,
                &entries,
                &crate::setup::SweepOptions {
                    now_secs: now() as i64,
                    ..crate::setup::SweepOptions::default()
                },
            )?;
            if let Some(tok) = o.get("confirm") {
                let mut confirm = crate::setup::ConfirmAction::yes(tok);
                confirm.allow_unmerged_branches = o.has("allow-unmerged");
                let out = crate::setup::execute_sweep_plan(&db.project, &plan, &confirm)?;
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if o.has("json") {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                println!("{}", plan.summary_text());
            }
        }
        "focus" | "rename" | "status-line" => {
            let raw: Vec<String> = args.iter().map(|s| s.to_string_lossy().into_owned()).collect();
            match crate::setup::resolve_cli_alias(cmd, &raw)? {
                Some(crate::setup::CliAlias::Focus { id }) => {
                    let task = db.task(id)?;
                    if task.held {
                        return attach::attach(&db, id);
                    }
                    let detail = db.detail(id, false)?;
                    println!("{}", serde_json::to_string_pretty(&detail)?);
                }
                Some(crate::setup::CliAlias::Rename { id, title }) => {
                    db.edit(id, Some(&title), &Fields::default())?;
                    println!("Renamed #{id} to {title}.");
                }
                Some(crate::setup::CliAlias::StatusLine { id, json }) => {
                    let now_ts = now() as i64;
                    let tasks = match id {
                        Some(one) => vec![db.task(one)?],
                        None => db.snapshot()?.tasks,
                    };
                    let lines: Vec<String> = tasks
                        .into_iter()
                        .map(|task| {
                            let asks = (task.attention == "asked").then_some(true);
                            let quiet_minutes = (task.flag == "quiet" || task.flag == "quiet_severe")
                                .then(|| now_ts.saturating_sub(task.updated) as u64 / 60);
                            let repeating = (task.flag == "repeating" || task.flag == "paused_repeating")
                                .then(|| task.flag.clone());
                            let input = crate::setup::StatusLineInput {
                                id: task.id,
                                title: task.title,
                                state: task.state,
                                group: task.group.to_owned(),
                                since: task.turned.unwrap_or(task.updated),
                                checks: (!task.checks.is_empty()).then_some(task.checks),
                                asks,
                                quiet_minutes,
                                repeating,
                                doing: (!task.line.is_empty()).then_some(task.line),
                                last_reply: None,
                                chips: Vec::new(),
                            };
                            crate::setup::format_status_line(&input, now_ts)
                        })
                        .collect();
                    if json {
                        println!("{}", serde_json::Value::Array(lines.into_iter().map(serde_json::Value::String).collect()));
                    } else {
                        for line in lines {
                            println!("{line}");
                        }
                    }
                }
                None => bail!("Unknown alias {cmd}"),
            }
        }
        "usage" => {
            let o = Opts::parse(args, &["days"], &["json"])?;
            ensure!(
                o.rest.iter().map(String::as_str).eq(["daily"]),
                "Use usage daily [--days N] [--json]"
            );
            let days = o.get("days").map(|n| number(&n)).transpose()?.unwrap_or(14).min(366);
            let snapshot = db.snapshot()?;
            let daily = crate::history::daily(&db, &snapshot.tasks, days, now())?;
            if o.has("json") {
                println!("{daily}");
            } else {
                println!("{}", crate::history::table(&daily));
            }
        }
        "chat" => {
            let raw: Vec<String> = args.iter().map(|s| s.to_string_lossy().into_owned()).collect();
            let caller = own_checked()?;
            if raw.first().map(String::as_str) == Some("read") && !db.state_dir().join(crate::chat::CHAT_FILE).exists() {
                let mut json = false;
                let mut it = raw[1..].iter();
                while let Some(a) = it.next() {
                    match a.as_str() {
                        "--since" => { it.next().context("--since needs a number")?.parse::<i64>()?; }
                        "--limit" => { it.next().context("--limit needs a number")?.parse::<u32>()?; }
                        "--priority" | "--mine" => {}
                        "--json" => json = true,
                        other => bail!("chat read: unknown option {other}"),
                    }
                }
                println!("{}", if json { "[]" } else { "No chat messages." });
                return Ok(0);
            }
            let conn = crate::chat::open(db.state_dir())?;
            let cards: Vec<crate::chat::ChatCard> = db
                .snapshot()?
                .tasks
                .into_iter()
                .map(|t| crate::chat::ChatCard {
                    id: t.id,
                    title: t.title,
                    parent: t.parent,
                    closed: t.state == "done",
                })
                .collect();
            let (out, notices) = crate::chat::cli(&conn, &cards, caller, &raw)?;
            println!("{out}");
            for (to, text) in notices {
                let _ = leave(&mut db, to, &text);
            }
        }
        "claim" | "claim-tree" | "transfer" | "request-takeover" | "approve" | "deny" => {
            let mut raw = vec![cmd.to_owned()];
            raw.extend(args.iter().map(|s| s.to_string_lossy().into_owned()));
            let caller = own_checked()?;
            // F188 security gate: a session can NEVER pass --user by itself to approve or deny.
            if matches!(cmd, "approve" | "deny") && caller.is_some() && raw.iter().any(|a| a == "--user") {
                bail!("{cmd}: --user is only accepted from Robert's own terminal or UI, never from an agent session. Pass --token with Robert's operator token if he gave you one.");
            }
            let conn = crate::claim::open(db.state_dir())?;
            let runs_conn = db.state_dir().join(crate::runs::RUNS_FILE).exists().then(|| crate::runs::open(db.state_dir())).transpose()?;
            let cards: Vec<crate::claim::Card> = db
                .snapshot()?
                .tasks
                .into_iter()
                .map(|t| {
                    let governed = match runs_conn.as_ref() {
                        Some(c) => crate::runs::run_for_card_checked(c, i64::from(t.id))?.is_some(),
                        None => false,
                    };
                    Ok(crate::claim::Card {
                        id: t.id,
                        title: t.title,
                        parent: t.parent,
                        done: t.state == "done",
                        active: matches!(t.state.as_str(), "running" | "starting") || t.held,
                        governed,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let op_token = home::dir()
                .ok()
                .and_then(|d| std::fs::read_to_string(d.join("operator-token")).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let outcome = crate::claim::cli(&conn, &cards, caller, op_token.as_deref(), &raw)?;
            println!("{}", outcome.summary);
            for n in outcome.notices {
                let _ = leave(&mut db, n.card, &n.text);
            }
        }
        "subagent" => {
            let sub = args.first().and_then(|s| s.to_str()).unwrap_or_default();
            match sub {
                "roles" => {
                    let roles = crate::subagent_hooks::load_roles(&db.project)?;
                    println!("{}", serde_json::to_string_pretty(&roles)?);
                }
                "hooks" => {
                    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("entomatica"));
                    let cmd_str = format!("\"{}\" hook", exe.to_string_lossy());
                    println!("{}", serde_json::to_string_pretty(&crate::subagent_hooks::scoped_settings(&cmd_str))?);
                }
                "brief" | "gate" => {
                    let kind = if sub == "brief" { "subagent-brief" } else { "receipt-gate" };
                    let roles = crate::subagent_hooks::load_roles(&db.project)?;
                    let mut stdin = String::new();
                    io::stdin().lock().take(4 << 20).read_to_string(&mut stdin)?;
                    let out = crate::subagent_hooks::run_hook(kind, &stdin, &roles, &[]);
                    if !out.is_empty() {
                        println!("{out}");
                    }
                }
                _ => bail!("Use subagent roles|hooks|brief|gate"),
            }
        }
        "profiles" => {
            let caller = own_checked()?;
            let mut raw: Vec<String> = args.iter().map(|s| s.to_string_lossy().into_owned()).collect();
            // F110 security gate: on `profiles apply ID NAME`, resolve ID via `target()`, parse
            // flags before reading task_id, and always strip/reject spoofed `--parent` values.
            if raw.first().map(String::as_str) == Some("apply") {
                let mut filtered = Vec::with_capacity(raw.len() + 2);
                filtered.push("apply".to_owned());
                let mut requested_parent: Option<String> = None;
                let mut resolved_task_id: Option<u32> = None;
                let mut saw_positional = false;
                let mut after_double_dash = false;
                let mut i = 1;
                while i < raw.len() {
                    let arg = &raw[i];
                    if !after_double_dash && arg == "--" {
                        after_double_dash = true;
                        i += 1;
                        continue;
                    }
                    if !after_double_dash && arg == "--parent" {
                        let val = raw.get(i + 1).context("--parent needs a task id")?.clone();
                        requested_parent = Some(val);
                        i += 2;
                        continue;
                    }
                    if !after_double_dash {
                        if let Some(val) = arg.strip_prefix("--parent=") {
                            requested_parent = Some(val.to_owned());
                            i += 1;
                            continue;
                        }
                        if arg.starts_with('-') {
                            filtered.push(arg.clone());
                            i += 1;
                            continue;
                        }
                    }
                    if !saw_positional {
                        saw_positional = true;
                        let id = target(arg)?;
                        resolved_task_id = Some(id);
                        filtered.push(id.to_string());
                    } else {
                        filtered.push(arg.clone());
                    }
                    i += 1;
                }
                if let Some(task_id) = resolved_task_id {
                    let t = db.task(task_id)?;
                    if let Some(req) = requested_parent {
                        let req_id: u32 = req
                            .parse()
                            .with_context(|| format!("Invalid parent task id {req:?}"))?;
                        ensure!(
                            t.parent == Some(req_id),
                            "Refusing --parent {req_id} for task #{task_id}: its board parent is {:?}",
                            t.parent
                        );
                    }
                    if let Some(real_parent) = t.parent {
                        filtered.push("--parent".to_owned());
                        filtered.push(real_parent.to_string());
                    }
                } else if requested_parent.is_some() {
                    bail!("profiles apply requires TASK_ID before --parent can be checked");
                }
                raw = filtered;
            }
            let out = crate::profiles::cli(&home::dir()?, Some(&db.project), caller, &raw, crate::vault::sha256_hex)?;
            println!("{out}");
        }
        "plans" | "plan" => {
            let Some((sub_os, rest)) = args.split_first() else {
                bail!("Use plans list|preview|approve|run|archive|resolve-path|plan-first|dag ...");
            };
            let sub = sub_os.to_str().context("Arguments must be text")?;
            let parse_vars = |pairs: Vec<String>| -> Result<crate::plans::Values> {
                let mut map = crate::plans::Values::new();
                for pair in pairs {
                    let (k, v) = pair.split_once('=').with_context(|| format!("Use --var KEY=VALUE, got {pair:?}"))?;
                    map.insert(k.trim().to_owned(), crate::plans::InputValue::Text(v.to_owned()));
                }
                Ok(map)
            };
            match sub {
                "list" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let found = crate::plans::find_plans(&db.project);
                    if o.has("json") {
                        println!("{}", serde_json::to_string_pretty(&found)?);
                    } else if found.is_empty() {
                        println!("No plans in .entomatica/plans.");
                    } else {
                        for p in found {
                            let label = p.name.as_deref().unwrap_or(&p.rel);
                            let scope = if p.shared { "shared" } else { "private" };
                            println!("{} ({scope}) {}", label, p.about.unwrap_or_default());
                        }
                    }
                }
                "preview" => {
                    let o = Opts::parse(rest, &["var"], &["json"])?;
                    let file = o.one("plans preview FILE [--var K=V]... [--json]")?;
                    let values = parse_vars(o.all("var"))?;
                    let checks = crate::plans::load_checks(&db.project)?;
                    let prev = crate::plans::preview(&db.project, &file, &values, &checks, crate::vault::sha256_hex)?;
                    if o.has("json") {
                        println!("{}", serde_json::to_string_pretty(&prev)?);
                    } else {
                        println!("{}", prev.render());
                    }
                }
                "approve" => {
                    user_only("approves a plan")?;
                    let o = Opts::parse(rest, &["var"], &["json"])?;
                    let file = o.one("plans approve FILE [--var K=V]... [--json]")?;
                    let values = parse_vars(o.all("var"))?;
                    let checks = crate::plans::load_checks(&db.project)?;
                    let prev = crate::plans::preview(&db.project, &file, &values, &checks, crate::vault::sha256_hex)?;
                    let snap = crate::plans::approve(&db.project, &prev, crate::vault::sha256_hex)?;
                    if o.has("json") {
                        println!("{}", serde_json::json!({ "snapshot": snap, "digest": prev.digest }));
                    } else {
                        println!("Approved plan {file} -> {}", snap.display());
                    }
                }
                "run" => {
                    user_only("runs a plan")?;
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let snap = PathBuf::from(o.one("plans run SNAPSHOT_DIR [--json]")?);
                    let checks = crate::plans::load_checks(&db.project)?;
                    let plan_run = crate::plans::run_plan(&db.project, &snap, &checks, crate::vault::sha256_hex)?;
                    let mut created = std::collections::BTreeMap::<String, u32>::new();
                    for spec in &plan_run.specs {
                        let mut fields = Fields::default();
                        fields.prompt = Some(spec.prompt.clone());
                        fields.account = spec.account.clone();
                        fields.model = spec.model.clone();
                        fields.effort = spec.effort.clone();
                        fields.permission = spec.permission.clone();
                        let check_cmds: Vec<String> = spec.checks.iter().map(|c| c.run.clone()).collect();
                        if !check_cmds.is_empty() {
                            fields.checks = Some(check_cmds);
                        }
                        let after_ids: Vec<u32> = spec.after.iter().filter_map(|k| created.get(k).copied()).collect();
                        if !after_ids.is_empty() {
                            fields.after = Some(after_ids);
                        }
                        fields.source = Some(format!("plan {}", plan_run.name));
                        let id = db.add(Some(&spec.title), true, true, &fields)?;
                        let _ = db.set_fact(id, "plan.file", &plan_run.name);
                        if let (true, Some(d)) = (spec.may_open, spec.delegation) {
                            let _ = db.delegate(id, &crate::board::delegation::Limits {
                                open: Some(d.open),
                                total: Some(d.total),
                                depth: Some(d.depth),
                                running: Some(d.running),
                            });
                        }
                        created.insert(spec.key.clone(), id);
                    }
                    if o.has("json") {
                        println!("{}", serde_json::json!({ "plan": plan_run.name, "created": created, "waves": plan_run.waves }));
                    } else {
                        println!("Queued {} task(s) from plan {} (none started yet).", created.len(), plan_run.name);
                    }
                }
                "archive" => {
                    user_only("archives a plan")?;
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let file = o.one("plans archive FILE")?;
                    let arch = crate::plans::archive_plan(&db.project, &file)?;
                    if o.has("json") {
                        println!("{}", serde_json::to_string_pretty(&arch)?);
                    } else {
                        println!("Archived {} -> {}", arch.from.display(), arch.to.display());
                    }
                }
                "resolve-path" => {
                    let o = Opts::parse(rest, &["worktree"], &[])?;
                    let rel = o.one("plans resolve-path PATH [--worktree DIR]")?;
                    let wt = o.get("worktree").map(PathBuf::from);
                    let path = crate::plans::resolve_plan_write_path(&db.project, wt.as_deref(), &rel)?;
                    println!("{}", path.display());
                }
                "plan-first" => {
                    let o = Opts::parse(rest, &[], &[])?;
                    let name = o.rest.join(" ");
                    ensure!(!name.trim().is_empty(), "Use plans plan-first NAME");
                    println!("{}", crate::plans::plan_first_instructions(&name, &crate::plans::plans_dir(&db.project)));
                }
                "dag" => {
                    let o = Opts::parse(rest, &["slots", "var"], &["json"])?;
                    let file = o.one("plans dag FILE [--slots N] [--json]")?;
                    let slots = o.get("slots").map(|n| number(&n)).transpose()?.unwrap_or(4);
                    let values = parse_vars(o.all("var"))?;
                    let checks = crate::plans::load_checks(&db.project)?;
                    let prev = crate::plans::preview(&db.project, &file, &values, &checks, crate::vault::sha256_hex)?;
                    let d = crate::plans::schedule(&prev.specs, &prev.plan.capacities())
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    let waves = d.waves(slots as usize);
                    if o.has("json") {
                        println!("{}", serde_json::json!({ "order": d.order(), "waves": waves }));
                    } else {
                        for (i, w) in waves.iter().enumerate() {
                            println!("Wave {}: {}", i + 1, w.join(", "));
                        }
                    }
                }
                other => bail!("Unknown plans subcommand {other:?}. Use list, preview, approve, run, archive, resolve-path, plan-first or dag"),
            }
        }
        "runs" => {
            let Some((sub_os, rest)) = args.split_first() else {
                bail!("Use runs create|approve|show|report|pause|resume|stop|archive|recover|watcher|lease|assign|submit|readiness|export ...");
            };
            let sub = sub_os.to_str().context("Arguments must be text")?;
            let conn = crate::runs::open(db.state_dir())?;
            let caller = own_checked()?.map(i64::from);
            let run_id_arg = |s: &str| -> Result<i64> { s.parse::<i64>().context("Expected a run id") };
            match sub {
                "create" => {
                    let o = Opts::parse(rest, &["profile"], &["json"])?;
                    ensure!(o.rest.len() >= 2, "Use runs create ROOT_ID TITLE [--profile P]");
                    let root = target(&o.rest[0])?;
                    let title = o.rest[1..].join(" ");
                    let id = crate::runs::create_run(&conn, i64::from(root), &title, o.get("profile").as_deref())?;
                    if o.has("json") {
                        println!("{}", serde_json::json!({ "id": id, "root": root, "title": title }));
                    } else {
                        println!("Created governed run #{id} for root #{root} (awaiting approval).");
                    }
                }
                "approve" => {
                    let o = Opts::parse(rest, &["max-open", "max-total", "max-depth", "max-running", "check", "allow", "deny", "pending-threshold", "max-watchers", "per-watcher-cap"], &["watchers", "json"])?;
                    let id = run_id_arg(&o.one("runs approve RUN_ID [OPTIONS]")?)?;
                    let mut p = crate::runs::PlanApproval::default();
                    if let Some(v) = o.get("max-open") { p.caps.max_open = number(&v)?; }
                    if let Some(v) = o.get("max-total") { p.caps.max_total = number(&v)?; }
                    if let Some(v) = o.get("max-depth") { p.caps.max_depth = number(&v)?; }
                    if let Some(v) = o.get("max-running") { p.caps.max_running = number(&v)?; }
                    p.checks = o.all("check");
                    p.allow = o.all("allow");
                    p.deny = o.all("deny");
                    p.watchers.enabled = o.has("watchers");
                    if let Some(v) = o.get("pending-threshold") { p.watchers.pending_threshold = number(&v)?; }
                    if let Some(v) = o.get("max-watchers") { p.watchers.max_watchers = number(&v)?; }
                    if let Some(v) = o.get("per-watcher-cap") { p.watchers.per_watcher_cap = number(&v)?; }
                    crate::runs::approve_plan(&conn, id, caller, &p)?;
                    if o.has("json") { println!("{}", serde_json::json!({ "approved": true, "run": id })); }
                    else { println!("Approved run #{id}."); }
                }
                "show" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs show RUN_ID [--json]")?)?;
                    let r = crate::runs::run(&conn, id)?;
                    if o.has("json") { println!("{}", serde_json::to_string_pretty(&r)?); }
                    else { println!("Run #{}: {} ({})", r.id, r.title, r.state.as_str()); }
                }
                "report" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs report RUN_ID [--json]")?)?;
                    let rep = crate::runs::report(&conn, id)?;
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                }
                "pause" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs pause RUN_ID")?)?;
                    crate::runs::pause(&conn, id)?;
                    if o.has("json") { println!("{}", serde_json::json!({ "paused": true, "run": id })); }
                    else { println!("Paused run #{id} (branches and worktrees kept)."); }
                }
                "resume" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs resume RUN_ID")?)?;
                    crate::runs::resume(&conn, id, caller)?;
                    if o.has("json") { println!("{}", serde_json::json!({ "resumed": true, "run": id })); }
                    else { println!("Resumed run #{id}."); }
                }
                "stop" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs stop RUN_ID")?)?;
                    let out = crate::runs::stop(&conn, id)?;
                    if o.has("json") { println!("{}", serde_json::to_string_pretty(&out)?); }
                    else { println!("Stopped run #{id} ({} interrupted, branches and worktrees kept).", out.interrupted.len()); }
                }
                "archive" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("runs archive RUN_ID")?)?;
                    crate::runs::archive(&conn, id, caller)?;
                    if o.has("json") { println!("{}", serde_json::json!({ "archived": true, "run": id })); }
                    else { println!("Archived run #{id} (branches and worktrees kept)."); }
                }
                "recover" => {
                    user_only("recovers a governed run")?;
                    let o = Opts::parse(rest, &["live"], &["json"])?;
                    let id = run_id_arg(&o.one("runs recover RUN_ID [--live A,B]")?)?;
                    let live = parse_id_list(o.get("live"), "--live")?;
                    let rec = crate::runs::recover_on_reload(&conn, id, &live)?;
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                }
                "watcher" => {
                    let o = Opts::parse(rest, &["pending"], &["json"])?;
                    let id = run_id_arg(&o.one("runs watcher RUN_ID [--pending A,B]")?)?;
                    let pending = parse_id_list(o.get("pending"), "--pending")?;
                    let brief = std::fs::read_to_string(db.project.join(crate::runs::WATCHER_BRIEF_PATH)).unwrap_or_default();
                    let spec = crate::runs::watcher_trigger_spec(&conn, id, &pending, &brief)?;
                    println!("{}", serde_json::to_string_pretty(&spec)?);
                }
                "lease" => {
                    let Some((act_os, lrest)) = rest.split_first() else { bail!("Use runs lease acquire|heartbeat|release|expire ...") };
                    match act_os.to_str().unwrap_or_default() {
                        "acquire" => {
                            let o = Opts::parse(lrest, &["ttl"], &[])?;
                            ensure!(o.rest.len() == 3, "Use runs lease acquire RUN_ID CARD RESOURCE [--ttl S]");
                            let card = i64::from(target(&o.rest[1])?);
                            if let Some(me) = caller {
                                ensure!(me == card, "A session may only acquire leases for its own card (#{me}), not #{card}");
                            }
                            let l = crate::runs::acquire_lease(&conn, run_id_arg(&o.rest[0])?, card, &o.rest[2], o.get("ttl").and_then(|s| s.parse().ok()).unwrap_or(300), now() as i64)?;
                            println!("{}", serde_json::to_string_pretty(&l)?);
                        }
                        "heartbeat" => {
                            let o = Opts::parse(lrest, &["ttl"], &[])?;
                            ensure!(o.rest.len() == 2, "Use runs lease heartbeat RESOURCE CARD [--ttl S]");
                            let card = i64::from(target(&o.rest[1])?);
                            if let Some(me) = caller {
                                ensure!(me == card, "A session may only heartbeat leases for its own card (#{me}), not #{card}");
                            }
                            let l = crate::runs::heartbeat(&conn, &o.rest[0], card, o.get("ttl").and_then(|s| s.parse().ok()).unwrap_or(300), now() as i64)?;
                            println!("{}", serde_json::to_string_pretty(&l)?);
                        }
                        "release" => {
                            let o = Opts::parse(lrest, &[], &[])?;
                            ensure!(o.rest.len() == 2, "Use runs lease release RESOURCE CARD");
                            let card = i64::from(target(&o.rest[1])?);
                            if let Some(me) = caller {
                                ensure!(me == card, "A session may only release leases for its own card (#{me}), not #{card}");
                            }
                            crate::runs::release_lease(&conn, &o.rest[0], card)?;
                            println!("Released lease {}.", o.rest[0]);
                        }
                        "expire" => {
                            user_only("expires leases in a governed run")?;
                            let gone = crate::runs::expire_leases(&conn, now() as i64)?;
                            println!("{}", serde_json::to_string_pretty(&gone)?);
                        }
                        other => bail!("Unknown lease action {other:?}"),
                    }
                }
                "assign" => {
                    user_only("assigns work inside a governed run")?;
                    let o = Opts::parse(rest, &["goal", "file", "accept"], &[])?;
                    ensure!(o.rest.len() == 2, "Use runs assign RUN_ID CARD --goal G [--file F]... [--accept A]...");
                    let a = crate::runs::Assignment {
                        goal: o.get("goal").context("--goal required")?,
                        files: o.all("file"),
                        acceptance: o.all("accept"),
                    };
                    crate::runs::assign(&conn, run_id_arg(&o.rest[0])?, i64::from(target(&o.rest[1])?), &a)?;
                    println!("Assigned card #{}.", o.rest[1]);
                }
                "submit" => {
                    let o = Opts::parse(rest, &["commit", "summary", "file"], &[])?;
                    ensure!(o.rest.len() == 2, "Use runs submit RUN_ID CARD --commit SHA --summary S [--file F]...");
                    let card = i64::from(target(&o.rest[1])?);
                    if let Some(me) = caller {
                        ensure!(me == card, "A session may only submit for its own card (#{me}), not #{card}");
                    }
                    let s = crate::runs::Submission {
                        commit_sha: o.get("commit").context("--commit required")?,
                        summary: o.get("summary").context("--summary required")?,
                        files: o.all("file"),
                        submitted_at: now() as i64,
                    };
                    let sid = crate::runs::submit(&conn, run_id_arg(&o.rest[0])?, card, &s)?;
                    println!("Recorded submission #{sid}.");
                }
                "readiness" => {
                    let o = Opts::parse(rest, &["commit"], &["clean", "push", "json"])?;
                    ensure!(o.rest.len() == 2, "Use runs readiness RUN_ID CARD --commit SHA [--clean] [--push] [--json]");
                    let input = crate::runs::ReadinessInput {
                        card: i64::from(target(&o.rest[1])?),
                        commit_sha: o.get("commit").context("--commit required")?,
                        clean: o.has("clean"),
                        push: o.has("push"),
                        caller,
                        now: now() as i64,
                    };
                    let r = crate::runs::readiness(&conn, run_id_arg(&o.rest[0])?, &input)?;
                    println!("{}", serde_json::to_string_pretty(&r)?);
                }
                "export" => {
                    user_only("exports evidence from a governed run")?;
                    let o = Opts::parse(rest, &["out", "file"], &["json"])?;
                    let id = run_id_arg(&o.one("runs export RUN_ID --out DIR [--file F]...")?)?;
                    let out_dir = PathBuf::from(o.get("out").context("--out required")?);
                    let files = o.all("file");
                    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
                    let manifest = crate::runs::export_evidence(&conn, id, &db.project, &refs, &out_dir, crate::vault::sha256_hex)?;
                    if o.has("json") { println!("{}", serde_json::to_string_pretty(&manifest)?); }
                    else { println!("Exported {} evidence artifact(s) to {}.", manifest.artifacts.len(), out_dir.display()); }
                }
                other => bail!("Unknown runs subcommand {other:?}"),
            }
        }
        "council" => {
            let Some((sub_os, rest)) = args.split_first() else {
                bail!("Use council members|save|package|judge|reconcile|override|specs ...");
            };
            let sub = sub_os.to_str().context("Arguments must be text")?;
            let conn = crate::runs::open(db.state_dir())?;
            let caller = own_checked()?.map(i64::from);
            let run_id_arg = |s: &str| -> Result<i64> { s.parse::<i64>().context("Expected a run id") };
            match sub {
                "members" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("council members RUN_ID")?)?;
                    println!("{}", serde_json::to_string_pretty(&crate::council::members(&conn, id)?)?);
                }
                "save" => {
                    let o = Opts::parse(rest, &["file"], &[])?;
                    let id = run_id_arg(&o.one("council save RUN_ID --file F")?)?;
                    let text = std::fs::read_to_string(o.get("file").context("--file required")?)?;
                    let members: Vec<crate::council::Member> = serde_json::from_str(&text)?;
                    crate::council::save_members(&conn, id, caller, &members)?;
                    println!("Saved {} council member(s) for run #{id}.", members.len());
                }
                "package" => {
                    user_only("creates a council review package")?;
                    let o = Opts::parse(rest, &["commit", "diff"], &["json"])?;
                    let id = run_id_arg(&o.one("council package RUN_ID --commit SHA --diff TEXT")?)?;
                    let pkg = crate::council::build_package(&conn, id, &o.get("commit").context("--commit required")?, &o.get("diff").unwrap_or_default(), &[], crate::vault::sha256_hex)?;
                    println!("{}", serde_json::to_string_pretty(&pkg)?);
                }
                "judge" => {
                    let o = Opts::parse(rest, &["member", "digest", "verdict", "rationale"], &[])?;
                    let id = run_id_arg(&o.one("council judge RUN_ID --member M --digest D --verdict V --rationale R")?)?;
                    let member = o.get("member").context("--member required")?;
                    if let Some(me) = caller {
                        let bound_run = crate::runs::run_for_card_checked(&conn, me)?;
                        let bound_member = db.fact(me as u32, "council.member")?;
                        ensure!(
                            bound_run == Some(id) && bound_member.as_deref() == Some(member.as_str()),
                            "Card #{me} may only submit council judgments for its own run and assigned member"
                        );
                    }
                    let verdict = crate::council::Verdict::parse(&o.get("verdict").context("--verdict required")?)?;
                    crate::council::judge(&conn, id, &member, &o.get("digest").context("--digest required")?, verdict, &o.get("rationale").context("--rationale required")?)?;
                    println!("Recorded council judgment for run #{id}.");
                }
                "reconcile" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("council reconcile RUN_ID")?)?;
                    println!("{}", serde_json::to_string_pretty(&crate::council::reconcile(&conn, id)?)?);
                }
                "override" => {
                    let o = Opts::parse(rest, &["digest", "reason"], &[])?;
                    let id = run_id_arg(&o.one("council override RUN_ID --digest D --reason R")?)?;
                    crate::council::override_verdict(&conn, id, caller, &o.get("digest").context("--digest required")?, &o.get("reason").context("--reason required")?)?;
                    println!("Recorded user override for run #{id}.");
                }
                "specs" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let id = run_id_arg(&o.one("council specs RUN_ID")?)?;
                    println!("{}", serde_json::to_string_pretty(&crate::council::member_task_specs(&conn, id)?)?);
                }
                other => bail!("Unknown council subcommand {other:?}"),
            }
        }
        "helpers" => {
            let Some((sub_os, rest)) = args.split_first() else {
                bail!("Use helpers list|show NAME|replay NAME|regression [--dir DIR] [--json]");
            };
            let sub = sub_os.to_str().context("Arguments must be text")?;
            match sub {
                "list" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let items = crate::activity::list_receipts(db.state_dir())?;
                    if o.has("json") {
                        println!("{}", serde_json::to_string_pretty(&items)?);
                    } else if items.is_empty() {
                        println!("No helper receipts yet.");
                    } else {
                        for r in items {
                            println!("{} ({}, {}, {} {})", r.name, r.kind, r.outcome, r.provider, r.model);
                        }
                    }
                }
                "show" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let name = o.one("helpers show NAME")?;
                    let val = crate::activity::read_receipt(db.state_dir(), &name)?;
                    println!("{}", serde_json::to_string_pretty(&val)?);
                }
                "replay" => {
                    let o = Opts::parse(rest, &[], &["json"])?;
                    let name = o.one("helpers replay NAME")?;
                    let res = crate::activity::replay_receipt(db.state_dir(), &name)?;
                    println!("{}", serde_json::to_string_pretty(&res)?);
                    if !res.valid {
                        return Ok(1);
                    }
                }
                "regression" => {
                    let o = Opts::parse(rest, &["dir"], &["json"])?;
                    let dir = o
                        .get("dir")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| db.state_dir().join("helpers").join("regression"));
                    let rep = crate::activity::run_regression(&dir)?;
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                    if rep.failed > 0 {
                        return Ok(1);
                    }
                }
                other => bail!("Unknown helpers verb {other:?}. Use list, show, replay or regression"),
            }
        }
        "horizon" => {
            let mut strings = Vec::with_capacity(args.len());
            for a in args {
                strings.push(a.to_str().context("Arguments must be text")?.to_owned());
            }
            let code = crate::horizon::cli_horizon(&mut db, &strings)?;
            return Ok(code.clamp(0, 255) as u8);
        }
        _ => bail!("Unknown command or arguments. Run entomatica --help for examples."),
    }
    Ok(0)
}

pub fn run() -> ExitCode {
    match command() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("Entomatica: {e:#}");
            ExitCode::FAILURE
        }
    }
}
