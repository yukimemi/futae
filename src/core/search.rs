//! Name search. `giji` finds `議事録` through Migemo.

use std::sync::LazyLock;

use kiri_migemo::migemo::{
    compact_dictionary::CompactDictionary, query::query, regex_generator::RegexOperator,
};
use regex::{Regex, RegexBuilder};

static DICTIONARY: LazyLock<CompactDictionary> = LazyLock::new(|| {
    CompactDictionary::new(&include_bytes!("../../assets/migemo-compact-dict.bin").to_vec())
});

/// Reads the dictionary ahead of the first search.
pub fn preload() {
    LazyLock::force(&DICTIONARY);
}

pub struct Search(Regex);

impl Search {
    /// Case matters only if the text has an uppercase letter.
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let literal = regex::escape(text);
        let build = |pattern: &str| {
            RegexBuilder::new(pattern)
                .case_insensitive(!text.chars().any(char::is_uppercase))
                .build()
                .ok()
        };
        let expanded = query(text.to_string(), &DICTIONARY, &RegexOperator::Default);
        build(&format!("{literal}|{expanded}"))
            .or_else(|| build(&literal))
            .map(Self)
    }

    /// The first match at or after `start`, wrapping around; backwards if `reverse`.
    pub fn find<'a>(
        &self,
        names: impl Fn(usize) -> &'a str,
        len: usize,
        start: usize,
        reverse: bool,
    ) -> Option<usize> {
        (0..len)
            .map(|step| {
                if reverse {
                    (start + len - step) % len
                } else {
                    (start + step) % len
                }
            })
            .find(|&ix| self.0.is_match(names(ix)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(text: &str, start: usize, reverse: bool) -> Option<usize> {
        let names = ["Cargo.toml", "議事録.txt", "cargo.lock", "a(b).txt"];
        Search::new(text)?.find(|ix| names[ix], names.len(), start, reverse)
    }

    #[test]
    fn finds_romaji_and_wraps_both_ways() {
        assert_eq!(find("giji", 0, false), Some(1));
        assert_eq!(find("cargo", 1, false), Some(2));
        assert_eq!(find("cargo", 3, false), Some(0));
        assert_eq!(find("cargo", 1, true), Some(0));
        assert_eq!(find("Cargo", 1, false), Some(0));
        assert_eq!(find("(b)", 0, false), Some(3));
        assert_eq!(find("zzz", 0, false), None);
    }
}
