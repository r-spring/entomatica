//! What the board shows, one part at a time. Every part of the board's page that can be shown,
//! hidden or set is a row of one list, `clients/vscode/media/board/parts.json`, which the Settings
//! page draws from too. Here a value is checked against its row before it is kept, so that a word
//! typed wrong is refused and not kept as if it worked.
//!
//! The values are in the look every board and client shares (`home::look`), under `parts`. Colours,
//! layouts, saved themes and recipes that a client keeps beside them are its own, and stay as they are.
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fmt::Write as _;
use std::sync::OnceLock;

const LIST: &str = include_str!("../clients/vscode/media/board/parts.json");

/// How a section of an open card is drawn.
const SECTION: [&str; 3] = ["shown", "collapsed", "hidden"];

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Switch,
    Section,
    Choice,
    Number,
    Color,
    Font,
    Theme,
}

#[derive(Debug, Deserialize)]
pub struct Part {
    pub id: String,
    name: String,
    #[serde(default)]
    kind: Kind,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    choices: Vec<(String, String)>,
    #[serde(default)]
    min: i64,
    #[serde(default)]
    max: i64,
    /// It cannot be turned off: a question, a stop, an error, a permission you gave.
    #[serde(default)]
    always: bool,
    /// Only the user sets it, never a session.
    #[serde(default)]
    pub person: bool,
    /// Kept under this name of the look itself and not among the parts.
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    tip: String,
}

#[derive(Deserialize)]
struct List {
    groups: Vec<(String, String)>,
    parts: Vec<Part>,
}

fn list() -> &'static List {
    static READ: OnceLock<List> = OnceLock::new();
    READ.get_or_init(|| serde_json::from_str(LIST).expect("the list of parts is part of this program"))
}

/// The part with this id.
pub fn part(id: &str) -> Result<&'static Part> {
    list().parts.iter().find(|p| p.id == id).with_context(|| {
        let word = id.rsplit('.').next().unwrap_or(id).to_lowercase();
        let near: Vec<&str> = list()
            .parts
            .iter()
            .filter(|p| !word.is_empty() && p.id.to_lowercase().contains(&word))
            .take(5)
            .map(|p| p.id.as_str())
            .collect();
        let near = match near.is_empty() {
            true => String::new(),
            false => format!(" Did you mean {}?", near.join(", ")),
        };
        format!("The board has no part {id}.{near}  entomatica look parts  lists them")
    })
}

impl Part {
    fn standard(&self) -> Value {
        match (self.kind, &self.default) {
            (Kind::Switch, Value::Null) => json!(true),
            (Kind::Section, Value::Null) => json!(SECTION[0]),
            (_, value) => value.clone(),
        }
    }

    fn choices(&self) -> Vec<&str> {
        match self.kind {
            Kind::Section => SECTION.to_vec(),
            _ => self.choices.iter().map(|(value, _)| value.as_str()).collect(),
        }
    }

    /// What it takes, in words.
    fn takes(&self) -> String {
        match self.kind {
            Kind::Switch => "on or off".into(),
            Kind::Section | Kind::Choice => {
                let all: Vec<&str> = self.choices().into_iter().filter(|c| !c.is_empty()).collect();
                format!("one of {}", all.join(", "))
            }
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
            (Kind::Color, Value::String(s)) => s
                .strip_prefix('#')
                .is_some_and(|hex| matches!(hex.len(), 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())),
            (Kind::Font, Value::String(s)) => font(s),
            (Kind::Theme, Value::String(s)) => {
                !s.trim().is_empty() && s.len() <= 200 && !s.chars().any(char::is_control)
            }
            _ => false,
        }
    }

    fn check(&self, value: &Value) -> Result<()> {
        ensure!(!self.always, "{} ({}) is always shown, so there is nothing to set", self.id, self.name);
        ensure!(self.fits(value), "{} ({}) takes {}", self.id, self.name, self.takes());
        Ok(())
    }

    /// A value typed at a terminal, checked.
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

    /// Its value in this look, and whether that is one of the user's own. One that no longer fits
    /// counts as none.
    fn value(&self, look: &Value) -> (Value, bool) {
        let kept = match &self.at {
            Some(name) => look.get(name),
            None => look.get("parts").and_then(|parts| parts.get(&self.id)),
        };
        match kept.filter(|value| !self.always && self.fits(value)) {
            Some(value) => (value.clone(), *value != self.standard()),
            None => (self.standard(), false),
        }
    }

    pub fn say(&self, value: &Value) -> String {
        match value {
            Value::Bool(true) => "on".into(),
            Value::Bool(false) => "off".into(),
            Value::Null => "as the theme or layout sets it".into(),
            Value::String(s) => match self.choices.iter().find(|(value, _)| value.is_empty()) {
                Some((_, name)) if s.is_empty() => name.to_lowercase(),
                _ => s.clone(),
            },
            other => other.to_string(),
        }
    }
}

