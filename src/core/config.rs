//! `config.toml`, and the directories remembered between runs.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{keymap::Keymap, pane::SortKey};

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub left: Option<String>,
    pub right: Option<String>,
    pub show_hidden: bool,
    pub sort: SortKey,
    pub confirm_trash: bool,
    pub editor: Vec<String>,
    pub font_family: Option<String>,
    pub font_size: f32,
    pub preview_font_family: Option<String>,
    pub icons: bool,
    pub auto_update: bool,
    pub bookmarks: BTreeMap<char, String>,
    pub keys: BTreeMap<String, String>,
    /// Keys that run a command which prints a path to go to.
    pub pick: BTreeMap<String, String>,
    pub terminal: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            left: None,
            right: None,
            show_hidden: false,
            sort: SortKey::Name,
            confirm_trash: true,
            editor: Vec::new(),
            font_family: None,
            font_size: 14.,
            preview_font_family: None,
            icons: true,
            auto_update: true,
            bookmarks: BTreeMap::new(),
            keys: BTreeMap::new(),
            pick: BTreeMap::new(),
            terminal: Vec::new(),
        }
    }
}

impl Config {
    /// Reads `explicit`, or every config file in the default directory.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit {
            return Self::read(&[path.to_path_buf()])
                .with_context(|| format!("loading {}", path.display()));
        }
        let shared = std::env::home_dir().map(|home| home.join(".config").join("futae"));
        let native = dirs::config_dir().map(|dir| dir.join("futae"));
        let dir = config_dir(shared, native)?.context("no config directory")?;
        Self::load_dir(&dir)
    }

    fn load_dir(dir: &Path) -> Result<Self> {
        match fs::metadata(dir) {
            Ok(metadata) => ensure!(metadata.is_dir(), "{} is not a directory", dir.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("accessing {}", dir.display()));
            }
        }
        let files = teravars::discover_config_files(dir)
            .with_context(|| format!("looking for config files in {}", dir.display()))?;
        Self::read(&files).with_context(|| format!("loading config from {}", dir.display()))
    }

    fn read(files: &[PathBuf]) -> Result<Self> {
        if files.is_empty() {
            return Ok(Self::default());
        }
        let mut engine = teravars::Engine::default();
        let mut table =
            teravars::load_merged(files, &mut engine, &teravars::system_context())?.config;
        table.remove("vars");
        let config: Self = toml::Value::Table(table).try_into()?;
        ensure!(
            (6. ..=72.).contains(&config.font_size),
            "font_size must be between 6 and 72"
        );
        // Reported while loading, not on the first key press.
        config.keymap()?;
        Ok(config)
    }

    pub fn keymap(&self) -> Result<Keymap> {
        Keymap::new(&self.keys, &self.pick)
    }
}

/// `~/.config/futae` wins where it exists, so that dotfiles can be the same on every system.
fn config_dir(shared: Option<PathBuf>, native: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let Some(dir) = shared else {
        return Ok(native);
    };
    match fs::metadata(&dir) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(dir)),
        Ok(_) => Ok(native),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(native),
        Err(error) => Err(error).with_context(|| format!("accessing {}", dir.display())),
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    pub left: Option<PathBuf>,
    pub right: Option<PathBuf>,
}

impl State {
    fn path() -> Option<PathBuf> {
        Some(dirs::data_local_dir()?.join("futae").join("state.toml"))
    }

    /// A missing or damaged state only costs the remembered directories.
    pub fn load() -> Self {
        let text = Self::path().and_then(|path| fs::read_to_string(path).ok());
        text.and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("no data directory")?;
        fs::create_dir_all(path.parent().context("no data directory")?)?;
        fs::write(&path, toml::to_string(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, text).unwrap();
        Config::load(Some(&file))
    }

    #[test]
    fn reads_a_config_and_reports_mistakes() {
        let config = read(
            "sort = 'time'\neditor = ['todoke']\n[bookmarks]\nd = '~/dotfiles'\n[keys]\n'<C-g>' = 'trash'\n",
        )
        .unwrap();
        assert_eq!(
            (config.sort, config.editor.len(), config.confirm_trash),
            (SortKey::Time, 1, true)
        );
        for text in [
            "colour = 1",
            "font_size = 0",
            "[keys]\nx = 'nope'",
            "[bookmarks]\nab = '/'",
            "[pick]\n'<C-p' = 'kiri files'",
            "[keys]\nx = 'trash'\n[pick]\nx = 'kiri files'",
            "[keys]\n'<CR>' = 'trash'\n[pick]\n'<Enter>' = 'kiri files'",
        ] {
            assert!(read(text).is_err(), "{text}");
        }
    }

    #[test]
    fn only_a_missing_config_directory_uses_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("futae");
        assert!(Config::load_dir(&dir).unwrap().auto_update);

        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("config.toml"), "auto_update = false").unwrap();
        assert!(!Config::load_dir(&dir).unwrap().auto_update);

        // An invalid path fails metadata lookup with an error other than NotFound.
        assert!(Config::load_dir(&temp.path().join("invalid\0path")).is_err());
        assert!(Config::load_dir(&dir.join("config.toml")).is_err());
    }

    #[test]
    fn the_shared_config_directory_wins_where_it_exists() {
        let temp = tempfile::tempdir().unwrap();
        let (shared, native) = (temp.path().join("shared"), temp.path().join("native"));
        let pick = || config_dir(Some(shared.clone()), Some(native.clone())).unwrap();
        assert_eq!(pick().as_ref(), Some(&native));
        fs::write(&shared, "").unwrap();
        assert_eq!(pick().as_ref(), Some(&native));
        fs::remove_file(&shared).unwrap();
        fs::create_dir(&shared).unwrap();
        assert_eq!(pick().as_ref(), Some(&shared));
    }

    /// The examples in the README have to load.
    #[test]
    fn readme_examples_are_valid() {
        let readme = include_str!("../../README.md");
        let examples: Vec<_> = readme
            .split("```toml\n")
            .skip(1)
            .map(|rest| read(rest.split("```").next().unwrap()).unwrap())
            .collect();
        let [_, templates, pickers] = &examples[..] else {
            panic!("{} examples", examples.len())
        };
        assert!(templates.bookmarks[&'w'].ends_with("/work"));
        assert!(!templates.bookmarks[&'s'].contains('{'));
        assert!(!pickers.pick.is_empty());
    }
}
