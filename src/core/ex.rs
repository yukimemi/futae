//! The `:` command line.

use super::pane::SortKey;

#[derive(Debug, Eq, PartialEq)]
pub enum Ex {
    Cd(String),
    Mkdir(String),
    Sort { key: SortKey, reverse: bool },
    Delete,
    Quit { force: bool },
}

pub const USAGE: &str = "commands: cd DIR, mkdir NAME, sort name|ext|size|time [!], delete, q, q!";

pub fn parse(line: &str) -> Result<Ex, String> {
    let line = line.trim();
    let (name, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let argument = argument.trim();
    let required = || match argument {
        "" => Err(format!(":{name} needs an argument")),
        _ => Ok(argument.to_string()),
    };
    match name {
        "cd" if argument.is_empty() => Ok(Ex::Cd("~".into())),
        "cd" => Ok(Ex::Cd(argument.into())),
        "mkdir" => required().map(Ex::Mkdir),
        "sort" => {
            let (key, reverse) = argument
                .strip_suffix('!')
                .map_or((argument, false), |key| (key.trim_end(), true));
            let key = match key {
                "" | "name" => SortKey::Name,
                "ext" => SortKey::Ext,
                "size" => SortKey::Size,
                "time" => SortKey::Time,
                _ => return Err(format!("can't sort by {key:?}")),
            };
            Ok(Ex::Sort { key, reverse })
        }
        "delete" if argument.is_empty() => Ok(Ex::Delete),
        "q" | "quit" => Ok(Ex::Quit { force: false }),
        "q!" | "quit!" => Ok(Ex::Quit { force: true }),
        _ => Err(format!("unknown command {name:?}. {USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(parse("cd ~/my files"), Ok(Ex::Cd("~/my files".into())));
        assert_eq!(
            parse(" sort size! "),
            Ok(Ex::Sort {
                key: SortKey::Size,
                reverse: true
            })
        );
        assert_eq!(parse("q!"), Ok(Ex::Quit { force: true }));
        // An argument means the user expected something else than deleting the selection.
        for line in ["mkdir", "sort colour", "delete foo.txt", "nope"] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
