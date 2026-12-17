//! Transactional file changes with an explicit expected state for every path.
//!
//! Paths must be absolute and normalized. Existing ancestors must be real
//! directories without symlinks (except the macOS `/tmp` and `/var` system
//! aliases), group- or world-writable user directories are refused, and target
//! nodes must be owned by the current user. File replacements are atomic,
//! replacements preserve the existing file mode, and new files use mode 0600.
//! Missing parent directories are created with mode 0700 and removed again if
//! a later change fails. The caller holds the lock and controls the paths; this
//! module does not perform locking of its own.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const NEW_FILE_MODE: u32 = 0o600;
const NEW_DIR_MODE: u32 = 0o700;
const TEMP_ATTEMPTS: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Node {
    Missing,
    File(Vec<u8>),
    Link(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    pub before: Node,
    pub after: Node,
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn refuse(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not mutate state.
    unsafe { libc::geteuid() }
}

fn normalized(path: &Path) -> io::Result<PathBuf> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes[0] != b'/' {
        return Err(invalid_input("change path must be absolute"));
    }
    if bytes.len() == 1 {
        return Err(invalid_input("change path must name a file"));
    }
    if bytes[bytes.len() - 1] == b'/' {
        return Err(invalid_input("change path must not end with a slash"));
    }
    if bytes.contains(&0) {
        return Err(invalid_input("change path must not contain NUL"));
    }
    for part in bytes[1..].split(|&byte| byte == b'/') {
        if part.is_empty() || part == b"." || part == b".." {
            return Err(invalid_input(
                "change path must be absolute and normalized without . or ..",
            ));
        }
    }
    Ok(path.to_path_buf())
}

fn segments(path: &Path) -> Vec<OsString> {
    path.as_os_str().as_bytes()[1..]
        .split(|&byte| byte == b'/')
        .map(|part| OsStr::from_bytes(part).to_os_string())
        .collect()
}

#[cfg(target_os = "macos")]
fn allowed_system_alias(path: &Path, meta: &Metadata) -> bool {
    if !meta.file_type().is_symlink() || meta.uid() != 0 {
        return false;
    }
    let expected = if path == Path::new("/tmp") {
        Path::new("private/tmp")
    } else if path == Path::new("/var") {
        Path::new("private/var")
    } else {
        return false;
    };
    match fs::read_link(path) {
        Ok(target) => {
            target == expected
                && fs::metadata(path).is_ok_and(|resolved| resolved.is_dir() && resolved.uid() == 0)
        }
        Err(_) => false,
    }
}

#[cfg(not(target_os = "macos"))]
fn allowed_system_alias(_path: &Path, _meta: &Metadata) -> bool {
    false
}

fn check_directory(path: &Path, meta: &Metadata) -> io::Result<()> {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refuse(format!(
            "refusing non-directory ancestor {}",
            path.display()
        )));
    }
    let uid = meta.uid();
    if uid != current_uid() && uid != 0 {
        return Err(refuse(format!(
            "refusing foreign-owned directory {}",
            path.display()
        )));
    }
    let mode = meta.mode();
    if mode & 0o022 != 0 && (uid != 0 || mode & 0o1000 == 0) {
        return Err(refuse(format!(
            "refusing group- or world-writable directory. Review sharing first, then if appropriate run chmod go-w '{}'",
            path.to_string_lossy().replace(char::from(39), "'\\''")
        )));
    }
    Ok(())
}

