//! Pure classification of JavaScript toolchain commands into calibration profiles.
//!
//! Matching inspects raw `OsStr` bytes only: no filesystem reads, no lossy
//! conversion and no argv rewriting. Wrapper commands delegate with a bounded
//! recursion depth.

use crate::calibration::Profile;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

const MAX_DEPTH: u8 = 4;

const VITE_VALUE_OPTIONS: &[&str] = &[
    "--config",
    "-c",
    "--mode",
    "-m",
    "--logLevel",
    "-l",
    "--filter",
    "-f",
    "--base",
    "--root",
    "--outDir",
    "-d",
    "--assetsDir",
    "--host",
    "--port",
    "--open",
    "-o",
    "--configLoader",
    "--envDir",
    "--publicDir",
    "--cacheDir",
];

const VITEST_VALUE_OPTIONS: &[&str] = &[
    "--config",
    "-c",
    "--root",
    "-r",
    "--dir",
    "--mode",
    "--project",
    "--reporter",
    "--outputFile",
    "--pool",
    "--environment",
    "--bail",
    "--testNamePattern",
    "-t",
    "--include",
    "--exclude",
    "--shard",
    "--maxWorkers",
    "--minWorkers",
    "--maxConcurrency",
    "--sequence.seed",
    "--seed",
    "--workspace",
    "--filter",
    "-f",
    "--configLoader",
];

const PNPM_VALUE_OPTIONS: &[&str] = &[
    "--filter",
    "--filter-prod",
    "-F",
    "-C",
    "--dir",
    "--workspace-concurrency",
    "--reporter",
    "--loglevel",
    "--registry",
    "--store-dir",
    "--virtual-store-dir",
    "--state-dir",
    "--modules-dir",
    "--config",
    "--config-dir",
    "--sort",
    "--use-node-version",
    "--npmrc-file",
    "--resolution-mode",
    "--test-pattern",
    "--changed-files-ignore-pattern",
    "--package-import-method",
    "--child-concurrency",
];

const NODE_VALUE_OPTIONS: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "--conditions",
    "-C",
    "--env-file",
    "--env-file-if-exists",
    "--input-type",
    "--max-old-space-size",
    "--max-semi-space-size",
    "--stack-size",
    "--title",
    "--disable-warning",
    "--cpu-prof-dir",
    "--heap-prof-dir",
    "--diagnostic-dir",
    "--redirect-warnings",
    "--trace-event-file-pattern",
    "--trace-event-categories",
    "--icu-data-dir",
    "--openssl-config",
    "--tls-cipher-list",
    "--report-dir",
    "--report-directory",
    "--dns-result-order",
    "--network-family-autoselection-attempt-timeout",
    "--max-http-header-size",
    "--experimental-default-type",
    "--heapsnapshot-signal",
    "--secure-heap",
    "--secure-heap-min",
    "--allow-fs-read",
    "--allow-fs-write",
    "--cpu-prof-name",
    "--heap-prof-name",
    "--cpu-prof-interval",
    "--heap-prof-interval",
    "--experimental-policy",
    "--policy-integrity",
];

pub(crate) fn classify(tool: &str, args: &[OsString]) -> Option<Profile> {
    classify_at(tool, args, 0)
}

pub(crate) fn pnpm_script(args: &[OsString]) -> Option<&'static str> {
    resolve_at("pnpm", args, 0).and_then(|resolved| resolved.script)
}

struct Resolved {
    profile: Profile,
    script: Option<&'static str>,
}

impl Resolved {
    fn plain(profile: Profile) -> Self {
        Self {
            profile,
            script: None,
        }
    }

    fn scripted(profile: Profile, script: &'static str) -> Self {
        Self {
            profile,
            script: Some(script),
        }
    }
}

fn classify_at(tool: &str, args: &[OsString], depth: u8) -> Option<Profile> {
    resolve_at(tool, args, depth).map(|resolved| resolved.profile)
}

