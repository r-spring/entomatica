//! Plan files (F72), plan-first mode (F78), where a plan written in a worktree goes (F98), the
//! archive of finished plans (F99) and steps that may open tasks of their own (F119).
//!
//! A plan is one JSON file under `.entomatica/plans/shared/` or `.entomatica/plans/private/` of the
//! main checkout. Version 1 has text `vars`; version 2 has typed `inputs`, an explicit `reusable`
//! flag and worker `permission`, and names the files its steps read (`source`, `reads`). Running a
//! plan takes three explicit calls, and nothing is ever started here:
//!
//! 1. [`preview`] validates the plan, fills every `{{var}}`, resolves each step's check commands,
//!    hashes the input files and renders it all with an approval digest. [`preview_with`] does so for
//!    what the person chose for this run ([`Setup`]): agent, account, model, effort and permission,
//!    for every step or for one, and the order of the steps and what each waits for.
//! 2. [`approve`] is called only on the user's say-so. It copies the approved bytes of every v2
//!    input file (tracked or not) into `.entomatica/plans/snapshots/<digest>/inputs/` and pins the
//!    check definitions and the setup in `approval.json`.
//! 3. [`run_plan`] re-reads the plan and the snapshot, refuses anything that changed after approval
//!    and returns launch specs. The caller launches them, visibly, in the order [`crate::dag`] gives.
//!
//! SHA-256 is never implemented here: every function that hashes takes a [`HashFn`], which the
//! engine passes as `crate::vault::sha256_hex`.
//!
//! Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
//! r-spring/entomatical, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
//! its LICENSE file): src/plan.ts (validatePlanFile, items, itemName, the
//! {{var}} placeholders, stepPrompt, planPreview, findPlanFiles, archivePlanFile),
//! src/plan-contract.ts (safePath, input retention and manifestProblem),
//! src/plan-helper.ts (planSlug and the plan-first prompt) and
//! hook/plan-folder.js (a plan written in a worktree goes to the main
//! checkout). Changed: written in Rust over serde_json; plans live in `.entomatica/plans/` instead
//! of `workflows/`; accounts and models are left to the engine that knows them; judge, scribe,
//! contracts and governance are not carried over; steps gained named resource locks and
//! `may_open` with bounded `delegation` limits; approval became an on-disk snapshot keyed by a
//! digest; archiving never commits and never overwrites.
use crate::dag;
use crate::provider::{PERMISSIONS, PROVIDERS};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Hashes bytes to lowercase hex SHA-256. The engine passes `crate::vault::sha256_hex`.
pub type HashFn = fn(&[u8]) -> String;
/// Run-time values for a plan's variables (v1) or inputs (v2).
pub type Values = BTreeMap<String, InputValue>;
/// Check definitions by name, from `.entomatica/checks.json`.
pub type Checks = BTreeMap<String, Check>;

pub const MAX_STEPS: usize = 40;
pub const MAX_CARDS: usize = 100;
pub const MAX_EACH: usize = 20;
pub const VAR_CAP: usize = 2000;
pub const MAX_PLAN_BYTES: u64 = 1 << 20;
pub const MAX_INPUT_BYTES: u64 = 50 << 20;
pub const MOST_RUNNING_STEPS: u32 = 32;
pub const DEFAULT_RUNNING_STEPS: u32 = 4;
pub const MOST_CAPACITY: u32 = 64;
/// Hard ceilings on a `may_open` step's delegation. Depth matches the board's own (`MOST_DEPTH`).
pub const MOST_OPEN: u32 = 32;
pub const MOST_TOTAL: u32 = 1000;
pub const MOST_DEPTH: u32 = 8;
pub const MOST_RUNNING: u32 = 32;
/// What a `may_open` step gets when it names no limits: the board's own defaults.
pub const DEFAULT_DELEGATION: Delegation = Delegation { open: 4, total: 100, depth: 4, running: 4 };
pub const DEFAULT_REPLY: &str = "the commit id, what changed, and anything left undone";

const TOP: &[&str] = &[
    "v", "name", "about", "review", "provider", "account", "model", "effort", "permission", "vars",
    "inputs", "reusable", "resources", "max_running", "steps",
];
const STEP: &[&str] = &[
    "id", "title", "goal", "source", "files", "avoid", "checks", "reply", "after", "each", "as",
    "provider", "account", "model", "effort", "permission", "resources", "reads", "may_open",
    "delegation",
];
const LIMITS: &[&str] = &["open", "total", "depth", "running"];
const SUBDIRS: [&str; 2] = ["shared", "private"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Review {
    Checks,
    Model,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InputValue {
    Text(String),
    List(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    Text,
    List,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    #[serde(rename = "type")]
    pub kind: InputKind,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<InputValue>,
}

/// One check: the command the board runs, and what it is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
}

/// The limits on the tasks a `may_open` step may open, in the shape of the board's delegation
/// grant (`board::delegation::Limits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegation {
    pub open: u32,
    pub total: u32,
    pub depth: u32,
    pub running: u32,
}

fn no(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub id: String,
    pub title: String,
    pub goal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub each: Option<String>,
    #[serde(rename = "as", skip_serializing_if = "Option::is_none")]
    pub as_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(skip_serializing_if = "no")]
    pub may_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation: Option<Delegation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub v: u8,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    pub review: Review,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Input>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reusable: Option<bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub resources: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_running: Option<u32>,
    pub steps: Vec<Step>,
}

impl Plan {
    /// How many steps may run at once.
    pub fn running(&self) -> u32 {
        self.max_running.unwrap_or(DEFAULT_RUNNING_STEPS)
    }

    /// Every resource a step names, with its capacity. One the plan does not declare is exclusive.
    pub fn capacities(&self) -> BTreeMap<String, u32> {
        let mut out = self.resources.clone();
        for s in &self.steps {
            for r in &s.resources {
                out.entry(r.clone()).or_insert(1);
            }
        }
        out
    }

    /// The files whose bytes approval snapshots (v2 only), sorted and unique.
    pub fn input_files(&self) -> Vec<&str> {
        if self.v != 2 {
            return Vec::new();
        }
        let mut out: Vec<&str> = self
            .steps
            .iter()
            .flat_map(|s| s.source.iter().chain(&s.reads))
            .map(String::as_str)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

// ----- what the person chose for one run -----

/// How a task starts: its agent, and the account, model, effort and permission it runs with. One
/// left out comes from the next place that has it ([`Setup`]). An empty one is a choice too: the
/// agent's own default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

/// What the person chose for one run of a plan, over what its file says. The plan file is never
/// changed. It is part of what approval binds, so the run is the one that was previewed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Setup {
    /// Values for the plan's variables or inputs.
    #[serde(skip_serializing_if = "Values::is_empty")]
    pub values: Values,
    /// For every step. A setting the plan gives one step wins over these.
    pub defaults: Settings,
    /// For one step, by its id. These win over everything.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub steps: BTreeMap<String, Settings>,
    /// The order of the steps: every id once, or none to keep the plan's.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    /// What a step waits for, by its id, in place of the plan's `after`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub after: BTreeMap<String, Vec<String>>,
}

impl Setup {
    /// Without its values, which are pinned on their own. None when nothing else is chosen.
    fn choices(&self) -> Option<Setup> {
        let mut out = Setup { values: Values::new(), ..self.clone() };
        out.steps.retain(|_, s| *s != Settings::default());
        (out != Setup::default()).then_some(out)
    }
}

/// Checks a setup against the plan and puts the plan's steps in its order, each waiting for what
/// the setup says. Every problem is reported, one line each.
fn arrange(plan: &mut Plan, setup: &Setup) -> Result<(), Vec<String>> {
    let mut e = Errs::default();
    let places = std::iter::once(("For every step".to_owned(), &setup.defaults))
        .chain(setup.steps.iter().map(|(id, s)| (format!("Step \"{id}\""), s)));
    for (at, s) in places {
        for (name, value) in [
            ("agent", &s.provider),
            ("account", &s.account),
            ("model", &s.model),
            ("effort", &s.effort),
            ("permission", &s.permission),
        ] {
            let Some(v) = value.as_deref().filter(|v| !v.is_empty()) else { continue };
            if v.chars().count() > 200 || control(v, true) {
                e.push(format!("{at}: the {name} must be one line of up to 200 characters."));
            } else if name == "agent" && !PROVIDERS.contains(&v) {
                e.push(format!("{at}: unknown agent \"{v}\". Use one of: {}.", PROVIDERS.join(", ")));
            } else if name == "permission" && !PERMISSIONS.contains(&v) {
                e.push(format!("{at}: unknown permission \"{v}\". Use one of: {}.", PERMISSIONS.join(", ")));
            }
        }
    }
    for id in setup.steps.keys().chain(setup.after.keys()) {
        if !plan.steps.iter().any(|s| s.id == *id) {
            e.push(format!("The plan has no step \"{id}\"."));
        }
    }
    let place = |id: &str| setup.order.iter().position(|x| x == id);
    if !setup.order.is_empty() {
        if setup.order.len() == plan.steps.len() && plan.steps.iter().all(|s| place(&s.id).is_some()) {
            plan.steps.sort_by_key(|s| place(&s.id));
        } else {
            e.push("The order must name every step of the plan once.");
        }
    }
    for s in &mut plan.steps {
        if let Some(after) = setup.after.get(&s.id) {
            s.after.clone_from(after);
        }
    }
    if e.0.is_empty() && !(setup.order.is_empty() && setup.after.is_empty()) {
        let tasks: Vec<dag::Task> = plan
            .steps
            .iter()
            .map(|s| dag::Task { id: s.id.clone(), after: s.after.clone(), needs: Vec::new() })
            .collect();
        match dag::Dag::new(&tasks, &BTreeMap::new()) {
            // A step always comes after the ones it waits for.
            Ok(d) => {
                let order: Vec<String> = d.order().into_iter().map(str::to_owned).collect();
                plan.steps.sort_by_key(|s| order.iter().position(|x| *x == s.id));
            }
            Err(err) => e.push(err.to_string()),
        }
    }
    if e.0.is_empty() {
        Ok(())
    } else {
        Err(e.0)
    }
}

/// The settings one step's tasks start with. For each, the first of these that has one: what the
/// person chose for the step, what the plan gives the step, what the person chose for every step,
/// what the plan gives every step. An account, a model and an effort belong to one agent, so those
/// meant for another agent than the step's are passed over.
fn settle(plan: &Plan, step: &Step, setup: Option<&Setup>) -> Settings {
    let none = Settings::default();
    let chosen = setup.and_then(|s| s.steps.get(&step.id)).unwrap_or(&none);
    let general = setup.map_or(&none, |s| &s.defaults);
    let agent = |s: &Settings| s.provider.clone().filter(|p| !p.is_empty());
    let provider = agent(chosen)
        .or_else(|| step.provider.clone())
        .or_else(|| agent(general))
        .or_else(|| plan.provider.clone());
    let places = [
        (provider.clone(), chosen.clone()),
        (
            step.provider.clone().or_else(|| plan.provider.clone()).or_else(|| agent(general)),
            Settings {
                provider: None,
                account: step.account.clone(),
                model: step.model.clone(),
                effort: step.effort.clone(),
                permission: step.permission.clone(),
            },
        ),
        (agent(general).or_else(|| plan.provider.clone()), general.clone()),
        (
            plan.provider.clone().or_else(|| agent(general)),
            Settings {
                provider: None,
                account: plan.account.clone(),
                model: plan.model.clone(),
                effort: plan.effort.clone(),
                permission: plan.permission.clone(),
            },
        ),
    ];
    let first = |of: fn(&Settings) -> &Option<String>| places.iter().find_map(|(_, s)| of(s).clone()).filter(|v| !v.is_empty());
    let its_own = |of: fn(&Settings) -> &Option<String>| {
        places
            .iter()
            .filter(|(owner, _)| owner.is_none() || *owner == provider)
            .find_map(|(_, s)| of(s).clone())
            .filter(|v| !v.is_empty())
    };
    Settings {
        account: its_own(|s| &s.account),
        model: its_own(|s| &s.model),
        effort: its_own(|s| &s.effort),
        permission: first(|s| &s.permission),
        provider,
    }
}

// ----- small checks -----

fn control(s: &str, one_line: bool) -> bool {
    s.chars().any(|c| {
        matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}')
            || (one_line && (c == '\r' || c == '\n'))
    })
}

