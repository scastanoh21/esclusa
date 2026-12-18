//! Local, advisory process observations. Never persist or export command lines,
//! environments or process identities. Only the opt-in guard uses repeated observations.
use crate::{
    adapters,
    identity::{Identity, same_process},
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[cfg(any(test, target_os = "linux"))]
mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;

struct Process {
    id: Identity,
    build: Option<crate::calibration::Profile>,
    agent: Option<&'static str>,
    path: &'static str,
    herdr: &'static str,
    rss: Option<u64>,
}

fn base(value: &OsStr) -> &str {
    Path::new(value)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("")
}

fn agent_name(argv: &[OsString]) -> Option<&'static str> {
    let name = base(argv.first()?);
    let agent = match name {
        "node" | "bun" => {
            let script = Path::new(argv.get(1)?);
            if script.ends_with("claude-code/cli.js") {
                return Some("claude");
            }
            if script.ends_with("pi-coding-agent/dist/cli.js") {
                return Some("pi");
            }
            base(script.as_os_str()).trim_end_matches(".js")
        }
        other => other,
    };
    ["claude", "opencode", "codex", "pi", "agy"]
        .into_iter()
        .find(|a| *a == agent)
}

fn coverage(path: &OsStr, dir: &Path, binary: &Path) -> &'static str {
    let mut shim = false;
    for (n, entry) in std::env::split_paths(path).enumerate() {
        if n >= 128 || !entry.is_absolute() {
            return "unknown";
        }
        let file = entry.join("pnpm");
        match file.metadata() {
            Ok(m) if m.is_file() && adapters::is_executable(&m) => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return "unknown",
        };
        if entry == dir {
            if !file.is_symlink() || !adapters::same_executable(&file, binary) {
                return "broken";
            }
            shim = true;
        } else if adapters::same_executable(&file, binary) {
            return "broken";
        } else {
            return if shim { "covered" } else { "missing" };
        }
    }
    "missing"
}

fn build_profile(argv: &[OsString]) -> Option<crate::calibration::Profile> {
    argv.split_first().and_then(|(tool, args)| {
        let name = base(tool);
        if matches!(name, "node" | "nodejs")
            && let Some((script, rest)) = args.split_first()
        {
            match base(script) {
                "pnpm" | "pnpm.cjs" | "pnpm.js" => return adapters::profile("pnpm", rest),
                "tsc" => return adapters::profile("tsc", rest),
                _ => return adapters::profile("node", args),
            }
        }
        adapters::profile(name, args)
    })
}
fn process(id: Identity, argv: &[OsString], rss: Option<u64>, environ: Option<&[u8]>) -> Process {
    let agent = agent_name(argv);
    let build = build_profile(argv);
    let mut path = "unknown";
    let mut herdr = "unknown";
    if (agent.is_some() || build.is_some())
        && let Some(data) = environ
    {
        herdr = "no";
        for pair in data.split(|b| *b == 0) {
            if pair.starts_with(b"HC_TERMINAL_ID=") && pair.len() > 15 {
                herdr = "yes";
            }
            if let Some(raw) = pair.strip_prefix(b"PATH=")
                && let Some(dir) = crate::shims::managed_directory()
                && let Ok(binary) = std::env::current_exe()
            {
                path = coverage(OsStr::from_bytes(raw), &dir, &binary);
            }
        }
    }
    Process {
        id,
        agent,
        path,
        herdr,
        rss,
        build,
    }
}

// A managed shim is a parent of the gated group. Its argv resembles a real
// build while it waits for a permit and again while it supervises the job.
// Keep it as an ancestry node, never use argv[0] alone to suppress a build.
fn identify_wrapper(mut row: Process, image: &Path) -> Process {
    if row.build.is_some()
        && let Ok(binary) = std::env::current_exe()
        && adapters::same_executable(image, &binary)
    {
        row.build = None;
    }
    row
}

fn unknown() -> Vec<String> {
    vec![
        "process_scan=unknown".into(),
        "external_builds=unknown".into(),
    ]
}

