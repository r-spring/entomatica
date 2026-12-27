//! Plan files (F72), plan-first mode (F78), worktree plan routing (F98), archive (F99), and
//! `may_open` coordinator steps (F119). Adapted from r-spring/entomatical (rev 1a7e7f0, GPL v3):
//! `src/plan.ts`, `src/plan-contract.ts`, `src/plan-helper.ts`, `hook/plan-folder.js`.
use crate::dag;
use crate::provider::{PERMISSIONS, PROVIDERS};
use crate::util::{fsx::read_capped as util_read_capped, hash::encode_lower_hex, path::{is_symlink_or_reparse, is_windows_reserved_name}, text::strip_bom};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::{BTreeMap, HashMap}, fmt::Write as _, fs, io::{ErrorKind, Read, Write as _}, path::{Component, Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};

pub type HashFn = fn(&[u8]) -> String;
pub type Values = BTreeMap<String, InputValue>;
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
pub const MOST_OPEN: u32 = 32;
pub const MOST_TOTAL: u32 = 1000;
pub const MOST_DEPTH: u32 = 8;
pub const MOST_RUNNING: u32 = 32;
pub const DEFAULT_DELEGATION: Delegation = Delegation { open: 4, total: 100, depth: 4, running: 4 };
pub const DEFAULT_REPLY: &str = "the commit id, what changed, and anything left undone";
const TOP: &[&str] = &["v", "name", "about", "review", "provider", "account", "model", "effort", "permission", "vars", "inputs", "reusable", "resources", "max_running", "steps"];
const STEP: &[&str] = &["id", "title", "goal", "source", "files", "avoid", "checks", "reply", "after", "each", "as", "provider", "account", "model", "effort", "permission", "resources", "reads", "may_open", "delegation"];
const LIMITS: &[&str] = &["open", "total", "depth", "running"];
const SUBDIRS: [&str; 2] = ["shared", "private"];
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Review { Checks, Model }
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InputValue { Text(String), List(Vec<String>) }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind { Text, List }
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    #[serde(rename = "type")] pub kind: InputKind, pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub default: Option<InputValue>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check { pub run: String, #[serde(default, skip_serializing_if = "Option::is_none")] pub what: Option<String> }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegation { pub open: u32, pub total: u32, pub depth: u32, pub running: u32 }
fn no(b: &bool) -> bool { !*b }

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub id: String, pub title: String, pub goal: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub source: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub avoid: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub checks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub reply: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub after: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub each: Option<String>,
    #[serde(rename = "as", skip_serializing_if = "Option::is_none")] pub as_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub permission: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub reads: Vec<String>,
    #[serde(skip_serializing_if = "no")] pub may_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub delegation: Option<Delegation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub v: u8, pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub about: Option<String>,
    pub review: Review,
    #[serde(skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub permission: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub vars: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub inputs: BTreeMap<String, Input>,
    #[serde(skip_serializing_if = "Option::is_none")] pub reusable: Option<bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub resources: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub max_running: Option<u32>,
    pub steps: Vec<Step>,
}

impl Plan {
    pub fn running(&self) -> u32 { self.max_running.unwrap_or(DEFAULT_RUNNING_STEPS) }
    pub fn capacities(&self) -> BTreeMap<String, u32> {
        let mut out = self.resources.clone();
        for r in self.steps.iter().flat_map(|s| &s.resources) { out.entry(r.clone()).or_insert(1); }
        out
    }
    pub fn input_files(&self) -> Vec<&str> {
        if self.v != 2 { return Vec::new(); }
        let mut out: Vec<&str> = self.steps.iter().flat_map(|s| s.source.iter().chain(&s.reads)).map(String::as_str).collect();
        out.sort_unstable(); out.dedup(); out
    }
}

// --- per-run setup choices ---
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub permission: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Setup {
    #[serde(skip_serializing_if = "Values::is_empty")] pub values: Values,
    pub defaults: Settings,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub steps: BTreeMap<String, Settings>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub order: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub after: BTreeMap<String, Vec<String>>,
}
impl Setup {
    fn choices(&self) -> Option<Setup> {
        let mut out = Setup { values: Values::new(), ..self.clone() };
        out.steps.retain(|_, s| *s != Settings::default());
        (out != Setup::default()).then_some(out)
    }
}
fn arrange(plan: &mut Plan, setup: &Setup) -> Result<(), Vec<String>> {
    let mut e = Errs::default();
    let places = std::iter::once(("For every step".to_owned(), &setup.defaults))
        .chain(setup.steps.iter().map(|(id, s)| (format!("Step \"{id}\""), s)));
    for (at, s) in places {
        for (name, val) in [("agent", &s.provider), ("account", &s.account), ("model", &s.model), ("effort", &s.effort), ("permission", &s.permission)] {
            let Some(v) = val.as_deref().filter(|v| !v.is_empty()) else { continue };
            if v.chars().count() > 200 || control(v, true) { e.push(format!("{at}: the {name} must be one line of up to 200 characters.")); }
            else if name == "agent" && !PROVIDERS.contains(&v) { e.push(format!("{at}: unknown agent \"{v}\". Use one of: {}.", PROVIDERS.join(", "))); }
            else if name == "permission" && !PERMISSIONS.contains(&v) { e.push(format!("{at}: unknown permission \"{v}\". Use one of: {}.", PERMISSIONS.join(", "))); }
        }
    }
    for id in setup.steps.keys().chain(setup.after.keys()).filter(|id| !plan.steps.iter().any(|s| s.id == id.as_str())) {
        e.push(format!("The plan has no step \"{id}\"."));
    }
    let place = |id: &str| setup.order.iter().position(|x| x == id);
    if !setup.order.is_empty() {
        if setup.order.len() == plan.steps.len() && plan.steps.iter().all(|s| place(&s.id).is_some()) { plan.steps.sort_by_key(|s| place(&s.id)); }
        else { e.push("The order must name every step of the plan once."); }
    }
    for s in &mut plan.steps { if let Some(after) = setup.after.get(&s.id) { s.after.clone_from(after); } }
    if e.0.is_empty() && !(setup.order.is_empty() && setup.after.is_empty()) {
        let tasks: Vec<dag::Task> = plan.steps.iter().map(|s| dag::Task { id: s.id.clone(), after: s.after.clone(), needs: Vec::new() }).collect();
        match dag::Dag::new(&tasks, &BTreeMap::new()) {
            Ok(d) => { let ord: Vec<String> = d.order().into_iter().map(str::to_owned).collect(); plan.steps.sort_by_key(|s| ord.iter().position(|x| x == &s.id)); }
            Err(err) => e.push(err.to_string()),
        }
    }
    if e.0.is_empty() { Ok(()) } else { Err(e.0) }
}
fn settle(plan: &Plan, step: &Step, setup: Option<&Setup>) -> Settings {
    let none = Settings::default();
    let (chosen, general) = (setup.and_then(|s| s.steps.get(&step.id)).unwrap_or(&none), setup.map_or(&none, |s| &s.defaults));
    let agent = |s: &Settings| s.provider.clone().filter(|p| !p.is_empty());
    let provider = agent(chosen).or_else(|| step.provider.clone()).or_else(|| agent(general)).or_else(|| plan.provider.clone());
    let places = [
        (provider.clone(), chosen.clone()),
        (step.provider.clone().or_else(|| plan.provider.clone()).or_else(|| agent(general)),
         Settings { provider: None, account: step.account.clone(), model: step.model.clone(), effort: step.effort.clone(), permission: step.permission.clone() }),
        (agent(general).or_else(|| plan.provider.clone()), general.clone()),
        (plan.provider.clone().or_else(|| agent(general)),
         Settings { provider: None, account: plan.account.clone(), model: plan.model.clone(), effort: plan.effort.clone(), permission: plan.permission.clone() }),
    ];
    let first = |of: fn(&Settings) -> &Option<String>| places.iter().find_map(|(_, s)| of(s).clone()).filter(|v| !v.is_empty());
    let its_own = |of: fn(&Settings) -> &Option<String>| places.iter().filter(|(o, _)| o.is_none() || *o == provider).find_map(|(_, s)| of(s).clone()).filter(|v| !v.is_empty());
    Settings { account: its_own(|s| &s.account), model: its_own(|s| &s.model), effort: its_own(|s| &s.effort), permission: first(|s| &s.permission), provider }
}
// --- small checks & placeholders ---
/// What a text of a plan may not hold. On one line that is every control character, a tab too, as the
/// board has it for a title, a setting or a check: what it refuses there stops a run halfway.
fn control(s: &str, one_line: bool) -> bool {
    s.chars().any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}') || (one_line && c.is_control()))
}
fn is_id(s: &str, most: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= most && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
fn is_var(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 40 && (b[0].is_ascii_alphabetic() || b[0] == b'_') && b.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}
fn blocked_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".entomatica") || name.eq_ignore_ascii_case(".entomatical")
}
pub fn safe_rel(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.starts_with('/')
        && !s.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '[' | ']' | '{' | '}' | '"' | '<' | '>' | '|'))
        && s.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.ends_with('.') && !p.ends_with(' ') && !blocked_dir(p) && !is_windows_reserved_name(p))
}
pub fn plan_slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(40));
    for c in name.chars() {
        if out.len() >= 40 { break; }
        if c.is_ascii_alphanumeric() { out.push(c.to_ascii_lowercase()); } else if !out.is_empty() && !out.ends_with('-') { out.push('-'); }
    }
    while out.ends_with('-') { out.pop(); }
    if out.is_empty() { out.push_str("plan"); } else if is_windows_reserved_name(&out) { out.push_str("-plan"); }
    out
}