fn is_id(s: &str, most: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= most
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn is_var(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn blocked_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
        || name.eq_ignore_ascii_case(".entomatica")
        || name.eq_ignore_ascii_case(".entomatical")
}

/// True for a safe repository-relative path: forward slashes, no `.`/`..`, no drive, no globs,
/// nothing inside `.git`, `.entomatica` or `.entomatical`, no name Windows would alias.
pub fn safe_rel(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 300
        && !s.starts_with('/')
        && !s.chars().any(|c| {
            c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '[' | ']' | '{' | '}' | '"' | '<' | '>' | '|')
        })
        && s.split('/').all(|p| {
            let low = p.to_ascii_lowercase();
            let stem = low.split('.').next().unwrap_or("");
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p.ends_with('.')
                && !p.ends_with(' ')
                && !blocked_dir(p)
                && !RESERVED.contains(&stem)
        })
}

/// A plan's name as a file name: lowercase letters, digits and `-`, at most 40.
pub fn plan_slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(40));
    for c in name.chars() {
        if out.len() >= 40 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("plan");
    } else if RESERVED.contains(&out.as_str()) {
        out.push_str("-plan");
    }
    out
}

/// Each `{{ name }}` in `text`, replaced by what `put` writes; when `put` returns false the
/// placeholder is kept as it was.
fn fill(text: &str, mut put: impl FnMut(&str, &mut String) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let inner = &rest[open + 2..];
        match inner.find("}}") {
            Some(close) if is_var(inner[..close].trim()) => {
                out.push_str(&rest[..open]);
                if !put(inner[..close].trim(), &mut out) {
                    out.push_str(&rest[open..open + close + 4]);
                }
                rest = &inner[close + 2..];
            }
            _ => {
                out.push_str(&rest[..open + 2]);
                rest = inner;
            }
        }
    }
    out.push_str(rest);
    out
}

fn placeholders(text: &str, names: &mut Vec<String>) {
    fill(text, |n, _| {
        if !names.iter().any(|x| x == n) {
            names.push(n.to_owned());
        }
        false
    });
}

/// How an `each` text is split: on `;` and new lines when it has any, else on spaces and commas.
pub fn items(text: &str) -> Vec<&str> {
    let parts: Vec<&str> = if text.contains([';', '\n']) {
        text.split([';', '\r', '\n']).collect()
    } else {
        text.split(|c: char| c.is_whitespace() || c == ',').collect()
    };
    parts.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// The name an `each` step's item goes by: its `as`, else the list's name without a final `s`.
pub fn item_name<'a>(each: &'a str, as_name: Option<&'a str>) -> &'a str {
    match as_name {
        Some(a) => a,
        None if each.len() > 1 && each.ends_with('s') => &each[..each.len() - 1],
        None => "item",
    }
}

// ----- validation -----

#[derive(Default)]
struct Errs(Vec<String>);

impl Errs {
    fn push(&mut self, s: impl Into<String>) {
        self.0.push(s.into());
    }

    fn unknown(&mut self, o: &Map<String, Value>, allowed: &[&str], at: &str) {
        for k in o.keys() {
            if !allowed.contains(&k.as_str()) {
                self.push(format!("Unknown field \"{k}\" {at}. Allowed: {}.", allowed.join(", ")));
            }
        }
    }

    fn req_text(&mut self, v: Option<&Value>, at: &str, cap: usize, one_line: bool) -> Option<String> {
        let Some(v) = v else {
            self.push(format!("{at} is missing."));
            return None;
        };
        self.check_text(v, at, cap, true, one_line)
    }

    fn opt_text(&mut self, v: Option<&Value>, at: &str, cap: usize, non_empty: bool, one_line: bool) -> Option<String> {
        self.check_text(v?, at, cap, non_empty, one_line)
    }

    fn check_text(&mut self, v: &Value, at: &str, cap: usize, non_empty: bool, one_line: bool) -> Option<String> {
        match v.as_str() {
            Some(s) if !non_empty || !s.trim().is_empty() => {
                if s.chars().count() > cap {
                    self.push(format!("{at} is longer than {cap} characters."));
                } else if control(s, one_line) {
                    self.push(format!("{at} must be {}plain text.", if one_line { "one line of " } else { "" }));
                } else {
                    return Some(s.to_owned());
                }
                None
            }
            _ => {
                self.push(format!("{at} must be text{}.", if non_empty { " and not empty" } else { "" }));
                None
            }
        }
    }

    fn list(&mut self, v: Option<&Value>, at: &str) -> Vec<String> {
        let Some(v) = v else { return Vec::new() };
        let ok = v.as_array().filter(|a| {
            a.len() <= 20
                && a.iter().all(|x| {
                    x.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 200 && !control(s, true))
                })
        });
        match ok {
            Some(a) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            None => {
                self.push(format!("{at} must be a list of up to 20 names or paths, each one line."));
                Vec::new()
            }
        }
    }

    fn number(&mut self, v: Option<&Value>, at: &str, low: u32, high: u32) -> Option<u32> {
        let v = v?;
        match v.as_u64() {
            Some(n) if n >= u64::from(low) && n <= u64::from(high) => Some(n as u32),
            _ => {
                self.push(format!("{at} must be a whole number from {low} to {high}."));
                None
            }
        }
    }

    fn flag(&mut self, v: Option<&Value>, at: &str) -> Option<bool> {
        let v = v?;
        let b = v.as_bool();
        if b.is_none() {
            self.push(format!("{at} must be true or false."));
        }
        b
    }
}

fn value_ok(kind: InputKind, v: &InputValue) -> bool {
    let text = |s: &str| s.chars().count() <= VAR_CAP && !control(s, false);
    match (kind, v) {
        (InputKind::Text, InputValue::Text(s)) => text(s),
        (InputKind::List, InputValue::List(l)) => {
            l.len() <= MAX_EACH && l.iter().all(|s| text(s) && !s.trim().is_empty())
        }
        _ => false,
    }
}

fn input_value(v: &Value) -> Option<InputValue> {
    match v {
        Value::String(s) => Some(InputValue::Text(s.clone())),
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(InputValue::List),
        _ => None,
    }
}

/// Reads a plan file's text. Every problem is reported, one line each.
pub fn parse(text: &str) -> Result<Plan, Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: Value = serde_json::from_str(text)
        .map_err(|e| vec![format!("The plan is not valid JSON ({e}).")])?;
    validate(&raw)
}