/// Compare active launch identities on both sides of the scan. A launcher
/// may exit or bind while the client reads process metadata.
pub fn report(mut roots: impl FnMut() -> Option<Vec<Identity>>) -> Vec<String> {
    if std::env::var_os("PUFFKIP_NO_PROCESS_SCAN").is_some() {
        return unknown();
    }
    let Some(mut managed) = roots() else {
        return unknown();
    };
    #[cfg(target_os = "linux")]
    let scan = linux::scan(Path::new("/proc"));
    #[cfg(target_os = "macos")]
    let scan = macos::scan();
    let Ok((rows, partial)) = scan else {
        return unknown();
    };
    let Some(after) = roots() else {
        return unknown();
    };
    managed.extend(after);
    summarize(rows, &managed, partial)
}

fn summarize(rows: Vec<Process>, managed: &[Identity], partial: bool) -> Vec<String> {
    analyze(rows, managed, partial).0
}
pub(crate) struct Scan(Vec<Process>, bool);
pub(crate) fn scan() -> Option<Scan> {
    #[cfg(target_os = "linux")]
    let (rows, partial) = linux::scan(Path::new("/proc")).ok()?;
    #[cfg(target_os = "macos")]
    let (rows, partial) = macos::scan().ok()?;
    Some(Scan(rows, partial))
}
impl Scan {
    pub(crate) fn root(self, managed: &[Identity]) -> (Option<Identity>, bool) {
        let covered = self.0.iter().any(|r| r.id.pid == std::process::id());
        let (_, id) = analyze(self.0, managed, self.1);
        (id, covered)
    }
}
fn analyze(
    rows: Vec<Process>,
    managed: &[Identity],
    mut partial: bool,
) -> (Vec<String>, Option<Identity>) {
    let rows: BTreeMap<_, _> = rows.into_iter().map(|p| (p.id.pid, p)).collect();
    let mut agents = Vec::new();
    let mut builds = BTreeMap::new();
    let mut uncertain = 0usize;
    let mut lost = std::collections::BTreeSet::new();
    'row: for p in rows.values() {
        if p.agent.is_none() && p.build.is_none() {
            continue;
        }
        let mut current = p;
        let mut top = p;
        let mut owner = "unknown";
        let mut agent_pid = None;
        for depth in 0..64 {
            if managed.iter().any(|r| {
                same_process(r, &current.id)
                    || (r.group > 1
                        && r.group == current.id.group
                        && r.boot == current.id.boot
                        && current.id.started >= r.started
                        && !rows.contains_key(&r.pid))
            }) {
                continue 'row;
            }
            if current.build.is_some() {
                top = current;
            }
            if let Some(name) = current.agent
                && owner == "unknown"
            {
                owner = name;
                agent_pid = Some(current.id.pid);
            }
            if current.id.parent <= 1 {
                break;
            }
            let Some(parent) = rows.get(&current.id.parent) else {
                if !managed.is_empty() {
                    partial = true;
                    uncertain += usize::from(p.build.is_some());
                    continue 'row;
                }
                break;
            };
            if parent.id.started > current.id.started
                || parent.id.boot != current.id.boot
                || depth == 63
            {
                partial = true;
                uncertain += usize::from(p.build.is_some());
                continue 'row;
            }
            current = parent;
        }
        if let Some(agent) = p.agent {
            agents.push((p.id.pid, agent, p.path, p.herdr));
        }
        if let Some(profile) = p.build {
            if let Some(pid) = agent_pid
                && matches!(p.path, "missing" | "broken")
            {
                lost.insert(pid);
            }
            // Sum RSS only for matched processes in the same build tree.
            let (_, _, rss) = builds.entry(top.id.pid).or_insert((
                top.build.unwrap_or(profile),
                owner,
                Some(0u64),
            ));
            *rss = rss.and_then(|total| total.checked_add(p.rss?));
        }
    }
    partial |= builds.len() > 64 || agents.len() > 64;
    let count = if partial && builds.is_empty() {
        "unknown".to_owned()
    } else {
        builds.len().to_string()
    };
    let mut out = vec![
        format!(
            "process_scan={}",
            if partial { "partial" } else { "complete" }
        ),
        format!("external_builds={count}"),
        format!("uncertain_candidates={uncertain}"),
    ];
    out.extend(builds.values().take(64).map(|(profile, agent, rss)| {
        format!(
            "external={} rss_bytes={} agent={}",
            format!("{profile:?}").to_lowercase(),
            rss.map_or("unknown".to_owned(), |v| v.to_string()),
            agent
        )
    }));
    for (pid, agent, path, herdr) in agents.into_iter().take(64) {
        if lost.contains(&pid) && path == "covered" {
            out.push(format!("warning=child_path_lost agent={agent}"));
            out.push(format!(
                "agent={agent} path=broken herdr={herdr} launch_path=covered"
            ));
        } else {
            out.push(format!("agent={agent} path={path} herdr={herdr}"));
        }
    }
    let root = builds
        .keys()
        .next()
        .and_then(|pid| rows.get(pid))
        .map(|r| r.id.clone());
    if !builds.is_empty() {
        out.push("external_action=Check child PATH and start new agents with puffkip agent or puffkip herdr run. Let existing work finish.".into());
    }
    (out, root)
}

