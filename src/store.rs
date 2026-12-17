//! The daemon is the only writer. Replace a complete snapshot before replying.
//! A failed commit stops the loop so a partially acknowledged grant cannot be reused.
use crate::protocol::{Job, Phase};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub leader: crate::identity::Identity,
    pub external: bool,
    pub scoped: bool,
    pub main_exit: Option<i32>,
    pub oom: Option<bool>,
}
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub ticket: u64,
    pub phase: Phase,
}

#[derive(Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub history: crate::calibration::History,
    #[serde(default)]
    pub attributions: BTreeMap<u64, crate::integration::Attribution>,
    #[serde(default)]
    pub launches: BTreeMap<u64, Launch>,
    #[serde(default)]
    pub recovered: Vec<u64>,
    #[serde(default)]
    pub nested: BTreeMap<String, u64>,
    version: u8,
    pub host: String,
    pub draining: bool,
    pub jobs: Vec<Job>,
    pub events: Vec<Event>,
    #[serde(skip)]
    dir: PathBuf,
}

impl State {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let mut state: Self = match File::open(dir.join("state.json")) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut key = [0u8; 16];
                File::open("/dev/urandom")?.read_exact(&mut key)?;
                Self {
                    history: Default::default(),
                    attributions: BTreeMap::new(),
                    launches: BTreeMap::new(),
                    recovered: vec![],
                    nested: BTreeMap::new(),
                    version: 1,
                    host: format!("{:032x}", u128::from_be_bytes(key)),
                    draining: false,
                    jobs: vec![],
                    events: vec![],
                    dir: PathBuf::new(),
                }
            }
            Err(e) => return Err(e),
        };
        if state.version != 1
            || state
                .jobs
                .iter()
                .enumerate()
                .any(|(i, j)| j.ticket != i as u64 + 1)
        {
            return Err(io::Error::other("invalid scheduler state"));
        }
        state.dir = dir.into();
        for index in 0..state.jobs.len() {
            let phase = match state.jobs[index].phase {
                Phase::Queued => Phase::Cancelled,
                Phase::Running => {
                    let ticket = state.jobs[index].ticket;
                    match state.launches.get(&ticket) {
                        Some(
                            launch @ Launch {
                                main_exit: Some(code),
                                ..
                            },
                        ) if !launch.external
                            && !launch.scoped
                            && matches!(
                                crate::identity::group_alive(&launch.leader),
                                Ok(false)
                            ) =>
                        {
                            Phase::Finished(*code)
                        }
                        _ => Phase::Uncertain,
                    }
                }
                _ => continue,
            };
            state.record(index, phase);
        }
        state.save()?;
        Ok(state)
    }

    pub(crate) fn admission_guard(&self) -> io::Result<File> {
        let guard = File::open(&self.dir)?;
        guard.try_lock_shared().map_err(io::Error::from)?;
        Ok(guard)
    }

    pub fn save(&self) -> io::Result<()> {
        let tmp = self.dir.join("state.next");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        fs::rename(tmp, self.dir.join("state.json"))?;
        File::open(&self.dir)?.sync_all()
    }

    fn record(&mut self, index: usize, phase: Phase) {
        let job = &mut self.jobs[index];
        job.phase = phase.clone();
        self.events.push(Event {
            seq: self.events.len() as u64 + 1,
            ticket: job.ticket,
            phase,
        });
    }

    pub fn transition(&mut self, index: usize, phase: Phase) -> io::Result<()> {
        self.record(index, phase);
        self.save()
    }

    pub fn enqueue(&mut self, id: String, bytes: u64) -> io::Result<usize> {
        let index = self.jobs.len();
        self.jobs.push(Job {
            id,
            ticket: index as u64 + 1,
            bytes,
            phase: Phase::Queued,
        });
        self.transition(index, Phase::Queued)?;
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_fences_grants_and_cancels_waiters() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut state = State::open(tmp.path())?;
        let i = state.enqueue("first".into(), 10)?;
        state.transition(i, Phase::Running)?;
        state.enqueue("second".into(), 20)?;
        let next = State::open(tmp.path())?;
        assert_eq!(next.host, state.host);
        assert_eq!(next.jobs[0].phase, Phase::Uncertain);
        assert_eq!(next.jobs[1].phase, Phase::Cancelled);
        assert_eq!(next.events.len(), 5);
        assert_eq!(State::open(tmp.path())?.events.len(), 5);
        Ok(())
    }
}