/// Checks a plan's JSON against version 1 or 2 of the schema.
pub fn validate(raw: &Value) -> Result<Plan, Vec<String>> {
    let Some(r) = raw.as_object() else {
        return Err(vec![
            "A plan file is one JSON object: { \"v\": 1, \"name\": ..., \"review\": ..., \"steps\": [ ... ] }.".into(),
        ]);
    };
    let mut e = Errs::default();
    e.unknown(r, TOP, "at the top");
    let v: u8 = match r.get("v").and_then(Value::as_u64) {
        Some(1) => 1,
        Some(2) => 2,
        _ => {
            e.push("\"v\" must be 1 or 2.");
            0
        }
    };
    let name = e.req_text(r.get("name"), "\"name\"", 60, true).unwrap_or_default();
    let about = e.opt_text(r.get("about"), "\"about\"", 300, false, true);
    let review = match r.get("review").and_then(Value::as_str) {
        Some("checks") => Review::Checks,
        Some("model") => Review::Model,
        _ => {
            e.push("\"review\" must be \"checks\" (a step is accepted when its checks pass) or \"model\" (a reviewer model also reads its changes).");
            Review::Checks
        }
    };
    let setting = |e: &mut Errs, o: &Map<String, Value>, k: &str, at: &str| {
        e.opt_text(o.get(k), &format!("{at}\"{k}\""), 200, true, true)
    };
    let agent = |e: &mut Errs, o: &Map<String, Value>, at: &str| {
        let given = setting(e, o, "provider", at)?;
        if PROVIDERS.contains(&given.as_str()) {
            return Some(given);
        }
        e.push(format!("{at}\"provider\" must be one of: {}.", PROVIDERS.join(", ")));
        None
    };
    let provider = agent(&mut e, r, "");
    let account = setting(&mut e, r, "account", "");
    let model = setting(&mut e, r, "model", "");
    let effort = setting(&mut e, r, "effort", "");
    let permission = setting(&mut e, r, "permission", "");

    let mut vars = BTreeMap::new();
    if let Some(raw_vars) = r.get("vars") {
        match raw_vars.as_object() {
            _ if v == 2 => e.push("v2 uses typed inputs instead of vars."),
            None => e.push("\"vars\" must be an object of texts, for example { \"features\": \"F14 F23\" }."),
            Some(o) => {
                for (k, x) in o {
                    match x.as_str() {
                        _ if !is_var(k) => e.push(format!("Variable \"{k}\" must be a name of letters, digits and _.")),
                        Some(s) if s.chars().count() <= VAR_CAP && !control(s, false) => {
                            vars.insert(k.clone(), s.to_owned());
                        }
                        _ => e.push(format!("Variable \"{k}\" must be text of up to {VAR_CAP} characters.")),
                    }
                }
            }
        }
    }
    let mut inputs = BTreeMap::new();
    if let Some(raw_inputs) = r.get("inputs") {
        match raw_inputs.as_object() {
            _ if v == 1 => e.push("\"inputs\" requires v: 2."),
            None => e.push("\"inputs\" must be an object of typed input definitions."),
            Some(o) => {
                for (k, d) in o {
                    let def = d.as_object().filter(|d| d.keys().all(|f| ["type", "required", "default"].contains(&f.as_str())));
                    let kind = def.and_then(|d| match d.get("type").and_then(Value::as_str) {
                        Some("text") => Some(InputKind::Text),
                        Some("list") => Some(InputKind::List),
                        _ => None,
                    });
                    let required = def.and_then(|d| d.get("required")).and_then(Value::as_bool);
                    let (true, Some(def), Some(kind), Some(required)) = (is_var(k), def, kind, required) else {
                        e.push(format!("Input \"{k}\" must be {{ \"type\": \"text\" | \"list\", \"required\": true | false, \"default\"?: ... }}."));
                        continue;
                    };
                    let default = match def.get("default") {
                        None => None,
                        Some(x) => match input_value(x).filter(|x| value_ok(kind, x)) {
                            Some(x) => Some(x),
                            None => {
                                e.push(format!("Input \"{k}\" has a default that is not a valid {}.", if kind == InputKind::List { "list of up to 20 nonblank texts" } else { "text" }));
                                None
                            }
                        },
                    };
                    inputs.insert(k.clone(), Input { kind, required, default });
                }
            }
        }
    }
    let reusable = e.flag(r.get("reusable"), "\"reusable\"");
    if v == 1 && r.contains_key("reusable") {
        e.push("\"reusable\" requires v: 2.");
    }
    if v == 2 {
        if reusable.is_none() && !r.contains_key("reusable") {
            e.push("v2 requires an explicit \"reusable\": true or false.");
        }
        if !r.contains_key("permission") {
            e.push("v2 requires an explicit worker \"permission\".");
        }
    }
    let mut resources = BTreeMap::new();
    if let Some(raw_res) = r.get("resources") {
        match raw_res.as_object() {
            None => e.push("\"resources\" must be an object of capacities, for example { \"gpu\": 1, \"build\": 2 }."),
            Some(o) => {
                for (k, x) in o {
                    if !is_id(k, 40) {
                        e.push(format!("Resource \"{k}\" must be lowercase letters, digits and -, up to 40 characters."));
                    } else if let Some(n) = e.number(Some(x), &format!("Resource \"{k}\""), 1, MOST_CAPACITY) {
                        resources.insert(k.clone(), n);
                    }
                }
            }
        }
    }
    let max_running = e.number(r.get("max_running"), "\"max_running\"", 1, MOST_RUNNING_STEPS);

    let raw_steps = match r.get("steps").and_then(Value::as_array) {
        Some(a) if !a.is_empty() && a.len() <= MAX_STEPS => a,
        _ => {
            e.push(format!("\"steps\" must be a list of 1 to {MAX_STEPS} steps."));
            return Err(e.0);
        }
    };
    let known: Vec<&str> = vars.keys().chain(inputs.keys()).map(String::as_str).collect();
    let mut steps: Vec<Step> = Vec::with_capacity(raw_steps.len());
    for (i, s) in raw_steps.iter().enumerate() {
        let Some(s) = s.as_object() else {
            e.push(format!("Step {} must be an object.", i + 1));
            continue;
        };
        let at = match s.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => format!("Step \"{id}\""),
            _ => format!("Step {}", i + 1),
        };
        e.unknown(s, STEP, &format!("in {at}"));
        let id = s.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_id(id, 30) {
            e.push(format!("{at}: \"id\" must be lowercase letters, digits and -, up to 30 characters."));
        } else if steps.iter().any(|x| x.id == id) {
            e.push(format!("{at}: the id is used twice."));
        }
        let title = e.req_text(s.get("title"), &format!("{at} \"title\""), 80, true).unwrap_or_default();
        let goal = e.req_text(s.get("goal"), &format!("{at} \"goal\""), 4000, false).unwrap_or_default();
        let source = e.opt_text(s.get("source"), &format!("{at} \"source\""), 300, true, true);
        let reply = e.opt_text(s.get("reply"), &format!("{at} \"reply\""), 500, false, false);
        let files = e.list(s.get("files"), &format!("{at} \"files\""));
        let avoid = e.list(s.get("avoid"), &format!("{at} \"avoid\""));
        let checks = e.list(s.get("checks"), &format!("{at} \"checks\""));
        let after = e.list(s.get("after"), &format!("{at} \"after\""));
        let reads = e.list(s.get("reads"), &format!("{at} \"reads\""));
        let step_resources = e.list(s.get("resources"), &format!("{at} \"resources\""));
        for res in &step_resources {
            if !is_id(res, 40) {
                e.push(format!("{at}: resource \"{res}\" must be lowercase letters, digits and -, up to 40 characters."));
            }
        }
        let each = e.opt_text(s.get("each"), &format!("{at} \"each\""), 40, true, true);
        let as_name = e.opt_text(s.get("as"), &format!("{at} \"as\""), 40, true, true);
        if let Some(each) = &each {
            if !known.contains(&each.as_str()) {
                e.push(format!("{at}: \"each\" must name one of the plan's {} ({}).", if v == 2 { "inputs" } else { "variables" }, if known.is_empty() { "none".to_owned() } else { known.join(", ") }));
            }
        }
        if let Some(a) = &as_name {
            if each.is_none() {
                e.push(format!("{at}: \"as\" needs \"each\"."));
            } else if !is_var(a) {
                e.push(format!("{at}: \"as\" must be a variable name."));
            }
        }
        if review == Review::Checks && checks.is_empty() {
            e.push(format!("{at} names no checks. With \"review\": \"checks\" a step is accepted only when its checks pass, so every step needs one from .entomatica/checks.json."));
        }
        if v == 1 && !reads.is_empty() {
            e.push(format!("{at}: \"reads\" requires v: 2."));
        }
        if v == 2 {
            for f in source.iter().chain(&reads) {
                if f.contains("{{") || !safe_rel(f) {
                    e.push(format!("{at}: input file \"{f}\" must be a fixed, safe repository-relative path (no placeholders, no .., no globs)."));
                }
            }
        }
        let may_open = e.flag(s.get("may_open"), &format!("{at} \"may_open\"")).unwrap_or(false);
        let delegation = match s.get("delegation") {
            None => may_open.then_some(DEFAULT_DELEGATION),
            Some(_) if !may_open => {
                e.push(format!("{at}: \"delegation\" is only for a step with \"may_open\": true."));
                None
            }
            Some(d) => match d.as_object() {
                None => {
                    e.push(format!("{at} \"delegation\" must be {{ \"open\", \"total\", \"depth\", \"running\" }}."));
                    None
                }
                Some(d) => {
                    e.unknown(d, LIMITS, &format!("in {at} \"delegation\""));
                    let dl = DEFAULT_DELEGATION;
                    let get = |e: &mut Errs, k: &str, high: u32, dflt: u32| {
                        if d.contains_key(k) {
                            e.number(d.get(k), &format!("{at} \"delegation.{k}\""), 1, high)
                        } else {
                            Some(dflt)
                        }
                    };
                    let open = get(&mut e, "open", MOST_OPEN, dl.open);
                    let total = get(&mut e, "total", MOST_TOTAL, dl.total);
                    let depth = get(&mut e, "depth", MOST_DEPTH, dl.depth);
                    let running = get(&mut e, "running", MOST_RUNNING, dl.running);
                    match (open, total, depth, running) {
                        (Some(open), Some(total), Some(depth), Some(running)) => {
                            if open > total || running > open {
                                e.push(format!("{at} \"delegation\" needs running <= open <= total."));
                                None
                            } else {
                                Some(Delegation { open, total, depth, running })
                            }
                        }
                        _ => None,
                    }
                }
            },
        };
        let mut used = Vec::new();
        for t in [&title, &goal].into_iter().chain(source.iter()).chain(reply.iter()).chain(&files).chain(&avoid) {
            placeholders(t, &mut used);
        }
        let iname = each.as_deref().map(|x| item_name(x, as_name.as_deref()));
        for n in used {
            if !known.contains(&n.as_str()) && iname != Some(n.as_str()) && !(each.is_some() && n == "item") {
                e.push(format!("{at}: unknown variable {{{{{n}}}}}."));
            }
        }
        steps.push(Step {
            id: id.to_owned(),
            title,
            goal,
            source,
            files,
            avoid,
            checks,
            reply,
            after,
            each,
            as_name,
            provider: agent(&mut e, s, &format!("{at} ")),
            account: setting(&mut e, s, "account", &format!("{at} ")),
            model: setting(&mut e, s, "model", &format!("{at} ")),
            effort: setting(&mut e, s, "effort", &format!("{at} ")),
            permission: setting(&mut e, s, "permission", &format!("{at} ")),
            resources: step_resources,
            reads,
            may_open,
            delegation,
        });
    }
    if e.0.is_empty() {
        let mut caps = resources.clone();
        for s in &steps {
            for r in &s.resources {
                caps.entry(r.clone()).or_insert(1);
            }
        }
        let tasks: Vec<dag::Task> = steps
            .iter()
            .map(|s| dag::Task { id: s.id.clone(), after: s.after.clone(), needs: s.resources.clone() })
            .collect();
        if let Err(err) = dag::Dag::new(&tasks, &caps) {
            e.push(err.to_string());
        }
    }
    if !e.0.is_empty() {
        return Err(e.0);
    }
    Ok(Plan {
        v,
        name,
        about,
        review,
        provider,
        account,
        model,
        effort,
        permission,
        vars,
        inputs,
        reusable,
        resources,
        max_running,
        steps,
    })
}

