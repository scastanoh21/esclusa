//! R20 streak-based reservation reduction.
//!
//! Pure evaluation over the retained sample window. No persistence, CLI or
//! host-global state lives here.

use super::model::Sample;
use serde::Serialize;

const MIN_READINGS: u32 = 3;
const MIN_DURATION_MS: u64 = 1_000;
const REDUCTION_STREAK: usize = 10;
const REDUCTION_STRIDE: usize = 5;
const MAX_REDUCTION_STEPS: usize = 4;
const REDUCTION_STEP_PERCENT: u128 = 5;

/// Reservation advice derived from the trailing trusted streak and retained peaks.
#[allow(dead_code)]
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub(super) struct Advice {
    pub bytes: u64,
    pub streak: usize,
    pub reason: &'static str,
    pub p90_bytes: Option<u64>,
}

/// Evaluate a pure reservation reduction over retained samples.
#[allow(dead_code)]
pub(super) fn evaluate(rows: &[Sample], fixed: u64) -> Advice {
    let floor_80 = minimum_bytes(fixed);

    let mut streak = 0usize;
    let mut streak_peaks = Vec::new();
    for sample in rows.iter().rev() {
        let Some(peak) = clean_peak(sample, fixed) else {
            break;
        };
        streak += 1;
        streak_peaks.push(peak);
    }

    let p90_bytes = nearest_rank(&mut streak_peaks, 90);
    let p90_floor = p90_bytes.map(with_half_margin).unwrap_or(0);
    let max_floor = streak_peaks
        .iter()
        .copied()
        .max()
        .map(with_quarter_margin)
        .unwrap_or(0);

    // Failed, partial and untrusted retained peaks still reserve their margin
    // until they leave the retained sample window.
    let recent_peak_floor = rows
        .iter()
        .filter_map(|sample| sample.peak_bytes)
        .map(with_quarter_margin)
        .max()
        .unwrap_or(0);

    let (mut bytes, mut reason) = if streak >= REDUCTION_STREAK {
        let steps = ((streak - REDUCTION_STREAK) / REDUCTION_STRIDE + 1).min(MAX_REDUCTION_STEPS);
        let percent = REDUCTION_STEP_PERCENT * steps as u128;
        let reduction = ((u128::from(fixed) * percent) / 100) as u64;
        let reduced = fixed.saturating_sub(reduction).max(floor_80);
        (reduced, "reduced")
    } else if streak == 0 {
        if rows.is_empty() {
            (fixed, "no_samples")
        } else {
            (fixed, "rebound")
        }
    } else {
        (fixed, "warming")
    };

    for (floor, label) in [
        (recent_peak_floor, "recent_peak_floor"),
        (p90_floor, "p90_floor"),
        (max_floor, "max_floor"),
        (floor_80, "minimum_floor"),
    ] {
        if floor > bytes {
            bytes = floor;
            reason = label;
        }
    }

    Advice {
        bytes,
        streak,
        reason,
        p90_bytes,
    }
}

fn clean_peak(sample: &Sample, fixed: u64) -> Option<u64> {
    if !sample.success
        || !sample.complete
        || sample.readings < MIN_READINGS
        || sample.duration_ms < MIN_DURATION_MS
    {
        return None;
    }
    let peak = sample.peak_bytes.filter(|peak| *peak > 0)?;
    if near_base(peak, fixed) {
        return None;
    }
    Some(peak)
}

/// `peak * 1.25 >= fixed`, expressed without overflow.
fn near_base(peak: u64, fixed: u64) -> bool {
    peak >= minimum_bytes(fixed)
}

/// Ceil(80% of fixed), also the near-base boundary.
fn minimum_bytes(fixed: u64) -> u64 {
    fixed.saturating_sub(fixed / 5)
}

fn with_half_margin(bytes: u64) -> u64 {
    bytes.saturating_add(bytes.div_ceil(2))
}

fn with_quarter_margin(bytes: u64) -> u64 {
    bytes.saturating_add(bytes.div_ceil(4))
}

