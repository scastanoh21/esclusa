//! Classification of Docker Compose invocations that trigger image builds.
//!
//! The caller strips the executable name and, for `docker compose`, the Docker
//! global flags and `compose` token. Arguments are then either Compose global
//! options, a command, and its options/operands, or the same shape for the
//! standalone `docker-compose` executable.

use std::ffi::OsString;

pub(crate) fn is_build(args: &[OsString]) -> bool {
    let Some((command, rest)) = find_command(args) else {
        return false;
    };
    if command == b"build" {
        is_build_command(rest)
    } else if command == b"up" {
        is_up_command(rest)
    } else {
        false
    }
}

enum GlobalKind {
    Value,
    Bool,
}

fn global_long_kind(name: &[u8]) -> Option<GlobalKind> {
    if matches!(
        name,
        b"--ansi"
            | b"--env-file"
            | b"--file"
            | b"--host"
            | b"--log-level"
            | b"--parallel"
            | b"--profile"
            | b"--progress"
            | b"--project-directory"
            | b"--project-name"
            | b"--tlscacert"
            | b"--tlscert"
            | b"--tlskey"
    ) {
        Some(GlobalKind::Value)
    } else if matches!(
        name,
        b"--compatibility"
            | b"--menu"
            | b"--no-ansi"
            | b"--skip-hostname-check"
            | b"--tls"
            | b"--tlsverify"
            | b"--verbose"
    ) {
        Some(GlobalKind::Bool)
    } else {
        None
    }
}

fn find_command(args: &[OsString]) -> Option<(&[u8], &[OsString])> {
    let mut i = 0;
    while i < args.len() {
        let token = args[i].as_encoded_bytes();
        if token == b"--" {
            return None;
        }
        if token.len() > 1 && token[0] == b'-' {
            if token.starts_with(b"--") {
                let (name, value) = split_long(token);
                if matches!(name, b"--help" | b"--version") {
                    return None;
                }
                if name == b"--dry-run" {
                    if flag_enabled(value) {
                        return None;
                    }
                    i += 1;
                    continue;
                }
                match global_long_kind(name) {
                    Some(GlobalKind::Value) => {
                        i = consume_long_value(args, i, value)?;
                    }
                    Some(GlobalKind::Bool) => i += 1,
                    None => return None,
                }
            } else {
                i = scan_short(args, i, &[], &[])?;
            }
            continue;
        }
        return Some((token, &args[i + 1..]));
    }
    None
}

fn is_build_command(rest: &[OsString]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        let token = rest[i].as_encoded_bytes();
        if token == b"--" {
            break;
        }
        if token.len() > 1 && token[0] == b'-' {
            if token.starts_with(b"--") {
                let (name, value) = split_long(token);
                if matches!(name, b"--help" | b"--version") {
                    return false;
                }
                if matches!(
                    name,
                    b"--dry-run" | b"--no-build" | b"--watch" | b"--check" | b"--print"
                ) {
                    if flag_enabled(value) {
                        return false;
                    }
                    i += 1;
                    continue;
                }
                match global_long_kind(name) {
                    Some(GlobalKind::Value) => match consume_long_value(rest, i, value) {
                        Some(next) => {
                            i = next;
                            continue;
                        }
                        None => return false,
                    },
                    Some(GlobalKind::Bool) => {
                        i += 1;
                        continue;
                    }
                    None => {}
                }
                if build_value_long(name) {
                    match consume_long_value(rest, i, value) {
                        Some(next) => i = next,
                        None => return false,
                    }
                    continue;
                }
                if build_bool_long(name) {
                    i += 1;
                    continue;
                }
                return false;
            }
            match scan_short(rest, i, b"q", b"o") {
                Some(next) => i = next,
                None => return false,
            }
            continue;
        }
        // Service names and other operands.
        i += 1;
    }
    true
}

