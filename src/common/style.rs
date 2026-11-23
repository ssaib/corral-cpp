//! The palette, how many colours the terminal shows, and the styled spans every screen builds on.

use std::env;
use std::sync::LazyLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

// The palette. Neutrals in three depths (canvas, bars and dialogs, selection), text in three
// weights (FG, DIM, FAINT), one brand accent (SIDE, lavender) and colours that mean a state or a
// data series. Borders stay neutral (LINE) unless their colour says something.
pub const BG: u32 = 0x16171d; // canvas
pub const SURFACE: u32 = 0x1f2128; // header and footer bars, dialogs, toasts
pub const LINE: u32 = 0x363a46; // borders and rules
pub const FG: u32 = 0xe2e4e9;
pub const DIM: u32 = 0x8e93a3; // secondary text
pub const FAINT: u32 = 0x5f6474; // row numbers, column heads, separators
pub const SIDE: u32 = 0xb49cf5; // brand lavender: selection, focus, the wordmark
pub const WOOL: u32 = 0xe2c79c; // the llama's wool: brand second colour
pub const SRV: u32 = 0xf29d6c; // server lines, prompt processing
pub const SLOT: u32 = 0x86a9f7; // requests and slots, generation
pub const LOAD: u32 = 0x6fd39c; // model loading, memory
pub const OK: u32 = 0x6fd39c;
pub const WARN: u32 = 0xf0c46e;
pub const ERR: u32 = 0xf07c7c;
pub const CYAN: u32 = 0x6cc5d2;

/// How many colours the terminal shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Colors {
    /// NO_COLOR: the terminal's own colours; bold, dim, reverse video and the markers tell things apart
    None,
    /// xterm's 256: the nearest one to each colour of the palette
    Indexed,
    /// 24-bit: the palette as it is
    True,
}

static COLORS: LazyLock<Colors> = LazyLock::new(|| {
    let var = |name: &str| env::var(name).ok().filter(|v| !v.is_empty());
    colors_from(&var)
});

/// The colours, from the environment. NO_COLOR (no-color.org) or a dumb terminal: none. 24-bit
/// when the terminal says so (COLORTERM=truecolor, which also forces it), and on every terminal
/// not known to lack it; the 256 on those that do (Apple Terminal, the Linux console, rxvt, GNU
/// screen), where 24-bit colours come out wrong. tmux converts 24-bit colours itself when its own
/// terminal lacks them.
pub fn colors_from(var: &dyn Fn(&str) -> Option<String>) -> Colors {
    let term = var("TERM").unwrap_or_default();
    if var("NO_COLOR").is_some() || term == "dumb" {
        return Colors::None;
    }
    let colorterm = var("COLORTERM").unwrap_or_default().to_lowercase();
    if colorterm == "truecolor" || colorterm == "24bit" || term.ends_with("-direct") {
        return Colors::True;
    }
    let apple_terminal = var("TERM_PROGRAM").is_some_and(|p| p == "Apple_Terminal");
    let gnu_screen = term.starts_with("screen") && var("TMUX").is_none();
    let without_24_bit = apple_terminal || term == "linux" || term.starts_with("rxvt") || gnu_screen;
    if without_24_bit { Colors::Indexed } else { Colors::True }
}

/// No colours at all (NO_COLOR): what a colour would mark needs another way.
pub fn no_colors() -> bool {
    *COLORS == Colors::None
}

/// Palette entry as a terminal colour (nearest xterm-256 entry where truecolor is missing).
pub fn rgb(hex: u32) -> Color {
    let (r, g, b) = ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
    match *COLORS {
        Colors::None => return Color::Reset,
        Colors::True => return Color::Rgb(r, g, b),
        Colors::Indexed => {}
    }
    if r.max(g).max(b) - r.min(g).min(b) < 24 {
        let avg = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
        return Color::Indexed(match avg {
            0..8 => 16,
            239.. => 231,
            _ => 232 + ((avg - 8) / 10) as u8,
        });
    }
    let q = |v: u8| {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            (v - 35) / 40
        }
    };
    Color::Indexed(16 + 36 * q(r) + 6 * q(g) + q(b))
}

pub fn st(hex: u32) -> Style {
    let style = Style::new().fg(rgb(hex));
    // without colours, the secondary text and the lines are still quieter than the rest
    let quiet = matches!(hex, DIM | FAINT | LINE);
    if quiet && no_colors() { style.add_modifier(Modifier::DIM) } else { style }
}

pub fn bold(hex: u32) -> Style {
    st(hex).add_modifier(Modifier::BOLD)
}

pub fn sp(text: impl Into<String>, style: Style) -> Span<'static> {
    Span::styled(text.into(), style)
}

/// Plain table cell / text in the default foreground.
pub fn cell(text: impl Into<String>) -> Span<'static> {
    sp(text, st(FG))
}