// Names of letters, digits, spaces, dashes and underscores, each in quotes or not, with commas
// between them: nothing that could end the style it is put in.
fn font(text: &str) -> bool {
    let name = |s: &str| {
        let s = s.trim();
        let bare = ['"', '\'']
            .into_iter()
            .find_map(|q| s.strip_prefix(q).and_then(|s| s.strip_suffix(q)))
            .unwrap_or(s);
        !bare.trim().is_empty()
            && !bare.starts_with(' ')
            && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b))
    };
    text.len() <= 160 && text.split(',').all(name)
}

/// The value of one part in this look.
pub fn get(look: &Value, id: &str) -> Result<Value> {
    Ok(part(id)?.value(look).0)
}

/// Keep a value for a part, or with none go back to what it is without one.
pub fn set(look: &mut Value, id: &str, value: Option<Value>) -> Result<()> {
    let part = part(id)?;
    if let Some(value) = &value {
        part.check(value)?;
    }
    let look = look.as_object_mut().context("The look is not a JSON object")?;
    let (home, key) = match &part.at {
        Some(name) => (&mut *look, name.as_str()),
        None => {
            let parts = look.entry("parts").or_insert_with(|| json!({}));
            if !parts.is_object() {
                *parts = json!({});
            }
            (parts.as_object_mut().context("The parts are not a JSON object")?, id)
        }
    };
    match value {
        Some(value) => home.insert(key.to_owned(), value),
        None => home.remove(key),
    };
    if look.get("parts").and_then(Value::as_object).is_some_and(Map::is_empty) {
        look.remove("parts");
    }
    Ok(())
}

/// Check the parts of a whole look a client wrote. A part this version does not know is left as it
/// is: a newer client's. Returns the parts that only the user sets and that are not as they were.
pub fn check(look: &Value, was: &Value) -> Result<Vec<&'static str>> {
    let Some(parts) = look.get("parts") else { return Ok(changed(look, was)) };
    let parts = parts.as_object().context("The look's parts must be a JSON object")?;
    for (id, value) in parts {
        if let Ok(part) = part(id) {
            part.check(value)?;
        }
    }
    Ok(changed(look, was))
}

fn changed(look: &Value, was: &Value) -> Vec<&'static str> {
    let own = list().parts.iter().filter(|p| p.person);
    own.filter(|p| p.value(look).0 != p.value(was).0).map(|p| p.id.as_str()).collect()
}

/// What earlier versions kept in other words becomes the parts it stood for: the marks left out in
/// Appearance (`hide`), the controls switched by name (`visibility`) and Everyday (`preset`).
pub fn carry_over(look: &mut Value) {
    const HIDE: [(&str, &str); 4] = [
        ("ages", "card.age"),
        ("providerBadges", "card.agentBadge"),
        ("providerStrip", "strip.agents"),
        ("agentKey", "new.agentKey"),
    ];
    const NAMED: [(&str, &str); 10] = [
        ("loadHandoff", "new.loadHandoff"),
        ("previousTask", "new.previousTask"),
        ("previousTask", "new.mention"),
        ("promptManage", "new.managePrompts"),
        ("timeline", "open.timeline"),
        ("cardUsage", "card.usage"),
        ("scheduleReset", "act.schedule"),
        ("reviewEvidence", "open.work"),
        ("reviewEvidence", "open.checks"),
        ("activity", "ws.tracksLog"),
    ];
    let Some(top) = look.as_object_mut() else { return };
    let (hide, named, preset) = (top.remove("hide"), top.remove("visibility"), top.remove("preset"));
    let everyday = preset.is_some_and(|p| p == "everyday");
    let mut off: Vec<&str> = Vec::new();
    for (word, id) in HIDE {
        if hide.as_ref().and_then(Value::as_array).is_some_and(|all| all.iter().any(|x| x == word)) {
            off.push(id);
        }
    }
    for (i, (word, id)) in NAMED.into_iter().enumerate() {
        let own = named.as_ref().and_then(|n| n.get(word)).and_then(Value::as_bool);
        // Everyday left out the first four (five here), unless one was switched on by name.
        if !own.unwrap_or(!(everyday && i < 5)) {
            off.push(id);
        }
    }
    for id in off {
        if look.get("parts").and_then(|parts| parts.get(id)).is_some() {
            continue;
        }
        let hidden = part(id).map(|p| if p.kind == Kind::Section { json!(SECTION[2]) } else { json!(false) });
        if let Ok(hidden) = hidden {
            let _ = set(look, id, Some(hidden));
        }
    }
}

