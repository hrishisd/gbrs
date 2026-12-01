//! Turns emulator frames into terminal output. Only the half-block renderer exists today;
//! another one (e.g. kitty graphics) becomes a second `Renderer` variant.

use crate::halfblock::{self, HalfBlock};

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

pub enum Renderer {
    HalfBlock(HalfBlock),
}

impl Renderer {
    /// Terminal size in cells (columns, rows) the renderer needs to show the whole screen.
    pub fn size_needed(&self) -> (u16, u16) {
        match self {
            Renderer::HalfBlock(_) => (halfblock::COLS, halfblock::ROWS),
        }
    }

    /// Forget what the terminal shows, so the next `draw` repaints everything.
    pub fn invalidate(&mut self) {
        match self {
            Renderer::HalfBlock(r) => r.invalidate(),
        }
    }

    /// Appends the bytes that show `frame` with its top-left corner at cell (`left`, `top`).
    /// Everything appended must reach the terminal.
    pub fn draw(&mut self, frame: &Frame, left: u16, top: u16, out: &mut Vec<u8>) {
        match self {
            Renderer::HalfBlock(r) => r.draw(frame, left, top, out),
        }
    }
}
