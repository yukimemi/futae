//! vim-style key sequences: `[count] key...` looked up in a table the config can change.
//!
//! A key is a token: the character it types (`j`, `G`, `:`) or a name in angle brackets
//! (`<C-w>`, `<Tab>`, `<S-F10>`).

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail, ensure};

macro_rules! actions {
    ($($variant:ident $name:literal [$($keys:literal),*] $help:literal;)*) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum Action { $($variant),* }

        impl Action {
            const ALL: &[(Action, &str, &[&str], &str)] =
                &[$((Action::$variant, $name, &[$($keys),*], $help)),*];
        }
    };
}

actions! {
    Down "down" ["j", "<Down>"] "Move down";
    Up "up" ["k", "<Up>"] "Move up";
    HalfPageDown "half-page-down" ["<C-d>"] "Move down half a page";
    HalfPageUp "half-page-up" ["<C-u>"] "Move up half a page";
    PageDown "page-down" ["<C-f>", "<PageDown>"] "Move down a page";
    PageUp "page-up" ["<C-b>", "<PageUp>"] "Move up a page";
    Top "top" ["gg", "<Home>"] "Go to the first row, or to row [count]";
    Bottom "bottom" ["G", "<End>"] "Go to the last row, or to row [count]";
    Parent "parent" ["h", "<Left>", "<Backspace>"] "Close the directory opened with o, or go to the parent directory";
    Enter "enter" ["l", "<Right>", "<Enter>"] "Enter the directory or open the file";
    ToggleDirectory "toggle-directory" ["o"] "Open the directory in place, as a tree, or close it";
    CloseAll "close-all" ["zM"] "Close all directories opened in place";
    SwitchPane "switch-pane" ["<Tab>", "<C-w>w", "<C-w><C-w>", "<C-w>h", "<C-w>l"] "Switch to the other pane";
    SyncOther "sync-other" ["go"] "Show this directory in the other pane";
    SwapPanes "swap-panes" ["<C-w>x"] "Swap the panes";
    Only "only" ["<C-w>o"] "Show only this pane";
    Split "split" ["<C-w>v"] "Show both panes";
    Preview "preview" ["w"] "Show or hide the preview in place of the other pane";
    PreviewDown "preview-down" ["J", "<C-e>"] "Scroll the preview down";
    PreviewUp "preview-up" ["K", "<C-y>"] "Scroll the preview up";
    GotoBookmark "goto-bookmark" ["'"] "List the bookmarks and go to one";
    SetBookmark "set-bookmark" ["m"] "Bookmark this directory with a letter";
    Mark "mark" ["<Space>"] "Mark and move down";
    MarkAll "mark-all" ["<C-a>"] "Mark everything";
    Visual "visual" ["v"] "Start or end a range";
    Escape "escape" ["<Esc>"] "Leave the range, then clear the marks";
    Yank "yank" ["yy"] "Copy the files, to be pasted with p";
    Cut "cut" ["dd"] "Cut the files, to be moved with p";
    CopyPath "copy-path" ["yp"] "Copy the full path to the clipboard";
    CopyName "copy-name" ["yn"] "Copy the name to the clipboard";
    CopyDirectory "copy-directory" ["yd"] "Copy the path of the directory it is in to the clipboard";
    Paste "paste" ["p"] "Paste into this directory, or the one opened in place around the cursor";
    CopyToOther "copy-to-other" ["gc"] "Copy to the other pane";
    MoveToOther "move-to-other" ["gm"] "Move to the other pane";
    Trash "trash" ["D"] "Move to the trash";
    Undo "undo" ["u"] "Undo the last file operation";
    Rename "rename" ["cw"] "Rename; in the editor if several files are marked";
    RenameInEditor "rename-in-editor" ["R"] "Rename the marked files, or all, in the editor";
    Create "create" ["a"] "Create a file, or a directory with a trailing /";
    Edit "edit" ["e"] "Open in the editor";
    FileManager "file-manager" ["ge"] "Show the file in Explorer, Finder or the desktop's file manager";
    ContextMenu "context-menu" ["\\", "<Menu>", "<S-F10>"] "Open the Explorer menu of the files (Windows)";
    FolderMenu "folder-menu" ["|"] "Open the Explorer menu of this directory (Windows)";
    Search "search" ["/"] "Search by name, in romaji too";
    SearchNext "search-next" ["n"] "Go to the next match";
    SearchPrevious "search-previous" ["N"] "Go to the previous match";
    CommandLine "command-line" [":"] "Open the command line";
    ToggleHidden "toggle-hidden" ["za"] "Show or hide hidden files";
    Reload "reload" ["<C-l>", "<F5>"] "Read the directories again";
    CancelJob "cancel-job" ["<C-c>"] "Cancel the running file operation";
    Log "log" ["gl"] "Show or hide all messages; y copies them";
    Help "help" ["?"] "Show or hide this list";
    Quit "quit" ["q"] "Quit";
}

