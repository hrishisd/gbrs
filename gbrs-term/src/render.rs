//! Turns emulator frames into terminal output, as half-block text or kitty graphics.

use crate::halfblock::{self, HalfBlock};
use crate::kitty::{self, Kitty};
use crate::screen::{self, Layout, Size};

/// One emulator frame: 144 rows of 160 pixels.
pub type Frame = [[gbrs::Color; 160]; 144];

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Palette {
    /// The original Game Boy's green screen
    Green,
    /// Plain shades of gray
    Gray,
}

impl Palette {
    /// RGB for each shade, lightest (`Color::White`) to darkest (`Color::Black`).
    pub fn colors(self) -> [Rgb; 4] {
        match self {
            // Same colours as the SDL frontend.
            Palette::Green => [(224, 248, 208), (136, 192, 112), (52, 104, 86), (8, 24, 32)],
            Palette::Gray => [(255, 255, 255), (170, 170, 170), (85, 85, 85), (0, 0, 0)],
        }
    }
}

/// Which renderer to use (`--renderer`).
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub enum Choice {
    /// Kitty graphics if the terminal supports them, else text
    Auto,
    /// Kitty graphics
    Kitty,
    /// Half-block text
    Text,
}

pub enum Renderer {
    HalfBlock(HalfBlock),
    Kitty(Kitty),
}

impl Renderer {
    /// Whether the whole game screen fits in a terminal of `size`.
    pub fn fits(&self, size: Size) -> bool {
        match self {
            Renderer::HalfBlock(_) => text_layout(size) != Layout::TooSmall,
            Renderer::Kitty(_) => kitty::placement(size).is_some(),
        }
    }

    /// Appends the bytes that clear the screen, and forgets what it showed, so the next `draw`
    /// repaints everything.
    pub fn clear(&mut self, out: &mut Vec<u8>) {
        match self {
            Renderer::HalfBlock(r) => r.invalidate(),
            Renderer::Kitty(r) => {
                out.extend_from_slice(kitty::DELETE);
                r.invalidate();
            }
        }
        // Reset colours first, so the clear uses the default background.
        out.extend_from_slice(b"\x1b[0m\x1b[2J");
    }

    /// Appends the bytes that show `frame`, centred in a terminal of `size`. Appends nothing if
    /// the terminal already shows it, or it doesn't fit. Everything appended must reach the
    /// terminal.
    pub fn draw(&mut self, frame: &Frame, size: Size, out: &mut Vec<u8>) {
        match self {
            Renderer::HalfBlock(r) => {
                if let Layout::Fits { left, top } = text_layout(size) {
                    r.draw(frame, left, top, out);
                }
            }
            Renderer::Kitty(r) => {
                if let Some(place) = kitty::placement(size) {
                    r.draw(frame, place, out);
                }
            }
        }
    }

    /// Appends the message saying the terminal is too small, and what it needs.
    pub fn too_small_message(&self, size: Size, out: &mut Vec<u8>) {
        let (cols, rows) = (size.cols, size.rows);
        let (need, hint) = match self {
            Renderer::HalfBlock(_) => (
                format!(
                    "Needs {}x{}, currently {cols}x{rows}",
                    halfblock::COLS,
                    halfblock::ROWS
                ),
                "Enlarge the window or make the font smaller",
            ),
            Renderer::Kitty(_) if size.width == 0 || size.height == 0 => (
                "This terminal doesn't report its size in pixels".to_string(),
                "Run gbrs-term with --renderer text",
            ),
            Renderer::Kitty(_) => (
                format!(
                    "Needs 160x144 pixels, currently {}x{}",
                    size.width, size.height
                ),
                "Enlarge the window",
            ),
        };
        screen::too_small_message((cols, rows), [&need, hint], out);
    }
}

fn text_layout(size: Size) -> Layout {
    screen::layout((size.cols, size.rows), (halfblock::COLS, halfblock::ROWS))
}
