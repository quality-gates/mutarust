use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const COARSE_CLOCK_SAFETY_WINDOW: Duration = Duration::from_secs(2);

pub(crate) struct WorkspaceSnapshot {
    root: PathBuf,
    #[cfg(unix)]
    root_id: (u64, u64),
    skip_top: Vec<String>,
    entries: BTreeMap<PathBuf, SnapshotEntry>,
}

enum SnapshotEntry {
    Directory,
    Symlink(PathBuf),
    File(SnapshotFile),
}

struct SnapshotFile {
    bytes: Vec<u8>,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix_meta: UnixFileMeta,
    #[cfg(not(unix))]
    readonly: bool,
}

#[cfg(unix)]
#[derive(Clone, Copy, Eq, PartialEq)]
struct UnixFileMeta {
    dev: u64,
    ino: u64,
    nlink: u64,
    mode: u32,
    ctime: i64,
    ctime_nsec: i64,
}

#[cfg(unix)]
impl UnixFileMeta {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            nlink: metadata.nlink(),
            mode: metadata.mode(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }
}

struct ScanState<'a> {
    root: &'a Path,
    skip_top: &'a [String],
    entries: &'a BTreeMap<PathBuf, SnapshotEntry>,
    skip_relative: Option<&'a Path>,
    now: SystemTime,
    present: BTreeSet<PathBuf>,
    changed: Vec<PathBuf>,
    removed_any: bool,
}

/// Creates a fresh scratch file inside `root` without following any symlinked
/// root, parent directory, target, hard link, or read-only file.
pub(crate) fn create_scratch_file(root: &Path, path: &Path) -> io::Result<fs::File> {
    verify_real_directory(root)?;
    let relative = path.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "path {} escapes scratch root {}",
                path.display(),
                root.display()
            ),
        )
    })?;
    ensure_real_parent_dirs(root, relative)?;
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Writes bytes to a scratch file inside `root` without following any symlinked
/// root, parent directory, symlinked target, hard link, or read-only file.
pub(crate) fn write_scratch_file(root: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = create_scratch_file(root, path)?;
    file.write_all(bytes)
}

fn verify_real_directory(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("scratch root {} is not a real directory", path.display()),
        ));
    }
    Ok(metadata)
}

fn ensure_real_parent_dirs(root: &Path, relative: &Path) -> io::Result<()> {
    let Some(parent) = relative.parent() else {
        return Ok(());
    };
    let mut current = root.to_path_buf();
    for component in parent.components() {
        let Component::Normal(segment) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid scratch path component in {}", relative.display()),
            ));
        };
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                fs::remove_file(&current)?;
                fs::create_dir(&current)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn is_private_regular_file(metadata: &fs::Metadata) -> bool {
    if !metadata.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.nlink() <= 1
    }
    #[cfg(not(unix))]
    {
        true
    }
}

impl WorkspaceSnapshot {
    pub(crate) fn capture(root: &Path, skip_top: &[&str]) -> Result<Self, String> {
        let root_meta = verify_real_directory(root)
            .map_err(|error| format!("could not inspect {}: {error}", root.display()))?;
        let mut entries = BTreeMap::new();
        capture_dir(root, root, skip_top, &mut entries)?;
        Ok(Self {
            root: root.to_path_buf(),
            #[cfg(unix)]
            root_id: (root_meta.dev(), root_meta.ino()),
            skip_top: skip_top.iter().map(|name| (*name).to_owned()).collect(),
            entries,
        })
    }

    pub(crate) fn materialize_into(&self, destination: &Path) -> Result<Self, String> {
        let dest_meta = verify_real_directory(destination)
            .map_err(|error| format!("could not inspect {}: {error}", destination.display()))?;
        let mut entries = BTreeMap::new();
        for (relative, entry) in &self.entries {
            let target = destination.join(relative);
            let cloned = materialize_entry(destination, &target, entry)?;
            entries.insert(relative.clone(), cloned);
        }
        Ok(Self {
            root: destination.to_path_buf(),
            #[cfg(unix)]
            root_id: (dest_meta.dev(), dest_meta.ino()),
            skip_top: self.skip_top.clone(),
            entries,
        })
    }

