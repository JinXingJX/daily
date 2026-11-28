//! Crisp flat architectural tokens for Daily: Vellum (light default) and Obsidian (dark).
//!
//! Zero neumorphic drop shadows, zero bloated roundness, high legibility hairline borders,
//! and strict 90/10 neutral-to-accent discipline.

use gpui::{rgb, Hsla};
use std::sync::atomic::{AtomicBool, Ordering};

static DARK: AtomicBool = AtomicBool::new(false);

/// Called by the root view each frame, before child views render.
pub fn set_dark(dark: bool) {
    DARK.store(dark, Ordering::Relaxed);
}

pub fn current() -> &'static Theme {
    if DARK.load(Ordering::Relaxed) {
        &GRAPHITE
    } else {
        &PAPER_THEME
    }
}

pub const MONO: &str = if cfg!(windows) { "Consolas" } else { "Menlo" };

pub struct Theme {
    pub dark: bool,
    /// Sidebar & top perimeter bar surface.
    pub shell: u32,
    /// Infinite canvas drafting plane.
    pub canvas_ground: u32,
    /// Subtle 1px spatial canvas dot grid.
    pub canvas_dot: u32,
    /// Confirmed edge hairline on spatial canvas.
    pub canvas_edge: u32,
    /// Primary content surface (conversation, editor, plugins).
    pub plate: u32,
    pub plate_line: u32,
    /// Subtle nested fill (hover rows, code blocks, active nav row).
    pub well: u32,
    pub field_edge: u32,
    /// Primary text ink.
    pub ink: u32,
    /// Secondary muted text.
    pub ink_2: u32,
    /// Tertiary subtle metadata & tree guide ink.
    pub ink_3: u32,
    /// Inverted ink on primary solid buttons.
    pub ink_on_ink: u32,
    /// Hairline 1px border color.
    pub line_shell: u32,
    /// Primary brand accent (links, active indicator, lasso).
    pub signal: u32,
    pub signal_ink: u32,
    /// Active running / tool verb color.
    pub loom_active: u32,
    /// Waiting for human decision.
    pub gate_cutaway: u32,
    /// Completed / added / checkpoint resume.
    pub datum_verdigris: u32,
    /// Error / removed diff line.
    pub ghost_rose: u32,
    pub status_online: u32,
    pub status_pending: u32,
    pub status_error: u32,
    pub status_idle: u32,
    pub tint_signal: u32,
    pub tint_online: u32,
    pub tint_loom: u32,
    pub tint_verdigris: u32,
    pub tint_rose: u32,
    /// Embedded terminal surface background, foreground, and 16-color ANSI palette.
    pub terminal_bg: u32,
    pub terminal_fg: u32,
    pub terminal_ansi: [u32; 16],
}

/// Architectural Vellum: crisp quiet daylight studio (default).
pub static PAPER_THEME: Theme = Theme {
    dark: false,
    shell: 0xF3F2EE,
    canvas_ground: 0xF6F5F1,
    canvas_dot: 0xD5D1C8,
    canvas_edge: 0xB8B3A8,
    plate: 0xFAF9F6,
    plate_line: 0xE3E0D8,
    well: 0xEFECE6,
    field_edge: 0xCFCBC1,
    ink: 0x1B1A18,
    ink_2: 0x646058,
    ink_3: 0x7A766E,
    ink_on_ink: 0xFAF9F6,
    line_shell: 0xE3E0D8,
    signal: 0xC24E27,
    signal_ink: 0xB04420,
    loom_active: 0x564796,
    gate_cutaway: 0xB45309,
    datum_verdigris: 0x2D6A4F,
    ghost_rose: 0xB83227,
    status_online: 0x2D6A4F,
    status_pending: 0xB45309,
    status_error: 0xB83227,
    status_idle: 0x8A867C,
    tint_signal: 0xF6EAE4,
    tint_online: 0xE6F2EC,
    tint_loom: 0xEEECF8,
    tint_verdigris: 0xE6F2EC,
    tint_rose: 0xF9E8E7,
    terminal_bg: 0xFAF9F6,
    terminal_fg: 0x1B1A18,
    terminal_ansi: [
        0x282522, 0xAA392D, 0x527033, 0x966517, 0x335F97, 0x80558F, 0x35716E, 0xD1C8BA, 0x777069,
        0xC85045, 0x668946, 0xA57827, 0x4977AE, 0x9565A7, 0x498C87, 0xFFFBF3,
    ],
};

