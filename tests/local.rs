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
    fn restart(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap().unwrap();
        let path = self.dir.path().to_owned();
        std::fs::remove_file(path.join("socket")).unwrap();
        self.stop.store(false, Ordering::Release);
        let flag = self.stop.clone();
        self.worker = Some(thread::spawn(move || {
            daemon::serve(&path, Fixed, 2048 << 20, &flag)
        }));
        let start = Instant::now();
        while UnixStream::connect(self.dir.path().join("socket")).is_err() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
    }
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
            attribution: None,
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
            .env("ORCA_CLI_COMMAND", "")
            .env("ESCLUSA_HOME", self.dir.path())
            .args(args)
            .output()
            .unwrap()
    }
}
#[test]
fn noninteractive_dashboard_and_recursive_heavy_shim_fail_closed() {
    let h = Host::new();
    let out = h.cli(&["dashboard"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("interactive terminal"));
    let path = h.dir.path();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_esclusa"), path.join("cargo")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_esclusa"))
        .current_dir(path)
        .env_clear()
        .env("ESCLUSA_HOME", path)
        .env("PATH", path)
        .args(["adapt", "cargo", "--", "build"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(matches!(
        h.call(Request::Status).result,
        Reply::Status { total: 0, .. }
    ));
}

#[test]
fn shell_adapters_preserve_shims_arguments_and_nested_ownership() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };
    for shell in ["bash", "zsh"] {
        let binary = format!("/bin/{shell}");
        if !Path::new(&binary).exists() {
            eprintln!("skipped {shell} shell fixture (executable unavailable)");
            continue;
        }
        let h = Host::new();
        let root = h.dir.path();
        let shims = root.join("mise shims");
        fs::create_dir(&shims).unwrap();
        symlink(env!("CARGO_BIN_EXE_esclusa"), shims.join("esclusa")).unwrap();
        for tool in ["cargo", "rustc", "docker"] {
            let file = shims.join(tool);
            fs::write(
                &file,
                r#"#!/bin/sh
test "$MISE_FIXTURE" = active || exit 91
test -f ./wrappers || exit 92
case "$1" in
  build) esclusa adapt rustc -- nested.rs || exit 93 ;;
  metadata) printf 'fixture-error' >&2; exit 27 ;;
esac
printf '<%s>' "$@"
"#,
            )
            .unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let script = h.cli(&["adapters", shell]);
        assert!(script.status.success());
        fs::write(root.join("wrappers"), script.stdout).unwrap();
        let run = |script: &str| {
            let now = Instant::now();
            let result = Command::new(&binary)
                .arg("-f")
                .arg("-c")
                .arg(script)
                .current_dir(root)
                .env_clear()
                .env("PATH", &shims)
                .env("HOME", root)
                .env("ESCLUSA_HOME", root)
                .env("MISE_FIXTURE", "active")
                .output()
                .unwrap();
            (result, now.elapsed())
        };
        assert!(run("cargo --version").0.status.success());
        assert!(run(". ./wrappers && cargo --version").0.status.success());
        let (direct, baseline) = run("cargo --version");
        let (wrapped, bypass) = run(". ./wrappers && cargo --version");
        assert_eq!(direct.stdout, b"<--version>");
        assert_eq!(wrapped.stdout, direct.stdout);
        assert!(wrapped.status.success(), "{wrapped:?}");
        let (error, _) = run(". ./wrappers && cargo metadata");
        assert_eq!(error.status.code(), Some(27));
        assert_eq!(error.stderr, b"fixture-error");
        let (alias, _) = run("alias docker='printf untouched'; . ./wrappers && alias docker");
        assert!(
            String::from_utf8_lossy(&alias.stdout).contains("untouched"),
            "{alias:?}"
        );
        let (nested, scheduled) =
            run(r#". ./wrappers && cargo build "two words" "" '*' -- --json"#);
        assert!(nested.status.success(), "{nested:?}");
        assert_eq!(
            nested.stdout,
            b"<nested.rs><build><two words><><*><--><--json>"
        );
        let (docker, _) = run(". ./wrappers && docker -D build .");
        assert!(docker.status.success(), "{docker:?}");
        let (clean, _) = run(
            "rustc() { printf kept; }; . ./wrappers && esclusa_adapters_cleanup && rustc && cargo test",
        );
        assert_eq!(clean.stdout, b"kept<test>", "{clean:?}");
        assert!(matches!(
            h.call(Request::Status).result,
            Reply::Status { total: 2, .. }
        ));
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["nested"].as_object().unwrap().len(), 1);
        assert_eq!(state["launches"]["2"]["external"], true);
        eprintln!(
            "{shell} direct={baseline:?} adapter={bypass:?} scheduled_with_nested={scheduled:?}"
        );
    }
}

