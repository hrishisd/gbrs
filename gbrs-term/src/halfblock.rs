//! Half-block text renderer: draws the 160x144 screen as 160x72 character cells.
//!
//! Each cell shows two pixels stacked vertically. `▀` paints the top half in the foreground
//! colour and the bottom half in the background colour; `▄` is the reverse, `█` is all
//! foreground and a space is all background.
//!
//! To keep the bytes per frame low, the encoder:
//! - only redraws cells that differ from the frame it last drew, moving the cursor to them,
//! - only sends a colour when it differs from the one the terminal already has selected,
//! - picks whichever of the four glyphs needs the fewest colour changes.
//!
//! Colours are sent as 24-bit RGB if the terminal says it supports that, else as the nearest
//! of the xterm 256 colours.

use std::io::Write;

use gbrs::Color;

use crate::render::{Frame, Rgb};

/// Terminal cells needed to show the whole screen.
pub const COLS: u16 = 160;
pub const ROWS: u16 = 72;

/// The two pixels in one cell: (top, bottom).
type Cell = (Color, Color);

const UPPER_HALF: &str = "▀";
const LOWER_HALF: &str = "▄";
const FULL_BLOCK: &str = "█";
const SPACE: &str = " ";

/// Up to this many unchanged cells between changed ones are re-printed rather than jumped
/// over: a cursor move costs about 8 bytes, a glyph 1 to 3. Saves ~20% when scrolling.
const REPRINT_GAP: usize = 3;

pub struct HalfBlock {
    /// SGR parameters selecting each shade as the foreground, e.g. `38;2;224;248;208` or
    /// `38;5;194`.
    fg_params: [String; 4],
    /// Same for the background, e.g. `48;2;224;248;208` or `48;5;194`.
    bg_params: [String; 4],
    /// The frame the terminal is showing, or `None` if the next draw must repaint everything.
    drawn: Option<Box<Frame>>,
    /// Colours the terminal has selected right now, or `None` if unknown.
    fg: Option<Color>,
    bg: Option<Color>,
}

impl HalfBlock {
    /// `truecolor`: send 24-bit colours, else the nearest xterm 256 colours.
    pub fn new(palette: [Rgb; 4], truecolor: bool) -> Self {
        let params = |kind: u8| {
            palette.map(|(r, g, b)| {
                if truecolor {
                    format!("{kind};2;{r};{g};{b}")
                } else {
                    format!("{kind};5;{}", nearest_256((r, g, b)))
                }
            })
        };
        HalfBlock {
            fg_params: params(38),
            bg_params: params(48),
            drawn: None,
            fg: None,
            bg: None,
        }
    }

    /// Forget what the terminal is showing, so the next `draw` repaints every cell.
    /// Call this after the screen was cleared or the colours were reset.
    pub fn invalidate(&mut self) {
        self.drawn = None;
        self.fg = None;
        self.bg = None;
    }

    /// Appends to `out` the bytes that update the terminal from the previously drawn frame to
    /// `frame`, with the screen's top-left corner at 0-based cell (`left`, `top`).
    /// Appends nothing if the frame is unchanged.
    ///
    /// The caller must send everything appended to the terminal, because the encoder now
    /// assumes the terminal shows `frame`.
    pub fn draw(&mut self, frame: &Frame, left: u16, top: u16, out: &mut Vec<u8>) {
        for row in 0..ROWS as usize {
            // The column the cursor is on after the last glyph we wrote in this row, if any.
            let mut cursor: Option<usize> = None;
            for col in 0..COLS as usize {
                let cell = cell_at(frame, row, col);
                if let Some(drawn) = &self.drawn {
                    let changed = |c: usize| cell_at(drawn, row, c) != cell_at(frame, row, c);
                    // Skip unchanged cells, but re-print a short gap between changed cells:
                    // that is cheaper than a cursor jump over it.
                    let gap_end = (col + REPRINT_GAP + 1).min(COLS as usize);
                    let reprint = cursor == Some(col) && (col..gap_end).any(changed);
                    if !changed(col) && !reprint {
                        continue;
                    }
                }
                if cursor != Some(col) {
                    // Move the cursor to this cell (CUP takes 1-based row;col).
                    write!(
                        out,
                        "\x1b[{};{}H",
                        top as usize + row + 1,
                        left as usize + col + 1
                    )
                    .unwrap();
                }
                let (glyph, fg, bg) = self.choose_glyph(cell);
                self.set_colors(fg, bg, out);
                out.extend_from_slice(glyph.as_bytes());
                cursor = Some(col + 1);
            }
        }
        match &mut self.drawn {
            Some(drawn) => **drawn = *frame,
            None => self.drawn = Some(Box::new(*frame)),
        }
    }

