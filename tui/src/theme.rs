//! Accessible palette: colour is never the only signal (glyphs and words differ), uses the terminal's
//! own 16 ANSI colours so user themes and contrast settings apply, and honours NO_COLOR.
use ratatui::style::{Color, Modifier, Style};
use std::sync::OnceLock;

fn mono() -> bool {
    static M: OnceLock<bool> = OnceLock::new();
    *M.get_or_init(|| {
        std::env::var_os("NO_COLOR")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    })
}

fn fg(c: Color) -> Style {
    if mono() {
        Style::default()
    } else {
        Style::default().fg(c)
    }
}

pub fn accent() -> Style {
    fg(Color::Cyan)
}
pub fn dim() -> Style {
    if mono() {
        Style::default().add_modifier(Modifier::DIM)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}
pub fn ok() -> Style {
    fg(Color::Green)
}
pub fn warn() -> Style {
    fg(Color::Yellow)
}
pub fn bad() -> Style {
    fg(Color::Red)
}
pub fn user() -> Style {
    fg(Color::Blue).add_modifier(Modifier::BOLD)
}
pub fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}
pub fn selected() -> Style {
    Style::default().add_modifier(Modifier::REVERSED)
}
pub fn added() -> Style {
    fg(Color::Green)
}
pub fn removed() -> Style {
    fg(Color::Red)
}
pub fn keyword() -> Style {
    fg(Color::Magenta)
}
pub fn string() -> Style {
    fg(Color::Green)
}
pub fn number() -> Style {
    fg(Color::Yellow)
}
pub fn typename() -> Style {
    fg(Color::Cyan)
}
pub fn function() -> Style {
    fg(Color::Blue)
}
pub fn comment() -> Style {
    dim().add_modifier(Modifier::ITALIC)
}
pub fn inline_code() -> Style {
    fg(Color::Yellow)
}
pub fn provider(name: &str) -> Style {
    match name {
        "openai" => fg(Color::Green),
        "anthropic" => fg(Color::Magenta),
        "local" => fg(Color::Yellow),
        _ => dim(),
    }
}