/// The plan as the pretty JSON a plan file holds. Parsing it gives the same plan back.
pub fn to_json(plan: &Plan) -> String {
    serde_json::to_string_pretty(plan).expect("a plan is plain data")
}

// ----- expansion -----

/// One card a step makes: one for a plain step, one per item for an `each` step.
#[derive(Clone, Debug)]
struct Card {
    key: String,
    step: usize,
    item: Option<String>,
    title: String,
    goal: String,
    source: Option<String>,
    files: Vec<String>,
    avoid: Vec<String>,
    reply: String,
    after: Vec<String>,
}

fn effective_values(plan: &Plan, given: &Values, e: &mut Errs) -> Values {
    let mut out = Values::new();
    if plan.v == 1 {
        for (k, x) in &plan.vars {
            out.insert(k.clone(), InputValue::Text(x.clone()));
        }
        for (k, x) in given {
            if !plan.vars.contains_key(k) {
                e.push(format!("The plan has no variable \"{k}\"."));
            } else if value_ok(InputKind::Text, x) {
                out.insert(k.clone(), x.clone());
            } else {
                e.push(format!("Variable \"{k}\" must be text of up to {VAR_CAP} characters."));
            }
        }
        return out;
    }
    for k in given.keys() {
        if !plan.inputs.contains_key(k) {
            e.push(format!("The plan has no input \"{k}\"."));
        }
    }
    for (k, def) in &plan.inputs {
        let x = given.get(k).or(def.default.as_ref()).cloned().unwrap_or(match def.kind {
            InputKind::Text => InputValue::Text(String::new()),
            InputKind::List => InputValue::List(Vec::new()),
        });
        // A list typed as text (`--var files="a.rs b.rs"`) is split as an `each` text is.
        let x = match (def.kind, x) {
            (InputKind::List, InputValue::Text(t)) => InputValue::List(items(&t).into_iter().map(str::to_owned).collect()),
            (_, x) => x,
        };
        let empty = match &x {
            InputValue::Text(s) => s.trim().is_empty(),
            InputValue::List(l) => l.is_empty(),
        };
        if !value_ok(def.kind, &x) {
            e.push(format!("Input \"{k}\" must be {}.", if def.kind == InputKind::List { "a list of up to 20 nonblank texts" } else { "text of up to 2000 characters" }));
        } else if def.required && empty {
            e.push(format!("Required input \"{k}\" is empty."));
        } else {
            out.insert(k.clone(), x);
        }
    }
    out
}

fn substitute(text: &str, values: &Values, item: Option<(&str, &str)>, misuse: &mut Option<String>) -> String {
    fill(text, |n, out| {
        if let Some((name, it)) = item {
            if n == name || n == "item" {
                out.push_str(it);
                return true;
            }
        }
        match values.get(n) {
            Some(InputValue::Text(t)) => {
                out.push_str(t);
                true
            }
            Some(InputValue::List(_)) => {
                misuse.get_or_insert_with(|| n.to_owned());
                false
            }
            None => false,
        }
    })
}

fn expand(plan: &Plan, values: &Values) -> Result<Vec<Card>, Vec<String>> {
    let mut e = Errs::default();
    let mut cards: Vec<Card> = Vec::new();
    let mut keys_of: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (si, s) in plan.steps.iter().enumerate() {
        let entries: Vec<Option<&str>> = match s.each.as_deref().map(|x| values.get(x)) {
            None => vec![None],
            Some(Some(InputValue::List(l))) => l.iter().map(|x| Some(x.as_str())).collect(),
            Some(Some(InputValue::Text(t))) => items(t).into_iter().map(Some).collect(),
            Some(None) => Vec::new(),
        };
        if entries.is_empty() {
            e.push(format!("Step \"{}\": its each list is empty.", s.id));
            continue;
        }
        if entries.len() > MAX_EACH {
            e.push(format!("Step \"{}\": its each list has {} items; at most {MAX_EACH}.", s.id, entries.len()));
            continue;
        }
        let iname = s.each.as_deref().map(|x| item_name(x, s.as_name.as_deref()));
        let mut keys = Vec::with_capacity(entries.len());
        for (i, item) in entries.into_iter().enumerate() {
            let pair = item.and_then(|it| iname.map(|n| (n, it)));
            let mut misuse = None;
            let mut sub = |t: &str| substitute(t, values, pair, &mut misuse);
            let title = sub(&s.title).trim().to_owned();
            let goal = sub(&s.goal);
            let source = s.source.as_deref().map(&mut sub);
            let reply = sub(s.reply.as_deref().unwrap_or(DEFAULT_REPLY));
            let files: Vec<String> = s.files.iter().map(|x| sub(x)).collect();
            let avoid: Vec<String> = s.avoid.iter().map(|x| sub(x)).collect();
            if let Some(n) = misuse {
                e.push(format!("Step \"{}\": list input {{{{{n}}}}} can only be used through each.", s.id));
            }
            if title.is_empty() || title.chars().count() > 120 || control(&title, true) {
                e.push(format!("Step \"{}\": the title must be one line of up to 120 characters once its variables are filled in.", s.id));
            }
            if goal.chars().count() > 4000 || control(&goal, false) {
                e.push(format!("Step \"{}\": the goal is longer than 4000 characters once its variables are filled in.", s.id));
            }
            if let Some(src) = &source {
                if !safe_rel(src) {
                    e.push(format!("Step \"{}\": source \"{src}\" must be a safe repository-relative path.", s.id));
                }
            }
            if files.iter().chain(&avoid).any(|x| x.len() > 200 || control(x, true)) {
                e.push(format!("Step \"{}\": files and avoid must stay one line of up to 200 characters once filled in.", s.id));
            }
            let key = if item.is_some() { format!("{}[{}]", s.id, i + 1) } else { s.id.clone() };
            keys.push(key.clone());
            cards.push(Card {
                key,
                step: si,
                item: item.map(str::to_owned),
                title,
                goal,
                source,
                files,
                avoid,
                reply,
                after: Vec::new(),
            });
        }
        keys_of.insert(s.id.as_str(), keys);
    }
    if cards.len() > MAX_CARDS {
        e.push(format!("This plan makes {} cards; a run may have at most {MAX_CARDS}.", cards.len()));
    }
    if !e.0.is_empty() {
        return Err(e.0);
    }
    for c in &mut cards {
        c.after = plan.steps[c.step]
            .after
            .iter()
            .flat_map(|a| keys_of.get(a.as_str()).cloned().unwrap_or_default())
            .collect();
    }
    Ok(cards)
}

// ----- launch specs -----

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PinnedCheck {
    pub name: String,
    pub run: String,
}

/// Everything the engine needs to open one step's task. Building one starts nothing.
#[derive(Clone, Debug, Serialize)]
pub struct LaunchSpec {
    pub key: String,
    pub step: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    pub title: String,
    pub prompt: String,
    pub after: Vec<String>,
    pub checks: Vec<PinnedCheck>,
    pub resources: Vec<String>,
    /// The agent that does it. A step without one cannot be queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    pub may_open: bool,
    /// The grant the engine gives a `may_open` step's task once it is opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation: Option<Delegation>,
}

fn prompt(plan: &Plan, cards: &[Card], i: usize, checks: &Checks, inputs: Option<&Path>) -> String {
    let c = &cards[i];
    let s = &plan.steps[c.step];
    let mut out = String::with_capacity(c.goal.len() + 600);
    let _ = write!(out, "Step {} of {} of plan \"{}\".", i + 1, cards.len(), plan.name);
    let before: Vec<&str> = c
        .after
        .iter()
        .filter_map(|k| cards.iter().find(|x| &x.key == k).map(|x| x.title.as_str()))
        .collect();
    if !before.is_empty() {
        let _ = write!(out, " It starts after: \"{}\".", before.join("\", \""));
    }
    let _ = write!(out, "\n\nGoal:\n{}", c.goal.trim());
    if let Some(src) = &c.source {
        let shown = match inputs {
            Some(dir) => dir.join(src).display().to_string(),
            None => src.clone(),
        };
        let _ = write!(out, "\n\nThe full task is written down: read {shown} before you start, and follow it.");
    }
    if plan.v == 2 && !s.reads.is_empty() {
        let list: Vec<String> = s
            .reads
            .iter()
            .map(|r| inputs.map_or_else(|| r.clone(), |d| d.join(r).display().to_string()))
            .collect();
        let _ = write!(out, "\nApproved copies of the files it reads: {}.", list.join(", "));
    }
    out.push_str("\n\n");
    let _ = writeln!(out, "Work in: {}.", if c.files.is_empty() { "the files the goal needs".to_owned() } else { c.files.join(", ") });
    let _ = writeln!(
        out,
        "Do not touch: {}push, merge into main, or change settings, AGENTS.md or CLAUDE.md.",
        if c.avoid.is_empty() { "never ".to_owned() } else { format!("{}. Also never ", c.avoid.join(", ")) }
    );
    if !s.checks.is_empty() {
        let list: Vec<String> = s
            .checks
            .iter()
            .map(|n| format!("{n} ({})", checks.get(n).map_or("?", |x| x.run.as_str())))
            .collect();
        let _ = writeln!(out, "When you finish, the board runs these checks in your worktree: {}. It sends failures back.", list.join(", "));
    }
    if let (true, Some(d)) = (s.may_open, s.delegation) {
        let _ = writeln!(
            out,
            "You may open your own tasks for parts of this step, within these limits: {} open at once, {} in all, {} level{} deep, {} running at once. Accept or cancel each one before your last reply.",
            d.open, d.total, d.depth, if d.depth == 1 { "" } else { "s" }, d.running
        );
    }
    out.push_str("Commit your work on this branch before you finish.\n");
    out.push_str("Nobody can answer questions while you work. If something blocks you, stop and say what blocked you in your last reply.\n");
    let _ = write!(out, "Your last reply must contain: {}.", c.reply.trim().trim_end_matches('.'));
    out
}

