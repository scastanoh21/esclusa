use esclusa::{
    daemon, ipc,
    platform::{Reading, Sampler},
    policy::Sample,
    protocol::{Phase, Reply, Request, Response},
};
use std::{
    os::unix::net::UnixStream,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Fixed;
impl Sampler for Fixed {
    fn new(_: u64) -> Self {
        Self
    }
    fn read(&mut self, now: u64) -> Reading {
        Reading {
            sample: Some(Sample {
                measured_ms: now,
                total: 11671 << 20,
                available: 8394 << 20,
                ancestor_free: None,
                pressure_closed: false,
            }),
            degraded: false,
            diagnostics: vec![],
        }
    }
}
struct Host {
    dir: tempfile::TempDir,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<std::io::Result<()>>>,
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap().unwrap();
    }
}
impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::spawn(move || daemon::serve(&path, Fixed, 2048 << 20, &flag));
        let host = Self {
            dir,
            stop,
            worker: Some(worker),
        };
        let start = Instant::now();
        while !host.dir.path().join("state.json").exists() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
        host
    }
    fn send(&self, r: Request) -> UnixStream {
        let mut s = UnixStream::connect(self.dir.path().join("socket")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        ipc::send(&mut s, &r).unwrap();
        s
    }
    fn call(&self, r: Request) -> Response {
        ipc::receive(&mut self.send(r)).unwrap()
    }
    fn submit(&self, i: u64) -> UnixStream {
        let mut s = self.send(Request::Submit {
            id: i.to_string(),
            bytes: 1 << 20,
        });
        assert!(matches!(reply(&mut s),Reply::Queued(j) if j.ticket==i));
        s
    }
    fn cli(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_esclusa"))
            .current_dir(self.dir.path())
            .env_clear()
            .env("ESCLUSA_HOME", self.dir.path())
            .args(args)
            .output()
            .unwrap()
    }
}
fn reply(s: &mut UnixStream) -> Reply {
    ipc::receive::<Response>(s).unwrap().result
}
fn grant(s: &mut UnixStream, ticket: u64) {
    assert!(matches!(reply(s),Reply::Offer(j) if j.ticket==ticket));
    ipc::send(
        s,
        &Request::Confirm {
            id: ticket.to_string(),
            ticket,
        },
    )
    .unwrap();
    assert!(matches!(reply(s),Reply::Permit(j) if j.ticket==ticket && j.phase==Phase::Running));
}
fn finish(s: &mut UnixStream, ticket: u64) {
    ipc::send(
        s,
        &Request::Finish {
            id: ticket.to_string(),
            ticket,
            code: 0,
        },
    )
    .unwrap();
    assert!(matches!(reply(s), Reply::Ok));
}
#[test]
fn hundred_outstanding_requests_are_exclusive_and_fifo() {
    let h = Host::new();
    let mut first = h.submit(1);
    grant(&mut first, 1);
    let waiting: Vec<_> = (2..=100).map(|i| (i, h.submit(i))).collect();
    assert!(
        matches!(h.call(Request::Status).result,Reply::Status{jobs,..} if jobs.len()==100 && jobs.iter().filter(|j|j.phase==Phase::Running).count()==1)
    );
    finish(&mut first, 1);
    for (ticket, mut socket) in waiting {
        grant(&mut socket, ticket);
        finish(&mut socket, ticket);
    }
    let data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.dir.path().join("state.json")).unwrap()).unwrap();
    let mut active = None;
    let mut completed = 0;
    for event in data["events"].as_array().unwrap() {
        let ticket = event["ticket"].as_u64().unwrap();
        if event["phase"] == "Running" {
            assert_eq!(ticket, completed + 1);
            assert!(active.replace(ticket).is_none());
        } else if event["phase"]["Finished"] == 0 {
            assert_eq!(active.take(), Some(ticket));
            completed += 1;
        }
    }
    assert_eq!(completed, 100);
    assert!(active.is_none());
}
#[test]
fn isolated_hosts_progress_independently() {
    let a = Host::new();
    let b = Host::new();
    assert_ne!(a.call(Request::Doctor).host, b.call(Request::Doctor).host);
    let mut left = a.submit(1);
    grant(&mut left, 1);
    let mut right = b.submit(1);
    grant(&mut right, 1);
    finish(&mut right, 1);
    finish(&mut left, 1);
}
#[test]
fn client_controls_and_exact_command() {
    let h = Host::new();
    for cmd in [
        &["doctor", "--json"][..],
        &["status"],
        &["plan", "--", "cargo", "build"],
        &["drain"],
        &["resume"],
    ] {
        let out = h.cli(cmd);
        assert!(out.status.success(), "{out:?}");
    }
    let out = h.cli(&[
        "run",
        "--id",
        "alpha",
        "--mib",
        "1",
        "--",
        "/bin/sh",
        "-c",
        "printf '%s' \"$1\"; printf err >&2; exit 23",
        "fixture",
        "two words",
    ]);
    assert_eq!(out.status.code(), Some(23), "{out:?}");
    assert_eq!(out.stdout, b"two words");
    assert_eq!(out.stderr, b"err");
    assert_eq!(h.cli(&["wait", "alpha"]).status.code(), Some(23));
    assert!(h.cli(&["why", "alpha"]).status.success());
    assert!(
        !std::fs::read_to_string(h.dir.path().join("state.json"))
            .unwrap()
            .contains("two words")
    );
}
#[test]
fn disconnected_and_cancelled_waiters_never_receive_permission() {
    let h = Host::new();
    let mut one = h.submit(1);
    grant(&mut one, 1);
    drop(h.submit(2));
    let mut three = h.submit(3);
    assert!(h.cli(&["cancel", "3"]).status.success());
    assert!(matches!(reply(&mut three),Reply::Job{job,..} if job.phase==Phase::Cancelled));
    finish(&mut one, 1);
    assert!(
        matches!(h.call(Request::Why{id:"2".into()}).result,Reply::Job{job,..} if job.phase==Phase::Cancelled)
    );
}