fn is_up_command(rest: &[OsString]) -> bool {
    let mut build = false;
    let mut no_build = false;
    let mut watch = false;
    let mut i = 0;
    while i < rest.len() {
        let token = rest[i].as_encoded_bytes();
        if token == b"--" {
            break;
        }
        if token.len() > 1 && token[0] == b'-' {
            if token.starts_with(b"--") {
                let (name, value) = split_long(token);
                if matches!(name, b"--help" | b"--version") {
                    return false;
                }
                if name == b"--dry-run" {
                    if flag_enabled(value) {
                        return false;
                    }
                    i += 1;
                    continue;
                }
                match global_long_kind(name) {
                    Some(GlobalKind::Value) => match consume_long_value(rest, i, value) {
                        Some(next) => {
                            i = next;
                            continue;
                        }
                        None => return false,
                    },
                    Some(GlobalKind::Bool) => {
                        i += 1;
                        continue;
                    }
                    None => {}
                }
                match name {
                    b"--build" => build = flag_enabled(value),
                    b"--no-build" => no_build = flag_enabled(value),
                    b"--watch" => watch = flag_enabled(value),
                    _ => {
                        if up_value_long(name) {
                            match consume_long_value(rest, i, value) {
                                Some(next) => i = next,
                                None => return false,
                            }
                            continue;
                        }
                        if up_bool_long(name) {
                            i += 1;
                            continue;
                        }
                        return false;
                    }
                }
                i += 1;
                continue;
            }
            match scan_short(rest, i, b"dV", b"t") {
                Some(next) => i = next,
                None => return false,
            }
            continue;
        }
        // Service names and other operands.
        i += 1;
    }
    build && !no_build && !watch
}

fn build_value_long(name: &[u8]) -> bool {
    matches!(
        name,
        b"--allow"
            | b"--attest"
            | b"--build-arg"
            | b"--builder"
            | b"--build-context"
            | b"--call"
            | b"--iidfile"
            | b"--ignorefile"
            | b"--image"
            | b"--label"
            | b"--memory"
            | b"--memory-swap"
            | b"--metadata-file"
            | b"--network"
            | b"--no-cache-filter"
            | b"--output"
            | b"--platform"
            | b"--provenance"
            | b"--sbom"
            | b"--secrets"
            | b"--shm-size"
            | b"--ssh"
            | b"--target"
            | b"--timestamp"
            | b"--ulimit"
    )
}

fn build_bool_long(name: &[u8]) -> bool {
    matches!(
        name,
        b"--deps"
            | b"--no-cache"
            | b"--progress"
            | b"--pull"
            | b"--push"
            | b"--quiet"
            | b"--with-dependencies"
    )
}

fn up_value_long(name: &[u8]) -> bool {
    matches!(
        name,
        b"--attach"
            | b"--exit-code-from"
            | b"--no-attach"
            | b"--pull"
            | b"--scale"
            | b"--timeout"
            | b"--wait-timeout"
    )
}

fn up_bool_long(name: &[u8]) -> bool {
    matches!(
        name,
        b"--abort-on-container-exit"
            | b"--abort-on-container-failure"
            | b"--attach-dependencies"
            | b"--quiet-build"
            | b"--always-recreate-deps"
            | b"--detach"
            | b"--force-recreate"
            | b"--menu"
            | b"--no-color"
            | b"--no-deps"
            | b"--no-log-prefix"
            | b"--no-recreate"
            | b"--no-start"
            | b"--quiet-pull"
            | b"--recreate"
            | b"--remove-orphans"
            | b"--timestamps"
            | b"--wait"
    )
}

fn split_long(token: &[u8]) -> (&[u8], Option<&[u8]>) {
    match token.iter().position(|&byte| byte == b'=') {
        Some(index) => (&token[..index], Some(&token[index + 1..])),
        None => (token, None),
    }
}

fn flag_enabled(value: Option<&[u8]>) -> bool {
    match value {
        None => true,
        Some(value) => value != b"false" && value != b"0",
    }
}

fn consume_long_value(args: &[OsString], i: usize, value: Option<&[u8]>) -> Option<usize> {
    if value.is_some() {
        Some(i + 1)
    } else if i + 1 < args.len() {
        Some(i + 2)
    } else {
        None
    }
}

/// Scans a short-option token. `bools` and `values` are command-specific;
/// persistent Compose value options and help/version shorthands are always
/// recognized. Returns the next index to inspect, or `None` to reject.
fn scan_short(args: &[OsString], i: usize, bools: &[u8], values: &[u8]) -> Option<usize> {
    let token = args[i].as_encoded_bytes();
    let mut j = 1;
    while j < token.len() {
        let c = token[j];
        if c == b'h' || c == b'v' {
            return None;
        }
        if bools.contains(&c) {
            j += 1;
            continue;
        }
        if values.contains(&c) || matches!(c, b'f' | b'p' | b'H') {
            if j + 1 < token.len() {
                return Some(i + 1);
            }
            return if i + 1 < args.len() {
                Some(i + 2)
            } else {
                None
            };
        }
        return None;
    }
    Some(i + 1)
}