fn scan_vars<'a>(mut rest: &'a str, mut on_literal: impl FnMut(&'a str), mut on_var: impl FnMut(&'a str, &'a str)) {
    while let Some(open) = rest.find("{{") {
        let inner = &rest[open + 2..];
        match inner.find("}}") {
            Some(close) if is_var(inner[..close].trim()) => {
                on_literal(&rest[..open]);
                on_var(inner[..close].trim(), &rest[open..open + close + 4]);
                rest = &inner[close + 2..];
            }
            _ => { on_literal(&rest[..open + 2]); rest = inner; }
        }
    }
    on_literal(rest);
}
fn fill(text: &str, mut put: impl FnMut(&str, &mut String) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let inner = &rest[open + 2..];
        match inner.find("}}") {
            Some(close) if is_var(inner[..close].trim()) => {
                out.push_str(&rest[..open]);
                if !put(inner[..close].trim(), &mut out) { out.push_str(&rest[open..open + close + 4]); }
                rest = &inner[close + 2..];
            }
            _ => { out.push_str(&rest[..open + 2]); rest = inner; }
        }
    }
    out.push_str(rest);
    out
}
fn placeholders(text: &str, names: &mut Vec<String>) {
    scan_vars(text, |_| {}, |n, _| if !names.iter().any(|x| x == n) { names.push(n.to_owned()); });
}
pub fn items(text: &str) -> Vec<&str> {
    let split: Vec<&str> = if text.contains([';', '\n']) { text.split([';', '\r', '\n']).collect() } else { text.split(|c: char| c.is_whitespace() || c == ',').collect() };
    split.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}
pub fn item_name<'a>(each: &'a str, as_name: Option<&'a str>) -> &'a str {
    match as_name { Some(a) => a, None if each.len() > 1 && each.ends_with('s') => &each[..each.len() - 1], None => "item" }
}

// --- validation ---
#[derive(Default)]
struct Errs(Vec<String>);
impl Errs {
    fn push(&mut self, s: impl Into<String>) { self.0.push(s.into()); }
    fn check_text(&mut self, v: &Value, at: &str, cap: usize, non_empty: bool, one_line: bool) -> Option<String> {
        match v.as_str() {
            Some(s) if !non_empty || !s.trim().is_empty() => {
                if s.chars().count() > cap { self.push(format!("{at} is longer than {cap} characters.")); None }
                else if control(s, one_line) { self.push(format!("{at} must be {}plain text.", if one_line { "one line of " } else { "" })); None }
                else { Some(s.to_owned()) }
            }
            _ => { self.push(format!("{at} must be text{}.", if non_empty { " and not empty" } else { "" })); None }
        }
    }
    fn number(&mut self, v: Option<&Value>, at: &str, low: u32, high: u32) -> Option<u32> {
        match v?.as_u64() {
            Some(n) if n >= u64::from(low) && n <= u64::from(high) => Some(n as u32),
            _ => { self.push(format!("{at} must be a whole number from {low} to {high}.")); None }
        }
    }
}
struct Obj<'a> { map: &'a Map<String, Value>, prefix: &'a str }
impl<'a> Obj<'a> {
    fn label(&self, k: &str) -> String { format!("{}\"{k}\"", self.prefix) }
    fn unknown(&self, e: &mut Errs, allowed: &[&str], at: &str) {
        for k in self.map.keys().filter(|k| !allowed.contains(&k.as_str())) { e.push(format!("Unknown field \"{k}\" {at}. Allowed: {}.", allowed.join(", "))); }
    }
    fn req_text(&self, e: &mut Errs, k: &str, cap: usize, one_line: bool) -> String {
        let at = self.label(k);
        match self.map.get(k) { None => { e.push(format!("{at} is missing.")); String::new() } Some(v) => e.check_text(v, &at, cap, true, one_line).unwrap_or_default() }
    }
    fn opt_text(&self, e: &mut Errs, k: &str, cap: usize, non_empty: bool, one_line: bool) -> Option<String> {
        e.check_text(self.map.get(k)?, &self.label(k), cap, non_empty, one_line)
    }
    fn agent(&self, e: &mut Errs) -> Option<String> {
        let given = self.opt_text(e, "provider", 200, true, true)?;
        if PROVIDERS.contains(&given.as_str()) { return Some(given); }
        e.push(format!("{} must be one of: {}.", self.label("provider"), PROVIDERS.join(", ")));
        None
    }
    fn settings(&self, e: &mut Errs) -> [Option<String>; 4] {
        let account = self.opt_text(e, "account", 200, true, true);
        let model = self.opt_text(e, "model", 200, true, true);
        let effort = self.opt_text(e, "effort", 200, true, true);
        let permission = self.opt_text(e, "permission", 200, true, true).and_then(|p| {
            if PERMISSIONS.contains(&p.as_str()) {
                Some(p)
            } else {
                e.push(format!("{} must be one of: {}.", self.label("permission"), PERMISSIONS.join(", ")));
                None
            }
        });
        [account, model, effort, permission]
    }
    fn list(&self, e: &mut Errs, k: &str) -> Vec<String> {
        let Some(v) = self.map.get(k) else { return Vec::new() };
        match v.as_array().filter(|a| a.len() <= 20 && a.iter().all(|x| x.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 200 && !control(s, true)))) {
            Some(a) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            None => { e.push(format!("{} must be a list of up to 20 names or paths, each one line.", self.label(k))); Vec::new() }
        }
    }
    fn flag(&self, e: &mut Errs, k: &str) -> Option<bool> {
        let b = self.map.get(k)?.as_bool();
        if b.is_none() { e.push(format!("{} must be true or false.", self.label(k))); }
        b
    }
    fn number(&self, e: &mut Errs, k: &str, low: u32, high: u32) -> Option<u32> { e.number(self.map.get(k), &self.label(k), low, high) }
}

fn value_ok(kind: InputKind, v: &InputValue) -> bool {
    let ok = |s: &str| s.chars().count() <= VAR_CAP && !control(s, false);
    match (kind, v) { (InputKind::Text, InputValue::Text(s)) => ok(s), (InputKind::List, InputValue::List(l)) => l.len() <= MAX_EACH && l.iter().all(|s| ok(s) && !s.trim().is_empty()), _ => false }
}
fn input_value(v: &Value) -> Option<InputValue> {
    match v { Value::String(s) => Some(InputValue::Text(s.clone())), Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>().map(InputValue::List), _ => None }
}
pub fn parse(text: &str) -> Result<Plan, Vec<String>> {
    validate(&serde_json::from_str::<Value>(strip_bom(text)).map_err(|e| vec![format!("The plan is not valid JSON ({e}).")])?)
}