fn existing_ancestors(path: &Path) -> io::Result<bool> {
    let parts = segments(path);
    let mut cursor = PathBuf::from("/");
    for part in &parts[..parts.len().saturating_sub(1)] {
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    if allowed_system_alias(&cursor, &meta) {
                        continue;
                    }
                    return Err(refuse(format!(
                        "refusing symlink ancestor {}",
                        cursor.display()
                    )));
                }
                check_directory(&cursor, &meta)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

fn ensure_parents(path: &Path, created_dirs: &mut Vec<PathBuf>) -> io::Result<()> {
    let parts = segments(path);
    let mut cursor = PathBuf::from("/");
    for part in &parts[..parts.len().saturating_sub(1)] {
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    if allowed_system_alias(&cursor, &meta) {
                        continue;
                    }
                    return Err(refuse(format!(
                        "refusing symlink ancestor {}",
                        cursor.display()
                    )));
                }
                check_directory(&cursor, &meta)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match DirBuilder::new().mode(NEW_DIR_MODE).create(&cursor) {
                    Ok(()) => {
                        created_dirs.push(cursor.clone());
                        let meta = fs::symlink_metadata(&cursor)?;
                        check_directory(&cursor, &meta)?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&cursor)?;
                        if meta.file_type().is_symlink() {
                            return Err(refuse(format!(
                                "refusing symlink ancestor {}",
                                cursor.display()
                            )));
                        }
                        check_directory(&cursor, &meta)?;
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn inspect(path: &Path) -> io::Result<(Node, Option<u32>)> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Node::Missing, None)),
        Err(error) => return Err(error),
    };
    if meta.uid() != current_uid() {
        return Err(refuse(format!(
            "refusing foreign-owned path {}",
            path.display()
        )));
    }
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(path)?;
        return Ok((Node::Link(target), None));
    }
    if !file_type.is_file() {
        return Err(refuse(format!(
            "refusing non-regular path {}",
            path.display()
        )));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.uid() != current_uid() {
        return Err(refuse(format!("refusing unsafe file {}", path.display())));
    }
    if opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(refuse(format!(
            "path changed while opening {}",
            path.display()
        )));
    }
    let mode = opened.mode() & 0o777;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((Node::File(bytes), Some(mode)))
}

pub fn read(path: &Path) -> io::Result<Node> {
    let path = normalized(path)?;
    if !existing_ancestors(&path)? {
        return Ok(Node::Missing);
    }
    inspect(&path).map(|(node, _)| node)
}

fn validate_after(node: &Node) -> io::Result<()> {
    match node {
        Node::Missing | Node::File(_) => Ok(()),
        Node::Link(target) => {
            let bytes = target.as_os_str().as_bytes();
            if bytes.is_empty() {
                return Err(invalid_input("symlink target must not be empty"));
            }
            if bytes.contains(&0) {
                return Err(invalid_input("symlink target must not contain NUL"));
            }
            Ok(())
        }
    }
}

#[derive(Clone)]
struct Prepared {
    path: PathBuf,
    before: Node,
    after: Node,
    before_mode: Option<u32>,
}

fn expected_state_error(path: &Path, before: &Node, actual: &Node) -> io::Error {
    match (before, actual) {
        (Node::Missing, _) => io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("refusing to clobber existing path {}", path.display()),
        ),
        (_, Node::Missing) => io::Error::new(
            io::ErrorKind::NotFound,
            format!("expected path is missing {}", path.display()),
        ),
        _ => io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "path does not match expected before state {}",
                path.display()
            ),
        ),
    }
}

fn prepare(changes: &[Change]) -> io::Result<Vec<Prepared>> {
    let mut seen = HashSet::new();
    let mut prepared = Vec::with_capacity(changes.len());
    for change in changes {
        let path = normalized(&change.path)?;
        validate_after(&change.after)?;
        if !seen.insert(path.clone()) {
            return Err(invalid_input(format!(
                "duplicate change path {}",
                path.display()
            )));
        }
        let (actual, mode) = if existing_ancestors(&path)? {
            inspect(&path)?
        } else {
            (Node::Missing, None)
        };
        if actual != change.before {
            return Err(expected_state_error(&path, &change.before, &actual));
        }
        prepared.push(Prepared {
            path,
            before: change.before.clone(),
            after: change.after.clone(),
            before_mode: mode,
        });
    }
    Ok(prepared)
}

fn temp_sibling(parent: &Path, kind: &str) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".puffkip.changes.{}.{}.{}.tmp",
        std::process::id(),
        kind,
        counter
    ))
}