fn resolve_at(tool: &str, args: &[OsString], depth: u8) -> Option<Resolved> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let name = Path::new(tool).file_name()?.to_str()?;
    match name {
        "tsc" => classify_tsc(args).map(Resolved::plain),
        "vite" => classify_vite(args).map(Resolved::plain),
        "vitest" => classify_vitest(args).map(Resolved::plain),
        "pnpm" => resolve_pnpm(args, depth),
        "node" => classify_node(args).map(Resolved::plain),
        _ => None,
    }
}

fn classify_tsc(args: &[OsString]) -> Option<Profile> {
    for arg in args {
        if arg_is(arg, "--") {
            break;
        }
        if is_informational_flag(arg)
            || is_watch_flag(arg)
            || arg_is(arg, "--init")
            || arg_is(arg, "--listFilesOnly")
            || long_flag(arg, "--clean")
            || arg_is(arg, "--all")
        {
            return None;
        }
    }
    Some(Profile::Tsc)
}

fn classify_vite(args: &[OsString]) -> Option<Profile> {
    if has_forbidden_before_separator(args) {
        return None;
    }
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg_is(arg, "--") {
            return None;
        }
        match value_option_step(args, index, VITE_VALUE_OPTIONS, true) {
            Err(()) => return None,
            Ok(Some(step)) => {
                index += step;
                continue;
            }
            Ok(None) => {}
        }
        if arg_starts_with(arg, "-") {
            index += 1;
            continue;
        }
        return arg_is(arg, "build").then_some(Profile::Vite);
    }
    None
}

fn classify_vitest(args: &[OsString]) -> Option<Profile> {
    if has_forbidden_before_separator(args) {
        return None;
    }
    let mut index = 0;
    let mut run_flag = false;
    let mut command = None;
    while index < args.len() {
        let arg = &args[index];
        if arg_is(arg, "--") {
            break;
        }
        if arg_is(arg, "--run") {
            run_flag = true;
            index += 1;
            continue;
        }
        match value_option_step(args, index, VITEST_VALUE_OPTIONS, true) {
            Err(()) => return None,
            Ok(Some(step)) => {
                index += step;
                continue;
            }
            Ok(None) => {}
        }
        if arg_starts_with(arg, "-") {
            index += 1;
            continue;
        }
        if command.is_none() {
            command = Some(arg);
        }
        index += 1;
    }
    if let Some(command) = command {
        if arg_is(command, "run") {
            return Some(Profile::Vitest);
        }
        if is_vitest_other_command(command) {
            return None;
        }
    }
    run_flag.then_some(Profile::Vitest)
}

fn is_vitest_other_command(arg: &OsString) -> bool {
    ["watch", "dev", "bench", "list", "related", "init", "ui"]
        .iter()
        .any(|command| arg_is(arg, command))
}

fn resolve_pnpm(args: &[OsString], depth: u8) -> Option<Resolved> {
    for arg in args {
        if is_informational_flag(arg) || long_flag(arg, "--watch") {
            return None;
        }
    }
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg_is(arg, "--") {
            return None;
        }
        match value_option_step(args, index, PNPM_VALUE_OPTIONS, true) {
            Err(()) => return None,
            Ok(Some(step)) => {
                index += step;
                continue;
            }
            Ok(None) => {}
        }
        if arg_starts_with(arg, "-") {
            index += 1;
            continue;
        }
        // -w is pnpm's workspace switch only before the script name.
        if let Some(resolved) = pnpm_script_classification(arg.as_os_str()) {
            if !script_tail_ok(&args[index + 1..]) {
                return None;
            }
            return Some(resolved);
        }
        if arg_is(arg, "run") {
            let (script, tail) = pnpm_run_script(args, index + 1)?;
            if !script_tail_ok(tail) {
                return None;
            }
            return pnpm_script_classification(script);
        }
        if arg_is(arg, "exec") {
            return pnpm_exec(args, index + 1, depth);
        }
        return None;
    }
    None
}

