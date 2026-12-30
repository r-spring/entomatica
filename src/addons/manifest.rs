//! Manifest v2 schema, capability catalog, and strict pure validation.

use super::codec::decode_object_no_dups;
use crate::util::path::is_windows_reserved_bytes;
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const PROTOCOL: u8 = 2;
pub(crate) const MANIFEST_MAX_BYTES: usize = 65_536;

const VALID_TARGETS: &[&str] = &["windows-x64", "linux-x64", "linux-arm64", "node"];
const VALID_PLACEMENTS: &[&str] = &["tab", "floating", "sidebar"];
const VALID_MOUNTS: &[&str] = &[
    "bar.pill",
    "card.badge",
    "composer.advisor",
    "composer.action",
    "settings.section",
];
const VALID_RETENTIONS: &[&str] = &["volatile", "7d", "30d", "90d", "keep"];

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(crate) enum Capability {
    #[serde(rename = "telemetry.lifecycle")]
    TelemetryLifecycle,
    #[serde(rename = "telemetry.shape")]
    TelemetryShape,
    #[serde(rename = "telemetry.model")]
    TelemetryModel,
    #[serde(rename = "telemetry.usage")]
    TelemetryUsage,
    #[serde(rename = "telemetry.outcome")]
    TelemetryOutcome,
    #[serde(rename = "board.tasks")]
    BoardTasks,
    #[serde(rename = "board.processes")]
    BoardProcesses,
    #[serde(rename = "board.activity")]
    BoardActivity,
    #[serde(rename = "board.multi")]
    BoardMulti,
    #[serde(rename = "inspect.ondemand")]
    InspectOndemand,
    #[serde(rename = "action.focus")]
    ActionFocus,
    #[serde(rename = "action.advise")]
    ActionAdvise,
    #[serde(rename = "action.propose_plan")]
    ActionProposePlan,
    #[serde(rename = "action.record_verdict")]
    ActionRecordVerdict,
    #[serde(rename = "ui.slots")]
    UiSlots,
    #[serde(rename = "ui.panel")]
    UiPanel,
}