pub fn validate(raw: &Value) -> Result<Plan, Vec<String>> {
    let Some(r) = raw.as_object() else { return Err(vec!["A plan file is one JSON object: { \"v\": 1, \"name\": ..., \"review\": ..., \"steps\": [ ... ] }.".into()]); };
    let (top, mut e) = (Obj { map: r, prefix: "" }, Errs::default());
    top.unknown(&mut e, TOP, "at the top");
    let v: u8 = match r.get("v").and_then(Value::as_u64) { Some(1) => 1, Some(2) => 2, _ => { e.push("\"v\" must be 1 or 2."); 0 } };
    let (name, about) = (top.req_text(&mut e, "name", 60, true), top.opt_text(&mut e, "about", 300, false, true));
    let review = match r.get("review").and_then(Value::as_str) {
        Some("checks") => Review::Checks, Some("model") => Review::Model,
        _ => { e.push("\"review\" must be \"checks\" (a step is accepted when its checks pass) or \"model\" (a reviewer model also reads its changes)."); Review::Checks }
    };
    let (provider, [account, model, effort, permission]) = (top.agent(&mut e), top.settings(&mut e));
    let mut vars = BTreeMap::new();
    if let Some(rv) = r.get("vars") {
        match rv.as_object() {
            _ if v == 2 => e.push("v2 uses typed inputs instead of vars."),
            None => e.push("\"vars\" must be an object of texts, for example { \"features\": \"F14 F23\" }."),
            Some(o) => for (k, x) in o {
                match x.as_str() {
                    _ if !is_var(k) => e.push(format!("Variable \"{k}\" must be a name of letters, digits and _.")),
                    Some(s) if s.chars().count() <= VAR_CAP && !control(s, false) => { vars.insert(k.clone(), s.to_owned()); }
                    _ => e.push(format!("Variable \"{k}\" must be text of up to {VAR_CAP} characters.")),
                }
            },
        }
    }
    let mut inputs = BTreeMap::new();
    if let Some(ri) = r.get("inputs") {
        match ri.as_object() {
            _ if v == 1 => e.push("\"inputs\" requires v: 2."),
            None => e.push("\"inputs\" must be an object of typed input definitions."),
            Some(o) => for (k, d) in o {
                let def = d.as_object().filter(|d| d.keys().all(|f| matches!(f.as_str(), "type" | "required" | "default")));
                let kind = def.and_then(|d| match d.get("type").and_then(Value::as_str) { Some("text") => Some(InputKind::Text), Some("list") => Some(InputKind::List), _ => None });
                let required = def.and_then(|d| d.get("required")).and_then(Value::as_bool);
                let (true, Some(def), Some(kind), Some(required)) = (is_var(k), def, kind, required) else {
                    e.push(format!("Input \"{k}\" must be {{ \"type\": \"text\" | \"list\", \"required\": true | false, \"default\"?: ... }}.")); continue;
                };
                let default = def.get("default").and_then(|x| {
                    let ok = input_value(x).filter(|val| value_ok(kind, val));
                    if ok.is_none() { e.push(format!("Input \"{k}\" has a default that is not a valid {}.", if kind == InputKind::List { "list of up to 20 nonblank texts" } else { "text" })); }
                    ok
                });
                inputs.insert(k.clone(), Input { kind, required, default });
            },
        }
    }
    let reusable = top.flag(&mut e, "reusable");
    if v == 1 && r.contains_key("reusable") { e.push("\"reusable\" requires v: 2."); }
    if v == 2 {
        if reusable.is_none() && !r.contains_key("reusable") { e.push("v2 requires an explicit \"reusable\": true or false."); }
        if !r.contains_key("permission") { e.push("v2 requires an explicit worker \"permission\"."); }
    }
    let mut resources = BTreeMap::new();
    if let Some(rr) = r.get("resources") {
        match rr.as_object() {
            None => e.push("\"resources\" must be an object of capacities, for example { \"gpu\": 1, \"build\": 2 }."),
            Some(o) => for (k, x) in o {
                if !is_id(k, 40) { e.push(format!("Resource \"{k}\" must be lowercase letters, digits and -, up to 40 characters.")); }
                else if let Some(n) = e.number(Some(x), &format!("Resource \"{k}\""), 1, MOST_CAPACITY) { resources.insert(k.clone(), n); }
            },
        }
    }
    let max_running = top.number(&mut e, "max_running", 1, MOST_RUNNING_STEPS);
    let Some(raw_steps) = r.get("steps").and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= MAX_STEPS) else {
        e.push(format!("\"steps\" must be a list of 1 to {MAX_STEPS} steps.")); return Err(e.0);
    };
    let known: Vec<&str> = vars.keys().chain(inputs.keys()).map(String::as_str).collect();
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (i, raw_s) in raw_steps.iter().enumerate() { if let Some(step) = validate_step(i, raw_s, v, review, &known, &steps, &mut e) { steps.push(step); } }
    if e.0.is_empty() {
        let mut caps = resources.clone();
        for r in steps.iter().flat_map(|s| &s.resources) { caps.entry(r.clone()).or_insert(1); }
        let tasks: Vec<dag::Task> = steps.iter().map(|s| dag::Task { id: s.id.clone(), after: s.after.clone(), needs: s.resources.clone() }).collect();
        if let Err(err) = dag::Dag::new(&tasks, &caps) { e.push(err.to_string()); }
    }
    if !e.0.is_empty() { return Err(e.0); }
    Ok(Plan { v, name, about, review, provider, account, model, effort, permission, vars, inputs, reusable, resources, max_running, steps })
}
fn validate_step(i: usize, raw_s: &Value, v: u8, review: Review, known: &[&str], seen: &[Step], e: &mut Errs) -> Option<Step> {
    let Some(s) = raw_s.as_object() else { e.push(format!("Step {} must be an object.", i + 1)); return None; };
    let at = match s.get("id").and_then(Value::as_str) { Some(id) if !id.is_empty() => format!("Step \"{id}\""), _ => format!("Step {}", i + 1) };
    let prefix = format!("{at} ");
    let so = Obj { map: s, prefix: &prefix };
    so.unknown(e, STEP, &format!("in {at}"));
    let id = s.get("id").and_then(Value::as_str).unwrap_or("");
    if !is_id(id, 30) { e.push(format!("{at}: \"id\" must be lowercase letters, digits and -, up to 30 characters.")); }
    else if seen.iter().any(|x| x.id == id) { e.push(format!("{at}: the id is used twice.")); }
    let (title, goal) = (so.req_text(e, "title", 80, true), so.req_text(e, "goal", 4000, false));
    let (source, reply) = (so.opt_text(e, "source", 300, true, true), so.opt_text(e, "reply", 500, false, false));
    let [files, avoid, checks, after, reads, step_resources] = ["files", "avoid", "checks", "after", "reads", "resources"].map(|k| so.list(e, k));
    for res in step_resources.iter().filter(|r| !is_id(r, 40)) { e.push(format!("{at}: resource \"{res}\" must be lowercase letters, digits and -, up to 40 characters.")); }
    let (each, as_name) = (so.opt_text(e, "each", 40, true, true), so.opt_text(e, "as", 40, true, true));
    if let Some(each) = &each {
        if !known.contains(&each.as_str()) { e.push(format!("{at}: \"each\" must name one of the plan's {} ({}).", if v == 2 { "inputs" } else { "variables" }, if known.is_empty() { "none".to_owned() } else { known.join(", ") })); }
    }
    if let Some(a) = &as_name {
        if each.is_none() { e.push(format!("{at}: \"as\" needs \"each\".")); } else if !is_var(a) { e.push(format!("{at}: \"as\" must be a variable name.")); }
    }
    if review == Review::Checks && checks.is_empty() { e.push(format!("{at} names no checks. With \"review\": \"checks\" a step is accepted only when its checks pass, so every step needs one from .entomatica/checks.json.")); }
    if v == 1 && !reads.is_empty() { e.push(format!("{at}: \"reads\" requires v: 2.")); }
    if v == 2 {
        for f in source.iter().chain(&reads).filter(|f| f.contains("{{") || !safe_rel(f)) {
            e.push(format!("{at}: input file \"{f}\" must be a fixed, safe repository-relative path (no placeholders, no .., no globs)."));
        }
    }
    let may_open = so.flag(e, "may_open").unwrap_or(false);
    let delegation = validate_delegation(s.get("delegation"), may_open, &at, e);
    let mut used = Vec::new();
    for t in [&title, &goal].into_iter().chain(source.iter()).chain(reply.iter()).chain(&files).chain(&avoid) { placeholders(t, &mut used); }
    let iname = each.as_deref().map(|x| item_name(x, as_name.as_deref()));
    for n in used.into_iter().filter(|n| !known.contains(&n.as_str()) && iname != Some(n.as_str()) && !(each.is_some() && n == "item")) { e.push(format!("{at}: unknown variable {{{{{n}}}}}.")); }
    let (provider, [account, model, effort, permission]) = (so.agent(e), so.settings(e));
    Some(Step { id: id.to_owned(), title, goal, source, files, avoid, checks, reply, after, each, as_name, provider, account, model, effort, permission, resources: step_resources, reads, may_open, delegation })
}
fn validate_delegation(raw: Option<&Value>, may_open: bool, at: &str, e: &mut Errs) -> Option<Delegation> {
    let Some(val) = raw else { return may_open.then_some(DEFAULT_DELEGATION); };
    if !may_open { e.push(format!("{at}: \"delegation\" is only for a step with \"may_open\": true.")); return None; }
    let Some(d) = val.as_object() else { e.push(format!("{at} \"delegation\" must be {{ \"open\", \"total\", \"depth\", \"running\" }}.")); return None; };
    Obj { map: d, prefix: "" }.unknown(e, LIMITS, &format!("in {at} \"delegation\""));
    let dl = DEFAULT_DELEGATION;
    let [open, total, depth, running] = [("open", MOST_OPEN, dl.open), ("total", MOST_TOTAL, dl.total), ("depth", MOST_DEPTH, dl.depth), ("running", MOST_RUNNING, dl.running)]
        .map(|(k, hi, dflt)| if d.contains_key(k) { e.number(d.get(k), &format!("{at} \"delegation.{k}\""), 1, hi) } else { Some(dflt) });
    match (open, total, depth, running) {
        (Some(open), Some(total), Some(depth), Some(running)) if open <= total && running <= open => Some(Delegation { open, total, depth, running }),
        (Some(_), Some(_), Some(_), Some(_)) => { e.push(format!("{at} \"delegation\" needs running <= open <= total.")); None }
        _ => None,
    }
}

pub fn to_json(plan: &Plan) -> String { serde_json::to_string_pretty(plan).expect("a plan is plain data") }
// --- expansion & launch specs ---
#[derive(Clone, Debug)]
struct Card { key: String, step: usize, item: Option<String>, title: String, goal: String, source: Option<String>, files: Vec<String>, avoid: Vec<String>, reply: String, after: Vec<String> }

