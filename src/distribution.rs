//! The shell bootstrap streams one verified binary. All changes to the
//! installation are serialized here, including offline rollback.
use crate::{
    brand::{SLUG, VERSION},
    protocol::Phase,
    runtime,
};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn invalid(msg: &str) -> io::Error {
    io::Error::other(msg)
}

fn managed_dir(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            result => result?,
        }
    }
    let meta = path.symlink_metadata()?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(invalid(
            "refusing symlink, foreign or writable installation directory",
        ));
    }
    Ok(())
}

pub fn home() -> io::Result<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME").ok_or_else(|| invalid("missing HOME"))?);
    if !home.is_absolute() || home == Path::new("/") {
        return Err(invalid("expected absolute user HOME"));
    }
    managed_dir(&home, false)?;
    Ok(home)
}

fn stopped() -> io::Result<Option<File>> {
    let dir = match runtime::existing_directory() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("lock"))?;
    lock.try_lock()
        .map_err(|_| invalid("drain and stop the daemon before changing versions"))?;
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("state.json"))
    {
        Ok(file) => {
            let state: crate::store::State = serde_json::from_reader(file)?;
            if state
                .jobs
                .iter()
                .any(|j| matches!(j.phase, Phase::Running | Phase::Queued | Phase::Uncertain))
            {
                return Err(invalid(
                    "resolve outstanding reservations before changing versions",
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(Some(lock))
}

struct Install {
    root: PathBuf,
    link: PathBuf,
    previous: PathBuf,
    _lock: File,
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

impl Install {
    fn open(create: bool) -> io::Result<Self> {
        let local = home()?.join(".local");
        let root = local.join("opt").join(SLUG);
        for dir in [&local, &local.join("bin"), &local.join("opt"), &root] {
            managed_dir(dir, create)?;
        }
        let lock = File::open(&root)?;
        lock.try_lock()
            .map_err(|_| invalid("another installation operation is active"))?;
        Ok(Self {
            link: local.join("bin").join(SLUG),
            previous: root.join("previous"),
            root,
            _lock: lock,
        })
    }

    fn verify(&self, path: &Path) -> io::Result<()> {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or_default();
        if path.parent() != Some(&self.root)
            || !name.starts_with(&format!("{SLUG}-"))
            || !path.symlink_metadata()?.is_file()
            || !name.ends_with(&format!("-{}", digest(&fs::read(path)?)))
        {
            return Err(invalid("unmanaged or modified binary, refusing changes"));
        }
        Ok(())
    }

    fn target(&self, link: &Path) -> io::Result<Option<PathBuf>> {
        match fs::read_link(link) {
            Ok(path) => {
                self.verify(&path)?;
                Ok(Some(path))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => Err(invalid("refusing to overwrite an unmanaged file")),
        }
    }

    fn point(&self, link: &Path, target: &Path) -> io::Result<()> {
        let staging = self.root.join(format!(".link-{}", std::process::id()));
        symlink(target, &staging)?;
        if let Err(e) = fs::rename(&staging, link) {
            let _ = fs::remove_file(staging);
            return Err(e);
        }
        Ok(())
    }

    fn activate(&self, next: &Path) -> io::Result<()> {
        if !crate::integrations::tracked()? {
            return self.switch(next);
        }
        if next
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("puffkip-0.4.")
        {
            return Err(invalid(
                "disable managed integrations, instructions and shims before rollback to 0.4",
            ));
        }
        let current = self.target(&self.link)?;
        let previous = self.target(&self.previous)?;
        self.switch(next)?;
        // Refresh from the selected version, including during rollback. The
        // new process sees the stable link and uses its own embedded assets.
        let result = Command::new(&self.link)
            .args(["doctor", "--fix", "--yes"])
            .status();
        if result.is_ok_and(|s| s.success()) {
            return Ok(());
        }
        if current.as_deref() != Some(next) {
            match current {
                Some(old) => self.point(&self.link, &old)?,
                None => fs::remove_file(&self.link)?,
            }
            match previous {
                Some(old) => self.point(&self.previous, &old)?,
                None if self.previous.is_symlink() => fs::remove_file(&self.previous)?,
                None => (),
            }
        }
        Err(invalid(
            "integration refresh failed, installation links restored",
        ))
    }
    fn switch(&self, next: &Path) -> io::Result<()> {
        self.verify(next)?;
        let current = self.target(&self.link)?;
        if current.as_deref() == Some(next) {
            return Ok(());
        }
        let previous = self.target(&self.previous)?;
        if let Some(ref path) = current {
            self.point(&self.previous, path)?;
        }
        if let Err(e) = self.point(&self.link, next) {
            if let Some(old) = previous {
                self.point(&self.previous, &old)?;
            } else if current.is_some() {
                fs::remove_file(&self.previous)?;
            }
            return Err(e);
        }
        Ok(())
    }
}

pub fn install(archive_hash: &str) -> io::Result<i32> {
    if archive_hash.len() != 64 || !archive_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("expected SHA-256"));
    }
    let _state = stopped()?;
    let install = Install::open(true)?;
    let _ = install.target(&install.link)?;
    let _ = install.target(&install.previous)?;
    let bytes = fs::read(env::current_exe()?)?;
    let dest = install
        .root
        .join(format!("{SLUG}-{VERSION}-{}", digest(&bytes)));
    if !dest.try_exists()? {
        let tmp = install.root.join(format!(".binary-{}", std::process::id()));
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&tmp)?;
        let result = output
            .write_all(&bytes)
            .and_then(|()| output.sync_all())
            .and_then(|()| fs::hard_link(&tmp, &dest));
        fs::remove_file(tmp)?;
        result?;
    }
    install.activate(&dest)?;
    println!(
        "Installed {SLUG} {VERSION} at {}\nArchive SHA-256 {archive_hash}\nRun {SLUG} init to preview integrations.",
        install.link.display()
    );
    Ok(0)
}

pub fn rollback() -> io::Result<i32> {
    let _state = stopped()?;
    let install = Install::open(false)?;
    let next = install
        .target(&install.previous)?
        .ok_or_else(|| invalid("no previous version"))?;
    install.activate(&next)?;
    println!("Restored {}", next.display());
    Ok(0)
}

pub fn update(
    from: Option<PathBuf>,
    repo: Option<String>,
    version: Option<String>,
    run: Option<u64>,
) -> io::Result<i32> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", include_str!("../install.sh"), "install.sh"]);
    if let Some(file) = from {
        command.arg("--from").arg(file);
    }
    if let Some(repository) = repo {
        command.arg("--repo").arg(repository);
    }
    if let Some(id) = run {
        command.arg("--run").arg(id.to_string());
    }
    if let Some(tag) = version {
        command.arg("--version").arg(tag);
    }
    Ok(command.status()?.code().unwrap_or(1))
}

pub fn uninstall(apply: bool) -> io::Result<i32> {
    let install = Install::open(false)?;
    let current = install
        .target(&install.link)?
        .ok_or_else(|| invalid("no managed installation"))?;
    let previous = install.target(&install.previous)?;
    println!(
        "Remove managed binaries and {}. Keep scheduler state.",
        install.link.display()
    );
    if !apply {
        crate::integrations::cleanup(false)?;
        crate::setup::cleanup(true)?;
        println!("Preview only. Use --yes to uninstall.");
        return Ok(0);
    }
    let _state = stopped()?;
    let home = home()?;
    for path in [
        home.join("Library/LaunchAgents")
            .join(format!("{}.plist", crate::brand::SERVICE)),
        home.join(".config/systemd/user")
            .join(format!("{}.service", crate::brand::SERVICE)),
    ] {
        if path.try_exists()? {
            return Err(invalid("run service remove before uninstalling"));
        }
    }
    crate::integrations::cleanup(true)?;
    crate::setup::cleanup(false)?;
    fs::remove_file(&install.link)?;
    if previous.is_some() {
        fs::remove_file(&install.previous)?;
    }
    fs::remove_file(current)?;
    for item in fs::read_dir(&install.root)? {
        let path = item?.path();
        if install.verify(&path).is_ok() {
            fs::remove_file(path)?;
        }
    }
    // Leave the directory and any files we do not own untouched.
    Ok(0)
}
