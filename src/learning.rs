//! Private per-host sampled tree history. No argv, identifiers or filesystem names.
use crate::{
    calibration::{Mode, Profile},
    changes::{self, Node},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io, path::Path, time::Instant};

mod model;
mod sql;
use model::{History, Sample};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum Work {
    Typecheck,
    Lint,
    Test,
    CargoCold,
    CargoIncremental,
    Cargo,
    Rustc,
    Build,
    Vite,
    Vitest,
    Docker,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Hint {
    pub work: Work,
    pub explicit: bool,
}
impl Hint {
    pub fn classify(
        profile: Profile,
        mode: Option<Mode>,
        script: Option<&str>,
        explicit: bool,
    ) -> Self {
        let work = match (profile, mode, script) {
            (Profile::Cargo, Some(Mode::Cold), _) => Work::CargoCold,
            (Profile::Cargo, Some(Mode::Incremental), _) => Work::CargoIncremental,
            (Profile::Cargo, ..) => Work::Cargo,
            (Profile::Rustc, ..) => Work::Rustc,
            (Profile::Docker, ..) => Work::Docker,
            (Profile::Tsc, ..) => Work::Typecheck,
            (Profile::Vite, ..) => Work::Vite,
            (_, _, Some("lint")) => Work::Lint,
            (_, _, Some("test")) => Work::Test,
            (Profile::Vitest, ..) => Work::Vitest,
            (Profile::Build, ..) => Work::Build,
        };
        Self { work, explicit }
    }
}
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Setting {
    Off,
    #[default]
    Observe,
    Apply,
}

#[derive(Debug, Serialize, Deserialize, clap::Subcommand)]
pub enum Command {
    Status,
    Show {
        profile: Work,
    },
    Set {
        mode: Setting,
        #[arg(long)]
        yes: bool,
    },
    Clear {
        #[arg(long)]
        yes: bool,
    },
}
#[derive(Default, Serialize, Deserialize, Clone)]
struct Data {
    mode: Setting,
    history: History,
    #[serde(default)]
    qualified: std::collections::BTreeSet<Work>,
}
#[derive(Default)]
pub(crate) struct Book {
    data: Data,
    db: Option<rusqlite::Connection>,
    failed: bool,
}
impl Book {
    pub(crate) fn migrate(dir: &Path, c: &rusqlite::Connection) -> io::Result<()> {
        let data = match changes::read(&dir.join("learning.json"))? {
            Node::Missing => Data::default(),
            Node::File(bytes) if bytes.len() <= 131072 => serde_json::from_slice(&bytes)?,
            _ => return Err(io::Error::other("invalid learning file")),
        };
        sql::write(c, &data)
    }
    pub(crate) fn legacy(c: &rusqlite::Connection) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&sql::read(c)?)?)
    }
    pub fn open(dir: &Path) -> io::Result<Self> {
        let c = crate::database::open(dir, true)?;
        Ok(Self {
            data: sql::read(&c)?,
            db: Some(c),
            failed: false,
        })
    }
    fn save(&mut self, candidate: Data) -> io::Result<()> {
        let tx = self
            .db
            .as_mut()
            .ok_or_else(|| io::Error::other("no learning storage"))?
            .transaction()
            .map_err(crate::database::err)?;
        sql::write(&tx, &candidate)?;
        tx.commit().map_err(crate::database::err)?;
        self.data = candidate;
        self.failed = false;
        Ok(())
    }
    pub fn enabled(&self) -> bool {
        self.data.mode != Setting::Off
    }
    pub fn bytes(&self, bytes: u64, hint: Option<Hint>) -> u64 {
        let Some(Hint {
            work,
            explicit: false,
        }) = hint
        else {
            return bytes;
        };
        if self.data.mode != Setting::Apply || self.failed || work == Work::Docker || bytes == 0 {
            return bytes;
        }
        let report = self.data.history.recommend(work, bytes);
        if report.eligible || self.data.qualified.contains(&work) {
            bytes.max(report.recommended_bytes)
        } else {
            bytes
        }
    }
    pub fn diagnostics(&self) -> Vec<String> {
        use clap::ValueEnum;
        let mut lines = vec![format!(
            "learning={:?} storage={}",
            self.data.mode,
            if self.failed { "error" } else { "ok" }
        )];
        for &work in Work::value_variants() {
            let r = self.data.history.recommend(work, baseline(work));
            if r.samples > 0 {
                lines.push(format!(
                    "learned={work:?} trusted={}/{} p90_mib={} recommend_mib={} confidence={}",
                    r.trusted,
                    r.samples,
                    r.p90_bytes
                        .map_or_else(|| "unknown".into(), |v| v.div_ceil(1 << 20).to_string()),
                    r.recommended_bytes.div_ceil(1 << 20),
                    r.confidence
                ));
            }
        }
        lines
    }
    pub fn control(&mut self, cmd: Command) -> io::Result<Value> {
        use clap::ValueEnum;
        match cmd {
            Command::Show { profile } => {
                let fixed = baseline(profile);
                let report = self.data.history.recommend(profile, fixed);
                let empirical_bytes = report.p90_bytes.map(|n| n.saturating_add(n.div_ceil(4)));
                return Ok(
                    json!({"mode":self.data.mode,"profile":profile,"fixed_bytes":fixed,"empirical_bytes":empirical_bytes,"automatic_bytes":self.bytes(fixed,Some(Hint{work:profile,explicit:false})),"qualified":self.data.qualified.contains(&profile),"report":report,"rows":self.data.history.rows(profile)}),
                );
            }
            Command::Status => (),
            Command::Set { mode, yes: true } => self.save(Data {
                mode,
                ..self.data.clone()
            })?,
            Command::Clear { yes: true } => self.save(Data {
                mode: self.data.mode,
                ..Default::default()
            })?,
            _ => return Err(io::Error::other("confirm with --yes")),
        }
        Ok(
            json!({"mode":self.data.mode,"storage_error":self.failed,"profiles":Work::value_variants().iter().map(|&work|json!({"profile":work,"report":self.data.history.recommend(work,baseline(work))})).collect::<Vec<_>>()}),
        )
    }
    pub fn record(&mut self, capture: Capture, success: bool) {
        if !self.enabled() {
            return;
        }
        let mut data = self.data.clone();
        let work = capture.work;
        data.history.observe(work, capture.finish(success));
        if data.history.recommend(work, baseline(work)).eligible {
            data.qualified.insert(work);
        }
        if self.save(data).is_err() {
            self.failed = true;
        }
    }
}
fn baseline(work: Work) -> u64 {
    crate::calibration::fixed_bytes(if work == Work::Docker {
        Profile::Docker
    } else {
        Profile::Build
    })
}
pub(crate) struct Capture {
    work: Work,
    start: Instant,
    last: Option<Instant>,
    peak: Option<u64>,
    readings: u32,
    partial: bool,
}
impl Capture {
    pub fn new(work: Work) -> Self {
        Self {
            work,
            start: Instant::now(),
            last: None,
            peak: None,
            readings: 0,
            partial: false,
        }
    }
    pub fn observe(&mut self, reading: Option<(Instant, Option<u64>)>) {
        let Some((at, rss)) = reading else { return };
        if at < self.start || self.last.is_some_and(|last| last >= at) {
            return;
        }
        self.partial |= at
            .duration_since(self.last.unwrap_or(self.start))
            .as_millis()
            > 1250;
        self.last = Some(at);
        if let Some(bytes) = rss.filter(|n| *n > 0) {
            self.peak = self.peak.max(Some(bytes));
            self.readings += 1;
        } else {
            self.partial = true
        }
    }
    fn finish(self, success: bool) -> Sample {
        let complete = !self.partial
            && self.readings >= 3
            && self.last.is_some_and(|t| t.elapsed().as_millis() <= 1500);
        Sample {
            success,
            complete,
            readings: self.readings,
            peak_bytes: self.peak,
            duration_ms: self.start.elapsed().as_millis() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn capture(work: Work, peak: u64) -> Capture {
        let mut c = Capture::new(work);
        c.start = Instant::now() - Duration::from_secs(2);
        for n in 1..=3 {
            c.observe(Some((c.start + Duration::from_millis(n * 500), Some(peak))));
        }
        c
    }
    #[test]
    fn separate_empirical_and_automatic_floors_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        crate::store::State::open(dir.path()).unwrap();
        let mut book = Book::open(dir.path()).unwrap();
        let hint = |explicit| {
            Some(Hint {
                work: Work::Typecheck,
                explicit,
            })
        };
        for _ in 0..5 {
            book.record(capture(Work::Typecheck, 400), true);
        }
        let show = book
            .control(Command::Show {
                profile: Work::Typecheck,
            })
            .unwrap();
        assert_eq!(show["empirical_bytes"], 500);
        assert_eq!(show["automatic_bytes"], 5120u64 << 20);
        assert_eq!(book.data.history.rows(Work::Lint).len(), 0);
        let mut partial = capture(Work::Typecheck, 6000 << 20);
        partial.partial = true;
        book.record(partial, false);
        assert_eq!(book.bytes(5120 << 20, hint(false)), 5120 << 20);
        book.control(Command::Set {
            mode: Setting::Apply,
            yes: true,
        })
        .unwrap();
        let mut book = Book::open(dir.path()).unwrap();
        assert_eq!(book.bytes(5120 << 20, hint(false)), 6600 << 20);
        assert_eq!(book.bytes(12 << 20, hint(true)), 12 << 20);
        for _ in 0..33 {
            book.record(capture(Work::Typecheck, 2), false);
        }
        assert_eq!(book.bytes(5120 << 20, hint(false)), 6600 << 20);
        book.control(Command::Clear { yes: true }).unwrap();
        assert_eq!(book.bytes(5120 << 20, hint(false)), 5120 << 20);
    }
}
