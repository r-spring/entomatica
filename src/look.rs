//! Board parts registry & validation against `clients/vscode/media/board/parts.json`.
//! Values live in shared `home::look` under `parts` (or at top-level `at`), while client themes,
//! layouts and recipes alongside them stay untouched.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fmt::Write as _;
use std::sync::OnceLock;

const LIST: &str = include_str!("../clients/vscode/media/board/parts.json");
const SECTION: [&str; 3] = ["shown", "collapsed", "hidden"];

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind { #[default] Switch, Section, Choice, Number, Color, Font, Theme }

#[derive(Debug, Deserialize)]
pub struct Part {
    pub id: String, name: String,
    #[serde(default)] kind: Kind, #[serde(default)] default: Value, #[serde(default)] choices: Vec<(String, String)>,
    #[serde(default)] min: i64, #[serde(default)] max: i64, #[serde(default)] always: bool,
    #[serde(default)] pub person: bool, #[serde(default)] at: Option<String>, #[serde(default)] tip: String,
}

#[derive(Deserialize)]
struct List { groups: Vec<(String, String)>, parts: Vec<Part> }

fn list() -> &'static List {
    static READ: OnceLock<List> = OnceLock::new();
    READ.get_or_init(|| serde_json::from_str(LIST).expect("the list of parts is part of this program"))
}

pub fn part(id: &str) -> Result<&'static Part> {
    list().parts.iter().find(|p| p.id == id).with_context(|| {
        let word = id.rsplit('.').next().unwrap_or(id).to_lowercase();
        let near: Vec<&str> = list().parts.iter()
            .filter(|p| !word.is_empty() && p.id.to_lowercase().contains(&word))
            .take(5).map(|p| p.id.as_str()).collect();
        let hint = if near.is_empty() { String::new() } else { format!(" Did you mean {}?", near.join(", ")) };
        format!("The board has no part {id}.{hint}  entomatica look parts  lists them")
    })
}

impl Part {
    fn standard(&self) -> Value {
        match (self.kind, &self.default) {
            (Kind::Switch, Value::Null) => json!(true),
            (Kind::Section, Value::Null) => json!(SECTION[0]),
            (_, v) => v.clone(),
        }
    }
    fn choices(&self) -> Vec<&str> {
        if self.kind == Kind::Section { SECTION.to_vec() } else { self.choices.iter().map(|(v, _)| v.as_str()).collect() }
    }
    fn takes(&self) -> String {
        match self.kind {
            Kind::Switch => "on or off".into(),
            Kind::Section | Kind::Choice => format!("one of {}", self.choices().into_iter().filter(|c| !c.is_empty()).collect::<Vec<_>>().join(", ")),
            Kind::Number => format!("a whole number from {} to {}", self.min, self.max),
            Kind::Color => "a color as #RRGGBB or #RRGGBBAA".into(),
            Kind::Font => "font names with commas between them, at most 160 characters".into(),
            Kind::Theme => self.tip.clone(),
        }
    }
    fn fits(&self, value: &Value) -> bool {
        match (self.kind, value) {
            (Kind::Switch, Value::Bool(_)) => true,
            (Kind::Number, Value::Number(n)) => n.as_i64().is_some_and(|n| (self.min..=self.max).contains(&n)),
            (Kind::Section | Kind::Choice, Value::String(s)) => self.choices().contains(&s.as_str()),
            (Kind::Color, Value::String(s)) => s.strip_prefix('#').is_some_and(|h| matches!(h.len(), 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit())),
            (Kind::Font, Value::String(s)) => font(s),
            (Kind::Theme, Value::String(s)) => !s.trim().is_empty() && s.len() <= 200 && !s.chars().any(char::is_control),
            _ => false,
        }
    }
    fn check(&self, value: &Value) -> Result<()> {
        ensure!(!self.always, "{} ({}) is always shown, so there is nothing to set", self.id, self.name);
        ensure!(self.fits(value), "{} ({}) takes {}", self.id, self.name, self.takes());
        Ok(())
    }
    pub fn read(&self, text: &str) -> Result<Value> {
        let text = text.trim();
        let value = match self.kind {
            Kind::Switch => match text.to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "shown" | "1" => json!(true),
                "off" | "false" | "no" | "hidden" | "0" => json!(false),
                _ => Value::Null,
            },
            Kind::Number => text.parse::<i64>().map_or(Value::Null, |n| json!(n)),
            _ => json!(text),
        };
        self.check(&value)?;
        Ok(value)
    }
    fn value(&self, look: &Value) -> (Value, bool) {
        let kept = match &self.at { Some(name) => look.get(name), None => look.get("parts").and_then(|p| p.get(&self.id)) };
        match kept.filter(|v| !self.always && self.fits(v)) {
            Some(v) => (v.clone(), *v != self.standard()),
            None => (self.standard(), false),
        }
    }
    pub fn say(&self, value: &Value) -> String {
        match value {
            Value::Bool(true) => "on".into(),
            Value::Bool(false) => "off".into(),
            Value::Null => "as the theme or layout sets it".into(),
            Value::String(s) => match self.choices.iter().find(|(v, _)| v.is_empty()) {
                Some((_, name)) if s.is_empty() => name.to_lowercase(),
                _ => s.clone(),
            },
            other => other.to_string(),
        }
    }
}

