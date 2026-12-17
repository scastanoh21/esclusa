//! Read-only preflight for the Esclusa to Puffkip rename.
//!
//! Puffkip refuses to start while legacy Esclusa configuration, state or
//! service definitions remain on this host. Nothing here creates, moves or
//! removes files, and no service manager is invoked: the check only inspects
//! the legacy locations and returns an actionable migration error. Setting
//! `PUFFKIP_HOME` never bypasses this check.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const LEGACY_ENV: &str = "ESCLUSA_HOME";
const LEGACY_DIR: &str = ".esclusa";
const LEGACY_SERVICE: &str = "io.esclusa.daemon";
const MIGRATION_STEPS: &str = "Drain the old daemon, verify all jobs are resolved, then stop and remove the old managed service using the old Esclusa CLI. Preserve the legacy state and consult docs/OPERATIONS.md for the migration steps.";

/// Read-only migration preflight.
///
/// Fails when `ESCLUSA_HOME` is set, or when a legacy Esclusa state directory,
/// legacy service definition, or legacy systemd wants symlink remains under
/// `HOME`. A missing `HOME` succeeds so isolated `PUFFKIP_HOME` runs on clean
/// hosts do not need a home directory; an empty or relative `HOME` is rejected.
pub fn check() -> io::Result<()> {
    let legacy_env = std::env::var_os(LEGACY_ENV);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    check_paths(home.as_deref(), legacy_env.as_deref())?;
    if let Some(state) = std::env::var_os(crate::brand::STATE_ENV)
        && Path::new(&state)
            .components()
            .any(|c| c.as_os_str() == LEGACY_DIR)
    {
        return Err(blocked(format!(
            "PUFFKIP_HOME points inside a reserved Esclusa directory. {MIGRATION_STEPS}"
        )));
    }
    Ok(())
}

fn check_paths(home: Option<&Path>, legacy_env: Option<&OsStr>) -> io::Result<()> {
    if legacy_env.is_some() {
        return Err(blocked(format!(
            "legacy environment variable {LEGACY_ENV} is set; Puffkip refuses to share old Esclusa state or bypass migration. {MIGRATION_STEPS} Then unset {LEGACY_ENV} and retry."
        )));
    }
    let Some(home) = home else {
        return Ok(());
    };
    if home.as_os_str().is_empty() || !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "HOME must be an absolute, non-empty path, got {:?}; Puffkip cannot inspect legacy Esclusa paths safely. Set HOME to an absolute directory, or unset HOME for an isolated PUFFKIP_HOME run, and retry.",
                home
            ),
        ));
    }

    let legacy_dir = home.join(LEGACY_DIR);
    refuse_present(
        &legacy_dir,
        "legacy Esclusa state directory",
        &format!("{MIGRATION_STEPS} Then retry."),
    )?;

    let launchd = home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LEGACY_SERVICE}.plist"));
    refuse_present(
        &launchd,
        "legacy Esclusa launchd definition",
        &format!("{MIGRATION_STEPS} Then retry."),
    )?;

    let systemd_user = home.join(".config").join("systemd").join("user");
    let systemd = systemd_user.join(format!("{LEGACY_SERVICE}.service"));
    refuse_present(
        &systemd,
        "legacy Esclusa systemd user unit",
        &format!("{MIGRATION_STEPS} Then retry."),
    )?;

    let systemd_wants = systemd_user
        .join("default.target.wants")
        .join(format!("{LEGACY_SERVICE}.service"));
    refuse_present(
        &systemd_wants,
        "legacy Esclusa systemd wants symlink",
        &format!("{MIGRATION_STEPS} Then retry."),
    )?;

    Ok(())
}

