//! Aset visual TUI: wordmark Legus dan butir latar.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme;

/// Huruf blocky 5 baris. Lebar tiap huruf dibuat sama agar mudah disusun.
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
    "█  ▀▀▀▀",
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

/// Lebar satu huruf (L/E/S 6 kolom, G/U 7 kolom).
const LETTER_W: usize = 6;
/// Lebar total wordmark termasuk jarak antar huruf.
pub const LOGO_W: usize = 6 + 6 + 7 + 7 + 6 + 4;

/// Susun baris wordmark. Huruf terakhir baris bawah diberi aksen oranye,
/// meniru blok oranye pada referensi.
pub fn logo() -> Vec<Line<'static>> {
    let letters = [L, E, G, U, S];
    let mut out = Vec::with_capacity(5);

    for row in 0..5 {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (i, letter) in letters.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            let text = letter[row];
            if row == 4 && i == 0 {
                // Dua sel pertama baris dasar huruf L berwarna oranye.
                // Dipotong per karakter karena blok Unicode multi-byte.
                let mut chars = text.chars();
                let head: String = chars.by_ref().take(2).collect();
                let tail: String = chars.collect();
                spans.push(Span::styled(head, Style::default().fg(theme::ORANGE)));
                spans.push(Span::styled(tail, Style::default().fg(theme::GREEN)));
            } else {
                spans.push(Span::styled(
                    text.to_string(),
                    Style::default().fg(theme::GREEN),
                ));
            }
        }
        out.push(Line::from(spans));
    }
    out
}

/// Wordmark ringkas untuk terminal sempit.
pub fn compact_logo() -> Line<'static> {
    Line::from(Span::styled(
        "L E G U S",
        Style::default()
            .fg(theme::GREEN)
            .add_modifier(Modifier::BOLD),
    ))
}

/// Butir latar deterministik: posisi sama selalu menghasilkan simbol sama,
/// sehingga layar tidak berkedip saat digambar ulang.
pub fn star_at(x: u16, y: u16) -> Option<(char, Color)> {
    let mut h = (x as u32).wrapping_mul(73_856_093) ^ (y as u32).wrapping_mul(19_349_663);
    h ^= h >> 13;
    h = h.wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    match h % 293 {
        0 => Some(('+', theme::ORANGE_DIM)),
        3 => Some(('·', theme::ORANGE_DIM)),
        11 => Some(('·', theme::GREEN_DIM)),
        _ => None,
    }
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

    #[test]
    fn test_star_at_is_deterministic() {
        let a = star_at(3, 4);
        let b = star_at(3, 4);
        assert_eq!(a, b);
    }

    #[test]
    fn test_star_at_is_sparse() {
        let lit = (0..80)
            .flat_map(|x| (0..24).map(move |y| (x, y)))
            .filter(|&(x, y)| star_at(x, y).is_some())
            .count();
        // Jangan sampai layar penuh; perkiraan 1 dari ~150 sel.
        assert!(lit < 30, "terlalu banyak butir: {lit}");
    }
}
