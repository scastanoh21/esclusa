//! Latest stable release discovery and strict numeric version comparison.
//!
//! Public lookups use an anonymous, bounded `curl` request against the GitHub
//! REST API. Repository-specific lookups use the authenticated `gh` CLI after
//! validating `OWNER/REPO`. Both commands run with a bounded wall-clock time
//! and bounded captured output. This module never writes files.

use std::cmp::Ordering;
use std::io;

use std::time::Duration;

const PUBLIC_RELEASE_URL: &str = "https://api.github.com/repos/scastanoh21/puffkip/releases/latest";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const CURL_CONNECT_TIMEOUT_SECONDS: &str = "4";
const CURL_MAX_TIME_SECONDS: &str = "8";
const CURL_MAX_REDIRECTS: &str = "5";
const MAX_OWNER_BYTES: usize = 39;
const MAX_REPOSITORY_BYTES: usize = 100;
const GENERIC_FAILURE: &str = "could not resolve latest release";
const INVALID_RESPONSE: &str = "latest release response is invalid";
const INVALID_VERSION: &str = "invalid version";
const INVALID_REPOSITORY: &str = "invalid repository";

fn generic_failure() -> io::Error {
    io::Error::other(GENERIC_FAILURE)
}

fn generic_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, GENERIC_FAILURE)
}

fn invalid_response() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, INVALID_RESPONSE)
}

fn invalid_version() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, INVALID_VERSION)
}

fn malformed_repo() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, INVALID_REPOSITORY)
}

type VersionParts<'a> = [&'a str; 3];

fn parse_numeric_version(text: &str) -> io::Result<VersionParts<'_>> {
    let mut parts = text.split('.');
    let major = parts.next().ok_or_else(invalid_version)?;
    let minor = parts.next().ok_or_else(invalid_version)?;
    let patch = parts.next().ok_or_else(invalid_version)?;
    if parts.next().is_some()
        || !canonical_component(major)
        || !canonical_component(minor)
        || !canonical_component(patch)
    {
        return Err(invalid_version());
    }
    Ok([major, minor, patch])
}

fn canonical_component(part: &str) -> bool {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    part.len() == 1 || !part.starts_with('0')
}

fn compare_component(left: &str, right: &str) -> Ordering {
    // Canonical components have no leading zeros, so length orders magnitude.
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

/// Compare two strict canonical stable versions.
///
/// Versions must be numeric `X.Y.Z` without a `v` prefix, leading zeros or
/// pre-release/build suffixes. Numeric components are compared without
/// overflow. Invalid input is rejected.
pub fn compare(a: &str, b: &str) -> io::Result<Ordering> {
    let left = parse_numeric_version(a)?;
    let right = parse_numeric_version(b)?;
    Ok(compare_component(left[0], right[0])
        .then_with(|| compare_component(left[1], right[1]))
        .then_with(|| compare_component(left[2], right[2])))
}

fn canonical_tag(tag: &str) -> io::Result<String> {
    // Release tags in the public repository use a single lowercase `v` prefix.
    // Strip at most one and emit only the canonical numeric version.
    let numeric = tag.strip_prefix('v').unwrap_or(tag);
    parse_numeric_version(numeric)?;
    Ok(numeric.to_string())
}

fn validate_repo(repo: &str) -> io::Result<()> {
    let mut parts = repo.split('/');
    let owner = parts.next().ok_or_else(malformed_repo)?;
    let name = parts.next().ok_or_else(malformed_repo)?;
    if parts.next().is_some()
        || !valid_repo_component(owner, MAX_OWNER_BYTES, true)
        || !valid_repo_component(name, MAX_REPOSITORY_BYTES, false)
    {
        return Err(malformed_repo());
    }
    Ok(())
}

fn valid_repo_component(part: &str, max_bytes: usize, owner: bool) -> bool {
    if part.is_empty()
        || part.len() > max_bytes
        || part == "."
        || part == ".."
        || part.starts_with('-')
        || (owner && part.starts_with('.'))
    {
        return false;
    }
    part.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandOutcome {
    success: bool,
    stdout: Vec<u8>,
}

trait CommandRunner {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        timeout: Duration,
        output_limit: usize,
    ) -> io::Result<CommandOutcome>;
}

struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        timeout: Duration,
        output_limit: usize,
    ) -> io::Result<CommandOutcome> {
        run_bounded(program, args, timeout, output_limit)
    }
}

