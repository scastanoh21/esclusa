//! A single event loop serializes admission, persistence and permission delivery.
use crate::{
    identity, ipc,
    platform::{Reading, Sampler},
    policy::{self, Decision, Input, Outcome, Reservation},
    protocol::{Phase, Reply, Request, Response},
    runtime,
    store::{Launch, State},
};
use std::{
    collections::BTreeMap,
    io,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Queue {
    usage: crate::usage::Tracker,
    observations: BTreeMap<usize, crate::calibration::Observation>,
    state: State,
    streams: BTreeMap<usize, UnixStream>,
    reading: Reading,
    margin: u64,
    start: Instant,
    issued: BTreeMap<usize, Instant>,
}

fn respond(socket: &mut UnixStream, host: &str, result: Reply) -> bool {
    ipc::send(
        socket,
        &Response {
            host: host.to_owned(),
            result,
        },
    )
    .is_ok()
}

impl Queue {
    fn read_only(&self, host: &str, query: crate::integration::Query) -> Reply {
        use crate::integration::Query;
        use serde_json::json;
        if host != self.state.host {
            return Reply::Error("host mismatch".into());
        }
        let jobs = &self.state.jobs;
        let summary = |j: &crate::protocol::Job| {
            json!({
                "ticket":j.ticket,"phase":j.phase,"bytes":j.bytes,
                "source":self.state.attributions.get(&j.ticket).map(|a|a.source),
            })
        };
        Reply::Read(match query {
            Query::Status => {
                let active: Vec<_> = jobs
                    .iter()
                    .filter(|j| {
                        matches!(j.phase, Phase::Running | Phase::Queued | Phase::Uncertain)
                    })
                    .map(summary)
                    .collect();
                json!({"host":host,"draining":self.state.draining,"jobs":active,"total":jobs.len()})
            }
            Query::Why { ticket } => {
                let Some(j) = jobs.iter().find(|j| j.ticket == ticket) else {
                    return Reply::Error("unknown ticket".into());
                };
                let decision = (j.phase == Phase::Queued).then(|| self.decision(j.bytes, j.ticket));
                let launch = self.state.launches.get(&ticket);
                json!({"host":host,"job":summary(j),"decision":decision,
                    "external":launch.map(|l|l.external),"oom":launch.and_then(|l|l.oom),
                    "main_exit":launch.and_then(|l|l.main_exit),"scoped":launch.map(|l|l.scoped)})
            }
            Query::Plan { profile } => {
                use crate::calibration::{Mode, Profile};
                let Ok(key) = <Profile as clap::ValueEnum>::from_str(&profile, false) else {
                    return Reply::Error("unknown profile".into());
                };
                let cold = self.state.history.estimate(key, Mode::Cold);
                let incremental = self.state.history.estimate(key, Mode::Incremental);
                json!({"host":host,"profile":profile,"decision":self.decision(cold.fixed_bytes,u64::MAX),
                    "adaptive":false,"cold":cold,"incremental":incremental})
            }
            Query::Events { after, limit } => {
                if !(1..=100).contains(&limit) || after > self.state.events.len() as u64 {
                    return Reply::Error("invalid cursor".into());
                }
                let events: Vec<_> = self
                    .state
                    .events
                    .iter()
                    .skip(after as usize)
                    .take(limit.into())
                    .collect();
                let next = events.last().map_or(after, |e| e.seq);
                json!({"host":host,"events":events,"next":next})
            }
        })
    }
    fn decision(&self, bytes: u64, ticket: u64) -> Decision {
        let jobs = &self.state.jobs;
        let active: Vec<_> = jobs
            .iter()
            .filter(|j| matches!(j.phase, Phase::Running | Phase::Uncertain))
            .map(|j| Reservation {
                requested: j.bytes,
                resident: 0,
            })
            .collect();
        let head = jobs
            .iter()
            .find(|j| j.phase == Phase::Queued)
            .map_or(ticket, |j| j.ticket);
        let mut decision = policy::decide(Input {
            now_ms: self.start.elapsed().as_millis() as u64,
            max_age_ms: 1500,
            sample: self.reading.sample,
            margin: self.margin,
            active: &active,
            max_active: 1,
            head_ticket: head,
            ticket,
            requested: bytes,
        });
        if let Some(e) = &mut decision.evidence {
            let field = |key: &str| {
                self.reading
                    .diagnostics
                    .iter()
                    .find_map(|s| s.strip_prefix(key))
            };
            e.cpu_bp = field("cpu_bp=").and_then(|v| v.parse().ok());
            e.pressure = field("pressure_reason=").map(str::to_owned);
        }
        if self.state.draining && bytes > 0 {
            decision.reasons.push(policy::Reason::Draining);
            if decision.outcome == Outcome::Grant {
                decision.outcome = Outcome::Wait;
            }
        }
        decision
    }

    fn view(&self, i: usize) -> Reply {
        let job = self.state.jobs[i].clone();
        let decision = (job.phase == Phase::Queued).then(|| self.decision(job.bytes, job.ticket));
        Reply::Job { job, decision }
    }

    fn handle(&mut self, mut socket: UnixStream, peer: u32, request: Request) -> io::Result<()> {
        let jobs = &self.state.jobs;
        let reply = match request {
            Request::Estimate { profile, mode } => {
                let estimate = self.state.history.estimate(profile, mode);
                Reply::Read(
                    serde_json::json!({"profile":profile,"mode":mode,"estimate":estimate,
                    "adaptive":false,"fixed":self.decision(estimate.fixed_bytes,u64::MAX),
                    "dry_run":self.decision(estimate.predicted_bytes,u64::MAX)}),
                )
            }
            Request::Read { host, query } => self.read_only(&host, query),
            Request::Submit {
                id,
                bytes,
                attribution,
            } => {
                if attribution.as_ref().is_some_and(|a| !a.valid())
                    || bytes == 0
                    || id.is_empty()
                    || id.len() > 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    Reply::Error("invalid reservation".into())
                } else if let Some(i) = jobs.iter().position(|j| j.id == id) {
                    if jobs[i].bytes != bytes {
                        Reply::Error("request conflict".into())
                    } else {
                        self.view(i)
                    }
                } else if self.state.nested.contains_key(&id) {
                    Reply::Error("nested request already consumed".into())
                } else if let Some(parent) = jobs
                    .iter()
                    .find(|job| matches!(job.phase, Phase::Running | Phase::Uncertain))
                    && let Some(launch) = self.state.launches.get(&parent.ticket)
                    && let Some(membership) = nested_membership(&launch.leader, peer)
                {
                    if parent.phase != Phase::Running || bytes > parent.bytes || !membership {
                        Reply::Error("incompatible or unverifiable nested reservation".into())
                    } else {
                        self.state.nested.insert(id, parent.ticket);
                        self.state.save()?;
                        Reply::Reuse {
                            parent: parent.clone(),
                        }
                    }
                } else if self.state.draining || self.streams.len() >= 160 {
                    Reply::Error("admission paused or queue full".into())
                } else {
                    if let Some(a) = attribution {
                        self.state.attributions.insert(jobs.len() as u64 + 1, a);
                    }
                    let i = self.state.enqueue(id, bytes)?;
                    if respond(
                        &mut socket,
                        &self.state.host,
                        Reply::Queued(self.state.jobs[i].clone()),
                    ) {
                        self.streams.insert(i, socket);
                    } else {
                        self.state.transition(i, Phase::Cancelled)?;
                    }
                    return Ok(());
                }
            }
            Request::Status => {
                let mut visible: Vec<_> = jobs
                    .iter()
                    .filter(|j| {
                        matches!(j.phase, Phase::Queued | Phase::Running | Phase::Uncertain)
                    })
                    .cloned()
                    .collect();
                visible.extend(
                    jobs.iter()
                        .rev()
                        .filter(|j| {
                            !matches!(j.phase, Phase::Queued | Phase::Running | Phase::Uncertain)
                        })
                        .take(32)
                        .cloned(),
                );
                Reply::Status {
                    draining: self.state.draining,
                    total: jobs.len(),
                    jobs: visible,
                }
            }
            Request::Recover {
                id,
                ticket,
                verified_stopped,
            } => {
                if verified_stopped
                    && let Some(i) = jobs.iter().position(|job| {
                        job.id == id && job.ticket == ticket && job.phase == Phase::Uncertain
                    })
                    && self.state.launches.get(&ticket).is_none_or(|launch| {
                        matches!(identity::group_alive(&launch.leader), Ok(false))
                    })
                {
                    self.state.recovered.push(ticket);
                    self.state.transition(i, Phase::Cancelled)?;
                    Reply::Ok
                } else {
                    Reply::Error("recovery requires matching uncertain ticket, verified stop and absent group".into())
                }
            }
            Request::ProcessRoots => {
                let roots = jobs
                    .iter()
                    .filter(|j| matches!(j.phase, Phase::Running | Phase::Uncertain))
                    .map(|j| self.state.launches.get(&j.ticket).map(|l| l.leader.clone()))
                    .collect::<Option<Vec<_>>>();
                match roots {
                    Some(ids) if ids.len() <= 128 => Reply::ProcessRoots(ids),
                    _ => Reply::Error("incomplete launch identities".into()),
                }
            }
            Request::Doctor => Reply::Doctor {
                degraded: self.reading.degraded || jobs.iter().any(|j| j.phase == Phase::Uncertain),
                diagnostics: self
                    .reading
                    .diagnostics
                    .iter()
                    .cloned()
                    .chain([
                        format!("daemon_version={}", crate::brand::VERSION),
                        "process_roots=v1".into(),
                        format!("protected={} MiB", self.margin >> 20),
                    ])
                    .chain(
                        jobs.iter()
                            .find(|job| job.phase == Phase::Queued)
                            .map(|job| {
                                let head = self.decision(job.bytes, job.ticket);
                                let blocked = head.reasons.iter().any(|r| {
                                    matches!(
                                        r,
                                        policy::Reason::InsufficientMemory
                                            | policy::Reason::StaleSample
                                            | policy::Reason::MissingSample
                                            | policy::Reason::Impossible
                                    )
                                });
                                format!("head_memory_blocked={blocked}")
                            }),
                    )
                    .chain(
                        jobs.iter()
                            .filter(|j| j.phase == Phase::Running)
                            .take(32)
                            .map(|j| self.usage.diagnostic(j.ticket)),
                    )
                    .chain(self.reading.sample.into_iter().flat_map(|sample| {
                        let age = (self.start.elapsed().as_millis() as u64)
                            .saturating_sub(sample.measured_ms);
                        [
                            format!("sample_age={age} ms"),
                            format!("sample_ms={}", sample.measured_ms),
                            format!("total_bytes={}", sample.total),
                            format!(
                                "pressure={}",
                                if sample.pressure_closed {
                                    "closed"
                                } else {
                                    "open"
                                }
                            ),
                            sample
                                .ancestor_free
                                .map_or("ancestor_limit=none".into(), |bytes| {
                                    format!("ancestor_free={} MiB", bytes >> 20)
                                }),
                        ]
                    }))
                    .chain(std::iter::once(if cfg!(target_os = "macos") {
                        "limits_advisory".into()
                    } else {
                        "systemd_scope_opt_in".into()
                    }))
                    .chain(
                        self.state
                            .jobs
                            .iter()
                            .filter(|j| j.phase == Phase::Uncertain)
                            .map(|j| {
                                match self.state.launches.get(&j.ticket) {
                                    Some(l) if l.external => "uncertain_external",
                                    Some(l) if l.scoped => "uncertain_scope",
                                    _ => "uncertain_reservation",
                                }
                                .to_owned()
                            }),
                    )
                    .collect(),
                available: self.reading.sample.map(|s| s.available),
            },
            Request::Plan { bytes } => Reply::Plan(self.decision(bytes, u64::MAX)),
            Request::Why { id } => jobs
                .iter()
                .position(|j| j.id == id)
                .map_or_else(|| Reply::Error("unknown request".into()), |i| self.view(i)),
            Request::Cancel { id } => {
                if let Some(i) = jobs
                    .iter()
                    .position(|j| j.id == id && j.phase == Phase::Queued)
                {
                    self.state.transition(i, Phase::Cancelled)?;
                    if let Some(mut waiter) = self.streams.remove(&i) {
                        respond(&mut waiter, &self.state.host, self.view(i));
                    }
                    Reply::Ok
                } else {
                    Reply::Error("not queued".into())
                }
            }
            Request::Maintenance {
                host,
                expected,
                draining,
            } => {
                if host != self.state.host
                    || expected != self.state.draining
                    || jobs.iter().any(|j| {
                        matches!(j.phase, Phase::Running | Phase::Queued | Phase::Uncertain)
                    })
                {
                    Reply::Error("maintenance preconditions changed".into())
                } else {
                    self.state.draining = draining;
                    self.state.save()?;
                    Reply::Ok
                }
            }
            Request::Drain | Request::Resume => {
                if let Ok(_guard) = self.state.admission_guard() {
                    self.state.draining = matches!(request, Request::Drain);
                    self.state.save()?;
                    Reply::Ok
                } else {
                    Reply::Error("maintenance in progress".into())
                }
            }
            _ => Reply::Error("reservation connection required".into()),
        };
        respond(&mut socket, &self.state.host, reply);
        Ok(())
    }

    fn advance(&mut self) -> io::Result<()> {
        let mut head = None;
        for i in self.streams.keys().copied().collect::<Vec<_>>() {
            let stream = &self.streams[&i];
            let job = &self.state.jobs[i];
            if job.phase == Phase::Running {
                if !self.state.launches.contains_key(&job.ticket)
                    && self
                        .issued
                        .get(&i)
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
                {
                    self.state.transition(i, Phase::Uncertain)?;
                    self.streams.remove(&i);
                    self.issued.remove(&i);
                    continue;
                }
                let socket = stream;
                socket.set_nonblocking(true)?;
                let mut byte = [0u8];
                // SAFETY: socket is open and byte points to one writable byte.
                use std::os::fd::AsRawFd;
                let n = unsafe {
                    libc::recv(
                        socket.as_raw_fd(),
                        byte.as_mut_ptr().cast(),
                        1,
                        libc::MSG_PEEK,
                    )
                };
                let error = io::Error::last_os_error();
                socket.set_nonblocking(false)?;
                if n < 0
                    && matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    )
                {
                    continue;
                }
                let finish = if n > 0 {
                    ipc::receive::<Request>(&mut socket.try_clone()?).ok()
                } else {
                    None
                };
                if let Some(Request::Bind {
                    id,
                    ticket,
                    pid,
                    external,
                    scoped,
                }) = finish.as_ref()
                {
                    let leader = identity::inspect(*pid).ok().flatten();
                    if *id == job.id
                        && *ticket == job.ticket
                        && !self.state.launches.contains_key(ticket)
                        && self
                            .issued
                            .get(&i)
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
                        && let Some(leader) = leader
                        && leader.group == *pid
                        && Some(leader.parent) == ipc::authenticate(socket).ok()
                    {
                        self.state.launches.insert(
                            *ticket,
                            Launch {
                                leader,
                                external: *external,
                                scoped: *scoped,
                                main_exit: None,
                                oom: None,
                            },
                        );
                        self.state.save()?;
                        respond(&mut socket.try_clone()?, &self.state.host, Reply::Ok);
                        continue;
                    }
                }
                if let Some(Request::MainExit {
                    observation,
                    id,
                    ticket,
                    code,
                    oom,
                }) = finish.as_ref()
                    && *id == job.id
                    && *ticket == job.ticket
                    && let Some(launch) = self.state.launches.get_mut(ticket)
                    && launch.main_exit.is_none()
                {
                    launch.main_exit = Some(*code);
                    launch.oom = *oom;
                    if *code == 0
                        && !launch.external
                        && *oom != Some(true)
                        && let Some(sample) = observation
                        && sample.profile != crate::calibration::Profile::Docker
                    {
                        self.observations.insert(i, *sample);
                    }
                    self.state.save()?;
                    respond(&mut socket.try_clone()?, &self.state.host, Reply::Ok);
                    continue;
                }
                if let Some(Request::Finish { id, ticket, code }) = finish
                    && id == job.id
                    && ticket == job.ticket
                    && self.state.launches.get(&ticket).is_none_or(|launch| {
                        launch.main_exit == Some(code)
                            && matches!(identity::group_alive(&launch.leader), Ok(false))
                    })
                {
                    let phase = if self.state.launches.get(&ticket).is_some_and(|l| l.external)
                        && code != 0
                    {
                        Phase::Uncertain
                    } else {
                        Phase::Finished(code)
                    };
                    if let Some(sample) = self.observations.remove(&i) {
                        self.state.history.observe(
                            sample.profile,
                            sample.mode,
                            sample.peak_bytes,
                            sample.duration_ms,
                        );
                    }
                    self.state.transition(i, phase)?;
                    respond(&mut socket.try_clone()?, &self.state.host, Reply::Ok);
                } else {
                    self.state.transition(i, Phase::Uncertain)?;
                }
                self.streams.remove(&i);
                self.issued.remove(&i);
                self.observations.remove(&i);
            } else if !ipc::connected(stream).unwrap_or(false) {
                self.state.transition(i, Phase::Cancelled)?;
                self.streams.remove(&i);
            } else if head.is_none() {
                head = Some(i);
            }
        }
        let Some(i) = head else { return Ok(()) };
        let job = self.state.jobs[i].clone();
        let decision = self.decision(job.bytes, job.ticket);
        if decision.outcome == Outcome::Wait {
            return Ok(());
        }
        let mut socket = self.streams.remove(&i).expect("live head");
        if decision.outcome == Outcome::Reject {
            self.state.transition(i, Phase::Rejected)?;
            respond(
                &mut socket,
                &self.state.host,
                Reply::Job {
                    job: self.state.jobs[i].clone(),
                    decision: Some(decision),
                },
            );
            return Ok(());
        }
        if !respond(&mut socket, &self.state.host, Reply::Offer(job.clone()))
            || !matches!(ipc::receive::<Request>(&mut socket),Ok(Request::Confirm{id,ticket}) if id==job.id && ticket==job.ticket)
            || !ipc::connected(&socket).unwrap_or(false)
            || self.decision(job.bytes, job.ticket).outcome != Outcome::Grant
        {
            self.state.transition(i, Phase::Cancelled)?;
            respond(&mut socket, &self.state.host, self.view(i));
            return Ok(());
        }
        self.state.transition(i, Phase::Running)?;
        self.issued.insert(i, Instant::now());
        if respond(
            &mut socket,
            &self.state.host,
            Reply::Permit(self.state.jobs[i].clone()),
        ) {
            self.streams.insert(i, socket);
        } else {
            self.state.transition(i, Phase::Uncertain)?;
            self.issued.remove(&i);
        }
        Ok(())
    }

    fn accept(&mut self, listener: &UnixListener) -> io::Result<()> {
        for _ in 0..16 {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let Ok(peer) = ipc::authenticate(&socket) else {
                continue;
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(1)))?;
            socket.set_write_timeout(Some(Duration::from_secs(1)))?;
            if let Ok(request) = ipc::receive(&mut socket) {
                self.handle(socket, peer, request)?;
            }
        }
        Ok(())
    }
}

