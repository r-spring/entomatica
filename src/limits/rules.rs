//! Stateless rules for limits and guards (`tests/guard_limits.rs` includes this file by path).
//!
//! Follows `docs/parity/FEATURES.md` for F48, F175, F80, and F154 in r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). No code is
//! carried over; fallback models, strict refusals, and Finish next steps are advisory and never
//! auto-run or escalate permissions.

pub const QUIET: i64 = 10 * 60;
pub const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
pub const FULL: f64 = 100.0;
pub const NEARLY_FULL: f64 = 95.0;
pub const BELIEVED: u64 = 5 * 60 * 60;
pub const STRICT_PREF: &str = "ui.limits.strict";
pub const OUTPUT_READ: usize = 64 << 10;

pub fn quiet(silent_for: i64) -> Option<&'static str> { (silent_for >= QUIET).then_some("quiet") }

#[derive(Clone, Copy, Debug)]
pub struct Allowance<'a> { pub of: &'a str, pub used: f64, pub resets: Option<u64> }

#[derive(Clone, Debug, PartialEq)]
pub struct Fallback { pub from: &'static str, pub model: &'static str, pub why: String }

fn contains(hay: &str, needle: &str) -> bool {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn named(family: &str) -> &'static str {
    match family { "fable" => "Fable", "opus" => "Opus", "sonnet" => "Sonnet", _ => "Haiku" }
}

/// Next Claude family down with room on the same sign-in, or `None`.
pub fn fallback(provider: &str, model: &str, stop: Option<&str>, allowances: &[Allowance], read_at: u64, now: u64) -> Option<Fallback> {
    if provider != "claude" { return None; }
    let chosen = FAMILIES.iter().copied().find(|f| contains(model, f));
    let model = model.trim();
    if chosen.is_none() && !model.is_empty() && !model.eq_ignore_ascii_case("default") { return None; }
    let active = |a: &Allowance| a.resets.map_or(now.saturating_sub(read_at) < BELIEVED, |r| r > now);
    let own = |a: &Allowance, f: &str| !a.of.is_empty() && contains(a.of, f);
    let limited = |f: &str| stop.is_some_and(|s| contains(s, f)) || allowances.iter().any(|a| own(a, f) && active(a) && a.used >= FULL);
    let from = chosen.or_else(|| FAMILIES.iter().copied().find(|&f| limited(f)))?;
    if !limited(from)
        || stop.is_some_and(|s| !FAMILIES.iter().any(|f| contains(s, f)))
        || allowances.iter().any(|a| a.of.is_empty() && active(a) && a.used >= NEARLY_FULL)
    { return None; }
    let below = FAMILIES.iter().position(|&f| f == from)? + 1;
    let to = FAMILIES[below..].iter().copied()
        .find(|&f| !limited(f) && !allowances.iter().any(|a| own(a, f) && active(a) && a.used >= NEARLY_FULL))?;
    Some(Fallback { from, model: to, why: format!("{} is at its limit on this sign-in, and {} has room there", named(from), named(to)) })
}

pub fn switched_on(pref: Option<&str>) -> bool {
    pref.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub fn strict_refusal(id: u32, strict: bool, anyway: bool, stop: Option<(&str, u64)>, now: u64) -> Option<String> {
    if !strict || anyway { return None; }
    let (text, at) = stop?;
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    Some(format!(
        "#{id} was not started: the sign-in it uses was seen at a limit {} min ago: {clean}. Strict limits are on ({STRICT_PREF}). \
         Move it with  entomatica continue {id} --next, start it anyway with --anyway, or turn strict limits off with  entomatica pref {STRICT_PREF} --clear",
        now.saturating_sub(at) / 60
    ))
}

/// Tail of a program's output stripped of ANSI CSI/OSC escapes and control chars.
pub fn plain_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(OUTPUT_READ)..]);
    let (mut out, mut chars) = (String::with_capacity(text.len()), text.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => { let _ = chars.find(|n| ('@'..='~').contains(n)); }
                Some(']') => while let Some(n) = chars.next() {
                    if n == '\u{7}' { break; }
                    if n == '\u{1b}' { if chars.peek() == Some(&'\\') { chars.next(); } break; }
                },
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

const UNRELATED_MSG: &str = "The local and remote branches have unrelated Git histories. Run  entomatica finish {id}  to finish locally without pushing, or reconcile the branches first.";
const FINISH_STEPS: &[(Option<&str>, &[&str], &str, bool)] = &[
    (Some("committing the work"), &["secret"], "Move the files it names out of the task's folder, or list them in .gitignore there, {again}.", false),
    (Some("committing the work"), &[], "Commit or remove in the task's folder what Finish could not commit, {again}.", false),
    (Some("merging the project's branch into the task's"), &["unrelated"], UNRELATED_MSG, false),
    (Some("merging the project's branch into the task's"), &["conflict", "changed the same places"], "Resolve the conflicts in the task's folder and commit there, {again},", true),
    (Some("merging the project's branch into the task's"), &[], "Read git's words above and put right what it names in the task's folder, {again}.", false),
    (Some("running the checks"), &[], "See which check failed with  entomatica show {id}. Fix it in the task's folder, {again},", true),
    (Some("pushing"), &["unrelated"], UNRELATED_MSG, false),
    (Some("pushing"), &[], "The remote refused the push and the work is on this computer. Read git's words above, then run  entomatica finish {id} --push  again, or finish without --push.", false),
    (Some("bringing the work into the project"), &[], "The project's own folder could not take the work by a fast-forward. Commit or put aside what is loose there yourself (Entomatica does not change it), {again}.", false),
    (Some("removing the task's folder and branch"), &["saved after finish"], "The files it names are not in the project yet. Look at them in the task's folder, {again} to bring them in too, or delete them there first.", false),
    (Some("removing the task's folder and branch"), &[], "The work has landed. Close any program that has the task's folder open, {again} to finish the cleanup.", false),
    (None, &["has no branch"], "This task has no branch left to merge. Mark it done with  entomatica done {id}  instead.", false),
    (None, &["checked out on branch", "detached HEAD"], "Commit what is loose in the task's folder, on the branch it is on. If it is on no branch, keep its commits with  git switch -c NAME  there. Do that, {again}.", false),
    (None, &[], "Read why above. See the task with  entomatica show {id}, {again}.", false),
];

/// Advisory next steps after Finish stops on task `id` at `stage` with `error` (F154).
pub fn finish_next_steps(id: u32, stage: &str, error: &str) -> Vec<String> {
    let (id_s, again) = (id.to_string(), format!("then run  entomatica finish {id}  again"));
    let (_, _, tmpl, with_ask) = FINISH_STEPS.iter()
        .find(|&&(st, needles, _, _)| st.is_none_or(|s| s == stage) && (needles.is_empty() || needles.iter().any(|n| contains(error, n))))
        .expect("fallback rule present");
    let mut steps = vec![tmpl.replace("{id}", &id_s).replace("{again}", &again)];
    if *with_ask {
        steps.push(format!(
            "or ask its session to:  entomatica send {id} --text \"Finish stopped: read  entomatica show {id}, fix it and commit in your folder. Do not push, merge into the project's branch or switch branches.\""
        ));
    }
    steps.push("The whole record:  entomatica errors. Nothing is retried and no permission is changed until you choose.".to_owned());
    steps
}
