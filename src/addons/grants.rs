//! Fail-closed capability grant decisions and re-approval checks for Protocol 2.

use super::manifest::{Capability, Manifest, PROTOCOL};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "boards", rename_all = "snake_case")]
pub(crate) enum BoardScope {
    All,
    Specific(Vec<String>),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantRecord {
    pub(crate) addon_id: String,
    pub(crate) manifest_digest: String,
    pub(crate) publisher_key: Option<String>,
    pub(crate) grant_epoch: u64,
    pub(crate) enabled: bool,
    pub(crate) auto_start: bool,
    pub(crate) granted: Vec<Capability>,
    pub(crate) board_scope: BoardScope,
    pub(crate) retention: String,
}

/// Core fail-closed authorization predicate. Every prerequisite must hold simultaneously.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub(crate) const fn allow_capability(
    enabled: bool,
    trusted_board: bool,
    active_epoch: u64,
    grant_epoch: u64,
    protocol: u8,
    cap_in_manifest: bool,
    cap_granted: bool,
    board_allowed: bool,
) -> bool {
    enabled
        && trusted_board
        && active_epoch == grant_epoch
        && protocol == PROTOCOL
        && cap_in_manifest
        && cap_granted
        && board_allowed
}

/// Checks whether `record` permits `cap` on `board_id` under `manifest` and `active_epoch`.
#[must_use]
pub(crate) fn check_grant(
    record: &GrantRecord,
    manifest: &Manifest,
    active_epoch: u64,
    cap: Capability,
    board_id: Option<&str>,
    board_trusted: bool,
) -> bool {
    let cap_in_manifest = manifest.requires.contains(&cap) || manifest.optional.contains(&cap);
    let cap_granted = record.granted.contains(&cap);
    let board_allowed = match (board_id, &record.board_scope) {
        (None, _) => true,
        (Some("*"), BoardScope::All) => record.granted.contains(&Capability::BoardMulti),
        (Some("*"), BoardScope::Specific(_)) => false,
        (Some(id), BoardScope::All) => !id.is_empty(),
        (Some(id), BoardScope::Specific(boards)) => boards.iter().any(|b| b == id),
    };
    allow_capability(
        record.enabled,
        board_trusted,
        active_epoch,
        record.grant_epoch,
        manifest.schema,
        cap_in_manifest,
        cap_granted,
        board_allowed,
    )
}

/// Returns `true` when updating to `next_manifest` / `requested_caps` requires fresh user approval.
#[must_use]
pub(crate) fn requires_reapproval(
    existing: &GrantRecord,
    next_manifest: &Manifest,
    requested_caps: &[Capability],
) -> bool {
    if existing.addon_id != next_manifest.id {
        return true;
    }
    if existing.publisher_key != next_manifest.publisher.ed25519 {
        return true;
    }
    if next_manifest
        .requires
        .iter()
        .any(|c| !existing.granted.contains(c))
    {
        return true;
    }
    if requested_caps.iter().any(|c| {
        !existing.granted.contains(c)
            || (!next_manifest.requires.contains(c) && !next_manifest.optional.contains(c))
    }) {
        return true;
    }
    false
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn capability_requires_every_prerequisite() {
        let enabled = kani::any();
        let trusted_board = kani::any();
        let active_epoch = kani::any();
        let grant_epoch = kani::any();
        let protocol = kani::any();
        let cap_in_manifest = kani::any();
        let cap_granted = kani::any();
        let board_allowed = kani::any();

        let allowed = allow_capability(
            enabled,
            trusted_board,
            active_epoch,
            grant_epoch,
            protocol,
            cap_in_manifest,
            cap_granted,
            board_allowed,
        );
        let expected = enabled
            && trusted_board
            && active_epoch == grant_epoch
            && protocol == PROTOCOL
            && cap_in_manifest
            && cap_granted
            && board_allowed;
        assert_eq!(allowed, expected);
        if !enabled
            || !trusted_board
            || active_epoch != grant_epoch
            || protocol != PROTOCOL
            || !cap_in_manifest
            || !cap_granted
            || !board_allowed
        {
            assert!(!allowed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::manifest::{Mode, Publisher, StorageDecl, UiDecl};
    use std::collections::BTreeMap;

    fn sample_manifest() -> Manifest {
        Manifest {
            schema: PROTOCOL,
            id: "example.spatial-monitor".into(),
            name: "Spatial Monitor".into(),
            version: "0.1.0".into(),
            description: String::new(),
            publisher: Publisher {
                name: "Example".into(),
                ed25519: Some("a".repeat(64)),
            },
            mode: Mode::Hybrid,
            entry: BTreeMap::new(),
            requires: vec![Capability::TelemetryLifecycle],
            optional: vec![Capability::BoardTasks, Capability::BoardMulti],
            ui: UiDecl::default(),
            storage: StorageDecl::default(),
        }
    }

    fn sample_grant() -> GrantRecord {
        GrantRecord {
            addon_id: "example.spatial-monitor".into(),
            manifest_digest: "b".repeat(64),
            publisher_key: Some("a".repeat(64)),
            grant_epoch: 3,
            enabled: true,
            auto_start: false,
            granted: vec![Capability::TelemetryLifecycle],
            board_scope: BoardScope::Specific(vec!["board1".into()]),
            retention: "30d".into(),
        }
    }

    #[test]
    fn check_grant_enforces_epoch_scope_and_manifest() {
        let m = sample_manifest();
        let mut g = sample_grant();
        assert!(check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("board1"), true));
        assert!(!check_grant(&g, &m, 4, Capability::TelemetryLifecycle, Some("board1"), true));
        assert!(!check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("board2"), true));
        assert!(!check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("board1"), false));
        assert!(!check_grant(&g, &m, 3, Capability::BoardTasks, Some("board1"), true));
        assert!(!check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("*"), true));

        g.board_scope = BoardScope::All;
        assert!(!check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("*"), true));
        g.granted.push(Capability::BoardMulti);
        assert!(check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("*"), true));
        assert!(check_grant(&g, &m, 3, Capability::BoardMulti, None, true));

        g.enabled = false;
        assert!(!check_grant(&g, &m, 3, Capability::TelemetryLifecycle, Some("board1"), true));
    }

    #[test]
    fn reapproval_detects_key_change_and_expansion() {
        let mut next = sample_manifest();
        let g = sample_grant();
        assert!(!requires_reapproval(&g, &next, &[Capability::TelemetryLifecycle]));
        next.version = "0.1.1".into();
        assert!(!requires_reapproval(&g, &next, &[Capability::TelemetryLifecycle]));

        assert!(requires_reapproval(&g, &next, &[Capability::BoardTasks]));
        next.requires.push(Capability::BoardTasks);
        assert!(requires_reapproval(&g, &next, &[Capability::TelemetryLifecycle]));

        let mut key_changed = sample_manifest();
        key_changed.publisher.ed25519 = Some("c".repeat(64));
        assert!(requires_reapproval(&g, &key_changed, &[Capability::TelemetryLifecycle]));
    }
}