// An orphaned descendant cannot prove its ancestry after the leader exits.
// Reject it immediately to avoid waiting on the group it is keeping alive.
fn nested_membership(leader: &identity::Identity, peer: u32) -> Option<bool> {
    match identity::inspect(peer) {
        Ok(Some(p)) if p.group != leader.group || p.boot != leader.boot => None,
        Ok(Some(_)) => Some(identity::member(leader, peer).unwrap_or(false)),
        _ => Some(false),
    }
}

pub fn serve(
    dir: &Path,
    mut monitor: impl Sampler,
    margin: u64,
    stop: &AtomicBool,
) -> io::Result<()> {
    let (_lock, listener) = runtime::bind(dir)?;
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    let mut metrics = crate::metrics::Meter::default();
    let mut reading = monitor.read(0);
    if monitor.native() {
        reading.diagnostics.extend(metrics.read(0));
    }
    let mut queue = Queue {
        usage: Default::default(),
        observations: BTreeMap::new(),
        state: State::open(dir)?,
        streams: BTreeMap::new(),
        issued: BTreeMap::new(),
        reading,
        start,
        margin,
    };
    let mut last = 0;
    while !stop.load(Ordering::Acquire) {
        let now = start.elapsed().as_millis() as u64;
        if now - last >= 500 {
            if monitor.native() && std::env::var_os("PUFFKIP_NO_PROCESS_SCAN").is_none() {
                let roots = queue
                    .state
                    .jobs
                    .iter()
                    .filter(|j| j.phase == Phase::Running)
                    .filter_map(|j| {
                        queue
                            .state
                            .launches
                            .get(&j.ticket)
                            .map(|l| (j.ticket, l.leader.clone()))
                    })
                    .collect::<Vec<_>>();
                queue.usage.tick(&roots);
            }
            queue.reading = monitor.read(now);
            if monitor.native() {
                queue.reading.diagnostics.extend(metrics.read(now));
            }
            last = now;
        }
        queue.accept(&listener)?;
        queue.advance()?;
        thread::sleep(Duration::from_millis(if queue.streams.is_empty() {
            40
        } else {
            10
        }));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_permission_closes_connection_before_binding() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut state = State::open(dir.path())?;
        let index = state.enqueue("old".into(), 10)?;
        state.transition(index, Phase::Running)?;
        let (server, mut client) = UnixStream::pair()?;
        let mut queue = Queue {
            usage: Default::default(),
            observations: BTreeMap::new(),
            state,
            streams: BTreeMap::from([(index, server)]),
            issued: BTreeMap::from([(index, Instant::now() - Duration::from_secs(11))]),
            reading: Reading {
                sample: None,
                degraded: true,
                diagnostics: vec![],
            },
            margin: 0,
            start: Instant::now(),
        };
        ipc::send(
            &mut client,
            &Request::Bind {
                id: "old".into(),
                ticket: 1,
                pid: 1,
                external: false,
                scoped: false,
            },
        )?;
        queue.advance()?;
        assert!(queue.state.launches.is_empty());
        assert_eq!(queue.state.jobs[index].phase, Phase::Uncertain);
        assert!(ipc::receive::<Response>(&mut client).is_err());
        Ok(())
    }
}