fn specs(plan: &Plan, setup: Option<&Setup>, cards: &[Card], checks: &Checks, inputs: Option<&Path>) -> Vec<LaunchSpec> {
    cards
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let s = &plan.steps[c.step];
            let start = settle(plan, s, setup);
            LaunchSpec {
                key: c.key.clone(),
                step: s.id.clone(),
                item: c.item.clone(),
                title: c.title.clone(),
                prompt: prompt(plan, cards, i, checks, inputs),
                after: c.after.clone(),
                checks: s
                    .checks
                    .iter()
                    .filter_map(|n| checks.get(n).map(|x| PinnedCheck { name: n.clone(), run: x.run.clone() }))
                    .collect(),
                resources: s.resources.clone(),
                provider: start.provider,
                account: start.account,
                model: start.model,
                effort: start.effort,
                permission: start.permission,
                may_open: s.may_open,
                delegation: s.delegation,
            }
        })
        .collect()
}

/// The scheduler for a set of launch specs: each waits for its `after` and holds its resources.
pub fn schedule(specs: &[LaunchSpec], capacities: &BTreeMap<String, u32>) -> Result<dag::Dag, dag::Error> {
    let tasks: Vec<dag::Task> = specs
        .iter()
        .map(|s| dag::Task { id: s.key.clone(), after: s.after.clone(), needs: s.resources.clone() })
        .collect();
    dag::Dag::new(&tasks, capacities)
}

fn waves(d: &dag::Dag, slots: u32) -> Vec<Vec<String>> {
    d.waves(slots as usize)
        .into_iter()
        .map(|w| w.into_iter().map(str::to_owned).collect())
        .collect()
}

// ----- files and folders -----

/// `.entomatica/plans` of a project's main checkout.
pub fn plans_dir(project: &Path) -> PathBuf {
    project.join(".entomatica").join("plans")
}

/// Walks `parts` below `root`, refusing anything that is not an ordinary directory (a symlink or
/// junction included), and creates what is missing when `create` is set.
fn real_dirs(root: &Path, parts: &[&str], create: bool) -> Result<PathBuf> {
    let mut at = root.to_path_buf();
    for part in parts {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            Ok(_) => bail!("{} is not an ordinary folder (a link or a file), so nothing is written through it.", at.display()),
            Err(err) if err.kind() == ErrorKind::NotFound && create => match fs::create_dir(&at) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    let m = fs::symlink_metadata(&at)?;
                    ensure!(m.is_dir() && !m.file_type().is_symlink(), "{} is not an ordinary folder.", at.display());
                }
                Err(err) => return Err(err).with_context(|| format!("Cannot create {}", at.display())),
            },
            Err(err) => return Err(err).with_context(|| format!("Cannot read {}", at.display())),
        }
    }
    let real_root = fs::canonicalize(root).with_context(|| format!("Cannot read {}", root.display()))?;
    let real = fs::canonicalize(&at)?;
    ensure!(real.starts_with(&real_root), "{} leads outside {}.", at.display(), root.display());
    Ok(at)
}

/// Splits a plan's name, as a user or a session writes it, into its folder and file name. It may
/// start with `.entomatica/plans/`, then `shared/` or `private/` (shared when neither), then one
/// file name ending in `.json`. Backslashes count as slashes; anything else is refused.
fn split_name(name: &str) -> Result<(Option<&'static str>, String)> {
    let norm = name.replace('\\', "/");
    ensure!(
        !norm.starts_with('/') && !Path::new(name).is_absolute() && !norm.contains(':'),
        "Plan path {name} must be relative to the main checkout, not absolute."
    );
    let strip = |s: &'_ str, prefix: &str| -> Option<usize> {
        (s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())).then_some(prefix.len())
    };
    let mut rest = norm.as_str();
    if let Some(n) = strip(rest, ".entomatica/") {
        rest = &rest[n..];
        let Some(n) = strip(rest, "plans/") else { bail!("Plan path {name} must be under .entomatica/plans/.") };
        rest = &rest[n..];
    }
    ensure!(safe_rel(rest), "Plan path {name} is not a safe relative path.");
    let (sub, file) = match rest.split_once('/') {
        None => (None, rest),
        Some((dir, file)) => match SUBDIRS.iter().find(|s| s.eq_ignore_ascii_case(dir)) {
            Some(s) => (Some(*s), file),
            None => bail!("Plan path {name} must be in shared/ or private/ of .entomatica/plans."),
        },
    };
    let low = file.to_ascii_lowercase();
    ensure!(
        !file.is_empty() && !file.contains('/') && safe_rel(file) && file.len() <= 100 && low.ends_with(".json") && low != "checks.json",
        "Plan file name {file} must be one name ending in .json (for example fix-tests.plan.json)."
    );
    Ok((sub, file.to_owned()))
}

/// Where a plan file a session writes goes: always the main checkout's `.entomatica/plans/`, even
/// when the session works in `.entomatica/worktrees/<N>` (F98). `worktree`, when given, must be
/// the main checkout or inside one of its own worktrees. Absolute paths, `..`, and folders that
/// are links are refused. The folders are created; the file is not.
pub fn resolve_plan_write_path(project: &Path, worktree: Option<&Path>, rel_name: &str) -> Result<PathBuf> {
    if let Some(wt) = worktree {
        let real_project = fs::canonicalize(project).with_context(|| format!("Cannot read project {}", project.display()))?;
        let real = fs::canonicalize(wt).with_context(|| format!("Cannot read worktree {}", wt.display()))?;
        if real != real_project {
            let base = fs::canonicalize(project.join(".entomatica").join("worktrees"))
                .context("The project has no .entomatica/worktrees folder")?;
            let rest = real.strip_prefix(&base).ok();
            let valid = rest.is_some_and(|r| {
                matches!(r.components().next(), Some(Component::Normal(_)))
            });
            ensure!(
                valid && base.starts_with(&real_project),
                "{} is not one of this project's worktrees (.entomatica/worktrees/<N>).",
                wt.display()
            );
        }
    }
    let (sub, file) = split_name(rel_name)?;
    let dir = real_dirs(project, &[".entomatica", "plans", sub.unwrap_or("shared")], true)?;
    let target = dir.join(&file);
    if let Ok(m) = fs::symlink_metadata(&target) {
        ensure!(m.is_file() && !m.file_type().is_symlink(), "{} exists and is not an ordinary file.", target.display());
    }
    Ok(target)
}

/// Writes a new plan file where [`resolve_plan_write_path`] says. An existing file is never
/// replaced.
pub fn save_plan(project: &Path, worktree: Option<&Path>, rel_name: &str, plan: &Plan) -> Result<PathBuf> {
    let target = resolve_plan_write_path(project, worktree, rel_name)?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .with_context(|| format!("Cannot write {}. A plan by that name may exist; choose another name", target.display()))?;
    f.write_all(to_json(plan).as_bytes())?;
    f.write_all(b"\n")?;
    Ok(target)
}

/// A plan file's folder and path, for a name like `shared/x.plan.json` or `x.plan.json` (looked
/// for in shared/, then private/). Returns the name as `<folder>/<file>` and the path.
fn locate(project: &Path, name: &str) -> Result<(String, PathBuf)> {
    let (sub, file) = split_name(name)?;
    let one = [sub.unwrap_or("shared")];
    let subs: &[&str] = if sub.is_some() { &one } else { &SUBDIRS };
    for s in subs {
        let Ok(dir) = real_dirs(project, &[".entomatica", "plans", s], false) else { continue };
        let path = dir.join(&file);
        if let Ok(m) = fs::symlink_metadata(&path) {
            ensure!(m.is_file() && !m.file_type().is_symlink(), "{} is not an ordinary file.", path.display());
            return Ok((format!("{s}/{file}"), path));
        }
    }
    bail!("There is no plan {name} in .entomatica/plans/shared or .entomatica/plans/private.")
}

fn read_capped(path: &Path, cap: u64, what: &str) -> Result<Vec<u8>> {
    let f = fs::File::open(path).with_context(|| format!("Cannot read {what} {}", path.display()))?;
    let len = f.metadata()?.len();
    ensure!(len <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
    let mut buf = Vec::with_capacity(len as usize);
    f.take(cap + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
    Ok(buf)
}

/// The real path of a repository file named by a safe relative path. A symlink that leads outside
/// the project, or into `.git`, `.entomatica` or `.entomatical`, is refused.
fn real_file(project: &Path, rel: &str) -> Result<PathBuf> {
    ensure!(safe_rel(rel), "Input file {rel} is not a safe repository-relative path.");
    let root = fs::canonicalize(project)?;
    let real = fs::canonicalize(project.join(rel)).with_context(|| format!("Input file {rel} is missing"))?;
    let inside = real.strip_prefix(&root).ok().filter(|r| {
        r.components().all(|c| match c {
            Component::Normal(p) => !blocked_dir(&p.to_string_lossy()),
            _ => false,
        })
    });
    ensure!(inside.is_some(), "Input file {rel} leads outside the repository or into .git, .entomatica or .entomatical.");
    ensure!(fs::metadata(&real)?.is_file(), "Input file {rel} is not a file.");
    Ok(real)
}

/// Check definitions from `.entomatica/checks.json`: `{ "name": { "run": "...", "what": "..." } }`.
/// No file means no checks.
pub fn load_checks(project: &Path) -> Result<Checks> {
    let path = project.join(".entomatica").join("checks.json");
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Checks::new()),
        Err(err) => return Err(err).with_context(|| format!("Cannot read Checks file {}", path.display())),
        Ok(_) => {}
    }
    let bytes = read_capped(&path, MAX_PLAN_BYTES, "Checks file")?;
    let text = String::from_utf8(bytes).context("checks.json is not UTF-8")?;
    let checks: Checks = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .context("checks.json must be { \"name\": { \"run\": \"command\", \"what\": \"...\" } }")?;
    for (name, c) in &checks {
        ensure!(
            !name.is_empty() && name.len() <= 60 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "Check name {name} must be letters, digits, -, _ and ., up to 60."
        );
        ensure!(!c.run.trim().is_empty() && !control(&c.run, true), "Check {name} needs a one-line \"run\" command.");
    }
    Ok(checks)
}