    pub(crate) fn restore(&mut self, skip_relative: Option<&Path>) -> Result<bool, String> {
        self.verify_root_unchanged()?;
        let mut state = ScanState {
            root: &self.root,
            skip_top: &self.skip_top,
            entries: &self.entries,
            skip_relative,
            now: SystemTime::now(),
            present: BTreeSet::new(),
            changed: Vec::new(),
            removed_any: false,
        };
        scan_dir(&self.root, &mut state)?;
        let ScanState {
            present,
            changed,
            removed_any,
            ..
        } = state;
        let restored_any = restore_entries(
            &self.root,
            &mut self.entries,
            &present,
            &changed,
            skip_relative,
        )?;
        Ok(removed_any || restored_any)
    }

    fn verify_root_unchanged(&self) -> Result<(), String> {
        let meta = verify_real_directory(&self.root)
            .map_err(|error| format!("scratch root {} invalid: {error}", self.root.display()))?;
        #[cfg(unix)]
        if (meta.dev(), meta.ino()) != self.root_id {
            return Err(format!("scratch root {} was replaced", self.root.display()));
        }
        #[cfg(not(unix))]
        let _ = meta;
        Ok(())
    }
}

fn materialize_entry(
    root: &Path,
    path: &Path,
    entry: &SnapshotEntry,
) -> Result<SnapshotEntry, String> {
    match entry {
        SnapshotEntry::Directory => {
            fs::create_dir_all(path)
                .map_err(|error| format!("could not create {}: {error}", path.display()))?;
            Ok(SnapshotEntry::Directory)
        }
        SnapshotEntry::Symlink(target) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
            }
            create_symlink(target, path).map_err(|error| {
                format!("could not create symbolic link {}: {error}", path.display())
            })?;
            Ok(SnapshotEntry::Symlink(target.clone()))
        }
        SnapshotEntry::File(file) => {
            let mut copy = SnapshotFile {
                bytes: file.bytes.clone(),
                len: file.len,
                modified: file.modified,
                #[cfg(unix)]
                unix_meta: file.unix_meta,
                #[cfg(not(unix))]
                readonly: file.readonly,
            };
            restore_snapshot_file(root, path, &mut copy)?;
            Ok(SnapshotEntry::File(copy))
        }
    }
}

fn capture_dir(
    root: &Path,
    directory: &Path,
    skip_top: &[&str],
    entries: &mut BTreeMap<PathBuf, SnapshotEntry>,
) -> Result<(), String> {
    let at_root = directory == root;
    for entry in fs::read_dir(directory)
        .map_err(|error| format!("could not read {}: {error}", directory.display()))?
    {
        let entry = entry.map_err(|error| format!("could not read workspace entry: {error}"))?;
        if at_root && is_skipped_name(&entry.file_name(), skip_top) {
            continue;
        }
        capture_entry(root, &entry.path(), skip_top, entries)?;
    }
    Ok(())
}

fn capture_entry(
    root: &Path,
    path: &Path,
    skip_top: &[&str],
    entries: &mut BTreeMap<PathBuf, SnapshotEntry>,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("path left snapshot root: {}", path.display()))?
        .to_path_buf();
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(path)
            .map_err(|error| format!("could not read symbolic link {}: {error}", path.display()))?;
        entries.insert(relative, SnapshotEntry::Symlink(target));
    } else if file_type.is_dir() {
        entries.insert(relative, SnapshotEntry::Directory);
        capture_dir(root, path, skip_top, entries)?;
    } else if file_type.is_file() {
        let bytes = fs::read(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        entries.insert(
            relative,
            SnapshotEntry::File(SnapshotFile {
                len: metadata.len(),
                modified: metadata.modified().ok(),
                #[cfg(unix)]
                unix_meta: UnixFileMeta::from_metadata(&metadata),
                #[cfg(not(unix))]
                readonly: metadata.permissions().readonly(),
                bytes,
            }),
        );
    }
    Ok(())
}

fn scan_dir(directory: &Path, state: &mut ScanState<'_>) -> Result<(), String> {
    let at_root = directory == state.root;
    for entry in fs::read_dir(directory)
        .map_err(|error| format!("could not read {}: {error}", directory.display()))?
    {
        let entry = entry.map_err(|error| format!("could not read workspace entry: {error}"))?;
        if at_root && is_skipped_owned(&entry.file_name(), state.skip_top) {
            continue;
        }
        scan_entry(&entry.path(), state)?;
    }
    Ok(())
}

fn scan_entry(path: &Path, state: &mut ScanState<'_>) -> Result<(), String> {
    let relative = path
        .strip_prefix(state.root)
        .map_err(|_| format!("path left snapshot root: {}", path.display()))?
        .to_path_buf();
    let Some(expected) = state.entries.get(&relative) else {
        state.removed_any = true;
        return remove_path(path);
    };
    if state.skip_relative == Some(relative.as_path()) {
        return verify_skipped_file(path, relative, expected, state);
    }
    verify_snapshot_entry(path, relative, expected, state)
}