fn effective_values(plan: &Plan, given: &Values, e: &mut Errs) -> Values {
    let mut out = Values::new();
    if plan.v == 1 {
        for (k, x) in &plan.vars { out.insert(k.clone(), InputValue::Text(x.clone())); }
        for (k, x) in given {
            if !plan.vars.contains_key(k) { e.push(format!("The plan has no variable \"{k}\".")); }
            else if value_ok(InputKind::Text, x) { out.insert(k.clone(), x.clone()); }
            else { e.push(format!("Variable \"{k}\" must be text of up to {VAR_CAP} characters.")); }
        }
        return out;
    }
    for k in given.keys().filter(|k| !plan.inputs.contains_key(*k)) { e.push(format!("The plan has no input \"{k}\".")); }
    for (k, def) in &plan.inputs {
        let x = given.get(k).or(def.default.as_ref()).cloned().unwrap_or(match def.kind { InputKind::Text => InputValue::Text(String::new()), InputKind::List => InputValue::List(Vec::new()) });
        let x = match (def.kind, x) { (InputKind::List, InputValue::Text(t)) => InputValue::List(items(&t).into_iter().map(str::to_owned).collect()), (_, x) => x };
        let empty = match &x { InputValue::Text(s) => s.trim().is_empty(), InputValue::List(l) => l.is_empty() };
        if !value_ok(def.kind, &x) { e.push(format!("Input \"{k}\" must be {}.", if def.kind == InputKind::List { "a list of up to 20 nonblank texts" } else { "text of up to 2000 characters" })); }
        else if def.required && empty { e.push(format!("Required input \"{k}\" is empty.")); }
        else { out.insert(k.clone(), x); }
    }
    out
}
fn substitute(text: &str, values: &Values, item: Option<(&str, &str)>, misuse: &mut Option<String>) -> String {
    fill(text, |n, out| {
        if let Some((name, it)) = item { if n == name || n == "item" { out.push_str(it); return true; } }
        match values.get(n) { Some(InputValue::Text(t)) => { out.push_str(t); true } Some(InputValue::List(_)) => { misuse.get_or_insert_with(|| n.to_owned()); false } None => false }
    })
}
fn expand(plan: &Plan, values: &Values) -> Result<Vec<Card>, Vec<String>> {
    let (mut e, mut cards, mut keys_of) = (Errs::default(), Vec::new(), HashMap::<&str, Vec<String>>::new());
    for (si, s) in plan.steps.iter().enumerate() {
        let entries: Vec<Option<&str>> = match s.each.as_deref().map(|x| values.get(x)) {
            None => vec![None], Some(Some(InputValue::List(l))) => l.iter().map(|x| Some(x.as_str())).collect(),
            Some(Some(InputValue::Text(t))) => items(t).into_iter().map(Some).collect(), Some(None) => Vec::new(),
        };
        if entries.is_empty() { e.push(format!("Step \"{}\": its each list is empty.", s.id)); continue; }
        if entries.len() > MAX_EACH { e.push(format!("Step \"{}\": its each list has {} items; at most {MAX_EACH}.", s.id, entries.len())); continue; }
        let (iname, mut keys) = (s.each.as_deref().map(|x| item_name(x, s.as_name.as_deref())), Vec::with_capacity(entries.len()));
        for (i, item) in entries.into_iter().enumerate() {
            let (pair, mut misuse) = (item.and_then(|it| iname.map(|n| (n, it))), None);
            let mut sub = |t: &str| substitute(t, values, pair, &mut misuse);
            let (title, goal, source, reply) = (sub(&s.title).trim().to_owned(), sub(&s.goal), s.source.as_deref().map(&mut sub), sub(s.reply.as_deref().unwrap_or(DEFAULT_REPLY)));
            let (files, avoid): (Vec<_>, Vec<_>) = (s.files.iter().map(|x| sub(x)).collect(), s.avoid.iter().map(|x| sub(x)).collect());
            if let Some(n) = misuse { e.push(format!("Step \"{}\": list input {{{{{n}}}}} can only be used through each.", s.id)); }
            if title.is_empty() || title.chars().count() > 120 || control(&title, true) { e.push(format!("Step \"{}\": the title must be one line of up to 120 characters once its variables are filled in.", s.id)); }
            if goal.trim().is_empty() { e.push(format!("Step \"{}\": the goal is empty once its variables are filled in.", s.id)); }
            if goal.chars().count() > 4000 || control(&goal, false) { e.push(format!("Step \"{}\": the goal is longer than 4000 characters once its variables are filled in.", s.id)); }
            if let Some(src) = &source { if !safe_rel(src) { e.push(format!("Step \"{}\": source \"{src}\" must be a safe repository-relative path.", s.id)); } }
            if files.iter().chain(&avoid).any(|x| x.len() > 200 || control(x, true)) { e.push(format!("Step \"{}\": files and avoid must stay one line of up to 200 characters once filled in.", s.id)); }
            let key = if item.is_some() { format!("{}[{}]", s.id, i + 1) } else { s.id.clone() };
            keys.push(key.clone());
            cards.push(Card { key, step: si, item: item.map(str::to_owned), title, goal, source, files, avoid, reply, after: Vec::new() });
        }
        keys_of.insert(s.id.as_str(), keys);
    }
    if cards.len() > MAX_CARDS { e.push(format!("This plan makes {} cards; a run may have at most {MAX_CARDS}.", cards.len())); }
    if !e.0.is_empty() { return Err(e.0); }
    for c in &mut cards { c.after = plan.steps[c.step].after.iter().flat_map(|a| keys_of.get(a.as_str()).cloned().unwrap_or_default()).collect(); }
    Ok(cards)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PinnedCheck { pub name: String, pub run: String }
#[derive(Clone, Debug, Serialize)]
pub struct LaunchSpec {
    pub key: String, pub step: String, #[serde(skip_serializing_if = "Option::is_none")] pub item: Option<String>,
    pub title: String, pub prompt: String, pub after: Vec<String>, pub checks: Vec<PinnedCheck>, pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub permission: Option<String>,
    pub may_open: bool, #[serde(skip_serializing_if = "Option::is_none")] pub delegation: Option<Delegation>,
}

fn prompt(plan: &Plan, cards: &[Card], i: usize, titles: &HashMap<&str, &str>, checks: &Checks, inputs: Option<&Path>) -> String {
    let (c, s, mut out) = (&cards[i], &plan.steps[cards[i].step], String::with_capacity(cards[i].goal.len() + 600));
    let _ = write!(out, "Step {} of {} of plan \"{}\".", i + 1, cards.len(), plan.name);
    let before: Vec<&str> = c.after.iter().filter_map(|k| titles.get(k.as_str()).copied()).collect();
    if !before.is_empty() { let _ = write!(out, " It starts after: \"{}\".", before.join("\", \"")); }
    let _ = write!(out, "\n\nGoal:\n{}", c.goal.trim());
    let show_path = |r: &String| inputs.map_or_else(|| r.clone(), |d| d.join(r).display().to_string());
    if let Some(src) = &c.source { let _ = write!(out, "\n\nThe full task is written down: read {} before you start, and follow it.", show_path(src)); }
    if plan.v == 2 && !s.reads.is_empty() { let _ = write!(out, "\nApproved copies of the files it reads: {}.", s.reads.iter().map(show_path).collect::<Vec<_>>().join(", ")); }
    let _ = writeln!(out, "\n\nWork in: {}.", if c.files.is_empty() { "the files the goal needs".to_owned() } else { c.files.join(", ") });
    let _ = writeln!(out, "Do not touch: {}push, merge into main, or change settings, AGENTS.md or CLAUDE.md.", if c.avoid.is_empty() { "never ".to_owned() } else { format!("{}. Also never ", c.avoid.join(", ")) });
    if !s.checks.is_empty() {
        let list = s.checks.iter().map(|n| format!("{n} ({})", checks.get(n).map_or("?", |x| x.run.as_str()))).collect::<Vec<_>>().join(", ");
        let _ = writeln!(out, "When you finish, the board runs these checks in your worktree: {list}. It sends failures back.");
    }
    if let (true, Some(d)) = (s.may_open, s.delegation) {
        let _ = writeln!(out, "You may open your own tasks for parts of this step, within these limits: {} open at once, {} in all, {} level{} deep, {} running at once. Accept or cancel each one before your last reply.",
            d.open, d.total, d.depth, if d.depth == 1 { "" } else { "s" }, d.running);
    }
    let _ = write!(out, "Commit your work on this branch before you finish.\nNobody can answer questions while you work. If something blocks you, stop and say what blocked you in your last reply.\nYour last reply must contain: {}.", c.reply.trim().trim_end_matches('.'));
    out
}
fn specs(plan: &Plan, setup: Option<&Setup>, cards: &[Card], checks: &Checks, inputs: Option<&Path>) -> Vec<LaunchSpec> {
    let titles: HashMap<&str, &str> = cards.iter().map(|c| (c.key.as_str(), c.title.as_str())).collect();
    cards.iter().enumerate().map(|(i, c)| {
        let (s, start) = (&plan.steps[c.step], settle(plan, &plan.steps[c.step], setup));
        LaunchSpec {
            key: c.key.clone(), step: s.id.clone(), item: c.item.clone(), title: c.title.clone(),
            prompt: prompt(plan, cards, i, &titles, checks, inputs), after: c.after.clone(),
            checks: s.checks.iter().filter_map(|n| checks.get(n).map(|x| PinnedCheck { name: n.clone(), run: x.run.clone() })).collect(),
            resources: s.resources.clone(), provider: start.provider, account: start.account,
            model: start.model, effort: start.effort, permission: start.permission, may_open: s.may_open, delegation: s.delegation,
        }
    }).collect()
}
pub fn schedule(specs: &[LaunchSpec], capacities: &BTreeMap<String, u32>) -> Result<dag::Dag, dag::Error> {
    dag::Dag::new(&specs.iter().map(|s| dag::Task { id: s.key.clone(), after: s.after.clone(), needs: s.resources.clone() }).collect::<Vec<_>>(), capacities)
}
fn prepare_run(rel: &str, plan: &mut Plan, given: &Values, setup: Option<&Setup>, resolve_checks: impl FnOnce(&Plan) -> Result<Checks, Vec<String>>, inputs_dir: Option<&Path>) -> Result<(Values, Checks, Vec<LaunchSpec>, Vec<String>, Vec<Vec<String>>, BTreeMap<String, u32>)> {
    let mut e = Errs::default();
    let values = effective_values(plan, given, &mut e);
    if !e.0.is_empty() { return Err(invalid(rel, e.0)); }
    if let Some(setup) = setup { arrange(plan, setup).map_err(|x| invalid(rel, x))?; }
    let cards = expand(plan, &values).map_err(|x| invalid(rel, x))?;
    let checks = resolve_checks(plan).map_err(|x| invalid(rel, x))?;
    let specs = specs(plan, setup, &cards, &checks, inputs_dir);
    let capacities = plan.capacities();
    let d = schedule(&specs, &capacities).map_err(|x| invalid(rel, vec![x.to_string()]))?;
    let order = d.order().into_iter().map(str::to_owned).collect();
    let waves = d.waves(plan.running() as usize).into_iter().map(|w| w.into_iter().map(str::to_owned).collect()).collect();
    Ok((values, checks, specs, order, waves, capacities))
}
// --- files and folders ---
pub fn plans_dir(project: &Path) -> PathBuf { project.join(".entomatica").join("plans") }
fn real_dirs(root: &Path, parts: &[&str], create: bool) -> Result<PathBuf> {
    let mut at = root.to_path_buf();
    for part in parts {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() && !is_symlink_or_reparse(&at) => {}
            Ok(_) => bail!("{} is not an ordinary folder (a link or a file), so nothing is written through it.", at.display()),
            Err(e) if e.kind() == ErrorKind::NotFound && create => match fs::create_dir(&at) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => { let m = fs::symlink_metadata(&at)?; ensure!(m.is_dir() && !is_symlink_or_reparse(&at), "{} is not an ordinary folder.", at.display()); }
                Err(e) => return Err(e).with_context(|| format!("Cannot create {}", at.display())),
            },
            Err(e) => return Err(e).with_context(|| format!("Cannot read {}", at.display())),
        }
    }
    ensure!(fs::canonicalize(&at)?.starts_with(&fs::canonicalize(root).with_context(|| format!("Cannot read {}", root.display()))?), "{} leads outside {}.", at.display(), root.display());
    Ok(at)
}
fn split_name(name: &str) -> Result<(Option<&'static str>, String)> {
    let norm = name.replace('\\', "/");
    ensure!(!norm.starts_with('/') && !Path::new(name).is_absolute() && !norm.contains(':'), "Plan path {name} must be relative to the main checkout, not absolute.");
    fn strip<'a>(s: &'a str, p: &str) -> Option<&'a str> { (s.len() >= p.len() && s.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())).then(|| &s[p.len()..]) }
    let mut rest = norm.as_str();
    if let Some(after) = strip(rest, ".entomatica/") { rest = strip(after, "plans/").with_context(|| format!("Plan path {name} must be under .entomatica/plans/."))?; }
    ensure!(safe_rel(rest), "Plan path {name} is not a safe relative path.");
    let (sub, file) = match rest.split_once('/') {
        None => (None, rest),
        Some((dir, file)) => (Some(*SUBDIRS.iter().find(|s| s.eq_ignore_ascii_case(dir)).with_context(|| format!("Plan path {name} must be in shared/ or private/ of .entomatica/plans."))?), file),
    };
    let low = file.to_ascii_lowercase();
    ensure!(!file.is_empty() && !file.contains('/') && safe_rel(file) && file.len() <= 100 && low.ends_with(".json") && low != "checks.json",
        "Plan file name {file} must be one name ending in .json (for example fix-tests.plan.json).");
    Ok((sub, file.to_owned()))
}
pub fn resolve_plan_write_path(project: &Path, worktree: Option<&Path>, rel_name: &str) -> Result<PathBuf> {
    if let Some(wt) = worktree {
        let (rp, real) = (fs::canonicalize(project).with_context(|| format!("Cannot read project {}", project.display()))?, fs::canonicalize(wt).with_context(|| format!("Cannot read worktree {}", wt.display()))?);
        if real != rp {
            let base = fs::canonicalize(project.join(".entomatica").join("worktrees")).context("The project has no .entomatica/worktrees folder")?;
            let valid = real.strip_prefix(&base).ok().is_some_and(|r| matches!(r.components().next(), Some(Component::Normal(_))));
            ensure!(valid && base.starts_with(&rp), "{} is not one of this project's worktrees (.entomatica/worktrees/<N>).", wt.display());
        }
    }
    let (sub, file) = split_name(rel_name)?;
    let target = real_dirs(project, &[".entomatica", "plans", sub.unwrap_or("shared")], true)?.join(&file);
    if let Ok(m) = fs::symlink_metadata(&target) { ensure!(m.is_file() && !is_symlink_or_reparse(&target), "{} exists and is not an ordinary file.", target.display()); }
    Ok(target)
}
pub fn save_plan(project: &Path, worktree: Option<&Path>, rel_name: &str, plan: &Plan) -> Result<PathBuf> {
    let target = resolve_plan_write_path(project, worktree, rel_name)?;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&target).with_context(|| format!("Cannot write {}. A plan by that name may exist; choose another name", target.display()))?;
    f.write_all(to_json(plan).as_bytes())?; f.write_all(b"\n")?;
    Ok(target)
}
fn locate(project: &Path, name: &str) -> Result<(String, PathBuf)> {
    let (sub, file) = split_name(name)?;
    let one = [sub.unwrap_or("shared")];
    for s in if sub.is_some() { &one[..] } else { &SUBDIRS[..] } {
        let Ok(dir) = real_dirs(project, &[".entomatica", "plans", s], false) else { continue };
        let path = dir.join(&file);
        if let Ok(m) = fs::symlink_metadata(&path) {
            ensure!(m.is_file() && !is_symlink_or_reparse(&path), "{} is not an ordinary file.", path.display());
            return Ok((format!("{s}/{file}"), path));
        }
    }
    bail!("There is no plan {name} in .entomatica/plans/shared or .entomatica/plans/private.")
}
fn read_bounded(path: &Path, cap: u64, what: &str) -> Result<Vec<u8>> {
    let len = fs::metadata(path).with_context(|| format!("Cannot read {what} {}", path.display()))?.len();
    ensure!(len <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
    let buf = util_read_capped(path, (cap as usize).saturating_add(1)).with_context(|| format!("Cannot read {what} {}", path.display()))?;
    ensure!(buf.len() as u64 <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
    Ok(buf)
}

/// Streaming FIPS 180-4 SHA-256 hasher so large v2 input files (up to 50 MiB) never need whole-file
/// RAM buffers during preview, approval copy, or snapshot verification.
struct StreamSha256 { h: [u32; 8], buf: [u8; 64], used: usize, total: u64 }
impl StreamSha256 {
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    fn new() -> Self {
        Self {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0u8; 64], used: 0, total: 0,
        }
    }
    fn compress(h: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() { w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]); }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = hh.wrapping_add(s1).wrapping_add((e & f) ^ ((!e) & g)).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) { *slot = slot.wrapping_add(delta); }
    }
    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.used > 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.used = 0;
            }
        }
        let mut chunks = data.chunks_exact(64);
        for block in &mut chunks { Self::compress(&mut self.h, block); }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.used = rem.len();
        }
    }
    fn finalize_hex(mut self) -> String {
        let bit_len = self.total.wrapping_mul(8);
        let pad_len = if self.used < 56 { 64 } else { 128 };
        let mut pad = [0u8; 128];
        pad[..self.used].copy_from_slice(&self.buf[..self.used]);
        pad[self.used] = 0x80;
        pad[pad_len - 8..pad_len].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.h, &pad[..64]);
        if pad_len == 128 { Self::compress(&mut self.h, &pad[64..128]); }
        let mut out = [0u8; 32];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.h) { chunk.copy_from_slice(&word.to_be_bytes()); }
        encode_lower_hex(&out)
    }
}