/// One plan file found in `.entomatica/plans`.
#[derive(Clone, Debug, Serialize)]
pub struct FoundPlan {
    pub rel: String,
    pub path: PathBuf,
    pub shared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Every plan in shared/ then private/, each sorted by file name. A file that is not a valid plan
/// is listed with its first problem.
pub fn find_plans(project: &Path) -> Vec<FoundPlan> {
    let mut out = Vec::new();
    for sub in SUBDIRS {
        let Ok(dir) = real_dirs(project, &[".entomatica", "plans", sub], false) else { continue };
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| {
                let n = e.file_name().into_string().ok()?;
                let low = n.to_ascii_lowercase();
                (low.ends_with(".json") && low != "checks.json").then(|| (n, e.path()))
            })
            .collect();
        files.sort();
        for (file, path) in files {
            let mut found = FoundPlan { rel: format!("{sub}/{file}"), path, shared: sub == "shared", name: None, about: None, error: None };
            match read_capped(&found.path, MAX_PLAN_BYTES, "Plan file").and_then(|b| String::from_utf8(b).context("not UTF-8")) {
                Err(err) => found.error = Some(format!("{err:#}")),
                Ok(text) => match parse(&text) {
                    Ok(p) => {
                        found.name = Some(p.name);
                        found.about = p.about;
                    }
                    Err(errs) => found.error = errs.into_iter().next(),
                },
            }
            out.push(found);
        }
    }
    out
}

/// The prompt guidance for plan-first mode (F78): the session writes one plan file into the main
/// checkout's plans folder and stops, instead of doing the work.
pub fn plan_first_instructions(plan_name: &str, main_plans_dir: &Path) -> String {
    let slug = plan_slug(plan_name);
    let file = main_plans_dir.join("shared").join(format!("{slug}.plan.json"));
    let file = file.display();
    let name: String = plan_name.chars().filter(|c| !c.is_control() && *c != '"').take(60).collect();
    format!(
        "Plan first. Do not do this task yet: do not change project files, run builds or commit. Your job is to write a plan that the user reads, approves and runs later.\n\
         \n\
         Write exactly one new plan file:\n  {file}\n\
         It goes in the main checkout's plans folder even when you work in a worktree, so the board lists it at once. Never replace an existing plan; if that name is taken, add -2 to it.\n\
         \n\
         The file is one JSON object:\n\
         {{ \"v\": 1, \"name\": \"{name}\", \"about\": \"one line\", \"review\": \"checks\", \"max_running\": 4, \"resources\": {{ \"gpu\": 1 }},\n\
         \x20 \"steps\": [ {{ \"id\": \"lowercase-id\", \"title\": \"short title\", \"goal\": \"what done looks like\", \"files\": [\"paths it works in\"], \"avoid\": [\"paths it must not touch\"], \"checks\": [\"check names\"], \"after\": [\"ids it waits for\"], \"resources\": [\"gpu\"] }} ] }}\n\
         \n\
         Rules:\n\
         - Ids are lowercase letters, digits and -, up to 30 characters. At most {MAX_STEPS} steps, each small enough for one session.\n\
         - \"after\" names steps that must finish first. Steps must never wait for each other in a circle.\n\
         - \"checks\" are names from .entomatica/checks.json. With \"review\": \"checks\" every step needs at least one; use \"review\": \"model\" when a reviewer model should read each step instead.\n\
         - \"resources\" are named locks: a step holds one unit of each while it runs; a capacity of 1 makes a lock exclusive.\n\
         - Use \"vars\" with {{{{name}}}} placeholders, and \"each\" to repeat a step for every item of a variable.\n\
         - Only a step that coordinates others may set \"may_open\": true, with \"delegation\": {{ \"open\": 4, \"total\": 20, \"depth\": 2, \"running\": 4 }} (depth at most {MOST_DEPTH}).\n\
         - Version 2 (\"v\": 2) uses typed \"inputs\" instead of vars, needs \"reusable\" and \"permission\", and lists the files a step reads in \"source\" and \"reads\"; their exact bytes are kept when the plan is approved.\n\
         \n\
         Nothing runs until the user previews and approves the plan. When the file is written, reply with its path and one line for each step, then stop."
    )
}

// ----- preview, approval and run -----

/// An input file's state in a preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputFile {
    pub rel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<InputStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Everything a run would do, for the user to read before approving it.
#[derive(Clone, Debug, Serialize)]
pub struct Preview {
    pub rel: String,
    pub plan: Plan,
    pub values: Values,
    pub plan_hash: String,
    pub checks: Checks,
    pub inputs: Vec<InputFile>,
    pub specs: Vec<LaunchSpec>,
    pub order: Vec<String>,
    pub waves: Vec<Vec<String>>,
    /// What the person chose for this run, besides the values. `plan` has its order already.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    /// What approval binds: the plan's bytes, the values, the pinned checks, the input hashes and
    /// the setup.
    pub digest: String,
}

#[derive(Serialize)]
struct Pin<'a> {
    plan_hash: &'a str,
    values: &'a Values,
    checks: &'a Checks,
    inputs: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<&'a Setup>,
}

fn digest(
    hash: HashFn,
    plan_hash: &str,
    values: &Values,
    checks: &Checks,
    inputs: &BTreeMap<String, String>,
    setup: Option<&Setup>,
) -> String {
    let pin = Pin { plan_hash, values, checks, inputs, setup };
    hash(&serde_json::to_vec(&pin).expect("plain data serializes"))
}

fn pinned(plan: &Plan, catalogue: &Checks) -> Result<Checks, Vec<String>> {
    let mut out = Checks::new();
    let mut errs = Vec::new();
    for s in &plan.steps {
        for n in &s.checks {
            match catalogue.get(n) {
                Some(c) => {
                    out.insert(n.clone(), c.clone());
                }
                None => errs.push(format!(
                    "Step \"{}\": check \"{n}\" is not in .entomatica/checks.json (it has {}).",
                    s.id,
                    if catalogue.is_empty() { "none".to_owned() } else { catalogue.keys().cloned().collect::<Vec<_>>().join(", ") }
                )),
            }
        }
    }
    if errs.is_empty() {
        Ok(out)
    } else {
        Err(errs)
    }
}

fn load_plan(project: &Path, name: &str, hash: HashFn) -> Result<(String, Plan, String)> {
    let (rel, path) = locate(project, name)?;
    let bytes = read_capped(&path, MAX_PLAN_BYTES, "Plan file")?;
    let plan_hash = hash(&bytes);
    let text = String::from_utf8(bytes).with_context(|| format!("Plan {rel} is not UTF-8"))?;
    let plan = parse(&text).map_err(|errs| anyhow::anyhow!("Plan {rel} is not valid:\n{}", errs.join("\n")))?;
    Ok((rel, plan, plan_hash))
}

fn invalid(rel: &str, errs: Vec<String>) -> anyhow::Error {
    anyhow::anyhow!("Plan {rel} cannot run:\n{}", errs.join("\n"))
}

/// Validates a plan and resolves everything a run would do. Starts nothing and writes nothing.
pub fn preview(project: &Path, name: &str, values: &Values, catalogue: &Checks, hash: HashFn) -> Result<Preview> {
    preview_with(project, name, &Setup { values: values.clone(), ..Setup::default() }, catalogue, hash)
}

/// Like [`preview`], for a run set up as the person chose.
pub fn preview_with(project: &Path, name: &str, setup: &Setup, catalogue: &Checks, hash: HashFn) -> Result<Preview> {
    let (rel, mut plan, plan_hash) = load_plan(project, name, hash)?;
    let mut e = Errs::default();
    let values = effective_values(&plan, &setup.values, &mut e);
    if !e.0.is_empty() {
        return Err(invalid(&rel, e.0));
    }
    let setup = setup.choices();
    if let Some(setup) = &setup {
        arrange(&mut plan, setup).map_err(|x| invalid(&rel, x))?;
    }
    let cards = expand(&plan, &values).map_err(|x| invalid(&rel, x))?;
    let checks = pinned(&plan, catalogue).map_err(|x| invalid(&rel, x))?;
    let specs = specs(&plan, setup.as_ref(), &cards, &checks, None);
    let d = schedule(&specs, &plan.capacities()).map_err(|x| invalid(&rel, vec![x.to_string()]))?;
    let mut inputs: Vec<InputFile> = plan
        .input_files()
        .into_iter()
        .map(|f| match real_file(project, f).and_then(|p| read_capped(&p, MAX_INPUT_BYTES, "Input file")) {
            Ok(bytes) => InputFile { rel: f.to_owned(), hash: Some(hash(&bytes)), snapshot: None, problem: None },
            Err(err) => InputFile { rel: f.to_owned(), hash: None, snapshot: None, problem: Some(format!("{err:#}")) },
        })
        .collect();
    let hashes: BTreeMap<String, String> = inputs
        .iter()
        .filter_map(|i| i.hash.clone().map(|h| (i.rel.clone(), h)))
        .collect();
    let digest = digest(hash, &plan_hash, &values, &checks, &hashes, setup.as_ref());
    let existing = plans_dir(project).join("snapshots").join(snapshot_name(&digest));
    if existing.is_dir() {
        if let Ok((approval, checked)) = verify_snapshot(project, &existing, hash) {
            if approval.digest == digest {
                for item in &mut inputs {
                    if let Some(found) = checked.iter().find(|c| c.rel == item.rel) {
                        item.snapshot = Some(found.status);
                    }
                }
            }
        }
    }
    Ok(Preview {
        order: d.order().into_iter().map(str::to_owned).collect(),
        waves: waves(&d, plan.running()),
        rel,
        plan,
        values,
        plan_hash,
        checks,
        inputs,
        specs,
        setup,
        digest,
    })
}

