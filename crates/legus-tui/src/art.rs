//! Wordmark Legus untuk layar awal. Monokrom, tanpa hiasan.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme;

const L: [&str; 5] = [
    "█     ",
    "█     ",
    "█     ",
    "█     ",
    "█▄▄▄▄▄",
];
const E: [&str; 5] = [
    "█▀▀▀▀▀",
    "█     ",
    "█▀▀▀▀ ",
    "█     ",
    "█▄▄▄▄▄",
];
const G: [&str; 5] = [
    "▄▀▀▀▀▀▀",
    "█      ",
    "█  ▀▀▀█",
    "█     █",
    "▀▄▄▄▄▄▀",
];
const U: [&str; 5] = [
    "█     █",
    "█     █",
    "█     █",
    "█     █",
    "▀▄▄▄▄▄▀",
];
const S: [&str; 5] = [
    "▄▀▀▀▀▀",
    "█     ",
    "▀▀▀▀▀▄",
    "     █",
    "▄▄▄▄▄▀",
];

/// Lebar total wordmark: 6+6+7+7+6 huruf ditambah 4 jarak.
pub const LOGO_W: usize = 36;

/// Lima baris wordmark, satu warna.
pub fn logo() -> Vec<Line<'static>> {
    let letters = [L, E, G, U, S];
    let style = Style::default()
        .fg(theme::text())
        .add_modifier(Modifier::BOLD);

    (0..5)
        .map(|row| {
            let text = letters
                .iter()
                .map(|letter| letter[row])
                .collect::<Vec<_>>()
                .join(" ");
            Line::from(Span::styled(text, style))
        })
        .collect()
}

/// Wordmark ringkas untuk terminal sempit.
pub fn compact_logo() -> Line<'static> {
    Line::from(Span::styled(
        "L E G U S",
        Style::default()
            .fg(theme::text())
            .add_modifier(Modifier::BOLD),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_logo_rows_are_equal_width() {
        let lines = logo();
        assert_eq!(lines.len(), 5);
        for line in &lines {
            let w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert_eq!(w, LOGO_W, "lebar baris logo harus konsisten");
        }
    }
}