/// Obsidian Slate: crisp high-contrast darkroom studio.
pub static GRAPHITE: Theme = Theme {
    dark: true,
    shell: 0x131316,
    canvas_ground: 0x151519,
    canvas_dot: 0x2B2B33,
    canvas_edge: 0x4A4A56,
    plate: 0x18181C,
    plate_line: 0x27272E,
    well: 0x1F1F25,
    field_edge: 0x383842,
    ink: 0xECEBE8,
    ink_2: 0x94939C,
    ink_3: 0x767580,
    ink_on_ink: 0x141417,
    line_shell: 0x27272E,
    signal: 0xE07A52,
    signal_ink: 0xE88862,
    loom_active: 0xA394EB,
    gate_cutaway: 0xE5A446,
    datum_verdigris: 0x5CB890,
    ghost_rose: 0xE06C62,
    status_online: 0x5CB890,
    status_pending: 0xE5A446,
    status_error: 0xE06C62,
    status_idle: 0x6D6C76,
    tint_signal: 0x2B1F1B,
    tint_online: 0x182822,
    tint_loom: 0x232033,
    tint_verdigris: 0x182822,
    tint_rose: 0x2E1C1C,
    terminal_bg: 0x141418,
    terminal_fg: 0xECEBE8,
    terminal_ansi: [
        0x27272E, 0xE06C62, 0x7EC699, 0xE5B567, 0x7AA6DA, 0xB898E8, 0x6EC6C2, 0xD4D3DC, 0x6E6D78,
        0xF0877E, 0x98D8AF, 0xF2C97D, 0x96BCEB, 0xCCB0F5, 0x8ADBD7, 0xF7F6F2,
    ],
};

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn alpha(hex: u32, alpha: f32) -> Hsla {
    let mut color = color(hex);
    color.a = alpha.clamp(0., 1.);
    color
}

/// Restrained plugin identity marks (used strictly as small 8-12px squares or subtle 2px accents).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cat {
    Olive,
    Mustard,
    Slate,
    Charcoal,
    Lilac,
}

impl Cat {
    pub fn main(self) -> u32 {
        match self {
            Cat::Olive => 0x5B6E3A,
            Cat::Mustard => 0xB8872C,
            Cat::Slate => 0x5B7199,
            Cat::Charcoal => 0x4A4844,
            Cat::Lilac => 0x826CA8,
        }
    }
}

pub fn plugin_cat(id: &str) -> Cat {
    match id {
        crate::journal::PLUGIN_ID => Cat::Olive,
        crate::short_drama::ID => Cat::Mustard,
        crate::timeline::ID => Cat::Slate,
        crate::writer::ID => Cat::Lilac,
        _ => Cat::Charcoal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(hex: u32) -> f32 {
        let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
        let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
        let b = (hex & 0xFF) as f32 / 255.0;
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    #[test]
    fn light_and_dark_themes_maintain_high_text_and_terminal_contrast() {
        assert!(!PAPER_THEME.dark);
        assert!(GRAPHITE.dark);
        assert!(relative_luminance(PAPER_THEME.plate) > 0.9);
        assert!(relative_luminance(PAPER_THEME.ink) < 0.2);
        assert!(relative_luminance(GRAPHITE.plate) < 0.15);
        assert!(relative_luminance(GRAPHITE.ink) > 0.85);
        assert!(relative_luminance(GRAPHITE.terminal_bg) < 0.15);
        assert!(relative_luminance(GRAPHITE.terminal_fg) > 0.85);
        assert!(relative_luminance(PAPER_THEME.terminal_bg) > 0.9);
        assert!(relative_luminance(PAPER_THEME.terminal_fg) < 0.2);
    }
}