impl Preview {
    /// The preview as text: settings, input integrity, the dry-run waves, and each step with its
    /// resolved commands and full prompt.
    pub fn render(&self) -> String {
        let p = &self.plan;
        let mut out = String::with_capacity(4096);
        let _ = writeln!(out, "Plan \"{}\" (v{}) from .entomatica/plans/{}", p.name, p.v, self.rel);
        if let Some(a) = &p.about {
            let _ = writeln!(out, "{a}");
        }
        let _ = writeln!(
            out,
            "Review: {}",
            match p.review {
                Review::Checks => "the board accepts a step when its checks pass.",
                Review::Model => "a reviewer model reads each finished step before it is merged.",
            }
        );
        if let Some(r) = p.reusable {
            let _ = writeln!(out, "Reusable: {r}.");
        }
        let caps = p.capacities();
        let _ = writeln!(
            out,
            "The waves are worked out for at most {} step{} at once. The board runs as many as it has free slots. Resources: {}.",
            p.running(),
            if p.running() == 1 { "" } else { "s" },
            if caps.is_empty() { "none".to_owned() } else { caps.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ") }
        );
        if !self.values.is_empty() {
            let shown: Vec<String> = self
                .values
                .iter()
                .map(|(k, x)| match x {
                    InputValue::Text(t) => format!("{k} = {t}"),
                    InputValue::List(l) => format!("{k} = [{}]", l.join(", ")),
                })
                .collect();
            let _ = writeln!(out, "Values: {}", shown.join("; "));
        }
        if p.v == 2 {
            out.push_str("Input files (their exact bytes are kept when you approve):\n");
            if self.inputs.is_empty() {
                out.push_str("  none\n");
            }
            for i in &self.inputs {
                match (&i.hash, &i.problem) {
                    (Some(h), _) => {
                        let snap = match i.snapshot {
                            None => "pending approval",
                            Some(InputStatus::Intact) => "snapshot intact",
                            Some(InputStatus::Changed) => "snapshot intact (live file changed)",
                            Some(InputStatus::LiveMissing) => "snapshot intact (live file missing)",
                            Some(InputStatus::Tampered) => "SNAPSHOT TAMPERED",
                            Some(InputStatus::CopyMissing) => "SNAPSHOT COPY MISSING",
                        };
                        let _ = writeln!(out, "  ok       {}  sha256 {}  [{}]", i.rel, &h[..h.len().min(16)], snap);
                    }
                    (None, Some(why)) => {
                        let _ = writeln!(out, "  PROBLEM  {}: {why}", i.rel);
                    }
                    (None, None) => {}
                }
            }
        }
        let shown: Vec<String> = self
            .waves
            .iter()
            .enumerate()
            .map(|(i, w)| format!("{}) {}", i + 1, w.join(", ")))
            .collect();
        let _ = writeln!(out, "Dry run, in waves: {}", shown.join("  "));
        out.push('\n');
        for (i, s) in self.specs.iter().enumerate() {
            let _ = write!(out, "{}. {}: {}", i + 1, s.key, s.title);
            if !s.after.is_empty() {
                let _ = write!(out, " · after {}", s.after.join(", "));
            }
            let _ = write!(
                out,
                " · checks: {}",
                if s.checks.is_empty() { "none".to_owned() } else { s.checks.iter().map(|c| format!("{} ({})", c.name, c.run)).collect::<Vec<_>>().join(", ") }
            );
            if !s.resources.is_empty() {
                let _ = write!(out, " · holds {}", s.resources.join(", "));
            }
            for (label, v) in [("agent", &s.provider), ("account", &s.account), ("model", &s.model), ("effort", &s.effort), ("permission", &s.permission)] {
                if let Some(v) = v {
                    let _ = write!(out, " · {label} {v}");
                }
            }
            if let Some(d) = s.delegation {
                let _ = write!(out, " · may open tasks: {} open, {} in all, depth {}, {} running", d.open, d.total, d.depth, d.running);
            }
            out.push_str("\n   Prompt:\n");
            for line in s.prompt.lines() {
                let _ = writeln!(out, "   | {line}");
            }
        }
        let _ = writeln!(out, "\nApproval digest: {}", self.digest);
        out.push_str("Nothing starts until you approve this preview and launch the run.\n");
        out
    }

    /// True when every input file was read, so the preview can be approved.
    pub fn approvable(&self) -> bool {
        self.inputs.iter().all(|i| i.hash.is_some())
    }
}

/// What approval pinned, as kept in `approval.json` of the snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub version: u32,
    pub plan: String,
    pub plan_hash: String,
    pub digest: String,
    pub values: Values,
    pub checks: Checks,
    pub inputs: BTreeMap<String, String>,
    /// What the person chose for this run, besides the values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
}

fn snapshot_name(digest: &str) -> &str {
    &digest[..digest.len().min(16)]
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("Cannot write {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Approves a preview, on the user's explicit say-so only: keeps the approved bytes of every v2
/// input file and pins the checks in `.entomatica/plans/snapshots/<digest>/`. A file that changed
/// since the preview is refused. Approving the same preview again returns the same snapshot.
pub fn approve(project: &Path, preview: &Preview, hash: HashFn) -> Result<PathBuf> {
    if let Some(i) = preview.inputs.iter().find(|i| i.hash.is_none()) {
        bail!("Input file {} cannot be read ({}), so this preview cannot be approved.", i.rel, i.problem.as_deref().unwrap_or("unknown"));
    }
    let snapshots = real_dirs(project, &[".entomatica", "plans", "snapshots"], true)?;
    let dir = snapshots.join(snapshot_name(&preview.digest));
    if dir.exists() {
        let (approval, checks) = verify_snapshot(project, &dir, hash)?;
        ensure!(approval.digest == preview.digest, "Snapshot {} belongs to another approval.", dir.display());
        ensure!(checks.iter().all(|c| c.status.usable()), "Snapshot {} is damaged; remove it and approve again.", dir.display());
        return Ok(dir);
    }
    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let mut stage = None;
    for _ in 0..64 {
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = snapshots.join(format!(".tmp-{}-{pid}-{seq}", snapshot_name(&preview.digest)));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                stage = Some(candidate);
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err).with_context(|| format!("Cannot create {}", candidate.display())),
        }
    }
    let Some(stage) = stage else {
        bail!("Cannot create staging folder in {}.", snapshots.display());
    };
    let build = (|| -> Result<()> {
        let inputs: BTreeMap<String, String> = preview
            .inputs
            .iter()
            .filter_map(|i| i.hash.clone().map(|h| (i.rel.clone(), h)))
            .collect();
        let copies = stage.join("inputs");
        for (rel, want) in &inputs {
            let bytes = read_capped(&real_file(project, rel)?, MAX_INPUT_BYTES, "Input file")?;
            ensure!(hash(&bytes) == *want, "Input file {rel} changed after the preview; preview it again before approving.");
            let target = copies.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            write_new(&target, &bytes)?;
        }
        let approval = Approval {
            version: 1,
            plan: preview.rel.clone(),
            plan_hash: preview.plan_hash.clone(),
            digest: preview.digest.clone(),
            values: preview.values.clone(),
            checks: preview.checks.clone(),
            inputs,
            setup: preview.setup.clone(),
        };
        let text = serde_json::to_vec_pretty(&approval).expect("plain data serializes");
        write_new(&stage.join("approval.json"), &text)?;
        Ok(())
    })();
    if let Err(err) = build {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }
    if let Err(err) = fs::rename(&stage, &dir) {
        let _ = fs::remove_dir_all(&stage);
        if dir.exists() {
            let (approval, checks) = verify_snapshot(project, &dir, hash)?;
            ensure!(approval.digest == preview.digest, "Snapshot {} belongs to another approval.", dir.display());
            ensure!(checks.iter().all(|c| c.status.usable()), "Snapshot {} is damaged; remove it and approve again.", dir.display());
            return Ok(dir);
        }
        return Err(err).with_context(|| format!("Cannot place snapshot {}", dir.display()));
    }
    Ok(dir)
}

/// An input file's integrity, comparing the approved hash with the kept copy and the live file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputStatus {
    /// The copy and the live file both match the approved bytes.
    Intact,
    /// The live file changed since approval; the run uses the approved copy.
    Changed,
    /// The live file is gone; the run uses the approved copy.
    LiveMissing,
    /// The kept copy no longer matches its approved hash.
    Tampered,
    /// The kept copy is gone.
    CopyMissing,
}