fn nearest_rank(values: &mut [u64], percentile: usize) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let rank = (values.len() * percentile).div_ceil(100).max(1);
    let index = rank.min(values.len()).saturating_sub(1);
    Some(values[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trusted(peak: u64) -> Sample {
        Sample {
            peak_bytes: Some(peak),
            duration_ms: 1_000,
            readings: 3,
            complete: true,
            success: true,
        }
    }

    fn with_streak(count: usize, peak: u64) -> Vec<Sample> {
        vec![trusted(peak); count]
    }

    #[test]
    fn empty_rows_rebound_to_fixed() {
        let advice = evaluate(&[], 1_000);
        assert_eq!(advice.bytes, 1_000);
        assert_eq!(advice.streak, 0);
        assert_eq!(advice.p90_bytes, None);
        assert_eq!(advice.reason, "no_samples");
    }

    #[test]
    fn reduction_steps_after_ten_consecutive_trusted_runs() {
        let fixed = 1_000;
        for count in 1..=9 {
            let advice = evaluate(&with_streak(count, 100), fixed);
            assert_eq!(advice.streak, count);
            assert_eq!(advice.bytes, fixed);
            assert_eq!(advice.reason, "warming");
        }

        let ten = evaluate(&with_streak(10, 100), fixed);
        assert_eq!(ten.streak, 10);
        assert_eq!(ten.bytes, 950);
        assert_eq!(ten.p90_bytes, Some(100));
        assert_eq!(ten.reason, "reduced");

        for count in 11..=14 {
            assert_eq!(evaluate(&with_streak(count, 100), fixed).bytes, 950);
        }
        for count in 15..=19 {
            assert_eq!(evaluate(&with_streak(count, 100), fixed).bytes, 900);
        }
        for count in 20..=24 {
            assert_eq!(evaluate(&with_streak(count, 100), fixed).bytes, 850);
        }
        for count in [25, 30, 200] {
            let advice = evaluate(&with_streak(count, 100), fixed);
            assert_eq!(advice.streak, count);
            assert_eq!(advice.bytes, 800);
            assert_eq!(advice.reason, "reduced");
        }
    }

    #[test]
    fn reduction_rounds_down_and_floor_is_ceiled_eighty_percent() {
        let fixed = 101;
        let ten = evaluate(&with_streak(10, 10), fixed);
        // 5% of 101 is 5.05, rounded down to a conservative 5-byte reduction.
        assert_eq!(ten.bytes, 96);

        let twenty_five = evaluate(&with_streak(25, 10), fixed);
        // 20% reduction is 20 bytes, leaving ceil(80.8) = 81 bytes.
        assert_eq!(twenty_five.bytes, 81);
        assert_eq!(minimum_bytes(fixed), 81);
        assert_eq!(minimum_bytes(1), 1);
        assert_eq!(minimum_bytes(5), 4);
    }

    #[test]
    fn interruptions_reset_streak_and_rebound_to_fixed() {
        let fixed = 1_000;
        let base = with_streak(12, 100);
        assert_eq!(evaluate(&base, fixed).bytes, 950);

        let invalid_rows = [
            Sample {
                peak_bytes: Some(100),
                duration_ms: 1_000,
                readings: 3,
                complete: true,
                success: false,
            },
            Sample {
                peak_bytes: Some(100),
                duration_ms: 1_000,
                readings: 3,
                complete: false,
                success: true,
            },
            Sample {
                peak_bytes: Some(100),
                duration_ms: 1_000,
                readings: 2,
                complete: true,
                success: true,
            },
            Sample {
                peak_bytes: Some(100),
                duration_ms: 999,
                readings: 3,
                complete: true,
                success: true,
            },
            Sample {
                peak_bytes: None,
                duration_ms: 1_000,
                readings: 3,
                complete: true,
                success: true,
            },
            Sample {
                peak_bytes: Some(0),
                duration_ms: 1_000,
                readings: 3,
                complete: true,
                success: true,
            },
        ];

        for invalid in invalid_rows {
            let mut rows = base.clone();
            rows.push(invalid);
            let advice = evaluate(&rows, fixed);
            assert_eq!(advice.streak, 0);
            assert_eq!(advice.p90_bytes, None);
            assert_eq!(advice.bytes, fixed);
            assert_eq!(advice.reason, "rebound");
        }
    }

    #[test]
    fn near_base_peak_interrupts_at_exact_boundary() {
        let fixed = 1_000;
        let mut exact = with_streak(12, 100);
        exact.push(trusted(800)); // 800 * 1.25 == 1_000
        let interrupted = evaluate(&exact, fixed);
        assert_eq!(interrupted.streak, 0);
        assert_eq!(interrupted.p90_bytes, None);
        assert_eq!(interrupted.bytes, fixed);
        assert_eq!(interrupted.reason, "rebound");

        let mut below = with_streak(12, 100);
        below.push(trusted(799)); // 799 * 1.25 < 1_000
        let accepted = evaluate(&below, fixed);
        assert_eq!(accepted.streak, 13);
        assert_eq!(accepted.p90_bytes, Some(100));
        // Max peak 799 + ceil(799 / 4) = 999 beats the 5% reduction to 950.
        assert_eq!(accepted.bytes, 999);
        assert_eq!(accepted.reason, "recent_peak_floor");
    }

    #[test]
    fn only_trailing_consecutive_trusted_samples_count() {
        let fixed = 1_000;
        let mut rows = with_streak(12, 100);
        rows.push(Sample {
            peak_bytes: Some(100),
            duration_ms: 1_000,
            readings: 3,
            complete: true,
            success: false,
        });
        rows.extend(with_streak(2, 100));

        let advice = evaluate(&rows, fixed);
        assert_eq!(advice.streak, 2);
        assert_eq!(advice.p90_bytes, Some(100));
        assert_eq!(advice.bytes, fixed);
        assert_eq!(advice.reason, "warming");
    }

    #[test]
    fn p90_and_maximum_floors_protect_against_outliers() {
        let fixed = 1_000;
        // p90 700 + 50% = 1_050 beats the 950 reduced candidate.
        let stable = evaluate(&with_streak(10, 700), fixed);
        assert_eq!(stable.streak, 10);
        assert_eq!(stable.p90_bytes, Some(700));
        assert_eq!(stable.bytes, 1_050);
        assert_eq!(stable.reason, "p90_floor");

        // A single high consecutive outlier raises the max floor to 790 + 198.
        let mut rows: Vec<Sample> = vec![trusted(100); 9];
        rows.push(trusted(790));
        let outlier = evaluate(&rows, fixed);
        assert_eq!(outlier.streak, 10);
        assert_eq!(outlier.p90_bytes, Some(100));
        assert_eq!(outlier.bytes, 988);
        assert_eq!(outlier.reason, "recent_peak_floor");
    }

    #[test]
    fn high_peaks_in_failed_or_partial_rows_floor_until_evicted() {
        let fixed = 1_000;
        let high_failed = Sample {
            peak_bytes: Some(900),
            duration_ms: 1_000,
            readings: 3,
            complete: true,
            success: false,
        };
        let mut rows = vec![high_failed];
        rows.extend(with_streak(10, 100));

        let retained = evaluate(&rows, fixed);
        assert_eq!(retained.streak, 10);
        assert_eq!(retained.bytes, 1_125); // 900 + ceil(900 / 4)
        assert_eq!(retained.reason, "recent_peak_floor");

        // Dropping the high row simulates its eviction from the retained window.
        let evicted = evaluate(&rows[1..], fixed);
        assert_eq!(evicted.streak, 10);
        assert_eq!(evicted.bytes, 950);
        assert_eq!(evicted.reason, "reduced");

        let high_partial = Sample {
            peak_bytes: Some(1_200),
            duration_ms: 10,
            readings: 1,
            complete: false,
            success: false,
        };
        let mut with_partial = vec![high_partial];
        with_partial.extend(with_streak(10, 100));
        assert_eq!(evaluate(&with_partial, fixed).bytes, 1_500);

        // A failed high peak at the tail immediately rebounds above fixed.
        let mut rebounding = with_streak(15, 100);
        assert_eq!(evaluate(&rebounding, fixed).bytes, 900);
        rebounding.push(Sample {
            peak_bytes: Some(1_000),
            duration_ms: 1_000,
            readings: 3,
            complete: true,
            success: false,
        });
        let rebound = evaluate(&rebounding, fixed);
        assert_eq!(rebound.streak, 0);
        assert_eq!(rebound.bytes, 1_250); // 1_000 + ceil(1_000 / 4)
        assert_eq!(rebound.reason, "recent_peak_floor");
    }

    #[test]
    fn saturation_and_large_boundaries_never_overflow() {
        let fixed = 1_000;
        let max_failure = Sample {
            peak_bytes: Some(u64::MAX),
            duration_ms: 0,
            readings: 0,
            complete: false,
            success: false,
        };
        let saturated = evaluate(&[max_failure], fixed);
        assert_eq!(saturated.streak, 0);
        assert_eq!(saturated.bytes, u64::MAX);
        assert_eq!(saturated.reason, "recent_peak_floor");

        let huge = u64::MAX;
        let expected = huge - ((u128::from(huge) * 5) / 100) as u64;
        let reduced = evaluate(&with_streak(10, 1), huge);
        assert_eq!(reduced.streak, 10);
        assert_eq!(reduced.bytes, expected);
        assert!(reduced.bytes < huge);

        // Half of u64::MAX is below the near-base threshold; multiplying it by
        // 5 in u64 would overflow and must not be mistaken for near-base.
        let peak = u64::MAX / 2;
        let accepted = evaluate(&with_streak(10, peak), huge);
        assert_eq!(accepted.streak, 10);
        assert_eq!(accepted.bytes, expected);

        let threshold = minimum_bytes(huge);
        assert_eq!(threshold, huge - huge / 5);
        let mut exact = with_streak(10, 1);
        exact.push(trusted(threshold));
        let interrupted = evaluate(&exact, huge);
        assert_eq!(interrupted.streak, 0);
        assert_eq!(interrupted.bytes, huge);

        let mut below = with_streak(10, 1);
        below.push(trusted(threshold - 1));
        assert_eq!(evaluate(&below, huge).streak, 11);
    }

    #[test]
    fn advice_serializes_with_public_fields() {
        let advice = evaluate(&with_streak(10, 100), 1_000);
        let value = serde_json::to_value(&advice).unwrap();
        assert_eq!(value["bytes"], 950);
        assert_eq!(value["streak"], 10);
        assert_eq!(value["reason"], "reduced");
        assert_eq!(value["p90_bytes"], 100);
        assert!(format!("{advice:?}").contains("Advice"));
    }
}
