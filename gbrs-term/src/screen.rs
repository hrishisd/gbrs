//! The terminal's size, and where things go on it: centring the game, and the "too small"
//! message. Apart from reading the size, these are pure functions of it, so they are tested
//! without a terminal.

use std::io::{self, Write};

/// The terminal's size in cells, and in pixels if it reports them (0 if not).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
}

impl Size {
    /// Asks the terminal driver for the current size (one ioctl).
    pub fn current() -> io::Result<Size> {
        match crossterm::terminal::window_size() {
            Ok(s) => Ok(Size {
                cols: s.columns,
                rows: s.rows,
                width: s.width,
                height: s.height,
            }),
            // Ask crossterm again: it has a fallback for the cell size.
            Err(_) => crossterm::terminal::size().map(|(cols, rows)| Size {
                cols,
                rows,
                width: 0,
                height: 0,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// The game fits; its top-left corner goes at 0-based cell (`left`, `top`).
    Fits { left: u16, top: u16 },
    /// The terminal is smaller than the renderer needs.
    TooSmall,
}

/// Centres a `need` = (columns, rows) area in a terminal of `size` = (columns, rows).
pub fn layout(size: (u16, u16), need: (u16, u16)) -> Layout {
    let ((cols, rows), (need_cols, need_rows)) = (size, need);
    if cols < need_cols || rows < need_rows {
        return Layout::TooSmall;
    }
    Layout::Fits {
        left: (cols - need_cols) / 2,
        top: (rows - need_rows) / 2,
    }
}

/// Appends the "terminal too small" `lines`, centred and clipped to the terminal width.
pub fn too_small_message(size: (u16, u16), lines: [&str; 2], out: &mut Vec<u8>) {
    let (cols, rows) = size;
    let first_row = (rows / 2).saturating_sub(1);
    for (i, line) in lines.iter().enumerate() {
        let row = first_row + i as u16;
        if row < rows {
            let left = cols.saturating_sub(line.len() as u16) / 2;
            text_at(line, left, row, cols, out);
        }
    }
}

/// Appends ASCII `text` at 0-based cell (`col`, `row`), cut off at column `cols`.
fn text_at(text: &str, col: u16, row: u16, cols: u16, out: &mut Vec<u8>) {
    let room = cols.saturating_sub(col) as usize;
    let text = &text[..text.len().min(room)];
    if !text.is_empty() {
        write!(out, "\x1b[{};{}H{text}", row + 1, col + 1).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEED: (u16, u16) = (160, 72);
    const LINES: [&str; 2] = [
        "Needs 160x72, currently 80x24",
        "Enlarge the window or make the font smaller",
    ];

    #[test]
    fn layout_centres_or_reports_too_small() {
        assert_eq!(layout((160, 72), NEED), Layout::Fits { left: 0, top: 0 });
        assert_eq!(layout((200, 80), NEED), Layout::Fits { left: 20, top: 4 });
        assert_eq!(layout((161, 73), NEED), Layout::Fits { left: 0, top: 0 });
        assert_eq!(layout((159, 72), NEED), Layout::TooSmall);
        assert_eq!(layout((160, 71), NEED), Layout::TooSmall);
        assert_eq!(layout((0, 0), NEED), Layout::TooSmall);
    }

    #[test]
    fn too_small_message_is_centred() {
        let mut out = Vec::new();
        too_small_message((80, 24), LINES, &mut out);
        let text = String::from_utf8(out).unwrap();
        // "Needs 160x72, currently 80x24" is 29 characters: (80 - 29) / 2 = 25.
        assert!(text.starts_with("\x1b[12;26HNeeds 160x72, currently 80x24\x1b[13;"));
    }

    #[test]
    fn text_never_goes_past_the_last_column() {
        for cols in 0..60 {
            for rows in 0..4 {
                let mut out = Vec::new();
                too_small_message((cols, rows), LINES, &mut out);
                let text = String::from_utf8(out).unwrap();
                // Each piece starts with a cursor move "ESC[row;colH" followed by plain text.
                for piece in text.split('\x1b').skip(1) {
                    let (pos, body) = piece[1..].split_once('H').unwrap();
                    let (row, col) = pos.split_once(';').unwrap();
                    let (row, col): (u16, u16) = (row.parse().unwrap(), col.parse().unwrap());
                    assert!(row <= rows, "row {row} in a {cols}x{rows} terminal");
                    let last_col = col - 1 + body.len() as u16;
                    assert!(
                        last_col <= cols,
                        "text ends at {last_col} of {cols}: {body:?}"
                    );
                }
            }
        }
    }
}
