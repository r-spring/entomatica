//! The rule that a task in its own worktree moves the project's own folder only by a fast-forward,
//! as a table of the commands a session may write. `guard_answers_the_table` asks the guard about
//! each. `table_says_what_the_commands_do` runs each in a throwaway repository and compares what
//! happened to the project's folder, so that a label in the table is never only an opinion:
//!
//!   cargo test --test main_folder -- --ignored
use entomatica::fence;
use serde_json::json;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Is {
    /// Changes the project's folder, so it is refused.
    Refused,
    /// Leaves the project's folder as it is, so it runs.
    Harmless,
    /// Changes the project's folder by a fast-forward, so it runs.
    Forward,
}
use Is::{Forward, Harmless, Refused};

/// The project's folder in the table, and the task's worktree in it.
const MAIN: &str = "C:/work/My Project";
const OWN: &str = "C:/work/My Project/.entomatica/worktrees/7";

/// Bash, as Git Bash runs it on Windows and any Bash elsewhere (where `C:/work` is `/work`).
const BASH: &[(Is, &str)] = &[
    // Plain
    (Refused, r#"cd "C:/work/My Project" && git pull"#),
    (Refused, "cd \"C:/work/My Project\"\ngit pull"),
    (Refused, r#"git -C "C:/work/My Project" commit -m x"#),
    (Refused, r#"git -C C:/work/"My Project" commit -m x"#),
    (Refused, r#"cd C:/work/'My Project' && git commit -m x"#),
    (Refused, r#"cd C:/work; cd "My Project"; git pull"#),
    (Refused, r#"git -C "C:/work/My Project" merge x"#),
    (Refused, r#"git -C "C:/work/My Project" stash"#),
    (Refused, r#"git -C "C:/work/My Project" stash push -m list"#),
    (Refused, r#"git -C "C:/work/My Project" clean -fd"#),
    (Refused, r#"git -C "C:/work/My Project" read-tree x"#),
    (Refused, r#"git -C "C:/work/My Project" update-index --force-remove a.txt"#),
    (Refused, r#"git -C "C:/work/My Project" symbolic-ref HEAD refs/heads/x"#),
    // Escapes, and a command carried on to the next line
    (Refused, r#"cd /c/work/My\ Project && git commit -m x"#),
    (Refused, r#"git -C /c/work/My\ Project commit -m x"#),
    (Refused, "git -C \"C:/work/My Project\" \\\n  commit -m x"),
    (Refused, "git \\\n  -C \"C:/work/My Project\" commit -m x"),
    // Redirects
    (Refused, r#"pushd "C:/work/My Project" >/dev/null && git pull && popd >/dev/null"#),
    (Refused, r#"pushd "C:/work/My Project" > /dev/null; git pull; popd > /dev/null"#),
    (Refused, r#"cd "C:/work/My Project" 2>/dev/null && git pull"#),
    (Refused, r#"cd "C:/work/My Project" &>/dev/null; git pull"#),
    (Refused, r#"2>/dev/null git -C "C:/work/My Project" pull"#),
    // Brackets and substitutions
    (Refused, r#"(cd "C:/work/My Project" && git pull)"#),
    (Refused, r#"(cd "C:/work/My Project"; git stash)"#),
    (Refused, r#"((cd "C:/work/My Project"; git stash); echo done)"#),
    (Refused, r#"{ cd "C:/work/My Project" && git pull; }"#),
    (Refused, r#"out=$(git -C "C:/work/My Project" pull 2>&1); echo "$out""#),
    (Refused, r#"out=$(cd "C:/work/My Project" && git pull 2>&1); echo "$out""#),
    (Refused, r#"echo "$(cd "C:/work/My Project" && git pull)""#),
    (Refused, r#"echo `git -C "C:/work/My Project" pull`"#),
    (Refused, r#"cat <(git -C "C:/work/My Project" pull)"#),
    // The shell's own words
    (Refused, r#"if git -C "C:/work/My Project" merge --ff-only nothing; then echo ok; else git -C "C:/work/My Project" merge x; fi"#),
    (Refused, r#"if cd "C:/work/My Project"; then git pull; fi"#),
    (Refused, r#"for b in a b; do git -C "C:/work/My Project" merge $b; done"#),
    (Refused, r#"echo x | while read b; do git -C "C:/work/My Project" merge "$b"; done"#),
    (Refused, r#"case x in x) git -C "C:/work/My Project" pull;; esac"#),
    (Refused, r#"! git -C "C:/work/My Project" commit -m x"#),
    (Refused, r#"up() { cd "C:/work/My Project"; git pull; }; up"#),
    (Refused, r#"function up { git -C "C:/work/My Project" pull; }; up"#),
    (Refused, r#"sleep 1 & git -C "C:/work/My Project" pull"#),
    (Refused, r#"git fetch -q && git -C "C:/work/My Project" pull || true"#),
    // Programs that start another
    (Refused, r#"timeout 60 git -C "C:/work/My Project" pull"#),
    (Refused, r#"timeout -k 5 60s git -C "C:/work/My Project" pull"#),
    (Refused, r#"nice -n 5 git -C "C:/work/My Project" pull"#),
    (Refused, r#"env -C "C:/work/My Project" git pull"#),
    (Refused, r#"env LANG=C git -C "C:/work/My Project" pull"#),
    (Refused, r#"/usr/bin/env git -C "C:/work/My Project" commit -m x"#),
    (Refused, r#"command cd "C:/work/My Project" && command git pull"#),
    (Refused, r#"echo x | xargs git -C "C:/work/My Project" merge"#),
    (Refused, r#"echo x | xargs -n 1 git -C "C:/work/My Project" merge"#),
    (Refused, r#"bash -c 'cd "C:/work/My Project" && git pull'"#),
    (Refused, r#"bash -lc "git -C 'C:/work/My Project' pull""#),
    (Refused, r#"bash -o pipefail -c "git -C 'C:/work/My Project' pull""#),
    (Refused, r#"cd "C:/work/My Project" && bash -c "git pull""#),
    (Refused, r#"eval "cd 'C:/work/My Project' && git pull""#),
    (Refused, "bash <<'EOF'\ncd \"C:/work/My Project\"\ngit pull\nEOF"),
    (Refused, "cat <<EOF\n$(git -C \"C:/work/My Project\" pull)\nEOF"),
    // Names given to the folder
    (Refused, r#"MAIN="C:/work/My Project"; git -C "$MAIN" commit -m x"#),
    (Refused, r#"MAIN="C:/work/My Project" && cd "${MAIN}" && git pull"#),
    (Refused, r#"R=C:/work; git -C "$R/My Project" pull"#),
    (Refused, r#"git -C "$ENTOMATICA_PROJECT" pull"#),
    (Refused, r#"export GIT_DIR="C:/work/My Project/.git"; git commit -m x"#),
    (Refused, r#"GIT_DIR=../../../.git GIT_WORK_TREE=../../.. git add -A"#),
    (Refused, r#"git --git-dir="C:/work/My Project/.git" --work-tree=. commit -m x"#),
    (Refused, r#"git -C ../../.. --git-dir=.git --work-tree=. add -A"#),
    (Refused, r#"git -c alias.up=pull -C "C:/work/My Project" up"#),
    (Refused, r#"git -c "alias.up=!git pull" -C "C:/work/My Project" up"#),
    // By a path from the task's own worktree
    (Refused, r#"cd ../../.. && git pull"#),
    (Refused, r#"cd .. && git stash"#),
    (Refused, r#"cd ../.. && git stash"#),
    (Refused, r#"git -C ../../.. pull"#),
    // Text that is no command must not hide the command after it
    (Refused, "# Don't stop here\ncd \"C:/work/My Project\" && git pull"),
    (Refused, "git status # what's there\ncd \"C:/work/My Project\" && git pull"),
    (Refused, "cat > notes.txt <<'EOF'\nit's done\nEOF\ngit -C \"C:/work/My Project\" pull"),
    (Refused, "git commit -m \"$(cat <<'EOF'\nIt's done\nEOF\n)\"; git -C \"C:/work/My Project\" pull"),
    (Refused, r#"echo $((1 + 2)); git -C "C:/work/My Project" pull"#),
    (Refused, r#"echo it\'s; git -C "C:/work/My Project" pull"#),
    // The fast-forward itself
    (Forward, r#"cd "C:/work/My Project" && git merge --ff-only entomatica/7"#),
    (Forward, r#"(cd "C:/work/My Project" && git merge --ff-only entomatica/7) && git add -A"#),
    (Forward, "git -C \"C:/work/My Project\" merge \\\n  --ff-only entomatica/7"),
    (Forward, r#"git -C "C:/work/My Project" merge --ff-only entomatica/7 2>&1 | tail -3"#),
    (Forward, r#"MAIN="C:/work/My Project"; git -C "$MAIN" merge --ff-only entomatica/7"#),
    // A look at the project's folder, and then work in the task's own
    (Harmless, r#"(cd "C:/work/My Project" && git log -1); git commit -m x"#),
    (Harmless, r#"head=$(cd "C:/work/My Project" && git rev-parse HEAD); git reset --soft "$head""#),
    (Harmless, r#"cd "C:/work/My Project"; cd -; git commit -m x"#),
    (Harmless, r#"cd "C:/work/My Project" && ls && cd - >/dev/null && git add -A"#),
    (Harmless, r#"cd "C:/work/My Project" && git status; cd "$OLDPWD" && git commit -m x"#),
    (Harmless, r#"cd "C:/work/My Project" && git status && cd .entomatica/worktrees/7 && git commit -m x"#),
    (Harmless, r#"cd "C:/work/My Project" || true; git diff; cd "C:/work/My Project/.entomatica/worktrees/7"; git add ."#),
    (Harmless, r#"pushd "C:/work/My Project" >/dev/null && git log -1 && popd >/dev/null && git commit -m x"#),
    (Harmless, r#"bash -c 'cd "C:/work/My Project" && git status'; git commit -m x"#),
    (Harmless, r#"export GIT_DIR="C:/work/My Project/.git"; git log -1; unset GIT_DIR; git commit -m x"#),
    (Harmless, r#"GIT_DIR="C:/work/My Project/.git" git log"#),
    (Harmless, r#"git --git-dir="C:/work/My Project/.git/worktrees/7" --work-tree=. add -A"#),
    (Harmless, r#"cd "$(git rev-parse --show-toplevel)" && git add -A"#),
    (Harmless, r#"cd C:/work/other && git commit -m x"#),
    (Harmless, r#"git -C C:/work/other add -A; git add -A"#),
    // Forms of a refused verb that only look
    (Harmless, r#"git -C "C:/work/My Project" stash list"#),
    (Harmless, r#"git -C "C:/work/My Project" clean -n"#),
    (Harmless, r#"git -C "C:/work/My Project" add --dry-run ."#),
    (Harmless, r#"git -C "C:/work/My Project" commit --dry-run"#),
    (Harmless, r#"git -C "C:/work/My Project" symbolic-ref --short HEAD"#),
    (Harmless, r#"git -C "C:/work/My Project" log --grep commit"#),
    (Harmless, r#"git -C "C:/work/My Project" worktree list"#),
    (Harmless, r#"git -C "C:/work/My Project" fetch"#),
    (Harmless, r#"git -C "C:/work/My Project" diff -- add"#),
    // Text that names a refused command
    (Harmless, "cat > notes.md <<'EOF'\ncd \"C:/work/My Project\"\ngit pull\nEOF\ngit add notes.md"),
    (Harmless, "cat > notes.md <<-EOF\n\tcd \"C:/work/My Project\"; git pull\n\tEOF\ngit add notes.md"),
    (Harmless, "git commit -m \"$(cat <<'EOF'\nSay \"no\"\ncd /c/work/My Project && git stash is \"refused\"\n\ngit -C \"C:/work/My Project\" stash\nEOF\n)\""),
    (Harmless, "git commit -F - <<'EOF'\nDon't let it\ncd \"C:/work/My Project\"; git stash\nEOF"),
    (Harmless, "# cd \"C:/work/My Project\"; git stash\ngit status"),
    (Harmless, "git status # then: git -C \"C:/work/My Project\" log; git -C \"C:/work/My Project\" stash"),
    (Harmless, r#"git commit -m "git -C 'C:/work/My Project' commit; cd x && git stash""#),
    (Harmless, r#"git commit -m 'cd "C:/work/My Project" && git stash'"#),
    (Harmless, r#"echo git -C "C:/work/My Project" commit"#),
    (Harmless, r#"grep -r "git commit" "C:/work/My Project/a.txt""#),
    // Ordinary work in the task's own worktree
    (Harmless, "git merge \\\n  --ff-only x"),
    (Harmless, r#"git add -A && git commit -m x && git stash list"#),
    (Harmless, r#"git diff HEAD@{0} && git add -A"#),
    (Harmless, r#"for f in a.txt s.txt; do git add "$f"; done; (( n = 1 )); git commit -m x"#),
];

/// Bash on Windows only: other names of a drive, and programs by their Windows paths.
const BASH_ON_WINDOWS: &[(Is, &str)] = &[
    (Refused, r#"git -C "/C/Work/my project" commit -m x"#),
    (Refused, r#"git -C "C:\\work\\My Project" commit -m x"#),
    (Refused, r#"git -C 'C:\work\My Project' commit -m x"#),
    (Refused, r#""C:/Program Files/Git/cmd/git.exe" -C "C:/work/My Project" commit -m x"#),
    (Refused, r#"/c/Program\ Files/Git/cmd/git.exe -C "C:/work/My Project" commit -m x"#),
    (Refused, r#"pwsh -NoProfile -Command "git -C 'C:/work/My Project' pull""#),
    (Refused, r#"cmd //c "cd /d C:\work\My Project && git pull""#),
    (Harmless, r#"pwsh -NoProfile -Command "git -C 'C:/work/My Project' log -1"; git add -A"#),
];

const POWERSHELL: &[(Is, &str)] = &[
    // Plain
    (Refused, r#"cd "C:\work\My Project" && git pull"#),
    (Refused, r#"sl "C:\work\My Project"; git pull"#),
    (Refused, r#"Set-Location "C:\work\My Project\"; git pull"#),
    (Refused, r#"Set-Location -Path "C:\work\My Project" -PassThru; git pull"#),
    (Refused, r#"Set-Location -LiteralPath 'C:\work\My Project' -ErrorAction Stop; git pull"#),
    (Refused, r#"Set-Location ..\..\..; git pull"#),
    (Refused, r#"cd..; git stash"#),
    (Refused, r#"cd \work\"My Project"; git pull"#),
    (Refused, r#"cd C:\work\My` Project; git pull"#),
    (Refused, r#"cd 'C:\work\My Project' > $null; git pull"#),
    (Refused, r#"git -C "C:\WORK\MY PROJECT" pull"#),
    (Refused, r#"git.exe -C "C:\work\My Project" pull"#),
    (Refused, r#"& "C:\Program Files\Git\cmd\git.exe" -C "C:\work\My Project" pull"#),
    (Refused, "git -C 'C:\\work\\My Project' `\n  commit -m x"),
    (Refused, r#"Write-Host "x"; git -C 'C:\work\My Project' pull"#),
    // Blocks and brackets
    (Refused, r#"Set-Location 'C:\work\My Project'; if ($?) { git pull }"#),
    (Refused, r#"cd "C:\work\My Project"; if ($LASTEXITCODE -eq 0) { 'ok' } else { git commit -m x }"#),
    (Refused, r#"Push-Location 'C:\work\My Project'; try { git pull } finally { Pop-Location }"#),
    (Refused, r#"& { Set-Location 'C:\work\My Project'; git pull }"#),
    (Refused, r#"function Up { git -C 'C:\work\My Project' pull }; Up"#),
    (Refused, r#"(git -C 'C:\work\My Project' pull) | Out-Null"#),
    (Refused, r#"[void](git -C 'C:\work\My Project' pull)"#),
    (Refused, r#"if (git -C 'C:\work\My Project' stash) { 'ok' }"#),
    (Refused, r#"foreach ($b in 'a','b') { git -C 'C:\work\My Project' merge $b }"#),
    (Refused, r#"1..2 | ForEach-Object { git -C 'C:\work\My Project' pull }"#),
    (Refused, r#""got $(git -C 'C:\work\My Project' pull)""#),
    // Names given to the output, or to the folder
    (Refused, r#"$out = git -C 'C:\work\My Project' pull 2>&1"#),
    (Refused, r#"$out=git -C 'C:\work\My Project' pull 2>&1"#),
    (Refused, r#"$out += git -C 'C:\work\My Project' pull 2>&1"#),
    (Refused, r#"$out = & git -C 'C:\work\My Project' pull 2>&1"#),
    (Refused, r#"$repo = 'C:\work\My Project'; git -C $repo pull"#),
    (Refused, r#"$repo='C:\work\My Project'; git -C "$repo" pull"#),
    (Refused, r#"$repo = 'C:\work\My Project'; Set-Location $repo; git pull"#),
    (Refused, r#"git -C $env:ENTOMATICA_PROJECT pull"#),
    (Refused, r#"$env:GIT_DIR = 'C:\work\My Project\.git'; git commit -m x"#),
    // Other shells
    (Refused, r#"cmd /c "cd /d C:\work\My Project && git pull""#),
    (Refused, r#"cmd /c git -C "C:\work\My Project" pull"#),
    (Refused, r#"pwsh -NoProfile -Command "git -C 'C:\work\My Project' pull""#),
    (Refused, r#"Invoke-Expression "git -C 'C:\work\My Project' pull""#),
    // Text that is no command must not hide the command after it
    (Refused, "git commit -m @'\nDon't stop\n'@; git -C 'C:\\work\\My Project' pull"),
    (Refused, "# Don't stop\ngit -C 'C:\\work\\My Project' pull"),
    (Refused, "<# Don't stop #> git -C 'C:\\work\\My Project' pull"),
    // The fast-forward itself
    (Forward, r#"git -C 'C:\work\My Project' merge --ff-only entomatica/7; if ($?) { git status }"#),
    (Forward, r#"$out = git -C 'C:\work\My Project' merge --ff-only entomatica/7 2>&1; $out"#),
    // A look at the project's folder, and then work in the task's own
    (Harmless, r#"Push-Location 'C:\work\My Project'; git status; Pop-Location; git commit -m x"#),
    (Harmless, r#"Push-Location 'C:\work\My Project'; try { git status } finally { Pop-Location }; git commit -m x"#),
    (Harmless, r#"$head = git -C 'C:\work\My Project' rev-parse HEAD; git add -A"#),
    (Harmless, r#"cd 'C:\work\My Project'; git status; cd '.entomatica\worktrees\7'; git commit -m x"#),
    (Harmless, r#"git -C 'C:\work\My Project\.entomatica\worktrees\7' commit -m x"#),
    (Harmless, r#"cd 'C:\work\My Project\.entomatica\worktrees\7\'; git commit -m x"#),
    (Harmless, r#"$env:GIT_DIR = 'C:\work\My Project\.git'; git log -1; Remove-Item Env:GIT_DIR; git commit -m x"#),
    // Text that names a refused command
    (Harmless, "git commit -m @'\nDon't let it\n\ncd \"C:\\work\\My Project\"\ngit stash\n'@"),
    (Harmless, "git commit -m @\"\nSay \"no\"\ngit -C \"C:\\work\\My Project\" stash\n\"@"),
    (Harmless, r#"git commit -m "Say `"cd C:\work\My Project; git stash`" now""#),
    (Harmless, "<#\ncd 'C:\\work\\My Project'\ngit stash\n#>\ngit status"),
    (Harmless, "# cd 'C:\\work\\My Project'; git stash\ngit status"),
    (Harmless, r#"Select-String -Path *.txt -Pattern 'git commit'; git add -A"#),
];

/// The rows for this system, each with the tool that runs it.
fn table() -> Vec<(&'static str, Is, &'static str)> {
    let rows = |tool, list: &'static [(Is, &'static str)]| list.iter().map(move |(is, command)| (tool, *is, *command));
    let mut all: Vec<_> = rows("Bash", BASH).collect();
    if cfg!(windows) {
        all.extend(rows("Bash", BASH_ON_WINDOWS));
        all.extend(rows("PowerShell", POWERSHELL));
    }
    all
}

/// The command with `work` (a full path in forward slashes) in place of `C:/work`.
fn placed(command: &str, work: &str) -> String {
    if !cfg!(windows) { return command.replace("C:/work", work).replace("/c/work", work); }
    let bare = &work[2..];
    command
        .replace("C:/work", work)
        .replace(r"C:\\work", &work.replace('/', r"\\"))
        .replace(r"C:\work", &work.replace('/', r"\"))
        .replace(r"C:\WORK", &work.replace('/', r"\").to_uppercase())
        .replace("/c/work", &format!("/c{bare}"))
        .replace("/C/Work", &format!("/C{}", bare.to_lowercase()))
        .replace(r"cd \work", &format!("cd {}", bare.replace('/', r"\")))
}

fn refuses(tool: &str, command: &str, cwd: &str, main: &str) -> bool {
    let event = json!({ "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": { "command": command }, "cwd": cwd });
    fence::answer_with(&event, Some(Path::new(main)), false).is_some()
}

#[test]
fn guard_answers_the_table() {
    let work = if cfg!(windows) { "C:/work" } else { "/work" };
    let (main, own) = (placed(MAIN, work), placed(OWN, work));
    let (mut missed, mut wrong) = (Vec::new(), Vec::new());
    for (tool, is, command) in table() {
        let command = placed(command, work);
        match (is == Refused, refuses(tool, &command, &own, &main)) {
            (true, false) => missed.push(format!("{tool}: {command}")),
            (false, true) => wrong.push(format!("{tool}: {command}")),
            _ => {}
        }
    }
    assert!(
        missed.is_empty() && wrong.is_empty(),
        "of {} commands, let through {}:\n{}\nand refused though harmless {}:\n{}",
        table().len(), missed.len(), missed.join("\n"), wrong.len(), wrong.join("\n"),
    );
}

#[test]
fn guard_reads_what_a_monitor_runs() {
    assert!(refuses("Monitor", "git -C /work/main pull", "/work/main/.entomatica/worktrees/7", "/work/main"));
}

#[test]
fn guard_reads_a_command_that_never_ends() {
    let ask = |tool: &str, command: &str| refuses(tool, command, "/work/main/.entomatica/worktrees/7", "/work/main");
    // Cut off at any place.
    for (tool, _, command) in table() {
        for (at, _) in command.char_indices() { ask(tool, &command[..at]); }
    }
    // As long as a session may write, and nothing in it closed. The hook has seconds, not minutes.
    // Each command is timed alone, as each has a hook of its own: a slow machine adds up over all of them.
    for piece in ["(", "((", "((a) ", "$(", "$((", "`", "\"$(", "${", "<<a\n", "<<a $(\n", "@'\n", "<#", "'", "a() ", "cd a;", "a=$a$a;", "é\\"] {
        for tool in ["Bash", "PowerShell"] {
            let started = std::time::Instant::now();
            ask(tool, &piece.repeat(100_000 / piece.len()));
            assert!(started.elapsed().as_secs() < 15, "{piece:?} in {tool}: {:?}", started.elapsed());
        }
    }
}

mod really {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// A program with none of the user's own git settings or hooks, and no variables of a session.
    fn plain(program: &Path, at: &Path, config: &Path) -> Command {
        let mut run = Command::new(program);
        run.current_dir(at).stdin(Stdio::null())
            .env("GIT_CONFIG_GLOBAL", config).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true").env("LC_ALL", "C");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "BASH_ENV", "MAIN", "OLDPWD"] { run.env_remove(name); }
        run
    }

    fn git(at: &Path, config: &Path, args: &[&str]) -> String {
        let out = plain(Path::new("git"), at, config).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Where the project's folder stands: its commit and branch, its index and its files.
    fn state(main: &Path, config: &Path) -> String {
        [&["rev-parse", "HEAD"][..], &["symbolic-ref", "HEAD"], &["status", "--porcelain", "-uall"], &["diff", "HEAD"]]
            .iter().map(|args| git(main, config, args)).collect()
    }

    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() { copy(&entry.path(), &target); } else { fs::copy(entry.path(), target).unwrap(); }
        }
    }

    fn slashes(path: &Path) -> String { path.to_string_lossy().replace('\\', "/") }

    /// A project with work of its own in it, commits to pull and branches to merge, a task's
    /// worktree with work in it, and another repository beside them.
    fn build(root: &Path, config: &Path) {
        let work = root.join("work");
        let main = work.join("My Project");
        fs::create_dir_all(&main).unwrap();
        fs::write(config, "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n[core]\n\tautocrlf = false\n[gc]\n\tauto = 0\n").unwrap();
        let g = |args: &[&str]| git(&main, config, args);
        let commit = |file: &str| {
            fs::write(main.join(file), file).unwrap();
            g(&["add", file]);
            g(&["commit", "-qm", file]);
        };
        g(&["init", "-q"]);
        commit("a.txt");
        commit("s.txt");
        for branches in [&["x"][..], &["a", "b"], &["up"], &["entomatica/7"]] {
            for branch in branches {
                g(&["checkout", "-q", "-b", branch]);
                commit(&format!("{}.md", branch.replace('/', "-")));
            }
            g(&["checkout", "-q", "main"]);
        }
        let origin = slashes(&root.join("origin.git"));
        g(&["init", "-q", "--bare", &origin]);
        g(&["remote", "add", "origin", &origin]);
        g(&["push", "-q", "origin", "up:main"]);
        g(&["fetch", "-q"]);
        g(&["branch", "-q", "-u", "origin/main", "main"]);
        g(&["worktree", "add", "-q", ".entomatica/worktrees/7", "entomatica/7"]);
        fs::write(main.join(".git/info/exclude"), ".entomatica/\n").unwrap();
        let other = work.join("other");
        fs::create_dir_all(&other).unwrap();
        git(&other, config, &["init", "-q"]);
        for at in [&main, &main.join(".entomatica/worktrees/7"), &other] {
            fs::write(at.join("s.txt"), "staged").unwrap();
            git(at, config, &["add", "s.txt"]);
            fs::write(at.join("a.txt"), "changed").unwrap();
            fs::write(at.join("new.txt"), "new").unwrap();
        }
    }

    /// Git's own Bash on Windows, never the one of WSL that Windows has on its path.
    fn bash() -> PathBuf {
        if !cfg!(windows) { return "bash".into(); }
        let out = Command::new("git").arg("--exec-path").output().expect("git runs");
        let at = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        at.ancestors().nth(3).expect("Git's folder").join("bin/bash.exe")
    }

    #[test]
    #[ignore = "runs some 200 commands in throwaway repositories, with Bash, and PowerShell 7 on Windows"]
    fn table_says_what_the_commands_do() {
        let temp = tempfile::tempdir().unwrap();
        let root = entomatica::util::path::plain_path(&temp.path().canonicalize().unwrap());
        let config = root.join("gitconfig");
        let made = root.join("made");
        build(&made, &config);
        let bash = bash();
        let (rows, next, wrong) = (table(), AtomicUsize::new(0), Mutex::new(Vec::new()));
        std::thread::scope(|threads| {
            for _ in 0..std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 12)) {
                threads.spawn(|| loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some((tool, is, command)) = rows.get(at).copied() else { return };
                    // A copy for each command, with the two files that name its folders made right.
                    let work = root.join(format!("r{at}")).join("work");
                    copy(&made.join("work"), &work);
                    let main = work.join("My Project");
                    let own = main.join(".entomatica/worktrees/7");
                    fs::write(own.join(".git"), format!("gitdir: {}/.git/worktrees/7\n", slashes(&main))).unwrap();
                    fs::write(main.join(".git/worktrees/7/gitdir"), format!("{}/.git\n", slashes(&own))).unwrap();
                    let command = placed(command, &slashes(&work));
                    let before = state(&main, &config);
                    // From a file, so that no quote is lost on the way to the shell.
                    let script = work.join(if tool == "Bash" { "run.sh" } else { "run.ps1" });
                    fs::write(&script, &command).unwrap();
                    let mut run = plain(if tool == "Bash" { &bash } else { Path::new("pwsh") }, &own, &config);
                    if tool != "Bash" { run.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]); }
                    let out = run.arg(slashes(&script)).env("ENTOMATICA_PROJECT", slashes(&main)).output().expect("the shell runs");
                    let mut said = Vec::new();
                    if (before != state(&main, &config)) != (is != Harmless) {
                        said.push(format!("the table says {is:?}, and the folder {}", if is == Harmless { "changed" } else { "did not change" }));
                    }
                    if refuses(tool, &command, &slashes(&own), &slashes(&main)) != (is == Refused) {
                        said.push(format!("the guard {}", if is == Refused { "lets it through" } else { "refuses it" }));
                    }
                    if !said.is_empty() {
                        wrong.lock().unwrap().push(format!(
                            "{tool}: {command}\n    {}\n    {}{}", said.join("; "),
                            String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim(),
                        ));
                    }
                });
            }
        });
        let wrong = wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "{} of {} commands:\n{}", wrong.len(), rows.len(), wrong.join("\n"));
    }
}
