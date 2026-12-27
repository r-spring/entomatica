//! Abstract standalone ghost models drafted for future Verus SMT verification.
//!
//! NOTE: These specifications are NOT currently linked to production `exec` functions in
//! `ledger.rs`, `governance.rs`, or `checks.rs`, and `vstd` is not declared in `Cargo.toml`.
//! No automated Verus proof run backs production code in this crate today.

use vstd::prelude::*;

verus! {

/// Abstract ghost state sketch for an attempt lifecycle (`AttemptGhost`).
///
/// Currently defines only the state representation and `inv()` predicate; no transition
/// functions or proof lemmas are implemented or refined against `ledger.rs`.
pub struct AttemptGhost {
    pub last_seq: int,
    pub closed_by_pass: bool,
    pub has_tokens: bool,
    pub total_tokens: nat,
    pub fresh_tokens: nat,
}

impl AttemptGhost {
    pub closed spec fn inv(&self) -> bool {
        self.last_seq >= 0 && (!self.has_tokens || self.fresh_tokens <= self.total_tokens)
    }
}

/// Abstract ghost model for allowance conservation (`spent + reserved <= allowance`).
///
/// Standalone model only: not refined against `governance::pilot_budget_reserve`
/// (and `governance_store.rs` currently passes `reserved: 0`).
pub struct AllowanceGhost {
    pub allowance: nat,
    pub spent: nat,
    pub reserved: nat,
}

impl AllowanceGhost {
    pub closed spec fn inv(&self) -> bool {
        self.spent + self.reserved <= self.allowance
    }

    pub proof fn allocate(old_s: Self, cost: nat) -> (new_s: Self)
        requires
            old_s.inv(),
            old_s.spent + old_s.reserved + cost <= old_s.allowance,
        ensures
            new_s.inv(),
            new_s.reserved == old_s.reserved + cost,
            new_s.spent == old_s.spent,
    {
        Self {
            allowance: old_s.allowance,
            spent: old_s.spent,
            reserved: old_s.reserved + cost,
        }
    }

    pub proof fn settle(old_s: Self, reserve_used: nat, actual_spent: nat) -> (new_s: Self)
        requires
            old_s.inv(),
            reserve_used <= old_s.reserved,
            actual_spent <= reserve_used,
        ensures
            new_s.inv(),
            new_s.spent == old_s.spent + actual_spent,
            new_s.reserved == old_s.reserved - reserve_used,
    {
        Self {
            allowance: old_s.allowance,
            spent: old_s.spent + actual_spent,
            reserved: (old_s.reserved - reserve_used) as nat,
        }
    }
}

/// Abstract `AllowanceEvent` transitions for `AllowanceGhost` (not linked to `pilot_budget_reserve`).
pub enum AllowanceEvent {
    Reserve { cost: nat },
    Release { amount: nat },
    Settle { reserve_used: nat, actual_spent: nat },
}

pub open spec fn apply_allowance_event(s: AllowanceGhost, ev: AllowanceEvent) -> AllowanceGhost {
    match ev {
        AllowanceEvent::Reserve { cost } => AllowanceGhost {
            allowance: s.allowance,
            spent: s.spent,
            reserved: s.reserved + cost,
        },
        AllowanceEvent::Release { amount } => AllowanceGhost {
            allowance: s.allowance,
            spent: s.spent,
            reserved: if amount <= s.reserved { (s.reserved - amount) as nat } else { s.reserved },
        },
        AllowanceEvent::Settle { reserve_used, actual_spent } => AllowanceGhost {
            allowance: s.allowance,
            spent: s.spent + actual_spent,
            reserved: if reserve_used <= s.reserved { (s.reserved - reserve_used) as nat } else { s.reserved },
        },
    }
}

pub open spec fn allowance_event_allowed(s: AllowanceGhost, ev: AllowanceEvent) -> bool {
    match ev {
        AllowanceEvent::Reserve { cost } => s.spent + s.reserved + cost <= s.allowance,
        AllowanceEvent::Release { amount } => amount <= s.reserved,
        AllowanceEvent::Settle { reserve_used, actual_spent } =>
            reserve_used <= s.reserved && actual_spent <= reserve_used,
    }
}

pub proof fn allowance_ledger_preserves_inv(s: AllowanceGhost, ev: AllowanceEvent)
    requires
        s.inv(),
        allowance_event_allowed(s, ev),
    ensures
        apply_allowance_event(s, ev).inv(),
{
}

pub proof fn allowance_ledger_trace_inv(init: AllowanceGhost, trace: Seq<AllowanceEvent>)
    requires
        init.inv(),
        forall|i: int| 0 <= i < trace.len() ==>
            allowance_event_allowed(allowance_trace_state(init, trace.take(i)), trace[i]),
    ensures
        allowance_trace_state(init, trace).inv(),
    decreases trace.len(),
{
    if trace.len() > 0 {
        let prefix = trace.drop_last();
        allowance_ledger_trace_inv(init, prefix);
        assert forall|i: int| 0 <= i < prefix.len() implies
            allowance_event_allowed(allowance_trace_state(init, prefix.take(i)), prefix[i]) by
        {
            assert(prefix.take(i) =~= trace.take(i));
        };
        allowance_ledger_preserves_inv(allowance_trace_state(init, prefix), trace.last());
    }
}

pub open spec fn allowance_trace_state(init: AllowanceGhost, trace: Seq<AllowanceEvent>) -> AllowanceGhost
    decreases trace.len(),
{
    if trace.len() == 0 {
        init
    } else {
        apply_allowance_event(allowance_trace_state(init, trace.drop_last()), trace.last())
    }
}

/// Spec predicate only: all prefix sums from `opening` stay non-negative (no proof lemmas yet).
pub open spec fn all_prefixes_non_negative(opening: int, deltas: Seq<int>) -> bool {
    forall|t: int| 0 <= t <= deltas.len() ==> prefix_sum(opening, deltas, t) >= 0
}

pub open spec fn prefix_sum(opening: int, deltas: Seq<int>, len: int) -> int
    decreases len,
{
    if len <= 0 {
        opening
    } else {
        prefix_sum(opening, deltas, len - 1) + deltas[len - 1]
    }
}

} // verus!