fn curl_args() -> Vec<String> {
    vec![
        "-q".to_string(),
        "--fail".to_string(),
        "--location".to_string(),
        "--silent".to_string(),
        "--show-error".to_string(),
        "--proto".to_string(),
        "=https".to_string(),
        "--proto-redir".to_string(),
        "=https".to_string(),
        "--max-redirs".to_string(),
        CURL_MAX_REDIRECTS.to_string(),
        "--connect-timeout".to_string(),
        CURL_CONNECT_TIMEOUT_SECONDS.to_string(),
        "--max-time".to_string(),
        CURL_MAX_TIME_SECONDS.to_string(),
        "--max-filesize".to_string(),
        MAX_RESPONSE_BYTES.to_string(),
        "--header".to_string(),
        "Accept: application/vnd.github+json".to_string(),
        "--header".to_string(),
        "User-Agent: puffkip".to_string(),
        "--header".to_string(),
        "X-GitHub-Api-Version: 2022-11-28".to_string(),
        PUBLIC_RELEASE_URL.to_string(),
    ]
}

fn release_from_api(body: &[u8]) -> io::Result<String> {
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid_response())?;
    let object = value.as_object().ok_or_else(invalid_response)?;
    let tag = object
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(invalid_response)?;
    let draft = object
        .get("draft")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(invalid_response)?;
    let prerelease = object
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(invalid_response)?;
    if draft || prerelease {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "latest release is not stable",
        ));
    }
    canonical_tag(tag).map_err(|_| invalid_response())
}

fn map_runner_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::TimedOut {
        generic_timeout()
    } else {
        generic_failure()
    }
}

fn resolve_with(repo: Option<&str>, runner: &mut dyn CommandRunner) -> io::Result<String> {
    match repo {
        None => {
            let args = curl_args();
            let outcome = runner
                .run("curl", &args, COMMAND_TIMEOUT, MAX_RESPONSE_BYTES)
                .map_err(map_runner_error)?;
            if !outcome.success || outcome.stdout.len() > MAX_RESPONSE_BYTES {
                return Err(generic_failure());
            }
            release_from_api(&outcome.stdout)
        }
        Some(repo) => {
            validate_repo(repo)?;
            let args = vec![
                "release".to_string(),
                "view".to_string(),
                "-R".to_string(),
                repo.to_string(),
                "--json".to_string(),
                "tagName".to_string(),
                "--jq".to_string(),
                ".tagName".to_string(),
            ];
            let outcome = runner
                .run("gh", &args, COMMAND_TIMEOUT, MAX_RESPONSE_BYTES)
                .map_err(map_runner_error)?;
            if !outcome.success || outcome.stdout.len() > MAX_RESPONSE_BYTES {
                return Err(generic_failure());
            }
            let text = std::str::from_utf8(&outcome.stdout).map_err(|_| generic_failure())?;
            canonical_tag(text.trim()).map_err(|_| generic_failure())
        }
    }
}

/// Resolve the latest stable release as a canonical numeric `X.Y.Z` version.
///
/// With `None`, this queries the public repository anonymously through `curl`,
/// allowing only HTTPS redirects. With `Some("OWNER/REPO")`, it queries the
/// selected repository through the authenticated `gh` CLI.
pub fn resolve(repo: Option<&str>) -> io::Result<String> {
    let mut runner = SystemRunner;
    resolve_with(repo, &mut runner)
}