fn verify_skipped_file(
    path: &Path,
    relative: PathBuf,
    expected: &SnapshotEntry,
    state: &mut ScanState<'_>,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
    if let SnapshotEntry::File(file) = expected {
        if is_private_regular_file(&metadata) && permissions_match(&metadata, file) {
            state.present.insert(relative);
            return Ok(());
        }
    }
    state.removed_any = true;
    remove_path(path)
}

fn permissions_match(metadata: &fs::Metadata, expected: &SnapshotFile) -> bool {
    #[cfg(unix)]
    {
        metadata.mode() == expected.unix_meta.mode
    }
    #[cfg(not(unix))]
    {
        metadata.permissions().readonly() == expected.readonly
    }
}

fn verify_snapshot_entry(
    path: &Path,
    relative: PathBuf,
    expected: &SnapshotEntry,
    state: &mut ScanState<'_>,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
    let file_type = metadata.file_type();
    match expected {
        SnapshotEntry::Directory if file_type.is_dir() => {
            state.present.insert(relative);
            scan_dir(path, state)
        }
        SnapshotEntry::Symlink(target) if file_type.is_symlink() => {
            verify_snapshot_symlink(path, relative, target, state)
        }
        SnapshotEntry::File(file) if is_private_regular_file(&metadata) => {
            state.present.insert(relative.clone());
            if file_needs_restore(path, &metadata, file, state.now)? {
                state.changed.push(relative);
            }
            Ok(())
        }
        _ => {
            state.removed_any = true;
            remove_path(path)
        }
    }
}

fn verify_snapshot_symlink(
    path: &Path,
    relative: PathBuf,
    expected_target: &Path,
    state: &mut ScanState<'_>,
) -> Result<(), String> {
    let current = fs::read_link(path)
        .map_err(|error| format!("could not read symbolic link {}: {error}", path.display()))?;
    if current == expected_target {
        state.present.insert(relative);
        Ok(())
    } else {
        state.removed_any = true;
        remove_path(path)
    }
}

fn file_needs_restore(
    path: &Path,
    metadata: &fs::Metadata,
    expected: &SnapshotFile,
    now: SystemTime,
) -> Result<bool, String> {
    if metadata.len() != expected.len
        || metadata.modified().ok() != expected.modified
        || !permissions_match(metadata, expected)
    {
        return Ok(true);
    }
    #[cfg(unix)]
    if UnixFileMeta::from_metadata(metadata) != expected.unix_meta {
        return Ok(true);
    }
    if within_safety_window(expected.modified, now) || !cfg!(unix) {
        let current = fs::read(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        return Ok(current != expected.bytes);
    }
    Ok(false)
}

fn within_safety_window(modified: Option<SystemTime>, now: SystemTime) -> bool {
    modified.is_none_or(|time| {
        now.duration_since(time).is_err_and(|_| true)
            || now
                .duration_since(time)
                .is_ok_and(|age| age < COARSE_CLOCK_SAFETY_WINDOW)
    })
}

fn restore_entries(
    root: &Path,
    entries: &mut BTreeMap<PathBuf, SnapshotEntry>,
    present: &BTreeSet<PathBuf>,
    changed: &[PathBuf],
    skip_relative: Option<&Path>,
) -> Result<bool, String> {
    let mut restored_any = false;
    for (relative, entry) in entries.iter_mut() {
        if skip_relative == Some(relative.as_path()) && present.contains(relative) {
            continue;
        }
        let missing = !present.contains(relative);
        let modified = changed.iter().any(|path| path == relative);
        if !missing && !modified {
            continue;
        }
        write_snapshot_entry(root, &root.join(relative), entry)?;
        restored_any = true;
    }
    Ok(restored_any)
}

fn write_snapshot_entry(root: &Path, path: &Path, entry: &mut SnapshotEntry) -> Result<(), String> {
    match entry {
        SnapshotEntry::Directory => fs::create_dir_all(path)
            .map_err(|error| format!("could not create {}: {error}", path.display())),
        SnapshotEntry::Symlink(target) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
            }
            create_symlink(target, path).map_err(|error| {
                format!(
                    "could not restore symbolic link {}: {error}",
                    path.display()
                )
            })
        }
        SnapshotEntry::File(file) => restore_snapshot_file(root, path, file),
    }
}