fn font(text: &str) -> bool {
    text.len() <= 160 && text.split(',').all(|raw| {
        let s = raw.trim();
        let bare = ['"', '\''].into_iter().find_map(|q| s.strip_prefix(q)?.strip_suffix(q)).unwrap_or(s);
        !bare.trim().is_empty() && !bare.starts_with(' ') && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b))
    })
}

pub fn get(look: &Value, id: &str) -> Result<Value> { Ok(part(id)?.value(look).0) }

pub fn set(look: &mut Value, id: &str, value: Option<Value>) -> Result<()> {
    let part = part(id)?;
    if let Some(v) = &value { part.check(v)?; }
    let look = look.as_object_mut().context("The look is not a JSON object")?;
    let (home, key) = match &part.at {
        Some(name) => (&mut *look, name.as_str()),
        None => {
            let parts = look.entry("parts").or_insert_with(|| json!({}));
            if !parts.is_object() { *parts = json!({}); }
            (parts.as_object_mut().context("The parts are not a JSON object")?, id)
        }
    };
    match value { Some(v) => home.insert(key.to_owned(), v), None => home.remove(key) };
    if look.get("parts").and_then(Value::as_object).is_some_and(Map::is_empty) { look.remove("parts"); }
    Ok(())
}

pub fn check(look: &Value, was: &Value) -> Result<Vec<&'static str>> {
    ensure!(look.is_object(), "The look must be a JSON object");
    if let Some(parts) = look.get("parts") {
        for (id, value) in parts.as_object().context("The look's parts must be a JSON object")? {
            if let Ok(p) = part(id) { p.check(value)?; }
        }
    }
    for p in &list().parts {
        if let Some(name) = &p.at {
            if let Some(value) = look.get(name) {
                p.check(value)?;
            }
        }
    }
    Ok(list().parts.iter().filter(|p| p.person && p.value(look).0 != p.value(was).0).map(|p| p.id.as_str()).collect())
}

pub fn carry_over(look: &mut Value) {
    const HIDE: [(&str, &str); 4] = [("ages", "card.age"), ("providerBadges", "card.agentBadge"), ("providerStrip", "strip.agents"), ("agentKey", "new.agentKey")];
    const NAMED: [(&str, &str); 10] = [
        ("loadHandoff", "new.loadHandoff"), ("previousTask", "new.previousTask"), ("previousTask", "new.mention"),
        ("promptManage", "new.managePrompts"), ("timeline", "open.timeline"), ("cardUsage", "card.usage"),
        ("scheduleReset", "act.schedule"), ("reviewEvidence", "open.work"), ("reviewEvidence", "open.checks"), ("activity", "ws.tracksLog"),
    ];
    let Some(top) = look.as_object_mut() else { return };
    let (hide, named, preset) = (top.remove("hide"), top.remove("visibility"), top.remove("preset"));
    let everyday = preset.is_some_and(|p| p == "everyday");
    let mut off: Vec<&str> = HIDE.into_iter()
        .filter(|&(w, _)| hide.as_ref().and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x == w)))
        .map(|(_, id)| id).collect();
    for (i, (w, id)) in NAMED.into_iter().enumerate() {
        if !named.as_ref().and_then(|n| n.get(w)).and_then(Value::as_bool).unwrap_or(!(everyday && i < 5)) { off.push(id); }
    }
    for id in off {
        if look.get("parts").and_then(|p| p.get(id)).is_some() { continue; }
        if let Ok(p) = part(id) { let _ = set(look, id, Some(if p.kind == Kind::Section { json!(SECTION[2]) } else { json!(false) })); }
    }
}

fn in_group(group: &str) -> impl Iterator<Item = &'static Part> + '_ {
    list().parts.iter().filter(move |p| p.id.split('.').next() == Some(group))
}

pub fn parts_json(look: &Value) -> Value {
    let groups: Vec<Value> = list().groups.iter().map(|(id, name)| {
        let parts: Vec<Value> = in_group(id).map(|p| {
            let (value, own) = p.value(look);
            let mut row = json!({ "id": p.id, "name": p.name, "value": value, "default": p.standard() });
            let m = row.as_object_mut().expect("just made");
            if p.always { m.insert("always".into(), json!(true)); } else { m.insert("changed".into(), json!(own)); m.insert("takes".into(), json!(p.takes())); }
            if p.person { m.insert("person".into(), json!(true)); }
            if !p.tip.is_empty() { m.insert("about".into(), json!(p.tip)); }
            row
        }).collect();
        json!({ "group": id, "name": name, "parts": parts })
    }).collect();
    json!({ "groups": groups })
}