impl Capability {
    pub(crate) const ALL: [Self; 16] = [
        Self::TelemetryLifecycle,
        Self::TelemetryShape,
        Self::TelemetryModel,
        Self::TelemetryUsage,
        Self::TelemetryOutcome,
        Self::BoardTasks,
        Self::BoardProcesses,
        Self::BoardActivity,
        Self::BoardMulti,
        Self::InspectOndemand,
        Self::ActionFocus,
        Self::ActionAdvise,
        Self::ActionProposePlan,
        Self::ActionRecordVerdict,
        Self::UiSlots,
        Self::UiPanel,
    ];

    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::TelemetryLifecycle => "telemetry.lifecycle",
            Self::TelemetryShape => "telemetry.shape",
            Self::TelemetryModel => "telemetry.model",
            Self::TelemetryUsage => "telemetry.usage",
            Self::TelemetryOutcome => "telemetry.outcome",
            Self::BoardTasks => "board.tasks",
            Self::BoardProcesses => "board.processes",
            Self::BoardActivity => "board.activity",
            Self::BoardMulti => "board.multi",
            Self::InspectOndemand => "inspect.ondemand",
            Self::ActionFocus => "action.focus",
            Self::ActionAdvise => "action.advise",
            Self::ActionProposePlan => "action.propose_plan",
            Self::ActionRecordVerdict => "action.record_verdict",
            Self::UiSlots => "ui.slots",
            Self::UiPanel => "ui.panel",
        }
    }

    #[must_use]
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "telemetry.lifecycle" => Some(Self::TelemetryLifecycle),
            "telemetry.shape" => Some(Self::TelemetryShape),
            "telemetry.model" => Some(Self::TelemetryModel),
            "telemetry.usage" => Some(Self::TelemetryUsage),
            "telemetry.outcome" => Some(Self::TelemetryOutcome),
            "board.tasks" => Some(Self::BoardTasks),
            "board.processes" => Some(Self::BoardProcesses),
            "board.activity" => Some(Self::BoardActivity),
            "board.multi" => Some(Self::BoardMulti),
            "inspect.ondemand" => Some(Self::InspectOndemand),
            "action.focus" => Some(Self::ActionFocus),
            "action.advise" => Some(Self::ActionAdvise),
            "action.propose_plan" => Some(Self::ActionProposePlan),
            "action.record_verdict" => Some(Self::ActionRecordVerdict),
            "ui.slots" => Some(Self::UiSlots),
            "ui.panel" => Some(Self::UiPanel),
            _ => None,
        }
    }

    #[must_use]
    pub(crate) const fn tier(self) -> u8 {
        match self {
            Self::TelemetryLifecycle
            | Self::TelemetryShape
            | Self::TelemetryModel
            | Self::TelemetryUsage
            | Self::TelemetryOutcome => 1,
            Self::BoardTasks
            | Self::BoardProcesses
            | Self::BoardActivity
            | Self::BoardMulti
            | Self::InspectOndemand => 2,
            Self::ActionFocus
            | Self::ActionAdvise
            | Self::ActionProposePlan
            | Self::ActionRecordVerdict => 3,
            Self::UiSlots | Self::UiPanel => 4,
        }
    }

    #[must_use]
    pub(crate) const fn is_stream_topic(self) -> bool {
        matches!(
            self,
            Self::TelemetryLifecycle
                | Self::TelemetryShape
                | Self::TelemetryModel
                | Self::TelemetryUsage
                | Self::TelemetryOutcome
                | Self::BoardTasks
                | Self::BoardProcesses
                | Self::BoardActivity
        )
    }

    #[must_use]
    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::TelemetryLifecycle => "Observe anonymous task state changes and durations.",
            Self::TelemetryShape => "Observe task type and difficulty scores (no prompt text).",
            Self::TelemetryModel => "Observe which model, effort, and permission class ran.",
            Self::TelemetryUsage => "Observe token counts, latency breakdowns, and data gaps.",
            Self::TelemetryOutcome => "Observe pass/miss verdicts, check totals, and rework counts.",
            Self::BoardTasks => "Read live task cards, titles, worktrees, and dependencies.",
            Self::BoardProcesses => "Watch every child process each task starts and what it does.",
            Self::BoardActivity => {
                "Watch subagents, active tools, file touches, clashes, and context usage."
            }
            Self::BoardMulti => "Access all trusted Entomatica boards (not just one).",
            Self::InspectOndemand => {
                "Load redacted chat, terminal, tool output, or diffs only when you click."
            }
            Self::ActionFocus => {
                "Jump back to a task's session or open its files when you double-click."
            }
            Self::ActionAdvise => {
                "Show advisory recommendations in the New Task composer and cards."
            }
            Self::ActionProposePlan => {
                "Send a draft plan into Plan Review for your editing and confirmation."
            }
            Self::ActionRecordVerdict => {
                "Save a verdict or tag you pick inside the add-on UI back to the board."
            }
            Self::UiSlots => "Add controls and badges inside Entomatica's board UI.",
            Self::UiPanel => "Open an interactive view inside Entomatica.",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    Bundle,
    Companion,
    Hybrid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publisher {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) ed25519: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PanelDecl {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) entry: String,
    #[serde(default)]
    pub(crate) placement: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) placements: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_placement: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SlotDecl {
    pub(crate) id: String,
    pub(crate) mount: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct UiDecl {
    pub(crate) panels: Vec<PanelDecl>,
    pub(crate) slots: Vec<SlotDecl>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct StorageDecl {
    #[serde(default)]
    pub(crate) requested: bool,
    #[serde(default)]
    pub(crate) retention_options: Vec<String>,
    #[serde(default)]
    pub(crate) default_retention: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) schema: u8,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) publisher: Publisher,
    pub(crate) mode: Mode,
    #[serde(default)]
    pub(crate) entry: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) requires: Vec<Capability>,
    #[serde(default)]
    pub(crate) optional: Vec<Capability>,
    #[serde(default)]
    pub(crate) ui: UiDecl,
    #[serde(default)]
    pub(crate) storage: StorageDecl,
}

#[must_use]
pub(crate) fn valid_id_bytes(bytes: &[u8]) -> bool {
    if !(3..=64).contains(&bytes.len()) {
        return false;
    }
    let mut seen_dot = false;
    let mut seg_start = 0;
    let mut i = 0;
    while i <= bytes.len() {
        if i == bytes.len() || bytes[i] == b'.' {
            if i < bytes.len() {
                seen_dot = true;
            }
            let seg = &bytes[seg_start..i];
            if seg.is_empty()
                || !seg[0].is_ascii_lowercase()
                || seg[seg.len() - 1] == b'-'
            {
                return false;
            }
            seg_start = i + 1;
        } else {
            let b = bytes[i];
            if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                return false;
            }
        }
        i += 1;
    }
    seen_dot
}

