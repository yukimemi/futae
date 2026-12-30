//! vim-style key sequences: `[count] key...` looked up in a table the config can change.
//!
//! A key is a token: the character it types (`j`, `G`, `:`) or a name in angle brackets
//! (`<C-w>`, `<Tab>`, `<S-F10>`).

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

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
    Parent "parent" ["h", "<Left>", "<Backspace>"] "Go to the parent directory";
    Enter "enter" ["l", "<Right>", "<Enter>"] "Enter the directory or open the file";
    SwitchPane "switch-pane" ["<Tab>", "<C-w>w", "<C-w><C-w>", "<C-w>h", "<C-w>l"] "Switch to the other pane";
    SyncOther "sync-other" ["go"] "Show this directory in the other pane";
    SwapPanes "swap-panes" ["<C-w>x"] "Swap the panes";
    Only "only" ["<C-w>o"] "Show only this pane";
    Split "split" ["<C-w>v"] "Show both panes";
    Preview "preview" ["w"] "Show or hide the preview in place of the other pane";
    PreviewDown "preview-down" ["J", "<C-e>"] "Scroll the preview down";
    PreviewUp "preview-up" ["K", "<C-y>"] "Scroll the preview up";
    Mark "mark" ["<Space>"] "Mark and move down";
    MarkAll "mark-all" ["<C-a>"] "Mark everything";
    Visual "visual" ["v"] "Start or end a range";
    Escape "escape" ["<Esc>"] "Leave the range, then clear the marks";
    Yank "yank" ["yy"] "Copy the files, to be pasted with p";
    Cut "cut" ["dd"] "Cut the files, to be moved with p";
    Paste "paste" ["p"] "Paste into this directory";
    CopyToOther "copy-to-other" ["gc"] "Copy to the other pane";
    MoveToOther "move-to-other" ["gm"] "Move to the other pane";
    Trash "trash" ["D"] "Move to the trash";
    Undo "undo" ["u"] "Undo the last file operation";
    Rename "rename" ["cw"] "Rename";
    Create "create" ["a"] "Create a file, or a directory with a trailing /";
    Edit "edit" ["e"] "Open in the editor";
    ContextMenu "context-menu" ["\\", "<Menu>", "<S-F10>"] "Open the Explorer context menu (Windows)";
    Search "search" ["/"] "Search by name, in romaji too";
    SearchNext "search-next" ["n"] "Go to the next match";
    SearchPrevious "search-previous" ["N"] "Go to the previous match";
    CommandLine "command-line" [":"] "Open the command line";
    ToggleHidden "toggle-hidden" ["za"] "Show or hide hidden files";
    Reload "reload" ["<C-l>", "<F5>"] "Read the directories again";
    CancelJob "cancel-job" ["<C-c>"] "Cancel the running file operation";
    Help "help" ["?"] "Show or hide this list";
    Quit "quit" ["q"] "Quit";
}

/// In a visual range one key is enough, as in vim.
const VISUAL_KEYS: &[(&str, Action)] = &[("y", Action::Yank), ("d", Action::Cut)];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Binding {
    Action(Action),
    Goto(PathBuf),
}

pub struct Keymap {
    bindings: HashMap<Vec<String>, Binding>,
    pending: Vec<String>,
    count: Option<usize>,
}

impl Keymap {
    pub fn new(
        overrides: &BTreeMap<String, String>,
        bookmarks: &BTreeMap<char, PathBuf>,
    ) -> Result<Self> {
        let mut bindings = HashMap::new();
        for (action, _, keys, _) in Action::ALL {
            for keys in *keys {
                bindings.insert(parse_keys(keys)?, Binding::Action(*action));
            }
        }
        for (&key, path) in bookmarks {
            bindings.insert(
                vec!["'".into(), key.to_string()],
                Binding::Goto(path.clone()),
            );
        }
        for (keys, name) in overrides {
            let sequence = parse_keys(keys)?;
            if name == "none" {
                bindings.remove(&sequence);
                continue;
            }
            let Some((action, ..)) = Action::ALL.iter().find(|(_, known, ..)| known == name) else {
                bail!("key {keys:?}: unknown action {name:?}");
            };
            ensure!(
                !sequence[0].starts_with(|c: char| c.is_ascii_digit()),
                "key {keys:?}: digits are counts and can't start a key sequence"
            );
            bindings.insert(sequence, Binding::Action(*action));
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
        Ok(Self {
            bindings,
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

    pub fn feed(&mut self, key: String, visual: bool) -> Option<(Binding, Option<usize>)> {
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
                return Some((Binding::Action(*action), self.count.take()));
            }
        }
        self.pending.push(key);
        if let Some(binding) = self.bindings.get(&self.pending) {
            self.pending.clear();
            return Some((binding.clone(), self.count.take()));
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

    /// Every action that has a key, and every bookmark, in display order.
    pub fn help(&self) -> Vec<(String, String)> {
        let keys_of = |wanted: &Binding| {
            let mut keys: Vec<String> = self
                .bindings
                .iter()
                .filter(|(_, b)| *b == wanted)
                .map(|(keys, _)| keys.concat())
                .collect();
            keys.sort_by_key(|keys| (keys.len(), keys.clone()));
            keys.join("  ")
        };
        let actions = Action::ALL
            .iter()
            .map(|(action, _, _, help)| (keys_of(&Binding::Action(*action)), help.to_string()));
        let mut bookmarks: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|(keys, binding)| match binding {
                Binding::Goto(path) => Some((keys.concat(), path.display().to_string())),
                Binding::Action(_) => None,
            })
            .collect();
        bookmarks.sort();
        actions
            .filter(|(keys, _)| !keys.is_empty())
            .chain(bookmarks)
            .collect()
    }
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
        Keymap::new(&overrides, &BTreeMap::from([('d', "/dotfiles".into())]))
    }

    fn feed(keymap: &mut Keymap, keys: &str, visual: bool) -> Vec<(Binding, Option<usize>)> {
        parse_keys(keys)
            .unwrap()
            .into_iter()
            .filter_map(|key| keymap.feed(key, visual))
            .collect()
    }

    fn action(action: Action, count: Option<usize>) -> (Binding, Option<usize>) {
        (Binding::Action(action), count)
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
            feed(&mut map, "5ggG<C-w>o'd", false),
            [
                action(Action::Top, Some(5)),
                action(Action::Bottom, None),
                action(Action::Only, None),
                (Binding::Goto("/dotfiles".into()), None),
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
        // `d` alone would make `dd` unreachable.
        assert!(keymap(&[("d", "trash")]).is_err());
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