/// In a visual range one key is enough, as in vim.
const VISUAL_KEYS: &[(&str, Action)] = &[("y", Action::Yank), ("d", Action::Cut)];

/// What a key does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bound {
    Action(Action),
    /// Runs the command at this index of `Keymap::picks`.
    Pick(usize),
}

pub struct Keymap {
    bindings: HashMap<Vec<String>, Bound>,
    pub picks: Vec<String>,
    pending: Vec<String>,
    count: Option<usize>,
}

impl Keymap {
    pub fn new(
        overrides: &BTreeMap<String, String>,
        picks: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let mut defaults = HashMap::new();
        for (action, _, keys, _) in Action::ALL {
            for keys in *keys {
                defaults.insert(parse_keys(keys)?, Bound::Action(*action));
            }
        }
        let mut bindings = HashMap::new();
        for (keys, name) in overrides {
            let sequence = parse_keys(keys)?;
            if name == "none" {
                defaults.remove(&sequence);
                continue;
            }
            let Some((action, ..)) = Action::ALL.iter().find(|(_, known, ..)| known == name) else {
                bail!("key {keys:?}: unknown action {name:?}");
            };
            check_start(keys, &sequence)?;
            bindings.insert(sequence, Bound::Action(*action));
        }
        for (ix, keys) in picks.keys().enumerate() {
            let sequence = parse_keys(keys)?;
            check_start(keys, &sequence)?;
            ensure!(
                !bindings.contains_key(&sequence),
                "key {keys:?} of [pick] is configured twice"
            );
            bindings.insert(sequence, Bound::Pick(ix));
        }
        for long in bindings.keys() {
            for end in 1..long.len() {
                if bindings.contains_key(&long[..end]) {
                    bail!(
                        "key {:?} can never be typed because {:?} is a key too",
                        long.concat(),
                        long[..end].concat()
                    );
                }
            }
        }
        // Configured keys win over default ones that would get in their way. Otherwise a new
        // default key could make a config that used to work invalid.
        defaults.retain(|keys, _| {
            !bindings
                .keys()
                .any(|own: &Vec<String>| own.starts_with(keys) || keys.starts_with(own))
        });
        bindings.extend(defaults);
        Ok(Self {
            bindings,
            picks: picks.values().cloned().collect(),
            pending: Vec::new(),
            count: None,
        })
    }

    /// Text of the unfinished sequence, for the status line.
    pub fn pending(&self) -> String {
        self.count
            .map(|count| count.to_string())
            .unwrap_or_default()
            + &self.pending.concat()
    }

    /// Forgets the unfinished sequence, for when something other than a key changes the mode.
    pub fn cancel(&mut self) {
        self.pending.clear();
        self.count = None;
    }