/// Only redacted counts and fixed guidance are exposed to agents.
pub fn advice(lines: &[String]) -> serde_json::Value {
    let count = lines
        .iter()
        .find_map(|s| s.strip_prefix("external_builds=")?.parse::<u64>().ok());
    let action = match count {
        Some(0) => "No external build observed",
        Some(_) => {
            "Let current work finish. Check child PATH and use puffkip agent or puffkip herdr run for new agents."
        }
        None => "Coverage unknown. Check puffkip doctor before launching heavy work.",
    };
    serde_json::json!({"external_builds":count,"action":action})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_image_distinguishes_shim_from_tool_with_same_argv() {
        // Inspect only this test process. No process enumeration or service.
        let pid = std::process::id();
        #[cfg(target_os = "macos")]
        let image = macos::executable(pid as i32).unwrap();
        #[cfg(target_os = "linux")]
        let image = std::path::PathBuf::from(format!("/proc/{pid}/exe"));
        let id = crate::identity::inspect(pid).unwrap().unwrap();
        for args in [vec!["pnpm", "exec", "tsc", "-b"], vec!["pnpm", "typecheck"]] {
            let argv = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            let row = || process(id.clone(), &argv, Some(1048576), None);
            assert!(identify_wrapper(row(), &image).build.is_none());
            assert!(
                identify_wrapper(row(), Path::new("/bin/sh"))
                    .build
                    .is_some()
            );
        }
    }

    #[test]
    fn coverage_uses_effective_order_and_verified_target() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("shims");
        std::fs::create_dir(&d).unwrap();
        let binary = std::env::current_exe().unwrap();
        std::os::unix::fs::symlink(&binary, d.join("pnpm")).unwrap();
        std::os::unix::fs::symlink("/bin/sh", t.path().join("pnpm")).unwrap();
        let check =
            |paths: [&Path; 2]| coverage(&std::env::join_paths(paths).unwrap(), &d, &binary);
        assert_eq!(check([&d, t.path()]), "covered");
        assert_eq!(check([t.path(), &d]), "missing");
        assert_eq!(check([Path::new("."), &d]), "unknown");
        std::fs::remove_file(d.join("pnpm")).unwrap();
        std::os::unix::fs::symlink("/bin/sh", d.join("pnpm")).unwrap();
        assert_eq!(check([&d, t.path()]), "broken");
    }
    #[test]
    fn managed_roots_wrapper_and_reused_parent_do_not_inflate_external_count() {
        let row = |pid, parent, started| Process {
            id: Identity {
                pid,
                parent,
                started,
                boot: "example".into(),
                group: pid,
            },
            rss: Some(50),
            agent: None,
            build: Some(crate::calibration::Profile::Tsc),
            path: "unknown",
            herdr: "unknown",
        };
        let mut wrapper = row(2, 1, 1);
        wrapper.build = None;
        let mut rows = vec![
            wrapper,
            row(3, 2, 2),
            row(4, 3, 3),
            row(5, 1, 3),
            row(6, 1, 3),
        ];
        let managed = [rows[1].id.clone(), rows[3].id.clone(), rows[4].id.clone()];
        let mut reused = row(7, 1, 8);
        reused.build = None;
        rows.extend([reused, row(8, 7, 5), row(9, 1, 1), row(10, 9, 2)]);
        let lines = summarize(rows, &managed, false);
        assert!(lines.iter().any(|s| s == "uncertain_candidates=1"));
        assert!(lines.iter().any(|s| s == "external_builds=1"));
        assert!(lines.iter().any(|s| s.contains("rss_bytes=100 ")));
    }

    #[test]
    fn old_daemon_and_incomplete_scan_are_not_zero() {
        assert_eq!(report(|| None), unknown());
        assert!(summarize(vec![], &[], true).contains(&"external_builds=unknown".to_owned()));
    }
}
