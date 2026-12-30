//! Directories reached with one letter: the ones in the config, and the ones set with a key.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use super::expand_path;

/// TOML keys are strings.
type Table = BTreeMap<String, PathBuf>;

pub struct Bookmarks {
    configured: BTreeMap<char, PathBuf>,
    set: BTreeMap<char, PathBuf>,
    /// Kept in memory only without one.
    file: Option<PathBuf>,
}

impl Bookmarks {
    pub fn new(configured: &BTreeMap<char, String>, file: Option<PathBuf>) -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        let configured = configured
            .iter()
            .map(|(&key, path)| (key, expand_path(path, &home)))
            .collect();
        Self {
            configured,
            set: BTreeMap::new(),
            file,
        }
    }

    pub fn default_file() -> Option<PathBuf> {
        Some(dirs::data_local_dir()?.join("futae").join("bookmarks.toml"))
    }

    /// Reads the file again: another window may have changed it.
    pub fn reload(&mut self) -> Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let context = || format!("reading {}", file.display());
        let table: Table = match fs::read_to_string(file) {
            Ok(text) => toml::from_str(&text).with_context(context)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Table::new(),
            Err(error) => return Err(error).with_context(context),
        };
        self.set = table
            .into_iter()
            .filter_map(|(key, path)| Some((key.parse().ok()?, path)))
            .collect();
        Ok(())
    }

    /// The ones set with a key win over the ones in the config.
    pub fn get(&self, key: char) -> Option<&Path> {
        let path = self.set.get(&key).or_else(|| self.configured.get(&key));
        path.map(PathBuf::as_path)
    }

    pub fn all(&self) -> BTreeMap<char, &Path> {
        self.configured
            .iter()
            .chain(&self.set)
            .map(|(&key, path)| (key, path.as_path()))
            .collect()
    }

    pub fn set(&mut self, key: char, path: PathBuf) -> Result<()> {
        // An unreadable file is reported and left alone, not replaced.
        self.reload()?;
        self.set.insert(key, path);
        self.save()
    }

    pub fn remove(&mut self, key: char) -> Result<()> {
        self.reload()?;
        if self.set.remove(&key).is_none() {
            if self.configured.contains_key(&key) {
                bail!("bookmark {key} is set in the config file");
            }
            bail!("no bookmark {key}");
        }
        self.save()
    }

    fn save(&self) -> Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let write = || -> Result<()> {
            let table: Table = self
                .set
                .iter()
                .map(|(key, path)| (key.to_string(), path.clone()))
                .collect();
            fs::create_dir_all(file.parent().context("no parent directory")?)?;
            let partial = file.with_extension("toml.tmp");
            fs::write(&partial, toml::to_string(&table)?)?;
            Ok(fs::rename(&partial, file)?)
        };
        write().with_context(|| format!("writing {}", file.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(file: &Path) -> Bookmarks {
        let configured = BTreeMap::from([('d', "/dotfiles".to_string())]);
        Bookmarks::new(&configured, Some(file.into()))
    }

    #[test]
    fn windows_share_the_file_and_the_config_shows_through() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("futae").join("bookmarks.toml");
        let (mut a, mut b) = (open(&file), open(&file));
        let configured = a.get('d').unwrap().to_path_buf();
        a.set('x', "/資料".into()).unwrap();
        b.set('d', "/other".into()).unwrap();
        a.reload().unwrap();
        assert_eq!(a.get('x'), Some(Path::new("/資料")));
        assert_eq!(a.get('d'), Some(Path::new("/other")));
        a.remove('d').unwrap();
        assert_eq!(a.get('d'), Some(&*configured));
        assert!(a.remove('d').is_err(), "set in the config");
        assert_eq!(a.all().len(), 2);
    }

    #[test]
    fn a_damaged_file_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bookmarks.toml");
        fs::write(&file, "x = ").unwrap();
        assert!(open(&file).set('a', "/".into()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "x = ");
    }
}
