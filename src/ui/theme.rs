//! Catppuccin Mocha.

use gpui::{Hsla, rgb};

pub fn background() -> Hsla {
    rgb(0x1e1e2e).into()
}

pub fn surface() -> Hsla {
    rgb(0x313244).into()
}

pub fn text() -> Hsla {
    rgb(0xcdd6f4).into()
}

pub fn muted() -> Hsla {
    rgb(0x7f849c).into()
}

pub fn accent() -> Hsla {
    rgb(0x89b4fa).into()
}

pub fn mark() -> Hsla {
    rgb(0xf9e2af).into()
}

pub fn error() -> Hsla {
    rgb(0xf38ba8).into()
}

pub fn success() -> Hsla {
    rgb(0xa6e3a1).into()
}