#[must_use]
pub(crate) fn valid_id(id: &str) -> bool {
    valid_id_bytes(id.as_bytes())
}

#[must_use]
pub(crate) fn valid_version(version: &str) -> bool {
    version.split('.').count() == 3
        && version.split('.').all(|n| {
            (n == "0" || !n.starts_with('0'))
                && !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u32>().is_ok()
        })
}

#[must_use]
pub(crate) fn valid_rel_path_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes[0] == b'/' || bytes[bytes.len() - 1] == b'/' {
        return false;
    }
    let mut seg_start = 0;
    let mut i = 0;
    while i <= bytes.len() {
        if i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' || b == 0 || b == b':' || b < 0x20 || b == 0x7f {
                return false;
            }
        }
        if i == bytes.len() || bytes[i] == b'/' {
            let seg = &bytes[seg_start..i];
            if seg.is_empty()
                || seg == b"."
                || seg == b".."
                || seg[seg.len() - 1] == b'.'
                || seg[seg.len() - 1] == b' '
                || is_windows_reserved_bytes(seg)
            {
                return false;
            }
            seg_start = i + 1;
        }
        i += 1;
    }
    true
}

#[must_use]
pub(crate) fn valid_rel_path(rel: &str) -> bool {
    valid_rel_path_bytes(rel.as_bytes())
}

fn valid_ed25519_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_printable_text(s: &str, min_chars: usize, max_chars: usize) -> bool {
    let count = s.chars().count();
    (min_chars..=max_chars).contains(&count)
        && (min_chars == 0 || !s.trim().is_empty())
        && s.chars().all(|c| !c.is_control())
}