/// Every part with its value in this look, for a program.
pub fn parts_json(look: &Value) -> Value {
    let groups = list().groups.iter().map(|(id, name)| {
        let parts: Vec<Value> = in_group(id)
            .map(|p| {
                let (value, own) = p.value(look);
                let mut row = json!({ "id": p.id, "name": p.name, "value": value, "default": p.standard() });
                let more = row.as_object_mut().expect("just made");
                if p.always {
                    more.insert("always".into(), json!(true));
                } else {
                    more.insert("changed".into(), json!(own));
                    more.insert("takes".into(), json!(p.takes()));
                }
                if p.person {
                    more.insert("person".into(), json!(true));
                }
                if !p.tip.is_empty() {
                    more.insert("about".into(), json!(p.tip));
                }
                row
            })
            .collect();
        json!({ "group": id, "name": name, "parts": parts })
    });
    json!({ "groups": groups.collect::<Vec<_>>() })
}

fn in_group(group: &str) -> impl Iterator<Item = &'static Part> + '_ {
    list().parts.iter().filter(move |p| p.id.split('.').next() == Some(group))
}

/// Every part with its value in this look, for a person.
pub fn parts_text(look: &Value) -> String {
    let mut out = String::from(
        "Every part of the board, and how it is set. * marks what is not the default.\n\
         Set one with  entomatica look set ID VALUE,  and put it back with  entomatica look unset ID.\n",
    );
    for (id, name) in &list().groups {
        let _ = writeln!(out, "\n{name}");
        for p in in_group(id).filter(|p| !p.always) {
            let (value, own) = p.value(look);
            let mut takes = match p.kind {
                Kind::Switch => String::new(),
                _ => format!("  ({})", p.takes()),
            };
            if p.person {
                takes.push_str("  (only the user sets it)");
            }
            let mark = if own { '*' } else { ' ' };
            let _ = writeln!(out, " {mark}{:<24} {:<10} {}{takes}", p.id, p.say(&value), p.name);
        }
        let always: Vec<&str> = in_group(id).filter(|p| p.always).map(|p| p.name.as_str()).collect();
        if !always.is_empty() {
            let _ = writeln!(out, "  Always shown: {}", always.join(" · "));
        }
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
        for (id, text) in [
            ("card.age", "maybe"),
            ("card.chipsMost", "99"),
            ("open.work", "gone"),
            ("color.accent", "red"),
            ("size.font", "Arial; } body { display: none"),
            ("bar.settings", "off"),
        ] {
            assert!(read(id, text).is_err(), "{id} took {text}");
        }
        assert!(part("card.agee").unwrap_err().to_string().contains("no part card.agee"));

        for (id, text) in [("card.age", "off"), ("open.work", "collapsed"), ("color.accent", "#ff8800"), ("layout.board", "lanes")] {
            let value = read(id, text).unwrap();
            set(&mut look, id, Some(value)).unwrap();
        }
        assert_eq!(
            look,
            json!({ "palette": "soft", "recipes": [1], "layout": "lanes",
                    "parts": { "card.age": false, "open.work": "collapsed", "color.accent": "#ff8800" } })
        );
        assert_eq!(get(&look, "card.age").unwrap(), json!(false));
        assert_eq!(get(&look, "card.agent").unwrap(), json!(true));
        for id in ["card.age", "open.work", "color.accent", "layout.board"] {
            set(&mut look, id, None).unwrap();
        }
        assert_eq!(look, json!({ "palette": "soft", "recipes": [1] }));
    }

    #[test]
    fn a_whole_look_is_checked_and_says_what_only_the_user_sets() {
        let was = json!({});
        assert!(check(&json!({ "parts": { "card.age": 3 } }), &was).is_err());
        assert!(check(&json!({ "parts": { "bar.settings": false } }), &was).is_err());
        assert_eq!(check(&json!({ "parts": { "card.age": false, "of.a.newer.client": 7 } }), &was).unwrap(), [""; 0]);
        let hides = json!({ "parts": { "open.subtasks": "hidden" } });
        assert_eq!(check(&hides, &was).unwrap(), ["open.subtasks"]);
        assert_eq!(check(&hides, &hides).unwrap(), [""; 0]);
        // Taken out again without a word is a change too.
        assert_eq!(check(&was, &hides).unwrap(), ["open.subtasks"]);
    }

    #[test]
    fn what_an_earlier_version_hid_stays_hidden() {
        let mut look = json!({ "layout": "lanes", "hide": ["ages", "agentKey"], "preset": "everyday",
            "visibility": { "previousTask": true, "reviewEvidence": false }, "parts": { "card.age": true } });
        carry_over(&mut look);
        assert_eq!(
            look,
            json!({ "layout": "lanes", "parts": { "card.age": true, "new.agentKey": false, "new.loadHandoff": false,
                "new.managePrompts": false, "open.timeline": "hidden", "open.work": "hidden", "open.checks": "hidden" } })
        );
        let mut plain = json!({ "classic": false, "layout": "control", "palette": "editor" });
        let kept = plain.clone();
        carry_over(&mut plain);
        assert_eq!(plain, kept);
    }
}