fn create_temp_file(parent: &Path, bytes: &[u8], mode: u32) -> io::Result<PathBuf> {
    let mut created = None;
    for _ in 0..TEMP_ATTEMPTS {
        let candidate = temp_sibling(parent, "file");
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(NEW_FILE_MODE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&candidate)
        {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let Some((temp, mut file)) = created else {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve a temporary file",
        ));
    };
    let write_result = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(mode)))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

fn replace_file(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_input("target path has no parent"))?;
    let temp = create_temp_file(parent, bytes, mode)?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn create_file_no_clobber(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_input("target path has no parent"))?;
    let temp = create_temp_file(parent, bytes, mode)?;
    if let Err(error) = fs::hard_link(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    let _ = fs::remove_file(&temp);
    Ok(())
}

fn replace_link(path: &Path, target: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_input("target path has no parent"))?;
    let mut created = None;
    for _ in 0..TEMP_ATTEMPTS {
        let candidate = temp_sibling(parent, "link");
        match symlink(target, &candidate) {
            Ok(()) => {
                created = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let Some(temp) = created else {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve a temporary symlink",
        ));
    };
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn apply_change(change: &Prepared, current_mode: Option<u32>) -> io::Result<()> {
    match &change.after {
        Node::Missing => fs::remove_file(&change.path),
        Node::File(bytes) => {
            let mode = current_mode.unwrap_or(NEW_FILE_MODE);
            if matches!(&change.before, Node::Missing) {
                create_file_no_clobber(&change.path, bytes, mode)
            } else {
                replace_file(&change.path, bytes, mode)
            }
        }
        Node::Link(target) => {
            if matches!(&change.before, Node::Missing) {
                symlink(target, &change.path)
            } else {
                replace_link(&change.path, target)
            }
        }
    }
}

fn restore_before(change: &Prepared) -> io::Result<()> {
    match &change.before {
        Node::Missing => match fs::symlink_metadata(&change.path) {
            Ok(meta) => {
                let is_file = meta.is_file();
                let is_link = meta.file_type().is_symlink();
                if meta.uid() != current_uid() || (!is_file && !is_link) {
                    return Err(refuse(format!(
                        "refusing to remove unexpected path during rollback {}",
                        change.path.display()
                    )));
                }
                fs::remove_file(&change.path)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        },
        Node::File(bytes) => {
            let mode = change.before_mode.unwrap_or(NEW_FILE_MODE);
            replace_file(&change.path, bytes, mode)
        }
        Node::Link(target) => replace_link(&change.path, target),
    }
}

fn rollback(applied: &[Prepared], created_dirs: &[PathBuf]) -> Option<io::Error> {
    let mut first_error = None;
    for change in applied.iter().rev() {
        if let Err(error) = restore_before(change)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    for dir in created_dirs.iter().rev() {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    first_error
}

fn apply_all<F>(
    prepared: &[Prepared],
    inject: &mut F,
    created_dirs: &mut Vec<PathBuf>,
    applied: &mut Vec<Prepared>,
) -> io::Result<()>
where
    F: FnMut(usize, &Path) -> io::Result<()>,
{
    for (index, change) in prepared.iter().enumerate() {
        if change.before == change.after {
            continue;
        }
        ensure_parents(&change.path, created_dirs)?;
        inject(index, &change.path)?;
        let (actual, current_mode) = inspect(&change.path)?;
        if actual != change.before {
            return Err(expected_state_error(&change.path, &change.before, &actual));
        }
        apply_change(change, current_mode)?;
        applied.push(change.clone());
    }
    Ok(())
}

fn commit_with<F>(changes: &[Change], mut inject: F) -> io::Result<()>
where
    F: FnMut(usize, &Path) -> io::Result<()>,
{
    let prepared = prepare(changes)?;
    let mut created_dirs = Vec::new();
    let mut applied = Vec::new();
    if let Err(error) = apply_all(&prepared, &mut inject, &mut created_dirs, &mut applied) {
        let message = error.to_string();
        let kind = error.kind();
        return Err(match rollback(&applied, &created_dirs) {
            Some(rollback_error) => io::Error::new(
                kind,
                format!("{message}; rollback failed: {rollback_error}"),
            ),
            None => error,
        });
    }
    Ok(())
}

pub fn commit(changes: &[Change]) -> io::Result<()> {
    commit_with(changes, |_, _| Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &[u8], mode: u32) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn change(path: &Path, before: Node, after: Node) -> Change {
        Change {
            path: path.to_path_buf(),
            before,
            after,
        }
    }

    #[test]
    fn reads_nodes_without_following_and_validates_paths() {
        let temp = tempfile::tempdir().unwrap();
        let nested_dir = temp.path().join("nested");
        let nested = nested_dir.join("file.txt");
        assert_eq!(read(&nested).unwrap(), Node::Missing);

        fs::create_dir(&nested_dir).unwrap();
        write_file(&nested, b"hello", 0o640);
        assert_eq!(read(&nested).unwrap(), Node::File(b"hello".to_vec()));

        let link = temp.path().join("link");
        symlink(Path::new("nested/file.txt"), &link).unwrap();
        assert_eq!(
            read(&link).unwrap(),
            Node::Link(PathBuf::from("nested/file.txt"))
        );

        let dangling = temp.path().join("dangling");
        symlink(Path::new("missing-target"), &dangling).unwrap();
        assert_eq!(
            read(&dangling).unwrap(),
            Node::Link(PathBuf::from("missing-target"))
        );

        let outside = tempfile::tempdir().unwrap();
        write_file(&outside.path().join("file"), b"outside", 0o600);
        let escaped = temp.path().join("escaped");
        symlink(outside.path(), &escaped).unwrap();
        assert_eq!(
            read(&escaped.join("file")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        assert!(read(Path::new("relative")).is_err());
        assert!(read(Path::new("/")).is_err());
        assert!(read(&nested_dir.join("..").join("nested/file.txt")).is_err());
        assert!(read(&nested_dir.join("file.txt/")).is_err());
        assert!(read(&nested_dir.join("missing/../file.txt")).is_err());
    }

    #[test]
    fn commit_creates_parents_preserves_mode_and_handles_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("new").join("deep").join("file");
        commit(&[change(&nested, Node::Missing, Node::File(b"one".to_vec()))]).unwrap();
        assert_eq!(read(&nested).unwrap(), Node::File(b"one".to_vec()));
        assert_eq!(mode_of(&nested), 0o600);
        assert_eq!(mode_of(&temp.path().join("new")), 0o700);
        assert_eq!(mode_of(&temp.path().join("new/deep")), 0o700);

        let existing = temp.path().join("existing");
        write_file(&existing, b"old", 0o640);
        commit(&[change(
            &existing,
            Node::File(b"old".to_vec()),
            Node::File(b"new".to_vec()),
        )])
        .unwrap();
        assert_eq!(read(&existing).unwrap(), Node::File(b"new".to_vec()));
        assert_eq!(mode_of(&existing), 0o640);

        let target = temp.path().join("target");
        write_file(&target, b"keep", 0o600);
        let link_path = temp.path().join("alias");
        commit(&[change(
            &link_path,
            Node::Missing,
            Node::Link(PathBuf::from("target")),
        )])
        .unwrap();
        assert_eq!(
            read(&link_path).unwrap(),
            Node::Link(PathBuf::from("target"))
        );
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        commit(&[change(
            &link_path,
            Node::Link(PathBuf::from("target")),
            Node::File(b"replacement".to_vec()),
        )])
        .unwrap();
        assert_eq!(
            read(&link_path).unwrap(),
            Node::File(b"replacement".to_vec())
        );
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        let second_link = temp.path().join("alias2");
        symlink(&target, &second_link).unwrap();
        commit(&[change(
            &second_link,
            Node::Link(target.clone()),
            Node::Missing,
        )])
        .unwrap();
        assert_eq!(read(&second_link).unwrap(), Node::Missing);
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        let third_link = temp.path().join("alias3");
        write_file(&third_link, b"before", 0o640);
        commit(&[change(
            &third_link,
            Node::File(b"before".to_vec()),
            Node::Link(target.clone()),
        )])
        .unwrap();
        assert_eq!(read(&third_link).unwrap(), Node::Link(target.clone()));
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        let leftovers: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn commit_rejects_unsafe_paths_states_and_ancestors_without_changes() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("existing");
        write_file(&existing, b"data", 0o640);

        for path in [
            PathBuf::from("relative"),
            temp.path().join("a").join("..").join("b"),
            temp.path().join("trailing/"),
            PathBuf::from("/"),
        ] {
            assert!(commit(&[change(&path, Node::Missing, Node::File(vec![1]))]).is_err());
        }

        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("file");
        write_file(&outside_file, b"outside", 0o600);
        let escaped = temp.path().join("escaped");
        symlink(outside.path(), &escaped).unwrap();
        let visit = escaped.join("file");
        let error = commit(&[change(
            &visit,
            Node::File(b"outside".to_vec()),
            Node::File(b"changed".to_vec()),
        )])
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&outside_file).unwrap(), b"outside");

        let writable = temp.path().join("writable");
        fs::create_dir(&writable).unwrap();
        fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            commit(&[change(
                &writable.join("file"),
                Node::Missing,
                Node::File(b"x".to_vec()),
            )])
            .is_err()
        );
        assert!(read(&writable.join("file")).is_err());
        assert!(!writable.join("file").exists());

        let blocker = temp.path().join("blocker");
        write_file(&blocker, b"x", 0o600);
        assert!(
            commit(&[change(
                &blocker.join("child"),
                Node::Missing,
                Node::File(b"x".to_vec()),
            )])
            .is_err()
        );

        let directory = temp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        assert!(commit(&[change(&directory, Node::Missing, Node::File(b"x".to_vec()))]).is_err());
        assert!(fs::symlink_metadata(&directory).unwrap().is_dir());

        let clobber =
            commit(&[change(&existing, Node::Missing, Node::File(b"x".to_vec()))]).unwrap_err();
        assert_eq!(clobber.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&existing).unwrap(), b"data");
        assert!(
            commit(&[change(
                &existing,
                Node::File(b"wrong".to_vec()),
                Node::File(b"x".to_vec())
            )])
            .is_err()
        );
        assert!(
            commit(&[change(
                &temp.path().join("absent"),
                Node::File(b"x".to_vec()),
                Node::File(b"y".to_vec())
            )])
            .is_err()
        );
        assert!(
            commit(&[change(
                &existing,
                Node::Link(PathBuf::from("x")),
                Node::Missing
            )])
            .is_err()
        );
        assert_eq!(fs::read(&existing).unwrap(), b"data");
        assert_eq!(mode_of(&existing), 0o640);

        assert!(
            commit(&[
                change(
                    &existing,
                    Node::File(b"data".to_vec()),
                    Node::File(b"a".to_vec())
                ),
                change(
                    &existing,
                    Node::File(b"data".to_vec()),
                    Node::File(b"b".to_vec())
                ),
            ])
            .is_err()
        );
        assert_eq!(fs::read(&existing).unwrap(), b"data");

        let first = temp.path().join("first");
        assert!(
            commit(&[
                change(&first, Node::Missing, Node::File(b"first".to_vec())),
                change(
                    &existing,
                    Node::File(b"wrong".to_vec()),
                    Node::File(b"x".to_vec())
                ),
            ])
            .is_err()
        );
        assert_eq!(read(&first).unwrap(), Node::Missing);

        let bad_link = temp.path().join("badlink");
        assert!(commit(&[change(&bad_link, Node::Missing, Node::Link(PathBuf::new()))]).is_err());
        assert_eq!(read(&bad_link).unwrap(), Node::Missing);
    }

    #[test]
    fn injected_failure_rolls_back_files_links_and_created_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("existing");
        write_file(&existing, b"old", 0o640);
        let link = temp.path().join("link");
        symlink(Path::new("existing"), &link).unwrap();
        let new_file = temp.path().join("newdir").join("sub").join("file");
        let changes = [
            change(
                &existing,
                Node::File(b"old".to_vec()),
                Node::File(b"updated".to_vec()),
            ),
            change(
                &link,
                Node::Link(PathBuf::from("existing")),
                Node::File(b"linked-new".to_vec()),
            ),
            change(&new_file, Node::Missing, Node::File(b"created".to_vec())),
        ];
        let result = commit_with(&changes, |index, _| {
            if index == 2 {
                Err(io::Error::other("injected failure"))
            } else {
                Ok(())
            }
        });
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("injected failure"));
        assert_eq!(read(&existing).unwrap(), Node::File(b"old".to_vec()));
        assert_eq!(mode_of(&existing), 0o640);
        assert_eq!(read(&link).unwrap(), Node::Link(PathBuf::from("existing")));
        assert_eq!(read(&new_file).unwrap(), Node::Missing);
        assert!(!temp.path().join("newdir").exists());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn injected_failure_before_apply_removes_created_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("first").join("second").join("file");
        let changes = [change(&nested, Node::Missing, Node::File(b"data".to_vec()))];
        let result = commit_with(&changes, |_, _| Err(io::Error::other("first failure")));
        assert!(result.is_err());
        assert_eq!(read(&nested).unwrap(), Node::Missing);
        assert!(!temp.path().join("first").exists());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn injected_failure_restores_removed_file_and_mode() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("existing");
        write_file(&existing, b"keep", 0o604);
        let next = temp.path().join("next");
        let changes = [
            change(&existing, Node::File(b"keep".to_vec()), Node::Missing),
            change(&next, Node::Missing, Node::File(b"new".to_vec())),
        ];
        let result = commit_with(&changes, |index, _| {
            if index == 1 {
                Err(io::Error::other("stop"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(read(&existing).unwrap(), Node::File(b"keep".to_vec()));
        assert_eq!(mode_of(&existing), 0o604);
        assert_eq!(read(&next).unwrap(), Node::Missing);
    }

    #[test]
    fn raced_changes_are_not_clobbered() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("raced");
        let changes = [change(&path, Node::Missing, Node::File(b"ours".to_vec()))];
        let result = commit_with(&changes, |_, target| {
            fs::write(target, b"theirs")?;
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"theirs");

        let raced_existing = temp.path().join("raced-existing");
        write_file(&raced_existing, b"original", 0o640);
        let changes = [change(
            &raced_existing,
            Node::File(b"original".to_vec()),
            Node::File(b"ours".to_vec()),
        )];
        let result = commit_with(&changes, |_, target| {
            fs::write(target, b"concurrent")?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&raced_existing).unwrap(), b"concurrent");
        assert_eq!(mode_of(&raced_existing), 0o640);
    }

    #[test]
    fn allows_macos_system_temp_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        commit(&[change(&path, Node::Missing, Node::File(b"ok".to_vec()))]).unwrap();
        assert_eq!(read(&path).unwrap(), Node::File(b"ok".to_vec()));

        #[cfg(target_os = "macos")]
        {
            if fs::symlink_metadata("/tmp").is_ok_and(|meta| meta.file_type().is_symlink()) {
                let temp = tempfile::tempdir_in("/tmp").unwrap();
                let path = temp.path().join("alias-file");
                commit(&[change(&path, Node::Missing, Node::File(b"tmp".to_vec()))]).unwrap();
                assert_eq!(read(&path).unwrap(), Node::File(b"tmp".to_vec()));
            }
            if fs::symlink_metadata("/var").is_ok_and(|meta| meta.file_type().is_symlink()) {
                let temp = tempfile::tempdir_in("/var/tmp").unwrap();
                let path = temp.path().join("alias-file");
                commit(&[change(&path, Node::Missing, Node::File(b"var".to_vec()))]).unwrap();
                assert_eq!(read(&path).unwrap(), Node::File(b"var".to_vec()));
            }
        }
    }
}