fn is_std_sha256(hash: HashFn) -> bool {
    hash(b"") == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        && hash(b"abc") == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
}

fn hash_file_bounded(path: &Path, cap: u64, what: &str, hash: HashFn) -> Result<String> {
    if !is_std_sha256(hash) {
        return Ok(hash(&read_bounded(path, cap, what)?));
    }
    let meta = fs::metadata(path).with_context(|| format!("Cannot read {what} {}", path.display()))?;
    ensure!(meta.len() <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
    let mut f = fs::File::open(path).with_context(|| format!("Cannot read {what} {}", path.display()))?;
    let mut hasher = StreamSha256::new();
    let mut chunk = [0u8; 64 << 10];
    let mut seen = 0u64;
    loop {
        let n = f.read(&mut chunk).with_context(|| format!("Cannot read {what} {}", path.display()))?;
        if n == 0 { break; }
        seen = seen.saturating_add(n as u64);
        ensure!(seen <= cap, "{what} {} is larger than {} MiB.", path.display(), cap >> 20);
        hasher.update(&chunk[..n]);
    }
    Ok(hasher.finalize_hex())
}

fn copy_and_hash_bounded(src: &Path, dst: &Path, cap: u64, what: &str, hash: HashFn) -> Result<String> {
    if !is_std_sha256(hash) {
        let bytes = read_bounded(src, cap, what)?;
        write_new(dst, &bytes)?;
        return Ok(hash(&bytes));
    }
    let meta = fs::metadata(src).with_context(|| format!("Cannot read {what} {}", src.display()))?;
    ensure!(meta.len() <= cap, "{what} {} is larger than {} MiB.", src.display(), cap >> 20);
    let mut reader = fs::File::open(src).with_context(|| format!("Cannot read {what} {}", src.display()))?;
    let mut writer = fs::OpenOptions::new().write(true).create_new(true).open(dst).with_context(|| format!("Cannot write {}", dst.display()))?;
    let mut hasher = StreamSha256::new();
    let mut chunk = [0u8; 64 << 10];
    let mut seen = 0u64;
    let res = (|| -> Result<()> {
        loop {
            let n = reader.read(&mut chunk).with_context(|| format!("Cannot read {what} {}", src.display()))?;
            if n == 0 { break; }
            seen = seen.saturating_add(n as u64);
            ensure!(seen <= cap, "{what} {} is larger than {} MiB.", src.display(), cap >> 20);
            hasher.update(&chunk[..n]);
            writer.write_all(&chunk[..n]).with_context(|| format!("Cannot write {}", dst.display()))?;
        }
        writer.sync_all().with_context(|| format!("Cannot sync {}", dst.display()))?;
        Ok(())
    })();
    if let Err(err) = res {
        let _ = fs::remove_file(dst);
        return Err(err);
    }
    Ok(hasher.finalize_hex())
}

fn real_file(project: &Path, rel: &str) -> Result<PathBuf> {
    ensure!(safe_rel(rel), "Input file {rel} is not a safe repository-relative path.");
    let (root, real) = (fs::canonicalize(project)?, fs::canonicalize(project.join(rel)).with_context(|| format!("Input file {rel} is missing"))?);
    let inside = real.strip_prefix(&root).ok().is_some_and(|r| r.components().all(|c| matches!(c, Component::Normal(p) if !blocked_dir(&p.to_string_lossy()))));
    ensure!(inside, "Input file {rel} leads outside the repository or into .git, .entomatica or .entomatical.");
    ensure!(fs::metadata(&real)?.is_file(), "Input file {rel} is not a file.");
    Ok(real)
}

pub fn load_checks(project: &Path) -> Result<Checks> {
    let dir = project.join(".entomatica");
    let dm = match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Checks::new()),
        Err(e) => return Err(e).with_context(|| format!("Cannot inspect {}", dir.display())),
        Ok(m) => m,
    };
    ensure!(dm.is_dir() && !is_symlink_or_reparse(&dir), "{} is not an ordinary folder (a link or a file).", dir.display());
    let path = dir.join("checks.json");
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Checks::new()),
        Err(e) => return Err(e).with_context(|| format!("Cannot read Checks file {}", path.display())),
        Ok(m) => m,
    };
    ensure!(meta.is_file() && !is_symlink_or_reparse(&path), "Checks file {} must be a regular file (not a symlink).", path.display());
    ensure!(path.canonicalize()?.parent() == Some(dir.canonicalize()?.as_path()), "Checks file {} must stay inside .entomatica.", path.display());
    let buf = read_bounded(&path, MAX_PLAN_BYTES, "Checks file")?;
    let presets = crate::finish::parse_checks_json(&buf)
        .context("checks.json must be { \"name\": { \"run\": \"command\", \"what\": \"...\" } } or [{ \"name\", \"command\", \"description\" }]")?;
    let mut checks = Checks::new();
    for p in presets {
        let name = p.name;
        ensure!(!name.is_empty() && name.len() <= 60 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)), "Check name {name} must be letters, digits, -, _ and ., up to 60.");
        ensure!(!p.command.trim().is_empty() && !control(&p.command, true) && p.command.len() <= 2000, "Check {name} needs a one-line \"run\" command of at most 2,000 characters.");
        ensure!(!checks.contains_key(&name), "Duplicate check name {name} in checks.json.");
        let what = (!p.description.trim().is_empty()).then_some(p.description);
        checks.insert(name, Check { run: p.command, what });
    }
    Ok(checks)
}
#[derive(Clone, Debug, Serialize)]
pub struct FoundPlan {
    pub rel: String, pub path: PathBuf, pub shared: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub error: Option<String>,
}
pub fn find_plans(project: &Path) -> Vec<FoundPlan> {
    let mut out = Vec::new();
    for sub in SUBDIRS {
        let Ok(entries) = real_dirs(project, &[".entomatica", "plans", sub], false).and_then(|d| Ok(fs::read_dir(d)?)) else { continue };
        let mut files: Vec<(String, PathBuf)> = entries.filter_map(Result::ok)
            .filter(|e| !is_symlink_or_reparse(&e.path()) && e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| { let n = e.file_name().into_string().ok()?; let l = n.to_ascii_lowercase(); (l.ends_with(".json") && l != "checks.json").then(|| (n, e.path())) }).collect();
        files.sort();
        for (file, path) in files {
            let mut found = FoundPlan { rel: format!("{sub}/{file}"), path, shared: sub == "shared", name: None, about: None, error: None };
            match read_bounded(&found.path, MAX_PLAN_BYTES, "Plan file").and_then(|b| String::from_utf8(b).context("not UTF-8")) {
                Err(err) => found.error = Some(format!("{err:#}")),
                Ok(text) => match parse(&text) { Ok(p) => { found.name = Some(p.name); found.about = p.about; } Err(errs) => found.error = errs.into_iter().next() },
            }
            out.push(found);
        }
    }
    out
}