fn valid_local_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Parses and validates a Protocol 2 `manifest.json` payload.
pub(crate) fn parse_manifest(bytes: &[u8]) -> Result<Manifest> {
    ensure!(bytes.len() <= MANIFEST_MAX_BYTES, "Manifest exceeds 64 KiB");
    let raw = decode_object_no_dups(bytes)
        .map_err(|_| anyhow!("Invalid manifest JSON or duplicate key"))?;
    let mut manifest: Manifest = serde_json::from_value(raw)
        .map_err(|_| anyhow!("Invalid manifest schema or unexpected field"))?;

    ensure!(manifest.schema == PROTOCOL, "Unsupported manifest schema");
    ensure!(valid_id(&manifest.id), "Invalid add-on ID");
    ensure!(valid_version(&manifest.version), "Invalid add-on version");
    ensure!(
        valid_printable_text(&manifest.name, 1, 64),
        "Invalid add-on name"
    );
    ensure!(
        valid_printable_text(&manifest.description, 0, 280),
        "Invalid add-on description"
    );
    ensure!(
        valid_printable_text(&manifest.publisher.name, 1, 64),
        "Invalid publisher name"
    );
    if let Some(ref key) = manifest.publisher.ed25519 {
        ensure!(valid_ed25519_hex(key), "Invalid publisher ed25519 key");
    }

    for (target, rel) in &manifest.entry {
        ensure!(
            VALID_TARGETS.contains(&target.as_str()),
            "Unsupported entry target"
        );
        ensure!(valid_rel_path(rel), "Invalid entry path");
    }

    let mut seen_caps = BTreeSet::new();
    for cap in manifest.requires.iter().chain(&manifest.optional) {
        ensure!(seen_caps.insert(*cap), "Duplicate capability in manifest");
    }

    if !manifest.ui.panels.is_empty() {
        ensure!(
            seen_caps.contains(&Capability::UiPanel),
            "ui.panels requires ui.panel capability"
        );
        let mut seen_panels = BTreeSet::new();
        for panel in &mut manifest.ui.panels {
            ensure!(valid_local_id(&panel.id), "Invalid panel ID");
            ensure!(seen_panels.insert(panel.id.clone()), "Duplicate panel ID");
            ensure!(
                valid_printable_text(&panel.title, 1, 64),
                "Invalid panel title"
            );
            ensure!(
                valid_rel_path(&panel.entry) && panel.entry.starts_with("ui/"),
                "Invalid panel entry path"
            );
            let mut seen_placements = BTreeSet::new();
            for p in &panel.placements {
                ensure!(
                    VALID_PLACEMENTS.contains(&p.as_str()),
                    "Invalid panel placement"
                );
                ensure!(seen_placements.insert(p.as_str()), "Duplicate panel placement");
            }
            if let Some(ref def) = panel.default_placement {
                ensure!(
                    VALID_PLACEMENTS.contains(&def.as_str()),
                    "Invalid default_placement"
                );
                if !panel.placements.is_empty() {
                    ensure!(
                        panel.placements.contains(def),
                        "default_placement must be listed in placements"
                    );
                }
            }
            if panel.placement.is_empty() {
                if let Some(ref def) = panel.default_placement {
                    panel.placement = def.clone();
                } else if let Some(first) = panel.placements.first() {
                    panel.placement = first.clone();
                }
            }
            ensure!(
                VALID_PLACEMENTS.contains(&panel.placement.as_str()),
                "Invalid panel placement"
            );
            if panel.default_placement.is_none() {
                panel.default_placement = Some(panel.placement.clone());
            }
        }
    }

    if !manifest.ui.slots.is_empty() {
        ensure!(
            seen_caps.contains(&Capability::UiSlots),
            "ui.slots requires ui.slots capability"
        );
        let mut seen_slots = BTreeSet::new();
        for slot in &manifest.ui.slots {
            ensure!(valid_local_id(&slot.id), "Invalid slot ID");
            ensure!(seen_slots.insert(slot.id.as_str()), "Duplicate slot ID");
            ensure!(
                VALID_MOUNTS.contains(&slot.mount.as_str()),
                "Invalid slot mount"
            );
        }
    }

    let mut seen_ret = BTreeSet::new();
    for opt in &manifest.storage.retention_options {
        ensure!(
            VALID_RETENTIONS.contains(&opt.as_str()),
            "Invalid retention option"
        );
        ensure!(seen_ret.insert(opt.as_str()), "Duplicate retention option");
    }
    if let Some(ref def) = manifest.storage.default_retention {
        ensure!(
            manifest.storage.retention_options.contains(def),
            "default_retention must be in retention_options"
        );
    }

    Ok(manifest)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(16)]
    fn manifest_id_and_rel_path_safe() {
        let raw_path: [u8; 5] = kani::any();
        if valid_rel_path_bytes(&raw_path) {
            assert!(raw_path[0] != b'/');
            assert!(raw_path[4] != b'/');
            let mut i = 0;
            while i < raw_path.len() {
                let b = raw_path[i];
                assert!(b != b'\\' && b != 0 && b != b':' && b >= 0x20 && b != 0x7f);
                i += 1;
            }
            assert!(!is_windows_reserved_bytes(&raw_path));
        }

        let raw_id: [u8; 4] = kani::any();
        if valid_id_bytes(&raw_id) {
            assert!(raw_id[0].is_ascii_lowercase());
            assert!(raw_id[3] != b'.' && raw_id[3] != b'-');
            let mut has_dot = false;
            let mut i = 0;
            while i < raw_id.len() {
                let b = raw_id[i];
                assert!(b != b'/' && b != b'\\' && b != 0);
                if b == b'.' {
                    has_dot = true;
                }
                i += 1;
            }
            assert!(has_dot);
        }

        assert!(!valid_rel_path(".."));
        assert!(!valid_rel_path("../x"));
        assert!(!valid_rel_path("a/../b"));
        assert!(!valid_rel_path("a\\b"));
        assert!(!valid_rel_path("/a"));
        assert!(!valid_rel_path("a\0b"));
        assert!(!valid_rel_path("CON"));
        assert!(!valid_rel_path("ui/nul.txt"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "schema": 2,
        "id": "example.spatial-monitor",
        "name": "Spatial Monitor",
        "version": "0.1.0",
        "description": "Synthetic monitor add-on for validation tests.",
        "publisher": { "name": "Example Publisher", "ed25519": null },
        "mode": "hybrid",
        "entry": {
            "windows-x64": "bin/windows-x64/spatial-monitor.exe",
            "linux-x64": "bin/linux-x64/spatial-monitor"
        },
        "requires": ["telemetry.lifecycle"],
        "optional": ["board.tasks", "ui.slots", "ui.panel"],
        "ui": {
            "panels": [
                { "id": "monitor", "title": "Spatial Monitor", "entry": "ui/index.html", "placement": "tab" }
            ],
            "slots": [
                { "id": "status-pill", "mount": "bar.pill" }
            ]
        },
        "storage": {
            "requested": true,
            "retention_options": ["volatile", "7d", "30d"],
            "default_retention": "30d"
        }
    }"#;

    #[test]
    fn capability_metadata_round_trips() {
        for cap in Capability::ALL {
            assert_eq!(Capability::parse(cap.as_str()), Some(cap));
            assert!((1..=4).contains(&cap.tier()));
            assert!(!cap.summary().is_empty());
        }
        assert!(Capability::TelemetryLifecycle.is_stream_topic());
        assert!(Capability::BoardActivity.is_stream_topic());
        assert!(!Capability::BoardMulti.is_stream_topic());
        assert!(!Capability::UiPanel.is_stream_topic());
    }

    #[test]
    fn valid_manifest_parses_and_invalid_rejected() -> Result<()> {
        let m = parse_manifest(SAMPLE.as_bytes())?;
        assert_eq!(m.schema, PROTOCOL);
        assert_eq!(m.id, "example.spatial-monitor");
        assert_eq!(m.mode, Mode::Hybrid);
        assert_eq!(m.ui.panels.len(), 1);
        assert_eq!(m.ui.slots.len(), 1);

        let bad_cases = [
            SAMPLE.replace("\"schema\": 2", "\"schema\": 1"),
            SAMPLE.replace("example.spatial-monitor", "../bad"),
            SAMPLE.replace("0.1.0", "01.0.0"),
            SAMPLE.replace("null", "\"ABCDEF\""),
            SAMPLE.replace("bin/linux-x64/spatial-monitor", "bin/../escape"),
            SAMPLE.replace("bin/linux-x64/spatial-monitor", "bin/CON.exe"),
            SAMPLE.replace("ui/index.html", "other/index.html"),
            SAMPLE.replace("\"ui.panel\"", "\"action.focus\""),
            SAMPLE.replace("\"ui.slots\"", "\"action.advise\""),
            SAMPLE.replace("\"bar.pill\"", "\"bad.mount\""),
            SAMPLE.replace("\"tab\"", "\"popup\""),
            SAMPLE.replace("\"default_retention\": \"30d\"", "\"default_retention\": \"90d\""),
            SAMPLE.replace(
                "\"board.tasks\"",
                "\"telemetry.lifecycle\"",
            ),
            SAMPLE.replacen('{', "{\"extra\": true,", 1),
            SAMPLE.replacen('{', "{\"schema\": 2,", 1),
            " ".repeat(MANIFEST_MAX_BYTES + 1),
        ];
        for bad in bad_cases {
            assert!(parse_manifest(bad.as_bytes()).is_err(), "accepted bad manifest: {bad}");
        }

        // Cross-platform Node.js entry and multi-placement panel with default_placement.
        let node_manifest = r#"{
            "schema": 2,
            "id": "example.node-monitor",
            "name": "Spatial Monitor",
            "version": "2.0.0",
            "description": "3D spatial monitor add-on.",
            "publisher": { "name": "Example Publisher", "ed25519": null },
            "mode": "hybrid",
            "entry": { "node": "addon.js" },
            "requires": ["board.tasks", "ui.panel"],
            "optional": ["ui.slots"],
            "ui": {
                "panels": [
                    {
                        "id": "monitor",
                        "title": "Spatial Monitor",
                        "entry": "ui/page.html",
                        "placements": ["floating", "tab", "sidebar"],
                        "default_placement": "floating"
                    }
                ],
                "slots": [
                    { "id": "status_pill", "mount": "bar.pill" }
                ]
            },
            "storage": {
                "requested": true,
                "retention_options": ["volatile", "30d"],
                "default_retention": "30d"
            }
        }"#;
        let parsed = parse_manifest(node_manifest.as_bytes())?;
        assert_eq!(parsed.entry.get("node").map(String::as_str), Some("addon.js"));
        assert_eq!(parsed.ui.panels[0].placement, "floating");
        assert_eq!(parsed.ui.panels[0].default_placement.as_deref(), Some("floating"));
        assert_eq!(parsed.ui.panels[0].placements, vec!["floating", "tab", "sidebar"]);

        // Reject invalid default_placement not in placements, or traversal in node entry.
        assert!(parse_manifest(
            node_manifest.replace("\"default_placement\": \"floating\"", "\"default_placement\": \"popup\"").as_bytes()
        ).is_err());
        assert!(parse_manifest(
            node_manifest.replace("\"node\": \"addon.js\"", "\"node\": \"../escape.js\"").as_bytes()
        ).is_err());
        Ok(())
    }
}