fn pnpm_script_classification(script: &OsStr) -> Option<Resolved> {
    if os_is(script, "typecheck") {
        return Some(Resolved::plain(Profile::Tsc));
    }
    if os_is(script, "build") {
        return Some(Resolved::plain(Profile::Build));
    }
    if os_is(script, "lint") {
        return Some(Resolved::scripted(Profile::Build, "lint"));
    }
    if os_is(script, "test") {
        return Some(Resolved::scripted(Profile::Vitest, "test"));
    }
    None
}

fn pnpm_run_script(args: &[OsString], start: usize) -> Option<(&OsStr, &[OsString])> {
    let mut index = start;
    while index < args.len() {
        let arg = &args[index];
        if arg_is(arg, "--") {
            index += 1;
            continue;
        }
        match value_option_step(args, index, PNPM_VALUE_OPTIONS, true) {
            Err(()) => return None,
            Ok(Some(step)) => {
                index += step;
                continue;
            }
            Ok(None) => {}
        }
        if arg_starts_with(arg, "-") {
            index += 1;
            continue;
        }
        return Some((arg.as_os_str(), &args[index + 1..]));
    }
    None
}

fn pnpm_exec(args: &[OsString], start: usize, depth: u8) -> Option<Resolved> {
    let mut index = start;
    while index < args.len() && arg_is(&args[index], "--") {
        index += 1;
    }
    let tool = args.get(index)?.to_str()?;
    resolve_at(tool, &args[index + 1..], depth + 1)
}

fn classify_node(args: &[OsString]) -> Option<Profile> {
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg_is(arg, "--") {
            index += 1;
            break;
        }
        if !arg_starts_with(arg, "-") || arg_is(arg, "-") {
            break;
        }
        if is_informational_flag(arg)
            || is_watch_flag(arg)
            || arg_starts_with(arg, "--watch-")
            || arg_starts_with(arg, "--test")
            || long_flag(arg, "--check")
            || arg_is(arg, "-c")
            || arg_is(arg, "--interactive")
            || arg_is(arg, "-i")
            || arg_is(arg, "--run")
            || arg_is(arg, "--v8-options")
            || is_eval_flag(arg)
        {
            return None;
        }
        match value_option_step(args, index, NODE_VALUE_OPTIONS, true) {
            Err(()) => return None,
            Ok(Some(step)) => {
                index += step;
                continue;
            }
            Ok(None) => {}
        }
        index += 1;
    }
    let entry = args.get(index)?.as_os_str();
    let rest = &args[index + 1..];
    match node_entry(entry)? {
        NodeEntry::Tsc => classify_tsc(rest),
        NodeEntry::Vite => classify_vite(rest),
        NodeEntry::Vitest => classify_vitest(rest),
        NodeEntry::Build => script_tail_ok(rest).then_some(Profile::Build),
        NodeEntry::Typecheck => script_tail_ok(rest).then_some(Profile::Tsc),
    }
}

enum NodeEntry {
    Tsc,
    Vite,
    Vitest,
    Build,
    Typecheck,
}

fn node_entry(entry: &OsStr) -> Option<NodeEntry> {
    let parts: Vec<&[u8]> = Path::new(entry)
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.as_bytes()),
            _ => None,
        })
        .collect();
    if ends_with(&parts, &[".bin", "tsc"])
        || ends_with(&parts, &["typescript", "bin", "tsc"])
        || ends_with(&parts, &["typescript", "lib", "tsc.js"])
    {
        return Some(NodeEntry::Tsc);
    }
    if ends_with(&parts, &[".bin", "vite"]) || ends_with(&parts, &["vite", "bin", "vite.js"]) {
        return Some(NodeEntry::Vite);
    }
    if ends_with(&parts, &[".bin", "vitest"]) || ends_with(&parts, &["vitest", "vitest.mjs"]) {
        return Some(NodeEntry::Vitest);
    }
    if ends_with(&parts, &["scripts", "build.js"])
        || ends_with(&parts, &["scripts", "build.mjs"])
        || ends_with(&parts, &["scripts", "build.cjs"])
    {
        return Some(NodeEntry::Build);
    }
    if parts.len() >= 2
        && parts[parts.len() - 2] == b"scripts"
        && is_typecheck_filename(parts[parts.len() - 1])
    {
        return Some(NodeEntry::Typecheck);
    }
    None
}

