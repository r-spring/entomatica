//! Decisions for the counter profile. Inspecting a manifest grants nothing.

use super::{Manifest, LIFECYCLE, PROTOCOL};

/// Fresh facts from the host. Never deserialize approvals from an add-on.
#[must_use]
pub(super) struct Grant {
    pub(super) user_activated: bool,
    pub(super) trusted: bool,
    /// Verified bytes, publisher and workspace match the user's approval.
    pub(super) package_approved: bool,
    pub(super) approved_generation: u64,
    pub(super) current_generation: u64,
    pub(super) protocol: u8,
    pub(super) isolated: bool,
    pub(super) lifecycle_approved: bool,
}

#[must_use]
pub(super) fn allow_delivery(grant: &Grant, manifest: &Manifest, topic: &str) -> bool {
    permits(
        grant,
        manifest.protocol,
        topic == LIFECYCLE,
        manifest.requires.iter().all(|name| name == LIFECYCLE),
        manifest.requires.iter().any(|name| name == LIFECYCLE),
        manifest.optional.iter().any(|name| name == LIFECYCLE),
    )
}

const fn permits(
    grant: &Grant,
    protocol: u8,
    lifecycle: bool,
    required_supported: bool,
    required: bool,
    optional: bool,
) -> bool {
    grant.user_activated
        && grant.trusted
        && grant.package_approved
        && grant.approved_generation == grant.current_generation
        && grant.protocol == PROTOCOL
        && protocol == PROTOCOL
        && grant.isolated
        && grant.lifecycle_approved
        && lifecycle
        && required_supported
        && (required || optional)
}

#[cfg(kani)]
#[kani::proof]
fn delivery_requires_every_condition() {
    let grant = Grant {
        user_activated: kani::any(),
        trusted: kani::any(),
        package_approved: kani::any(),
        approved_generation: kani::any(),
        current_generation: kani::any(),
        protocol: kani::any(),
        isolated: kani::any(),
        lifecycle_approved: kani::any(),
    };
    let (protocol, lifecycle, supported) = (kani::any(), kani::any(), kani::any());
    let (required, optional) = (kani::any(), kani::any());
    let allowed = permits(&grant, protocol, lifecycle, supported, required, optional);
    if !grant.user_activated
        || !grant.trusted
        || !grant.package_approved
        || grant.approved_generation != grant.current_generation
        || grant.protocol != PROTOCOL
        || protocol != PROTOCOL
        || !grant.isolated
        || !grant.lifecycle_approved
        || !lifecycle
        || !supported
        || (!required && !optional)
    {
        assert!(!allowed);
    } else {
        assert!(allowed);
    }
    if permits(&grant, protocol, lifecycle, supported, required, false) {
        assert!(allowed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_topics_need_consent_and_revocation_invalidates_old_approvals() -> anyhow::Result<()>
    {
        let mut manifest =
            super::super::inspect(include_bytes!("../../docs/counter.json").as_slice())?;
        manifest.optional = std::mem::take(&mut manifest.requires);
        let mut grant = Grant {
            user_activated: true,
            trusted: true,
            package_approved: true,
            approved_generation: 1,
            current_generation: 1,
            protocol: PROTOCOL,
            isolated: true,
            lifecycle_approved: false,
        };
        assert!(!allow_delivery(&grant, &manifest, LIFECYCLE));
        grant.lifecycle_approved = true;
        assert!(allow_delivery(&grant, &manifest, LIFECYCLE));
        assert!(!allow_delivery(&grant, &manifest, "turn.usage"));
        grant.current_generation += 1;
        assert!(!allow_delivery(&grant, &manifest, LIFECYCLE));
        grant.approved_generation += 1;
        manifest.requires.push("run.model".into());
        assert!(!allow_delivery(&grant, &manifest, LIFECYCLE));
        Ok(())
    }
}