pub fn parts_text(look: &Value) -> String {
    let mut out = String::from(
        "Every part of the board, and how it is set. * marks what is not the default.\n\
         Set one with  entomatica look set ID VALUE,  and put it back with  entomatica look unset ID.\n",
    );
    for (id, name) in &list().groups {
        let _ = writeln!(out, "\n{name}");
        for p in in_group(id).filter(|p| !p.always) {
            let (value, own) = p.value(look);
            let mut takes = if p.kind == Kind::Switch { String::new() } else { format!("  ({})", p.takes()) };
            if p.person { takes.push_str("  (only the user sets it)"); }
            let _ = writeln!(out, " {}{:<24} {:<10} {}{takes}", if own { '*' } else { ' ' }, p.id, p.say(&value), p.name);
        }
        let always: Vec<&str> = in_group(id).filter(|p| p.always).map(|p| p.name.as_str()).collect();
        if !always.is_empty() { let _ = writeln!(out, "  Always shown: {}", always.join(" · ")); }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_belongs_to_a_group_and_its_own_default_fits_it() {
        for p in &list().parts {
            let group = p.id.split('.').next().unwrap();
            assert!(list().groups.iter().any(|(id, _)| id == group), "{} has no group", p.id);
            assert_eq!(list().parts.iter().filter(|q| q.id == p.id).count(), 1, "{} is there twice", p.id);
            let standard = p.standard();
            assert!(standard.is_null() || p.fits(&standard), "{}: {standard}", p.id);
            assert!(p.kind != Kind::Number || p.min < p.max, "{} has no range", p.id);
        }
    }

    #[test]
    fn a_value_that_does_not_fit_is_refused_and_one_that_does_is_kept() {
        let mut look = json!({ "palette": "soft", "recipes": [1] });
        let read = |id: &str, text: &str| part(id).unwrap().read(text);
        for (id, text) in [("card.age", "maybe"), ("card.chipsMost", "99"), ("open.work", "gone"), ("color.accent", "red"), ("size.font", "Arial; } body { display: none"), ("bar.settings", "off")] {
            assert!(read(id, text).is_err(), "{id} took {text}");
        }
        assert!(part("card.agee").unwrap_err().to_string().contains("no part card.agee"));
        for (id, text) in [("card.age", "off"), ("open.work", "collapsed"), ("color.accent", "#ff8800"), ("layout.board", "lanes")] {
            set(&mut look, id, Some(read(id, text).unwrap())).unwrap();
        }
        assert_eq!(look, json!({ "palette": "soft", "recipes": [1], "layout": "lanes", "parts": { "card.age": false, "open.work": "collapsed", "color.accent": "#ff8800" } }));
        assert_eq!(get(&look, "card.age").unwrap(), json!(false));
        assert_eq!(get(&look, "card.agent").unwrap(), json!(true));
        for id in ["card.age", "open.work", "color.accent", "layout.board"] { set(&mut look, id, None).unwrap(); }
        assert_eq!(look, json!({ "palette": "soft", "recipes": [1] }));
    }

    #[test]
    fn a_whole_look_is_checked_and_says_what_only_the_user_sets() {
        let was = json!({});
        assert!(check(&json!({ "parts": { "card.age": 3 } }), &was).is_err());
        assert!(check(&json!({ "parts": { "bar.settings": false } }), &was).is_err());
        assert!(check(&json!({ "layout": 12345 }), &was).is_err());
        assert!(check(&json!({ "palette": "x\n<y>" }), &was).is_err());
        assert!(check(&json!({ "motion": "yes" }), &was).is_err());
        assert_eq!(check(&json!({ "layout": "lanes", "palette": "soft", "motion": false }), &was).unwrap(), [""; 0]);
        assert_eq!(check(&json!({ "parts": { "card.age": false, "of.a.newer.client": 7 } }), &was).unwrap(), [""; 0]);
        let hides = json!({ "parts": { "open.subtasks": "hidden" } });
        assert_eq!(check(&hides, &was).unwrap(), ["open.subtasks"]);
        assert_eq!(check(&hides, &hides).unwrap(), [""; 0]);
        assert_eq!(check(&was, &hides).unwrap(), ["open.subtasks"]);
    }

    #[test]
    fn what_an_earlier_version_hid_stays_hidden() {
        let mut look = json!({ "layout": "lanes", "hide": ["ages", "agentKey"], "preset": "everyday",
            "visibility": { "previousTask": true, "reviewEvidence": false }, "parts": { "card.age": true } });
        carry_over(&mut look);
        assert_eq!(look, json!({ "layout": "lanes", "parts": { "card.age": true, "new.agentKey": false, "new.loadHandoff": false,
            "new.managePrompts": false, "open.timeline": "hidden", "open.work": "hidden", "open.checks": "hidden" } }));
        let mut plain = json!({ "classic": false, "layout": "control", "palette": "editor" });
        let kept = plain.clone();
        carry_over(&mut plain);
        assert_eq!(plain, kept);
    }
}
