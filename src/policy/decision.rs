//! Pure admission decision. No clocks, files, or platform calls are used here.

use super::{Decision, Input, Outcome, Reason, Sample};

/// Evaluate one host-local admission request.
///
/// All arithmetic is saturating. Ordinary commands (a zero request) bypass the
/// scheduler entirely. Otherwise every applicable blocker is reported in
/// `Reason` declaration order, and a request that can never fit beneath the
/// protected margin is rejected once a fresh sample proves it impossible.
pub fn decide(input: Input<'_>) -> Decision {
    if input.requested == 0 {
        return Decision {
            evidence: None,
            outcome: Outcome::Bypass,
            reasons: Vec::new(),
            pending_growth: 0,
            budget: 0,
        };
    }

    let pending_growth = input.active.iter().fold(0u64, |acc, reservation| {
        acc.saturating_add(reservation.requested.saturating_sub(reservation.resident))
    });

    let mut reasons = Vec::new();

    // A sample is fresh only when it is not from the future and its age is at
    // most `max_age_ms` (the boundary itself is still fresh).
    let fresh_sample: Option<Sample> = match input.sample {
        None => {
            reasons.push(Reason::MissingSample);
            None
        }
        Some(sample) => {
            let future = sample.measured_ms > input.now_ms;
            let stale = !future && input.now_ms - sample.measured_ms > input.max_age_ms;
            if future || stale {
                reasons.push(Reason::StaleSample);
                None
            } else {
                Some(sample)
            }
        }
    };

    let mut budget = 0u64;
    let mut impossible = false;

    if let Some(sample) = fresh_sample {
        let capacity = match sample.ancestor_free {
            Some(ancestor_free) => sample.available.min(ancestor_free),
            None => sample.available,
        };
        budget = capacity
            .saturating_sub(input.margin)
            .saturating_sub(pending_growth);

        if input.requested > sample.total.saturating_sub(input.margin) {
            reasons.push(Reason::Impossible);
            impossible = true;
        }

        if sample.pressure_closed {
            reasons.push(Reason::Pressure);
        }
    }

    if input.ticket != input.head_ticket {
        reasons.push(Reason::BehindHead);
    }

    if input.active.len() >= input.max_active {
        reasons.push(Reason::AtCapacity);
    }

    if fresh_sample.is_some() && budget < input.requested {
        reasons.push(Reason::InsufficientMemory);
    }

    let outcome = if impossible {
        Outcome::Reject
    } else if reasons.is_empty() {
        Outcome::Grant
    } else {
        Outcome::Wait
    };

    Decision {
        evidence: Some(super::Evidence {
            fairness: None,
            prevention: None,
            cooldown_ms: None,
            adaptive: false,
            cpu_blocked: false,
            uncertain: false,
            backfill: false,
            bypasses: 0,
            bypass_limit: 0,
            credited_bytes: 0,
            requested: input.requested,
            margin: input.margin,
            available: fresh_sample.map(|s| s.available),
            ancestor_free: fresh_sample.and_then(|s| s.ancestor_free),
            age_ms: input
                .sample
                .and_then(|s| input.now_ms.checked_sub(s.measured_ms)),
            active: input.active.len(),
            limit: input.max_active,
            head: input.head_ticket,
            cpu_bp: None,
            pressure: None,
        }),
        outcome,
        reasons,
        pending_growth,
        budget,
    }
}