pub fn plan_first_instructions(plan_name: &str, main_plans_dir: &Path) -> String {
    let file = main_plans_dir.join("shared").join(format!("{}.plan.json", plan_slug(plan_name)));
    let name: String = plan_name.chars().filter(|c| !c.is_control() && *c != '"').take(60).collect();
    format!(
        "Plan first. Do not do this task yet: do not change project files, run builds or commit. Your job is to write a plan that the user reads, approves and runs later.\n\n\
         Write exactly one new plan file:\n  {}\nIt goes in the main checkout's plans folder even when you work in a worktree, so the board lists it at once. Never replace an existing plan; if that name is taken, add -2 to it.\n\n\
         The file is one JSON object:\n{{ \"v\": 1, \"name\": \"{name}\", \"about\": \"one line\", \"review\": \"checks\", \"max_running\": 4, \"resources\": {{ \"gpu\": 1 }},\n  \"steps\": [ {{ \"id\": \"lowercase-id\", \"title\": \"short title\", \"goal\": \"what done looks like\", \"files\": [\"paths it works in\"], \"avoid\": [\"paths it must not touch\"], \"checks\": [\"check names\"], \"after\": [\"ids it waits for\"], \"resources\": [\"gpu\"] }} ] }}\n\n\
         Rules:\n- Ids are lowercase letters, digits and -, up to 30 characters. At most {MAX_STEPS} steps, each small enough for one session.\n\
         - \"after\" names steps that must finish first. Steps must never wait for each other in a circle.\n\
         - \"checks\" are names from .entomatica/checks.json. With \"review\": \"checks\" every step needs at least one; use \"review\": \"model\" when a reviewer model should read each step instead.\n\
         - \"resources\" are named locks: a step holds one unit of each while it runs; a capacity of 1 makes a lock exclusive.\n\
         - Use \"vars\" with {{{{name}}}} placeholders, and \"each\" to repeat a step for every item of a variable.\n\
         - Only a step that coordinates others may set \"may_open\": true, with \"delegation\": {{ \"open\": 4, \"total\": 20, \"depth\": 2, \"running\": 4 }} (depth at most {MOST_DEPTH}).\n\
         - Version 2 (\"v\": 2) uses typed \"inputs\" instead of vars, needs \"reusable\" and \"permission\", and lists the files a step reads in \"source\" and \"reads\"; their exact bytes are kept when the plan is approved.\n\n\
         Nothing runs until the user previews and approves the plan. When the file is written, reply with its path and one line for each step, then stop.",
        file.display()
    )
}

// --- preview, approval and run ---
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputFile {
    pub rel: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub snapshot: Option<InputStatus>,
    #[serde(skip_serializing_if = "Option::is_none")] pub problem: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Preview {
    pub rel: String, pub plan: Plan, pub values: Values, pub plan_hash: String, pub checks: Checks,
    pub inputs: Vec<InputFile>, pub specs: Vec<LaunchSpec>, pub order: Vec<String>, pub waves: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")] pub setup: Option<Setup>, pub digest: String,
}
#[derive(Serialize)]
struct Pin<'a> {
    /// Which plan it is: two can have the same bytes. Approvals of version 1 did not say.
    #[serde(skip_serializing_if = "Option::is_none")] plan: Option<&'a str>,
    plan_hash: &'a str, values: &'a Values, checks: &'a Checks, inputs: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")] setup: Option<&'a Setup>,
}
fn digest(hash: HashFn, plan: Option<&str>, plan_hash: &str, values: &Values, checks: &Checks, inputs: &BTreeMap<String, String>, setup: Option<&Setup>) -> String {
    hash(&serde_json::to_vec(&Pin { plan, plan_hash, values, checks, inputs, setup }).expect("plain data serializes"))
}
fn pinned(plan: &Plan, catalogue: &Checks) -> Result<Checks, Vec<String>> {
    let (mut out, mut errs) = (Checks::new(), Vec::new());
    for (s, n) in plan.steps.iter().flat_map(|s| s.checks.iter().map(move |n| (s, n))) {
        match catalogue.get(n) {
            Some(c) => { out.insert(n.clone(), c.clone()); }
            None => errs.push(format!("Step \"{}\": check \"{n}\" is not in .entomatica/checks.json (it has {}).", s.id, if catalogue.is_empty() { "none".to_owned() } else { catalogue.keys().cloned().collect::<Vec<_>>().join(", ") })),
        }
    }
    if errs.is_empty() { Ok(out) } else { Err(errs) }
}
fn load_plan(project: &Path, name: &str, hash: HashFn) -> Result<(String, Plan, String)> {
    let (rel, path) = locate(project, name)?;
    let bytes = read_bounded(&path, MAX_PLAN_BYTES, "Plan file")?;
    let plan_hash = hash(&bytes);
    let plan = parse(&String::from_utf8(bytes).with_context(|| format!("Plan {rel} is not UTF-8"))?).map_err(|errs| anyhow::anyhow!("Plan {rel} is not valid:\n{}", errs.join("\n")))?;
    Ok((rel, plan, plan_hash))
}
fn invalid(rel: &str, errs: Vec<String>) -> anyhow::Error { anyhow::anyhow!("Plan {rel} cannot run:\n{}", errs.join("\n")) }

