//! Pure opt-in rotation selection kernel for R25.
//!
//! The caller supplies eligible tickets in FIFO order together with the
//! coordinator's grantability decision. Selection never considers cooldown or
//! capacity policy itself; it only preserves FIFO inside each session, prefers
//! the least recently served safe session and stops overtaking at protected
//! tickets.

pub(crate) struct Candidate {
    pub ticket: u64,
    pub session: Option<String>,
    pub passes: u32,
    pub wait_ms: u64,
    pub safe: bool,
}

fn protected(candidate: &Candidate, max_passes: u32, aging_ms: u64) -> bool {
    candidate.passes >= max_passes || candidate.wait_ms >= aging_ms
}

fn recent_position(session: Option<&str>, recent: &[Option<String>]) -> Option<usize> {
    recent.iter().position(|entry| entry.as_deref() == session)
}

pub(crate) fn pick(
    queue: &[Candidate],
    recent: &[Option<String>],
    max_passes: u32,
    aging_ms: u64,
) -> Option<u64> {
    let barrier = queue
        .iter()
        .position(|candidate| protected(candidate, max_passes, aging_ms));
    let limit = barrier.unwrap_or(queue.len());
    let mut seen: Vec<Option<&str>> = Vec::new();
    let mut best: Option<(Option<usize>, u64)> = None;

    for (index, candidate) in queue.iter().enumerate() {
        if index > limit {
            break;
        }
        let session = candidate.session.as_deref();
        if seen.contains(&session) {
            continue;
        }
        seen.push(session);
        if !candidate.safe {
            continue;
        }

        let rank = recent_position(session, recent);
        let key = (rank, candidate.ticket);
        if best.is_none_or(|current| key < current) {
            best = Some(key);
        }
    }

    best.map(|(_, ticket)| ticket)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    const MAX_PASSES: u32 = 2;
    const AGING_MS: u64 = 60_000;
    const LARGE_TICKET: u64 = 1;
    const LARGE_SAFE_AT_MS: u64 = 3_000;

    fn candidate(
        ticket: u64,
        session: Option<&str>,
        passes: u32,
        wait_ms: u64,
        safe: bool,
    ) -> Candidate {
        Candidate {
            ticket,
            session: session.map(str::to_string),
            passes,
            wait_ms,
            safe,
        }
    }

    fn recent(names: &[Option<&str>]) -> Vec<Option<String>> {
        names.iter().map(|name| name.map(str::to_string)).collect()
    }

    #[test]
    fn empty_and_all_unsafe_queues_return_none() {
        assert_eq!(pick(&[], &[], MAX_PASSES, AGING_MS), None);

        let queue = vec![
            candidate(1, Some("A"), 0, 0, false),
            candidate(2, Some("B"), 0, 0, false),
        ];
        assert_eq!(pick(&queue, &[], MAX_PASSES, AGING_MS), None);
    }

    #[test]
    fn fifo_is_preserved_within_each_session_including_shared_none() {
        let same_session = vec![
            candidate(1, Some("A"), 0, 0, false),
            candidate(2, Some("A"), 0, 0, true),
        ];
        assert_eq!(pick(&same_session, &[], MAX_PASSES, AGING_MS), None);

        let shared_fallback = vec![
            candidate(3, None, 0, 0, false),
            candidate(4, None, 0, 0, true),
        ];
        assert_eq!(pick(&shared_fallback, &[], MAX_PASSES, AGING_MS), None);

        let other_session = vec![
            candidate(3, None, 0, 0, false),
            candidate(4, None, 0, 0, true),
            candidate(5, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&other_session, &[], MAX_PASSES, AGING_MS), Some(5));
    }

    #[test]
    fn unseen_sessions_win_then_least_recent_and_oldest_ticket_ties() {
        let queue = vec![
            candidate(1, Some("A"), 0, 0, true),
            candidate(2, Some("B"), 0, 0, true),
            candidate(3, Some("C"), 0, 0, true),
        ];
        let served = recent(&[Some("A"), Some("B")]);
        assert_eq!(pick(&queue, &served, MAX_PASSES, AGING_MS), Some(3));

        let seen_queue = vec![
            candidate(1, Some("A"), 0, 0, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        let stale = recent(&[Some("B"), Some("stale"), Some("A")]);
        assert_eq!(pick(&seen_queue, &stale, MAX_PASSES, AGING_MS), Some(2));

        let unseen_tie = vec![
            candidate(4, Some("B"), 0, 0, true),
            candidate(5, Some("C"), 0, 0, true),
        ];
        assert_eq!(pick(&unseen_tie, &[], MAX_PASSES, AGING_MS), Some(4));

        let shared = vec![
            candidate(6, None, 0, 0, true),
            candidate(7, Some("A"), 0, 0, true),
        ];
        let shared_recent = recent(&[Some("stale"), None, Some("A")]);
        assert_eq!(pick(&shared, &shared_recent, MAX_PASSES, AGING_MS), Some(6));
    }

    #[test]
    fn pass_and_aging_boundaries_protect_a_ticket() {
        let before_cap = vec![
            candidate(1, Some("A"), 1, 0, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        let order = recent(&[Some("B"), Some("A")]);
        assert_eq!(pick(&before_cap, &order, MAX_PASSES, AGING_MS), Some(2));

        let at_cap = vec![
            candidate(1, Some("A"), 2, 0, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&at_cap, &order, MAX_PASSES, AGING_MS), Some(1));

        let before_aging = vec![
            candidate(1, Some("A"), 0, 999, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&before_aging, &order, MAX_PASSES, 1_000), Some(2));

        let at_aging = vec![
            candidate(1, Some("A"), 0, 1_000, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&at_aging, &order, MAX_PASSES, 1_000), Some(1));

        let zero_cap = vec![
            candidate(1, Some("A"), 0, 0, true),
            candidate(2, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&zero_cap, &order, 0, AGING_MS), Some(1));
    }

    #[test]
    fn protected_unsafe_ticket_blocks_later_tickets_but_not_earlier_ones() {
        let blocked = vec![
            candidate(1, Some("A"), 2, 0, false),
            candidate(2, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&blocked, &[], MAX_PASSES, AGING_MS), None);

        let aged_blocked = vec![
            candidate(1, Some("A"), 0, 1_000, false),
            candidate(2, Some("B"), 0, 0, true),
        ];
        let order = recent(&[Some("B"), Some("A")]);
        assert_eq!(pick(&aged_blocked, &order, MAX_PASSES, 1_000), None);

        let earlier_safe = vec![
            candidate(1, Some("B"), 0, 0, true),
            candidate(2, Some("A"), 2, 0, false),
            candidate(3, Some("C"), 0, 0, true),
        ];
        assert_eq!(pick(&earlier_safe, &[], MAX_PASSES, AGING_MS), Some(1));
    }

    #[test]
    fn protected_ticket_passes_unprotected_but_waits_behind_its_session() {
        let passes_unsafe = vec![
            candidate(1, Some("A"), 0, 0, false),
            candidate(2, Some("B"), 2, 0, true),
        ];
        assert_eq!(pick(&passes_unsafe, &[], MAX_PASSES, AGING_MS), Some(2));

        let same_session_blocked = vec![
            candidate(1, Some("A"), 0, 0, false),
            candidate(2, Some("A"), 2, 0, true),
            candidate(3, Some("B"), 0, 0, true),
        ];
        assert_eq!(pick(&same_session_blocked, &[], MAX_PASSES, AGING_MS), None);

        let same_session_head = vec![
            candidate(1, Some("A"), 0, 0, true),
            candidate(2, Some("A"), 2, 0, true),
        ];
        assert_eq!(pick(&same_session_head, &[], MAX_PASSES, AGING_MS), Some(1));

        let earlier_other_session = vec![
            candidate(1, Some("A"), 0, 0, false),
            candidate(2, Some("B"), 0, 0, true),
            candidate(3, Some("A"), 2, 0, true),
        ];
        assert_eq!(
            pick(&earlier_other_session, &[], MAX_PASSES, AGING_MS),
            Some(2)
        );
    }

    #[derive(Clone)]
    struct SimJob {
        ticket: u64,
        arrival_ms: u64,
        session: &'static str,
        duration_ms: u64,
        passes: u32,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Grant {
        ticket: u64,
        start_ms: u64,
        wait_ms: u64,
        passes: u32,
    }

    struct TraceOutcome {
        grants: Vec<Grant>,
        waits: [Vec<u64>; 3],
        max_passes: u32,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Stats {
        median: u64,
        p95: u64,
        max: u64,
    }

    fn trace_arrivals() -> VecDeque<SimJob> {
        let mut jobs = VecDeque::new();
        jobs.push_back(SimJob {
            ticket: LARGE_TICKET,
            arrival_ms: 0,
            session: "A",
            duration_ms: 2_000,
            passes: 0,
        });
        let sessions = ["B", "C", "A"];
        let mut ticket = 2_u64;
        for step in 0..=13_u64 {
            jobs.push_back(SimJob {
                ticket,
                arrival_ms: step * 1_000,
                session: sessions[(ticket as usize - 2) % sessions.len()],
                duration_ms: 1_000,
                passes: 0,
            });
            ticket += 1;
        }
        jobs
    }

    fn trace_safe(job: &SimJob, now_ms: u64) -> bool {
        job.ticket != LARGE_TICKET || now_ms >= LARGE_SAFE_AT_MS
    }

    fn session_index(session: &str) -> usize {
        match session {
            "A" => 0,
            "B" => 1,
            "C" => 2,
            other => panic!("unexpected trace session {other}"),
        }
    }

    fn simulate(rotating: bool) -> TraceOutcome {
        let mut pending = trace_arrivals();
        let mut queue: Vec<SimJob> = Vec::new();
        let mut recent: Vec<Option<String>> = Vec::new();
        let mut now_ms = 0_u64;
        let mut grants = Vec::new();
        let mut waits: [Vec<u64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut max_passes = 0_u32;

        while !pending.is_empty() || !queue.is_empty() {
            if queue.is_empty() && now_ms < pending[0].arrival_ms {
                now_ms = pending[0].arrival_ms;
            }
            while pending.front().is_some_and(|job| job.arrival_ms <= now_ms) {
                let job = pending.pop_front().expect("front checked");
                queue.push(job);
            }
            queue.sort_by_key(|job| job.ticket);

            let candidates: Vec<Candidate> = queue
                .iter()
                .map(|job| Candidate {
                    ticket: job.ticket,
                    session: Some(job.session.to_string()),
                    passes: job.passes,
                    wait_ms: now_ms - job.arrival_ms,
                    safe: trace_safe(job, now_ms),
                })
                .collect();
            let selected = if rotating {
                pick(&candidates, &recent, MAX_PASSES, AGING_MS)
            } else if candidates.first().is_some_and(|candidate| candidate.safe) {
                candidates.first().map(|candidate| candidate.ticket)
            } else {
                None
            };

            let Some(ticket) = selected else {
                let mut next_event = pending.front().map(|job| job.arrival_ms);
                if queue
                    .iter()
                    .any(|job| job.ticket == LARGE_TICKET && !trace_safe(job, now_ms))
                {
                    next_event = Some(
                        next_event.map_or(LARGE_SAFE_AT_MS, |event| event.min(LARGE_SAFE_AT_MS)),
                    );
                }
                let next = next_event.expect("trace must make progress");
                assert!(next > now_ms, "trace stalled at {now_ms}");
                now_ms = next;
                continue;
            };

            let index = queue
                .iter()
                .position(|job| job.ticket == ticket)
                .expect("selected ticket is queued");
            for job in &mut queue[..index] {
                job.passes += 1;
                max_passes = max_passes.max(job.passes);
            }
            let job = queue.remove(index);
            assert!(trace_safe(&job, now_ms));
            let wait_ms = now_ms - job.arrival_ms;
            waits[session_index(job.session)].push(wait_ms);
            grants.push(Grant {
                ticket: job.ticket,
                start_ms: now_ms,
                wait_ms,
                passes: job.passes,
            });

            let served = Some(job.session.to_string());
            if let Some(position) = recent.iter().position(|entry| entry == &served) {
                recent.remove(position);
            }
            recent.push(served);
            now_ms += job.duration_ms;
        }

        TraceOutcome {
            grants,
            waits,
            max_passes,
        }
    }

    fn summary(waits: &[u64]) -> Stats {
        let mut sorted = waits.to_vec();
        sorted.sort_unstable();
        let median = sorted[sorted.len() / 2];
        let rank = (sorted.len() * 95).div_ceil(100);
        let p95 = sorted[rank - 1];
        let max = *sorted.last().expect("trace session has waits");
        Stats { median, p95, max }
    }

    #[test]
    fn deterministic_three_session_trace_bounds_passes_and_compares_fifo() {
        let fifo = simulate(false);
        let rotation = simulate(true);

        assert_eq!(
            fifo.grants
                .iter()
                .map(|grant| grant.ticket)
                .collect::<Vec<_>>(),
            (1..=15).collect::<Vec<_>>()
        );
        assert_eq!(
            rotation
                .grants
                .iter()
                .map(|g| (g.ticket, g.start_ms, g.wait_ms, g.passes))
                .collect::<Vec<_>>(),
            [
                (2, 0, 0, 0),
                (3, 1_000, 0, 0),
                (1, 3_000, 3_000, 2),
                (5, 5_000, 2_000, 0),
                (6, 6_000, 2_000, 0),
                (4, 7_000, 5_000, 2),
                (8, 8_000, 2_000, 0),
                (9, 9_000, 2_000, 0),
                (7, 10_000, 5_000, 2),
                (11, 11_000, 2_000, 0),
                (12, 12_000, 2_000, 0),
                (10, 13_000, 5_000, 2),
                (14, 14_000, 2_000, 0),
                (15, 15_000, 2_000, 0),
                (13, 16_000, 5_000, 2)
            ]
        );
        assert_eq!(rotation.max_passes, MAX_PASSES);
        assert!(
            rotation
                .grants
                .iter()
                .all(|grant| grant.passes <= MAX_PASSES)
        );

        // The large head is unsafe at t=0 and t=1s, protected after two
        // passes, unsafe at t=2s (so it blocks later tickets), and admitted
        // at its next safe opportunity at t=3s.
        let large = rotation
            .grants
            .iter()
            .find(|grant| grant.ticket == LARGE_TICKET)
            .expect("large ticket granted");
        assert_eq!(large.start_ms, LARGE_SAFE_AT_MS);
        assert_eq!(large.wait_ms, 3_000);
        assert_eq!(large.passes, MAX_PASSES);

        assert_eq!(
            fifo.waits,
            [
                vec![3_000, 5_000, 5_000, 5_000, 5_000],
                vec![5_000, 5_000, 5_000, 5_000, 5_000],
                vec![5_000, 5_000, 5_000, 5_000, 5_000],
            ]
        );
        assert_eq!(
            rotation.waits,
            [
                vec![3_000, 5_000, 5_000, 5_000, 5_000],
                vec![0, 2_000, 2_000, 2_000, 2_000],
                vec![0, 2_000, 2_000, 2_000, 2_000],
            ]
        );

        let fifo_stats = [
            summary(&fifo.waits[0]),
            summary(&fifo.waits[1]),
            summary(&fifo.waits[2]),
        ];
        let rotation_stats = [
            summary(&rotation.waits[0]),
            summary(&rotation.waits[1]),
            summary(&rotation.waits[2]),
        ];
        assert_eq!(
            fifo_stats,
            [
                Stats {
                    median: 5_000,
                    p95: 5_000,
                    max: 5_000
                },
                Stats {
                    median: 5_000,
                    p95: 5_000,
                    max: 5_000
                },
                Stats {
                    median: 5_000,
                    p95: 5_000,
                    max: 5_000
                },
            ]
        );
        assert_eq!(
            rotation_stats,
            [
                Stats {
                    median: 5_000,
                    p95: 5_000,
                    max: 5_000
                },
                Stats {
                    median: 2_000,
                    p95: 2_000,
                    max: 2_000
                },
                Stats {
                    median: 2_000,
                    p95: 2_000,
                    max: 2_000
                },
            ]
        );
    }
}