#[test]
fn estimates_survive_restart_and_never_change_fixed_admission() {
    let mut h = Host::new();
    std::os::unix::fs::symlink("/bin/sh", h.dir.path().join("cargo")).unwrap();
    let estimate = |h: &Host, mode: &str| {
        let out = h.cli(&["estimate", "cargo", "--mode", mode, "--json"]);
        assert!(out.status.success(), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["result"]["Read"].clone()
    };
    for code in ["0", "0", "0", "9"] {
        let out = h.cli(&[
            "run",
            "--mode",
            "cold",
            "--",
            "./cargo",
            "-c",
            &format!("/bin/sleep 0.02; exit {code}"),
        ]);
        assert_eq!(out.status.code(), Some(code.parse().unwrap()), "{out:?}");
    }
    h.restart();
    let report = estimate(&h, "cold");
    assert_eq!(report["adaptive"], false);
    assert_eq!(report["estimate"]["samples"], 3);
    assert!(report["estimate"]["predicted_bytes"].as_u64().unwrap() > 0);
    assert_eq!(report["estimate"]["fixed_bytes"], 5120_u64 << 20);
    assert_eq!(estimate(&h, "incremental")["estimate"]["samples"], 0);
    assert_eq!(estimate(&Host::new(), "cold")["estimate"]["samples"], 0);
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.dir.path().join("state.json")).unwrap()).unwrap();
    assert!(
        state["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job["bytes"] == 5120_u64 << 20)
    );
}