pub fn preview(project: &Path, name: &str, values: &Values, catalogue: &Checks, hash: HashFn) -> Result<Preview> {
    preview_with(project, name, &Setup { values: values.clone(), ..Setup::default() }, catalogue, hash)
}
pub fn preview_with(project: &Path, name: &str, setup: &Setup, catalogue: &Checks, hash: HashFn) -> Result<Preview> {
    let (rel, mut plan, plan_hash) = load_plan(project, name, hash)?;
    let setup_choices = setup.choices();
    let (values, checks, specs, order, waves, _) = prepare_run(&rel, &mut plan, &setup.values, setup_choices.as_ref(), |p| pinned(p, catalogue), None)?;
    let mut inputs: Vec<InputFile> = plan.input_files().into_iter().map(|f| {
        match real_file(project, f).and_then(|p| hash_file_bounded(&p, MAX_INPUT_BYTES, "Input file", hash)) {
            Ok(h) => InputFile { rel: f.to_owned(), hash: Some(h), snapshot: None, problem: None },
            Err(err) => InputFile { rel: f.to_owned(), hash: None, snapshot: None, problem: Some(format!("{err:#}")) },
        }
    }).collect();
    let hashes: BTreeMap<String, String> = inputs.iter().filter_map(|i| i.hash.clone().map(|h| (i.rel.clone(), h))).collect();
    let digest = digest(hash, Some(&rel), &plan_hash, &values, &checks, &hashes, setup_choices.as_ref());
    let existing = plans_dir(project).join("snapshots").join(snapshot_name(&digest));
    if existing.is_dir() {
        let verified = {
            let live: HashMap<&str, Option<&str>> = inputs.iter().map(|i| (i.rel.as_str(), i.hash.as_deref())).collect();
            verify_snapshot_inner(project, &existing, hash, Some(&live)).ok()
        };
        if let Some((_approval, checked)) = verified.filter(|(a, _)| a.digest == digest) {
            let by_rel: HashMap<&str, InputStatus> = checked.iter().map(|c| (c.rel.as_str(), c.status)).collect();
            for item in &mut inputs { item.snapshot = by_rel.get(item.rel.as_str()).copied(); }
        }
    }
    Ok(Preview { rel, plan, values, plan_hash, checks, inputs, specs, order, waves, setup: setup_choices, digest })
}

