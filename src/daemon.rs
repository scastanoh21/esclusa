//! A single event loop serializes admission, persistence and permission delivery.
use crate::{
    ipc,
    platform::{Reading, Sampler},
    policy::{self, Decision, Input, Outcome, Reservation},
    protocol::{Phase, Reply, Request, Response},
    runtime,
    store::State,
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
    state: State,
    streams: BTreeMap<usize, UnixStream>,
    reading: Reading,
    margin: u64,
    start: Instant,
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

    fn handle(&mut self, mut socket: UnixStream, request: Request) -> io::Result<()> {
        let jobs = &self.state.jobs;
        let reply = match request {
            Request::Submit { id, bytes } => {
                if bytes == 0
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
                } else if self.state.draining || self.streams.len() >= 160 {
                    Reply::Error("admission paused or queue full".into())
                } else {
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
            Request::Doctor => Reply::Doctor {
                degraded: self.reading.degraded,
                diagnostics: self
                    .reading
                    .diagnostics
                    .iter()
                    .map(|s| s.to_string())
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
            Request::Drain | Request::Resume => {
                self.state.draining = matches!(request, Request::Drain);
                self.state.save()?;
                Reply::Ok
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
                if let Some(Request::Finish { id, ticket, code }) = finish
                    && id == job.id
                    && ticket == job.ticket
                {
                    self.state.transition(i, Phase::Finished(code))?;
                    respond(&mut socket.try_clone()?, &self.state.host, Reply::Ok);
                } else {
                    self.state.transition(i, Phase::Uncertain)?;
                }
                self.streams.remove(&i);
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
        if respond(
            &mut socket,
            &self.state.host,
            Reply::Permit(self.state.jobs[i].clone()),
        ) {
            self.streams.insert(i, socket);
        } else {
            self.state.transition(i, Phase::Uncertain)?;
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
            if ipc::authenticate(&socket).is_err() {
                continue;
            }
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(1)))?;
            socket.set_write_timeout(Some(Duration::from_secs(1)))?;
            if let Ok(request) = ipc::receive(&mut socket) {
                self.handle(socket, request)?;
            }
        }
        Ok(())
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
    let mut queue = Queue {
        state: State::open(dir)?,
        streams: BTreeMap::new(),
        reading: monitor.read(0),
        start,
        margin,
    };
    let mut last = 0;
    while !stop.load(Ordering::Acquire) {
        let now = start.elapsed().as_millis() as u64;
        if now - last >= 500 {
            queue.reading = monitor.read(now);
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