    pub fn feed(&mut self, key: String, visual: bool) -> Option<(Bound, Option<usize>)> {
        if self.pending.is_empty() {
            if let Ok(digit) = key.parse::<usize>()
                && (digit != 0 || self.count.is_some())
            {
                self.count = Some(
                    self.count
                        .unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit),
                );
                return None;
            }
            if visual && let Some((_, action)) = VISUAL_KEYS.iter().find(|(keys, _)| *keys == key) {
                return Some((Bound::Action(*action), self.count.take()));
            }
        }
        self.pending.push(key);
        if let Some(&bound) = self.bindings.get(&self.pending) {
            self.pending.clear();
            return Some((bound, self.count.take()));
        }
        if !self
            .bindings
            .keys()
            .any(|keys| keys.starts_with(&self.pending))
        {
            self.pending.clear();
            self.count = None;
        }
        None
    }

    /// Every action that has a key, in display order.
    pub fn help(&self) -> Vec<(String, &str)> {
        let keys_of = |wanted: Bound| {
            let mut keys: Vec<String> = self
                .bindings
                .iter()
                .filter(|(_, bound)| **bound == wanted)
                .map(|(keys, _)| keys.concat())
                .collect();
            keys.sort_by_key(|keys| (keys.len(), keys.clone()));
            keys.join("  ")
        };
        Action::ALL
            .iter()
            .map(|(action, _, _, help)| (Bound::Action(*action), *help))
            .chain(
                self.picks
                    .iter()
                    .enumerate()
                    .map(|(ix, command)| (Bound::Pick(ix), &**command)),
            )
            .map(|(bound, help)| (keys_of(bound), help))
            .filter(|(keys, _)| !keys.is_empty())
            .collect()
    }
}

fn check_start(keys: &str, sequence: &[String]) -> Result<()> {
    ensure!(
        !sequence[0].starts_with(|c: char| c.is_ascii_digit()),
        "key {keys:?}: digits are counts and can't start a key sequence"
    );
    Ok(())
}

/// Splits `<C-w>o` into `<C-w>` and `o`. `<lt>` is a literal `<`.
fn parse_keys(text: &str) -> Result<Vec<String>> {
    ensure!(!text.is_empty(), "empty key");
    let mut keys = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        if first != '<' {
            ensure!(
                first != ' ',
                "key {text:?}: write <Space> for the space key"
            );
            keys.push(first.to_string());
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let Some(end) = rest.find('>') else {
            bail!("key {text:?}: missing >, or write <lt> for a literal <");
        };
        keys.push(
            parse_named(&rest[1..end])
                .ok_or_else(|| anyhow::anyhow!("key {text:?}: unknown key {}", &rest[..=end]))?,
        );
        rest = &rest[end + 1..];
    }
    Ok(keys)
}

fn parse_named(text: &str) -> Option<String> {
    if text.eq_ignore_ascii_case("lt") {
        return Some("<".into());
    }
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut key = text;
    while key.len() > 2 && key.as_bytes()[1] == b'-' {
        match key.as_bytes()[0].to_ascii_lowercase() {
            b'c' => ctrl = true,
            b'a' | b'm' => alt = true,
            b's' => shift = true,
            _ => return None,
        }
        key = &key[2..];
    }
    if key.chars().count() == 1 {
        return (ctrl || alt).then(|| bracket(&key.to_lowercase(), ctrl, alt, shift));
    }
    named(&key.to_lowercase()).map(|name| bracket(&name, ctrl, alt, shift))
}

fn bracket(key: &str, ctrl: bool, alt: bool, shift: bool) -> String {
    let flag = |on: bool, text: &'static str| if on { text } else { "" };
    format!(
        "<{}{}{}{key}>",
        flag(ctrl, "C-"),
        flag(alt, "A-"),
        flag(shift, "S-")
    )
}

/// The display name of a key that types no character, from either gpui's or vim's spelling.
fn named(key: &str) -> Option<String> {
    Some(
        match key {
            "enter" | "cr" | "return" => "Enter",
            "escape" | "esc" => "Esc",
            "space" => "Space",
            "tab" => "Tab",
            "backspace" | "bs" => "Backspace",
            "delete" | "del" => "Del",
            "insert" => "Insert",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "home" => "Home",
            "end" => "End",
            "pageup" => "PageUp",
            "pagedown" => "PageDown",
            "menu" => "Menu",
            _ => {
                let number: u8 = key.strip_prefix('f')?.parse().ok()?;
                return (1..=24).contains(&number).then(|| format!("F{number}"));
            }
        }
        .into(),
    )
}

