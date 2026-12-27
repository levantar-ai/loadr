//! Colours that `--no-color` and `NO_COLOR` turn off.

use std::fmt::Display;
use std::sync::OnceLock;

static OFF: OnceLock<bool> = OnceLock::new();

/// Call once, before the first output.
pub fn set(color: bool) {
    let _ = OFF.set(!color);
}

pub fn is_off() -> bool {
    OFF.get().copied().unwrap_or(false)
}

pub trait Colorize: Display {
    fn paint(&self, code: u8) -> String {
        match is_off() {
            true => self.to_string(),
            false => format!("\x1b[{code}m{self}\x1b[0m"),
        }
    }
    fn bold(&self) -> String {
        self.paint(1)
    }
    fn dimmed(&self) -> String {
        self.paint(2)
    }
    fn red(&self) -> String {
        self.paint(31)
    }
    fn green(&self) -> String {
        self.paint(32)
    }
    fn yellow(&self) -> String {
        self.paint(33)
    }
    fn cyan(&self) -> String {
        self.paint(36)
    }
}

impl<T: Display + ?Sized> Colorize for T {}
