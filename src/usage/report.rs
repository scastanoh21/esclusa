//! An interval covers only processes observable at its endpoints.
use super::interval::Delta;
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Coverage {
    Complete,
    Partial,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Io {
    pub source: String,
    pub unit: String,
    pub coverage: Coverage,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub interval_ms: Option<u64>,
    pub members: u32,
    pub missed_members: u32,
    pub sample: u64,
    pub scan_us: u64,
    pub missed_intervals: u64,
}
impl Io {
    pub fn demo() -> Self {
        Self {
            source: "demo".into(),
            coverage: Coverage::Complete,
            interval_ms: Some(500),
            read_bytes: Some(8192),
            write_bytes: Some(4096),
            members: 1,
            ..Self::unknown()
        }
    }
    pub fn unknown() -> Self {
        Self {
            source: "unknown".into(),
            unit: "bytes".into(),
            coverage: Coverage::Unknown,
            read_bytes: None,
            write_bytes: None,
            interval_ms: None,
            members: 0,
            missed_members: 0,
            sample: 0,
            scan_us: 0,
            missed_intervals: 0,
        }
    }
    pub(super) fn from_delta(
        d: &Delta,
        interval_ms: Option<u64>,
        sample: u64,
        scan_us: u64,
        missed_intervals: u64,
    ) -> Self {
        let valid = interval_ms.is_some() && d.measured > 0;
        Self {
            source: if cfg!(target_os = "linux") {
                "proc_logical"
            } else {
                "rusage_disk"
            }
            .into(),
            unit: "bytes".into(),
            coverage: if !valid {
                Coverage::Unknown
            } else if d.missed == 0 {
                Coverage::Complete
            } else {
                Coverage::Partial
            },
            read_bytes: valid.then_some(d.read),
            write_bytes: valid.then_some(d.written),
            interval_ms,
            members: d.measured,
            missed_members: d.missed,
            sample,
            scan_us,
            missed_intervals,
        }
    }
    // Never combine distinct windows or count missing data as zero.
    pub fn merge(&mut self, other: &Self) {
        if self.sample != other.sample
            || self.interval_ms != other.interval_ms
            || self.source != other.source
        {
            *self = Self::unknown();
            return;
        }
        let add = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(x), Some(y)) => x.checked_add(y),
            _ => a.or(b),
        };
        let (Some(r), Some(w)) = (
            add(self.read_bytes, other.read_bytes),
            add(self.write_bytes, other.write_bytes),
        ) else {
            self.coverage = Coverage::Unknown;
            self.read_bytes = None;
            self.write_bytes = None;
            self.missed_members = self
                .missed_members
                .saturating_add(other.missed_members)
                .saturating_add(1);
            return;
        };
        self.read_bytes = Some(r);
        self.write_bytes = Some(w);
        self.members = self.members.saturating_add(other.members);
        self.missed_members = self.missed_members.saturating_add(other.missed_members);
        if other.coverage != Coverage::Complete || self.coverage != Coverage::Complete {
            self.coverage = Coverage::Partial
        }
    }
    pub fn line(&self) -> String {
        let show = |n: Option<u64>| n.map_or_else(|| "?".to_string(), |n| n.to_string());
        format!(
            "I/O R {} W {} B / {} ms · {} · {}",
            show(self.read_bytes),
            show(self.write_bytes),
            show(self.interval_ms),
            self.source,
            match self.coverage {
                Coverage::Complete => "complete",
                Coverage::Partial => "partial",
                Coverage::Unknown => "unknown",
            }
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn totals_require_common_window_and_checked_sums() {
        let d = Delta {
            read: 10,
            written: 4,
            measured: 2,
            missed: 0,
        };
        let make = |s| Io::from_delta(&d, Some(500), s, 40, 0);
        let mut a = make(2);
        a.merge(&make(2));
        assert_eq!(
            (a.read_bytes, a.write_bytes, a.members),
            (Some(20), Some(8), 4)
        );
        assert_eq!(a.coverage, Coverage::Complete);
        a.merge(&Io::from_delta(&Delta::default(), Some(500), 2, 40, 0));
        assert_eq!(a.coverage, Coverage::Partial);
        a.merge(&make(3));
        assert_eq!(a.coverage, Coverage::Unknown);
        assert!(a.read_bytes.is_none());
        let mut b = make(2);
        b.read_bytes = Some(u64::MAX);
        b.merge(&make(2));
        assert!(b.read_bytes.is_none() && b.write_bytes.is_none());
    }
}