fn ends_with(parts: &[&[u8]], suffix: &[&str]) -> bool {
    parts.len() >= suffix.len()
        && parts[parts.len() - suffix.len()..]
            .iter()
            .zip(suffix)
            .all(|(part, expected)| *part == expected.as_bytes())
}

fn is_typecheck_filename(name: &[u8]) -> bool {
    match name.strip_prefix(b"typecheck.") {
        Some(extension) => ["js", "mjs", "cjs", "ts", "mts", "cts"]
            .iter()
            .any(|candidate| extension == candidate.as_bytes()),
        None => false,
    }
}

fn script_tail_ok(args: &[OsString]) -> bool {
    !args
        .iter()
        .any(|arg| is_informational_flag(arg) || is_watch_flag(arg))
}

fn has_forbidden_before_separator(args: &[OsString]) -> bool {
    for arg in args {
        if arg_is(arg, "--") {
            break;
        }
        if is_informational_flag(arg) || is_watch_flag(arg) {
            return true;
        }
    }
    false
}

fn is_eval_flag(arg: &OsString) -> bool {
    if arg_is(arg, "-e")
        || long_flag(arg, "--eval")
        || arg_is(arg, "-p")
        || long_flag(arg, "--print")
    {
        return true;
    }
    let bytes = arg_bytes(arg);
    (bytes.starts_with(b"-e") || bytes.starts_with(b"-p")) && !bytes.starts_with(b"--")
}

fn is_informational_flag(arg: &OsString) -> bool {
    arg_is(arg, "-h")
        || arg_is(arg, "-v")
        || arg_is(arg, "-V")
        || long_flag(arg, "--help")
        || long_flag(arg, "--version")
        || long_flag(arg, "--showConfig")
        || long_flag(arg, "--dry")
        || long_flag(arg, "--dry-run")
        || long_flag(arg, "--dryRun")
}

fn is_watch_flag(arg: &OsString) -> bool {
    arg_is(arg, "-w") || long_flag(arg, "--watch")
}

fn value_option_step(
    args: &[OsString],
    index: usize,
    options: &[&str],
    short_attached: bool,
) -> Result<Option<usize>, ()> {
    let bytes = arg_bytes(&args[index]);
    for option in options {
        let name = option.as_bytes();
        let attached = (option.starts_with("--")
            && bytes.len() > name.len()
            && bytes.starts_with(name)
            && bytes[name.len()] == b'=')
            || (short_attached
                && !option.starts_with("--")
                && bytes.len() > name.len()
                && bytes.starts_with(name));
        if attached {
            return Ok(Some(1));
        }
        if bytes == name {
            if index + 1 >= args.len() {
                return Err(());
            }
            return Ok(Some(2));
        }
    }
    Ok(None)
}

fn arg_bytes(arg: &OsString) -> &[u8] {
    arg.as_os_str().as_bytes()
}

fn os_is(arg: &OsStr, expected: &str) -> bool {
    arg.as_bytes() == expected.as_bytes()
}

fn arg_is(arg: &OsString, expected: &str) -> bool {
    os_is(arg.as_os_str(), expected)
}

fn arg_starts_with(arg: &OsString, prefix: &str) -> bool {
    arg_bytes(arg).starts_with(prefix.as_bytes())
}