fn run_bounded(
    program: &str,
    args: &[String],
    timeout: Duration,
    limit: usize,
) -> io::Result<CommandOutcome> {
    let out = crate::service::run_bounded(program, args, timeout, limit)?;
    Ok(CommandOutcome {
        success: out.success,
        stdout: out.stdout.into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    struct Call {
        program: String,
        args: Vec<String>,
        timeout: Duration,
        output_limit: usize,
    }

    enum Reply {
        Outcome(CommandOutcome),
        Error(io::ErrorKind, &'static str),
    }

    struct FakeRunner {
        reply: Reply,
        calls: Vec<Call>,
    }

    impl FakeRunner {
        fn outcome(success: bool, stdout: impl Into<Vec<u8>>) -> Self {
            Self {
                reply: Reply::Outcome(CommandOutcome {
                    success,
                    stdout: stdout.into(),
                }),
                calls: Vec::new(),
            }
        }

        fn error(kind: io::ErrorKind, message: &'static str) -> Self {
            Self {
                reply: Reply::Error(kind, message),
                calls: Vec::new(),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &mut self,
            program: &str,
            args: &[String],
            timeout: Duration,
            output_limit: usize,
        ) -> io::Result<CommandOutcome> {
            self.calls.push(Call {
                program: program.to_string(),
                args: args.to_vec(),
                timeout,
                output_limit,
            });
            match &self.reply {
                Reply::Outcome(outcome) => Ok(outcome.clone()),
                Reply::Error(kind, message) => Err(io::Error::new(*kind, *message)),
            }
        }
    }

    fn api_body(tag: &str, draft: bool, prerelease: bool) -> String {
        format!(
            r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":{prerelease},"name":"release"}}"#
        )
    }

    #[test]
    fn compare_orders_canonical_versions_without_overflow() {
        assert_eq!(compare("0.5.0", "0.5.0").unwrap(), Ordering::Equal);
        assert_eq!(compare("1.2.3", "1.2.4").unwrap(), Ordering::Less);
        assert_eq!(compare("1.10.0", "1.9.9").unwrap(), Ordering::Greater);
        assert_eq!(compare("2.0.0", "1.999.999").unwrap(), Ordering::Greater);
        assert_eq!(compare("0.0.1", "0.0.0").unwrap(), Ordering::Greater);
        assert_eq!(compare("0.0.0", "0.0.0").unwrap(), Ordering::Equal);
        assert_eq!(
            compare("999999999999999999999.0.0", "1000000000000000000000.0.0").unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare(
                "1.0.999999999999999999999999",
                "1.0.1000000000000000000000000"
            )
            .unwrap(),
            Ordering::Less
        );
    }

    #[test]
    fn compare_rejects_noncanonical_or_malformed_versions() {
        let invalid = [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "V1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.00",
            "1..3",
            ".1.2",
            "1.2.",
            "1.2.3-rc.1",
            "1.2.3+build",
            " 1.2.3",
            "1.2.3 ",
            "1.2.3\n",
            "+1.2.3",
            "-1.2.3",
            "1.-2.3",
            "1.2.-3",
            "1.2.a",
            "١.٢.٣",
        ];
        for version in invalid {
            assert!(
                compare(version, "1.2.3").is_err(),
                "left accepted: {version:?}"
            );
            assert!(
                compare("1.2.3", version).is_err(),
                "right accepted: {version:?}"
            );
        }
    }

    #[test]
    fn canonical_tag_accepts_only_stable_numeric_tags() {
        assert_eq!(canonical_tag("v0.5.0").unwrap(), "0.5.0");
        assert_eq!(canonical_tag("0.5.0").unwrap(), "0.5.0");
        for invalid in [
            "",
            "v",
            "vv0.5.0",
            "V0.5.0",
            "release-0.5.0",
            "v01.5.0",
            "v0.5",
            "v0.5.0-rc.1",
            "v0.5.0+build",
            "v0.5.0\n",
        ] {
            assert!(canonical_tag(invalid).is_err(), "accepted {invalid:?}");
        }
    }

    #[test]
    fn resolve_public_uses_bounded_anonymous_curl() {
        let mut runner = FakeRunner::outcome(true, api_body("v1.2.3", false, false));
        let version = resolve_with(None, &mut runner).unwrap();
        assert_eq!(version, "1.2.3");
        assert_eq!(runner.calls.len(), 1);
        let call = &runner.calls[0];
        assert_eq!(call.program, "curl");
        assert_eq!(call.args.first().map(String::as_str), Some("-q"));
        assert_eq!(call.timeout, COMMAND_TIMEOUT);
        assert_eq!(call.output_limit, MAX_RESPONSE_BYTES);
        assert!(call.args.iter().any(|arg| arg == PUBLIC_RELEASE_URL));
        assert!(
            call.args
                .windows(2)
                .any(|w| w[0] == "--proto" && w[1] == "=https")
        );
        assert!(
            call.args
                .windows(2)
                .any(|w| w[0] == "--proto-redir" && w[1] == "=https")
        );
        assert!(call.args.iter().any(|arg| arg == "--fail"));
        assert!(call.args.iter().any(|arg| arg == "--location"));
        assert!(call.args.iter().any(|arg| arg == "--max-time"));
        assert!(call.args.iter().any(|arg| arg == "--max-filesize"));
        assert!(
            !call
                .args
                .iter()
                .any(|arg| arg.to_ascii_lowercase().contains("authorization"))
        );
        assert!(
            !call
                .args
                .iter()
                .any(|arg| arg.contains("GITHUB_TOKEN") || arg.contains("github_pat_"))
        );
        assert_ne!(call.program, "gh");
    }

    #[test]
    fn resolve_public_accepts_unprefixed_stable_tag() {
        let mut runner = FakeRunner::outcome(true, api_body("2.0.1", false, false));
        assert_eq!(resolve_with(None, &mut runner).unwrap(), "2.0.1");
    }

    #[test]
    fn resolve_public_rejects_draft_prerelease_and_malformed_responses() {
        let draft = api_body("v1.2.3", true, false);
        let prerelease = api_body("v1.2.3", false, true);
        let both = api_body("v1.2.3", true, true);
        let cases: Vec<Vec<u8>> = vec![
            draft.into_bytes(),
            prerelease.into_bytes(),
            both.into_bytes(),
            b"".to_vec(),
            b"{".to_vec(),
            b"[]".to_vec(),
            b"null".to_vec(),
            br#"{"tag_name":"v1.2.3","draft":false}"#.to_vec(),
            br#"{"tag_name":"v1.2.3","draft":"false","prerelease":false}"#.to_vec(),
            br#"{"tag_name":"v1.2.3","draft":false,"prerelease":0}"#.to_vec(),
            br#"{"tag_name":123,"draft":false,"prerelease":false}"#.to_vec(),
            br#"{"tag_name":"v01.2.3","draft":false,"prerelease":false}"#.to_vec(),
            br#"{"tag_name":"v1.2","draft":false,"prerelease":false}"#.to_vec(),
            br#"{"tag_name":"v1.2.3-rc.1","draft":false,"prerelease":false}"#.to_vec(),
            br#"{"tag_name":"V1.2.3","draft":false,"prerelease":false}"#.to_vec(),
            br#"{"tag_name":"v1.2.3","draft":false,"prerelease":false} trailing"#.to_vec(),
            vec![0xff, 0xfe, 0xfd],
        ];
        for body in cases {
            let mut runner = FakeRunner::outcome(true, body.clone());
            let error = resolve_with(None, &mut runner).expect_err("must reject response");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "body {body:?}");
            assert!(!error.to_string().contains("token"));
        }
    }

    #[test]
    fn resolve_public_rejects_failures_oversize_and_command_errors_generically() {
        let mut failed = FakeRunner::outcome(false, api_body("v1.2.3", false, false));
        let error = resolve_with(None, &mut failed).unwrap_err();
        assert_eq!(error.to_string(), GENERIC_FAILURE);

        let oversized = "x".repeat(MAX_RESPONSE_BYTES + 1);
        let mut too_big = FakeRunner::outcome(true, oversized);
        assert_eq!(
            resolve_with(None, &mut too_big).unwrap_err().to_string(),
            GENERIC_FAILURE
        );

        let mut timeout = FakeRunner::error(io::ErrorKind::TimedOut, "secret timeout detail");
        let error = resolve_with(None, &mut timeout).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), GENERIC_FAILURE);
        assert!(!error.to_string().contains("secret"));

        let mut other = FakeRunner::error(io::ErrorKind::NotFound, "gh auth token leaked");
        let error = resolve_with(None, &mut other).unwrap_err();
        assert_eq!(error.to_string(), GENERIC_FAILURE);
        assert!(!error.to_string().contains("gh auth token leaked"));
    }

    #[test]
    fn resolve_repo_uses_bounded_gh_with_validated_repository() {
        let mut runner = FakeRunner::outcome(true, "v0.5.0\n");
        let version = resolve_with(Some("scastanoh21/puffkip"), &mut runner).unwrap();
        assert_eq!(version, "0.5.0");
        assert_eq!(runner.calls.len(), 1);
        let call = &runner.calls[0];
        assert_eq!(call.program, "gh");
        let expected = [
            "release".to_string(),
            "view".to_string(),
            "-R".to_string(),
            "scastanoh21/puffkip".to_string(),
            "--json".to_string(),
            "tagName".to_string(),
            "--jq".to_string(),
            ".tagName".to_string(),
        ];
        assert_eq!(call.args.as_slice(), expected.as_slice());
        assert_eq!(call.timeout, COMMAND_TIMEOUT);
        assert_eq!(call.output_limit, MAX_RESPONSE_BYTES);

        let mut padded = FakeRunner::outcome(true, "  0.6.0\r\n");
        assert_eq!(
            resolve_with(Some("owner/repo.name-test"), &mut padded).unwrap(),
            "0.6.0"
        );
    }

    #[test]
    fn resolve_repo_rejects_invalid_repository_before_running_commands() {
        let invalid = [
            "",
            "puffkip",
            "a/b/c",
            "/repo",
            "owner/",
            "a//b",
            "-owner/repo",
            "owner/-repo",
            "owner /repo",
            "owner/repo\n",
            "owner/repo ",
            "owner/re po",
            "owner/repo:tag",
            ".owner/repo",
            "owner/.",
            "owner/..",
            "../repo",
            "owner/../repo",
            "owner\\repo",
            "ovner/repö",
            "owner/gh@repo",
            "owner/repo?x=1",
        ];
        for repo in invalid {
            let mut runner = FakeRunner::outcome(true, "v1.2.3\n");
            assert!(
                resolve_with(Some(repo), &mut runner).is_err(),
                "accepted {repo:?}"
            );
            assert!(runner.calls.is_empty(), "invoked command for {repo:?}");
        }

        let long_owner = format!("{}/repo", "a".repeat(MAX_OWNER_BYTES + 1));
        let mut runner = FakeRunner::outcome(true, "v1.2.3\n");
        assert!(resolve_with(Some(&long_owner), &mut runner).is_err());
        assert!(runner.calls.is_empty());

        let long_repo = format!("owner/{}", "a".repeat(MAX_REPOSITORY_BYTES + 1));
        let mut runner = FakeRunner::outcome(true, "v1.2.3\n");
        assert!(resolve_with(Some(&long_repo), &mut runner).is_err());
        assert!(runner.calls.is_empty());

        let mut valid = FakeRunner::outcome(true, "v1.2.3\n");
        assert_eq!(
            resolve_with(Some("a/.github"), &mut valid).unwrap(),
            "1.2.3"
        );
        assert_eq!(valid.calls.len(), 1);
    }

    #[test]
    fn resolve_repo_rejects_malformed_or_failed_output_with_generic_errors() {
        let invalid: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"v".to_vec(),
            b"v1.2\n".to_vec(),
            b"1.02.3\n".to_vec(),
            b"1.2.3-rc.1\n".to_vec(),
            b"1.2.3+build\n".to_vec(),
            b"V1.2.3\n".to_vec(),
            b"vv1.2.3\n".to_vec(),
            b"v1.2.3\nv1.2.4\n".to_vec(),
            b"release-v1.2.3\n".to_vec(),
            vec![0xff, 0xfe],
        ];
        for output in invalid {
            let mut runner = FakeRunner::outcome(true, output.clone());
            let error = resolve_with(Some("owner/repo"), &mut runner).unwrap_err();
            assert_eq!(error.to_string(), GENERIC_FAILURE, "output {output:?}");
        }

        let oversized = "v1.2.3\n".repeat(MAX_RESPONSE_BYTES / 7 + 2).into_bytes();
        let mut too_big = FakeRunner::outcome(true, oversized);
        assert_eq!(
            resolve_with(Some("owner/repo"), &mut too_big)
                .unwrap_err()
                .to_string(),
            GENERIC_FAILURE
        );

        let mut failed = FakeRunner::outcome(false, "v1.2.3\n");
        assert_eq!(
            resolve_with(Some("owner/repo"), &mut failed)
                .unwrap_err()
                .to_string(),
            GENERIC_FAILURE
        );

        let mut timeout = FakeRunner::error(io::ErrorKind::TimedOut, "token=ghp_secret");
        let error = resolve_with(Some("owner/repo"), &mut timeout).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), GENERIC_FAILURE);

        let mut other = FakeRunner::error(io::ErrorKind::PermissionDenied, "token=ghp_secret");
        let error = resolve_with(Some("owner/repo"), &mut other).unwrap_err();
        assert_eq!(error.to_string(), GENERIC_FAILURE);
        assert!(!error.to_string().contains("ghp_secret"));
    }

    #[test]
    fn run_bounded_enforces_timeout_and_output_limit() {
        let echo_args = ["-c".to_string(), "printf ok".to_string()];
        let outcome = run_bounded("sh", &echo_args, Duration::from_secs(2), 16).unwrap();
        assert!(outcome.success);
        assert_eq!(outcome.stdout, b"ok".to_vec());

        let big_args = ["-c".to_string(), "printf 0123456789".to_string()];
        assert!(run_bounded("sh", &big_args, Duration::from_secs(2), 4).is_err());

        let sleep_args = ["-c".to_string(), "exec sleep 5".to_string()];
        let started = Instant::now();
        let error = run_bounded("sh", &sleep_args, Duration::from_millis(50), 128).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
