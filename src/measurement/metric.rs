//! One number, or the reason there is none. A missing value never becomes zero.

use serde::{Deserialize, Serialize};

/// The largest integer that every reader of JSON keeps exact.
pub(super) const MAX_COUNT: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    /// The provider does not record this.
    Unsupported,
    Withheld,
    /// The provider can record this, and did not here.
    AbsentMarker,
    AmbiguousOwner,
    BaselineMissing,
    Reset,
    Interrupted,
    ParseError,
    Expired,
    Gap,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Method {
    Reported,
    Derived,
    Estimated,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Unit {
    Tokens,
    Ms,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Metric {
    pub(super) value: Option<u64>,
    pub(super) unit: Unit,
    pub(super) method: Method,
    pub(super) reason: Option<Reason>,
}

impl Metric {
    const fn known(value: u64, unit: Unit, method: Method) -> Self {
        if value > MAX_COUNT {
            return Self::missing(unit, Reason::ParseError);
        }
        Self { value: Some(value), unit, method, reason: None }
    }

    pub(super) const fn missing(unit: Unit, reason: Reason) -> Self {
        Self { value: None, unit, method: Method::Unknown, reason: Some(reason) }
    }

    pub(super) const fn tokens(value: u64) -> Self {
        Self::known(value, Unit::Tokens, Method::Reported)
    }

    pub(super) const fn derived_tokens(value: u64) -> Self {
        Self::known(value, Unit::Tokens, Method::Derived)
    }

    pub(super) const fn no_tokens(reason: Reason) -> Self {
        Self::missing(Unit::Tokens, reason)
    }

    pub(super) const fn ms(value: u64) -> Self {
        Self::known(value, Unit::Ms, Method::Reported)
    }

    pub(super) const fn derived_ms(value: u64) -> Self {
        Self::known(value, Unit::Ms, Method::Derived)
    }

    pub(super) const fn no_ms(reason: Reason) -> Self {
        Self::missing(Unit::Ms, reason)
    }

    /// A counter that the provider may leave out.
    pub(super) fn reported(value: Option<u64>, absent: Reason) -> Self {
        value.map_or(Self::no_tokens(absent), Self::tokens)
    }

    /// A stored metric has a value or a reason, and never both or neither.
    pub(super) fn is_sound(&self, unit: Unit) -> bool {
        self.unit == unit
            && self.value.is_some() == self.reason.is_none()
            && (self.method == Method::Unknown) == self.value.is_none()
            && self.value.is_none_or(|value| value <= MAX_COUNT)
    }
}

/// The tokens of one reading. Cache reads, cache writes and the rest of the input make up
/// `input`. Reasoning is a part of `output`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Counts {
    pub(super) input: Metric,
    pub(super) cache_read: Metric,
    pub(super) cache_write: Metric,
    pub(super) output: Metric,
    pub(super) reasoning: Metric,
}

impl Counts {
    /// Whether every known part fits in its known whole.
    #[must_use]
    pub(super) const fn is_consistent(&self) -> bool {
        parts_fit(self.input.value, self.cache_read.value, self.cache_write.value)
            && parts_fit(self.output.value, self.reasoning.value, None)
    }

    pub(super) fn total(&self) -> Option<u64> {
        self.input.value?.checked_add(self.output.value?)
    }
}

const fn or_zero(value: Option<u64>) -> u64 {
    match value {
        Some(value) => value,
        None => 0,
    }
}

const fn parts_fit(whole: Option<u64>, one: Option<u64>, other: Option<u64>) -> bool {
    let Some(whole) = whole else { return true };
    match or_zero(one).checked_add(or_zero(other)) {
        Some(parts) => parts <= whole,
        None => false,
    }
}

/// How far a running counter moved. `None` says that it went back, so the interval is lost.
#[must_use]
pub(super) const fn moved(before: u64, after: u64) -> Option<u64> {
    after.checked_sub(before)
}

/// An exact sum, or the known part of it and how many values are missing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub(super) struct Tally {
    /// The sum when nothing is missing, otherwise null.
    pub(super) value: Option<u64>,
    pub(super) known_part: u64,
    pub(super) unknown: u64,
}

impl Tally {
    pub(super) fn of(values: impl IntoIterator<Item = Option<u64>>) -> Self {
        let (mut sum, mut unknown, mut seen, mut is_exact) = (0u64, 0u64, false, true);
        for value in values {
            seen = true;
            match value {
                Some(value) => match sum.checked_add(value).filter(|sum| *sum <= MAX_COUNT) {
                    Some(next) => sum = next,
                    None => is_exact = false,
                },
                None => unknown += 1,
            }
        }
        // No reading at all is unknown, not a consumption of zero.
        Self { value: (seen && is_exact && unknown == 0).then_some(sum), known_part: sum, unknown }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn a_counter_that_goes_back_has_no_difference() {
        let (before, after): (u64, u64) = (kani::any(), kani::any());
        match moved(before, after) {
            Some(delta) => assert!(after >= before && delta == after - before),
            None => assert!(after < before),
        }
    }

    #[kani::proof]
    fn parts_never_exceed_a_known_whole() {
        let (whole, one, other): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        if parts_fit(Some(whole), Some(one), Some(other)) {
            assert!(one <= whole && other <= whole - one);
        }
    }

    #[kani::proof]
    fn a_value_beyond_exact_integers_is_refused() {
        let value: u64 = kani::any();
        let metric = Metric::tokens(value);
        assert!(metric.value.is_some() == (value <= MAX_COUNT));
        assert!(metric.value.is_some() == metric.reason.is_none());
    }
}