#[test]
fn mcp_stdio_pins_host_and_paginates_without_disclosing_request_ids() {
    use serde_json::{Value, json};
    use std::{io::Write, process::Stdio};
    let h = Host::new();
    let host = h.call(Request::Status).host;
    let mut socket = h.send(Request::Submit {
        attribution: Some(esclusa::integration::Attribution {
            source: esclusa::integration::Source::HerdrCore,
            terminal: Some("a".repeat(32)),
            workspace: None,
            parent: None,
            degraded: false,
        }),
        id: "privateFixture".into(),
        bytes: 1 << 20,
    });
    assert!(matches!(reply(&mut socket), Reply::Queued(_)));
    drop(socket);
    let start = Instant::now();
    while !matches!(h.call(Request::Why{id:"privateFixture".into()}).result,Reply::Job{job,..} if job.phase==Phase::Cancelled)
    {
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    let before = std::fs::read(h.dir.path().join("state.json")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_esclusa"))
        .args(["mcp", "--host", &host])
        .env_clear()
        .env("ESCLUSA_HOME", h.dir.path())
        .current_dir(h.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for (id, (name, args)) in [
        ("events", json!({"host":host,"limit":1})),
        ("events", json!({"host":host,"after":1})),
        ("events", json!({"host":host,"after":2})),
        ("why", json!({"host":host,"ticket":1})),
        ("status", json!({"host":"wrong"})),
        ("cancel", json!({"host":host,"ticket":1})),
        ("plan", json!({"host":host,"profile":"cargo"})),
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let raw = String::from_utf8(output.stdout).unwrap();
    assert!(!raw.contains("privateFixture") && !raw.contains(&"a".repeat(32)));
    let replies: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let value = |i: usize| {
        serde_json::from_str::<Value>(replies[i]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    assert_eq!(value(0)["next"], 1);
    assert_eq!(value(1)["events"][0]["seq"], 2);
    assert_eq!(value(2)["events"], json!([]));
    assert_eq!(value(3)["job"]["source"], "HerdrCore");
    for i in [4, 5] {
        assert!(replies[i]["error"].is_object());
    }
    assert_eq!(value(6)["decision"]["outcome"], "Grant");
    assert_eq!(
        before,
        std::fs::read(h.dir.path().join("state.json")).unwrap()
    );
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
fn wrapper_forwards_term_to_its_own_synthetic_child() {
    let h = Host::new();
    let mut wrapper = Command::new(env!("CARGO_BIN_EXE_esclusa"))
        .current_dir(h.dir.path())
        .env_clear()
        .env("ESCLUSA_HOME", h.dir.path())
        .args([
            "run",
            "--mib",
            "1",
            "--",
            "/bin/sh",
            "-c",
            "trap 'exit 42' TERM; : > ready; exec /bin/sleep 4",
        ])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !h.dir.path().join("ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: this test owns the unreaped wrapper; no other PID is targeted.
    assert_eq!(unsafe { libc::kill(wrapper.id() as i32, libc::SIGTERM) }, 0);
    let code = wrapper.wait().unwrap().code();
    assert!(matches!(code, Some(143 | 42)), "{code:?}");
}

#[test]
fn restart_never_reissues_grant_and_recovery_requires_matching_ticket() {
    let mut h = Host::new();
    let mut first = h.submit(1);
    grant(&mut first, 1);
    let host = h.call(Request::Status).host;
    h.restart();
    let old = h.call(Request::Submit {
        attribution: None,
        id: "1".into(),
        bytes: 1 << 20,
    });
    assert_eq!(host, old.host);
    assert!(matches!(old.result,Reply::Job{job,..} if job.phase==Phase::Uncertain));
    assert!(
        matches!(h.call(Request::Plan{bytes:1}).result,Reply::Plan(d) if d.outcome==esclusa::policy::Outcome::Wait)
    );
    for (ticket, verified_stopped) in [(2, true), (1, false)] {
        assert!(matches!(
            h.call(Request::Recover {
                id: "1".into(),
                ticket,
                verified_stopped
            })
            .result,
            Reply::Error(_)
        ));
    }
    let out = h.cli(&["recover", "1", "--ticket", "1", "--verified-stopped"]);
    assert!(out.status.success(), "{out:?}");
    let mut second = h.submit(2);
    grant(&mut second, 2);
    finish(&mut second, 2);
    let snapshot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(snapshot["recovered"], serde_json::json!([1]));
}

#[test]
fn nested_membership_reuses_parent_and_rejects_upgrades() {
    let h = Host::new();
    for (id, mib, success) in [("outer", "1", true), ("other", "3", false)] {
        let out = h.cli(&[
            "run",
            "--id",
            id,
            "--mib",
            "2",
            "--",
            env!("CARGO_BIN_EXE_esclusa"),
            "run",
            "--mib",
            mib,
            "--",
            "/bin/echo",
            "nested",
        ]);
        assert_eq!(out.status.success(), success, "{out:?}");
        if success {
            assert_eq!(out.stdout, b"nested\n");
        }
    }
    assert!(matches!(
        h.call(Request::Status).result,
        Reply::Status { total: 2, .. }
    ));
}

#[test]
fn descendants_hold_reservation_and_completed_id_does_not_repeat() {
    let h = Host::new();
    let args = [
        "run",
        "--id",
        "tree",
        "--mib",
        "2",
        "--",
        "/bin/sh",
        "-c",
        "(sleep 0.3; printf done >> evidence) </dev/null >/dev/null 2>&1 & exit 17",
    ];
    for _ in 0..2 {
        let out = h.cli(&args);
        assert_eq!(out.status.code(), Some(17), "{out:?}");
        assert_eq!(
            std::fs::read(h.dir.path().join("evidence")).unwrap(),
            b"done"
        );
    }
}

#[test]
fn external_disconnect_retains_live_group_until_verified_recovery() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let h = Host::new();
    let mut s = h.submit(1);
    grant(&mut s, 1);
    let mut child = Command::new("/bin/cat")
        .process_group(0)
        .current_dir(h.dir.path())
        .env_clear()
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    ipc::send(
        &mut s,
        &Request::Bind {
            id: "1".into(),
            ticket: 1,
            pid: child.id(),
            external: true,
            scoped: false,
        },
    )
    .unwrap();
    assert!(matches!(reply(&mut s), Reply::Ok));
    drop(s);
    let start = Instant::now();
    while !matches!(h.call(Request::Why{id:"1".into()}).result,Reply::Job{job,..} if job.phase==Phase::Uncertain)
    {
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    let recover = || {
        h.call(Request::Recover {
            id: "1".into(),
            ticket: 1,
            verified_stopped: true,
        })
        .result
    };
    assert!(matches!(recover(), Reply::Error(_)));
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert!(
        matches!(h.call(Request::Plan{bytes:1}).result,Reply::Plan(d) if d.outcome==esclusa::policy::Outcome::Wait)
    );
    assert!(matches!(recover(), Reply::Ok));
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