/// Refuse an existing legacy path without following symlinks. Any object,
/// including an empty directory, a foreign file or a broken symlink, blocks;
/// inspection errors also block because the legacy path cannot be verified.
fn refuse_present(path: &Path, what: &str, guidance: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let kind = if metadata.file_type().is_symlink() {
                "symlink"
            } else if metadata.is_dir() {
                "directory"
            } else {
                "file"
            };
            Err(blocked(format!(
                "{what} remains at {} ({kind}); Puffkip requires a drained, stopped legacy install before migration. {guidance}",
                path.display()
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(blocked(format!(
            "could not verify that {what} at {} is absent ({error}); Puffkip fails closed. {guidance}",
            path.display()
        ))),
    }
}

fn blocked(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::fs::symlink;

    fn fixture() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn assert_actionable(error: io::Error, needle: &str) {
        let message = error.to_string();
        assert!(
            message.contains("Puffkip") && message.contains("retry"),
            "migration error should name Puffkip and next steps: {message}"
        );
        assert!(
            message.contains(needle),
            "migration error should include {needle:?}: {message}"
        );
        for required in [
            "Drain",
            "all jobs are resolved",
            "old managed service",
            "old Esclusa CLI",
            "Preserve the legacy state",
            "docs/OPERATIONS.md",
        ] {
            assert!(
                message.contains(required),
                "migration error should include {required:?}: {message}"
            );
        }
        for forbidden in ["delete", "launchctl bootstrap", "unlink", "rm -"] {
            assert!(
                !message.contains(forbidden),
                "migration error should not advise {forbidden:?}: {message}"
            );
        }
    }

    #[test]
    fn clean_home_succeeds() {
        let home = fixture();
        check_paths(Some(home.path()), None).unwrap();
    }

    #[test]
    fn missing_home_succeeds_but_empty_or_relative_home_is_rejected() {
        check_paths(None, None).unwrap();
        for bad in [Path::new(""), Path::new("relative-home"), Path::new(".")] {
            let error = check_paths(Some(bad), None).unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("HOME") && message.contains("absolute"),
                "invalid HOME error should explain the requirement: {message}"
            );
        }
    }

    #[test]
    fn legacy_environment_variable_blocks_even_with_clean_home() {
        let home = fixture();
        let other = fixture();
        let error = check_paths(Some(home.path()), Some(other.path().as_os_str())).unwrap_err();
        assert_actionable(error, "ESCLUSA_HOME");
        // Even an empty value counts as the legacy variable being present.
        let error = check_paths(Some(home.path()), Some(OsStr::new(""))).unwrap_err();
        assert_actionable(error, "ESCLUSA_HOME");
    }

    #[test]
    fn any_legacy_directory_entry_blocks() {
        let home = fixture();
        let legacy = home.path().join(".esclusa");
        fs::create_dir(&legacy).unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, ".esclusa");

        fs::write(legacy.join(".hidden"), b"state").unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, ".esclusa");
    }

    #[test]
    fn legacy_dir_symlink_and_broken_symlink_block() {
        let home = fixture();
        symlink(
            home.path().join("missing-target"),
            home.path().join(".esclusa"),
        )
        .unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "symlink");

        let target = fixture();
        let home = fixture();
        symlink(target.path(), home.path().join(".esclusa")).unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "symlink");
    }

    #[test]
    fn legacy_dir_regular_file_blocks() {
        let home = fixture();
        fs::write(home.path().join(".esclusa"), b"unexpected").unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, ".esclusa");
    }

    #[test]
    fn launchd_definition_blocks_including_broken_symlink() {
        let home = fixture();
        let agents = home.path().join("Library/LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        let plist = agents.join("io.esclusa.daemon.plist");
        fs::write(&plist, b"<plist/>").unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "io.esclusa.daemon.plist");

        fs::remove_file(&plist).unwrap();
        symlink(home.path().join("nowhere"), &plist).unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "io.esclusa.daemon.plist");
    }

    #[test]
    fn systemd_unit_blocks_including_broken_symlink() {
        let home = fixture();
        let units = home.path().join(".config/systemd/user");
        fs::create_dir_all(&units).unwrap();
        let unit = units.join("io.esclusa.daemon.service");
        fs::write(&unit, b"[Unit]\n").unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "io.esclusa.daemon.service");

        fs::remove_file(&unit).unwrap();
        symlink(home.path().join("nowhere"), &unit).unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "io.esclusa.daemon.service");
    }

    #[test]
    fn systemd_wants_broken_legacy_symlink_blocks() {
        let home = fixture();
        let wants = home
            .path()
            .join(".config/systemd/user/default.target.wants");
        fs::create_dir_all(&wants).unwrap();
        // A stale enablement link can outlive the unit file and dangle.
        symlink(
            home.path()
                .join(".config/systemd/user/io.esclusa.daemon.service"),
            wants.join("io.esclusa.daemon.service"),
        )
        .unwrap();
        assert!(
            fs::symlink_metadata(wants.join("io.esclusa.daemon.service"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(fs::metadata(wants.join("io.esclusa.daemon.service")).is_err());

        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "default.target.wants/io.esclusa.daemon.service");
    }

    #[test]
    fn systemd_wants_legacy_symlink_to_live_unit_blocks() {
        let home = fixture();
        let units = home.path().join(".config/systemd/user");
        let wants = units.join("default.target.wants");
        fs::create_dir_all(&wants).unwrap();
        let unit = units.join("io.esclusa.daemon.service");
        fs::write(&unit, b"[Unit]\n").unwrap();
        symlink(&unit, wants.join("io.esclusa.daemon.service")).unwrap();
        let error = check_paths(Some(home.path()), None).unwrap_err();
        assert_actionable(error, "io.esclusa.daemon.service");
    }

    #[test]
    fn unrelated_files_in_legacy_parents_succeed() {
        let home = fixture();
        let agents = home.path().join("Library/LaunchAgents");
        let units = home.path().join(".config/systemd/user");
        let wants = units.join("default.target.wants");
        fs::create_dir_all(&agents).unwrap();
        fs::create_dir_all(&wants).unwrap();
        fs::write(agents.join("example.other.plist"), b"<plist/>").unwrap();
        fs::write(units.join("example.other.service"), b"[Unit]\n").unwrap();
        symlink(
            units.join("example.other.service"),
            wants.join("example.other.service"),
        )
        .unwrap();
        fs::write(home.path().join(".esclusa-backup"), b"unrelated").unwrap();
        check_paths(Some(home.path()), None).unwrap();
    }

    #[test]
    fn unreadable_parent_fails_closed() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A missing HOME ancestor is NotFound and allowed; an unreadable
            // parent is an inspection error and must not be treated as clean.
            let home = fixture();
            let locked = home.path().join("locked");
            fs::create_dir_all(locked.join("Desktop")).unwrap();
            // Running as root ignores mode bits, so only assert when it applies.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let blocked_path = locked.join("Desktop");
            let probe = fs::symlink_metadata(blocked_path.join(".esclusa"));
            if matches!(probe, Err(ref e) if e.kind() == io::ErrorKind::PermissionDenied) {
                let error = check_paths(Some(&blocked_path), None).unwrap_err();
                assert_actionable(error, "could not verify");
            }
            let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o700));
        }
    }
}