/// The token of a pressed key. `typed` is the character the layout produces for it, which makes
/// `:` and `?` work wherever a layout puts them.
pub fn token(key: &str, typed: Option<&str>, ctrl: bool, alt: bool, shift: bool) -> Option<String> {
    if let Some(name) = named(key) {
        return Some(bracket(&name, ctrl, alt, shift));
    }
    let typed = typed.filter(|text| {
        let mut chars = text.chars();
        chars.next().is_some_and(|c| !c.is_control() && c != ' ') && chars.next().is_none()
    });
    // Ctrl and Alt together with a character is AltGr.
    if let Some(typed) = typed
        && ctrl == alt
    {
        return Some(typed.into());
    }
    if key.chars().count() != 1 {
        return None;
    }
    Some(if ctrl || alt {
        bracket(&key.to_lowercase(), ctrl, alt, shift)
    } else if shift {
        key.to_uppercase()
    } else {
        key.into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keymap(overrides: &[(&str, &str)]) -> Result<Keymap> {
        let overrides = overrides
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Keymap::new(&overrides, &BTreeMap::new())
    }

    fn feed(keymap: &mut Keymap, keys: &str, visual: bool) -> Vec<(Action, Option<usize>)> {
        parse_keys(keys)
            .unwrap()
            .into_iter()
            .filter_map(|key| keymap.feed(key, visual))
            .map(|(bound, count)| match bound {
                Bound::Action(action) => (action, count),
                Bound::Pick(_) => unreachable!(),
            })
            .collect()
    }

    fn action(action: Action, count: Option<usize>) -> (Action, Option<usize>) {
        (action, count)
    }

    #[test]
    fn configured_keys_win_over_default_ones_in_their_way() {
        // `gl` and `dd` are defaults.
        let mut map = keymap(&[("gla", "undo"), ("d", "trash")]).unwrap();
        assert_eq!(
            feed(&mut map, "gladgg", false),
            [
                action(Action::Undo, None),
                action(Action::Trash, None),
                action(Action::Top, None),
            ]
        );
    }

    #[test]
    fn counts_and_sequences() {
        let mut map = keymap(&[]).unwrap();
        assert_eq!(
            feed(&mut map, "j3j10k", false),
            [
                action(Action::Down, None),
                action(Action::Down, Some(3)),
                action(Action::Up, Some(10)),
            ]
        );
        assert_eq!(
            feed(&mut map, "5ggG<C-w>o", false),
            [
                action(Action::Top, Some(5)),
                action(Action::Bottom, None),
                action(Action::Only, None),
            ]
        );
    }

    #[test]
    fn an_unknown_sequence_does_not_leak_into_the_next_one() {
        let mut map = keymap(&[]).unwrap();
        assert_eq!(
            feed(&mut map, "9gxj9Zj0j", false),
            vec![action(Action::Down, None); 3]
        );
    }

    #[test]
    fn one_key_cuts_in_visual_mode_only() {
        let mut map = keymap(&[]).unwrap();
        assert_eq!(feed(&mut map, "d", true), [action(Action::Cut, None)]);
        assert_eq!(feed(&mut map, "d", false), []);
        assert_eq!(map.pending(), "d");
    }

    #[test]
    fn overrides_rebind_unbind_and_reject_mistakes() {
        let mut map = keymap(&[("<c-g>", "trash"), ("q", "none")]).unwrap();
        assert_eq!(
            feed(&mut map, "q<C-g>", false),
            [action(Action::Trash, None)]
        );
        for (keys, name) in [
            ("x", "no-such-action"),
            ("<C-", "trash"),
            ("<Nope>", "trash"),
            ("3x", "trash"),
        ] {
            assert!(keymap(&[(keys, name)]).is_err(), "{keys} = {name}");
        }
        // `x` alone would make `xy` unreachable.
        assert!(keymap(&[("x", "trash"), ("xy", "undo")]).is_err());
        assert!(keymap(&[("d", "trash"), ("dd", "none")]).is_ok());
    }

    #[test]
    fn tokens_follow_the_layout() {
        let token = |key, typed, ctrl, alt, shift| token(key, typed, ctrl, alt, shift).unwrap();
        assert_eq!(token("g", Some("G"), false, false, true), "G");
        assert_eq!(token("g", None, false, false, true), "G");
        assert_eq!(token("w", None, true, false, false), "<C-w>");
        assert_eq!(token("q", Some("@"), true, true, false), "@", "AltGr");
        assert_eq!(token("space", Some(" "), false, false, false), "<Space>");
        assert_eq!(token("f10", None, false, false, true), "<S-F10>");
    }
}
