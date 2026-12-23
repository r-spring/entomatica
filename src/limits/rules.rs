//! Rules for limits and guards that hold no state and read nothing from disk, so that each can
//! be checked on its own: `tests/guard_limits.rs` includes this file by its path.
//!
//! They follow what `docs/parity/FEATURES.md` describes for F48 (a Fable
//! limit carries on with Opus on the same sign-in), F175 (the family chain below a limited
//! model, and refusing a limited sign-in), F80 (Quiet, orange from twenty minutes) and F154
//! (what to do when Finish stops), in r-spring/entomatical `development/entomatica` at 1a7e7f0
//! (GNU GPL version 3, by its LICENSE file). No code is carried over. What differs:
//!
//! - A fallback model is offered and never chosen here: the caller asks, and the user's command
//!   carries the task on (`continue ID --fallback-model`). A model the user named that is not
//!   one of Claude's families is never changed.
//! - Refusing a sign-in at a limit is the user's choice (`ui.limits.strict`). Without it the
//!   board only points the stop out, as before.
//! - What to do after Finish stops is said in words with the commands to type. Nothing is run
//!   again and no permission is raised by itself: the original's "Try fixing it" put the
//!   card in Bypass, which this does not do.

/// From this long without a word a working session is `quiet`, and from this long
/// `quiet_severe`, in seconds.
pub const QUIET: i64 = 10 * 60;
pub const QUIET_SEVERE: i64 = 20 * 60;

/// The flag for a working session that has reported nothing for this many seconds: `quiet`
/// from ten minutes, `quiet_severe` from twenty, or None. It only says so.
pub fn quiet(silent_for: i64) -> Option<&'static str> {
    if silent_for >= QUIET_SEVERE {
        Some("quiet_severe")
    } else if silent_for >= QUIET {
        Some("quiet")
    } else {
        None
    }
}

/// The words for the twenty-minute flag, beside `view::flag`'s for the others.
pub const QUIET_SEVERE_WORDS: &str =
    "Working, and nothing reported for twenty minutes. A long command can be this quiet: look at its terminal";

// ---------------------------------------------------------------------------------------------
// Carrying on with the next Claude family down (F48, F175).

/// Claude's model families, the largest first. A family at its own limit carries on with the
/// next one down that has room.
pub const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
/// A model's own allowance this full is at its limit. Only a full reading counts, never an
/// estimate.
pub const FULL: f64 = 100.0;
/// An allowance this full leaves no room to carry on in.
pub const NEARLY_FULL: f64 = 95.0;
/// How long a reading with no reset time is believed.
pub const BELIEVED: u64 = 5 * 60 * 60;

/// One allowance as it was last read: what it counts (one family, or empty for every model),
/// how full it is, and when it starts again.
#[derive(Clone, Copy, Debug)]
pub struct Allowance<'a> {
    pub of: &'a str,
    pub used: f64,
    pub resets: Option<u64>,
}

/// The model a task can carry on with on the same sign-in.
#[derive(Clone, Debug, PartialEq)]
pub struct Fallback {
    /// The family at its limit.
    pub from: &'static str,
    /// The model to carry on with, as Claude Code takes it: `opus`, `sonnet`, `haiku`.
    pub model: &'static str,
    pub why: String,
}

fn contains(hay: &str, needle: &str) -> bool {
    let (hay, needle) = (hay.as_bytes(), needle.as_bytes());
    needle.is_empty() || hay.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn named(family: &str) -> &'static str {
    match family {
        "fable" => "Fable",
        "opus" => "Opus",
        "sonnet" => "Sonnet",
        _ => "Haiku",
    }
}

/// The model a task on this provider and model can carry on with on the same sign-in, or None.
/// `stop` is what the sign-in's or the task's last stop at a limit said, and `allowances` what
/// the sign-in's program last said, read at `read_at`. A stop that names no family stopped the
/// whole sign-in, so nothing on it has room.
pub fn fallback(provider: &str, model: &str, stop: Option<&str>, allowances: &[Allowance], read_at: u64, now: u64) -> Option<Fallback> {
    if provider != "claude" {
        return None;
    }
    let chosen = FAMILIES.iter().copied().find(|f| contains(model, f));
    let model = model.trim();
    if chosen.is_none() && !model.is_empty() && !model.eq_ignore_ascii_case("default") {
        return None;
    }
    let in_effect = |a: &Allowance| match a.resets {
        Some(resets) => resets > now,
        None => now.saturating_sub(read_at) < BELIEVED,
    };
    let own = |a: &Allowance, family: &str| !a.of.is_empty() && contains(a.of, family);
    let limited = |family: &str| {
        stop.is_some_and(|s| contains(s, family)) || allowances.iter().any(|a| own(a, family) && in_effect(a) && a.used >= FULL)
    };
    // A task on the account's default model is on the family the stop names.
    let from = match chosen {
        Some(family) => family,
        None => FAMILIES.iter().copied().find(|&f| limited(f))?,
    };
    if !limited(from) {
        return None;
    }
    if stop.is_some_and(|s| !FAMILIES.iter().any(|f| contains(s, f))) {
        return None;
    }
    if allowances.iter().any(|a| a.of.is_empty() && in_effect(a) && a.used >= NEARLY_FULL) {
        return None;
    }
    let below = FAMILIES.iter().position(|f| *f == from)? + 1;
    let to = FAMILIES[below..]
        .iter()
        .copied()
        .find(|&f| !limited(f) && !allowances.iter().any(|a| own(a, f) && in_effect(a) && a.used >= NEARLY_FULL))?;
    Some(Fallback {
        from,
        model: to,
        why: format!(
            "{} is at its limit on this sign-in, and {} has room there",
            named(from),
            named(to)
        ),
    })
}