impl InputStatus {
    /// True when the approved bytes are still available.
    pub fn usable(self) -> bool {
        matches!(self, InputStatus::Intact | InputStatus::Changed | InputStatus::LiveMissing)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputCheck {
    pub rel: String,
    pub hash: String,
    pub status: InputStatus,
}

/// Reads a snapshot's `approval.json` and checks each kept input against its approved hash.
pub fn verify_snapshot(project: &Path, dir: &Path, hash: HashFn) -> Result<(Approval, Vec<InputCheck>)> {
    let snapshots = fs::canonicalize(plans_dir(project).join("snapshots")).context("The project has no plan snapshots")?;
    let real = fs::canonicalize(dir).with_context(|| format!("Cannot read snapshot {}", dir.display()))?;
    ensure!(
        real.parent() == Some(snapshots.as_path()),
        "{} is not a snapshot in .entomatica/plans/snapshots.",
        dir.display()
    );
    let bytes = read_capped(&real.join("approval.json"), MAX_PLAN_BYTES, "Approval")?;
    let approval: Approval = serde_json::from_slice(&bytes).context("approval.json is not a plan approval")?;
    ensure!(approval.version == 1, "approval.json has an unknown version.");
    ensure!(
        real.file_name().and_then(|n| n.to_str()) == Some(snapshot_name(&approval.digest)),
        "Snapshot {} does not match the digest it records.",
        dir.display()
    );
    let mut out = Vec::with_capacity(approval.inputs.len());
    for (rel, want) in &approval.inputs {
        ensure!(safe_rel(rel), "approval.json names an unsafe input path {rel}.");
        let copy = real.join("inputs").join(rel);
        let status = match fs::symlink_metadata(&copy) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
                if hash(&read_capped(&copy, MAX_INPUT_BYTES, "Kept input")?) != *want {
                    InputStatus::Tampered
                } else {
                    match real_file(project, rel).and_then(|p| read_capped(&p, MAX_INPUT_BYTES, "Input file")) {
                        Ok(live) if hash(&live) == *want => InputStatus::Intact,
                        Ok(_) => InputStatus::Changed,
                        Err(_) => InputStatus::LiveMissing,
                    }
                }
            }
            Ok(_) => InputStatus::Tampered,
            Err(_) => InputStatus::CopyMissing,
        };
        out.push(InputCheck { rel: rel.clone(), hash: want.clone(), status });
    }
    Ok((approval, out))
}

/// An approved run, ready for the engine to launch visibly, step by step.
#[derive(Clone, Debug, Serialize)]
pub struct Run {
    pub plan: String,
    pub name: String,
    pub digest: String,
    pub snapshot: PathBuf,
    pub inputs: Vec<InputCheck>,
    pub specs: Vec<LaunchSpec>,
    pub order: Vec<String>,
    pub waves: Vec<Vec<String>>,
    pub max_running: u32,
    pub capacities: BTreeMap<String, u32>,
    /// The plan says it is not reusable, so it is archived when all its tasks are done.
    pub once: bool,
}

impl Run {
    /// The scheduler for this run, for [`dag::Dag::ready`] as steps finish.
    pub fn schedule(&self) -> Result<dag::Dag, dag::Error> {
        schedule(&self.specs, &self.capacities)
    }
}

/// Re-validates an approved plan and returns its launch specs. Refuses when the plan file, a pinned
/// check or a kept input changed after approval. Launches nothing: the caller opens each task where
/// the user can see it, when [`dag::Dag::ready`] allows.
pub fn run_plan(project: &Path, snapshot: &Path, catalogue: &Checks, hash: HashFn) -> Result<Run> {
    let (approval, inputs) = verify_snapshot(project, snapshot, hash)?;
    if let Some(bad) = inputs.iter().find(|i| !i.status.usable()) {
        bail!("The approved copy of input file {} is {}. Restore it or approve the plan again.", bad.rel, if bad.status == InputStatus::Tampered { "changed" } else { "missing" });
    }
    let (rel, mut plan, plan_hash) = load_plan(project, &approval.plan, hash)?;
    ensure!(plan_hash == approval.plan_hash, "Plan {rel} changed after approval; preview and approve it again.");
    for (name, pinned) in &approval.checks {
        ensure!(catalogue.get(name) == Some(pinned), "Check {name} changed after approval; preview and approve it again.");
    }
    let want: Vec<&str> = plan.input_files();
    ensure!(
        want.len() == approval.inputs.len() && want.iter().all(|f| approval.inputs.contains_key(*f)),
        "The approval does not cover the plan's input files; preview and approve it again."
    );
    ensure!(
        digest(hash, &plan_hash, &approval.values, &approval.checks, &approval.inputs, approval.setup.as_ref()) == approval.digest,
        "approval.json does not match its own digest; approve the plan again."
    );
    let mut e = Errs::default();
    let values = effective_values(&plan, &approval.values, &mut e);
    if !e.0.is_empty() {
        return Err(invalid(&rel, e.0));
    }
    if let Some(setup) = &approval.setup {
        arrange(&mut plan, setup).map_err(|x| invalid(&rel, x))?;
    }
    let cards = expand(&plan, &values).map_err(|x| invalid(&rel, x))?;
    let real = fs::canonicalize(snapshot)?;
    let copies = (plan.v == 2).then(|| real.join("inputs"));
    let specs = specs(&plan, approval.setup.as_ref(), &cards, &approval.checks, copies.as_deref());
    let capacities = plan.capacities();
    let d = schedule(&specs, &capacities).map_err(|x| invalid(&rel, vec![x.to_string()]))?;
    Ok(Run {
        plan: rel,
        name: plan.name.clone(),
        digest: approval.digest,
        snapshot: real,
        inputs,
        order: d.order().into_iter().map(str::to_owned).collect(),
        waves: waves(&d, plan.running()),
        max_running: plan.running(),
        capacities,
        once: plan.reusable == Some(false),
        specs,
    })
}

// ----- archive -----

/// Where an archived plan went.
#[derive(Clone, Debug, Serialize)]
pub struct Archived {
    pub from: PathBuf,
    pub to: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub snapshots: Vec<PathBuf>,
}

/// Moves a plan file into `.entomatica/plans/archive/` when its run ends, finished, cancelled or
/// incomplete (F99), along with any approval snapshots belonging to that plan, so the picker stops
/// listing it and nothing is lost. An archived file of the same name gets a `-2`, `-3`... suffix;
/// nothing is ever overwritten. Nothing is committed.
pub fn archive_plan(project: &Path, name: &str) -> Result<Archived> {
    archive_plan_with_snapshot(project, name, None)
}

/// Like [`archive_plan`], also accepting an explicit snapshot directory to preserve alongside the
/// archived plan (in addition to any snapshots recorded for `name` in `.entomatica/plans/snapshots/`).
pub fn archive_plan_with_snapshot(project: &Path, name: &str, explicit_snapshot: Option<&Path>) -> Result<Archived> {
    let (rel, from) = locate(project, name)?;
    let mut to_archive: Vec<PathBuf> = Vec::new();
    if let Some(s) = explicit_snapshot {
        let snapshots = fs::canonicalize(plans_dir(project).join("snapshots"))?;
        let real = fs::canonicalize(s)?;
        ensure!(real.parent() == Some(snapshots.as_path()) && real.is_dir(), "{} is not a plan snapshot.", s.display());
        let approval_bytes = read_capped(&real.join("approval.json"), MAX_PLAN_BYTES, "Approval")?;
        let approval: Approval = serde_json::from_slice(&approval_bytes)
            .with_context(|| format!("{} has an invalid approval.json", s.display()))?;
        ensure!(
            approval.plan == rel,
            "Snapshot {} belongs to plan {}, not {rel}.",
            s.display(),
            approval.plan
        );
        to_archive.push(real);
    } else if let Ok(snapshots_dir) = real_dirs(project, &[".entomatica", "plans", "snapshots"], false) {
        if let Ok(entries) = fs::read_dir(&snapshots_dir) {
            let mut found: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|p| {
                    read_capped(&p.join("approval.json"), MAX_PLAN_BYTES, "Approval")
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Approval>(&b).ok())
                        .is_some_and(|a| a.plan == rel)
                })
                .collect();
            found.sort();
            to_archive = found;
        }
    }
    let archive = real_dirs(project, &[".entomatica", "plans", "archive"], true)?;
    let file = from.file_name().and_then(|n| n.to_str()).unwrap_or("plan.json").to_owned();
    let low = file.to_ascii_lowercase();
    let ext_len = if low.ends_with(".plan.json") { 10 } else { 5 };
    let (stem, ext) = file.split_at(file.len() - ext_len);
    let mut to = None;
    for n in 1..=1000u32 {
        let candidate = archive.join(if n == 1 { file.clone() } else { format!("{stem}-{n}{ext}") });
        // Reserve the name: creating it fails if anything is there, so nothing is overwritten.
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => {
                to = Some((n, candidate));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err).with_context(|| format!("Cannot write {}", candidate.display())),
        }
    }
    let Some((n, to)) = to else { bail!("The archive already holds 1000 plans named {file}.") };
    let mut moved: Vec<PathBuf> = Vec::with_capacity(to_archive.len());
    if !to_archive.is_empty() {
        let base_name = if n == 1 { format!("{stem}.snapshot") } else { format!("{stem}-{n}.snapshot") };
        let mut holder = None;
        for k in 0..=100u32 {
            let candidate = archive.join(if k == 0 { base_name.clone() } else { format!("{base_name}-{k}") });
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    holder = Some(candidate);
                    break;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => {
                    let _ = fs::remove_file(&to);
                    return Err(err).with_context(|| format!("Cannot create {}", candidate.display()));
                }
            }
        }
        let Some(holder) = holder else {
            let _ = fs::remove_file(&to);
            bail!("Cannot reserve snapshot archive folder for {file}.");
        };
        for s in to_archive {
            let target = holder.join(s.file_name().unwrap_or_default());
            if let Err(err) = fs::rename(&s, &target) {
                let _ = fs::remove_file(&to);
                if moved.is_empty() {
                    let _ = fs::remove_dir(&holder);
                    return Err(err).with_context(|| format!("Cannot move snapshot {}", s.display()));
                }
                let done = moved.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
                return Err(err).with_context(|| {
                    format!(
                        "Cannot move snapshot {} (plan file was not moved; already moved snapshots: {done})",
                        s.display()
                    )
                });
            }
            moved.push(target);
        }
    }
    if let Err(err) = fs::rename(&from, &to) {
        let _ = fs::remove_file(&to);
        if moved.is_empty() {
            return Err(err).with_context(|| format!("Cannot move {} to {}", from.display(), to.display()));
        }
        let done = moved.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
        return Err(err).with_context(|| {
            format!(
                "Cannot move {} to {} (already moved snapshots: {done})",
                from.display(),
                to.display()
            )
        });
    }
    Ok(Archived { from, to, snapshot: moved.first().cloned(), snapshots: moved })
}
