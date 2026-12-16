//! Bounded per-host calibration history. Estimates are for shadow planning only;
//! admission continues to use fixed profile baselines.
use super::{Mode, Profile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_SAMPLES: usize = 32;
const MIN_SAMPLES: usize = 3;
const MIB: u64 = 1024 * 1024;
const CARGO_FIXED_BYTES: u64 = 5120 * MIB;
const DOCKER_FIXED_BYTES: u64 = 6144 * MIB;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimate {
    pub samples: usize,
    pub fixed_bytes: u64,
    pub predicted_bytes: u64,
    pub predicted_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sample {
    peak_bytes: u64,
    duration_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    samples: BTreeMap<Profile, BTreeMap<Mode, Vec<Sample>>>,
}

impl History {
    /// Record a nonzero observation. Samples beyond the newest 32 are discarded.
    pub fn observe(&mut self, profile: Profile, mode: Mode, peak_bytes: u64, duration_ms: u64) {
        if peak_bytes == 0 || duration_ms == 0 {
            return;
        }
        let bucket = self
            .samples
            .entry(profile)
            .or_default()
            .entry(mode)
            .or_default();
        bucket.push(Sample {
            peak_bytes,
            duration_ms,
        });
        if bucket.len() > MAX_SAMPLES {
            let excess = bucket.len() - MAX_SAMPLES;
            bucket.drain(..excess);
        }
    }

    /// Below three retained samples the fixed baseline is returned with no
    /// duration estimate. Otherwise report nearest-rank p90 peak plus 20%
    /// rounded up, and nearest-rank p50 duration.
    pub fn estimate(&self, profile: Profile, mode: Mode) -> Estimate {
        let fixed_bytes = fixed_bytes(profile);
        let stored = self
            .samples
            .get(&profile)
            .and_then(|modes| modes.get(&mode))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut recent: Vec<Sample> = stored
            .iter()
            .copied()
            .filter(|sample| sample.peak_bytes != 0 && sample.duration_ms != 0)
            .collect();
        if recent.len() > MAX_SAMPLES {
            let excess = recent.len() - MAX_SAMPLES;
            recent.drain(..excess);
        }
        let samples = recent.len();
        if samples < MIN_SAMPLES {
            return Estimate {
                samples,
                fixed_bytes,
                predicted_bytes: fixed_bytes,
                predicted_ms: None,
            };
        }
        let mut peaks: Vec<u64> = recent.iter().map(|sample| sample.peak_bytes).collect();
        let mut durations: Vec<u64> = recent.iter().map(|sample| sample.duration_ms).collect();
        peaks.sort_unstable();
        durations.sort_unstable();
        let p90 = peaks[nearest_rank_index(samples, 90)];
        let p50 = durations[nearest_rank_index(samples, 50)];
        let predicted_bytes = p90.saturating_add(p90.div_ceil(5));
        Estimate {
            samples,
            fixed_bytes,
            predicted_bytes,
            predicted_ms: Some(p50),
        }
    }
}

pub(crate) fn fixed_bytes(profile: Profile) -> u64 {
    match profile {
        Profile::Cargo
        | Profile::Rustc
        | Profile::Tsc
        | Profile::Vite
        | Profile::Vitest
        | Profile::Build => CARGO_FIXED_BYTES,
        Profile::Docker => DOCKER_FIXED_BYTES,
    }
}

fn nearest_rank_index(len: usize, percentile: usize) -> usize {
    (len * percentile).div_ceil(100).saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO_MIB: u64 = 5_368_709_120;
    const DOCKER_MIB: u64 = 6_442_450_944;

    #[test]
    fn below_three_samples_use_fixed_baseline() {
        let mut history = History::default();
        let empty = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(
            empty,
            Estimate {
                samples: 0,
                fixed_bytes: CARGO_MIB,
                predicted_bytes: CARGO_MIB,
                predicted_ms: None,
            }
        );
        assert_eq!(
            history
                .estimate(Profile::Rustc, Mode::Incremental)
                .fixed_bytes,
            CARGO_MIB
        );
        assert_eq!(
            history.estimate(Profile::Docker, Mode::Cold),
            Estimate {
                samples: 0,
                fixed_bytes: DOCKER_MIB,
                predicted_bytes: DOCKER_MIB,
                predicted_ms: None,
            }
        );

        history.observe(Profile::Cargo, Mode::Cold, 1_000_000, 50);
        let one = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(one.samples, 1);
        assert_eq!(one.predicted_bytes, CARGO_MIB);
        assert_eq!(one.predicted_ms, None);

        history.observe(Profile::Cargo, Mode::Cold, 2_000_000, 60);
        let two = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(two.samples, 2);
        assert_eq!(two.predicted_bytes, CARGO_MIB);
        assert_eq!(two.predicted_ms, None);

        history.observe(Profile::Cargo, Mode::Cold, 3_000_000, 70);
        let three = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(three.samples, 3);
        assert_ne!(three.predicted_bytes, CARGO_MIB);
        assert_eq!(three.predicted_ms, Some(60));
    }

    #[test]
    fn cold_incremental_and_profile_buckets_are_separate() {
        let mut history = History::default();
        for (peak, duration) in [
            (1_000_000_000, 100),
            (2_000_000_000, 200),
            (3_000_000_000, 300),
        ] {
            history.observe(Profile::Cargo, Mode::Cold, peak, duration);
        }
        let cold = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(cold.samples, 3);
        assert_eq!(cold.predicted_ms, Some(200));
        assert_eq!(cold.predicted_bytes, 3_000_000_000 + 600_000_000);

        let incremental = history.estimate(Profile::Cargo, Mode::Incremental);
        assert_eq!(incremental.samples, 0);
        assert_eq!(incremental.predicted_bytes, CARGO_MIB);
        assert_eq!(incremental.predicted_ms, None);

        let rustc = history.estimate(Profile::Rustc, Mode::Cold);
        assert_eq!(rustc.samples, 0);
        assert_eq!(rustc.predicted_bytes, CARGO_MIB);
        assert_eq!(rustc.predicted_ms, None);

        for (peak, duration) in [(10_000_000, 10), (20_000_000, 20), (30_000_000, 30)] {
            history.observe(Profile::Cargo, Mode::Incremental, peak, duration);
        }
        let incremental = history.estimate(Profile::Cargo, Mode::Incremental);
        assert_eq!(incremental.samples, 3);
        assert_eq!(incremental.predicted_ms, Some(20));
        assert_eq!(incremental.predicted_bytes, 30_000_000 + 6_000_000);
        assert_eq!(history.estimate(Profile::Cargo, Mode::Cold), cold);
    }

    #[test]
    fn nonzero_samples_only_are_retained() {
        let mut history = History::default();
        history.observe(Profile::Rustc, Mode::Cold, 0, 50);
        history.observe(Profile::Rustc, Mode::Cold, 500, 0);
        history.observe(Profile::Rustc, Mode::Cold, 0, 0);
        assert_eq!(history.estimate(Profile::Rustc, Mode::Cold).samples, 0);

        history.observe(Profile::Rustc, Mode::Cold, 100, 10);
        history.observe(Profile::Rustc, Mode::Cold, 200, 20);
        assert_eq!(history.estimate(Profile::Rustc, Mode::Cold).samples, 2);
        history.observe(Profile::Rustc, Mode::Cold, 300, 30);
        let estimate = history.estimate(Profile::Rustc, Mode::Cold);
        assert_eq!(estimate.samples, 3);
        assert_eq!(estimate.predicted_bytes, 360);
        assert_eq!(estimate.predicted_ms, Some(20));

        history.observe(Profile::Rustc, Mode::Cold, 0, 9999);
        history.observe(Profile::Rustc, Mode::Cold, 9999, 0);
        assert_eq!(history.estimate(Profile::Rustc, Mode::Cold), estimate);
    }

    #[test]
    fn capacity_keeps_newest_32_samples() {
        let mut history = History::default();
        for index in 0..8u64 {
            history.observe(
                Profile::Docker,
                Mode::Cold,
                1_000_000_000 + index,
                9_000 + index,
            );
        }
        for index in 0..32u64 {
            history.observe(Profile::Docker, Mode::Cold, 1_000 + index * 10, 10 + index);
        }
        let estimate = history.estimate(Profile::Docker, Mode::Cold);
        assert_eq!(estimate.samples, 32);
        // Newest 32 peaks are 1000, 1010, ..., 1310.
        // p90 nearest rank for 32 samples is rank ceil(28.8) = 29 -> index 28 = 1280.
        assert_eq!(estimate.predicted_bytes, 1280 + 256);
        // Sorted newest durations 10..=41; p50 is rank ceil(16) = 16 -> index 15 = 25.
        assert_eq!(estimate.predicted_ms, Some(25));

        let before = estimate;
        history.observe(Profile::Docker, Mode::Cold, 2_000, 10);
        let after = history.estimate(Profile::Docker, Mode::Cold);
        assert_eq!(after.samples, 32);
        assert_ne!(after, before);
        // Dropping the oldest 1000 and adding 2000 changes the p90 peak to 1290.
        assert_eq!(after.predicted_bytes, 1290 + 258);
    }

    #[test]
    fn outliers_and_percentile_rounding() {
        let mut history = History::default();
        for (peak, duration) in [
            (100, 100),
            (900, 900),
            (200, 200),
            (800, 800),
            (300, 300),
            (10_000, 1_000),
            (400, 400),
            (700, 700),
            (500, 500),
            (600, 600),
        ] {
            history.observe(Profile::Cargo, Mode::Cold, peak, duration);
        }
        let estimate = history.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(estimate.samples, 10);
        assert_eq!(estimate.predicted_bytes, 900 + 180);
        assert_eq!(estimate.predicted_ms, Some(500));

        let mut rounding = History::default();
        for _ in 0..3 {
            rounding.observe(Profile::Cargo, Mode::Incremental, 901, 7);
        }
        let estimate = rounding.estimate(Profile::Cargo, Mode::Incremental);
        assert_eq!(estimate.predicted_bytes, 901 + 181);
        assert_eq!(estimate.predicted_ms, Some(7));

        for (peak, expected) in [(1, 2), (4, 5), (5, 6), (6, 8)] {
            let mut boundary = History::default();
            for _ in 0..3 {
                boundary.observe(Profile::Rustc, Mode::Cold, peak, 1);
            }
            assert_eq!(
                boundary
                    .estimate(Profile::Rustc, Mode::Cold)
                    .predicted_bytes,
                expected
            );
        }
    }

    #[test]
    fn overflow_saturates() {
        let mut history = History::default();
        for _ in 0..3 {
            history.observe(Profile::Docker, Mode::Cold, u64::MAX, u64::MAX);
        }
        let estimate = history.estimate(Profile::Docker, Mode::Cold);
        assert_eq!(estimate.predicted_bytes, u64::MAX);
        assert_eq!(estimate.predicted_ms, Some(u64::MAX));

        let mut near_max = History::default();
        for _ in 0..3 {
            near_max.observe(Profile::Docker, Mode::Cold, u64::MAX - 1, u64::MAX - 1);
        }
        let estimate = near_max.estimate(Profile::Docker, Mode::Cold);
        assert_eq!(estimate.predicted_bytes, u64::MAX);
        assert_eq!(estimate.predicted_ms, Some(u64::MAX - 1));
    }

    #[test]
    fn json_roundtrip_is_object_keyed_and_survives_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("calibration.json");
        let mut history = History::default();
        for index in 0..35u64 {
            history.observe(
                Profile::Cargo,
                Mode::Cold,
                1_000_000 + index * 10,
                100 + index,
            );
        }
        history.observe(Profile::Docker, Mode::Incremental, 5_000_000, 750);
        let before_cargo = history.estimate(Profile::Cargo, Mode::Cold);
        let before_docker = history.estimate(Profile::Docker, Mode::Incremental);
        assert_eq!(before_cargo.samples, 32);

        let encoded = serde_json::to_vec(&history)?;
        let value: serde_json::Value = serde_json::from_slice(&encoded)?;
        assert!(value["samples"]["Cargo"]["Cold"].is_array());
        assert!(value["samples"]["Docker"]["Incremental"].is_array());
        assert!(value["samples"].is_object());
        std::fs::write(&path, &encoded)?;

        let loaded: History = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(loaded.estimate(Profile::Cargo, Mode::Cold), before_cargo);
        assert_eq!(
            loaded.estimate(Profile::Docker, Mode::Incremental),
            before_docker
        );

        let mut restarted = loaded;
        restarted.observe(Profile::Cargo, Mode::Cold, 2_000_000, 500);
        let after = restarted.estimate(Profile::Cargo, Mode::Cold);
        assert_eq!(after.samples, 32);
        assert_eq!(after.predicted_ms, Some(119));
        Ok(())
    }

    #[test]
    fn separate_histories_are_isolated() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut host_a = History::default();
        let mut host_b = History::default();
        for value in [100_000, 200_000, 300_000] {
            host_a.observe(Profile::Cargo, Mode::Cold, value, 50);
        }
        let path_a = dir.path().join("host_a.json");
        let path_b = dir.path().join("host_b.json");
        std::fs::write(&path_a, serde_json::to_vec(&host_a)?)?;

        let loaded_a: History = serde_json::from_slice(&std::fs::read(&path_a)?)?;
        assert_eq!(loaded_a.estimate(Profile::Cargo, Mode::Cold).samples, 3);
        assert_eq!(host_b.estimate(Profile::Cargo, Mode::Cold).samples, 0);
        assert_eq!(
            host_b.estimate(Profile::Cargo, Mode::Cold).predicted_bytes,
            CARGO_MIB
        );

        host_b.observe(Profile::Cargo, Mode::Cold, 900_000, 900);
        std::fs::write(&path_b, serde_json::to_vec(&host_b)?)?;
        let reloaded_a: History = serde_json::from_slice(&std::fs::read(&path_a)?)?;
        let reloaded_b: History = serde_json::from_slice(&std::fs::read(&path_b)?)?;
        assert_eq!(
            reloaded_a.estimate(Profile::Cargo, Mode::Cold),
            loaded_a.estimate(Profile::Cargo, Mode::Cold)
        );
        assert_eq!(reloaded_b.estimate(Profile::Cargo, Mode::Cold).samples, 1);
        assert_eq!(
            reloaded_b
                .estimate(Profile::Cargo, Mode::Cold)
                .predicted_bytes,
            CARGO_MIB
        );
        Ok(())
    }
}