#[cfg(test)]
mod tests {
    use super::is_build;
    use std::ffi::OsString;

    fn assert_cases(cases: &[(&[&str], bool)]) {
        for &(args, expected) in cases {
            let argv: Vec<OsString> = args.iter().map(|arg| OsString::from(*arg)).collect();
            assert_eq!(is_build(&argv), expected, "args: {args:?}");
        }
    }

    #[test]
    fn build_and_global_options() {
        assert_cases(&[
            (&[], false),
            (&["build"], true),
            (&["build", "web", "api"], true),
            (&["build", "--no-cache", "--build-arg", "A=B", "web"], true),
            (&["--project-name", "demo", "build", "web"], true),
            (
                &["-f", "compose.yaml", "-f", "override.yaml", "build"],
                true,
            ),
            (&["-f", "docker-compose.yml", "up", "--build", "web"], true),
            (&["--compatibility", "up", "-d"], false),
            (&["-pbuild", "build"], true),
            (&["--env-file=build", "build"], true),
            (&["--profile", "build", "up", "--build"], true),
            (&["-fcompose.yaml", "up", "--build"], true),
            (&["-p=app", "build"], true),
            (&["--project-name", "build", "up"], false),
            (&["-p", "build"], false),
            (&["-f", "build"], false),
            (&["-f", "--help", "build"], true),
            (&["--project-name", "--build", "up"], false),
            (&["--", "build"], false),
            (&["--dry-run", "build"], false),
            (&["--dry-run=true", "up", "--build"], false),
            (&["build", "--dry-run"], false),
            (&["build", "--dry-run=false"], true),
            (&["-h"], false),
            (&["--help"], false),
            (&["-v"], false),
            (&["--version"], false),
            (&["version"], false),
            (&["help", "build"], false),
            (&["build", "--help"], false),
            (&["build", "--check"], false),
            (&["build", "--print"], false),
            (&["build", "-h"], false),
        ]);
    }

    #[test]
    fn up_with_build_flag() {
        assert_cases(&[
            (&["up"], false),
            (&["up", "build"], false),
            (&["up", "-d", "web"], false),
            (&["up", "--build"], true),
            (&["up", "--build", "-d", "web", "build"], true),
            (&["up", "web", "--build"], true),
            (&["up", "--build=true", "-d"], true),
            (&["up", "--build=false"], false),
            (&["up", "--build", "--no-build"], false),
            (&["up", "--no-build", "--build"], false),
            (&["up", "--no-build=false", "--build"], true),
            (&["up", "--watch", "--build"], false),
            (&["up", "--build", "--watch"], false),
            (&["up", "--watch=false", "--build"], true),
            (&["up", "--build", "--", "--no-build"], true),
            (&["up", "--", "--build"], false),
            (&["up", "service", "--", "build"], false),
            (&["up", "--scale", "web=2", "--build"], true),
            (&["up", "--scale", "--build"], false),
            (&["up", "-t", "--build"], false),
            (&["up", "--timeout", "--build"], false),
            (&["up", "--pull", "always", "--build"], true),
            (&["up", "-f", "compose.yaml", "--build"], true),
            (&["up", "--build", "--help"], false),
            (&["up", "-h", "--build"], false),
            (&["up", "--build", "--dry-run"], false),
            (&["up", "--build", "-d", "--no-build"], false),
            (&["up", "-dt", "5", "--build"], true),
            (&["up", "-d", "-t2", "--build"], true),
        ]);
    }

    #[test]
    fn exclusions_and_consumed_values() {
        assert_cases(&[
            (&["watch"], false),
            (&["watch", "build"], false),
            (&["ps"], false),
            (&["logs", "build"], false),
            (&["exec", "web", "build"], false),
            (&["run", "--build", "web"], false),
            (&["create", "--build"], false),
            (&["config", "--services"], false),
            (&["build", "--no-build"], false),
            (&["build", "--watch"], false),
            (&["build", "--", "--no-build"], true),
            (&["build", "--build-arg", "--no-build"], true),
            (&["build", "-o", "--no-build"], true),
        ]);
    }
}
