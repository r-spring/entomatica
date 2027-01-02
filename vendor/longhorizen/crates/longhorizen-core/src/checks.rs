//! Exact zero-float deterministic local calculators matching `probes.py`.

use std::collections::BTreeMap;

use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::types::Rational128;

/// Motion rule variants supported by [`check_position`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionRule {
    /// Discrete velocity-first tick update: `x + v*t + a*t*(t+1)/2`.
    Tick {
        /// Initial position.
        initial: Rational128,
        /// Initial velocity.
        velocity: Rational128,
        /// Constant acceleration added to velocity before position each tick.
        acceleration: Rational128,
        /// Whole tick count (`>= 0`).
        time: u64,
    },
    /// Constant-velocity motion plus a finite-duration relative belt offset.
    Belt {
        /// Initial position.
        initial: Rational128,
        /// Base velocity.
        velocity: Rational128,
        /// Relative belt velocity.
        relative: Rational128,
        /// Duration belt motion is active (`>= 0`).
        duration: Rational128,
        /// Elapsed time (`>= 0`).
        time: Rational128,
    },
    /// Continuous braking to rest (`velocity >= 0`, `acceleration < 0`).
    Brake {
        /// Initial position.
        initial: Rational128,
        /// Initial non-negative velocity.
        velocity: Rational128,
        /// Strictly negative deceleration.
        acceleration: Rational128,
        /// Elapsed time (`>= 0`).
        time: Rational128,
    },
}

fn err(msg: impl Into<String>) -> CoreError { CoreError::InvalidCheck(msg.into()) }

/// Checks that half-open intervals `[start, end)` within each group do not overlap and have positive duration.
pub fn check_intervals(slots: &[(&str, Rational128, Rational128)]) -> Result<bool, CoreError> {
    if slots.is_empty() { return Err(err("expected at least one interval slot")); }
    if slots.iter().any(|(g, _, _)| g.trim().is_empty()) {
        return Err(err("blank interval group label"));
    }
    let mut sorted = slots.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let (mut latest, mut valid) = (BTreeMap::new(), true);
    for (group, lo, hi) in sorted {
        valid &= hi > lo && latest.get(group).is_none_or(|prev| lo >= *prev);
        latest.insert(group, hi);
    }
    Ok(valid)
}

/// Applies signed balance changes in order and checks no balance ever drops below zero.
pub fn check_balances(
    opening: &BTreeMap<String, Rational128>,
    changes: &[(&str, Rational128)],
) -> Result<bool, CoreError> {
    if opening.is_empty() { return Err(err("missing starting balances")); }
    if changes.is_empty() { return Err(err("expected at least one balance change")); }
    if opening.keys().any(|k| k.trim().is_empty()) { return Err(err("blank balance key")); }
    let mut stock = opening.clone();
    let mut valid = stock.values().all(|&v| v >= Rational128::ZERO);
    for &(name, delta) in changes {
        if name.trim().is_empty() { return Err(err("blank balance key")); }
        let slot = stock.get_mut(name).ok_or_else(|| err(format!("unknown balance key '{name}'")))?;
        *slot = slot.checked_add(delta)?;
        valid &= *slot >= Rational128::ZERO;
    }
    Ok(valid)
}

/// Converts a UTC minute (`0..1440`) using a fixed offset (`-1439..1440`) and checks membership in `[start, end)`.
///
/// Overnight windows (`start > end`) wrap cleanly past midnight.
pub fn check_hours(minute: i32, offset: i32, start: i32, end: i32) -> Result<bool, CoreError> {
    if !(0..1440).contains(&minute)
        || !(-1439..1440).contains(&offset)
        || !(0..1440).contains(&start)
        || !(0..=1440).contains(&end)
        || start == end
    {
        return Err(err("unknown time window"));
    }
    let loc = minute.checked_add(offset).ok_or(CoreError::Overflow("check_hours"))?.rem_euclid(1440);
    Ok(if start < end { loc >= start && loc < end } else { loc >= start || loc < end })
}

/// Computes exact rational position for `tick`, `belt`, or `brake` motion rules.
pub fn check_position(rule: MotionRule) -> Result<Rational128, CoreError> {
    let half = Rational128::new(1, 2)?;
    match rule {
        MotionRule::Tick { initial, velocity, acceleration, time } => {
            let t = Rational128::from_int(i128::from(time));
            let t1 = Rational128::from_int(i128::from(
                time.checked_add(1).ok_or(CoreError::Overflow("tick time+1"))?,
            ));
            let at = acceleration.checked_mul(t)?.checked_mul(t1)?.checked_mul(half)?;
            initial.checked_add(velocity.checked_mul(t)?)?.checked_add(at)
        }
        MotionRule::Belt { initial, velocity, relative, duration, time } => {
            if time < Rational128::ZERO || duration < Rational128::ZERO {
                return Err(err("negative elapsed time or duration"));
            }
            initial
                .checked_add(velocity.checked_mul(time)?)?
                .checked_add(relative.checked_mul(time.min(duration))?)
        }
        MotionRule::Brake { initial, velocity, acceleration, time } => {
            if time < Rational128::ZERO || velocity < Rational128::ZERO || acceleration >= Rational128::ZERO {
                return Err(err("incompatible brake inputs"));
            }
            let t = time.min(Rational128::ZERO.checked_sub(velocity)?.checked_div(acceleration)?);
            let at2 = acceleration.checked_mul(t)?.checked_mul(t)?.checked_mul(half)?;
            initial.checked_add(velocity.checked_mul(t)?)?.checked_add(at2)
        }
    }
}

/// Computes remaining whole count (`total - excluded`), rejecting `excluded > total`.
pub fn check_remaining(total: u64, excluded: u64) -> Result<u64, CoreError> {
    total.checked_sub(excluded).ok_or_else(|| err("exclusions cannot exceed total"))
}