    /// Picks the glyph for a cell that needs the fewest colour changes from the current state.
    /// Returns the glyph and the foreground and background it needs (`None`: any colour).
    fn choose_glyph(&self, (top, bottom): Cell) -> (&'static str, Option<Color>, Option<Color>) {
        if top == bottom {
            // A full block if only the foreground already has the colour, else a space
            // (which is one byte instead of three).
            if self.fg == Some(top) && self.bg != Some(top) {
                (FULL_BLOCK, Some(top), None)
            } else {
                (SPACE, None, Some(top))
            }
        } else {
            let changes = |fg, bg| (self.fg != Some(fg)) as u8 + (self.bg != Some(bg)) as u8;
            if changes(bottom, top) < changes(top, bottom) {
                (LOWER_HALF, Some(bottom), Some(top))
            } else {
                (UPPER_HALF, Some(top), Some(bottom))
            }
        }
    }

    /// Emits one SGR sequence selecting `fg` and `bg`, skipping colours already selected.
    fn set_colors(&mut self, fg: Option<Color>, bg: Option<Color>, out: &mut Vec<u8>) {
        let fg = fg.filter(|&c| self.fg != Some(c));
        let bg = bg.filter(|&c| self.bg != Some(c));
        match (fg, bg) {
            (None, None) => return,
            (Some(f), None) => write!(out, "\x1b[{}m", self.fg_params[f as usize]),
            (None, Some(b)) => write!(out, "\x1b[{}m", self.bg_params[b as usize]),
            (Some(f), Some(b)) => write!(
                out,
                "\x1b[{};{}m",
                self.fg_params[f as usize], self.bg_params[b as usize]
            ),
        }
        .unwrap();
        self.fg = fg.or(self.fg);
        self.bg = bg.or(self.bg);
    }
}

fn cell_at(frame: &Frame, row: usize, col: usize) -> Cell {
    (frame[2 * row][col], frame[2 * row + 1][col])
}

/// Whether the terminal says it supports 24-bit colour. Ghostty, kitty, iTerm2 and WezTerm do.
/// Terminals that don't, such as macOS Terminal.app, read each number of a 24-bit colour as
/// an attribute of its own: the green palette's `48;2;52;104;86` includes 104, a blue
/// background.
pub fn truecolor_supported() -> bool {
    matches!(
        std::env::var("COLORTERM").as_deref(),
        Ok("truecolor" | "24bit")
    )
}

/// The xterm 256 colour closest to `rgb`. Colours 0-15 are left out: terminals let users
/// change them.
fn nearest_256((r, g, b): Rgb) -> u8 {
    let distance = |(r2, g2, b2): Rgb| {
        let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
        d(r, r2) + d(g, g2) + d(b, b2)
    };
    (16..=255).min_by_key(|&n| distance(xterm_rgb(n))).unwrap()
}