fn restore_snapshot_file(root: &Path, path: &Path, file: &mut SnapshotFile) -> Result<(), String> {
    write_scratch_file(root, path, &file.bytes)
        .map_err(|error| format!("could not restore {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        let permissions = fs::Permissions::from_mode(file.unix_meta.mode);
        fs::set_permissions(path, permissions).map_err(|error| {
            format!(
                "could not restore permissions on {}: {error}",
                path.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    if file.readonly {
        if let Ok(mut permissions) = fs::symlink_metadata(path).map(|m| m.permissions()) {
            permissions.set_readonly(true);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        file.modified = meta.modified().ok();
        #[cfg(unix)]
        {
            file.unix_meta = UnixFileMeta::from_metadata(&meta);
        }
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
    let result = if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|error| format!("could not remove {}: {error}", path.display()))
}

fn is_skipped_name(name: &std::ffi::OsStr, skip_top: &[&str]) -> bool {
    name.to_str().is_some_and(|name| skip_top.contains(&name))
}

fn is_skipped_owned(name: &std::ffi::OsStr, skip_top: &[String]) -> bool {
    name.to_str()
        .is_some_and(|name| skip_top.iter().any(|skipped| skipped == name))
}

#[cfg(unix)]
fn create_symlink(target: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, destination)
}

#[cfg(windows)]
fn create_symlink(target: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let absolute = if target.is_absolute() {
        target.to_path_buf()
    } else {
        destination
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(target)
    };
    if absolute.is_dir() {
        symlink_dir(target, destination)
    } else {
        symlink_file(target, destination)
    }
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_target: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symbolic links are not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::{WorkspaceSnapshot, write_scratch_file};
    use std::fs;
    use std::path::Path;

    #[cfg(unix)]
    #[test]
    fn restore_and_write_never_follow_symlinks_or_hardlinks_and_keep_mode() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("unix time")
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "mutarust-snapshot-test-{}-{unique}",
            std::process::id()
        ));
        let scratch = base.join("scratch");
        let outside_dir = base.join("outside-dir");
        let outside = outside_dir.join("lib.rs");
        fs::create_dir_all(scratch.join("src")).expect("create scratch");
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        fs::write(&outside, b"user-source").expect("write outside");

        let script = scratch.join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho ok\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod script");

        let target = scratch.join("src").join("lib.rs");
        fs::write(&target, b"pub fn a() {}\n").expect("write target");

        let mut snapshot = WorkspaceSnapshot::capture(&scratch, &[]).expect("capture");

        // Replace target with symlink to outside file while target is skipped.
        fs::remove_file(&target).expect("rm target");
        symlink(&outside, &target).expect("symlink target to outside");
        assert!(
            snapshot
                .restore(Some(Path::new("src/lib.rs")))
                .expect("restore skipped symlink")
        );
        write_scratch_file(&scratch, &target, b"mutated").expect("write scratch target");
        assert_eq!(fs::read(&outside).expect("read outside"), b"user-source");

        // Replace parent directory with symlink to outside directory.
        fs::remove_dir_all(scratch.join("src")).expect("rm src dir");
        symlink(&outside_dir, scratch.join("src")).expect("symlink parent dir");
        write_scratch_file(&scratch, &target, b"mutated-2").expect("write through parent");
        assert_eq!(fs::read(&outside).expect("read outside"), b"user-source");

        // Replace script with read-only hard link to outside file.
        fs::remove_file(&script).expect("rm script");
        fs::hard_link(&outside, &script).expect("hardlink script to outside");
        assert!(snapshot.restore(None).expect("restore hardlinked script"));
        assert_eq!(fs::read(&outside).expect("read outside"), b"user-source");
        let mode = fs::symlink_metadata(&script)
            .expect("script meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);

        // Make target read-only and verify restore + rewrite succeed.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).expect("chmod ro");
        assert!(snapshot.restore(None).expect("restore readonly target"));
        write_scratch_file(&scratch, &target, b"writable-again").expect("rewrite target");

        // Replace scratch root itself with symlink to outside dir: restore must reject.
        fs::remove_dir_all(&scratch).expect("rm scratch");
        symlink(&outside_dir, &scratch).expect("symlink scratch root");
        assert!(snapshot.restore(None).is_err());
        assert_eq!(fs::read(&outside).expect("read outside"), b"user-source");

        let _ = fs::remove_dir_all(&base);
    }
}
