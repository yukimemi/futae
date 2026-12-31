//! Whether a path still leads to the directory it led to before.
//!
//! Between a listing and a rename, or a rename and its undo, another program can put a different
//! directory or link in the place of one. Files with the names of the old ones would then be
//! renamed by mistake.
//!
//! Only directories and links are told apart. Many programs save a file by replacing it, which
//! must not keep its rename from being undone. Where the file system doesn't number them, paths
//! have to do.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

/// The volume, and the number of the directory or link on it.
pub type Number = (u64, u128);

/// Those moved to another file system have a new number there, and another one once back: the
/// number each was copied to. Only a chain of them leads from an old number to the current one,
/// so whatever takes the place of the copy later is still another directory.
static WENT: LazyLock<Mutex<HashMap<Number, Number>>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Of the directory that `path` leads to, through links.
pub fn of_dir(path: &Path) -> Option<Number> {
    number(path, true)
}

/// Of a file, directory or link itself.
pub fn of_any(path: &Path) -> Option<Number> {
    number(path, false)
}

/// When a file itself last changed, its contents or anything about it. Unlike the time it was
/// modified, programs don't set this one back.
#[cfg(unix)]
pub fn changed_at(path: &Path) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path).ok()?;
    Some(i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec()))
}

#[cfg(windows)]
pub fn changed_at(path: &Path) -> Option<i128> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FileBasicInfo, GetFileInformationByHandleEx,
        },
    };

    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(super::ops::extended(path))
        .ok()?;
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle is open during the call, and the buffer is a `FILE_BASIC_INFO` of that size.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&raw mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .ok()?;
    Some(info.ChangeTime.into())
}

/// Of a directory or link itself. A file has none.
pub fn of_item(path: &Path) -> Option<Number> {
    let metadata = fs::symlink_metadata(path).ok()?;
    (metadata.is_dir() || metadata.is_symlink())
        .then(|| number(path, false))
        .flatten()
}

#[cfg(unix)]
fn number(path: &Path, follow: bool) -> Option<Number> {
    use std::os::unix::fs::MetadataExt;
    let metadata = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    };
    let metadata = metadata.ok()?;
    Some((metadata.dev(), metadata.ino().into()))
}

#[cfg(windows)]
fn number(path: &Path, follow: bool) -> Option<Number> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo,
            GetFileInformationByHandleEx,
        },
    };

    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    // No access is needed to ask for the number, and so none can be denied.
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags.0)
        .open(super::ops::extended(path))
        .ok()?;
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the handle is open during the call, and the buffer is a `FILE_ID_INFO` of that size.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .ok()?;
    let id = u128::from_le_bytes(info.FileId.Identifier);
    // What file systems without such numbers answer.
    (id != 0 && id != u128::MAX && id != u64::MAX.into()).then_some((info.VolumeSerialNumber, id))
}

/// Fails if `dir` leads to another directory than the one with the number `before`.
pub fn check_dir(dir: &Path, before: Option<Number>) -> io::Result<()> {
    check(dir, before, of_dir(dir))
}

/// The same for a directory or link itself. A file in its place is another one too.
pub fn check_item(path: &Path, before: Option<Number>) -> io::Result<()> {
    if before.is_some() && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(replaced(path));
    }
    check(path, before, of_item(path))
}

fn check(path: &Path, before: Option<Number>, now: Option<Number>) -> io::Result<()> {
    match (before, now) {
        (Some(before), Some(now)) if !went_to(before, now) => Err(replaced(path)),
        _ => Ok(()),
    }
}

fn went_to(mut number: Number, now: Number) -> bool {
    let went = lock(&WENT);
    // Each step is a copy made later, so a chain is never longer than the map.
    for _ in 0..=went.len() {
        if number == now {
            return true;
        }
        match went.get(&number) {
            Some(&next) => number = next,
            None => return false,
        }
    }
    false
}

fn replaced(path: &Path) -> io::Error {
    io::Error::other(format!("{} was replaced by another one", path.display()))
}

/// Directories and links were moved to another file system by copying them: pairs of the old
/// number and that of the copy.
pub fn left(copies: impl IntoIterator<Item = (Number, Number)>) {
    lock(&WENT).extend(copies);
}

/// The directories an operation is about, as they were when what is in them was listed for the
/// user.
#[derive(Clone, Debug, Default)]
pub struct Known(HashMap<PathBuf, Number>);

impl Known {
    pub fn add(&mut self, dir: &Path, number: Option<Number>) {
        if let Some(number) = number
            && !self.0.contains_key(dir)
        {
            self.0.insert(dir.to_path_buf(), number);
        }
    }

    pub fn check(&self, dir: &Path) -> io::Result<()> {
        check_dir(dir, self.0.get(dir).copied())
    }

    pub fn check_all(&self) -> io::Result<()> {
        self.0
            .iter()
            .try_for_each(|(dir, &number)| check_dir(dir, Some(number)))
    }
}