/// RGB of xterm 256 colour `n`, for 16-255: a 6x6x6 colour cube, then 24 grays.
fn xterm_rgb(n: u8) -> Rgb {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if n >= 232 {
        let v = 8 + 10 * (n - 232);
        (v, v, v)
    } else {
        let i = (n - 16) as usize;
        (LEVELS[i / 36], LEVELS[i / 6 % 6], LEVELS[i % 6])
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::render::Palette;

    const ALL: [Color; 4] = [
        Color::White,
        Color::LightGray,
        Color::DarkGray,
        Color::Black,
    ];

    /// A tiny terminal model that understands exactly what the encoder emits: CUP, the SGR
    /// colours (only 24-bit ones if `truecolor`, else only 256 ones) and the four glyphs.
    /// Returns each cell's (top, bottom) pixels in RGB.
    pub struct TestTerminal {
        pub cols: usize,
        pub rows: usize,
        pub cells: Vec<Vec<Option<(Rgb, Rgb)>>>,
        truecolor: bool,
        cursor: (usize, usize),
        fg: Option<Rgb>,
        bg: Option<Rgb>,
    }

    impl TestTerminal {
        pub fn new(cols: usize, rows: usize, truecolor: bool) -> Self {
            TestTerminal {
                cols,
                rows,
                cells: vec![vec![None; cols]; rows],
                truecolor,
                cursor: (0, 0),
                fg: None,
                bg: None,
            }
        }

        pub fn feed(&mut self, bytes: &[u8]) {
            let text = std::str::from_utf8(bytes).expect("output is UTF-8");
            let mut chars = text.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    assert_eq!(chars.next(), Some('['), "only CSI sequences are expected");
                    let mut params = String::new();
                    let end = loop {
                        let c = chars.next().expect("unterminated CSI");
                        if c.is_ascii_digit() || c == ';' || c == '?' {
                            params.push(c);
                        } else {
                            break c;
                        }
                    };
                    self.csi(&params, end);
                    continue;
                }
                let fg = || self.fg.expect("glyph drawn before setting fg");
                let bg = || self.bg.expect("glyph drawn before setting bg");
                let pixels = match c {
                    '▀' => (fg(), bg()),
                    '▄' => (bg(), fg()),
                    '█' => (fg(), fg()),
                    ' ' => (bg(), bg()),
                    _ => panic!("unexpected character {c:?}"),
                };
                let (col, row) = self.cursor;
                assert!(
                    col < self.cols && row < self.rows,
                    "wrote outside the screen"
                );
                self.cells[row][col] = Some(pixels);
                self.cursor.0 += 1;
            }
        }

        fn csi(&mut self, params: &str, end: char) {
            let nums: Vec<u16> = params.split(';').map(|n| n.parse().unwrap()).collect();
            match (end, nums.as_slice()) {
                ('H', [row, col]) => self.cursor = (*col as usize - 1, *row as usize - 1),
                ('m', _) => {
                    let mut rest = nums.as_slice();
                    while !rest.is_empty() {
                        let (rgb, len) = match (self.truecolor, rest) {
                            (true, [_, 2, r, g, b, ..]) => ((*r as u8, *g as u8, *b as u8), 5),
                            (false, [_, 5, n, ..]) => (xterm_rgb(*n as u8), 3),
                            _ => panic!("unexpected SGR {params}"),
                        };
                        match rest[0] {
                            38 => self.fg = Some(rgb),
                            48 => self.bg = Some(rgb),
                            _ => panic!("unexpected SGR {params}"),
                        }
                        rest = &rest[len..];
                    }
                }
                _ => panic!("unexpected CSI {params}{end}"),
            }
        }

        /// Asserts that the screen at (`left`, `top`) shows `frame` in `palette` (or in its
        /// nearest 256 colours).
        pub fn assert_shows(&self, frame: &Frame, palette: [Rgb; 4], left: usize, top: usize) {
            let palette = match self.truecolor {
                true => palette,
                false => palette.map(|rgb| xterm_rgb(nearest_256(rgb))),
            };
            for row in 0..ROWS as usize {
                for col in 0..COLS as usize {
                    let (t, b) = cell_at(frame, row, col);
                    let want = Some((palette[t as usize], palette[b as usize]));
                    assert_eq!(self.cells[top + row][left + col], want, "cell {col},{row}");
                }
            }
        }
    }

    /// Deterministic pseudo-random frame; `flat` makes long runs of one shade, like real games.
    fn random_frame(seed: u64, flat: bool) -> Frame {
        let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        let mut frame = [[Color::White; 160]; 144];
        let mut shade = 0;
        for row in frame.iter_mut() {
            for pixel in row.iter_mut() {
                if !flat || next() % 8 == 0 {
                    shade = next() % 4;
                }
                *pixel = ALL[shade];
            }
        }
        frame
    }

    fn draw(encoder: &mut HalfBlock, frame: &Frame, left: u16, top: u16) -> Vec<u8> {
        let mut out = Vec::new();
        encoder.draw(frame, left, top, &mut out);
        out
    }

    /// Both colour modes: 24-bit, then 256 colours.
    const MODES: [bool; 2] = [true, false];

    #[test]
    fn first_draw_paints_every_cell_correctly() {
        for truecolor in MODES {
            for palette in [Palette::Green.colors(), Palette::Gray.colors()] {
                for (seed, flat) in [(1, false), (2, true), (3, true)] {
                    let frame = random_frame(seed, flat);
                    let mut encoder = HalfBlock::new(palette, truecolor);
                    let mut term = TestTerminal::new(160, 72, truecolor);
                    term.feed(&draw(&mut encoder, &frame, 0, 0));
                    term.assert_shows(&frame, palette, 0, 0);
                }
            }
        }
    }

    #[test]
    fn unchanged_frame_costs_zero_bytes() {
        let frame = random_frame(4, true);
        let mut encoder = HalfBlock::new(Palette::Green.colors(), true);
        assert!(!draw(&mut encoder, &frame, 0, 0).is_empty());
        assert!(draw(&mut encoder, &frame, 0, 0).is_empty());
    }

    #[test]
    fn invalidate_forces_a_full_repaint() {
        let palette = Palette::Gray.colors();
        let frame = random_frame(5, true);
        for truecolor in MODES {
            let mut encoder = HalfBlock::new(palette, truecolor);
            draw(&mut encoder, &frame, 0, 0);
            encoder.invalidate();
            let mut term = TestTerminal::new(160, 72, truecolor);
            term.feed(&draw(&mut encoder, &frame, 0, 0));
            term.assert_shows(&frame, palette, 0, 0);
        }
    }

    #[test]
    fn diff_updates_only_changed_cells() {
        let palette = Palette::Green.colors();
        for truecolor in MODES {
            let mut encoder = HalfBlock::new(palette, truecolor);
            let mut term = TestTerminal::new(160, 72, truecolor);
            let mut frame = random_frame(6, true);
            term.feed(&draw(&mut encoder, &frame, 0, 0));

            // Change a few scattered pixels: the update must be small and still exact.
            for (x, y) in [(0, 0), (159, 143), (80, 71), (81, 71), (10, 100)] {
                frame[y][x] = ALL[(frame[y][x] as usize + 1) % 4];
            }
            let update = draw(&mut encoder, &frame, 0, 0);
            assert!(update.len() < 200, "update was {} bytes", update.len());
            term.feed(&update);
            term.assert_shows(&frame, palette, 0, 0);

            // A completely different frame, still exact.
            let frame = random_frame(7, false);
            term.feed(&draw(&mut encoder, &frame, 0, 0));
            term.assert_shows(&frame, palette, 0, 0);
        }
    }

    #[test]
    fn draws_at_an_offset_without_touching_other_cells() {
        let palette = Palette::Green.colors();
        let frame = random_frame(8, true);
        for truecolor in MODES {
            let mut encoder = HalfBlock::new(palette, truecolor);
            // TestTerminal panics on writes outside its 170x80 screen.
            let mut term = TestTerminal::new(170, 80, truecolor);
            term.feed(&draw(&mut encoder, &frame, 5, 4));
            term.assert_shows(&frame, palette, 5, 4);
            let painted = term.cells.iter().flatten().filter(|c| c.is_some()).count();
            assert_eq!(painted, 160 * 72);
        }
    }

    #[test]
    fn nearest_256_keeps_the_four_shades_apart_and_in_order() {
        let luma = |(r, g, b): Rgb| 299 * r as u32 + 587 * g as u32 + 114 * b as u32;
        for palette in [Palette::Green.colors(), Palette::Gray.colors()] {
            let shown = palette.map(|rgb| xterm_rgb(nearest_256(rgb)));
            // Lightest to darkest, each clearly darker than the one before.
            for pair in shown.windows(2) {
                assert!(luma(pair[0]) > luma(pair[1]) + 30_000, "{shown:?}");
            }
        }
        assert_eq!(
            Palette::Green.colors().map(nearest_256),
            [194, 107, 239, 233]
        );
        assert_eq!(Palette::Gray.colors().map(nearest_256), [231, 248, 240, 16]);
    }

    #[test]
    fn exact_bytes_for_a_blank_screen() {
        let frame = [[Color::White; 160]; 144];
        let mut encoder = HalfBlock::new(Palette::Green.colors(), true);
        let out = draw(&mut encoder, &frame, 0, 0);
        // Each row: one cursor move, then 160 spaces. Only the first row selects the colour.
        let mut want = b"\x1b[1;1H\x1b[48;2;224;248;208m".to_vec();
        want.extend([b' '; 160]);
        for row in 2..=72 {
            want.extend(format!("\x1b[{row};1H").bytes());
            want.extend([b' '; 160]);
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            String::from_utf8(want).unwrap()
        );
    }

    #[test]
    fn reuses_current_colours_by_flipping_the_glyph() {
        let mut frame = [[Color::White; 160]; 144];
        // Cell 0: black over white. Cell 1: white over black. The second needs no SGR at all.
        frame[0][0] = Color::Black;
        frame[1][1] = Color::Black;
        let mut encoder = HalfBlock::new(Palette::Gray.colors(), true);
        let out = String::from_utf8(draw(&mut encoder, &frame, 0, 0)).unwrap();
        assert!(out.starts_with("\x1b[1;1H\x1b[38;2;0;0;0;48;2;255;255;255m▀▄ "));
    }

    #[test]
    fn exact_bytes_in_256_colours() {
        let mut frame = [[Color::White; 160]; 144];
        frame[0][0] = Color::Black;
        let mut encoder = HalfBlock::new(Palette::Green.colors(), false);
        let out = String::from_utf8(draw(&mut encoder, &frame, 0, 0)).unwrap();
        assert!(out.starts_with("\x1b[1;1H\x1b[38;5;233;48;5;194m▀ "));
    }
}
