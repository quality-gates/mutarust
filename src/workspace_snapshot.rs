use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const FAST_MTIME_SAFETY_WINDOW: Duration = Duration::from_millis(50);
const INLINE_VERIFY_LIMIT: u64 = 64 * 1024;

pub(crate) struct WorkspaceSnapshot {
    root: PathBuf,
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

impl WorkspaceSnapshot {
    pub(crate) fn capture(root: &Path, skip_top: &[&str]) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        capture_dir(root, root, skip_top, &mut entries)?;
        Ok(Self {
            root: root.to_path_buf(),
            skip_top: skip_top.iter().map(|name| (*name).to_owned()).collect(),
            entries,
        })
    }

    pub(crate) fn restore(&mut self, skip_relative: Option<&Path>) -> Result<bool, String> {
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
        state.present.insert(relative);
        return Ok(());
    }
    verify_snapshot_entry(path, relative, expected, state)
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
        SnapshotEntry::File(file) if file_type.is_file() => {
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
    if metadata.len() != expected.len || metadata.modified().ok() != expected.modified {
        return Ok(true);
    }
    if expected.len <= INLINE_VERIFY_LIMIT && within_mtime_window(expected.modified, now) {
        let current = fs::read(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        return Ok(current != expected.bytes);
    }
    Ok(false)
}

fn within_mtime_window(modified: Option<SystemTime>, now: SystemTime) -> bool {
    modified.is_none_or(|time| {
        now.duration_since(time).is_err_and(|_| true)
            || now
                .duration_since(time)
                .is_ok_and(|age| age < FAST_MTIME_SAFETY_WINDOW)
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
        if skip_relative == Some(relative.as_path()) {
            continue;
        }
        let missing = !present.contains(relative);
        let modified = changed.iter().any(|path| path == relative);
        if !missing && !modified {
            continue;
        }
        write_snapshot_entry(&root.join(relative), entry)?;
        restored_any = true;
    }
    Ok(restored_any)
}

fn write_snapshot_entry(path: &Path, entry: &mut SnapshotEntry) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    match entry {
        SnapshotEntry::Directory => fs::create_dir_all(path)
            .map_err(|error| format!("could not create {}: {error}", path.display())),
        SnapshotEntry::Symlink(target) => create_symlink(target, path).map_err(|error| {
            format!(
                "could not restore symbolic link {}: {error}",
                path.display()
            )
        }),
        SnapshotEntry::File(file) => {
            fs::write(path, &file.bytes)
                .map_err(|error| format!("could not restore {}: {error}", path.display()))?;
            file.modified = fs::symlink_metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok());
            Ok(())
        }
    }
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
    name.to_str()
        .is_some_and(|name| skip_top.iter().any(|skipped| *skipped == name))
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
