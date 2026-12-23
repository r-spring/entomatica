//! Exact zero-float deterministic local calculators matching `probes.py`.

use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::types::Rational128;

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

/// Checks that half-open intervals `[start, end)` within each group do not overlap and have positive duration.
pub fn check_intervals(slots: &[(&str, Rational128, Rational128)]) -> Result<bool, CoreError> {
    if slots.is_empty() {
        return Err(CoreError::InvalidCheck(
            "expected at least one interval slot".to_string(),
        ));
    }
    let mut sorted: Vec<(&str, Rational128, Rational128)> = Vec::with_capacity(slots.len());
    for &(group, start, end) in slots {
        if group.trim().is_empty() {
            return Err(CoreError::InvalidCheck(
                "blank interval group label".to_string(),
            ));
        }
        sorted.push((group, start, end));
    }
    sorted.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

    let mut latest: BTreeMap<&str, Rational128> = BTreeMap::new();
    let mut valid = true;
    for (group, lo, hi) in sorted {
        let ok_dur = hi > lo;
        let ok_touch = latest.get(group).is_none_or(|prev| lo >= *prev);
        valid &= ok_dur && ok_touch;
        latest.insert(group, hi);
    }
    Ok(valid)
}

/// Applies signed balance changes in order and checks no balance ever drops below zero.
pub fn check_balances(
    opening: &BTreeMap<String, Rational128>,
    changes: &[(&str, Rational128)],
) -> Result<bool, CoreError> {
    if opening.is_empty() {
        return Err(CoreError::InvalidCheck(
            "missing starting balances".to_string(),
        ));
    }
    if changes.is_empty() {
        return Err(CoreError::InvalidCheck(
            "expected at least one balance change".to_string(),
        ));
    }
    let mut stock: BTreeMap<String, Rational128> = BTreeMap::new();
    let mut valid = true;
    for (k, v) in opening {
        if k.trim().is_empty() {
            return Err(CoreError::InvalidCheck("blank balance key".to_string()));
        }
        if *v < Rational128::ZERO {
            valid = false;
        }
        stock.insert(k.clone(), *v);
    }
    for &(name, delta) in changes {
        if name.trim().is_empty() {
            return Err(CoreError::InvalidCheck("blank balance key".to_string()));
        }
        let current = stock
            .get(name)
            .copied()
            .ok_or_else(|| CoreError::InvalidCheck(format!("unknown balance key '{name}'")))?;
        let next = current.checked_add(delta)?;
        if next < Rational128::ZERO {
            valid = false;
        }
        stock.insert(name.to_string(), next);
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
        return Err(CoreError::InvalidCheck("unknown time window".to_string()));
    }
    let loc = minute
        .checked_add(offset)
        .ok_or(CoreError::Overflow("check_hours"))?
        .rem_euclid(1440);
    Ok(if start < end {
        loc >= start && loc < end
    } else {
        loc >= start || loc < end
    })
}

/// Computes exact rational position for `tick`, `belt`, or `brake` motion rules.
pub fn check_position(rule: MotionRule) -> Result<Rational128, CoreError> {
    let half = Rational128::new(1, 2)?;
    match rule {
        MotionRule::Tick {
            initial,
            velocity,
            acceleration,
            time,
        } => {
            let t = Rational128::from_int(i128::from(time));
            let t_plus_1 = Rational128::from_int(i128::from(
                time.checked_add(1)
                    .ok_or(CoreError::Overflow("tick time+1"))?,
            ));
            let vt = velocity.checked_mul(t)?;
            let at = acceleration
                .checked_mul(t)?
                .checked_mul(t_plus_1)?
                .checked_mul(half)?;
            initial.checked_add(vt)?.checked_add(at)
        }
        MotionRule::Belt {
            initial,
            velocity,
            relative,
            duration,
            time,
        } => {
            if time < Rational128::ZERO || duration < Rational128::ZERO {
                return Err(CoreError::InvalidCheck(
                    "negative elapsed time or duration".to_string(),
                ));
            }
            let effective = if time < duration { time } else { duration };
            let vt = velocity.checked_mul(time)?;
            let rt = relative.checked_mul(effective)?;
            initial.checked_add(vt)?.checked_add(rt)
        }
        MotionRule::Brake {
            initial,
            velocity,
            acceleration,
            time,
        } => {
            if time < Rational128::ZERO
                || velocity < Rational128::ZERO
                || acceleration >= Rational128::ZERO
            {
                return Err(CoreError::InvalidCheck(
                    "incompatible brake inputs".to_string(),
                ));
            }
            let neg_v = Rational128::ZERO.checked_sub(velocity)?;
            let stop_t = neg_v.checked_div(acceleration)?;
            let t = if time < stop_t { time } else { stop_t };
            let vt = velocity.checked_mul(t)?;
            let at2 = acceleration
                .checked_mul(t)?
                .checked_mul(t)?
                .checked_mul(half)?;
            initial.checked_add(vt)?.checked_add(at2)
        }
    }
}

/// Computes remaining whole count (`total - excluded`), rejecting `excluded > total`.
pub fn check_remaining(total: u64, excluded: u64) -> Result<u64, CoreError> {
    if excluded > total {
        return Err(CoreError::InvalidCheck(
            "exclusions cannot exceed total".to_string(),
        ));
    }
    Ok(total - excluded)
}