impl Preview {
    pub fn render(&self) -> String {
        let (p, mut out) = (&self.plan, String::with_capacity(4096));
        let _ = writeln!(out, "Plan \"{}\" (v{}) from .entomatica/plans/{}", p.name, p.v, self.rel);
        if let Some(a) = &p.about { let _ = writeln!(out, "{a}"); }
        let _ = writeln!(out, "Review: {}", match p.review { Review::Checks => "the board accepts a step when its checks pass.", Review::Model => "a reviewer model reads each finished step before it is merged." });
        if let Some(r) = p.reusable { let _ = writeln!(out, "Reusable: {r}."); }
        let caps = p.capacities();
        let _ = writeln!(out, "The waves are worked out for at most {} step{} at once. The board runs as many as it has free slots. Resources: {}.", p.running(), if p.running() == 1 { "" } else { "s" },
            if caps.is_empty() { "none".to_owned() } else { caps.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ") });
        if !self.values.is_empty() {
            let shown = self.values.iter().map(|(k, x)| match x { InputValue::Text(t) => format!("{k} = {t}"), InputValue::List(l) => format!("{k} = [{}]", l.join(", ")) }).collect::<Vec<_>>().join("; ");
            let _ = writeln!(out, "Values: {shown}");
        }
        if p.v == 2 {
            out.push_str("Input files (their exact bytes are kept when you approve):\n");
            if self.inputs.is_empty() { out.push_str("  none\n"); }
            for i in &self.inputs {
                if let Some(h) = &i.hash { let _ = writeln!(out, "  ok       {}  sha256 {}  [{}]", i.rel, snapshot_name(h), i.snapshot.map_or("pending approval", InputStatus::label)); }
                else if let Some(why) = &i.problem { let _ = writeln!(out, "  PROBLEM  {}: {why}", i.rel); }
            }
        }
        let _ = writeln!(out, "Dry run, in waves: {}\n", self.waves.iter().enumerate().map(|(i, w)| format!("{}) {}", i + 1, w.join(", "))).collect::<Vec<_>>().join("  "));
        for (i, s) in self.specs.iter().enumerate() {
            let _ = write!(out, "{}. {}: {}", i + 1, s.key, s.title);
            if !s.after.is_empty() { let _ = write!(out, " · after {}", s.after.join(", ")); }
            let _ = write!(out, " · checks: {}", if s.checks.is_empty() { "none".to_owned() } else { s.checks.iter().map(|c| format!("{} ({})", c.name, c.run)).collect::<Vec<_>>().join(", ") });
            if !s.resources.is_empty() { let _ = write!(out, " · holds {}", s.resources.join(", ")); }
            for (l, v) in [("agent", &s.provider), ("account", &s.account), ("model", &s.model), ("effort", &s.effort), ("permission", &s.permission)] { if let Some(v) = v { let _ = write!(out, " · {l} {v}"); } }
            if let Some(d) = s.delegation { let _ = write!(out, " · may open tasks: {} open, {} in all, depth {}, {} running", d.open, d.total, d.depth, d.running); }
            out.push_str("\n   Prompt:\n");
            for line in s.prompt.lines() { let _ = writeln!(out, "   | {line}"); }
        }
        let _ = writeln!(out, "\nApproval digest: {}\nNothing starts until you approve this preview and launch the run.", self.digest);
        out
    }
    pub fn approvable(&self) -> bool { self.inputs.iter().all(|i| i.hash.is_some()) }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub version: u32, pub plan: String, pub plan_hash: String, pub digest: String,
    pub values: Values, pub checks: Checks, pub inputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub setup: Option<Setup>,
}
fn snapshot_name(digest: &str) -> &str { &digest[..digest.len().min(16)] }
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(path).with_context(|| format!("Cannot write {}", path.display()))?;
    f.write_all(bytes)?; f.sync_all()?; Ok(())
}
fn reserve_unique<T>(range: std::ops::RangeInclusive<u32>, path_for: impl Fn(u32) -> PathBuf, create: impl Fn(&Path) -> std::io::Result<T>, verb: &str) -> Result<Option<(u32, PathBuf)>> {
    for n in range {
        let p = path_for(n);
        match create(&p) { Ok(_) => return Ok(Some((n, p))), Err(e) if e.kind() == ErrorKind::AlreadyExists => continue, Err(e) => return Err(e).with_context(|| format!("Cannot {verb} {}", p.display())) }
    }
    Ok(None)
}
fn verify_existing_snapshot(project: &Path, dir: &Path, want_digest: &str, hash: HashFn) -> Result<PathBuf> {
    let (approval, checks) = verify_snapshot(project, dir, hash)?;
    ensure!(approval.digest == want_digest, "Snapshot {} belongs to another approval.", dir.display());
    ensure!(checks.iter().all(|c| c.status.usable()), "Snapshot {} is damaged; remove it and approve again.", dir.display());
    Ok(dir.to_path_buf())
}
pub fn approve(project: &Path, preview: &Preview, hash: HashFn) -> Result<PathBuf> {
    if let Some(i) = preview.inputs.iter().find(|i| i.hash.is_none()) {
        bail!("Input file {} cannot be read ({}), so this preview cannot be approved.", i.rel, i.problem.as_deref().unwrap_or("unknown"));
    }
    let snapshots = real_dirs(project, &[".entomatica", "plans", "snapshots"], true)?;
    let dir = snapshots.join(snapshot_name(&preview.digest));
    if dir.exists() { return verify_existing_snapshot(project, &dir, &preview.digest, hash); }
    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    let stage = reserve_unique(0..=63, |_| snapshots.join(format!(".tmp-{}-{}-{}", snapshot_name(&preview.digest), std::process::id(), STAGE_SEQ.fetch_add(1, Ordering::Relaxed))), |p| fs::create_dir(p), "create")?
        .with_context(|| format!("Cannot create staging folder in {}.", snapshots.display()))?.1;
    let build = (|| -> Result<()> {
        let inputs: BTreeMap<String, String> = preview.inputs.iter().filter_map(|i| i.hash.clone().map(|h| (i.rel.clone(), h))).collect();
        for (rel, want) in &inputs {
            let src = real_file(project, rel)?;
            let target = stage.join("inputs").join(rel);
            if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
            let actual = copy_and_hash_bounded(&src, &target, MAX_INPUT_BYTES, "Input file", hash)?;
            ensure!(actual == *want, "Input file {rel} changed after the preview; preview it again before approving.");
        }
        let approval = Approval { version: 2, plan: preview.rel.clone(), plan_hash: preview.plan_hash.clone(), digest: preview.digest.clone(), values: preview.values.clone(), checks: preview.checks.clone(), inputs, setup: preview.setup.clone() };
        write_new(&stage.join("approval.json"), &serde_json::to_vec_pretty(&approval).expect("plain data serializes"))
    })();
    if let Err(err) = build { let _ = fs::remove_dir_all(&stage); return Err(err); }
    if let Err(err) = fs::rename(&stage, &dir) {
        let _ = fs::remove_dir_all(&stage);
        if dir.exists() { return verify_existing_snapshot(project, &dir, &preview.digest, hash); }
        return Err(err).with_context(|| format!("Cannot place snapshot {}", dir.display()));
    }
    Ok(dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputStatus { Intact, Changed, LiveMissing, Tampered, CopyMissing }
impl InputStatus {
    pub fn usable(self) -> bool { matches!(self, Self::Intact | Self::Changed | Self::LiveMissing) }
    fn label(self) -> &'static str {
        match self {
            Self::Intact => "snapshot intact", Self::Changed => "snapshot intact (live file changed)",
            Self::LiveMissing => "snapshot intact (live file missing)", Self::Tampered => "SNAPSHOT TAMPERED", Self::CopyMissing => "SNAPSHOT COPY MISSING",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputCheck { pub rel: String, pub hash: String, pub status: InputStatus }
fn read_snapshot_approval(project: &Path, dir: &Path) -> Result<(PathBuf, Approval)> {
    let (snapshots, real) = (fs::canonicalize(plans_dir(project).join("snapshots")).context("The project has no plan snapshots")?, fs::canonicalize(dir).with_context(|| format!("Cannot read snapshot {}", dir.display()))?);
    ensure!(real.parent() == Some(snapshots.as_path()), "{} is not a snapshot in .entomatica/plans/snapshots.", dir.display());
    Ok((real.clone(), serde_json::from_slice(&read_bounded(&real.join("approval.json"), MAX_PLAN_BYTES, "Approval")?).context("approval.json is not a plan approval")?))
}

fn verify_snapshot_inner(project: &Path, dir: &Path, hash: HashFn, live_hashes: Option<&HashMap<&str, Option<&str>>>) -> Result<(Approval, Vec<InputCheck>)> {
    let (real, approval) = read_snapshot_approval(project, dir)?;
    ensure!(matches!(approval.version, 1 | 2), "approval.json has an unknown version.");
    ensure!(real.file_name().and_then(|n| n.to_str()) == Some(snapshot_name(&approval.digest)), "Snapshot {} does not match the digest it records.", dir.display());
    let mut out = Vec::with_capacity(approval.inputs.len());
    for (rel, want) in &approval.inputs {
        ensure!(safe_rel(rel), "approval.json names an unsafe input path {rel}.");
        let copy = real.join("inputs").join(rel);
        let status = match fs::symlink_metadata(&copy) {
            Ok(m) if m.is_file() && !is_symlink_or_reparse(&copy) => {
                if hash_file_bounded(&copy, MAX_INPUT_BYTES, "Kept input", hash)? != *want { InputStatus::Tampered }
                else if let Some(cached) = live_hashes.and_then(|m| m.get(rel.as_str())) {
                    match cached { Some(h) if *h == want.as_str() => InputStatus::Intact, Some(_) => InputStatus::Changed, None => InputStatus::LiveMissing }
                } else {
                    match real_file(project, rel).and_then(|p| hash_file_bounded(&p, MAX_INPUT_BYTES, "Input file", hash)) {
                        Ok(live_h) if live_h == *want => InputStatus::Intact, Ok(_) => InputStatus::Changed, Err(_) => InputStatus::LiveMissing,
                    }
                }
            }
            Ok(_) => InputStatus::Tampered, Err(_) => InputStatus::CopyMissing,
        };
        out.push(InputCheck { rel: rel.clone(), hash: want.clone(), status });
    }
    Ok((approval, out))
}
pub fn verify_snapshot(project: &Path, dir: &Path, hash: HashFn) -> Result<(Approval, Vec<InputCheck>)> { verify_snapshot_inner(project, dir, hash, None) }
#[derive(Clone, Debug, Serialize)]
pub struct Run {
    pub plan: String, pub name: String, pub digest: String, pub snapshot: PathBuf, pub inputs: Vec<InputCheck>,
    pub specs: Vec<LaunchSpec>, pub order: Vec<String>, pub waves: Vec<Vec<String>>, pub max_running: u32, pub capacities: BTreeMap<String, u32>,
    pub once: bool,
}
impl Run { pub fn schedule(&self) -> Result<dag::Dag, dag::Error> { schedule(&self.specs, &self.capacities) } }
pub fn run_plan(project: &Path, snapshot: &Path, catalogue: &Checks, hash: HashFn) -> Result<Run> {
    let (approval, inputs) = verify_snapshot(project, snapshot, hash)?;
    if let Some(bad) = inputs.iter().find(|i| !i.status.usable()) {
        bail!("The approved copy of input file {} is {}. Restore it or approve the plan again.", bad.rel, if bad.status == InputStatus::Tampered { "changed" } else { "missing" });
    }
    let (rel, mut plan, plan_hash) = load_plan(project, &approval.plan, hash)?;
    ensure!(plan_hash == approval.plan_hash, "Plan {rel} changed after approval; preview and approve it again.");
    for (name, pinned) in &approval.checks { ensure!(catalogue.get(name) == Some(pinned), "Check {name} changed after approval; preview and approve it again."); }
    let want = plan.input_files();
    ensure!(want.len() == approval.inputs.len() && want.iter().all(|f| approval.inputs.contains_key(*f)), "The approval does not cover the plan's input files; preview and approve it again.");
    ensure!(digest(hash, (approval.version > 1).then_some(approval.plan.as_str()), &plan_hash, &approval.values, &approval.checks, &approval.inputs, approval.setup.as_ref()) == approval.digest, "approval.json does not match its own digest; approve the plan again.");
    let real = fs::canonicalize(snapshot)?;
    let copies = (plan.v == 2).then(|| real.join("inputs"));
    let (_, _, specs, order, waves, capacities) = prepare_run(&rel, &mut plan, &approval.values, approval.setup.as_ref(), |_| Ok(approval.checks.clone()), copies.as_deref())?;
    Ok(Run { plan: rel, name: plan.name.clone(), digest: approval.digest, snapshot: real, inputs, order, waves, max_running: plan.running(), capacities, once: plan.reusable == Some(false), specs })
}
// --- archive ---
#[derive(Clone, Debug, Serialize)]
pub struct Archived { pub from: PathBuf, pub to: PathBuf, #[serde(skip_serializing_if = "Option::is_none")] pub snapshot: Option<PathBuf>, #[serde(skip_serializing_if = "Vec::is_empty")] pub snapshots: Vec<PathBuf> }
pub fn archive_plan(project: &Path, name: &str) -> Result<Archived> { archive_plan_with_snapshot(project, name, None) }
pub fn archive_plan_with_snapshot(project: &Path, name: &str, explicit_snapshot: Option<&Path>) -> Result<Archived> {
    let (rel, from) = locate(project, name)?;
    let mut to_archive = Vec::new();
    if let Some(s) = explicit_snapshot {
        let (real, approval) = read_snapshot_approval(project, s)?;
        ensure!(real.is_dir(), "{} is not a plan snapshot.", s.display());
        ensure!(approval.plan == rel, "Snapshot {} belongs to plan {}, not {rel}.", s.display(), approval.plan);
        to_archive.push(real);
    } else if let Ok(entries) = real_dirs(project, &[".entomatica", "plans", "snapshots"], false).and_then(|d| Ok(fs::read_dir(d)?)) {
        to_archive = entries.filter_map(Result::ok)
            .filter(|e| !is_symlink_or_reparse(&e.path()) && e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .filter(|p| {
                let ap = p.join("approval.json");
                !is_symlink_or_reparse(&ap) && read_bounded(&ap, MAX_PLAN_BYTES, "Approval").ok().and_then(|b| serde_json::from_slice::<Approval>(&b).ok()).is_some_and(|a| a.plan == rel)
            }).collect();
        to_archive.sort();
    }
    let archive = real_dirs(project, &[".entomatica", "plans", "archive"], true)?;
    let file = from.file_name().and_then(|n| n.to_str()).unwrap_or("plan.json").to_owned();
    let (stem, ext) = file.split_at(file.len() - if file.to_ascii_lowercase().ends_with(".plan.json") { 10 } else { 5 });
    let (n, to) = reserve_unique(1..=1000, |n| archive.join(if n == 1 { file.clone() } else { format!("{stem}-{n}{ext}") }),
        |p| fs::OpenOptions::new().write(true).create_new(true).open(p), "write")?
        .with_context(|| format!("The archive already holds 1000 plans named {file}."))?;
    let mut moved = Vec::with_capacity(to_archive.len());
    let moved_note = |m: &[PathBuf]| m.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    if !to_archive.is_empty() {
        let base = if n == 1 { format!("{stem}.snapshot") } else { format!("{stem}-{n}.snapshot") };
        let holder = match reserve_unique(0..=100, |k| archive.join(if k == 0 { base.clone() } else { format!("{base}-{k}") }), |p| fs::create_dir(p), "create") {
            Ok(Some((_, h))) => h,
            Ok(None) => { let _ = fs::remove_file(&to); bail!("Cannot reserve snapshot archive folder for {file}."); }
            Err(err) => { let _ = fs::remove_file(&to); return Err(err); }
        };
        for s in to_archive {
            let target = holder.join(s.file_name().unwrap_or_default());
            if let Err(err) = fs::rename(&s, &target) {
                let _ = fs::remove_file(&to);
                if moved.is_empty() { let _ = fs::remove_dir(&holder); return Err(err).with_context(|| format!("Cannot move snapshot {}", s.display())); }
                return Err(err).with_context(|| format!("Cannot move snapshot {} (plan file was not moved; already moved snapshots: {})", s.display(), moved_note(&moved)));
            }
            moved.push(target);
        }
    }
    if let Err(err) = fs::rename(&from, &to) {
        let _ = fs::remove_file(&to);
        let note = if moved.is_empty() { String::new() } else { format!(" (already moved snapshots: {})", moved_note(&moved)) };
        return Err(err).with_context(|| format!("Cannot move {} to {}{note}", from.display(), to.display()));
    }
    Ok(Archived { from, to, snapshot: moved.first().cloned(), snapshots: moved })
}