// ---------------------------------------------------------------------------------------------
// Refusing a sign-in at a limit, when the user asked for that (F175).

/// The board preference that refuses to start a task on a sign-in seen at a limit: `on`, `1`,
/// `true`. Without it a stop is only pointed out.
pub const STRICT_PREF: &str = "ui.limits.strict";

/// Whether a preference's value turns a choice on.
pub fn switched_on(pref: Option<&str>) -> bool {
    pref.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Why task `id` is not started, when strict limits are on, the user did not say to start it
/// anyway, and its sign-in was seen at a limit (`stop`: what it said, and when). None otherwise.
pub fn strict_refusal(id: u32, strict: bool, anyway: bool, stop: Option<(&str, u64)>, now: u64) -> Option<String> {
    if !strict || anyway {
        return None;
    }
    let (text, at) = stop?;
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    Some(format!(
        "#{id} was not started: the sign-in it uses was seen at a limit {} min ago: {text}. Strict limits are on ({STRICT_PREF}). \
         Move it with  entomatica continue {id} --next, start it anyway with --anyway, or turn strict limits off with  entomatica pref {STRICT_PREF} --clear",
        now.saturating_sub(at) / 60
    ))
}

// ---------------------------------------------------------------------------------------------
// What a program printed when it did not start (F217).

/// The most of a program's output that is read, from its end.
pub const OUTPUT_READ: usize = 64 << 10;

/// The end of a program's output as plain lines: no terminal escapes, no other control
/// characters, a lone carriage return taken as a new line.
pub fn plain_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(OUTPUT_READ)..]);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // A control sequence ends at its final byte, `@` to `~`.
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // An operating system command ends at a bell or at ESC \.
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' | '\n' => out.push('\n'),
            '\t' => out.push('\t'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// What to do when Finish stops (F154).

/// What the user can do after Finish of task `id` stopped at `stage` (`finish.rs`'s words) with
/// this error, as lines to show under it. Each names a command for the user to type; nothing
/// is run again and no permission is changed.
pub fn finish_next_steps(id: u32, stage: &str, error: &str) -> Vec<String> {
    let again = format!("then run  entomatica finish {id}  again");
    let ask = format!(
        "or ask its session to:  entomatica send {id} --text \"Finish stopped: read  entomatica show {id}, fix it and commit in your folder. Do not push, merge into the project's branch or switch branches.\""
    );
    let mut steps = match stage {
        "committing the work" if contains(error, "secret") => vec![format!(
            "Move the files it names out of the task's folder, or list them in .gitignore there, {again}."
        )],
        "committing the work" => vec![format!("Commit or remove in the task's folder what Finish could not commit, {again}.")],
        "merging the project's branch into the task's" if contains(error, "unrelated") => vec![format!(
            "The local and remote branches have unrelated Git histories. Run  entomatica finish {id}  to finish locally without pushing, or reconcile the branches first."
        )],
        "merging the project's branch into the task's" if contains(error, "conflict") || contains(error, "changed the same places") => vec![
            format!("Resolve the conflicts in the task's folder and commit there, {again},"),
            ask,
        ],
        "merging the project's branch into the task's" => {
            vec![format!("Read git's words above and put right what it names in the task's folder, {again}.")]
        }
        "running the checks" => vec![
            format!("See which check failed with  entomatica show {id}. Fix it in the task's folder, {again},"),
            ask,
        ],
        "pushing" if contains(error, "unrelated") => vec![format!(
            "The local and remote branches have unrelated Git histories. Run  entomatica finish {id}  to finish locally without pushing, or reconcile the branches first."
        )],
        "pushing" => vec![format!(
            "The remote refused the push and the work is on this computer. Read git's words above, then run  entomatica finish {id} --push  again, or finish without --push."
        )],
        "bringing the work into the project" => vec![format!(
            "The project's own folder could not take the work by a fast-forward. Commit or put aside what is loose there yourself (Entomatica does not change it), {again}."
        )],
        "removing the task's folder and branch" => vec![format!(
            "The work has landed. Close any program that has the task's folder open, {again} to finish the cleanup."
        )],
        _ if contains(error, "checked out on branch") || contains(error, "detached HEAD") => vec![format!(
            "Switch the worktree back to entomatica/{id} using the git checkout command above, {again}."
        )],
        _ => vec![format!("Read why above. See the task with  entomatica show {id}, {again}.")],
    };
    steps.push("The whole record:  entomatica errors. Nothing is retried and no permission is changed until you choose.".to_owned());
    steps
}
