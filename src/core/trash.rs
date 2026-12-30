//! The system trash. The only module that touches the `trash` crate, so it can be replaced.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Enough to find the item in the trash again.
#[derive(Clone, Debug)]
pub struct Trashed {
    pub original: PathBuf,
    #[cfg(not(target_os = "macos"))]
    at: i64,
}

pub fn delete(path: &Path) -> io::Result<Trashed> {
    let original = resolve_parent(path)?;
    trash::delete(path).map_err(io::Error::other)?;
    Ok(Trashed {
        original,
        #[cfg(not(target_os = "macos"))]
        at: now(),
    })
}

/// The trash records where the parent really is, with links and short names resolved.
fn resolve_parent(path: &Path) -> io::Result<PathBuf> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "can't move this to the trash",
        ));
    };
    Ok(parent.canonicalize()?.join(name))
}

#[cfg(not(target_os = "macos"))]
fn now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// Puts the item back. Fails if something else has taken its place.
#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
pub fn restore(item: &Trashed) -> io::Result<()> {
    let wanted = comparable(&item.original);
    let found = trash::os_limited::list()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|candidate| comparable(&candidate.original_path()) == wanted)
        // The same path may have been trashed before.
        .min_by_key(|candidate| candidate.time_deleted.abs_diff(item.at))
        .filter(|candidate| candidate.time_deleted.abs_diff(item.at) <= 5);
    let Some(found) = found else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no longer in the trash",
        ));
    };
    trash::os_limited::restore_all([found]).map_err(io::Error::other)
}

#[cfg(target_os = "macos")]
pub fn restore(_: &Trashed) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "use Put Back in the Finder's trash",
    ))
}

#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !cfg!(windows) {
        return text.into_owned();
    }
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    text.to_lowercase()
}