fn long_flag(arg: &OsString, flag: &str) -> bool {
    let bytes = arg_bytes(arg);
    let name = flag.as_bytes();
    bytes == name
        || (bytes.len() > name.len() && bytes.starts_with(name) && bytes[name.len()] == b'=')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(|item| OsString::from(*item)).collect()
    }

    fn check(tool: &str, items: &[&str]) -> Option<Profile> {
        classify(tool, &args(items))
    }

    #[test]
    fn classifies_direct_tsc_compilation_and_exclusions() {
        assert_eq!(check("tsc", &[]), Some(Profile::Tsc));
        assert_eq!(check("tsc", &["-p", "tsconfig.json"]), Some(Profile::Tsc));
        assert_eq!(check("tsc", &["-b"]), Some(Profile::Tsc));
        assert_eq!(check("tsc", &["-b", "project"]), Some(Profile::Tsc));
        assert_eq!(
            check("tsc", &["--build", "tsconfig.json"]),
            Some(Profile::Tsc)
        );
        assert_eq!(check("tsc", &["--noEmit"]), Some(Profile::Tsc));
        assert_eq!(
            check("tsc", &["--project=tsconfig.app.json"]),
            Some(Profile::Tsc)
        );
        assert_eq!(check("tsc", &["src/index.ts"]), Some(Profile::Tsc));
        for items in [
            &["--help"][..],
            &["-h"],
            &["--version"],
            &["-v"],
            &["--showConfig"],
            &["-b", "--dry"],
            &["--watch"],
            &["-w", "-p", "tsconfig.json"],
            &["--init"],
            &["--build", "--clean"],
            &["--listFilesOnly"],
            &["--all"],
        ] {
            assert_eq!(check("tsc", items), None, "tsc {items:?}");
        }
    }

    #[test]
    fn classifies_vite_build_and_rejects_servers_and_lightweight_commands() {
        assert_eq!(check("vite", &["build"]), Some(Profile::Vite));
        assert_eq!(
            check("vite", &["build", "--mode", "production"]),
            Some(Profile::Vite)
        );
        assert_eq!(
            check("vite", &["--config", "vite.config.ts", "build"]),
            Some(Profile::Vite)
        );
        assert_eq!(
            check("vite", &["--mode=production", "build"]),
            Some(Profile::Vite)
        );
        for items in [
            &[][..],
            &["dev"],
            &["serve"],
            &["preview"],
            &["optimize"],
            &["build", "--watch"],
            &["build", "-w"],
            &["build", "--help"],
            &["build", "--version"],
            &["build", "--dry"],
            &["--help", "build"],
            &["--version"],
        ] {
            assert_eq!(check("vite", items), None, "vite {items:?}");
        }
    }

    #[test]
    fn classifies_vitest_run_and_rejects_watch_and_other_commands() {
        assert_eq!(check("vitest", &["run"]), Some(Profile::Vitest));
        assert_eq!(
            check("vitest", &["run", "test/a.test.ts"]),
            Some(Profile::Vitest)
        );
        assert_eq!(check("vitest", &["--run"]), Some(Profile::Vitest));
        assert_eq!(
            check("vitest", &["--run", "--reporter", "json"]),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("vitest", &["--config", "vitest.config.ts", "run"]),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("vitest", &["--run", "--project", "web"]),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("vitest", &["--run", "test/a.test.ts"]),
            Some(Profile::Vitest)
        );
        for items in [
            &[][..],
            &["watch"],
            &["dev"],
            &["bench"],
            &["list"],
            &["run", "--watch"],
            &["--run", "-w"],
            &["--run", "--help"],
            &["--run", "--version"],
            &["--run", "--dry"],
            &["--run", "--showConfig"],
        ] {
            assert_eq!(check("vitest", items), None, "vitest {items:?}");
        }
    }

    #[test]
    fn classifies_pnpm_scripts_global_options_and_exec() {
        assert_eq!(check("pnpm", &["typecheck"]), Some(Profile::Tsc));
        assert_eq!(check("pnpm", &["run", "typecheck"]), Some(Profile::Tsc));
        assert_eq!(check("pnpm", &["build"]), Some(Profile::Build));
        assert_eq!(check("pnpm", &["run", "build"]), Some(Profile::Build));
        for name in ["lint", "test"] {
            assert_eq!(
                check("pnpm", &["--filter", name, "build"]),
                Some(Profile::Build)
            );
        }
        assert_eq!(check("pnpm", &["lint"]), Some(Profile::Build));
        assert_eq!(check("pnpm", &["run", "lint"]), Some(Profile::Build));
        assert_eq!(check("pnpm", &["test"]), Some(Profile::Vitest));
        assert_eq!(check("pnpm", &["run", "test"]), Some(Profile::Vitest));
        assert_eq!(
            check("pnpm", &["--filter", "web", "typecheck"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("pnpm", &["--filter=web", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("pnpm", &["-C", "packages/web", "typecheck"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("pnpm", &["-Cpackages/web", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("pnpm", &["--dir", "packages/web", "run", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("pnpm", &["--dir=packages/web", "run", "typecheck"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("pnpm", &["-F", "app", "exec", "tsc", "-b"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("pnpm", &["run", "--filter", "app", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(check("pnpm", &["exec", "tsc", "-b"]), Some(Profile::Tsc));
        assert_eq!(check("pnpm", &["exec", "tsc", "--version"]), None);
        assert_eq!(
            check("pnpm", &["exec", "vite", "build"]),
            Some(Profile::Vite)
        );
        assert_eq!(
            check("pnpm", &["exec", "vitest", "--run"]),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("pnpm", &["exec", "node", "scripts/build.js"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("pnpm", &["exec", "--", "tsc", "-p", "tsconfig.json"]),
            Some(Profile::Tsc)
        );
        for items in [
            &[][..],
            &["install"],
            &["dev"],
            &["serve"],
            &["--filter"],
            &["--filter", "web"],
            &["--filter", "web", "install"],
            &["exec"],
            &["exec", "unknown"],
            &["exec", "vitest", "-w"],
            &["exec", "tsc", "-w"],
            &["exec", "eslint", "."],
            &["--watch", "build"],
            &["build", "--watch"],
            &["run", "build", "--watch"],
            &["run", "build", "--", "-w"],
            &["typecheck", "-w"],
            &["typecheck", "--help"],
            &["build", "--dry-run"],
            &["lint", "--watch"],
            &["lint", "-w"],
            &["lint", "--help"],
            &["run", "lint", "--version"],
            &["test", "--watch"],
            &["test", "-w"],
            &["test", "--dry-run"],
            &["test", "--", "-w"],
            &["run", "test", "--watch"],
            &["run", "test", "--", "-w"],
            &["run", "test", "--help"],
            &["--watch", "lint"],
            &["--watch", "test"],
            &["--help", "test"],
        ] {
            assert_eq!(check("pnpm", items), None, "pnpm {items:?}");
        }
    }

    #[test]
    fn exposes_classified_pnpm_lint_and_test_scripts_without_false_positives() {
        let script = |items: &[&str]| pnpm_script(&args(items));
        for (items, expected) in [
            (&["lint"][..], Some("lint")),
            (&["run", "lint"], Some("lint")),
            (&["test"], Some("test")),
            (&["run", "test"], Some("test")),
            (&["--filter", "web", "lint"], Some("lint")),
            (&["--filter=web", "run", "test"], Some("test")),
            (&["-C", "packages/web", "test"], Some("test")),
            (&["-Cpackages/web", "run", "lint"], Some("lint")),
            (&["--dir", "packages/web", "run", "lint"], Some("lint")),
            (&["run", "--filter", "app", "lint"], Some("lint")),
            (&["-w", "test"], Some("test")),
            (&["--workspace-root", "run", "lint"], Some("lint")),
            (&["lint", "--fix"], Some("lint")),
            (&["test", "--run"], Some("test")),
            (&["exec", "pnpm", "lint"], Some("lint")),
            (&["exec", "--", "pnpm", "run", "test"], Some("test")),
        ] {
            assert_eq!(script(items), expected, "pnpm_script {items:?}");
        }

        for items in [
            &[][..],
            &["build"],
            &["run", "build"],
            &["typecheck"],
            &["run", "typecheck"],
            &["dev"],
            &["serve"],
            &["install"],
            &["unknown"],
            &["lint:fix"],
            &["test:watch"],
            &["--filter"],
            &["--filter", "lint"],
            &["--filter", "test"],
            &["--filter", "lint", "build"],
            &["--dir", "test", "run", "typecheck"],
            &["-C", "lint", "build"],
            &["--config", "test", "build"],
            &["--registry", "lint"],
            &["lint", "--watch"],
            &["lint", "-w"],
            &["run", "lint", "--watch"],
            &["run", "lint", "-w"],
            &["lint", "--help"],
            &["lint", "--version"],
            &["lint", "--dry-run"],
            &["test", "--watch"],
            &["test", "-w"],
            &["run", "test", "--watch"],
            &["run", "test", "-w"],
            &["test", "--", "-w"],
            &["run", "test", "--", "-w"],
            &["test", "--help"],
            &["test", "--showConfig"],
            &["--watch", "lint"],
            &["--watch", "test"],
            &["--help", "lint"],
            &["exec", "tsc", "-b"],
            &["exec", "vite", "build"],
            &["exec", "vitest", "--run"],
            &["exec", "eslint", "lint"],
            &["exec", "pnpm", "lint", "--watch"],
            &["exec", "pnpm", "test", "--help"],
        ] {
            assert_eq!(script(items), None, "pnpm_script {items:?}");
        }
    }

    #[test]
    fn distinguishes_pnpm_workspace_root_and_bounds_exec_recursion() {
        assert_eq!(check("pnpm", &["-w", "build"]), Some(Profile::Build));
        assert_eq!(check("pnpm", &["-w", "typecheck"]), Some(Profile::Tsc));
        assert_eq!(
            check("pnpm", &["--workspace-root", "run", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("pnpm", &["-w", "exec", "vitest", "run"]),
            Some(Profile::Vitest)
        );
        assert_eq!(check("pnpm", &["-w"]), None);
        assert_eq!(
            check("pnpm", &["exec", "pnpm", "exec", "tsc", "-b"]),
            Some(Profile::Tsc)
        );
        let mut argv = args(&["exec", "tsc", "-b"]);
        for _ in 0..MAX_DEPTH {
            let mut next = vec![OsString::from("exec"), OsString::from("pnpm")];
            next.extend(argv);
            argv = next;
        }
        assert_eq!(classify("pnpm", &argv), None);
    }

    #[test]
    fn classifies_node_known_entries_and_runtime_flags() {
        assert_eq!(
            check("node", &["node_modules/typescript/bin/tsc", "-b"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("node", &["typescript/lib/tsc.js", "-p", "tsconfig.json"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("node", &["./node_modules/.bin/tsc", "--noEmit"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("node", &["node_modules/vite/bin/vite.js", "build"]),
            Some(Profile::Vite)
        );
        assert_eq!(
            check(
                "node",
                &["node_modules/.bin/vite", "build", "--mode", "production"]
            ),
            Some(Profile::Vite)
        );
        assert_eq!(
            check("node", &["node_modules/vitest/vitest.mjs", "run"]),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("node", &["./node_modules/.bin/vitest", "--run"]),
            Some(Profile::Vitest)
        );
        assert_eq!(check("node", &["scripts/build.js"]), Some(Profile::Build));
        assert_eq!(check("node", &["scripts/build.mjs"]), Some(Profile::Build));
        assert_eq!(check("node", &["scripts/build.cjs"]), Some(Profile::Build));
        assert_eq!(
            check("node", &["packages/app/scripts/build.js"]),
            Some(Profile::Build)
        );
        assert_eq!(check("node", &["scripts/typecheck.js"]), Some(Profile::Tsc));
        assert_eq!(
            check("node", &["scripts/typecheck.mjs", "--noEmit"]),
            Some(Profile::Tsc)
        );
        assert_eq!(check("node", &["scripts/typecheck.ts"]), Some(Profile::Tsc));
        assert_eq!(
            check(
                "node",
                &[
                    "--max-old-space-size=4096",
                    "node_modules/typescript/bin/tsc",
                    "-b"
                ]
            ),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check(
                "node",
                &[
                    "--max-old-space-size",
                    "4096",
                    "node_modules/vite/bin/vite.js",
                    "build"
                ]
            ),
            Some(Profile::Vite)
        );
        assert_eq!(
            check("node", &["--require", "dotenv/config", "scripts/build.js"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("node", &["-r", "tsx", "scripts/typecheck.mjs"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check("node", &["--import", "tsx", "scripts/typecheck.ts"]),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check(
                "node",
                &["--experimental-strip-types", "scripts/typecheck.ts"]
            ),
            Some(Profile::Tsc)
        );
        assert_eq!(
            check(
                "node",
                &[
                    "--conditions",
                    "development",
                    "node_modules/.bin/vitest",
                    "run"
                ]
            ),
            Some(Profile::Vitest)
        );
        assert_eq!(
            check("node", &["--inspect=9229", "scripts/build.js"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("node", &["--no-warnings", "--", "scripts/build.js"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("node", &["--env-file=.env", "scripts/build.cjs"]),
            Some(Profile::Build)
        );
    }

    #[test]
    fn rejects_node_arbitrary_scripts_eval_watches_and_unsafe_entries() {
        for items in [
            &[][..],
            &["--max-old-space-size=4096"],
            &["-r", "tsx"],
            &["foo.js"],
            &["build.js"],
            &["scripts/deploy.js"],
            &["scripts/build.ts"],
            &["scripts/typecheck.json"],
            &["--version"],
            &["-v"],
            &["--help"],
            &["-e", "require('typescript')"],
            &["--eval", "x"],
            &["-p", "x"],
            &["--print", "x"],
            &["--check", "scripts/build.js"],
            &["-c", "scripts/build.js"],
            &["-i", "scripts/build.js"],
            &["--watch", "scripts/build.js"],
            &["-w", "scripts/build.js"],
            &["--watch-path", "src", "scripts/build.js"],
            &["--test", "scripts/build.js"],
            &["--run", "build"],
            &["scripts/build.js", "--watch"],
            &["scripts/build.js", "-w"],
            &["scripts/build.js", "--help"],
            &["scripts/build.js", "--version"],
            &["scripts/build.js", "--dry-run"],
            &["scripts/build.js", "--showConfig"],
            &["scripts/typecheck.js", "--watch"],
            &["node_modules/vite/bin/vite.js", "dev"],
            &["node_modules/vite/bin/vite.js", "build", "--watch"],
            &["node_modules/vitest/vitest.mjs"],
            &["node_modules/vitest/vitest.mjs", "--run", "--watch"],
            &["node_modules/vitest/vitest.mjs", "watch"],
            &["node_modules/typescript/bin/tsc", "--showConfig"],
            &["node_modules/typescript/bin/tsc", "-b", "--dry"],
            &["node_modules/.bin/tsc", "--help"],
        ] {
            assert_eq!(check("node", items), None, "node {items:?}");
        }
    }

    #[test]
    fn unknown_tools_and_tool_paths_are_handled_by_basename() {
        assert_eq!(check("npm", &["run", "build"]), None);
        assert_eq!(check("deno", &["task", "build"]), None);
        assert_eq!(check("", &[]), None);
        assert_eq!(
            check("/usr/local/bin/pnpm", &["-w", "build"]),
            Some(Profile::Build)
        );
        assert_eq!(
            check("/project/node_modules/.bin/vite", &["build"]),
            Some(Profile::Vite)
        );
    }

    #[test]
    fn preserves_raw_argument_bytes_without_lossy_conversion() {
        let invalid_entry = OsString::from_vec(b"scripts/build.js\xff".to_vec());
        assert_eq!(classify("node", &[invalid_entry]), None);

        let invalid_tool = OsString::from_vec(vec![0xff]);
        let argv = vec![OsString::from("exec"), invalid_tool];
        assert_eq!(classify("pnpm", &argv), None);

        let dir = OsString::from_vec(vec![b'p', 0xff]);
        let argv = vec![OsString::from("--dir"), dir, OsString::from("build")];
        assert_eq!(classify("pnpm", &argv), Some(Profile::Build));

        let project = OsString::from_vec(b"tsconfig.\xff".to_vec());
        let argv = vec![OsString::from("-b"), project];
        assert_eq!(classify("tsc", &argv), Some(Profile::Tsc));
    }
}
