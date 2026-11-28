//! Lightweight structured diagnostic logging for the GPUI desktop shell.

use std::fmt::Display;

pub fn warn(module: &str, context: &str, error: impl Display) {
    eprintln!("[daily-gpui][WARN][{module}] {context}: {error}");
}

pub fn error(module: &str, context: &str, error: impl Display) {
    eprintln!("[daily-gpui][ERROR][{module}] {context}: {error}");
}
