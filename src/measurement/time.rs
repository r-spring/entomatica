//! Waiting time without counting an overlap twice. All times are milliseconds on one clock.

/// A half-open interval. Its end is never before its start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Span {
    start: u64,
    end: u64,
}

impl Span {
    /// An inverted interval is invalid, never clamped.
    #[must_use]
    pub(super) const fn new(start: u64, end: u64) -> Option<Self> {
        if end < start { None } else { Some(Self { start, end }) }
    }

    /// The interval of a known length that ended at a known time.
    #[must_use]
    pub(super) const fn ending(end: u64, length: u64) -> Option<Self> {
        match end.checked_sub(length) {
            Some(start) => Some(Self { start, end }),
            None => None,
        }
    }

    pub(super) const fn length(&self) -> u64 {
        self.end - self.start
    }

    /// The part inside another interval.
    const fn within(self, outer: Self) -> Option<Self> {
        let start = if self.start > outer.start { self.start } else { outer.start };
        let end = if self.end < outer.end { self.end } else { outer.end };
        if start < end { Some(Self { start, end }) } else { None }
    }
}

/// How much of `outer` is covered by at least one of `spans`.
#[must_use]
pub(super) fn covered(spans: &[Span], outer: Span) -> u64 {
    let mut inside: Vec<Span> = spans.iter().filter_map(|span| span.within(outer)).collect();
    inside.sort_unstable_by_key(|span| span.start);
    let (mut sum, mut reached) = (0, outer.start);
    for span in inside {
        if span.end > reached {
            sum += span.end - if span.start > reached { span.start } else { reached };
            reached = span.end;
        }
    }
    sum
}

/// Milliseconds since 1970 of a written UTC time, for differences within one source only.
pub(super) fn written_ms(text: &str) -> Option<u64> {
    let secs = u64::try_from(crate::util::time::parse_iso8601_secs(text)?).ok()?;
    let fraction = text.trim().get(19..).and_then(|rest| rest.strip_prefix('.')).unwrap_or_default();
    let mut ms = 0;
    for index in 0..3 {
        let digit = fraction.as_bytes().get(index).filter(|byte| byte.is_ascii_digit());
        // A shorter fraction ends in zeros. What follows the digits is the zone.
        let is_over = fraction.bytes().take(index).any(|byte| !byte.is_ascii_digit());
        ms = ms * 10 + digit.filter(|_| !is_over).map_or(0, |byte| u64::from(byte - b'0'));
    }
    secs.checked_mul(1000)?.checked_add(ms)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn a_span_never_runs_backwards_and_a_part_fits_in_its_whole() {
        let bounds: [u64; 4] = kani::any();
        let (Some(one), Some(outer)) = (Span::new(bounds[0], bounds[1]), Span::new(bounds[2], bounds[3])) else { return };
        assert!(one.start <= one.end);
        if let Some(part) = one.within(outer) {
            assert!(part.length() <= outer.length() && part.length() <= one.length());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_waits_count_once() {
        let span = |start, end| Span::new(start, end).expect("ordered");
        let turn = span(0, 20_000);
        let waits = [span(8_000, 14_000), span(3_000, 10_000)];
        assert_eq!(covered(&waits, turn), 11_000);
        assert_eq!(covered(&[span(18_000, 90_000), span(4, 4)], turn), 2_000);
        assert_eq!(Span::new(2, 1), None);
        assert_eq!(Span::ending(5, 9), None);
        assert_eq!(written_ms("2026-01-02T03:04:05.250Z"), written_ms("2026-01-02T03:04:05Z").map(|ms| ms + 250));
        assert_eq!(written_ms("2026-01-02T03:04:05.5+00:00"), written_ms("2026-01-02T03:04:05Z").map(|ms| ms + 500));
    }
}
